//! File-name completion for chat. A search term is only a fuzzy match
//! against an index, never a path passed to the filesystem.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use tokio::sync::Mutex;

const LIMIT: usize = 12;
const MAX_ENTRIES: usize = 50_000;
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// At most one checkout is cached per server. Keystrokes reuse recent walks.
#[derive(Debug, Default)]
pub(super) struct FileIndex(Arc<Mutex<Option<Index>>>);

#[derive(Debug)]
struct Index {
    root: PathBuf,
    scanned: Instant,
    files: Vec<String>,
    partial: bool,
}

#[derive(Debug, serde::Serialize)]
pub(super) struct Suggestions {
    files: Vec<String>,
    partial: bool,
}

impl FileIndex {
    /// Rank visible files from the selected checkout.
    ///
    /// # Errors
    ///
    /// Returns an error when the root becomes unavailable or the worker fails.
    pub(super) async fn search(&self, root: PathBuf, query: String) -> anyhow::Result<Suggestions> {
        // Keep ownership in the worker even when a client cancels its request.
        // This bounds parallel walks and leaves the async executor responsive.
        let mut slot = Arc::clone(&self.0).lock_owned().await;
        tokio::task::spawn_blocking(move || {
            anyhow::ensure!(
                root.canonicalize()? == root && root.is_dir(),
                "Invalid checkout"
            );
            let index = match slot.as_ref() {
                Some(index)
                    if index.root == root && index.scanned.elapsed() < Duration::from_secs(5) =>
                {
                    index
                }
                _ => slot.insert(Index::scan(&root)),
            };
            Ok(index.matches(&query))
        })
        .await?
    }
}

impl Index {
    fn scan(root: &Path) -> Self {
        let mut files = Vec::new();
        let mut bytes = 0;
        let mut partial = false;
        let mut walk = ignore::WalkBuilder::new(root);
        walk.follow_links(false)
            .max_depth(Some(64))
            .require_git(false)
            .parents(false)
            .filter_entry(|e| {
                e.depth() == 0 || !e.file_name().as_encoded_bytes().starts_with(b".")
            });
        for (i, entry) in walk.build().enumerate() {
            if i >= MAX_ENTRIES {
                partial = true;
                break;
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let Some(name) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            // Only offer paths the existing mention parser can round-trip.
            if name.trim() != name
                || name.starts_with('~')
                || name.contains(char::is_control)
                || name.contains(':')
                || name.len() > 1024
                || crate::mention::is_image_path(entry.path())
            {
                continue;
            }
            bytes += name.len();
            if bytes > MAX_BYTES {
                partial = true;
                break;
            }
            files.push(name.replace(std::path::MAIN_SEPARATOR, "/"));
        }
        Self {
            root: root.into(),
            scanned: Instant::now(),
            files,
            partial,
        }
    }

    fn matches(&self, query: &str) -> Suggestions {
        let pattern = Pattern::new(
            query,
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut buffer = Vec::new();
        let mut ranked: Vec<_> = self
            .files
            .iter()
            .filter_map(|path| {
                let score = pattern.score(Utf32Str::new(path, &mut buffer), &mut matcher)?;
                Some((std::cmp::Reverse(score), path.len(), path))
            })
            .collect();
        let partial = self.partial || ranked.len() > LIMIT;
        if ranked.len() > LIMIT {
            ranked.select_nth_unstable(LIMIT);
            ranked.truncate(LIMIT);
        }
        ranked.sort_unstable();
        Suggestions {
            files: ranked
                .into_iter()
                .map(|(_, _, path)| path.to_owned())
                .collect(),
            partial,
        }
    }
}
