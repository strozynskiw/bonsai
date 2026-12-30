//! Git-backed workspace recovery points and isolation commands.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::storage::{NewRecoveryPoint, RecoveryId, RecoveryPoint, RecoveryState, Storage};
use crate::tool::ApprovalLevel;
use crate::util::git::{
    ensure_git_success, git_output, optional_git_stdout, run_git, run_git_bytes, run_git_stdout,
    run_git_stdout_os, run_git_with_input, worktree_root,
};
use crate::util::time::now_ms;

mod checkout;
mod combine;
mod conflicts;
mod finish;
mod sparse;
pub(crate) use checkout::{BatchBaseline, Checkout, CheckoutTask, SettledCheckout, StartingPoint};
pub(crate) use combine::Combination;
use combine::release_parts;
pub(crate) use conflicts::{
    Choice, Choices, Conflict, ConflictBody, ConflictSet, Part, Settled, Version, conflicts,
    settle_conflicts,
};
pub(crate) use finish::{WorktreeAfter, commit_worktree, preview_worktree};

const RECOVERY_REF_ROOT: &str = "refs/bonsai/recovery";
const RECOVERY_STARTUP_GRACE_MS: i64 = 30_000;
static RECOVERY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RecoveryMode {
    #[default]
    Auto,
    /// Work in the checkout, alongside any other Bonsai session there, but
    /// reopen the worktree of a resumed session that already has one.
    Parallel,
    Off,
    Worktree,
}

impl RecoveryMode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" | "none" => Some(Self::Off),
            "worktree" | "on" => Some(Self::Worktree),
            _ => None,
        }
    }

    pub(crate) fn should_isolate(self, autonomy: ApprovalLevel) -> bool {
        match self {
            Self::Auto => autonomy >= ApprovalLevel::Balanced,
            Self::Parallel => false,
            Self::Off => false,
            Self::Worktree => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecoveryCommand {
    List,
    Inspect {
        id: RecoveryId,
    },
    Merge {
        id: RecoveryId,
    },
    Keep {
        id: RecoveryId,
        branch: Option<String>,
    },
    Discard {
        id: RecoveryId,
    },
    /// Print the captured diff, optionally as `--stat` and/or limited to paths.
    Diff {
        id: RecoveryId,
        stat: bool,
        paths: Vec<String>,
    },
}

/// How one file changed between a recovery baseline and its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// One changed file with its line counts (zero for binary files).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ChangedFile {
    pub path: String,
    pub added: u64,
    pub removed: u64,
    pub kind: ChangeKind,
}

/// The reviewable shape of a finished isolated run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryDiffSummary {
    pub base_commit: String,
    pub changed_files: Vec<ChangedFile>,
}

#[derive(Debug)]
pub(crate) struct RecoveryWorkspace {
    // A session heartbeat starts after checkout selection and ends before
    // capture. Keep ownership across both gaps, including on failure.
    _lease: checkout::CheckoutLease,
    storage: Storage,
    point: RecoveryPoint,
    execution_path: PathBuf,
}

/// Changes that belong to a session and are not in the project yet.
#[derive(Debug, Clone)]
pub(crate) enum Waiting {
    /// The session works in this worktree.
    Session(RecoveryPoint),
    /// Several agents worked for the session. No agent works in it any more.
    Combined(RecoveryPoint),
}

impl Waiting {
    pub(crate) const fn point(&self) -> &RecoveryPoint {
        match self {
            Self::Session(point) | Self::Combined(point) => point,
        }
    }
}

impl RecoveryWorkspace {
    pub(crate) async fn prepare(
        storage: Storage,
        project_path: &Path,
        mode: RecoveryMode,
        autonomy: ApprovalLevel,
    ) -> Result<Option<Self>> {
        if !mode.should_isolate(autonomy) {
            return Ok(None);
        }

        let project_path = canonical_path(project_path)?;
        let repository_path = Self::trusted_repository(&storage, &project_path, mode).await?;
        let relative_project_path =
            project_path
                .strip_prefix(&repository_path)
                .with_context(|| {
                    format!(
                        "Project path {} is not inside repository {}",
                        project_path.display(),
                        repository_path.display()
                    )
                })?;
        let id = generated_recovery_id(&repository_path);
        let lease = checkout::CheckoutLease::take(storage.home_dir(), &id)?;
        let baseline_ref = format!("{RECOVERY_REF_ROOT}/{id}/baseline");
        let worktree_path = managed_worktree_path(storage.home_dir(), &repository_path, &id);
        let source_index_tree = Self::create_baseline(
            &storage,
            &repository_path,
            &id,
            &baseline_ref,
            &worktree_path,
        )
        .await?;
        let new_point = NewRecoveryPoint {
            id: &id,
            project_path: &project_path,
            repository_path: &repository_path,
            worktree_path: &worktree_path,
            baseline_ref: &baseline_ref,
            source_index_tree: &source_index_tree,
        };
        if let Err(err) = storage.insert_recovery_point(new_point).await {
            if let Err(err) = remove_worktree(&repository_path, &worktree_path).await {
                tracing::warn!(%err, "failed to clean up worktree after recovery point insertion error");
            }
            if let Err(err) = delete_ref(&repository_path, &baseline_ref).await {
                tracing::warn!(%err, "failed to clean up baseline ref after recovery point insertion error");
            }
            return Err(err);
        }
        let execution_path = project_in(&worktree_path, relative_project_path);
        tokio::fs::create_dir_all(&execution_path)
            .await
            .with_context(|| {
                format!(
                    "Failed to create isolated project path {}",
                    execution_path.display()
                )
            })?;
        let point = storage.recovery_point(&id).await?;
        Ok(Some(Self {
            _lease: lease,
            storage,
            point,
            execution_path,
        }))
    }
    async fn create_baseline(
        storage: &Storage,
        repository_path: &Path,
        id: &RecoveryId,
        baseline_ref: &str,
        worktree_path: &Path,
    ) -> Result<String> {
        let index_path = managed_index_path(storage.home_dir(), id, "baseline");
        let original_head =
            optional_git_stdout(repository_path, &["rev-parse", "--verify", "HEAD"]).await?;
        let source_index_tree = run_git_stdout(repository_path, &["write-tree"])
            .await
            .with_context(
                || "Cannot create a recovery point while the Git index contains unresolved changes",
            )?;
        let baseline_commit = snapshot_commit(
            repository_path,
            &index_path,
            original_head.as_deref(),
            baseline_ref,
            &format!("Bonsai recovery {id}: baseline"),
        )
        .await?;

        Self::create_worktree(
            repository_path,
            worktree_path,
            &baseline_commit,
            baseline_ref,
        )
        .await?;
        Ok(source_index_tree)
    }
    async fn trusted_repository(
        storage: &Storage,
        project_path: &Path,
        mode: RecoveryMode,
    ) -> Result<PathBuf> {
        let project_id = storage.ensure_project(project_path).await?;
        let trust =
            crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project_id).await?;
        anyhow::ensure!(
            trust.state() == crate::workspace_trust::WorkspaceTrust::Trusted,
            "Recovery isolation requires a trusted workspace. Trust this project in an interactive session first, or use --isolation off to opt out."
        );
        let repository_path = match repository_root(project_path).await {
            Ok(path) => path,
            Err(err) if mode == RecoveryMode::Auto => {
                anyhow::bail!(
                    "Automatic recovery isolation requires a Git repository: {err}. \
                     Use --isolation off to run without a recovery boundary."
                );
            }
            Err(err) => return Err(err),
        };
        let home_dir = canonical_path(storage.home_dir())?;
        anyhow::ensure!(
            !home_dir.starts_with(&repository_path),
            "Bonsai home {} is inside repository {}. Move BONSAI_HOME outside the repository or use --isolation off.",
            home_dir.display(),
            repository_path.display()
        );
        Ok(repository_path)
    }
    async fn create_worktree(
        repository_path: &Path,
        worktree_path: &Path,
        baseline_commit: &str,
        baseline_ref: &str,
    ) -> Result<()> {
        if let Some(parent) = worktree_path.parent() {
            tokio::fs::create_dir_all(parent).await.with_context(|| {
                format!("Failed to create recovery directory {}", parent.display())
            })?;
        }
        let mut add: Vec<&OsStr> = vec!["add".as_ref(), "--detach".as_ref()];
        if sparse::scoped(worktree_path) {
            add.push("--no-checkout".as_ref());
        }
        add.extend([worktree_path.as_os_str(), baseline_commit.as_ref()]);
        if let Err(err) = run_git_worktree(repository_path, &add).await {
            if let Err(err) = delete_ref(repository_path, baseline_ref).await {
                tracing::warn!(%err, "failed to clean up baseline ref after worktree creation error");
            }
            return Err(err.context("Failed to create isolated recovery worktree"));
        }

        Ok(())
    }

    pub(crate) fn id(&self) -> &RecoveryId {
        &self.point.id
    }

    pub(crate) fn execution_path(&self) -> &Path {
        &self.execution_path
    }

    pub(crate) fn source_path(&self) -> &Path {
        &self.point.project_path
    }

    /// Reopen the newest finished recovery worktree of `session_id`, so a
    /// resumed run (`bonsai -c <id> -p ...`) continues on top of its own
    /// earlier changes instead of a fresh copy of the source checkout.
    ///
    /// Returns `Ok(None)` when the session has no reusable worktree.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read or the point cannot be reactivated.
    pub(crate) async fn reopen_for_session(
        storage: Storage,
        project_path: &Path,
        session_id: crate::storage::SessionId,
    ) -> Result<Option<Self>> {
        let Some(point) = Self::session_point(&storage, project_path, session_id).await? else {
            return Ok(None);
        };
        anyhow::ensure!(
            point.state != RecoveryState::Active || !storage.is_session_live(session_id).await?,
            "Recovery session {session_id} is live in another Bonsai process."
        );
        Self::reactivate(storage, project_path, point)
            .await
            .map(Some)
    }

    /// The worktree `session_id` works in, if it has one that can still be
    /// used or landed: active (its owner is gone, which the caller's session
    /// claim proves), ready, or failed, with the directory still present.
    /// Reads only; [`Self::reactivate`] puts it back to work.
    ///
    /// # Errors
    ///
    /// Fails when the path cannot be resolved or storage cannot be read.
    pub(crate) async fn session_point(
        storage: &Storage,
        project_path: &Path,
        session_id: crate::storage::SessionId,
    ) -> Result<Option<RecoveryPoint>> {
        let project_path = canonical_path(project_path)?;
        let points = storage
            .session_recovery_points(&[session_id.as_i64()])
            .await?;
        let point = points.into_iter().find(|point| {
            point.project_path == project_path
                && matches!(
                    point.state,
                    RecoveryState::Active | RecoveryState::Ready | RecoveryState::Failed
                )
        });
        // An unavailable worktree must never silently redirect edits to the checkout.
        if let Some(point) = &point {
            anyhow::ensure!(
                point.worktree_path.as_deref().is_some_and(Path::is_dir),
                "Session {session_id} has a missing recovery worktree"
            );
        }
        Ok(point)
    }

    /// What `session_id` changed apart from the project's own files, if it
    /// still waits for a decision.
    ///
    /// # Errors
    ///
    /// As [`Self::session_point`].
    pub(crate) async fn waiting(
        storage: &Storage,
        project_path: &Path,
        session_id: crate::storage::SessionId,
    ) -> Result<Option<Waiting>> {
        if let Some(point) = Self::session_point(storage, project_path, session_id).await? {
            return Ok(Some(Waiting::Session(point)));
        }
        let project_path = canonical_path(project_path)?;
        let combined = storage.combined_results(&[session_id.as_i64()]).await?;
        Ok(combined
            .into_iter()
            .map(|(_, point)| point)
            .find(|point| point.project_path == project_path)
            .map(Waiting::Combined))
    }

    /// Resolve a session's checkout without claiming it or activating a worktree.
    ///
    /// # Errors
    ///
    /// Fails for missing or redirected checkouts and invalid recovery records.
    pub(crate) async fn session_execution_root(
        storage: &Storage,
        project: &Path,
        session: crate::storage::SessionId,
    ) -> Result<PathBuf> {
        anyhow::ensure!(project.canonicalize()? == project, "Project was redirected");
        let Some(point) = Self::session_point(storage, project, session).await? else {
            return Ok(project.to_owned());
        };
        let expected = managed_worktree_path(storage.home_dir(), &point.repository_path, &point.id);
        anyhow::ensure!(
            point.worktree_path.as_ref() == Some(&expected),
            "Unexpected worktree location"
        );
        let home = storage.home_dir().canonicalize()?;
        let root = managed_worktree_path(&home, &point.repository_path, &point.id)
            .join(project.strip_prefix(&point.repository_path)?);
        anyhow::ensure!(
            root.canonicalize()? == root && root.is_dir(),
            "Worktree was redirected"
        );
        Ok(root)
    }

    /// Marks `point` active again and opens it for the run that continues it.
    ///
    /// # Errors
    ///
    /// Fails when the point has no worktree, the project is not inside its
    /// repository, or storage cannot be updated.
    pub(crate) async fn reactivate(
        storage: Storage,
        project_path: &Path,
        point: RecoveryPoint,
    ) -> Result<Self> {
        let project_path = canonical_path(project_path)?;
        // Another client can take the checkout between lookup and resume.
        // Lock before changing any state, then reject an obsolete selection.
        let lease = checkout::CheckoutLease::take(storage.home_dir(), &point.id)?;
        let current = storage.recovery_point(&point.id).await?;
        ensure_actionable(&current)?;
        anyhow::ensure!(
            current.session_id == point.session_id && current.worktree_path == point.worktree_path,
            "Recovery {} changed while resuming. Try again.",
            point.id
        );
        let worktree_path = point
            .worktree_path
            .clone()
            .context("Recovery worktree is no longer available")?;
        let relative = project_path
            .strip_prefix(&point.repository_path)
            .with_context(|| {
                format!(
                    "Project path {} is not inside repository {}",
                    project_path.display(),
                    point.repository_path.display()
                )
            })?;
        storage
            .mark_recovery_state(&point.id, RecoveryState::Active, None, None, false)
            .await?;
        let point = storage.recovery_point(&point.id).await?;
        Ok(Self {
            _lease: lease,
            storage,
            point,
            execution_path: project_in(&worktree_path, relative),
        })
    }

    /// The managed worktree root (not the project subdirectory inside it).
    pub(crate) fn worktree_path(&self) -> Option<&Path> {
        self.point.worktree_path.as_deref()
    }

    /// Baseline commit and per-file changes of the captured result.
    ///
    /// # Errors
    ///
    /// Fails when the result has not been captured or Git cannot diff it.
    pub(crate) async fn diff_summary(&self) -> Result<RecoveryDiffSummary> {
        let result_ref = self
            .point
            .result_ref
            .as_deref()
            .context("Recovery point has no captured result")?;
        let repository = &self.point.repository_path;
        let base_commit = run_git_stdout(
            repository,
            &[
                "rev-parse",
                &format!("{}^{{commit}}", self.point.baseline_ref),
            ],
        )
        .await?;
        let changed_files =
            changed_files_between(repository, &self.point.baseline_ref, Some(result_ref)).await?;
        Ok(RecoveryDiffSummary {
            base_commit,
            changed_files,
        })
    }

    /// What to do with the worktree after the terminal closes.
    async fn farewell(&self) -> String {
        let point = &self.point;
        let unchanged = match &point.result_ref {
            Some(result) => {
                changed_files_between(&point.repository_path, &point.baseline_ref, Some(result))
                    .await
                    .is_ok_and(|files| files.is_empty())
            }
            None => false,
        };
        if unchanged {
            return format!(
                "This session worked in a separate copy. Nothing in it is left to apply. Remove it: bonsai recovery discard {}",
                self.id()
            );
        }
        format!(
            "This session worked in a separate copy. Review and apply its changes: bonsai recovery inspect {}",
            self.id()
        )
    }

    pub(crate) async fn finalize(&mut self) -> Result<()> {
        match capture_result(&self.storage, &self.point).await {
            Ok(point) => {
                self.point = point;
                Ok(())
            }
            Err(err) => {
                let message = format!("{err:#}");
                if let Err(mark_err) = self
                    .storage
                    .mark_recovery_state(
                        &self.point.id,
                        RecoveryState::Failed,
                        None,
                        Some(&message),
                        false,
                    )
                    .await
                {
                    tracing::warn!(error = %mark_err, "failed to persist recovery capture failure");
                }
                Err(err)
            }
        }
    }
}

pub(crate) async fn execute(command: RecoveryCommand) -> Result<()> {
    let storage = Storage::open().await?;
    let print = |mut text: String| {
        text.push('\n');
        crate::write_stdout(&text)
    };
    let result = match command {
        RecoveryCommand::List => list(&storage).await.and_then(print),
        RecoveryCommand::Inspect { id } => inspect(&storage, &id).await.and_then(print),
        RecoveryCommand::Merge { id } => merge(&storage, &id).await.and_then(print),
        RecoveryCommand::Keep { id, branch } => {
            keep(&storage, &id, branch.as_deref()).await.and_then(print)
        }
        RecoveryCommand::Discard { id } => discard(&storage, &id).await.and_then(print),
        RecoveryCommand::Diff { id, stat, paths } => diff(&storage, &id, stat, &paths).await,
    };
    storage.close().await;
    result
}

/// Run the interactive UI in the checkout its session belongs to. Returns the
/// session to open next when the user moved to one in another checkout.
///
/// # Errors
///
/// Fails when storage, the checkout, the UI or the final capture fails.
pub(crate) async fn run_tui(
    resume: Option<crate::cli::ResumeTarget>,
    mode: RecoveryMode,
    accessibility: crate::tui::accessibility::TuiAccessibility,
    issue: Option<crate::forge::IssueTarget>,
    prompt: Option<String>,
    add_dirs: Vec<String>,
) -> Result<Option<crate::storage::SessionId>> {
    let mut startup = crate::startup::StartupTimer::new("interactive");
    let source_path = std::env::current_dir().context("Failed to determine current directory")?;
    // Before a worktree is made for it.
    let issue = match issue {
        Some(target) => Some(read_issue(&source_path, &target).await?),
        None => None,
    };
    let storage = Storage::open().await?;
    startup.record("storage");
    let autonomy = storage
        .approval_level()
        .await?
        .unwrap_or(ApprovalLevel::Balanced);
    let mut recovery = select_recovery(&storage, &source_path, resume, mode, autonomy).await?;
    let context = recovery.as_ref().map(|workspace| {
        crate::bootstrap::TuiRunContext::for_recovery(
            workspace.execution_path().to_path_buf(),
            workspace.source_path().to_path_buf(),
            workspace.id().clone(),
        )
    });
    if let Some(workspace) = recovery.as_ref() {
        eprintln!(
            "Working in a separate copy of the project at {}. Your files change only when you apply it: bonsai recovery inspect {}",
            workspace.execution_path().display(),
            workspace.id()
        );
    }
    let context = context
        .unwrap_or_else(|| crate::bootstrap::TuiRunContext::for_project(source_path))
        .with_issue(issue)
        .with_prompt(prompt)
        .with_add_dirs(add_dirs);
    let run_result =
        crate::bootstrap::run_tui(resume, context, storage.clone(), autonomy, accessibility).await;
    let result = finish_interactive_recovery(recovery.as_mut(), run_result).await;
    // The TUI and recovery share a single pool. Finalization still needs it,
    // and explicitly timing the final WAL checkpoint keeps exit stalls visible.
    let closing = std::time::Instant::now();
    storage.close().await;
    tracing::info!(
        elapsed_ms = closing.elapsed().as_millis() as u64,
        "TUI storage pool closed"
    );
    result
}

async fn read_issue(
    project: &Path,
    target: &crate::forge::IssueTarget,
) -> Result<crate::forge::Issue> {
    use crate::forge::{Issue, IssueState};
    let issue = Issue::read(&crate::util::gh::Gh::new(project), target).await?;
    let state = match issue.state {
        IssueState::Open => "",
        IssueState::Closed => " (closed)",
    };
    eprintln!("{}{state}\n{}", issue.address.url(), issue.title);
    Ok(issue)
}

async fn finish_interactive_recovery<T>(
    recovery: Option<&mut RecoveryWorkspace>,
    run_result: Result<T>,
) -> Result<T> {
    if let Some(workspace) = recovery {
        if let Err(finalize_err) = workspace.finalize().await {
            if run_result.is_ok() {
                return Err(finalize_err);
            }
            tracing::warn!(error = %finalize_err, "failed to finalize interactive recovery point after TUI failure");
        } else {
            eprintln!("{}", workspace.farewell().await);
        }
    }
    run_result
}
async fn select_recovery(
    storage: &Storage,
    source_path: &Path,
    resume: Option<crate::cli::ResumeTarget>,
    mode: RecoveryMode,
    autonomy: ApprovalLevel,
) -> Result<Option<RecoveryWorkspace>> {
    let target_session = match (resume, mode) {
        (_, RecoveryMode::Off) | (None, _) => None,
        (Some(crate::cli::ResumeTarget::Session(id)), _) => {
            Some(crate::storage::SessionId::from_raw(id))
        }
        (Some(crate::cli::ResumeTarget::Latest), _) => storage
            .recent_sessions_for_project(source_path, 1)
            .await?
            .first()
            .map(|session| session.id),
    };
    let existing = if let Some(id) = target_session {
        RecoveryWorkspace::reopen_for_session(storage.clone(), source_path, id).await?
    } else {
        None
    };
    let recovery = match existing {
        Some(workspace) => Some(workspace),
        None => {
            let workspace =
                RecoveryWorkspace::prepare(storage.clone(), source_path, mode, autonomy).await?;
            if let (Some(workspace), Some(id)) = (&workspace, target_session)
                && let Some(snapshot) = storage.load_runtime_session_snapshot(id).await?
                && snapshot.summary.project_path
                    == crate::storage::canonical_project_path(source_path)
                && !storage.is_session_live(id).await?
            {
                storage.attach_recovery_session(workspace.id(), id).await?;
            }
            workspace
        }
    };
    Ok(recovery)
}

async fn list(storage: &Storage) -> Result<String> {
    let points = storage.list_recovery_points(100).await?;
    if points.is_empty() {
        return Ok("No recovery points.".to_owned());
    }
    let mut lines = vec!["ID\tSTATE\tSESSION\tNEXT\tPROJECT".to_owned()];
    for point in points {
        let activity = recovery_activity(storage, &point).await?;
        let subagent = storage.subagent_checkout(&point.id).await?;
        let session = point
            .session_id
            .or(subagent.as_ref().map(|subagent| subagent.session_id))
            .map(|id| id.to_string())
            .unwrap_or_else(|| "-".to_string());
        let task = subagent.map_or_else(String::new, |subagent| {
            format!("\ttask {} ({})", subagent.task_id, subagent.agent)
        });
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}{task}",
            point.id,
            activity.label(),
            session,
            activity.next_action(),
            point.project_path.display()
        ));
    }
    Ok(lines.join("\n"))
}

/// What to tell someone who comes back to `session` while results of its
/// subagents still wait to be applied. Those of a run that was cut off are not
/// in the conversation.
///
/// # Errors
///
/// Fails when storage cannot be read.
pub(crate) async fn open_results_notice(
    storage: &Storage,
    session: crate::storage::SessionId,
) -> Result<Option<String>> {
    let open = storage.open_subagent_checkouts(session).await?;
    let Some(first) = open.first() else {
        return Ok(None);
    };
    let count = match open.len() {
        1 => "A subagent's result is".to_owned(),
        count => format!("{count} results of subagents are"),
    };
    let mut notice = format!(
        "{count} not applied yet. See one with `bonsai recovery inspect {}`:\n",
        first.recovery_id
    );
    for checkout in &open {
        notice.push_str(&format!(
            "\n- `{}` {}",
            checkout.recovery_id,
            checkout.headline()
        ));
    }
    Ok(Some(notice))
}

async fn inspect(storage: &Storage, id: &RecoveryId) -> Result<String> {
    let point = ensure_result(storage, id).await?;
    let result_ref = point
        .result_ref
        .as_deref()
        .context("Recovery point has no captured result")?;
    let stat = run_git_stdout(
        &point.repository_path,
        &["diff", "--stat", &point.baseline_ref, result_ref],
    )
    .await?;
    let names = run_git_stdout(
        &point.repository_path,
        &["diff", "--name-status", &point.baseline_ref, result_ref],
    )
    .await?;
    let subagent = storage.subagent_checkout(id).await?;
    let session = point
        .session_id
        .or(subagent.as_ref().map(|subagent| subagent.session_id))
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let mut lines = vec![
        format!("Recovery: {}", point.id),
        format!("State: {}", point.state.as_db_str()),
        format!("Project: {}", point.project_path.display()),
        format!("Session: {session}"),
    ];
    if let Some(subagent) = subagent {
        lines.extend(subagent.describe());
    }
    if stat.is_empty() {
        lines.push("Changes: none".to_owned());
    } else {
        lines.push(format!("\n{stat}"));
        if !names.is_empty() {
            lines.push(format!("\n{names}"));
        }
    }
    if let Some(path) = point.worktree_path {
        lines.push(format!("\nWorktree: {}", path.display()));
    }
    if let Some(branch) = point.branch_name {
        lines.push(format!("Branch: {branch}"));
    }
    if let Some(error) = point.error {
        lines.push(format!("Error: {error}"));
    }
    Ok(lines.join("\n"))
}

async fn diff(storage: &Storage, id: &RecoveryId, stat: bool, paths: &[String]) -> Result<()> {
    let point = ensure_result(storage, id).await?;
    let result_ref = point
        .result_ref
        .as_deref()
        .context("Recovery point has no captured result")?;
    let mut args = vec![OsString::from("diff")];
    if stat {
        args.push(OsString::from("--stat"));
    }
    args.push(OsString::from(&point.baseline_ref));
    args.push(OsString::from(result_ref));
    if !paths.is_empty() {
        args.push(OsString::from("--"));
        args.extend(paths.iter().map(OsString::from));
    }
    let output = run_git_bytes(&point.repository_path, args, &[]).await?;
    crate::write_stdout_bytes(&output).context("Failed to write recovery diff")
}

/// Per-file line counts between `from` and `to` (the working tree when `None`),
/// with paths relative to the repository root. Renames are reported as a
/// deletion plus an addition so every path a caller may review is listed.
///
/// # Errors
///
/// Fails when Git cannot produce the diff.
pub(crate) async fn changed_files_between(
    repository: &Path,
    from: &str,
    to: Option<&str>,
) -> Result<Vec<ChangedFile>> {
    let mut range = vec![from];
    range.extend(to);
    let mut numstat_args = vec!["diff", "--no-renames", "--numstat", "-z"];
    numstat_args.extend(&range);
    let mut status_args = vec!["diff", "--no-renames", "--name-status", "-z"];
    status_args.extend(&range);
    let numstat = run_git_bytes(repository, numstat_args.iter().map(OsString::from), &[]).await?;
    let status = run_git_bytes(repository, status_args.iter().map(OsString::from), &[]).await?;
    Ok(parse_changed_files(&numstat, &status))
}

/// Paths changed in the working tree of the repository containing `path`
/// (tracked edits, deletions, and untracked files), relative to that
/// repository's root, plus the root itself.
///
/// # Errors
///
/// Fails when `path` is not inside a Git work tree.
pub(crate) async fn working_tree_changes(path: &Path) -> Result<(PathBuf, Vec<WorkingTreeChange>)> {
    let root = worktree_root(path).await?;
    let status = run_git_bytes(
        &root,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ]
        .into_iter()
        .map(OsString::from),
        &[],
    )
    .await?;
    Ok((root, parse_porcelain(&status)))
}

/// The commit `HEAD` points at, or `None` in a repository without commits.
pub(crate) async fn head_commit(repository: &Path) -> Option<String> {
    optional_git_stdout(repository, &["rev-parse", "--verify", "HEAD"])
        .await
        .ok()
        .flatten()
}

/// One `git status --porcelain` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkingTreeChange {
    pub path: String,
    pub untracked: bool,
}

fn parse_porcelain(status: &[u8]) -> Vec<WorkingTreeChange> {
    status
        .split(|byte| *byte == 0)
        .filter(|record| record.len() > 3)
        .map(|record| WorkingTreeChange {
            path: String::from_utf8_lossy(&record[3..]).into_owned(),
            untracked: record.starts_with(b"??"),
        })
        .collect()
}

fn parse_changed_files(numstat: &[u8], name_status: &[u8]) -> Vec<ChangedFile> {
    let mut kinds = std::collections::HashMap::new();
    let mut fields = name_status
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    while let (Some(code), Some(path)) = (fields.next(), fields.next()) {
        let kind = match code.first() {
            Some(b'A') => ChangeKind::Added,
            Some(b'D') => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        kinds.insert(String::from_utf8_lossy(path).into_owned(), kind);
    }
    numstat
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let mut parts = record.splitn(3, '\t');
            let added = parts.next()?.parse().unwrap_or(0);
            let removed = parts.next()?.parse().unwrap_or(0);
            let path = parts.next()?.to_string();
            let kind = kinds.get(&path).copied().unwrap_or(ChangeKind::Modified);
            Some(ChangedFile {
                path,
                added,
                removed,
                kind,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryActivity {
    Starting,
    Live,
    Stale,
    Ready,
    Failed,
    Merged,
    Kept,
    Discarded,
}

impl RecoveryActivity {
    const fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Live => "live",
            Self::Stale => "stale",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Merged => "merged",
            Self::Kept => "kept",
            Self::Discarded => "discarded",
        }
    }

    const fn next_action(self) -> &'static str {
        match self {
            Self::Starting | Self::Live => "wait",
            Self::Stale | Self::Failed => "inspect",
            Self::Ready => "merge|keep|discard",
            Self::Merged | Self::Kept | Self::Discarded => "-",
        }
    }
}

async fn recovery_activity(storage: &Storage, point: &RecoveryPoint) -> Result<RecoveryActivity> {
    match point.state {
        RecoveryState::Active if checkout::checkout_in_use(storage.home_dir(), &point.id) => {
            Ok(RecoveryActivity::Live)
        }
        RecoveryState::Active => {
            if let Some(session_id) = point.session_id
                && storage.is_session_live(session_id).await?
            {
                return Ok(RecoveryActivity::Live);
            }
            // A subagent holds its lease from the start, so without one it is
            // gone, however recent it is.
            if point.session_id.is_none()
                && point.updated_at_ms >= now_ms().saturating_sub(RECOVERY_STARTUP_GRACE_MS)
                && storage.subagent_checkout(&point.id).await?.is_none()
            {
                Ok(RecoveryActivity::Starting)
            } else {
                Ok(RecoveryActivity::Stale)
            }
        }
        RecoveryState::Ready => Ok(RecoveryActivity::Ready),
        RecoveryState::Failed => Ok(RecoveryActivity::Failed),
        RecoveryState::Merged => Ok(RecoveryActivity::Merged),
        RecoveryState::Kept => Ok(RecoveryActivity::Kept),
        RecoveryState::Discarded => Ok(RecoveryActivity::Discarded),
    }
}

/// Applies the captured result to the source working tree (three-way when
/// the source moved on) and removes the worktree. Returns what was done.
///
/// # Errors
///
/// Fails, applying nothing, when the run is live, the result conflicts with
/// the source, or Git fails.
pub(crate) async fn merge(storage: &Storage, id: &RecoveryId) -> Result<String> {
    let point = ensure_result(storage, id).await?;
    ensure_actionable(&point)?;
    ensure_prerequisites_settled(storage, id).await?;
    let result_ref = point
        .result_ref
        .as_deref()
        .context("Recovery point has no captured result")?;
    ensure_nothing_waits_inside(storage, &point).await?;
    let open =
        conflicts::open_conflicts(&point.repository_path, &point.baseline_ref, result_ref).await?;
    anyhow::ensure!(open.is_empty(), conflicts::open_reason(&open));
    let source_match = verify_source_state(storage.home_dir(), &point, result_ref).await?;

    // Apply the change from what the source holds now: the run's baseline
    // when nothing moved, or a three-way merge of the run's result onto a
    // source that later merges or edits changed. Only the working tree is
    // written; the index and HEAD stay as the user left them.
    let (from, to) = match &source_match {
        SourceMatch::Baseline => (point.baseline_ref.clone(), result_ref.to_string()),
        SourceMatch::Result => (String::new(), String::new()),
        SourceMatch::Moved { current_tree } => {
            let merged = three_way_result(&point, current_tree, result_ref).await?;
            (current_tree.clone(), merged)
        }
    };
    if !from.is_empty() {
        let patch = run_git_bytes(
            &point.repository_path,
            [
                OsString::from("diff"),
                OsString::from("--binary"),
                OsString::from("--full-index"),
                OsString::from(&from),
                OsString::from(&to),
            ],
            &[],
        )
        .await?;
        if !patch.is_empty() {
            run_git_with_input(&point.repository_path, &["apply", "--check"], &patch)
                .await
                .with_context(|| {
                    format!(
                        "The source working tree changed while merging recovery {id}; nothing was applied. Retry the merge."
                    )
                })?;
            run_git_with_input(&point.repository_path, &["apply"], &patch).await?;
        }
    }
    release_parts(storage, id).await?;
    cleanup_managed_recovery(&point).await?;
    storage
        .mark_recovery_state(id, RecoveryState::Merged, None, None, true)
        .await?;
    include_in_enclosing_result(storage, &point).await?;
    Ok(match source_match {
        SourceMatch::Moved { .. } => format!(
            "Merged recovery {id} into {} on top of changes made since it started.",
            point.project_path.display()
        ),
        SourceMatch::Baseline | SourceMatch::Result => format!(
            "Merged recovery {id} into {}.",
            point.project_path.display()
        ),
    })
}

/// Three-way merge of the run's result onto the source's current tree, with
/// the run's baseline as the merge base. Returns the merged tree id, or fails
/// naming every file both sides changed incompatibly.
async fn three_way_result(
    point: &RecoveryPoint,
    current_tree: &str,
    result_ref: &str,
) -> Result<String> {
    let result_tree = run_git_stdout(
        &point.repository_path,
        &["rev-parse", &format!("{result_ref}^{{tree}}")],
    )
    .await?;
    match merge_tree(point, current_tree, &result_tree).await? {
        MergeTree::Merged(tree) => Ok(tree),
        MergeTree::Conflicts(conflicts) => anyhow::bail!(
            "Recovery {} conflicts with changes made to the source since it started ({}). Nothing was applied. Resolve it in the session with /finish or in Review, or use `bonsai recovery keep {}` to resolve it on a branch.",
            point.id,
            if conflicts.is_empty() {
                "conflicting changes".to_string()
            } else {
                conflicts.join(", ")
            },
            point.id
        ),
    }
}

/// What `git merge-tree` made of the run's result on the source's tree.
enum MergeTree {
    /// A clean merge: the merged tree id.
    Merged(String),
    /// Files both sides changed incompatibly (may be empty when Git names none).
    Conflicts(Vec<String>),
}

/// Merges `result_tree` onto `current_tree` with the run's baseline as the
/// base. Writes only objects; no ref, index or working tree changes.
async fn merge_tree(
    point: &RecoveryPoint,
    current_tree: &str,
    result_tree: &str,
) -> Result<MergeTree> {
    let output = merge_tree_output(point, current_tree, result_tree, "--name-only").await?;
    read_merge_tree(&format!("recovery {}", point.id), &output)
}

/// [`merge_tree`] as Git prints it in `format`.
async fn merge_tree_output(
    point: &RecoveryPoint,
    current_tree: &str,
    result_tree: &str,
    format: &str,
) -> Result<std::process::Output> {
    let repository = &point.repository_path;
    // Git before 2.45 merges commits only, so the trees get unreferenced ones.
    let current = commit_of_tree(repository, current_tree).await?;
    let result = commit_of_tree(repository, result_tree).await?;
    git_output(
        repository,
        [
            "merge-tree",
            "--write-tree",
            format,
            &format!("--merge-base={}", point.baseline_ref),
            &current,
            &result,
        ]
        .into_iter()
        .map(OsString::from),
        &[],
        None,
    )
    .await
}

/// Reads what `git merge-tree` printed and how it exited.
fn read_merge_tree(what: &str, output: &std::process::Output) -> Result<MergeTree> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let merged_tree = lines.next().unwrap_or_default().trim().to_string();
    match output.status.code() {
        Some(0) if !merged_tree.is_empty() => Ok(MergeTree::Merged(merged_tree)),
        // Git also exits with 1 when it cannot merge at all, but then prints no tree.
        Some(1) if !merged_tree.is_empty() => Ok(MergeTree::Conflicts(
            lines
                .take_while(|line| !line.is_empty())
                .map(str::to_string)
                .collect(),
        )),
        _ => {
            ensure_git_success(output)?;
            anyhow::bail!("git merge-tree returned no tree for {what}")
        }
    }
}

/// An unreferenced commit of `tree`. Its fixed dates make a repeated call
/// name the same object instead of adding another.
async fn commit_of_tree(repository: &Path, tree: &str) -> Result<String> {
    const EPOCH: &str = "@0 +0000";
    let mut env = recovery_identity().to_vec();
    env.push(("GIT_AUTHOR_DATE", OsString::from(EPOCH)));
    env.push(("GIT_COMMITTER_DATE", OsString::from(EPOCH)));
    let args = ["commit-tree", tree, "-m", "Bonsai recovery: merge input"];
    run_git_stdout_os(repository, args.map(OsString::from), &env).await
}

/// How a merge of a worktree's result would land on the source right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MergeOutlook {
    /// The source still holds the run's baseline: the change applies as is.
    Clean,
    /// The source moved on, but the change merges three-way without conflict.
    ThreeWay,
    /// The source already holds the run's result.
    Applied,
    /// Merging would conflict in these files; a merge applies nothing.
    Conflicts(Vec<String>),
    /// The project's changes are in the worktree, and these files still hold
    /// conflict markers; a merge applies nothing.
    Open(Vec<String>),
}

impl MergeOutlook {
    /// The wire name of the outlook.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::ThreeWay => "three_way",
            Self::Applied => "applied",
            Self::Conflicts(_) => "conflicts",
            Self::Open(_) => "open",
        }
    }
}

/// What landing a worktree would do, without doing it: the run's change as
/// per-file diffs, and how a merge would go against the source as it is now.
#[derive(Debug, Clone)]
pub(crate) struct WorktreePreview {
    pub files: Vec<crate::diff::FileDiff>,
    /// Changed files listed without content: binary, too large, or past the
    /// file cap.
    pub omitted: Vec<ChangedFile>,
    pub merge: MergeOutlook,
}

/// Files shown with content in a preview; the rest are listed by name.
const PREVIEW_MAX_FILES: usize = 200;
/// Larger blobs are listed by name only.
const PREVIEW_MAX_BLOB_BYTES: usize = 512 * 1024;

/// Previews landing the worktree of recovery `id`.
///
/// Reads only: the worktree and the source are snapshotted into tree
/// objects through private indexes. No ref, index, state or file changes, so
/// a preview can run while the agent works and never races a real landing.
///
/// # Errors
///
/// Fails when the point has no worktree or result to show, or Git fails.
pub(crate) async fn preview(storage: &Storage, id: &RecoveryId) -> Result<WorktreePreview> {
    // Each preview gets its own private indexes: two clients can ask at once.
    static PREVIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = PREVIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let point = storage.recovery_point(id).await?;
    let repository = &point.repository_path;
    let live_worktree = point.worktree_path.as_deref().filter(|path| {
        path.is_dir() && matches!(point.state, RecoveryState::Active | RecoveryState::Failed)
    });
    let result_tree = match (live_worktree, point.result_ref.as_deref()) {
        (Some(worktree), _) => {
            let index =
                managed_index_path(storage.home_dir(), id, &format!("preview-result-{call}"));
            snapshot_tree(worktree, &index).await?
        }
        (None, Some(result_ref)) => {
            run_git_stdout(
                repository,
                &["rev-parse", &format!("{result_ref}^{{tree}}")],
            )
            .await?
        }
        (None, None) => anyhow::bail!("Recovery {id} has no worktree or result to preview"),
    };
    let baseline_tree = run_git_stdout(
        repository,
        &["rev-parse", &format!("{}^{{tree}}", point.baseline_ref)],
    )
    .await?;
    let changed = changed_files_between(repository, &baseline_tree, Some(&result_tree)).await?;
    let mut files = Vec::new();
    let mut omitted = Vec::new();
    for file in changed {
        if files.len() >= PREVIEW_MAX_FILES {
            omitted.push(file);
            continue;
        }
        let old = match file.kind {
            ChangeKind::Added => None,
            _ => blob_text(repository, &baseline_tree, &file.path).await?,
        };
        let new = match file.kind {
            ChangeKind::Deleted => None,
            _ => blob_text(repository, &result_tree, &file.path).await?,
        };
        // A side that exists but has no text (binary or too large) lists
        // the file without content.
        let diff = match (file.kind, old, new) {
            (ChangeKind::Added, None, Some(new)) => {
                crate::diff::build_file_diff(file.path.clone(), None, &new)
            }
            (ChangeKind::Deleted, Some(old), None) => {
                crate::diff::build_deleted_file_diff(file.path.clone(), &old)
            }
            (ChangeKind::Modified, Some(old), Some(new)) => {
                crate::diff::build_file_diff(file.path.clone(), Some(&old), &new)
            }
            _ => {
                omitted.push(file);
                continue;
            }
        };
        files.push(diff);
    }
    let index = managed_index_path(storage.home_dir(), id, &format!("preview-source-{call}"));
    let current_tree = snapshot_source(&point, &index).await?;
    let merge = merge_outlook(&point, &current_tree, &baseline_tree, &result_tree).await?;
    Ok(WorktreePreview {
        files,
        omitted,
        merge,
    })
}
async fn merge_outlook(
    point: &RecoveryPoint,
    current_tree: &str,
    baseline_tree: &str,
    result_tree: &str,
) -> Result<MergeOutlook> {
    let open =
        conflicts::open_conflicts(&point.repository_path, baseline_tree, result_tree).await?;
    let merge = if !open.is_empty() {
        MergeOutlook::Open(open)
    } else if current_tree == baseline_tree {
        MergeOutlook::Clean
    } else if current_tree == result_tree {
        MergeOutlook::Applied
    } else {
        match merge_tree(point, current_tree, result_tree).await? {
            MergeTree::Merged(_) => MergeOutlook::ThreeWay,
            MergeTree::Conflicts(files) => MergeOutlook::Conflicts(files),
        }
    };
    Ok(merge)
}

/// A file's text in `tree`, or None when it is binary or too large to show.
async fn blob_text(repository: &Path, tree: &str, path: &str) -> Result<Option<String>> {
    object_text(repository, &format!("{tree}:{path}")).await
}

async fn object_size(repository: &Path, object: &str) -> Result<usize> {
    run_git_stdout(repository, &["cat-file", "-s", object])
        .await?
        .parse()
        .context("git cat-file -s returned no size")
}

/// A blob's text, or None when it is binary or too large to show.
async fn object_text(repository: &Path, object: &str) -> Result<Option<String>> {
    if object_size(repository, object).await? > PREVIEW_MAX_BLOB_BYTES {
        return Ok(None);
    }
    let bytes = run_git_bytes(
        repository,
        ["cat-file", "blob", object].into_iter().map(OsString::from),
        &[],
    )
    .await?;
    if bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

/// Saves the captured result as a branch and removes the worktree.
///
/// # Errors
///
/// Fails when the run is live, the branch name is invalid or taken, or Git fails.
pub(crate) async fn keep(
    storage: &Storage,
    id: &RecoveryId,
    requested_branch: Option<&str>,
) -> Result<String> {
    let point = ensure_result(storage, id).await?;
    ensure_actionable(&point)?;
    ensure_nothing_waits_inside(storage, &point).await?;
    let result_ref = point
        .result_ref
        .as_deref()
        .context("Recovery point has no captured result")?;
    let branch = requested_branch
        .map(str::to_string)
        .unwrap_or_else(|| format!("bonsai/recovery-{}", short_id(id)));
    run_git_stdout(
        &point.repository_path,
        &["check-ref-format", "--branch", &branch],
    )
    .await?;
    run_git(
        &point.repository_path,
        [
            OsString::from("branch"),
            OsString::from(&branch),
            OsString::from(result_ref),
        ],
        &[],
    )
    .await?;
    release_parts(storage, id).await?;
    cleanup_managed_recovery(&point).await?;
    storage
        .mark_recovery_state(id, RecoveryState::Kept, Some(&branch), None, true)
        .await?;
    Ok(format!("Kept recovery {id} as branch {branch}."))
}

/// Removes the worktree and its refs without applying anything.
///
/// # Errors
///
/// Fails when the run is live or Git fails.
pub(crate) async fn discard(storage: &Storage, id: &RecoveryId) -> Result<String> {
    let point = storage.recovery_point(id).await?;
    ensure_actionable(&point)?;
    ensure_not_live(storage, &point).await?;
    ensure_nothing_waits_inside(storage, &point).await?;
    release_parts(storage, id).await?;
    cleanup_managed_recovery(&point).await?;
    storage
        .mark_recovery_state(id, RecoveryState::Discarded, None, None, true)
        .await?;
    Ok(format!("Discarded recovery {id}."))
}

async fn ensure_result(storage: &Storage, id: &RecoveryId) -> Result<RecoveryPoint> {
    let point = storage.recovery_point(id).await?;
    match point.state {
        RecoveryState::Active => {
            ensure_not_live(storage, &point).await?;
            capture_result(storage, &point).await
        }
        RecoveryState::Failed => capture_result(storage, &point).await,
        _ => Ok(point),
    }
}

/// A subagent that built on another's files has only its own changes in its
/// result. Without the other's, they would land incomplete.
async fn ensure_prerequisites_settled(storage: &Storage, id: &RecoveryId) -> Result<()> {
    let Some(checkout) = storage.subagent_checkout(id).await? else {
        return Ok(());
    };
    for need in &checkout.needs {
        // A result that was combined with others lands with them.
        let combined = storage
            .subagent_checkout(need)
            .await?
            .and_then(|need| need.part_of);
        let need = combined.as_ref().unwrap_or(need);
        let state = storage.recovery_point(need).await?.state;
        anyhow::ensure!(
            matches!(
                state,
                RecoveryState::Merged | RecoveryState::Kept | RecoveryState::Discarded
            ),
            "Recovery {id} builds on {need}, which is not applied yet. Run `bonsai recovery merge {need}` first."
        );
    }
    Ok(())
}

/// A run in a worktree can leave results of subagents that apply to that
/// worktree. It must stay until each of them is settled.
async fn ensure_nothing_waits_inside(storage: &Storage, point: &RecoveryPoint) -> Result<()> {
    let Some(worktree) = point.worktree_path.as_deref() else {
        return Ok(());
    };
    let open = storage.open_recovery_points().await?;
    let ids: Vec<&str> = open
        .iter()
        .filter(|inside| same_folder(&inside.repository_path, worktree))
        .map(|inside| inside.id.as_str())
        .collect();
    anyhow::ensure!(
        ids.is_empty(),
        "Subagents of recovery {} left results that are not applied to it yet: {}. Merge, keep or discard them first.",
        point.id,
        ids.join(", ")
    );
    Ok(())
}

/// After `point` was applied to the worktree of a run that has already ended,
/// make it part of that run's result.
async fn include_in_enclosing_result(storage: &Storage, point: &RecoveryPoint) -> Result<()> {
    let open = storage.open_recovery_points().await?;
    let enclosing = open.iter().find(|enclosing| {
        enclosing
            .worktree_path
            .as_deref()
            .is_some_and(|worktree| same_folder(&point.repository_path, worktree))
    });
    // A run that is still going captures its own result in the end.
    if let Some(enclosing) = enclosing.filter(|point| point.state == RecoveryState::Ready) {
        capture_result(storage, enclosing).await?;
    }
    Ok(())
}

/// The project's folder in a worktree. Without the trailing slash that joining
/// an empty path leaves, which would show in messages and prompts.
fn project_in(worktree: &Path, relative: &Path) -> PathBuf {
    worktree.join(relative).components().collect()
}

fn same_folder(left: &Path, right: &Path) -> bool {
    left == right
        || matches!((left.canonicalize(), right.canonicalize()), (Ok(left), Ok(right)) if left == right)
}

async fn ensure_not_live(storage: &Storage, point: &RecoveryPoint) -> Result<()> {
    let activity = recovery_activity(storage, point).await?;
    anyhow::ensure!(
        !matches!(
            activity,
            RecoveryActivity::Starting | RecoveryActivity::Live
        ),
        "Recovery {} is still {}; wait for the run to finish before changing it",
        point.id,
        activity.label()
    );
    Ok(())
}

async fn capture_result(storage: &Storage, point: &RecoveryPoint) -> Result<RecoveryPoint> {
    ensure_actionable(point)?;
    let worktree_path = point
        .worktree_path
        .as_deref()
        .context("Recovery worktree is no longer available")?;
    anyhow::ensure!(
        worktree_path.is_dir(),
        "Recovery worktree {} is missing",
        worktree_path.display()
    );
    let result_ref = format!("{RECOVERY_REF_ROOT}/{}/result", point.id);
    let index_path = managed_index_path(storage.home_dir(), &point.id, "result");
    snapshot_commit(
        worktree_path,
        &index_path,
        Some(&point.baseline_ref),
        &result_ref,
        &format!("Bonsai recovery {}: result", point.id),
    )
    .await?;
    storage.mark_recovery_ready(&point.id, &result_ref).await?;
    storage.recovery_point(&point.id).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceMatch {
    /// The source still holds the run's starting content.
    Baseline,
    /// The source already holds the run's result.
    Result,
    /// The source changed since the run started; merge three-way.
    Moved { current_tree: String },
}

async fn verify_source_state(
    home_dir: &Path,
    point: &RecoveryPoint,
    result_ref: &str,
) -> Result<SourceMatch> {
    let index_path = managed_index_path(home_dir, &point.id, "verify");
    let current_tree = snapshot_source(point, &index_path).await?;
    let baseline_tree = run_git_stdout(
        &point.repository_path,
        &["rev-parse", &format!("{}^{{tree}}", point.baseline_ref)],
    )
    .await?;
    if current_tree == baseline_tree {
        return Ok(SourceMatch::Baseline);
    }
    let result_tree = run_git_stdout(
        &point.repository_path,
        &["rev-parse", &format!("{result_ref}^{{tree}}")],
    )
    .await?;
    if current_tree == result_tree {
        return Ok(SourceMatch::Result);
    }
    Ok(SourceMatch::Moved { current_tree })
}

fn ensure_actionable(point: &RecoveryPoint) -> Result<()> {
    anyhow::ensure!(
        matches!(
            point.state,
            RecoveryState::Active | RecoveryState::Ready | RecoveryState::Failed
        ),
        "Recovery {} is already {}",
        point.id,
        point.state.as_db_str()
    );
    Ok(())
}

/// Remove a point's worktree. Its commits stay.
async fn remove_managed_worktree(point: &RecoveryPoint) -> Result<()> {
    if let Some(worktree_path) = point.worktree_path.as_deref() {
        remove_worktree(&point.repository_path, worktree_path).await?;
        remove_folder_if_present(&checkout::build_folder(worktree_path)).await?;
    }
    Ok(())
}

async fn cleanup_managed_recovery(point: &RecoveryPoint) -> Result<()> {
    remove_managed_worktree(point).await?;
    if let Some(result_ref) = point.result_ref.as_deref() {
        delete_ref(&point.repository_path, result_ref).await?;
    }
    delete_ref(&point.repository_path, &point.baseline_ref).await?;
    Ok(())
}

async fn repository_root(project_path: &Path) -> Result<PathBuf> {
    let root = worktree_root(project_path)
        .await
        .with_context(|| format!("{} is not a Git repository", project_path.display()))?;
    canonical_path(&root)
}

fn canonical_path(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path)
        .with_context(|| format!("Failed to resolve path {}", path.display()))
}

fn generated_recovery_id(repository_path: &Path) -> RecoveryId {
    let timestamp = now_ms().max(0);
    let sequence = RECOVERY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let repository_hash = blake3::hash(repository_path.as_os_str().as_encoded_bytes());
    RecoveryId::from_generated(format!(
        "{timestamp}-{}-{sequence}-{}",
        std::process::id(),
        &repository_hash.to_hex()[..8]
    ))
}

/// The part of a recovery id that names its branch: a generated id without
/// the repository hash, which is the same for every point in a repository.
/// Cutting a fixed number of characters off the end split the timestamp and
/// left names like `bonsai/recovery--7481-0-16aa6747`.
fn short_id(id: &RecoveryId) -> &str {
    let value = id.as_str();
    value
        .rsplit_once('-')
        .filter(|(head, hash)| {
            !head.is_empty() && hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .map_or(value, |(head, _)| head)
}

fn managed_worktree_path(home_dir: &Path, repository_path: &Path, id: &RecoveryId) -> PathBuf {
    let hash = blake3::hash(repository_path.as_os_str().as_encoded_bytes());
    home_dir
        .join("worktrees")
        .join(&hash.to_hex()[..12])
        .join(id.as_str())
}

fn managed_index_path(home_dir: &Path, id: &RecoveryId, purpose: &str) -> PathBuf {
    home_dir
        .join("recovery")
        .join("indexes")
        .join(format!("{}-{purpose}.index", id.as_str()))
}

/// Commit every file of the working tree and point `reference` at it.
async fn snapshot_commit(
    repository_path: &Path,
    index_path: &Path,
    parent: Option<&str>,
    reference: &str,
    message: &str,
) -> Result<String> {
    let commit = commit_snapshot(repository_path, index_path, parent, message).await?;
    run_git(
        repository_path,
        [
            OsString::from("update-ref"),
            OsString::from(reference),
            OsString::from(&commit),
        ],
        &[],
    )
    .await?;
    Ok(commit)
}

/// Commit every file of the working tree without a ref that names it.
async fn commit_snapshot(
    repository_path: &Path,
    index_path: &Path,
    parent: Option<&str>,
    message: &str,
) -> Result<String> {
    let tree = snapshot_tree(repository_path, index_path).await?;
    commit_tree(repository_path, tree, parent, message).await
}

async fn commit_tree(
    repository_path: &Path,
    tree: String,
    parent: Option<&str>,
    message: &str,
) -> Result<String> {
    let mut args = vec![OsString::from("commit-tree"), OsString::from(tree)];
    if let Some(parent) = parent {
        args.push(OsString::from("-p"));
        args.push(OsString::from(parent));
    }
    args.push(OsString::from("-m"));
    args.push(OsString::from(message));
    run_git_stdout_os(repository_path, args, &recovery_identity()).await
}

/// Who Bonsai's own bookkeeping commits are by, never the user's work.
fn recovery_identity() -> [(&'static str, OsString); 4] {
    [
        ("GIT_AUTHOR_NAME", OsString::from("Bonsai Recovery")),
        ("GIT_AUTHOR_EMAIL", OsString::from("recovery@bonsai.local")),
        ("GIT_COMMITTER_NAME", OsString::from("Bonsai Recovery")),
        (
            "GIT_COMMITTER_EMAIL",
            OsString::from("recovery@bonsai.local"),
        ),
    ]
}

/// Every file under `repository_path` that Git does not ignore, as a tree
/// object. Works through the private index at `index_path`, so the real index,
/// refs and files stay as they are.
///
/// # Errors
///
/// Fails when the private index cannot be written or Git fails.
pub(crate) async fn snapshot_tree(repository_path: &Path, index_path: &Path) -> Result<String> {
    let selection = sparse::listed(repository_path).await?;
    snapshot_paths(repository_path, index_path, selection).await
}

async fn snapshot_source(point: &RecoveryPoint, index_path: &Path) -> Result<String> {
    let selection = match &point.worktree_path {
        Some(worktree) => sparse::listed(worktree).await?,
        None => None,
    };
    snapshot_paths(&point.repository_path, index_path, selection).await
}

async fn snapshot_paths(
    repository_path: &Path,
    index_path: &Path,
    selection: Option<Vec<String>>,
) -> Result<String> {
    if let Some(parent) = index_path.parent() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!(
                "Failed to create recovery index directory {}",
                parent.display()
            )
        })?;
    }
    remove_file_if_present(index_path).await?;
    let index_env = [("GIT_INDEX_FILE", index_path.as_os_str().to_owned())];
    let head = optional_git_stdout(repository_path, &["rev-parse", "--verify", "HEAD"]).await?;
    let initialize = if head.is_some() {
        vec![OsString::from("read-tree"), OsString::from("HEAD")]
    } else {
        vec![OsString::from("read-tree"), OsString::from("--empty")]
    };
    let result = async {
        run_git(repository_path, initialize, &index_env).await?;
        if let Some(paths) = selection {
            sparse::stage(repository_path, paths, &index_env).await?;
        } else {
            run_git(
                repository_path,
                ["add", "-A", "--", "."].map(OsString::from),
                &index_env,
            )
            .await?;
        }
        run_git_stdout_os(repository_path, [OsString::from("write-tree")], &index_env).await
    }
    .await;
    if let Err(err) = remove_file_if_present(index_path).await {
        tracing::warn!(path = %index_path.display(), error = %err, "failed to remove temporary recovery index");
    }
    result
}

async fn remove_file_if_present(path: &Path) -> Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("Failed to remove {}", path.display())),
    }
}

async fn remove_folder_if_present(path: &Path) -> Result<()> {
    match tokio::fs::remove_dir_all(path).await {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("Failed to remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Pauses before `git worktree` is tried again.
const WORKTREE_PAUSES: [Duration; 4] = [
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
];

/// Run `git worktree` with `args`.
///
/// Git reads the entries of all worktrees for that, and gives up on one that
/// another command is still writing. Tasks that start together would stop each
/// other. Git says so only in the user's language and leaves nothing behind,
/// so any failure is tried again.
async fn run_git_worktree(repository_path: &Path, args: &[&OsStr]) -> Result<()> {
    let run = || {
        let args = std::iter::once("worktree".as_ref()).chain(args.iter().copied());
        run_git(repository_path, args.map(OsStr::to_owned), &[])
    };
    let Err(first) = run().await else {
        return Ok(());
    };
    for pause in WORKTREE_PAUSES {
        tokio::time::sleep(pause).await;
        if run().await.is_ok() {
            return Ok(());
        }
    }
    Err(first)
}

async fn remove_worktree(repository_path: &Path, worktree_path: &Path) -> Result<()> {
    if worktree_path.exists() {
        let remove = [
            "remove".as_ref(),
            "--force".as_ref(),
            worktree_path.as_os_str(),
        ];
        if let Err(err) = run_git_worktree(repository_path, &remove).await
            && worktree_path.exists()
        {
            return Err(err);
        }
    }
    run_git_worktree(repository_path, &["prune".as_ref()]).await
}

async fn delete_ref(repository_path: &Path, reference: &str) -> Result<()> {
    if optional_git_stdout(repository_path, &["rev-parse", "--verify", reference])
        .await?
        .is_some()
    {
        run_git(
            repository_path,
            [
                OsString::from("update-ref"),
                OsString::from("-d"),
                OsString::from(reference),
            ],
            &[],
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Bonsai Test")
            .env("GIT_AUTHOR_EMAIL", "test@bonsai.local")
            .env("GIT_COMMITTER_NAME", "Bonsai Test")
            .env("GIT_COMMITTER_EMAIL", "test@bonsai.local")
            .output()
            .expect("git should run");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    pub(crate) async fn recovery_fixture() -> (tempfile::TempDir, Storage, PathBuf) {
        let root = tempfile::TempDir::new().expect("temp directory should open");
        let repository = root.path().join("project");
        std::fs::create_dir_all(&repository).expect("repository should be created");
        git(&repository, &["init", "--quiet"]);
        std::fs::write(repository.join("tracked.txt"), "committed\n")
            .expect("tracked file should be written");
        git(&repository, &["add", "tracked.txt"]);
        git(&repository, &["commit", "--quiet", "-m", "initial"]);
        std::fs::write(repository.join("tracked.txt"), "staged\n")
            .expect("staged content should be written");
        git(&repository, &["add", "tracked.txt"]);
        std::fs::write(repository.join("tracked.txt"), "working\n")
            .expect("working content should be written");
        std::fs::write(repository.join("untracked.txt"), "starting untracked\n")
            .expect("untracked file should be written");
        let storage = Storage::open_at(root.path().join("bonsai/bonsai.db"))
            .await
            .expect("storage should open");
        let project_id = storage
            .ensure_project(&repository)
            .await
            .expect("project should persist");
        crate::permissions::PermissionManager::load_workspace_trust(storage.clone(), project_id)
            .await
            .expect("trust permissions should load")
            .allow_for_project(crate::workspace_trust::PROJECT_TRUST_PATTERN)
            .await
            .expect("project should be trusted");
        (root, storage, repository)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_and_finish_keep_the_exact_checkout_path() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let sibling = base.join("project");
        std::fs::create_dir(&sibling).unwrap();
        git(&sibling, &["init", "--quiet"]);
        std::fs::write(sibling.join("other.txt"), "unrelated").unwrap();

        for name in ["project ", "project\n", "project\r"] {
            let repo = base.join(name);
            let nested = repo.join("module");
            std::fs::create_dir_all(&nested).unwrap();
            git(&repo, &["init", "--quiet"]);
            std::fs::write(nested.join("ours.txt"), "edit").unwrap();
            assert_eq!(repository_root(&nested).await.unwrap(), repo);
            let (worktree, changes) = working_tree_changes(&nested).await.unwrap();
            assert_eq!(worktree, repo);
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].path, "module/ours.txt");
            let checkout = crate::finish::Checkout::read(&nested).await.unwrap();
            assert_eq!(checkout.repository, repo);
            assert!(checkout.head.is_none());
        }
        assert_eq!(
            std::fs::read(sibling.join("other.txt")).unwrap(),
            b"unrelated"
        );
    }

    #[tokio::test]
    async fn a_worktree_is_added_while_another_one_is_still_being_written() {
        let (root, _storage, repository) = recovery_fixture().await;
        // What Git has written of another worktree when it is halfway.
        let other = repository.join(".git/worktrees/other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("gitdir"), "elsewhere/.git\n").unwrap();
        std::fs::write(other.join("HEAD"), "ref: refs/heads/other\n").unwrap();
        std::fs::write(other.join("commondir"), "").unwrap();
        let add = |name: &str| {
            let path = root.path().join(name);
            let repository = &repository;
            async move {
                RecoveryWorkspace::create_worktree(repository, &path, "HEAD", "refs/bonsai/none")
                    .await
                    .map(|()| path)
            }
        };
        assert!(add("never").await.is_err());
        assert!(!root.path().join("never").exists());

        let finish = async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            std::fs::remove_dir_all(&other).unwrap();
        };
        let (path, ()) = tokio::join!(add("soon"), finish);
        assert!(path.unwrap().join("tracked.txt").is_file());
    }

    #[test]
    fn recovery_mode_auto_only_isolates_mutating_autonomy() {
        assert!(!RecoveryMode::Auto.should_isolate(ApprovalLevel::Ask));
        assert!(!RecoveryMode::Auto.should_isolate(ApprovalLevel::Conservative));
        assert!(RecoveryMode::Auto.should_isolate(ApprovalLevel::Balanced));
        assert!(RecoveryMode::Auto.should_isolate(ApprovalLevel::AutoAccept));
        assert!(RecoveryMode::Auto.should_isolate(ApprovalLevel::Yolo));
    }

    #[test]
    fn recovery_mode_explicit_values_override_autonomy() {
        assert!(!RecoveryMode::Off.should_isolate(ApprovalLevel::Yolo));
        assert!(RecoveryMode::Worktree.should_isolate(ApprovalLevel::Ask));
    }

    #[test]
    fn porcelain_entries_keep_paths_and_untracked_flag() {
        let entries = parse_porcelain(b" M src/a.rs\0?? new file.rs\0D  gone.rs\0");
        assert_eq!(
            entries,
            vec![
                WorkingTreeChange {
                    path: "src/a.rs".into(),
                    untracked: false
                },
                WorkingTreeChange {
                    path: "new file.rs".into(),
                    untracked: true
                },
                WorkingTreeChange {
                    path: "gone.rs".into(),
                    untracked: false
                },
            ]
        );
    }

    #[test]
    fn changed_files_parse_numstat_and_kinds() {
        let numstat = b"12\t340\tsrc/a.rs\0-\t-\tlogo.png\x003\t0\tnew.rs\0";
        let status = b"M\0src/a.rs\0A\0logo.png\0D\0new.rs\0";
        let files = parse_changed_files(numstat, status);
        assert_eq!(
            files,
            vec![
                ChangedFile {
                    path: "src/a.rs".into(),
                    added: 12,
                    removed: 340,
                    kind: ChangeKind::Modified
                },
                ChangedFile {
                    path: "logo.png".into(),
                    added: 0,
                    removed: 0,
                    kind: ChangeKind::Added
                },
                ChangedFile {
                    path: "new.rs".into(),
                    added: 3,
                    removed: 0,
                    kind: ChangeKind::Deleted
                },
            ]
        );
    }

    #[test]
    fn branch_names_keep_the_whole_timestamp() {
        let id = RecoveryId::from_generated("1765012345678-7481-0-16aa6747".to_string());
        assert_eq!(short_id(&id), "1765012345678-7481-0");
        let generated = generated_recovery_id(Path::new("/tmp/project"));
        let name = format!("bonsai/recovery-{}", short_id(&generated));
        assert!(!name.contains("--"), "{name}");
        let custom = RecoveryId::from_generated("nightly".to_string());
        assert_eq!(short_id(&custom), "nightly");
    }

    #[test]
    fn generated_ids_are_valid_and_distinct() {
        let first = generated_recovery_id(Path::new("/tmp/project"));
        let second = generated_recovery_id(Path::new("/tmp/project"));
        assert_ne!(first, second);
        assert!(RecoveryId::parse(first.as_str()).is_ok());
        assert!(RecoveryId::parse(second.as_str()).is_ok());
    }

    #[tokio::test]
    async fn recovery_checkout_excludes_a_second_resume_before_session_claim() -> Result<()> {
        let (_root, storage, repository) = recovery_fixture().await;
        let mut first = RecoveryWorkspace::prepare(
            storage.clone(),
            &repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await?
        .unwrap();
        let id = first.id().clone();
        let session = storage
            .start_session(
                &repository,
                "anthropic",
                "test-model",
                crate::provider::ReasoningSelection::default(),
            )
            .await?;
        storage.attach_recovery_session(&id, session).await?;
        first.finalize().await?;
        drop(first);

        // Both terminals saw the same ready point before either claimed
        // the session. Model this ordering directly, without a timer.
        let ready = storage.recovery_point(&id).await?;
        assert_eq!(ready.state, RecoveryState::Ready);
        let owner =
            RecoveryWorkspace::reactivate(storage.clone(), &repository, ready.clone()).await?;
        assert!(!storage.is_session_live(session).await?);
        let refused = RecoveryWorkspace::reactivate(storage.clone(), &repository, ready).await;
        assert!(refused.is_err(), "two terminals entered one worktree");
        assert!(ensure_result(&storage, &id).await.is_err());
        assert_eq!(
            storage.recovery_point(&id).await?.state,
            RecoveryState::Active
        );

        // An interrupted process releases its lease without capturing.
        // Another client can then recover, save and reopen the same files.
        let path = owner.execution_path().join("pending.txt");
        std::fs::write(&path, "only the owner wrote this")?;
        drop(owner);
        let mut next = RecoveryWorkspace::reopen_for_session(storage.clone(), &repository, session)
            .await?
            .unwrap();
        assert_eq!(next.id(), &id);
        assert_eq!(std::fs::read_to_string(&path)?, "only the owner wrote this");
        next.finalize().await?;
        drop(next);
        let saved = storage.recovery_point(&id).await?;
        assert_eq!(saved.state, RecoveryState::Ready);
        discard(&storage, &id).await?;
        assert!(
            RecoveryWorkspace::reactivate(storage.clone(), &repository, saved)
                .await
                .is_err()
        );
        assert_eq!(
            storage.recovery_point(&id).await?.state,
            RecoveryState::Discarded
        );
        Ok(())
    }

    #[tokio::test]
    async fn resumed_session_reopens_its_recovery_worktree_with_prior_changes() {
        let (_root, storage, repository) = recovery_fixture().await;
        let mut first = RecoveryWorkspace::prepare(
            storage.clone(),
            &repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .expect("recovery should prepare")
        .expect("worktree should be enabled");
        let session_id = storage
            .start_session(
                &repository,
                "anthropic",
                "test-model",
                crate::provider::ReasoningSelection::default(),
            )
            .await
            .expect("session should start");
        storage
            .attach_recovery_session(first.id(), session_id)
            .await
            .expect("session should attach");
        let review = format!("bonsai recovery inspect {}", first.id());
        assert!(first.farewell().await.ends_with(&review), "not captured");
        first.finalize().await.expect("result should capture");
        let nothing_left = format!("bonsai recovery discard {}", first.id());
        assert!(first.farewell().await.ends_with(&nothing_left));

        std::fs::write(first.execution_path().join("created.txt"), "first run\n")
            .expect("isolated file should be created");
        first.finalize().await.expect("result should capture");
        assert!(first.farewell().await.ends_with(&review));
        let summary = first.diff_summary().await.expect("diff should summarize");
        assert!(
            summary
                .changed_files
                .iter()
                .any(|file| file.path == "created.txt" && file.kind == ChangeKind::Added)
        );

        let first_id = first.id().clone();
        drop(first);
        let reopened =
            RecoveryWorkspace::reopen_for_session(storage.clone(), &repository, session_id)
                .await
                .expect("lookup should succeed")
                .expect("the session's worktree should be reused");
        assert_eq!(reopened.id(), &first_id);
        assert_eq!(
            std::fs::read_to_string(reopened.execution_path().join("created.txt"))
                .expect("prior change should be present"),
            "first run\n"
        );
        assert_eq!(
            storage
                .recovery_point(reopened.id())
                .await
                .expect("point should load")
                .state,
            RecoveryState::Active
        );

        let other_session = crate::storage::SessionId::from_raw(session_id.as_i64() + 1000);
        assert!(
            RecoveryWorkspace::reopen_for_session(storage, &repository, other_session)
                .await
                .expect("lookup should succeed")
                .is_none()
        );
    }

    #[tokio::test]
    async fn isolated_recovery_preserves_dirty_start_and_merges_result() {
        let (_root, storage, repository) = recovery_fixture().await;
        let index_before = run_git_stdout(&repository, &["write-tree"])
            .await
            .expect("index tree should be readable");
        let mut workspace = RecoveryWorkspace::prepare(
            storage.clone(),
            &repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .expect("recovery should prepare")
        .expect("worktree should be enabled");
        assert_eq!(
            std::fs::read_to_string(workspace.execution_path().join("tracked.txt"))
                .expect("isolated tracked file should exist"),
            "working\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.execution_path().join("untracked.txt"))
                .expect("isolated untracked file should exist"),
            "starting untracked\n"
        );
        std::fs::write(
            workspace.execution_path().join("tracked.txt"),
            "agent result\n",
        )
        .expect("isolated file should be changed");
        std::fs::write(workspace.execution_path().join("created.txt"), "created\n")
            .expect("isolated file should be created");
        workspace.finalize().await.expect("result should capture");
        let id = workspace.id().clone();

        merge(&storage, &id).await.expect("result should merge");

        assert_eq!(
            std::fs::read_to_string(repository.join("tracked.txt"))
                .expect("source tracked file should exist"),
            "agent result\n"
        );
        assert_eq!(
            std::fs::read_to_string(repository.join("created.txt"))
                .expect("source created file should exist"),
            "created\n"
        );
        assert_eq!(
            run_git_stdout(&repository, &["write-tree"])
                .await
                .expect("index tree should remain readable"),
            index_before,
            "merge-back must not modify the user's Git index"
        );
        let point = storage
            .recovery_point(&id)
            .await
            .expect("record should remain");
        assert_eq!(point.state, RecoveryState::Merged);
        assert!(point.worktree_path.is_none());
    }

    pub(super) async fn isolated_run(
        storage: &Storage,
        repository: &Path,
        edits: &[(&str, &str)],
    ) -> RecoveryId {
        let mut workspace = RecoveryWorkspace::prepare(
            storage.clone(),
            repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .expect("recovery should prepare")
        .expect("worktree should be enabled");
        for (path, content) in edits {
            let file = workspace.execution_path().join(path);
            std::fs::create_dir_all(file.parent().expect("worktree folder"))
                .expect("isolated folder should be created");
            std::fs::write(file, content).expect("isolated file should be written");
        }
        workspace.finalize().await.expect("result should capture");
        workspace.id().clone()
    }

    #[tokio::test]
    async fn parallel_results_on_different_files_merge_one_after_another() {
        let (_root, storage, repository) = recovery_fixture().await;
        std::fs::write(repository.join("other.txt"), "one\ntwo\nthree\n")
            .expect("shared file should be written");
        let first = isolated_run(
            &storage,
            &repository,
            &[("tracked.txt", "first agent\n"), ("a.txt", "a\n")],
        )
        .await;
        let second = isolated_run(
            &storage,
            &repository,
            &[("other.txt", "one\ntwo\nTHREE\n"), ("b.txt", "b\n")],
        )
        .await;

        merge(&storage, &first).await.expect("first merges cleanly");
        // The user commits between merges; the index and HEAD both move.
        git(&repository, &["add", "-A"]);
        git(&repository, &["commit", "--quiet", "-m", "land first"]);
        std::fs::write(repository.join("other.txt"), "ONE\ntwo\nthree\n")
            .expect("source edit after start");
        merge(&storage, &second)
            .await
            .expect("second merges onto the moved source");

        let read = |path: &str| {
            std::fs::read_to_string(repository.join(path)).expect("merged file should exist")
        };
        assert_eq!(read("tracked.txt"), "first agent\n");
        assert_eq!(read("a.txt"), "a\n");
        assert_eq!(read("b.txt"), "b\n");
        assert_eq!(read("other.txt"), "ONE\ntwo\nTHREE\n");
        assert_eq!(
            storage
                .recovery_point(&second)
                .await
                .expect("point should load")
                .state,
            RecoveryState::Merged
        );
    }

    #[tokio::test]
    async fn merge_refuses_conflicting_source_edits_and_leaves_source_untouched() {
        let (_root, storage, repository) = recovery_fixture().await;
        let mut workspace = RecoveryWorkspace::prepare(
            storage.clone(),
            &repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .expect("recovery should prepare")
        .expect("worktree should be enabled");
        std::fs::write(
            workspace.execution_path().join("tracked.txt"),
            "agent result\n",
        )
        .expect("isolated file should be changed");
        workspace.finalize().await.expect("result should capture");
        let id = workspace.id().clone();
        std::fs::write(repository.join("tracked.txt"), "concurrent edit\n")
            .expect("source should change");

        let error = merge(&storage, &id)
            .await
            .expect_err("concurrent source edit must block merge");

        let message = error.to_string();
        assert!(message.contains("conflicts with changes"), "{message}");
        assert!(message.contains("tracked.txt"), "{message}");
        assert_eq!(
            std::fs::read_to_string(repository.join("tracked.txt"))
                .expect("source tracked file should exist"),
            "concurrent edit\n",
            "a refused merge leaves the source untouched"
        );
        discard(&storage, &id)
            .await
            .expect("blocked recovery should still be discardable");
    }

    #[tokio::test]
    async fn a_git_error_is_not_reported_as_a_conflict() {
        let (_root, _storage, repository) = recovery_fixture().await;
        // Git 2.43 rejects a side it cannot merge with exit 1, the conflict
        // status, and only stderr. An alias reproduces that on every version.
        let alias = "alias.reject=!echo 'main - not something we can merge' >&2; exit 1";
        let output = git_output(
            &repository,
            ["-c", alias, "reject"].map(OsString::from),
            &[],
            None,
        )
        .await
        .expect("git should run");
        assert_eq!(output.status.code(), Some(1));

        let Err(error) = read_merge_tree("recovery test", &output) else {
            panic!("a Git error must not read as a merge outcome");
        };

        let message = error.to_string();
        assert!(
            message.contains("not something we can merge"),
            "the error keeps Git's stderr: {message}"
        );
    }

    #[tokio::test]
    async fn recovery_activity_distinguishes_starting_live_and_stale_runs() {
        let (_root, storage, repository) = recovery_fixture().await;
        let workspace = RecoveryWorkspace::prepare(
            storage.clone(),
            &repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .expect("recovery should prepare")
        .expect("worktree should be enabled");
        let id = workspace.id().clone();
        let mut point = storage
            .recovery_point(&id)
            .await
            .expect("point should load");
        assert_eq!(
            recovery_activity(&storage, &point).await.unwrap(),
            RecoveryActivity::Live
        );
        // A crash before session attachment releases the OS lock. Retain
        // the startup grace and heartbeat fallback for unleased worktrees.
        drop(workspace);
        assert_eq!(
            recovery_activity(&storage, &point)
                .await
                .expect("activity should resolve"),
            RecoveryActivity::Starting
        );

        let session_id = storage
            .start_session(
                &repository,
                "anthropic",
                "test-model",
                crate::provider::ReasoningSelection::default(),
            )
            .await
            .expect("session should start");
        storage
            .attach_recovery_session(&id, session_id)
            .await
            .expect("session should attach");
        storage
            .record_session_heartbeat(session_id, true)
            .await
            .expect("heartbeat should record");
        point = storage
            .recovery_point(&id)
            .await
            .expect("point should reload");
        assert_eq!(
            recovery_activity(&storage, &point)
                .await
                .expect("activity should resolve"),
            RecoveryActivity::Live
        );
        assert!(ensure_result(&storage, &id).await.is_err());

        storage
            .set_session_heartbeat_for_tests(
                session_id,
                now_ms() - crate::storage::PEER_LIVENESS_THRESHOLD_MS - 1,
            )
            .await
            .expect("heartbeat should become stale");
        point = storage
            .recovery_point(&id)
            .await
            .expect("point should reload");
        assert_eq!(
            recovery_activity(&storage, &point)
                .await
                .expect("activity should resolve"),
            RecoveryActivity::Stale
        );

        let recovered = ensure_result(&storage, &id)
            .await
            .expect("stale result should capture");
        assert_eq!(recovered.state, RecoveryState::Ready);
        discard(&storage, &id)
            .await
            .expect("recovered result should be discardable");
    }

    #[tokio::test]
    async fn workspace_session_attachment_tracks_tui_session_rotation() {
        let (_root, storage, repository) = recovery_fixture().await;
        let workspace = RecoveryWorkspace::prepare(
            storage.clone(),
            &repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .expect("recovery should prepare")
        .expect("worktree should be enabled");
        let id = workspace.id().clone();
        let session_id = storage
            .start_session(
                &repository,
                "anthropic",
                "test-model",
                crate::provider::ReasoningSelection::default(),
            )
            .await
            .expect("session should start");

        assert!(
            storage
                .attach_recovery_workspace_session(workspace.execution_path(), session_id)
                .await
                .expect("workspace attachment should resolve")
        );
        assert_eq!(
            storage
                .recovery_point(&id)
                .await
                .expect("point should reload")
                .session_id,
            Some(session_id)
        );
        assert!(discard(&storage, &id).await.is_err());
        drop(workspace);
        discard(&storage, &id)
            .await
            .expect("recovery should be discardable");
    }
}
