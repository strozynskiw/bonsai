//! Byte-preserving snapshots and guarded reverse patches for regular files.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::agent::ContextMessageSnapshot;
use crate::protocol::{CommandOutputKind, TranscriptItem};
use crate::storage::{SessionId, Storage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RewindMode {
    Code,
    Conversation,
    Both,
}

/// A failed commit may already have changed files; callers must stop execution
/// until local recovery reconciles durable state and the working tree.
#[derive(Debug, thiserror::Error)]
#[error("Rewind may have restored code but could not commit its session state")]
pub(crate) struct RewindCommitFailure;

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct RewindOperationFailure(anyhow::Error);

impl RewindMode {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "code" => Some(Self::Code),
            "conversation" => Some(Self::Conversation),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    fn restores_code(self) -> bool {
        matches!(self, Self::Code | Self::Both)
    }
}

#[derive(Debug)]
pub(crate) struct RewoundSession {
    pub(crate) transcript: Vec<TranscriptItem>,
    pub(crate) conversation: Option<ContextMessageSnapshot>,
    pub(crate) episodes: crate::storage::CheckpointEpisodes,
    pub(crate) message: String,
    /// The message that was taken out of the conversation, ready to edit.
    pub(crate) prompt: Option<String>,
}

/// Read-only preview. Applying the rewind still repeats all guards under the
/// workspace lock, including checks for edits made after this preview.
pub(crate) async fn preview_rewind(
    storage: &Storage,
    session: SessionId,
    id: i64,
    root: &Path,
    transcript_len: usize,
    trust: crate::workspace_trust::WorkspaceTrust,
    mode: RewindMode,
) -> Result<String> {
    let checkpoints = storage.load_turn_checkpoints_from(session, id).await?;
    let first = checkpoints
        .first()
        .filter(|checkpoint| checkpoint.id == id)
        .context("This checkpoint is no longer available")?;
    let messages = if mode == RewindMode::Code {
        0
    } else {
        transcript_len
            .checked_sub(first.transcript_position)
            .context("The checkpoint's transcript position is no longer available")?
    };
    let files = if mode.restores_code() {
        ensure!(
            trust == crate::workspace_trust::WorkspaceTrust::Trusted,
            "Code rewind requires a trusted workspace. After granting trust, restart Bonsai and resume this session."
        );
        ensure!(
            checkpoints
                .iter()
                .all(|checkpoint| crate::util::paths::same_folder(&checkpoint.workspace, root)),
            "These checkpoints belong to a different worktree"
        );
        require_worktree(root).await?;
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let journals = checkpoints
                .into_iter()
                .map(|checkpoint| {
                    checkpoint
                        .workspace_journal
                        .context("A later turn did not finish saving its code checkpoint")
                })
                .collect::<Result<Vec<_>>>()?;
            WorkspaceJournal::range_rollback(&journals)?.preview_count(&root)
        })
        .await??
    } else {
        0
    };
    let scope = match mode {
        RewindMode::Code => "Code only",
        RewindMode::Conversation => "Conversation only",
        RewindMode::Both => "Code and conversation",
    };
    let entries = if messages == 1 { "entry" } else { "entries" };
    Ok(format!(
        "{scope} · {messages} transcript {entries} · {files} {}",
        file_noun(files)
    ))
}

pub(crate) async fn rewind_session(
    storage: &Storage,
    session: SessionId,
    id: i64,
    root: &Path,
    transcript: &[TranscriptItem],
    trust: crate::workspace_trust::WorkspaceTrust,
    mode: RewindMode,
) -> Result<RewoundSession> {
    let mut checkpoints = storage.load_turn_checkpoints_from(session, id).await?;
    let first = checkpoints
        .first()
        .filter(|checkpoint| checkpoint.id == id)
        .context("This checkpoint is no longer available")?;
    let conversation = if mode == RewindMode::Code {
        None
    } else {
        Some(first.conversation.clone())
    };
    let limit = if conversation.is_some() {
        ensure!(
            first.transcript_position <= transcript.len(),
            "The checkpoint's transcript position is no longer available"
        );
        first.transcript_position
    } else {
        transcript.len()
    };
    let episodes = if let Some(context) = conversation.as_ref() {
        storage
            .checkpoint_episodes(session, context, checkpoints[0].episodes.take())
            .await?
    } else {
        crate::storage::CheckpointEpisodes::default()
    };
    let restored_paths = if mode.restores_code() {
        ensure!(
            trust == crate::workspace_trust::WorkspaceTrust::Trusted,
            "Code rewind requires a trusted workspace. After granting trust, restart Bonsai and resume this session."
        );
        ensure!(
            checkpoints
                .iter()
                .all(|checkpoint| crate::util::paths::same_folder(&checkpoint.workspace, root)),
            "These checkpoints belong to a different worktree"
        );
        require_worktree(root).await?;
        let journals = checkpoints
            .iter_mut()
            .map(|checkpoint| {
                checkpoint
                    .workspace_journal
                    .take()
                    .context("A later turn did not finish saving its code checkpoint")
            })
            .collect::<Result<Vec<_>>>()?;
        let plan = WorkspaceJournal::range_rollback(&journals)?;
        Some(apply_locked(storage, root, session, &plan).await?)
    } else {
        None
    };
    let message = rewind_summary(restored_paths, conversation.is_some());
    let prompt = transcript
        .get(limit)
        .and_then(TranscriptItem::resendable_prompt)
        .map(str::to_string);
    let mut transcript = transcript[..limit].to_vec();
    transcript.push(TranscriptItem::CommandOutput {
        kind: CommandOutputKind::Status,
        text: message.clone(),
    });
    storage
        .save_rewound_session(
            session,
            id,
            &transcript,
            conversation.as_ref().map(|context| (context, &episodes)),
        )
        .await
        .map_err(|error| {
            if restored_paths.is_some_and(|paths| paths > 0) {
                error.context(RewindCommitFailure)
            } else {
                error
            }
        })?;
    Ok(RewoundSession {
        transcript,
        conversation,
        episodes,
        message,
        prompt,
    })
}
fn file_noun(count: usize) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

fn rewind_summary(restored_paths: Option<usize>, conversation_restored: bool) -> String {
    match restored_paths {
        Some(paths) if conversation_restored => {
            format!(
                "Rewound conversation and restored {paths} worktree {}.",
                file_noun(paths)
            )
        }
        Some(paths) => format!(
            "Rewound code and restored {paths} worktree {}.",
            file_noun(paths)
        ),
        None => "Rewound the conversation.".into(),
    }
}
async fn require_worktree(root: &Path) -> Result<()> {
    let output = rewind_git(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .await?;
    ensure!(
        output.status.success() && output.stdout == b"true\n",
        "Code rewind requires a Git worktree"
    );
    Ok(())
}
async fn apply_locked(
    storage: &Storage,
    root: &Path,
    session: SessionId,
    plan: &WorkspaceRollback<'_>,
) -> Result<usize> {
    let lock = storage.acquire_workspace_write_lock(root, session).await?;
    let restored = lock
        .run_while_held(async {
            plan.apply(root)
                .await
                .map_err(|error| RewindOperationFailure(error).into())
        })
        .await
        .map_err(|error| match error.downcast::<RewindOperationFailure>() {
            Ok(error) => error.0,
            Err(error) => error.context(RewindCommitFailure),
        });
    lock.release().await.context(RewindCommitFailure)?;
    restored
}

const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
#[cfg(test)]
const MAX_SNAPSHOT_PATHS: usize = 20_000;

tokio::task_local! {
    static ACTIVE_JOURNAL: RewindJournal;
}

/// Shared record of exact file images committed during one prompt.
#[derive(Debug, Clone, Default)]
pub(crate) struct RewindJournal(Arc<Mutex<WorkspaceJournal>>);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct WorkspaceJournal {
    before: WorkspaceCheckpoint,
    after: WorkspaceCheckpoint,
    paths: BTreeSet<String>,
    unavailable: Option<String>,
    #[serde(skip)]
    bytes: usize,
}

impl RewindJournal {
    pub(crate) async fn scope<T>(&self, future: impl std::future::Future<Output = T>) -> T {
        ACTIVE_JOURNAL.scope(self.clone(), future).await
    }

    /// Run `future` on files that are not the project's. A rewind must neither
    /// restore nor compare what it writes.
    pub(crate) async fn outside_project<T>(future: impl std::future::Future<Output = T>) -> T {
        let elsewhere = Self::default();
        if let Ok(mut journal) = elsewhere.0.lock() {
            journal.unavailable = Some("these files are in another checkout".to_owned());
        }
        elsewhere.scope(future).await
    }

    pub(crate) fn snapshot(&self) -> Result<WorkspaceJournal> {
        let journal = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Rewind journal is unavailable"))?;
        Ok(journal.clone())
    }
}

/// A preimage read before a guarded file commit. Recording uses the actual
/// committed payload so a concurrent editor cannot become the postimage.
#[derive(Debug)]
pub(crate) struct PendingMutation {
    journal: RewindJournal,
    root: std::path::PathBuf,
    path: String,
    before: Option<FileImage>,
    settled: bool,
}

impl PendingMutation {
    pub(crate) fn prepare(
        root: &Path,
        path: Option<&Path>,
        expected: Option<Option<&[u8]>>,
    ) -> Option<Self> {
        let journal = ACTIVE_JOURNAL.try_with(Clone::clone).ok()?;
        let (Some(path), Some(expected)) = (path.and_then(Path::to_str), expected) else {
            mark_unavailable("a tool changed an unguarded path");
            return None;
        };
        match read_image(root, path, MAX_SNAPSHOT_BYTES) {
            Ok(before) if before.as_ref().map(|image| image.bytes.as_slice()) == expected => {
                Some(Self {
                    journal,
                    root: root.to_path_buf(),
                    // Git and older checkpoints separate folders with a slash.
                    path: if cfg!(windows) {
                        path.replace('\\', "/")
                    } else {
                        path.to_string()
                    },
                    before,
                    settled: false,
                })
            }
            Ok(_) => {
                mark_unavailable(&format!("{path} changed while preparing a tool write"));
                None
            }
            Err(error) => {
                mark_unavailable(&format!("could not capture {path}: {error:#}"));
                None
            }
        }
    }

    pub(crate) fn committed(mut self, content: Option<&[u8]>) {
        self.settled = true;
        let Ok(mut journal) = self.journal.0.lock() else {
            return;
        };
        let after = if let Some(bytes) = content {
            let mode = match &self.before {
                Some(before) => before.mode,
                None => match crate::tool::open_checkpoint_file(&self.root, Path::new(&self.path))
                    .and_then(|file| {
                        Ok(file_mode(
                            &file.context("missing committed file")?.metadata()?,
                        ))
                    }) {
                    Ok(mode) => mode,
                    Err(error) => {
                        journal.unavailable = Some(format!(
                            "could not capture permissions of {}: {error:#}",
                            self.path
                        ));
                        return;
                    }
                },
            };
            Some(FileImage {
                bytes: bytes.to_vec(),
                mode,
            })
        } else {
            None
        };
        if self.before == after || journal.unavailable.is_some() {
            return;
        }
        let repeated = journal.paths.contains(&self.path);
        if repeated && journal.after.files.get(&self.path) != self.before.as_ref() {
            journal.unavailable = Some(format!("{} changed between tool writes", self.path));
            return;
        }
        let additional_bytes = if repeated {
            0
        } else {
            self.before.as_ref().map_or(0, |image| image.bytes.len())
        };
        let replaced_bytes = journal
            .after
            .files
            .get(&self.path)
            .map_or(0, |image| image.bytes.len());
        let bytes =
            journal.bytes - replaced_bytes + additional_bytes + content.map_or(0, <[u8]>::len);
        if bytes > MAX_SNAPSHOT_BYTES {
            journal.unavailable = Some("the turn exceeded the code checkpoint byte limit".into());
            return;
        }
        journal.bytes = bytes;
        if !repeated {
            if let Some(before) = self.before.take() {
                journal.before.files.insert(self.path.clone(), before);
            }
            journal.paths.insert(self.path.clone());
        }
        if let Some(after) = after {
            journal
                .after
                .files
                .insert(std::mem::take(&mut self.path), after);
        } else {
            journal.after.files.remove(&self.path);
        }
    }
}

impl Drop for PendingMutation {
    fn drop(&mut self) {
        if !self.settled
            && let Ok(mut journal) = self.journal.0.lock()
        {
            journal.unavailable.get_or_insert_with(|| {
                format!("a write to {} did not report its final state", self.path)
            });
        }
    }
}

pub(crate) fn journal_is_active() -> bool {
    ACTIVE_JOURNAL.try_with(|_| ()).is_ok()
}

pub(crate) fn mark_unavailable(reason: &str) {
    let _ = ACTIVE_JOURNAL.try_with(|journal| {
        if let Ok(mut journal) = journal.0.lock() {
            journal
                .unavailable
                .get_or_insert_with(|| reason.to_string());
        }
    });
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileImage {
    bytes: Vec<u8>,
    mode: u32,
}

/// Raw worktree bytes for Git-tracked and visible untracked paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkspaceCheckpoint {
    files: BTreeMap<String, FileImage>,
}

impl WorkspaceCheckpoint {
    /// Capture the paths Git sees under this root without invoking clean filters.
    ///
    /// # Errors
    ///
    /// Returns an error when the worktree is unavailable or a file cannot be
    /// safely captured within the snapshot limits.
    #[cfg(test)]
    pub(crate) async fn capture(root: &Path) -> Result<Self> {
        let output = crate::util::git::async_inspection_command(root)
            .args([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
                ".",
            ])
            .output()
            .await
            .context("Failed to list checkpoint paths")?;
        ensure!(
            output.status.success(),
            "A Git worktree is required for code rewind"
        );
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let paths = output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .collect::<BTreeSet<_>>();
            ensure!(
                paths.len() <= MAX_SNAPSHOT_PATHS,
                "Too many paths for a code checkpoint"
            );
            let mut files = BTreeMap::new();
            let mut remaining = MAX_SNAPSHOT_BYTES;
            for path in paths {
                let path = std::str::from_utf8(path).context("Non-UTF-8 checkpoint path")?;
                if let Some(image) = read_image(&root, path, remaining)? {
                    remaining -= image.bytes.len();
                    files.insert(path.to_string(), image);
                }
            }
            Ok(Self { files })
        })
        .await
        .context("Checkpoint capture did not complete")?
    }

    /// Plan a reverse patch limited to paths attributed to the agent.
    pub(crate) fn rollback_from<'a>(
        &'a self,
        after: &'a Self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> WorkspaceRollback<'a> {
        let paths = paths.into_iter().collect::<BTreeSet<_>>();
        let changes = paths
            .into_iter()
            .filter_map(|path| {
                let before = self.files.get(path);
                let after = after.files.get(path);
                (before != after).then_some((path, FileChange { before, after }))
            })
            .collect();
        WorkspaceRollback { changes }
    }
}

impl WorkspaceJournal {
    pub(crate) fn range_rollback(entries: &[Self]) -> Result<WorkspaceRollback<'_>> {
        let mut changes = BTreeMap::<&str, FileChange<'_>>::new();
        for entry in entries {
            if let Some(reason) = &entry.unavailable {
                bail!("Code rewind is unavailable because {reason}.");
            }
            for (path, change) in entry
                .before
                .rollback_from(&entry.after, entry.paths.iter().map(String::as_str))
                .changes
            {
                if let Some(prior) = changes.get_mut(path) {
                    ensure!(
                        prior.after == change.before,
                        "Rewind conflicts with an intervening edit in {path}."
                    );
                    prior.after = change.after;
                } else {
                    changes.insert(path, change);
                }
            }
        }
        Ok(WorkspaceRollback { changes })
    }
}

#[derive(Debug)]
struct FileChange<'a> {
    before: Option<&'a FileImage>,
    after: Option<&'a FileImage>,
}

/// Changes to reverse after checking the exact postimages against the worktree.
#[derive(Debug)]
pub(crate) struct WorkspaceRollback<'a> {
    changes: BTreeMap<&'a str, FileChange<'a>>,
}

impl WorkspaceRollback<'_> {
    fn preview_count(&self, root: &Path) -> Result<usize> {
        let mut count = 0;
        for (path, change) in &self.changes {
            let live = read_image(root, path, MAX_SNAPSHOT_BYTES)?;
            if live.as_ref() == change.before {
                continue;
            }
            ensure!(
                live.as_ref() == change.after,
                "Rewind conflicts with newer edits in {path}. No code was restored."
            );
            count += 1;
        }
        Ok(count)
    }

    /// Restore the selected files as one Git patch, leaving the index untouched.
    ///
    /// # Errors
    ///
    /// Refuses if any selected file diverged, a path is unsafe, or Git cannot
    /// apply the complete patch.
    pub(crate) async fn apply(&self, root: &Path) -> Result<usize> {
        let tmp = tempfile::tempdir().context("Failed to prepare rewind")?;
        let from = tmp.path().join("after");
        let to = tmp.path().join("before");
        std::fs::create_dir(&from)?;
        std::fs::create_dir(&to)?;
        // Git recreates files using 0666 or 0777 filtered by the process
        // umask. Refuse before applying if it would change Unix permissions.
        let creation_mode = |name, mode| -> Result<u32> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(mode);
            #[cfg(windows)]
            let _: u32 = mode;
            let probe = options.open(tmp.path().join(name))?;
            Ok(file_mode(&probe.metadata()?))
        };
        let regular_mode = creation_mode("regular-mode", 0o666)?;
        let executable_mode = creation_mode("executable-mode", 0o777)?;
        let mut conflicts = Vec::new();
        let mut pending = 0;
        for (path, change) in &self.changes {
            let live = read_image(root, path, MAX_SNAPSHOT_BYTES)
                .with_context(|| format!("Cannot rewind {path}"))?;
            if live.as_ref() == change.before {
                continue;
            }
            if live.as_ref() != change.after {
                conflicts.push(*path);
                continue;
            }
            if let Some(before) = change.before {
                let mode = if before.mode & 0o100 != 0 {
                    executable_mode
                } else {
                    regular_mode
                };
                ensure!(
                    before.mode == mode,
                    "Cannot safely restore the permissions of {path}."
                );
            }
            write_image(&to, path, change.before)?;
            write_image(&from, path, change.after)?;
            pending += 1;
        }
        ensure!(
            conflicts.is_empty(),
            "Rewind conflicts with newer edits in {}. No code was restored.",
            conflicts.join(", ")
        );
        if pending == 0 {
            return Ok(0);
        }
        Self::apply_patch(tmp.path(), root).await?;
        Ok(pending)
    }
    async fn apply_patch(tmp: &Path, root: &Path) -> Result<()> {
        let diff = rewind_git(tmp)
            .args([
                "-c",
                "core.attributesFile=/dev/null",
                "diff",
                "--no-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--binary",
                "--full-index",
                "--",
                "after",
                "before",
            ])
            .output()
            .await?;
        ensure!(
            diff.status.code() == Some(1),
            "Could not generate the rewind patch: {}",
            String::from_utf8_lossy(&diff.stderr)
        );
        let patch = tmp.join("rewind.patch");
        tokio::fs::write(&patch, diff.stdout).await?;
        let output = rewind_git(root)
            .arg("--work-tree")
            .arg(root)
            .args(["-c", "apply.ignoreWhitespace=no"])
            .args(["apply", "-p2", "--whitespace=nowarn", "--"])
            .arg(patch)
            .stdin(Stdio::null())
            .output()
            .await
            .context(RewindCommitFailure)?;
        if !output.status.success() {
            return Err(anyhow::anyhow!(
                "Rewind patch could not be applied: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .context(RewindCommitFailure));
        }
        Ok(())
    }
}

fn rewind_git(root: &Path) -> tokio::process::Command {
    let mut command = crate::util::git::async_inspection_command(root);
    command.kill_on_drop(true);
    // Git for Windows converts line endings by default. A checkpoint restores
    // the exact bytes.
    #[cfg(windows)]
    command.args(["-c", "core.autocrlf=false", "-c", "core.eol=lf"]);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
    ] {
        command.env_remove(key);
    }
    command
}

/// The permissions of a file as Git understands them.
#[cfg(unix)]
fn file_mode(metadata: &std::fs::Metadata) -> u32 {
    metadata.permissions().mode() & 0o7777
}

/// Windows has no such permissions, so every file counts as a regular one.
#[cfg(windows)]
fn file_mode(_metadata: &std::fs::Metadata) -> u32 {
    0o644
}

fn read_image(root: &Path, path: &str, max_bytes: usize) -> Result<Option<FileImage>> {
    let path = Path::new(path);
    ensure!(
        !path.as_os_str().is_empty()
            && path.components().all(|part| matches!(
                part, Component::Normal(part) if !part.to_string_lossy().eq_ignore_ascii_case(".git")
            )),
        "Unsafe checkpoint path {}",
        path.display()
    );
    let Some(file) = crate::tool::open_checkpoint_file(root, path)? else {
        return Ok(None);
    };
    let mode = file_mode(&file.metadata()?);
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= max_bytes,
        "Code checkpoint exceeds its byte limit"
    );
    Ok(Some(FileImage { bytes, mode }))
}

fn write_image(root: &Path, path: &str, image: Option<&FileImage>) -> Result<()> {
    if let Some(image) = image {
        let target = root.join(path);
        let parent = target.parent().context("Checkpoint path has no parent")?;
        std::fs::create_dir_all(parent)?;
        std::fs::write(&target, &image.bytes)?;
        #[cfg(unix)]
        if image.mode & 0o100 != 0 {
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let output = crate::util::git::inspection_command(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn rewind_counts_files_in_singular_and_plural() {
        assert!(rewind_summary(Some(1), true).ends_with("1 worktree file."));
        assert!(rewind_summary(Some(0), false).ends_with("0 worktree files."));
        assert!(rewind_summary(Some(2), false).ends_with("2 worktree files."));
    }

    #[tokio::test]
    async fn rewind_preserves_dirty_baseline_unrelated_edits_and_index() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        git(root, &["init"]);
        std::fs::write(root.join("tracked.txt"), "staged\r\n").unwrap();
        std::fs::write(root.join("untouched.txt"), "original\n").unwrap();
        git(root, &["add", "--", "tracked.txt", "untouched.txt"]);
        std::fs::write(root.join("tracked.txt"), "dirty before prompt\r\n").unwrap();
        std::fs::write(root.join("draft.bin"), [0, 1, 2, 255]).unwrap();
        let before = WorkspaceCheckpoint::capture(root).await.unwrap();

        std::fs::write(root.join("tracked.txt"), "agent changed tracked\r\n").unwrap();
        std::fs::remove_file(root.join("draft.bin")).unwrap();
        std::fs::write(root.join("created.rs"), "agent wrote this\n").unwrap();
        let after = WorkspaceCheckpoint::capture(root).await.unwrap();
        std::fs::write(root.join("untouched.txt"), "newer user edit\n").unwrap();

        let plan = before.rollback_from(&after, ["tracked.txt", "draft.bin", "created.rs"]);
        assert_eq!(plan.preview_count(root).unwrap(), 3);
        assert!(root.join("created.rs").exists());
        assert!(!root.join("draft.bin").exists());
        assert_eq!(plan.apply(root).await.unwrap(), 3);
        assert_eq!(
            std::fs::read(root.join("tracked.txt")).unwrap(),
            b"dirty before prompt\r\n"
        );
        assert_eq!(
            std::fs::read(root.join("draft.bin")).unwrap(),
            [0, 1, 2, 255]
        );
        assert_eq!(
            std::fs::read(root.join("untouched.txt")).unwrap(),
            b"newer user edit\n"
        );
        assert!(!root.join("created.rs").exists());
        let index = crate::util::git::inspection_command(root)
            .args(["show", ":tracked.txt"])
            .output()
            .unwrap();
        assert_eq!(index.stdout, b"staged\r\n");
        assert_eq!(plan.apply(root).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn rewind_checks_every_target_before_applying_any_change() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        git(root, &["init"]);
        for path in ["first.txt", "second.txt"] {
            std::fs::write(root.join(path), "before\n").unwrap();
        }
        let before = WorkspaceCheckpoint::capture(root).await.unwrap();
        for path in ["first.txt", "second.txt"] {
            std::fs::write(root.join(path), "agent\n").unwrap();
        }
        let after = WorkspaceCheckpoint::capture(root).await.unwrap();
        std::fs::write(root.join("second.txt"), "user\n").unwrap();
        let plan = before.rollback_from(&after, ["first.txt", "second.txt"]);
        assert!(
            plan.preview_count(root)
                .unwrap_err()
                .to_string()
                .contains("second.txt")
        );
        let error = plan.apply(root).await.unwrap_err();
        assert!(error.to_string().contains("second.txt"), "{error:#}");
        assert_eq!(std::fs::read(root.join("first.txt")).unwrap(), b"agent\n");
        assert_eq!(std::fs::read(root.join("second.txt")).unwrap(), b"user\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rewind_refuses_to_change_private_file_permissions() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        git(root, &["init"]);
        let file = root.join("private.txt");
        std::fs::write(&file, "before").unwrap();
        // No Git patch recreates a file with owner read but no owner write.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
        let before = WorkspaceCheckpoint::capture(root).await.unwrap();
        std::fs::remove_file(&file).unwrap();
        let after = WorkspaceCheckpoint::capture(root).await.unwrap();
        let result = before
            .rollback_from(&after, ["private.txt"])
            .apply(root)
            .await;
        assert!(result.unwrap_err().to_string().contains("permissions"));
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn stored_turn_checkpoint_restores_each_mode() {
        for mode in [RewindMode::Code, RewindMode::Conversation, RewindMode::Both] {
            let fixture = crate::storage::test_utils::TestStorage::new().await;
            let project = tempfile::tempdir().unwrap();
            let root = project.path().canonicalize().unwrap();
            git(&root, &["init"]);
            std::fs::write(root.join("work.txt"), b"dirty\r\n").unwrap();
            let storage = fixture.storage;
            let session = storage
                .start_session(
                    &root,
                    "codex",
                    "fixture",
                    crate::provider::ReasoningSelection::default(),
                )
                .await
                .unwrap();
            let conversation = ContextMessageSnapshot {
                messages: Vec::new(),
                ids: Vec::new(),
            };
            let id = storage
                .begin_turn_checkpoint(session, &root, 0, "Fix the problem", &conversation, None)
                .await
                .unwrap();
            let journal = RewindJournal::default();
            journal
                .scope(async {
                    let pending = PendingMutation::prepare(
                        &root,
                        Some(Path::new("work.txt")),
                        Some(Some(b"dirty\r\n")),
                    )
                    .unwrap();
                    std::fs::write(root.join("work.txt"), b"agent change\r\n").unwrap();
                    pending.committed(Some(b"agent change\r\n"));
                })
                .await;
            storage
                .finish_turn_checkpoint(id, &journal.snapshot().unwrap())
                .await
                .unwrap();
            std::fs::write(root.join("unrelated.txt"), b"external edit").unwrap();
            let transcript = vec![TranscriptItem::UserMessage {
                text: "Fix the problem".into(),
            }];
            let result = rewind_session(
                &storage,
                session,
                id,
                &root,
                &transcript,
                crate::workspace_trust::WorkspaceTrust::Trusted,
                mode,
            )
            .await
            .unwrap();
            assert_eq!(
                std::fs::read(root.join("unrelated.txt")).unwrap(),
                b"external edit"
            );
            let expected: &[u8] = if mode == RewindMode::Conversation {
                b"agent change\r\n"
            } else {
                b"dirty\r\n"
            };
            assert_eq!(std::fs::read(root.join("work.txt")).unwrap(), expected);
            assert_eq!(result.conversation.is_some(), mode != RewindMode::Code);
            assert_eq!(
                result.prompt.as_deref(),
                (mode != RewindMode::Code).then_some("Fix the problem")
            );
            if mode == RewindMode::Code {
                let checkpoints = storage
                    .load_turn_checkpoints_from(session, id)
                    .await
                    .unwrap();
                assert!(
                    checkpoints[0]
                        .workspace_journal
                        .as_ref()
                        .unwrap()
                        .paths
                        .is_empty()
                );
            }
            let stored = storage
                .load_session_snapshot(session)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stored.transcript.len(),
                if mode == RewindMode::Code { 2 } else { 1 }
            );
        }
    }
}
