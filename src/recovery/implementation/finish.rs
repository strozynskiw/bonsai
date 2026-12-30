//! One clean commit from an agent's worktree.
//!
//! The run's change (its result against its baseline) is replayed onto the
//! tip of the checked-out branch and committed inside the worktree, so the
//! user's hooks and signing run and their checkout is not involved until the
//! commit exists. The uncommitted edits the run started from stay out.

use std::collections::BTreeSet;

use super::combine::release_parts;
use super::conflicts::{open_conflicts, open_reason};
use super::*;
use crate::finish::{
    Checkout, CommitReceipt, CommitRequest, Continuation, Destination, FinishError, FinishFile,
    FinishPreview, FinishSource, checked_message, destination_branch, draft, git_commit,
    revision_of,
};

/// What becomes of the worktree once its change is committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorktreeAfter {
    /// The run is over: remove it.
    Remove,
    /// The caller is still working in it. Its files stay as they are, and
    /// only later changes count as new.
    KeepWorking,
}

/// The run's change and what it takes to commit it on one branch.
struct Replay {
    checkout: Checkout,
    /// The commit it goes on top of.
    head: String,
    /// Set when that is another branch than the checked-out one.
    onto: Option<String>,
    baseline_tree: String,
    result_tree: String,
    files: Vec<ChangedFile>,
    /// Paths that held the user's uncommitted edits when the run started.
    dirty: BTreeSet<String>,
    /// Files with conflict markers left from an earlier merge.
    open: Vec<String>,
    /// The commit's tree, or the files that keep it from being made.
    merged: MergeTree,
}

impl Replay {
    /// The change on top of the branch `onto`, else of the checked-out commit.
    async fn read(point: &RecoveryPoint, result_tree: String, onto: Option<&str>) -> Result<Self> {
        let repository = &point.repository_path;
        let checkout = Checkout::read(&point.project_path).await?;
        let head = match onto {
            Some(branch) => branch_tip(repository, branch)
                .await?
                .with_context(|| format!("There is no branch {branch}"))?,
            None => checkout
                .head
                .clone()
                .context("Make a first commit in this repository before finishing a worktree")?,
        };
        let head_tree = tree_of(repository, &head).await?;
        let baseline_tree = tree_of(repository, &point.baseline_ref).await?;
        let files = changed_files_between(repository, &baseline_tree, Some(&result_tree)).await?;
        let started_from = format!("{}^", point.baseline_ref);
        let dirty = match optional_git_stdout(
            repository,
            &["rev-parse", "--verify", "--quiet", &started_from],
        )
        .await?
        {
            Some(parent) => {
                changed_files_between(repository, &parent, Some(&baseline_tree)).await?
            }
            None => Vec::new(),
        };
        let open = open_conflicts(repository, &baseline_tree, &result_tree).await?;
        let merged = merge_tree(point, &head_tree, &result_tree).await?;
        Ok(Self {
            checkout,
            head,
            onto: onto.map(str::to_string),
            baseline_tree,
            result_tree,
            files,
            dirty: dirty.into_iter().map(|file| file.path).collect(),
            open,
            merged,
        })
    }

    /// Compare the actual files, not branch names or commit IDs. Replaying
    /// the change may add new files or leave out the user's original edits.
    fn replay_differs(&self) -> bool {
        !matches!(&self.merged, MergeTree::Merged(tree) if tree == &self.result_tree)
    }

    /// Names everything the commit depends on. The user's current edits are
    /// not part of it: they may keep working while they decide.
    fn revision(&self) -> String {
        revision_of([
            Some(&self.head),
            self.branch(),
            Some(&self.baseline_tree),
            Some(&self.result_tree),
        ])
    }

    /// The branch the change goes on top of.
    fn branch(&self) -> Option<&str> {
        self.onto.as_deref().or(self.checkout.branch.as_deref())
    }

    /// Files both sides changed, unless committing the user's own edits is
    /// what settles them.
    fn conflicts(&self) -> &[String] {
        match &self.merged {
            MergeTree::Conflicts(paths) if !paths.iter().any(|path| self.dirty.contains(path)) => {
                paths
            }
            _ => &[],
        }
    }

    fn blocked(&self) -> Option<String> {
        if !self.open.is_empty() {
            return Some(open_reason(&self.open));
        }
        let MergeTree::Conflicts(paths) = &self.merged else {
            return None;
        };
        let mine: Vec<&str> = paths
            .iter()
            .filter(|path| self.dirty.contains(*path))
            .map(String::as_str)
            .collect();
        Some(if mine.is_empty() {
            match &self.onto {
                Some(branch) => format!(
                    "{} changed on {branch} since the agent started. Save to a new branch instead.",
                    paths.join(", ")
                ),
                None => format!(
                    "{} changed on your branch since the agent started. Resolve the conflict first.",
                    paths.join(", ")
                ),
            }
        } else {
            format!(
                "This work builds on your uncommitted edits to {}. Commit those first.",
                mine.join(", ")
            )
        })
    }
}

async fn branch_tip(repository: &Path, branch: &str) -> Result<Option<String>> {
    let reference = format!("refs/heads/{branch}^{{commit}}");
    optional_git_stdout(
        repository,
        &["rev-parse", "--verify", "--quiet", &reference],
    )
    .await
}

/// Where `branch` is checked out. Moving it there would leave that folder's
/// files behind.
async fn checked_out_at(repository: &Path, branch: &str) -> Result<Option<String>> {
    let reference = format!("refs/heads/{branch}");
    let path = run_git_stdout(
        repository,
        &["for-each-ref", "--format=%(worktreepath)", &reference],
    )
    .await?;
    Ok((!path.is_empty()).then_some(path))
}

pub(super) async fn tree_of(repository: &Path, commit: &str) -> Result<String> {
    run_git_stdout(repository, &["rev-parse", &format!("{commit}^{{tree}}")]).await
}

/// Previews finishing the worktree of recovery `id`. Reads only, so the
/// agent may still be working. `session_branch` is where the session
/// committed before; it can take another commit.
///
/// # Errors
///
/// Fails when the point has no worktree or result, or Git fails.
pub(crate) async fn preview_worktree(
    storage: &Storage,
    id: &RecoveryId,
    changes: crate::finish::SessionChanges,
    session_branch: Option<&str>,
) -> Result<FinishPreview> {
    static PREVIEWS: AtomicU64 = AtomicU64::new(0);
    let call = PREVIEWS.fetch_add(1, Ordering::Relaxed);
    let point = storage.recovery_point(id).await?;
    let index = managed_index_path(storage.home_dir(), id, &format!("finish-{call}"));
    let result_tree = result_tree(&point, &index).await?;
    let replay = Replay::read(&point, result_tree, None).await?;
    let continues = match session_branch {
        Some(branch) => continuation(&point, &replay, branch).await?,
        None => None,
    };
    let files: Vec<FinishFile> = replay
        .files
        .iter()
        .map(|file| FinishFile {
            path: file.path.clone(),
            added: file.added,
            removed: file.removed,
            kind: file.kind,
            owned: true,
        })
        .collect();
    let changes = changes.in_checkout(&replay.checkout);
    let (suggestion, alternatives) =
        draft(&replay.checkout, &changes, &files, FinishSource::Worktree).await?;
    Ok(FinishPreview {
        source: FinishSource::Worktree,
        revision: replay.revision(),
        replay_differs: replay.replay_differs(),
        // It cannot go anywhere else when it builds on what is only there.
        blocked: replay.blocked().map(|reason| match &continues {
            Some(session) if session.blocked.is_none() => format!(
                "This change builds on {}. Save it to that branch.",
                session.branch
            ),
            _ => reason,
        }),
        conflicts: match &continues {
            Some(session) if session.blocked.is_none() => Vec::new(),
            _ => replay.conflicts().to_vec(),
        },
        continues,
        builds_on: files
            .iter()
            .filter(|file| replay.dirty.contains(&file.path))
            .map(|file| file.path.clone())
            .collect(),
        branch: replay.checkout.branch,
        files,
        message: suggestion.message,
        suggested_branch: suggestion.suggested_branch,
        alternatives,
    })
}

/// The same change as another commit on `branch`, unless that is the
/// checked-out branch or it no longer exists.
async fn continuation(
    point: &RecoveryPoint,
    replay: &Replay,
    branch: &str,
) -> Result<Option<Continuation>> {
    let repository = &point.repository_path;
    if replay.checkout.branch.as_deref() == Some(branch)
        || branch_tip(repository, branch).await?.is_none()
    {
        return Ok(None);
    }
    let onto = Replay::read(point, replay.result_tree.clone(), Some(branch)).await?;
    let blocked = match checked_out_at(repository, branch).await? {
        Some(path) => Some(in_use(branch, &path)),
        None => onto.blocked(),
    };
    Ok(Some(Continuation {
        branch: branch.to_string(),
        revision: onto.revision(),
        replay_differs: onto.replay_differs(),
        blocked,
    }))
}

fn in_use(branch: &str, path: &str) -> String {
    format!("{branch} is checked out in {path}. Save to a new branch instead.")
}

/// Commits the whole change of an idle worktree.
///
/// Another branch leaves the checkout alone. The current branch is fast-forwarded,
/// which Git refuses when it would overwrite the user's uncommitted files.
/// After any failure the worktree holds the agent's work as before.
///
/// # Errors
///
/// As [`crate::finish::commit`].
pub(crate) async fn commit_worktree(
    storage: &Storage,
    id: &RecoveryId,
    request: &CommitRequest,
    after: WorktreeAfter,
) -> std::result::Result<CommitReceipt, FinishError> {
    let message = checked_message(&request.message)?;
    let point = match after {
        WorktreeAfter::Remove => ensure_result(storage, id).await?,
        WorktreeAfter::KeepWorking => storage.recovery_point(id).await?,
    };
    ensure_actionable(&point)?;
    if matches!(after, WorktreeAfter::Remove) {
        ensure_nothing_waits_inside(storage, &point)
            .await
            .map_err(|error| FinishError::Invalid(error.to_string()))?;
    }
    let result_ref = match after {
        WorktreeAfter::Remove => point
            .result_ref
            .clone()
            .context("Recovery point has no captured result")?,
        // Saved all the same, so the work survives an interrupted commit.
        WorktreeAfter::KeepWorking => save_live_result(storage, &point).await?,
    };
    let result_tree = tree_of(&point.repository_path, &result_ref).await?;
    let onto = match &request.destination {
        Destination::Existing(branch) => Some(branch.as_str()),
        Destination::Current | Destination::New(_) => None,
    };
    let replay = Replay::read(&point, result_tree, onto).await?;
    if replay.revision() != request.revision {
        return Err(FinishError::Changed);
    }
    let chosen: BTreeSet<&str> = request.files.iter().map(String::as_str).collect();
    let all: BTreeSet<&str> = replay.files.iter().map(|file| file.path.as_str()).collect();
    if all.is_empty() {
        return Err(FinishError::Invalid("The worktree has no changes.".into()));
    }
    if chosen != all {
        // The worktree is removed afterwards, so nothing may be left behind.
        return Err(FinishError::Invalid(
            "A worktree is committed as a whole. Include every file.".into(),
        ));
    }
    let merged = match (&replay.merged, replay.blocked()) {
        (MergeTree::Merged(tree), None) => tree.clone(),
        (_, reason) => return Err(FinishError::Invalid(reason.unwrap_or_default())),
    };
    let branch = destination_branch(&replay.checkout, &request.destination).await?;
    if onto.is_some()
        && let Some(path) = checked_out_at(&point.repository_path, &branch).await?
    {
        return Err(FinishError::Invalid(in_use(&branch, &path)));
    }
    let worktree = point
        .worktree_path
        .as_deref()
        .context("Recovery worktree is no longer available")?;
    let head = replay.head.as_str();
    if merged == tree_of(&point.repository_path, head).await? {
        return Err(FinishError::Invalid(format!(
            "These changes are already on {}.",
            replay.branch().unwrap_or("this commit")
        )));
    }

    let combined = storage.subagent_checkout(id).await?.is_some();
    let landed = async {
        switch_worktree(worktree, &replay.result_tree, head, &merged).await?;
        git_commit(worktree, message, &[], None).await?;
        let commit = run_git_stdout(worktree, &["rev-parse", "HEAD"]).await?;
        match &request.destination {
            Destination::New(_) | Destination::Existing(_) => {
                let reference = format!("refs/heads/{branch}");
                // Git refuses when the branch is not what was agreed to.
                let before = onto.map_or("", |_| head);
                run_git_stdout(
                    &point.repository_path,
                    &["update-ref", &reference, &commit, before],
                )
                .await?;
            }
            Destination::Current => {
                run_git_stdout(
                    &point.repository_path,
                    &[
                        "-c",
                        "merge.autoStash=false",
                        "merge",
                        "--quiet",
                        "--ff-only",
                        "--no-overwrite-ignore",
                        &commit,
                    ],
                )
                .await
                .context(
                    "Your checkout could not take the commit, so nothing changed. Save to a new branch instead",
                )?;
            }
        }
        Ok::<_, anyhow::Error>(commit)
    }
    .await;
    let commit = match landed {
        Ok(commit) => commit,
        Err(error) => {
            restore_worktree(worktree, &point.baseline_ref, &replay.result_tree)
                .await
                .with_context(|| {
                    format!("The agent's work is saved as {result_ref}, but its worktree could not be restored after: {error:#}")
                })?;
            return Err(FinishError::Git(error));
        }
    };

    // A hook can change what Git committed even after an exact preview.
    let combined = if combined {
        let same_tree = tree_of(&point.repository_path, &commit)
            .await
            .map(|tree| tree == replay.result_tree)
            .inspect_err(|error| {
                tracing::warn!(error = %format!("{error:#}"), %id, "could not confirm committed files");
            })
            .ok();
        Some(crate::finish::CombinedSource {
            recovery: point.id.clone(),
            same_tree,
        })
    } else {
        None
    };
    // The commit is in place, so a cleanup problem must not read as a failure.
    let settled = match after {
        WorktreeAfter::KeepWorking => rebase_live(&point, worktree, &commit, &replay).await,
        WorktreeAfter::Remove => {
            let (state, kept) = match request.destination {
                Destination::New(_) | Destination::Existing(_) => {
                    (RecoveryState::Kept, Some(branch.as_str()))
                }
                Destination::Current => (RecoveryState::Merged, None),
            };
            async {
                release_parts(storage, id).await?;
                cleanup_managed_recovery(&point).await?;
                storage
                    .mark_recovery_state(id, state, kept, None, true)
                    .await
            }
            .await
        }
    };
    if let Err(error) = settled {
        tracing::warn!(error = %format!("{error:#}"), %id, "finished worktree was not settled");
    }
    Ok(CommitReceipt {
        commit,
        branch,
        files: all.len(),
        combined,
    })
}

/// Saves a live worktree's files without ending its run.
async fn save_live_result(storage: &Storage, point: &RecoveryPoint) -> Result<String> {
    let worktree = point
        .worktree_path
        .as_deref()
        .context("Recovery worktree is no longer available")?;
    let result_ref = format!("{RECOVERY_REF_ROOT}/{}/result", point.id);
    let index = managed_index_path(storage.home_dir(), &point.id, "finish-live");
    snapshot_commit(
        worktree,
        &index,
        Some(&point.baseline_ref),
        &result_ref,
        &format!("Bonsai recovery {}: result", point.id),
    )
    .await?;
    Ok(result_ref)
}

/// Makes what was just committed the live run's new starting point. The
/// baseline's parent is the commit, so the user's uncommitted edits it started
/// from are still known as theirs.
async fn rebase_live(
    point: &RecoveryPoint,
    worktree: &Path,
    commit: &str,
    replay: &Replay,
) -> Result<()> {
    let message = format!("Bonsai recovery {}: baseline", point.id);
    let args = [
        "commit-tree",
        &replay.result_tree,
        "-p",
        commit,
        "-m",
        &message,
    ];
    let baseline = run_git_stdout_os(
        &point.repository_path,
        args.map(OsString::from),
        &recovery_identity(),
    )
    .await?;
    run_git_stdout(
        &point.repository_path,
        &["update-ref", &point.baseline_ref, &baseline],
    )
    .await?;
    restore_worktree(worktree, &point.baseline_ref, &replay.result_tree).await
}

/// The run's files as a tree: live from the worktree while it may still
/// change, else its saved result.
pub(super) async fn result_tree(point: &RecoveryPoint, index: &Path) -> Result<String> {
    let live = point.worktree_path.as_deref().filter(|path| {
        path.is_dir() && matches!(point.state, RecoveryState::Active | RecoveryState::Failed)
    });
    match (live, point.result_ref.as_deref()) {
        (Some(worktree), _) => snapshot_tree(worktree, index).await,
        (None, Some(result)) => tree_of(&point.repository_path, result).await,
        (None, None) => anyhow::bail!("Recovery {} has no worktree or result", point.id),
    }
}

/// Moves the detached worktree to `head` with `tree` staged and on disk.
/// `on_disk` is what it holds now, so files dropped by `tree` are removed
/// while ignored ones, such as installed dependencies, stay for the hooks.
async fn switch_worktree(worktree: &Path, on_disk: &str, head: &str, tree: &str) -> Result<()> {
    run_git_stdout(worktree, &["read-tree", on_disk]).await?;
    run_git_stdout(worktree, &["update-ref", "--no-deref", "HEAD", head]).await?;
    sparse::reset(worktree, tree).await?;
    Ok(())
}

/// Puts the files of `shown` on disk, as uncommitted changes to `head`.
/// `on_disk` is what the worktree holds now; ignored files stay.
pub(super) async fn show_in_worktree(
    worktree: &Path,
    on_disk: &str,
    head: &str,
    shown: &str,
) -> Result<()> {
    switch_worktree(worktree, on_disk, head, shown).await?;
    sparse::unstage(worktree, head).await?;
    Ok(())
}

/// Undoes [`switch_worktree`]: the baseline checked out, the agent's work on
/// top of it as uncommitted files.
pub(super) async fn restore_worktree(
    worktree: &Path,
    baseline: &str,
    result_tree: &str,
) -> Result<()> {
    sparse::reset(worktree, result_tree).await?;
    let baseline =
        run_git_stdout(worktree, &["rev-parse", &format!("{baseline}^{{commit}}")]).await?;
    run_git_stdout(worktree, &["update-ref", "--no-deref", "HEAD", &baseline]).await?;
    sparse::unstage(worktree, &baseline).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
