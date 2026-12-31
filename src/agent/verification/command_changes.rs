//! What one shell command did to the project, as diffs a person can review.
//! The edit tools know both sides of a change. For a command, the text from
//! before it ran has to be kept or fetched from Git.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::io::AsyncWriteExt;

use super::workspace::{
    WorkspaceCapture, WorktreeSnapshot, capture_worktree_snapshot,
    capture_worktree_snapshot_including, change_stamp, git_stdout, open_project_file, settled,
};
use crate::diff::{FileDiff, build_deleted_file_diff, build_file_diff};

/// Larger files are named without a diff.
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Most text kept from before a command. Files past it are named only.
const MAX_BASELINE_BYTES: usize = 8 * 1024 * 1024;
/// Most files and diff text recorded for one command: every surface loads it
/// with the chat, so a formatter over a whole repository must stay small.
const MAX_DIFF_FILES: usize = 100;
const MAX_DIFF_BYTES: usize = 512 * 1024;
/// Kind and line numbers stored with every line, however short.
const LINE_OVERHEAD: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
enum FileText {
    Missing,
    Text(Arc<str>),
    /// Binary, too large, not a regular file, or unreadable.
    Unavailable,
}

impl FileText {
    fn read(root: &Path, path: &Path) -> Self {
        use std::io::Read;

        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::Missing,
            Err(_) => return Self::Unavailable,
        };
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            return Self::Unavailable;
        }
        // A command can replace an ancestor of a retained path with a link.
        let Ok(file) = open_project_file(root, path) else {
            return Self::Unavailable;
        };
        let mut bytes = Vec::new();
        match file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes) {
            Ok(len) if len as u64 <= MAX_FILE_BYTES => Self::from_bytes(bytes),
            _ => Self::Unavailable,
        }
    }

    fn from_bytes(bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            // Git holds a pointer in place of a large file's content.
            Ok(text)
                if !text.contains('\0')
                    && !text.starts_with("version https://git-lfs.github.com/spec/") =>
            {
                Self::Text(text.into())
            }
            _ => Self::Unavailable,
        }
    }
}

/// Texts read before earlier commands, reused while a file stays untouched.
#[derive(Debug, Clone, Default)]
pub(in crate::agent) struct FileTextCache(Arc<Mutex<HashMap<PathBuf, (String, FileText)>>>);

impl FileTextCache {
    fn read_all(&self, root: &Path, paths: Vec<String>) -> BTreeMap<String, FileText> {
        // Use the canonical spelling also used by the bounded file opener.
        let canonical = root.canonicalize().ok();
        let root = canonical.as_deref().unwrap_or(root);
        let mut known = self
            .0
            .lock()
            .map(|mut known| std::mem::take(&mut *known))
            .unwrap_or_default();
        let mut current = HashMap::new();
        let mut left = MAX_BASELINE_BYTES;
        let mut texts = BTreeMap::new();
        for relative in paths {
            let path = root.join(&relative);
            let metadata = std::fs::symlink_metadata(&path).ok();
            let stamp = metadata.as_ref().map(change_stamp);
            let text = match known.remove(&path) {
                Some((seen, text)) if stamp.as_ref() == Some(&seen) => text,
                _ if metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.len() > left as u64) =>
                {
                    FileText::Unavailable
                }
                _ => FileText::read(root, &path),
            };
            let text = match text {
                FileText::Text(content) if content.len() > left => FileText::Unavailable,
                text => text,
            };
            if let FileText::Text(content) = &text {
                left -= content.len();
                if let (Some(stamp), Some(metadata)) = (stamp, &metadata)
                    && settled(metadata)
                {
                    current.insert(path, (stamp, text.clone()));
                }
            }
            texts.insert(relative, text);
        }
        if let Ok(mut known) = self.0.lock() {
            *known = current;
        }
        texts
    }
}

/// The project as it was before a command.
#[derive(Debug)]
pub(in crate::agent) struct CommandBaseline {
    capture: WorkspaceCapture,
    snapshot: WorktreeSnapshot,
    /// Text of the files in `snapshot`.
    texts: BTreeMap<String, FileText>,
    /// Commit that holds every file Git did not list as changed.
    head: Option<String>,
}

/// Files that differ from a [`CommandBaseline`].
#[derive(Debug, Default)]
pub(in crate::agent) struct CommandChanges {
    pub(in crate::agent) paths: Vec<String>,
    /// Diffs of the files in `paths` that can be shown, within the limits.
    pub(in crate::agent) diff: Option<FileDiff>,
}

impl CommandBaseline {
    /// `None` when the project cannot be read or is too large.
    pub(in crate::agent) async fn capture(
        root: &Path,
        capture: WorkspaceCapture,
        cache: &FileTextCache,
    ) -> Option<Self> {
        let snapshot = capture_worktree_snapshot(root, capture).await?;
        let head = match snapshot.source() {
            WorkspaceCapture::Git => git_stdout(root, &["rev-parse", "--verify", "HEAD"])
                .await
                .ok()
                .map(|head| head.trim().to_string()),
            WorkspaceCapture::FilesOnly => None,
        };
        let (cache, folder, paths) = (cache.clone(), root.to_path_buf(), snapshot.paths());
        let texts = tokio::task::spawn_blocking(move || cache.read_all(&folder, paths))
            .await
            .unwrap_or_default();
        Some(Self {
            capture,
            snapshot,
            texts,
            head,
        })
    }

    /// Paths that changed since the baseline.
    pub(in crate::agent) async fn changed_paths(&self, root: &Path) -> Vec<String> {
        capture_worktree_snapshot_including(root, &self.snapshot.paths(), self.capture)
            .await
            .map(|current| self.snapshot.changed_paths(&current))
            .unwrap_or_default()
    }

    /// What changed since the baseline, with secrets masked.
    pub(in crate::agent) async fn changes(&self, root: &Path) -> CommandChanges {
        let paths = self.changed_paths(root).await;
        let shown = paths
            .iter()
            .filter(|path| !crate::tool::names_credentials(&path.to_ascii_lowercase()))
            .take(MAX_DIFF_FILES)
            .cloned()
            .collect::<Vec<_>>();
        if shown.is_empty() {
            return CommandChanges { paths, diff: None };
        }
        let unlisted = shown
            .iter()
            .filter(|path| !self.snapshot.contains(path))
            .cloned()
            .collect::<Vec<_>>();
        let mut before = match &self.head {
            Some(head) => committed_texts(root, head, &unlisted).await,
            // Every existing file was listed, so these are new.
            None => unlisted
                .into_iter()
                .map(|path| (path, FileText::Missing))
                .collect(),
        };
        for path in &shown {
            if let Some(text) = self.texts.get(path) {
                before.insert(path.clone(), text.clone());
            }
        }
        let root = root.to_path_buf();
        let diff = tokio::task::spawn_blocking(move || diff_files(&root, before))
            .await
            .unwrap_or_default();
        CommandChanges { paths, diff }
    }
}

fn diff_files(root: &Path, before: BTreeMap<String, FileText>) -> Option<FileDiff> {
    let canonical = root.canonicalize().ok();
    let root = canonical.as_deref().unwrap_or(root);
    let mut left = MAX_DIFF_BYTES;
    let mut files = Vec::new();
    for (path, before) in before {
        let after = FileText::read(root, &root.join(&path));
        let diff = match (before, after) {
            (FileText::Missing, FileText::Text(new)) => build_file_diff(path, None, &new),
            (FileText::Text(old), FileText::Missing) => build_deleted_file_diff(path, &old),
            (FileText::Text(old), FileText::Text(new)) if old != new => {
                build_file_diff(path, Some(&old), &new)
            }
            _ => continue,
        };
        let size = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| line.content.len() + LINE_OVERHEAD)
            .sum::<usize>();
        if size > left {
            continue;
        }
        left -= size;
        files.push(diff);
    }
    let mut diff = FileDiff::from_files(files)?;
    diff.redact_secrets();
    Some(diff)
}

/// Text of project files as committed in `head`. Reads objects only, so no
/// filter or diff driver from the repository runs.
async fn committed_texts(root: &Path, head: &str, paths: &[String]) -> BTreeMap<String, FileText> {
    let (asked, unusable): (Vec<&String>, Vec<&String>) =
        paths.iter().partition(|path| !path.contains('\n'));
    let mut texts = unusable
        .into_iter()
        .map(|path| (path.clone(), FileText::Unavailable))
        .collect::<BTreeMap<_, _>>();
    if asked.is_empty() {
        return texts;
    }
    let names = asked
        .iter()
        .map(|path| format!("{head}:./{path}\n"))
        .collect::<String>();
    let sizes = cat_file(root, "--batch-check", names)
        .await
        .unwrap_or_default();
    let sizes = String::from_utf8_lossy(&sizes);
    let mut lines = sizes.lines();
    let mut objects = Vec::new();
    for path in asked {
        let line = lines.next().unwrap_or_default();
        let text = match line.split(' ').collect::<Vec<_>>()[..] {
            [object, "blob", size] => {
                if size.parse::<u64>().is_ok_and(|size| size <= MAX_FILE_BYTES) {
                    objects.push((path, object));
                }
                FileText::Unavailable
            }
            _ if line.ends_with(" missing") => FileText::Missing,
            _ => FileText::Unavailable,
        };
        texts.insert(path.clone(), text);
    }
    if objects.is_empty() {
        return texts;
    }
    let names = objects
        .iter()
        .map(|(_, object)| format!("{object}\n"))
        .collect::<String>();
    let output = cat_file(root, "--batch", names).await.unwrap_or_default();
    let mut rest = output.as_slice();
    for (path, _) in objects {
        let Some((content, after)) = next_object(rest) else {
            break;
        };
        texts.insert(path.clone(), FileText::from_bytes(content.to_vec()));
        rest = after;
    }
    texts
}

/// Split the first `<object> blob <size>\n<content>\n` entry off `output`.
fn next_object(output: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = output.iter().position(|byte| *byte == b'\n')?;
    let header = std::str::from_utf8(&output[..end]).ok()?;
    let size = header.rsplit(' ').next()?.parse::<usize>().ok()?;
    let content = &output[end + 1..];
    Some((content.get(..size)?, content.get(size + 1..)?))
}

async fn cat_file(root: &Path, mode: &str, input: String) -> std::io::Result<Vec<u8>> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(["cat-file", mode])
        .current_dir(root)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    crate::process_group::configure(&mut command);
    let mut child = command.spawn()?;
    let mut guard = crate::process_group::ProcessGroupGuard::new(child.id());
    let stdin = child.stdin.take();
    let write = async move {
        if let Some(mut stdin) = stdin {
            // A failed write shows up as missing output.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    };
    let ((), output) = tokio::join!(write, child.wait_with_output());
    guard.disarm();
    Ok(output?.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::DiffLineKind;

    fn git(root: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(root)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    async fn baseline(root: &Path, capture: WorkspaceCapture) -> CommandBaseline {
        CommandBaseline::capture(root, capture, &FileTextCache::default())
            .await
            .expect("baseline")
    }

    /// `status path: -removed +added` for every recorded file.
    fn summary(changes: &CommandChanges) -> Vec<String> {
        changes
            .diff
            .iter()
            .flat_map(FileDiff::files)
            .map(|file| {
                let lines = |kind| {
                    file.hunks
                        .iter()
                        .flat_map(|hunk| &hunk.lines)
                        .filter(|line| line.kind == kind)
                        .map(|line| line.content.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                };
                format!(
                    "{:?} {}: -{} +{}",
                    file.status,
                    file.path,
                    lines(DiffLineKind::Removed),
                    lines(DiffLineKind::Added)
                )
            })
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_replaced_directory_never_supplies_external_text_to_a_command_diff() {
        for capture in [WorkspaceCapture::Git, WorkspaceCapture::FilesOnly] {
            let root = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            git(root.path(), &["init", "-q"]);
            let folder = root.path().join("src");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("before.py"), "local").unwrap();
            std::fs::write(outside.path().join("before.py"), "outside").unwrap();
            let before = baseline(root.path(), capture).await;
            std::fs::rename(&folder, root.path().join("moved")).unwrap();
            std::os::unix::fs::symlink(outside.path(), &folder).unwrap();

            let changes = before.changes(root.path()).await;
            assert!(changes.paths.iter().any(|path| path == "src/before.py"));
            assert!(
                summary(&changes)
                    .iter()
                    .all(|line| !line.contains("outside"))
            );
            let cached =
                FileTextCache::default().read_all(root.path(), vec!["src/before.py".into()]);
            assert_eq!(cached["src/before.py"], FileText::Unavailable);
        }
    }

    #[tokio::test]
    async fn output_bonsai_saved_is_not_a_change_but_other_files_beside_it_are() {
        use crate::tool::saved_output::{FOLDER, IGNORE_FILE, IGNORE_RULES};

        for (repository, capture) in [
            (true, WorkspaceCapture::Git),
            (true, WorkspaceCapture::FilesOnly),
            (false, WorkspaceCapture::FilesOnly),
        ] {
            let project = tempfile::tempdir().unwrap();
            let root = project.path();
            if repository {
                git(root, &["init", "-q"]);
            }
            std::fs::write(root.join("app.py"), "one\n").unwrap();
            let before = baseline(root, capture).await;
            std::fs::create_dir_all(root.join(FOLDER)).unwrap();
            std::fs::write(root.join(IGNORE_FILE), IGNORE_RULES).unwrap();
            std::fs::write(root.join(FOLDER).join("bash_1_2_3.txt"), "long\n").unwrap();
            assert_eq!(before.changed_paths(root).await, Vec::<String>::new());

            std::fs::write(root.join(".bonsai/config.toml"), "[tools]\n").unwrap();
            assert_eq!(before.changed_paths(root).await, [".bonsai/config.toml"]);
        }
    }

    #[tokio::test]
    async fn both_captures_show_what_a_command_did_to_each_file() {
        for capture in [WorkspaceCapture::Git, WorkspaceCapture::FilesOnly] {
            let repository = tempfile::tempdir().expect("temp repository");
            let root = repository.path().join("app");
            std::fs::create_dir_all(&root).expect("project folder");
            for name in ["clean.py", "dirty.py", "gone.py", "restored.py"] {
                std::fs::write(root.join(name), "one\n").expect("source");
            }
            git(repository.path(), &["init", "-q"]);
            git(repository.path(), &["add", "."]);
            git(repository.path(), &["commit", "-qm", "initial"]);
            std::fs::write(root.join("dirty.py"), "two\n").expect("earlier edit");
            std::fs::write(root.join("notes.py"), "draft\n").expect("untracked");
            std::fs::remove_file(root.join("restored.py")).expect("earlier delete");
            let before = baseline(&root, capture).await;

            for name in ["clean.py", "dirty.py", "notes.py"] {
                std::fs::write(root.join(name), "three\n").expect("command edit");
            }
            std::fs::write(root.join("new.py"), "new\n").expect("command file");
            std::fs::write(root.join("restored.py"), "one\n").expect("restore");
            std::fs::remove_file(root.join("gone.py")).expect("command delete");
            // The old text must come from the commit the command started at.
            git(repository.path(), &["add", "app/new.py"]);
            git(repository.path(), &["commit", "-qm", "during the command"]);

            let changes = before.changes(&root).await;
            let mut expected = vec![
                "Modified clean.py: -one +three",
                "Modified dirty.py: -two +three",
                "Deleted gone.py: -one +",
                "Created new.py: - +new",
                "Modified notes.py: -draft +three",
                "Created restored.py: - +one",
            ];
            if capture == WorkspaceCapture::Git {
                // Git no longer lists a file that was committed meanwhile.
                expected.remove(3);
            }
            assert_eq!(summary(&changes), expected, "{capture:?}");
        }
    }

    #[tokio::test]
    async fn files_that_must_not_or_cannot_be_shown_are_only_named() {
        let root = tempfile::tempdir().expect("temp project");
        let root = root.path();
        let before = baseline(root, WorkspaceCapture::FilesOnly).await;
        let token = format!("ghp_{}", "a".repeat(40));
        std::fs::write(root.join(".env"), "PASSWORD=hunter2\n").expect("credentials");
        std::fs::write(root.join("image.bin"), [0, 159, 146, 150]).expect("binary");
        std::fs::write(root.join("huge.txt"), "x\n".repeat(200_000)).expect("large");
        std::fs::write(root.join("config.py"), format!("key = '{token}'\n")).expect("secret");

        let changes = before.changes(root).await;
        assert_eq!(
            changes.paths,
            [".env", "config.py", "huge.txt", "image.bin"]
        );
        let shown = summary(&changes);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(shown[0].starts_with("Created config.py"), "{shown:?}");
        assert!(!shown[0].contains(&token), "{shown:?}");
    }

    #[tokio::test]
    async fn one_command_records_a_bounded_amount_of_diff() {
        let root = tempfile::tempdir().expect("temp project");
        let root = root.path();
        let before = baseline(root, WorkspaceCapture::FilesOnly).await;
        for index in 0..MAX_DIFF_FILES + 20 {
            let text = format!("{}\n", "x".repeat(20 * 1024));
            std::fs::write(root.join(format!("{index:03}.txt")), text).expect("file");
        }
        let changes = before.changes(root).await;
        assert_eq!(changes.paths.len(), MAX_DIFF_FILES + 20);
        assert_eq!(
            changes.diff.expect("diff").file_count(),
            MAX_DIFF_BYTES / (20 * 1024)
        );

        // Many short lines cost more than their text.
        let before = baseline(root, WorkspaceCapture::FilesOnly).await;
        for index in 0..20 {
            std::fs::write(root.join(format!("{index:03}.txt")), "x\n".repeat(1_500))
                .expect("file");
        }
        let changes = before.changes(root).await;
        assert_eq!(
            changes.diff.expect("diff").file_count(),
            MAX_DIFF_BYTES / (1_500 * (1 + LINE_OVERHEAD) + 20 * 1024 + LINE_OVERHEAD)
        );
    }

    #[tokio::test]
    async fn cached_text_is_replaced_when_the_file_changes() {
        let root = tempfile::tempdir().expect("temp project");
        let root = root.path();
        let path = root.join("a.txt");
        let write = |text: &str| std::fs::write(&path, text).expect("write");
        let cache = FileTextCache::default();
        for (old, new) in [("one\n", "two\n"), ("six\n", "ten\n")] {
            write(old);
            // Reuse needs a trusted change time old enough to have settled.
            tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
            let before = CommandBaseline::capture(root, WorkspaceCapture::FilesOnly, &cache)
                .await
                .expect("baseline");
            assert_eq!(
                cache.0.lock().expect("cache").len(),
                usize::from(cfg!(unix))
            );
            write(new);
            let changes = before.changes(root).await;
            assert_eq!(
                summary(&changes),
                [format!("Modified a.txt: -{} +{}", old.trim(), new.trim())]
            );
        }
    }

    #[tokio::test]
    async fn a_file_with_a_restored_date_is_not_remembered() {
        let root = tempfile::tempdir().expect("temp project");
        let path = root.path().join("a.txt");
        std::fs::write(&path, "one\n").expect("write");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(std::time::UNIX_EPOCH))
            .expect("restore an old date");
        let cache = FileTextCache::default();
        CommandBaseline::capture(root.path(), WorkspaceCapture::FilesOnly, &cache)
            .await
            .expect("baseline");
        assert!(cache.0.lock().expect("cache").is_empty());
    }
}
