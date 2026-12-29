//! Turns finished work in a checkout into one commit.
//!
//! Bonsai runs Git itself here: the caller chooses the files, the message and
//! the branch, and no model is involved. The commit is an ordinary
//! `git commit`, so the user's identity, hooks and signing all apply, and
//! whatever else they had staged or edited stays exactly as it was.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context;
use serde::Serialize;

use crate::protocol::{ToolActivity, ToolStatus, TranscriptItem};
use crate::recovery::{ChangeKind, changed_files_between, snapshot_tree};
use crate::util::git::{
    ensure_git_success, git_output, git_output_within, optional_git_stdout, run_git, run_git_bytes,
    run_git_stdout,
};

mod checks;
pub(crate) use checks::checks_label;

mod publish;
pub(crate) use publish::{
    Checks, PublishPreview, PublishReceipt, PublishRequest, Publisher, PullRequest, SessionCommit,
};

/// Commit hooks may run a formatter or a test suite.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(600);
/// Longest accepted commit message, in bytes.
pub(crate) const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_SUBJECT_CHARS: usize = 70;
const MAX_BRANCH_SLUG_CHARS: usize = 48;

/// Why a commit was not made. Nothing was committed in any of these cases.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FinishError {
    /// The checkout is not what the caller was shown.
    #[error("The files or branch changed since you looked. Check them again.")]
    Changed,
    /// The request itself cannot be carried out.
    #[error("{0}")]
    Invalid(String),
    /// Git, a hook or signing refused; the message is Git's own.
    #[error(transparent)]
    Git(#[from] anyhow::Error),
}

/// One uncommitted file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct FinishFile {
    /// Path relative to the repository root.
    pub path: String,
    pub added: u64,
    pub removed: u64,
    pub kind: ChangeKind,
    /// The session changed this file; anything else is the user's own edit.
    pub owned: bool,
}

/// Where the uncommitted work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FinishSource {
    /// In the checkout: the user picks files.
    Checkout,
    /// In the session's own worktree: its whole change becomes one commit.
    Worktree,
}

/// What can be committed right now, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct FinishPreview {
    pub source: FinishSource,
    /// Identifies exactly this state; [`commit`] refuses any other.
    pub revision: String,
    /// The checked-out branch, or `None` on a detached `HEAD`.
    pub branch: Option<String>,
    pub files: Vec<FinishFile>,
    /// A drafted message, for the user to edit.
    pub message: String,
    /// An unused branch name that goes with the draft.
    pub suggested_branch: String,
    /// Why nothing can be committed yet, such as an unfinished merge.
    pub blocked: Option<String>,
    /// Files that keep a worktree's change from being committed until their
    /// conflicts are settled in the worktree.
    #[serde(skip)]
    pub conflicts: Vec<String>,
    /// Files the worktree changed that already held the user's uncommitted
    /// edits when it started. Those edits stay out of the commit.
    pub builds_on: Vec<String>,
    /// The replay onto the current tip cannot establish the same files as
    /// the worktree. A new branch starts from this tip too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replay_differs: bool,
    /// The branch a worktree committed to before, when it is not the one
    /// checked out here.
    #[serde(skip)]
    pub continues: Option<Continuation>,
}

impl FinishPreview {
    /// Scope check evidence to the files that were actually verified.
    pub(crate) fn check_summary<'a>(
        &self,
        continuation: Option<&Continuation>,
        checks: &'a str,
    ) -> std::borrow::Cow<'a, str> {
        if continuation.map_or(self.replay_differs, |branch| branch.replay_differs) {
            format!("Commit unverified · Worktree only · {checks}").into()
        } else {
            checks.into()
        }
    }
}

/// Another commit on a branch the session made earlier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Continuation {
    pub branch: String,
    /// As [`FinishPreview::revision`], for a commit to this branch.
    pub revision: String,
    /// As [`FinishPreview::replay_differs`], for this branch alone.
    pub replay_differs: bool,
    /// Why this branch cannot take the change.
    pub blocked: Option<String>,
}

/// The branch the commit goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    Current,
    /// Create this branch here and commit to it.
    New(String),
    /// Add a worktree's change to this branch, which is not checked out.
    Existing(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitRequest {
    /// The [`FinishPreview::revision`] the user decided on.
    pub revision: String,
    pub files: Vec<String>,
    pub message: String,
    pub destination: Destination,
}

/// Which batch result supplied a commit, and whether its files survived
/// replay and commit hooks. None means Git could not confirm the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CombinedSource {
    pub recovery: crate::storage::RecoveryId,
    pub same_tree: Option<bool>,
}

/// The commit that was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CommitReceipt {
    pub commit: String,
    pub branch: String,
    pub files: usize,
    /// Local evidence only. Keep the public receipt unchanged.
    #[serde(skip)]
    pub combined: Option<CombinedSource>,
}

/// The checkout as it is now, without touching its index, refs or files.
#[derive(Debug)]
pub(crate) struct Checkout {
    pub(crate) repository: PathBuf,
    /// The project's path inside the repository, empty at its root.
    prefix: PathBuf,
    pub(crate) head: Option<String>,
    pub(crate) branch: Option<String>,
}

/// Only finishing the source checkout needs its working files. Replaying a
/// worktree commit depends on the branch tip and its saved baseline instead.
#[derive(Debug)]
struct Snapshot {
    tree: String,
    revision: String,
}

impl Checkout {
    /// # Errors
    ///
    /// Fails outside a Git repository or when Git fails.
    pub(crate) async fn read(project: &Path) -> anyhow::Result<Self> {
        let project = project
            .canonicalize()
            .with_context(|| format!("Failed to resolve {}", project.display()))?;
        let root = run_git_stdout(&project, &["rev-parse", "--show-toplevel"])
            .await
            .context("This project is not in a Git repository")?;
        let repository = Path::new(&root)
            .canonicalize()
            .context("Failed to resolve the repository root")?;
        let prefix = project
            .strip_prefix(&repository)
            .context("The project is outside its repository")?
            .to_path_buf();
        let head = optional_git_stdout(&repository, &["rev-parse", "--verify", "HEAD"]).await?;
        let branch =
            optional_git_stdout(&repository, &["symbolic-ref", "--short", "-q", "HEAD"]).await?;
        Ok(Self {
            repository,
            prefix,
            head,
            branch,
        })
    }

    async fn snapshot(&self, home_dir: &Path) -> anyhow::Result<Snapshot> {
        // Each read gets its own private index: two clients can ask at once.
        static READS: AtomicU64 = AtomicU64::new(0);
        let read = READS.fetch_add(1, Ordering::Relaxed);
        let index = home_dir
            .join("recovery/indexes")
            .join(format!("finish-{}-{read}.index", std::process::id()));
        let tree = snapshot_tree(&self.repository, &index).await?;
        Ok(Snapshot {
            revision: revision_of([
                self.head.as_deref(),
                self.branch.as_deref(),
                Some(tree.as_str()),
            ]),
            tree,
        })
    }

    /// Uncommitted files inside the project. Files elsewhere in the
    /// repository belong to work this project's session cannot see.
    async fn files(
        &self,
        snapshot: &Snapshot,
        owned: &BTreeSet<PathBuf>,
    ) -> anyhow::Result<Vec<FinishFile>> {
        let base = match &self.head {
            Some(head) => head.clone(),
            None => empty_tree(&self.repository).await?,
        };
        let changed = changed_files_between(&self.repository, &base, Some(&snapshot.tree)).await?;
        Ok(changed
            .into_iter()
            .filter(|file| Path::new(&file.path).starts_with(&self.prefix))
            .map(|file| FinishFile {
                owned: owned.contains(Path::new(&file.path)),
                path: file.path,
                added: file.added,
                removed: file.removed,
                kind: file.kind,
            })
            .collect())
    }

    /// Session paths are relative to the project, or absolute.
    fn owned_paths(&self, paths: &BTreeSet<String>) -> BTreeSet<PathBuf> {
        paths
            .iter()
            .map(|path| {
                let path = Path::new(path);
                match path.strip_prefix(&self.repository) {
                    Ok(relative) => relative.to_path_buf(),
                    Err(_) => self.prefix.join(path),
                }
            })
            .collect()
    }

    /// Git refuses to commit chosen files in the middle of these.
    async fn blocked(&self) -> anyhow::Result<Option<String>> {
        for (marker, what) in [
            ("MERGE_HEAD", "merge"),
            ("rebase-merge", "rebase"),
            ("rebase-apply", "rebase"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
        ] {
            let path =
                run_git_stdout(&self.repository, &["rev-parse", "--git-path", marker]).await?;
            if self.repository.join(path).exists() {
                return Ok(Some(format!(
                    "Finish or abort the {what} in progress first."
                )));
            }
        }
        let unmerged = run_git_stdout(&self.repository, &["ls-files", "--unmerged"]).await?;
        Ok((!unmerged.is_empty()).then(|| "Resolve the conflicting files first.".to_string()))
    }

    async fn branch_exists(&self, name: &str) -> anyhow::Result<bool> {
        let reference = format!("refs/heads/{name}");
        Ok(
            optional_git_stdout(&self.repository, &["rev-parse", "--verify", &reference])
                .await?
                .is_some(),
        )
    }

    async fn unused_branch(&self, wanted: &str) -> anyhow::Result<String> {
        if !self.branch_exists(wanted).await? {
            return Ok(wanted.to_string());
        }
        for suffix in 2..100 {
            let name = format!("{wanted}-{suffix}");
            if !self.branch_exists(&name).await? {
                return Ok(name);
            }
        }
        anyhow::bail!("No unused branch name like {wanted}")
    }

    /// Creates `name` at `HEAD` and checks it out. Both branches name the
    /// same commit, so the index and files need no change.
    async fn start_branch(&self, name: &str) -> anyhow::Result<()> {
        let reference = format!("refs/heads/{name}");
        let Some(head) = &self.head else {
            // Nothing to branch from yet: the first commit creates it.
            run_git_stdout(&self.repository, &["symbolic-ref", "HEAD", &reference]).await?;
            return Ok(());
        };
        // An empty old value means the branch must not exist.
        run_git_stdout(&self.repository, &["update-ref", &reference, head, ""]).await?;
        // The reflog line is what makes `git switch -` lead back.
        let from = self.branch.as_deref().unwrap_or(head);
        let reason = format!("checkout: moving from {from} to {name}");
        if let Err(error) = run_git_stdout(
            &self.repository,
            &["symbolic-ref", "-m", &reason, "HEAD", &reference],
        )
        .await
        {
            self.restore_head(name).await?;
            return Err(error);
        }
        Ok(())
    }

    /// Puts `HEAD` back after a commit on a new branch failed, and
    /// removes that branch.
    async fn restore_head(&self, created: &str) -> anyhow::Result<()> {
        match (&self.branch, &self.head) {
            (Some(branch), _) => {
                let reference = format!("refs/heads/{branch}");
                run_git_stdout(&self.repository, &["symbolic-ref", "HEAD", &reference]).await?;
            }
            (None, Some(head)) => {
                run_git_stdout(
                    &self.repository,
                    &["update-ref", "--no-deref", "HEAD", head],
                )
                .await?;
            }
            (None, None) => return Ok(()),
        }
        if let Some(head) = &self.head {
            // Names the old value, so a commit that did land is never lost.
            let reference = format!("refs/heads/{created}");
            run_git_stdout(&self.repository, &["update-ref", "-d", &reference, head]).await?;
        }
        Ok(())
    }
}

/// One id for a state made of several Git names.
pub(crate) fn revision_of<const N: usize>(parts: [Option<&str>; N]) -> String {
    let mut revision = blake3::Hasher::new();
    for part in parts {
        revision.update(part.unwrap_or("-").as_bytes());
        revision.update(&[0]);
    }
    revision.finalize().to_hex()[..32].to_string()
}

/// A drafted message for `files` and an unused branch name to go with it.
pub(crate) async fn draft(
    checkout: &Checkout,
    title: &str,
    files: &[FinishFile],
) -> anyhow::Result<(String, String)> {
    let message = draft_message(title, files, uses_typed_subjects(checkout).await?);
    let branch = checkout.unused_branch(&branch_for(&message)).await?;
    Ok((message, branch))
}

async fn empty_tree(repository: &Path) -> anyhow::Result<String> {
    let output = git_output(
        repository,
        ["hash-object", "-t", "tree", "-w", "--stdin"].map(OsString::from),
        &[],
        Some(b""),
    )
    .await?;
    ensure_git_success(&output)?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Paths the session changed, from its recorded edits and run reports. A
/// report also names files that shell commands rewrote.
pub(crate) fn changed_paths(transcript: &[TranscriptItem]) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    let mut add_tool = |tool: &ToolActivity| {
        let recorded = tool.tool_result.as_ref().and_then(|result| result.diff());
        if tool.status == ToolStatus::Succeeded
            && let Some(diff) = tool.diff.as_deref().or(recorded)
        {
            paths.extend(diff.files().map(|file| file.path.clone()));
        }
        let by_command = tool
            .tool_result
            .as_ref()
            .and_then(|result| result.changes.as_deref());
        paths.extend(
            by_command
                .into_iter()
                .flat_map(|diff| diff.files())
                .map(|file| file.path.clone()),
        );
    };
    for item in transcript {
        match item {
            TranscriptItem::ToolActivity(tool) => add_tool(tool),
            TranscriptItem::ExecutionGroup(group) => group.tools.iter().for_each(&mut add_tool),
            _ => {}
        }
    }
    for item in transcript {
        if let TranscriptItem::CompletionReport(report) = item {
            paths.extend(report.changed_files.iter().map(|file| file.path.clone()));
        }
    }
    paths
}

/// What is uncommitted in `project`, with a drafted message. `owned` holds the
/// paths the session changed and `title` says what it worked on.
///
/// Reads only: no ref, index or file changes.
///
/// # Errors
///
/// Fails outside a Git repository or when Git fails.
pub(crate) async fn preview(
    home_dir: &Path,
    project: &Path,
    owned: &BTreeSet<String>,
    title: &str,
) -> anyhow::Result<FinishPreview> {
    let checkout = Checkout::read(project).await?;
    let snapshot = checkout.snapshot(home_dir).await?;
    let files = checkout
        .files(&snapshot, &checkout.owned_paths(owned))
        .await?;
    let (message, suggested_branch) = draft(&checkout, title, &files).await?;
    Ok(FinishPreview {
        source: FinishSource::Checkout,
        blocked: checkout.blocked().await?,
        builds_on: Vec::new(),
        conflicts: Vec::new(),
        replay_differs: false,
        continues: None,
        revision: snapshot.revision,
        branch: checkout.branch,
        files,
        message,
        suggested_branch,
    })
}

/// Commits exactly `request.files` as they are on disk.
///
/// When Git, a hook or signing refuses, the branch and index are put back.
///
/// # Errors
///
/// [`FinishError::Changed`] when the checkout moved since the preview,
/// [`FinishError::Invalid`] for a request that cannot be carried out, and
/// [`FinishError::Git`] with Git's own message.
pub(crate) async fn commit(
    home_dir: &Path,
    project: &Path,
    request: &CommitRequest,
) -> Result<CommitReceipt, FinishError> {
    let message = checked_message(&request.message)?;
    let checkout = Checkout::read(project).await?;
    let snapshot = checkout.snapshot(home_dir).await?;
    if snapshot.revision != request.revision {
        return Err(FinishError::Changed);
    }
    if let Some(reason) = checkout.blocked().await? {
        return Err(FinishError::Invalid(reason));
    }
    if let Destination::Existing(name) = &request.destination {
        return Err(FinishError::Invalid(format!("Check out {name} first.")));
    }
    let available: BTreeSet<String> = checkout
        .files(&snapshot, &BTreeSet::new())
        .await?
        .into_iter()
        .map(|file| file.path)
        .collect();
    let chosen: BTreeSet<&str> = request.files.iter().map(String::as_str).collect();
    if chosen.is_empty() {
        return Err(FinishError::Invalid("Choose at least one file.".into()));
    }
    if let Some(unknown) = chosen.iter().find(|path| !available.contains(**path)) {
        return Err(FinishError::Invalid(format!("{unknown} has no changes.")));
    }
    let branch = destination_branch(&checkout, &request.destination).await?;

    let created = matches!(request.destination, Destination::New(_));
    if created && let Err(error) = checkout.start_branch(&branch).await {
        return Err(FinishError::Git(error));
    }
    match commit_paths(&checkout.repository, &chosen, message).await {
        Ok(commit) => Ok(CommitReceipt {
            commit,
            branch,
            files: chosen.len(),
            combined: None,
        }),
        Err(error) => {
            if created && let Err(restore) = checkout.restore_head(&branch).await {
                return Err(FinishError::Git(error.context(format!(
                    "The checkout is still on the new branch {branch}: {restore:#}"
                ))));
            }
            Err(FinishError::Git(error))
        }
    }
}

/// The trimmed message, if Git can take it.
///
/// # Errors
///
/// [`FinishError::Invalid`] when it is empty or too long.
pub(crate) fn checked_message(message: &str) -> Result<&str, FinishError> {
    let message = message.trim();
    if message.is_empty() {
        return Err(FinishError::Invalid("Write a commit message.".into()));
    }
    if message.len() > MAX_MESSAGE_BYTES || message.contains('\0') {
        return Err(FinishError::Invalid(
            "The commit message is too long.".into(),
        ));
    }
    Ok(message)
}

/// The branch a commit goes to; a new one is checked but not created.
///
/// # Errors
///
/// [`FinishError::Invalid`] when the name cannot be used, without a
/// checked-out branch to commit to, or when an existing branch is gone.
pub(crate) async fn destination_branch(
    checkout: &Checkout,
    destination: &Destination,
) -> Result<String, FinishError> {
    let name = match destination {
        Destination::Current => {
            return checkout.branch.clone().ok_or_else(|| {
                FinishError::Invalid("No branch is checked out. Choose a new branch.".into())
            });
        }
        Destination::Existing(name) if checkout.branch_exists(name).await? => {
            return Ok(name.clone());
        }
        Destination::Existing(name) => {
            return Err(FinishError::Invalid(format!("There is no branch {name}.")));
        }
        Destination::New(name) => name.trim(),
    };
    // `--branch` also expands `@{-1}` to a branch name; a new name never
    // needs that, so only an unchanged echo counts as valid.
    let checked = optional_git_stdout(
        &checkout.repository,
        &["check-ref-format", "--branch", name],
    )
    .await?;
    if checked.as_deref() != Some(name) || name == "HEAD" {
        return Err(FinishError::Invalid(format!(
            "{name:?} is not a valid branch name."
        )));
    }
    if checkout.branch_exists(name).await? || checkout.branch.as_deref() == Some(name) {
        return Err(FinishError::Invalid(format!(
            "The branch {name} already exists."
        )));
    }
    Ok(name.to_string())
}

/// `git commit --only`: the chosen files as they are on disk, leaving
/// everything else the user staged in the index.
async fn commit_paths(
    repository: &Path,
    paths: &BTreeSet<&str>,
    message: &str,
) -> anyhow::Result<String> {
    // `--only` accepts tracked paths, so new files are registered first.
    let tracked = run_git_bytes(
        repository,
        ["ls-files", "-z", "--cached"].map(OsString::from),
        &[],
    )
    .await?;
    let tracked: BTreeSet<&[u8]> = tracked.split(|byte| *byte == 0).collect();
    let new: Vec<&str> = paths
        .iter()
        .copied()
        .filter(|path| !tracked.contains(path.as_bytes()) && repository.join(path).exists())
        .collect();
    // A file staged as deleted and absent from disk is in neither place;
    // `git commit --only` still finds it through HEAD.
    if !new.is_empty() {
        let output = git_output(
            repository,
            [
                "add",
                "--intent-to-add",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ]
            .map(OsString::from),
            &[],
            Some(&pathspecs(new.iter().copied())),
        )
        .await?;
        ensure_git_success(&output)?;
    }
    let result = git_commit(
        repository,
        message,
        &["--only", "--pathspec-from-file=-", "--pathspec-file-nul"],
        Some(&pathspecs(paths.iter().copied())),
    )
    .await;
    if let Err(error) = result {
        if !new.is_empty() {
            let mut args = vec![
                OsString::from("update-index"),
                OsString::from("--force-remove"),
                OsString::from("--"),
            ];
            args.extend(new.iter().map(OsString::from));
            if let Err(error) = run_git(repository, args, &[]).await {
                tracing::warn!(error = %format!("{error:#}"), "new files stay registered after a failed commit");
            }
        }
        return Err(error);
    }
    run_git_stdout(repository, &["rev-parse", "HEAD"]).await
}

/// `git commit` as the user, with their hooks and signing.
///
/// # Errors
///
/// Fails with Git's or the hook's own message, or names the missing setting
/// when Git does not know who is committing.
pub(crate) async fn git_commit(
    repository: &Path,
    message: &str,
    options: &[&str],
    input: Option<&[u8]>,
) -> anyhow::Result<()> {
    let message = format!("--message={message}");
    let args = ["commit", "--quiet", "--cleanup=whitespace", &message];
    let output = git_output_within(
        COMMIT_TIMEOUT,
        repository,
        args.iter().chain(options).map(OsString::from),
        // There is no terminal to answer on: fail instead of hanging.
        &[("GIT_TERMINAL_PROMPT", OsString::from("0"))],
        input,
    )
    .await?;
    if !output.status.success() && !knows_committer(repository).await {
        anyhow::bail!(NO_IDENTITY);
    }
    ensure_git_success(&output)
}

const NO_IDENTITY: &str = "Git needs your name and email to commit. Set them in a terminal, then try again: \
    git config --global user.name \"Your Name\" and git config --global user.email \"you@example.com\"";

/// Whether Git has a name and email to sign a commit with. It is asked, not
/// its error text read, because that text is translated.
async fn knows_committer(repository: &Path) -> bool {
    for role in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
        if run_git_stdout(repository, &["var", role]).await.is_err() {
            return false;
        }
    }
    true
}

/// NUL-separated pathspecs that match each path literally from the root.
fn pathspecs<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(b":(top,literal)");
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    input
}

const TYPES: [&str; 11] = [
    "feat", "fix", "docs", "test", "refactor", "perf", "chore", "build", "ci", "style", "revert",
];

/// The `type` of a `type(scope)!: summary` subject.
fn subject_type(subject: &str) -> Option<&str> {
    let (head, summary) = subject.split_once(": ")?;
    let head = head.strip_suffix('!').unwrap_or(head);
    let kind = match head.split_once('(') {
        Some((kind, scope)) => {
            scope.strip_suffix(')')?;
            kind
        }
        None => head,
    };
    (TYPES.contains(&kind) && !summary.trim().is_empty()).then_some(kind)
}

/// Whether most recent commits here use `type: summary` subjects.
async fn uses_typed_subjects(checkout: &Checkout) -> anyhow::Result<bool> {
    if checkout.head.is_none() {
        return Ok(false);
    }
    let log = run_git_bytes(
        &checkout.repository,
        ["log", "-n", "20", "--no-merges", "-z", "--format=%s"].map(OsString::from),
        &[],
    )
    .await?;
    let log = String::from_utf8_lossy(&log);
    let subjects: Vec<&str> = log.split('\0').filter(|line| !line.is_empty()).collect();
    let typed = subjects
        .iter()
        .filter(|subject| subject_type(subject).is_some())
        .count();
    Ok(typed * 2 > subjects.len())
}

/// A first draft from what the session was about, in the repository's style.
fn draft_message(title: &str, files: &[FinishFile], typed: bool) -> String {
    let owned: Vec<&FinishFile> = files.iter().filter(|file| file.owned).collect();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    // Session labels can be clipped in the middle of an instruction. Do
    // not turn a fragment into a commit subject and branch by dropping '…'.
    let title = title.trim_end_matches(['.', ' ']);
    let summary = if title.is_empty() || title.ends_with('…') {
        file_summary(&owned)
    } else {
        title.to_string()
    };
    if summary.is_empty() || subject_type(&summary).is_some() || !typed {
        return shorten(&summary);
    }
    let kind = draft_type(&summary, &owned);
    shorten(&format!("{kind}: {}", lowercase_first(&summary)))
}

fn draft_type(summary: &str, files: &[&FinishFile]) -> &'static str {
    let first = summary
        .split(' ')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let every = |test: fn(&str) -> bool| !files.is_empty() && files.iter().all(|f| test(&f.path));
    if matches!(first.as_str(), "fix" | "repair" | "correct" | "resolve") {
        "fix"
    } else if every(|path| path.ends_with(".md") || path.starts_with("docs/")) {
        "docs"
    } else if every(|path| path.starts_with("tests/") || path.contains("/tests/")) {
        "test"
    } else if matches!(
        first.as_str(),
        "refactor" | "rename" | "move" | "simplify" | "extract"
    ) {
        "refactor"
    } else if files.is_empty() || files.iter().any(|file| file.kind == ChangeKind::Added) {
        "feat"
    } else {
        "chore"
    }
}

fn file_summary(files: &[&FinishFile]) -> String {
    let verb = if files.iter().all(|file| file.kind == ChangeKind::Added) {
        "add"
    } else if files.iter().all(|file| file.kind == ChangeKind::Deleted) {
        "remove"
    } else {
        "update"
    };
    match files {
        [] => String::new(),
        [file] => {
            let name = file.path.rsplit('/').next().unwrap_or_default();
            let subject = format!("{verb} {name}");
            if name.trim().is_empty()
                || name.contains(char::is_control)
                || subject.chars().count() > MAX_BRANCH_SLUG_CHARS
            {
                format!("{verb} one file")
            } else {
                subject
            }
        }
        files => format!("{verb} {} files", files.len()),
    }
}

/// Keeps names such as `README` or `API` as they are.
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    match (chars.next(), chars.clone().next()) {
        (Some(first), Some(second)) if first.is_uppercase() && !second.is_uppercase() => {
            first.to_lowercase().chain(chars).collect()
        }
        _ => text.to_string(),
    }
}

/// Cuts at a word so the subject fits the usual width.
fn shorten(subject: &str) -> String {
    if subject.chars().count() <= MAX_SUBJECT_CHARS {
        return subject.to_string();
    }
    let cut: String = subject.chars().take(MAX_SUBJECT_CHARS + 1).collect();
    match cut.rsplit_once(' ') {
        Some((head, _)) => head.trim_end().to_string(),
        None => subject.chars().take(MAX_SUBJECT_CHARS).collect(),
    }
}

/// `feat: add review example` becomes `feat/add-review-example`.
fn branch_for(message: &str) -> String {
    let subject = message.lines().next().unwrap_or_default();
    let (kind, summary) = match subject_type(subject) {
        Some(kind) => (kind, subject.split_once(": ").map_or("", |(_, rest)| rest)),
        None => ("bonsai", subject),
    };
    let mut slug = String::new();
    for word in summary
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        if !slug.is_empty() && slug.len() + 1 + word.len() > MAX_BRANCH_SLUG_CHARS {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_ascii_lowercase());
    }
    slug.truncate(MAX_BRANCH_SLUG_CHARS);
    if slug.is_empty() {
        slug.push_str("work");
    }
    format!("{kind}/{slug}")
}

#[cfg(test)]
mod tests;
