use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ignore::gitignore::{Gitignore, GitignoreBuilder};

const RESPECT_GITIGNORE_ENV: &str = "BONSAI_RESPECT_GITIGNORE";

fn env_flag_enabled(var: &str, default: bool) -> bool {
    std::env::var(var)
        .map(|value| value != "false" && value != "0")
        .unwrap_or(default)
}

/// Whether a search tool should honor `.gitignore` files.
///
/// The tool-specific variable wins over the shared
/// `BONSAI_RESPECT_GITIGNORE` setting. Both default to enabled.
pub(crate) fn respect_gitignore(tool_override_env: &str) -> bool {
    let shared = env_flag_enabled(RESPECT_GITIGNORE_ENV, true);
    env_flag_enabled(tool_override_env, shared)
}

pub(crate) fn build_gitignore(project_root: &Path, search_path: &Path) -> Option<Gitignore> {
    let mut builder = GitignoreBuilder::new(project_root);
    let search_dir = if search_path.is_dir() {
        search_path
    } else {
        search_path.parent().unwrap_or(search_path)
    };
    let mut dirs = Vec::new();
    let mut current = search_dir;
    while current.starts_with(project_root) {
        dirs.push(current.to_path_buf());
        if current == project_root {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    if dirs.first().map(PathBuf::as_path) != Some(project_root) {
        dirs.push(project_root.to_path_buf());
    }
    dirs.reverse();
    for dir in dirs {
        builder.add(dir.join(".gitignore"));
    }
    builder.build().ok()
}

/// What a blocking file walk needs from a resolved search root, owned so it can
/// move into a `spawn_blocking` closure.
#[derive(Debug)]
pub(crate) struct WalkContext {
    pub(crate) walk_root: PathBuf,
    /// The project, or the folder opened for reading. Ignore rules and the
    /// credential check start here.
    pub(crate) root: PathBuf,
    pub(crate) glob_base: PathBuf,
    /// `None` when ignore rules are off.
    pub(crate) gitignore: Option<Gitignore>,
    respect_gitignore: bool,
    shown_under: PathBuf,
}

impl WalkContext {
    pub(crate) fn new(root: &super::ExistingProjectPath, respect_gitignore: bool) -> Self {
        let walk_root = root.canonical_path().to_path_buf();
        Self {
            gitignore: respect_gitignore
                .then(|| build_gitignore(root.canonical_root(), &walk_root))
                .flatten(),
            walk_root,
            root: root.canonical_root().to_path_buf(),
            glob_base: root.relative_base_for_file_or_directory().to_path_buf(),
            respect_gitignore,
            shown_under: root.shown_under().to_path_buf(),
        }
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = ProjectFile> + '_ {
        walk_project_files(
            &self.walk_root,
            &self.root,
            self.gitignore.as_ref(),
            self.respect_gitignore,
            &self.root,
        )
    }

    /// The path to show for a file, which has to work as an argument again.
    pub(crate) fn shown(&self, relative: &Path) -> PathBuf {
        crate::util::paths::shown(&self.shown_under.join(relative))
    }
}

pub(crate) fn is_hidden_path(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str().to_string_lossy().starts_with('.'))
}

/// Whether a walkdir entry is visible (not hidden and not gitignored).
/// Directories matched by gitignore are pruned so the walker never enters
/// them, saving the IO cost of enumerating build artifacts.
///
/// `gitignore_root` is the path that gitignore patterns are relative to
/// (the project root). The entry's path is stripped against this root before
/// matching — not against `search_root`, which may be a subdirectory.
///
/// This is a best-effort directory pruning optimisation. Callers must still
/// apply their own exact gitignore checks with the correct path base because
/// a directory entry that passes the walk filter may still be gitignored at
/// a more specific depth (e.g. `src/generated/` when walking from `src/`).
pub(crate) fn is_visible_walk_entry(
    entry: &walkdir::DirEntry,
    search_root: &Path,
    gitignore_root: &Path,
    gitignore: Option<&Gitignore>,
    respect_gitignore: bool,
) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    let relative = entry
        .path()
        .strip_prefix(search_root)
        .unwrap_or(entry.path());
    if is_hidden_path(relative) {
        return false;
    }
    if respect_gitignore && let Some(gi) = gitignore {
        let is_dir = entry.file_type().is_dir();
        // Compute the path relative to the project root so gitignore
        // patterns (which are always root-relative) match correctly even
        // when walk_root is a subdirectory.
        let git_relative = entry
            .path()
            .strip_prefix(gitignore_root)
            .unwrap_or(entry.path());
        if gi.matched(git_relative, is_dir).is_ignore() {
            return false;
        }
    }
    true
}

pub(crate) fn is_hidden_or_gitignored(
    path: &Path,
    gitignore: Option<&Gitignore>,
    respect_gitignore: bool,
) -> bool {
    is_hidden_or_gitignored_kind(path, gitignore, respect_gitignore, false)
}

/// Like [`is_hidden_or_gitignored`] but takes whether `path` is a directory, so
/// directory-only ignore patterns (e.g. `target/`) match correctly. Directory
/// listings need this; the file-only search walkers can use the `false` wrapper.
pub(crate) fn is_hidden_or_gitignored_kind(
    path: &Path,
    gitignore: Option<&Gitignore>,
    respect_gitignore: bool,
    is_dir: bool,
) -> bool {
    is_hidden_path(path)
        || (respect_gitignore
            && gitignore.is_some_and(|gitignore| gitignore.matched(path, is_dir).is_ignore()))
}

/// A regular file discovered while walking the project tree.
pub(crate) struct ProjectFile {
    /// Absolute path on disk, suitable for reading.
    pub absolute: PathBuf,
    /// Path relative to the strip base, suitable for display and pattern matching.
    pub relative: PathBuf,
}

/// Walk `walk_root` for regular files, pruning hidden and gitignored
/// directories from traversal, never following symlinks, and yielding each
/// file with its path made relative to `strip_base`.
///
/// `gitignore` and `respect_gitignore` control directory-level pruning:
/// gitignored directories (e.g. `target/`) are never entered, saving the
/// IO cost of enumerating thousands of build artifacts. `gitignore_root` is
/// the path that gitignore patterns are relative to (the project root); it
/// must be the same root that was passed to [`build_gitignore`]. Callers
/// that already build a [`Gitignore`] should pass it here; pass
/// `(None, false, &Path)` to skip.
///
/// Callers must still apply their own exact gitignore checks downstream —
/// this pruning is best-effort (see [`is_visible_walk_entry`]).
///
/// For directory searches `walk_root` and `strip_base` are the same
/// directory; for single-file searches `strip_base` is the file's parent
/// so the relative path keeps the file name.
pub(crate) fn walk_project_files<'g>(
    walk_root: &Path,
    strip_base: &Path,
    gitignore: Option<&'g Gitignore>,
    respect_gitignore: bool,
    gitignore_root: &Path,
) -> impl Iterator<Item = ProjectFile> + 'g {
    let walk_root = walk_root.to_path_buf();
    let strip_base = strip_base.to_path_buf();
    let gitignore_root = gitignore_root.to_path_buf();
    walkdir::WalkDir::new(&walk_root)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(move |entry| {
            is_visible_walk_entry(
                entry,
                &walk_root,
                &gitignore_root,
                gitignore,
                respect_gitignore,
            )
        })
        .filter_map(move |entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if !entry.file_type().is_file() {
                return None;
            }
            let relative = path.strip_prefix(&strip_base).ok()?.to_path_buf();
            Some(ProjectFile {
                absolute: path.to_path_buf(),
                relative,
            })
        })
}

/// Compile an optional user-supplied glob, falling back to `default` when the
/// caller did not provide one. Returns `Ok(None)` only when both are absent, so
/// callers with a required pattern can `expect` a `Some`.
///
/// Centralizes the identical "compile glob with a friendly error" block that
/// previously lived in glob/grep/symbol_search.
pub(crate) fn compile_glob(
    pattern: Option<&str>,
    default: Option<&str>,
) -> Result<Option<glob::Pattern>> {
    match pattern.or(default) {
        Some(pattern) => {
            Ok(Some(glob::Pattern::new(pattern).with_context(|| {
                format!("Invalid glob pattern: {pattern}")
            })?))
        }
        None => Ok(None),
    }
}

/// Reject a zero limit with the shared error message used by every search tool.
pub(crate) fn ensure_limit_nonzero(limit: usize) -> Result<()> {
    if limit == 0 {
        anyhow::bail!("limit must be greater than 0");
    }
    Ok(())
}

/// Reject an empty required pattern with the shared error message used by glob
/// and grep.
pub(crate) fn ensure_pattern_present(pattern: &str) -> Result<()> {
    if pattern.is_empty() {
        anyhow::bail!("pattern is required");
    }
    Ok(())
}

/// Build the standard truncation notice appended when results are capped.
///
/// When `total` is known (all matches were collected before truncating) the
/// message reports "showing X of Y"; otherwise it reports "showing first X" for
/// tools that stop walking as soon as the limit is reached. Shares the bracketed
/// footer vocabulary with [`crate::tool::output::cap_text`]; the returned string
/// includes its own leading blank line so callers can `push_str` it directly.
pub(crate) fn format_truncation(limit: usize, total: Option<usize>) -> String {
    let body = match total {
        Some(total) => format!("showing {limit} of {total} matches. Try a more specific filter."),
        None => format!("showing first {limit} matches. Try a more specific filter."),
    };
    crate::tool::output::truncation_note(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOL_OVERRIDE_ENV: &str = "BONSAI_TEST_RESPECT_GITIGNORE";

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, "x").unwrap();
    }

    #[test]
    fn walk_yields_files_relative_to_strip_base() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        touch(&root.join("a.txt"));
        touch(&root.join("nested/b.txt"));

        let mut relatives: Vec<String> = walk_project_files(root, root, None, false, root)
            .map(|f| f.relative.to_string_lossy().replace('\\', "/"))
            .collect();
        relatives.sort();
        assert_eq!(relatives, vec!["a.txt", "nested/b.txt"]);
    }

    #[test]
    fn walk_skips_hidden_and_directories() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        touch(&root.join("visible.txt"));
        touch(&root.join(".hidden/secret.txt"));
        std::fs::create_dir_all(root.join("emptydir")).unwrap();

        let relatives: Vec<String> = walk_project_files(root, root, None, false, root)
            .map(|f| f.relative.to_string_lossy().to_string())
            .collect();
        assert_eq!(relatives, vec!["visible.txt"]);
    }

    #[test]
    #[cfg(unix)]
    fn walk_skips_file_and_directory_symlinks_even_at_the_root() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        let outside = tempfile::TempDir::new().unwrap();
        let target = outside.path().join("target");
        touch(&target);
        std::os::unix::fs::symlink(&target, root.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("dir")).unwrap();
        for path in [root.to_path_buf(), root.join("link"), root.join("dir")] {
            assert_eq!(
                walk_project_files(&path, root, None, false, root).count(),
                0
            );
        }
    }

    #[test]
    fn walk_single_file_keeps_name_via_parent_strip_base() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        let file = root.join("only.txt");
        touch(&file);

        let files: Vec<ProjectFile> = walk_project_files(&file, root, None, false, root).collect();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative.to_string_lossy(), "only.txt");
        assert_eq!(files[0].absolute, file);
    }

    #[test]
    fn walk_nonexistent_root_yields_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert_eq!(
            walk_project_files(&missing, &missing, None, false, &missing).count(),
            0
        );
    }

    #[test]
    fn gitignore_includes_parent_and_scoped_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "src/generated.rs\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/.gitignore"), "local.rs\n").unwrap();

        let gitignore = build_gitignore(root, &root.join("src")).unwrap();

        assert!(gitignore.matched("src/generated.rs", false).is_ignore());
        assert!(gitignore.matched("src/local.rs", false).is_ignore());
        assert!(!gitignore.matched("src/kept.rs", false).is_ignore());
    }

    #[test]
    fn gitignore_setting_uses_shared_default_and_tool_override() {
        crate::util::test_env::with_var(RESPECT_GITIGNORE_ENV, None::<&str>, || {
            crate::util::test_env::with_var(TOOL_OVERRIDE_ENV, None::<&str>, || {
                assert!(respect_gitignore(TOOL_OVERRIDE_ENV));
            });
        });

        crate::util::test_env::with_var(RESPECT_GITIGNORE_ENV, Some("false"), || {
            crate::util::test_env::with_var(TOOL_OVERRIDE_ENV, None::<&str>, || {
                assert!(!respect_gitignore(TOOL_OVERRIDE_ENV));
            });
            crate::util::test_env::with_var(TOOL_OVERRIDE_ENV, Some("true"), || {
                assert!(respect_gitignore(TOOL_OVERRIDE_ENV));
            });
        });

        crate::util::test_env::with_var(RESPECT_GITIGNORE_ENV, Some("true"), || {
            crate::util::test_env::with_var(TOOL_OVERRIDE_ENV, Some("0"), || {
                assert!(!respect_gitignore(TOOL_OVERRIDE_ENV));
            });
        });
    }

    #[test]
    fn compile_glob_prefers_pattern_then_default_then_none() {
        let from_pattern = compile_glob(Some("*.rs"), Some("**/*.md")).unwrap();
        assert!(from_pattern.unwrap().matches("lib.rs"));

        let from_default = compile_glob(None, Some("**/*.rs")).unwrap();
        assert!(from_default.unwrap().matches("src/lib.rs"));

        assert!(compile_glob(None, None).unwrap().is_none());
    }

    #[test]
    fn compile_glob_reports_invalid_pattern() {
        let err = compile_glob(Some("["), None).unwrap_err().to_string();
        assert!(err.contains("Invalid glob pattern"), "{err}");
    }

    #[test]
    fn ensure_limit_nonzero_rejects_zero() {
        assert!(ensure_limit_nonzero(0).is_err());
        assert!(ensure_limit_nonzero(1).is_ok());
    }

    #[test]
    fn ensure_pattern_present_rejects_empty() {
        assert!(ensure_pattern_present("").is_err());
        assert!(ensure_pattern_present("x").is_ok());
    }

    #[test]
    fn format_truncation_reports_total_when_known() {
        let with_total = format_truncation(2, Some(5));
        assert!(
            with_total.contains("showing 2 of 5 matches"),
            "{with_total}"
        );

        let without_total = format_truncation(2, None);
        assert!(
            without_total.contains("showing first 2 matches"),
            "{without_total}"
        );
    }
}
