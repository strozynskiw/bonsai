//! Parallel agents for `bonsai serve`: one [`Controller`] per loaded session,
//! up to an operator-set limit.
//!
//! Within one server, at most one loaded session runs in the workspace
//! itself. Other Bonsai processes (a TUI, `bonsai -p`, an editor over ACP)
//! are not coordinated with: they share the checkout freely. When that one is working, a new
//! session (one that has never run) gets its own managed Git worktree: a
//! recovery point snapshotting the checkout, uncommitted changes included.
//! A session keeps its worktree across reloads until its work is merged,
//! kept as a branch, or discarded. A session that already ran in the
//! workspace is never moved; it waits for the workspace instead.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context;

use super::controller::{Controller, FinishedRun, SessionFactory};
use crate::recovery::{RecoveryMode, RecoveryWorkspace, Waiting};
use crate::storage::{RecoveryPoint, SessionId, SessionRunSelection, Storage};

/// Loaded sessions when the operator does not choose.
pub(crate) const DEFAULT_AGENTS: usize = 3;
/// The most `--agents` accepts: each loaded agent holds a runtime, and each
/// working one a model stream and its child processes.
pub(crate) const MAX_AGENTS: usize = 8;

/// Why a session could not be loaded or landed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PoolError {
    /// Another agent works in the checkout and this session cannot move to a
    /// worktree (it already ran there, or isolation is unavailable).
    #[error("Another agent is working in this checkout")]
    CheckoutBusy,
    /// Every slot holds a working agent.
    #[error("Every agent slot is in use")]
    Full,
    /// The session itself still runs.
    #[error("The session is still running")]
    SessionBusy,
    /// The session has no worktree to land.
    #[error("The session has no worktree")]
    NoWorktree,
    /// A worktree was asked for and cannot be made here (not a Git
    /// repository, an untrusted workspace, or a conflicted index).
    #[error("This workspace cannot give the session a worktree")]
    WorktreeUnavailable,
    /// Nothing was committed.
    #[error(transparent)]
    Finish(#[from] crate::finish::FinishError),
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

/// What to do with a finished worktree's changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Landing {
    /// Apply them to the checkout.
    Merge,
    /// Save them as a branch.
    Keep,
    /// Drop them.
    Discard,
}

impl Landing {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "merge" => Some(Self::Merge),
            "keep" => Some(Self::Keep),
            "discard" => Some(Self::Discard),
            _ => None,
        }
    }
}

// The session list needs stable targets for alert navigation, but never
// prompt text, choices, commands or the ability to answer them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum RequestKind {
    Approval,
    Question,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct PendingRequest {
    run_id: Option<String>,
    request_id: u64,
    kind: RequestKind,
}

impl PendingRequest {
    pub(super) fn is_question(&self) -> bool {
        self.kind == RequestKind::Question
    }
}

/// A loaded session as the session list reports it.
#[derive(Debug, Clone)]
pub(crate) struct LoadedAgent {
    pub(crate) id: SessionId,
    pub(crate) pending: Vec<PendingRequest>,
    pub(crate) autonomy: crate::tool::ApprovalLevel,
    pub(crate) working: bool,
    pub(crate) last_finished: Option<FinishedRun>,
    pub(crate) todos: Option<crate::storage::server_api::TodoProgress>,
    pub(crate) activity: Option<String>,
    pub(crate) quiet_ms: Option<u128>,
    pub(crate) cost_micros: Option<u64>,
}

struct Slot {
    controller: Arc<Controller>,
    /// `None`: the session runs in the workspace itself.
    workspace: Option<RecoveryWorkspace>,
    used: u64,
}

/// Where the caller wants a session to run when it loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Isolation {
    /// The checkout when it is free; a worktree for a fresh session when it
    /// is not; otherwise wait for the checkout.
    #[default]
    Auto,
    /// Its own new worktree, snapshotting the checkout as it is now, even
    /// when the checkout is free. The user's explicit choice.
    Worktree,
    /// The checkout only: wait for it rather than take a worktree.
    Checkout,
}

/// Where a session about to load will run.
enum Placement {
    Checkout,
    Existing(Box<RecoveryPoint>),
    NewWorktree,
}

pub(crate) struct AgentPool {
    pub(super) root: PathBuf,
    pub(super) storage: Storage,
    factory: Arc<dyn SessionFactory>,
    limit: usize,
    slots: std::sync::Mutex<HashMap<SessionId, Slot>>,
    /// Serializes loading, releasing and landing, so placement decisions and
    /// the limit are checked against a stable set of slots.
    admission: tokio::sync::Mutex<()>,
    /// One commit at a time. Held without `admission`, because commit hooks
    /// can run for minutes and other agents must keep working meanwhile.
    finishing: tokio::sync::Mutex<()>,
    /// The session whose worktree that commit is made in.
    landing: std::sync::Mutex<Option<SessionId>>,
    pub(super) closed: AtomicBool,
    clock: AtomicU64,
    /// Shared by HTTP mutations and the queue worker: no manual command can
    /// overtake a pending first message or race its policy check.
    pub(crate) commands: Arc<tokio::sync::Mutex<()>>,
    pub(crate) queue: super::queue::QueueSupervisor,
}

impl std::fmt::Debug for AgentPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentPool")
            .field("root", &self.root)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl AgentPool {
    /// # Errors
    ///
    /// Fails when `root` cannot be resolved.
    pub(crate) fn new(
        root: &Path,
        storage: Storage,
        factory: Arc<dyn SessionFactory>,
        limit: usize,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            storage,
            factory,
            limit: limit.clamp(1, MAX_AGENTS),
            slots: std::sync::Mutex::new(HashMap::new()),
            admission: tokio::sync::Mutex::new(()),
            finishing: tokio::sync::Mutex::new(()),
            landing: std::sync::Mutex::new(None),
            closed: AtomicBool::new(false),
            clock: AtomicU64::new(0),
            commands: Arc::new(tokio::sync::Mutex::new(())),
            queue: super::queue::QueueSupervisor::default(),
        })
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Slot>> {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Durable state for a new session; it loads on its first resume.
    ///
    /// # Errors
    ///
    /// Fails when the pool is shut down or storage fails.
    pub(crate) async fn create(
        &self,
        selection: &SessionRunSelection,
    ) -> anyhow::Result<SessionId> {
        anyhow::ensure!(
            !self.closed.load(Ordering::Acquire),
            "Server is shutting down"
        );
        super::controller::create_session(&self.storage, &self.root, selection).await
    }

    /// Persist the New agent form's explicit policy before any runtime can load.
    ///
    /// # Errors
    /// Fails when the pool is closed or storage fails.
    pub(crate) async fn create_with_autonomy(
        &self,
        selection: &SessionRunSelection,
        level: crate::tool::ApprovalLevel,
    ) -> anyhow::Result<SessionId> {
        anyhow::ensure!(
            !self.closed.load(Ordering::Acquire),
            "Server is shutting down"
        );
        self.storage
            .start_server_session(&self.root, selection, Some(level))
            .await
    }

    /// Update live policies without waiting for any model stream to finish.
    ///
    /// # Errors
    /// Fails when one session's stored policy cannot be read or clamped.
    pub(crate) async fn refresh_autonomy(
        &self,
        default: crate::tool::ApprovalLevel,
        ceiling: crate::tool::ApprovalLevel,
    ) -> anyhow::Result<()> {
        let controllers: Vec<_> = self
            .slots()
            .values()
            .map(|slot| slot.controller.clone())
            .collect();
        for controller in controllers {
            controller.refresh_autonomy(default, ceiling).await?;
        }
        Ok(())
    }

    /// The controller of a loaded session.
    pub(crate) fn get(&self, id: SessionId) -> Option<Arc<Controller>> {
        let tick = self.tick();
        let mut slots = self.slots();
        let slot = slots.get_mut(&id)?;
        slot.used = tick;
        Some(slot.controller.clone())
    }

    /// The sessions loaded now.
    pub(crate) fn loaded_ids(&self) -> Vec<SessionId> {
        self.slots().keys().copied().collect()
    }

    /// The worktree a loaded session runs in, if any.
    #[cfg(test)]
    pub(crate) fn worktree(&self, id: SessionId) -> Option<PathBuf> {
        self.slots()
            .get(&id)
            .and_then(|slot| slot.workspace.as_ref())
            .map(|w| w.execution_path().to_path_buf())
    }

    /// Every loaded session and how many prompts wait on it.
    pub(crate) async fn loaded(&self) -> Vec<LoadedAgent> {
        let controllers: Vec<_> = self
            .slots()
            .iter()
            .map(|(id, slot)| (*id, slot.controller.clone()))
            .collect();
        let mut agents = Vec::with_capacity(controllers.len());
        for (id, controller) in controllers {
            // Read before the snapshot: an idle row must carry its latest end.
            let working = controller.is_busy().await;
            let (pending, (activity, quiet_ms), cost_micros, last_finished) = controller
                .snapshot()
                .await
                .map_or((Vec::new(), (None, None), None, None), |(control, sink)| {
                    let requests = control
                        .pending
                        .iter()
                        .map(|request| PendingRequest {
                            run_id: control.run_id.clone(),
                            request_id: super::controller::request_id(request),
                            kind: if matches!(
                                request,
                                crate::interaction::InteractionRequest::Question { .. }
                            ) {
                                RequestKind::Question
                            } else {
                                RequestKind::Approval
                            },
                        })
                        .collect();
                    (
                        requests,
                        sink.activity(),
                        sink.usage().2,
                        control.last_finished,
                    )
                });
            agents.push(LoadedAgent {
                id,
                pending,
                autonomy: controller.autonomy_level().await.unwrap_or_default(),
                working,
                last_finished,
                todos: controller.todo_progress().await,
                activity,
                quiet_ms,
                cost_micros,
            });
        }
        agents
    }

    /// Recorded goal time, plus the live run when the session is loaded.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn goal_elapsed_ms(
        &self,
        id: SessionId,
        goal_id: &str,
    ) -> anyhow::Result<u64> {
        match self.get(id) {
            Some(controller) => controller.goal_elapsed_ms(id, goal_id).await,
            None => self.storage.goal_elapsed_ms(id, goal_id, None).await,
        }
    }

    /// Loads `id` (idempotent), placing it in the checkout or a worktree.
    ///
    /// # Errors
    ///
    /// [`PoolError::CheckoutBusy`] when it must wait for the checkout,
    /// [`PoolError::Full`] when every slot holds a working agent, and
    /// [`PoolError::Failed`] when the claim or the runtime fails.
    pub(crate) async fn resume(
        &self,
        id: SessionId,
        selection: &SessionRunSelection,
    ) -> Result<(), PoolError> {
        self.resume_in(id, selection, Isolation::Auto).await
    }

    /// [`Self::resume`] with an explicit placement. With
    /// [`Isolation::Worktree`] a session that is not loaded and has no
    /// worktree yet moves into a new one; a loaded session stays where it is.
    ///
    /// # Errors
    ///
    /// As [`Self::resume`], plus [`PoolError::WorktreeUnavailable`] when a
    /// worktree was asked for and cannot be made.
    pub(crate) async fn resume_in(
        &self,
        id: SessionId,
        selection: &SessionRunSelection,
        isolation: Isolation,
    ) -> Result<(), PoolError> {
        let _admission = self.admission.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(anyhow::anyhow!("Server is shutting down").into());
        }
        self.ensure_not_landing(id)?;
        if let Some(controller) = self.get(id) {
            return Ok(controller.resume(id, selection).await?);
        }
        let placement = self.place(id, isolation).await?;
        if self.slots().len() >= self.limit && !self.evict_idle().await {
            return Err(PoolError::Full);
        }
        let workspace = match placement {
            Placement::Checkout => None,
            Placement::Existing(point) => {
                Some(RecoveryWorkspace::reactivate(self.storage.clone(), &self.root, *point).await?)
            }
            Placement::NewWorktree => Some(match self.new_worktree(id).await {
                Err(PoolError::CheckoutBusy) if isolation == Isolation::Worktree => {
                    return Err(PoolError::WorktreeUnavailable);
                }
                other => other?,
            }),
        };
        let mut controller =
            Controller::new(&self.root, self.storage.clone(), self.factory.clone())?;
        if let Some(workspace) = &workspace {
            controller = controller.in_worktree(workspace.execution_path());
        }
        let controller = Arc::new(controller);
        if let Err(error) = controller.resume(id, selection).await {
            if let Some(mut workspace) = workspace {
                // Back to ready, so the next attempt (or a landing) finds it.
                if let Err(finalize) = workspace.finalize().await {
                    tracing::warn!(error = %format!("{finalize:#}"), "worktree not finalized after a failed load");
                }
            }
            return Err(error.into());
        }
        let used = self.tick();
        self.slots().insert(
            id,
            Slot {
                controller,
                workspace,
                used,
            },
        );
        Ok(())
    }

    /// Decides where `id` runs. May release an idle session that holds the
    /// checkout, so the checkout goes to whoever needs it now.
    async fn place(&self, id: SessionId, isolation: Isolation) -> Result<Placement, PoolError> {
        if let Some(point) = RecoveryWorkspace::session_point(&self.storage, &self.root, id).await?
        {
            return Ok(Placement::Existing(Box::new(point)));
        }
        if isolation == Isolation::Worktree {
            return Ok(Placement::NewWorktree);
        }
        let may_isolate = isolation == Isolation::Auto;
        let holder = self
            .slots()
            .iter()
            .find(|(_, slot)| slot.workspace.is_none())
            .map(|(holder, slot)| (*holder, slot.controller.clone()));
        let Some((holder, controller)) = holder else {
            return Ok(Placement::Checkout);
        };
        if controller.release_idle().await.is_ok() {
            self.forget(holder).await;
            return Ok(Placement::Checkout);
        }
        if may_isolate && self.is_fresh(id).await? {
            Ok(Placement::NewWorktree)
        } else {
            Err(PoolError::CheckoutBusy)
        }
    }

    /// A session that never ran can start anywhere; one that did has its
    /// files and history in the checkout.
    async fn is_fresh(&self, id: SessionId) -> anyhow::Result<bool> {
        Ok(self
            .storage
            .load_runtime_session_snapshot(id)
            .await?
            .is_some_and(|snapshot| snapshot.transcript.is_empty()))
    }

    async fn new_worktree(&self, id: SessionId) -> Result<RecoveryWorkspace, PoolError> {
        let level = crate::tool::ApprovalLevel::Ask;
        let workspace = match RecoveryWorkspace::prepare(
            self.storage.clone(),
            &self.root,
            RecoveryMode::Worktree,
            level,
        )
        .await
        {
            Ok(Some(workspace)) => workspace,
            Ok(None) => return Err(PoolError::CheckoutBusy),
            Err(error) => {
                // Not a Git repository, an untrusted workspace, or a
                // conflicted index: the agent waits for the checkout.
                tracing::info!(error = %format!("{error:#}"), "parallel agent cannot get a worktree");
                return Err(PoolError::CheckoutBusy);
            }
        };
        self.storage
            .attach_recovery_session(workspace.id(), id)
            .await
            .context("Failed to link the worktree to its session")?;
        Ok(workspace)
    }

    /// Releases the least recently used idle session. False when every
    /// loaded session is working.
    async fn evict_idle(&self) -> bool {
        let mut candidates: Vec<_> = self
            .slots()
            .iter()
            .map(|(id, slot)| (slot.used, *id, slot.controller.clone()))
            .collect();
        candidates.sort_by_key(|(used, _, _)| *used);
        for (_, id, controller) in candidates {
            if controller.release_idle().await.is_ok() {
                self.forget(id).await;
                return true;
            }
        }
        false
    }

    /// Drops a released slot; its worktree's state is captured as ready.
    async fn forget(&self, id: SessionId) {
        let slot = self.slots().remove(&id);
        if let Some(mut workspace) = slot.and_then(|slot| slot.workspace)
            && let Err(error) = workspace.finalize().await
        {
            tracing::warn!(error = %format!("{error:#}"), "worktree result not captured on release");
        }
        self.queue.wake.notify_one();
    }

    /// Unloads `id` if it is idle; a session that is not loaded is fine.
    ///
    /// # Errors
    ///
    /// [`PoolError::SessionBusy`] while it or its children run.
    pub(crate) async fn release_idle(&self, id: SessionId) -> Result<(), PoolError> {
        let _admission = self.admission.lock().await;
        self.release_locked(id).await
    }

    async fn release_locked(&self, id: SessionId) -> Result<(), PoolError> {
        let Some(controller) = self.slots().get(&id).map(|slot| slot.controller.clone()) else {
            return Ok(());
        };
        controller
            .release_idle()
            .await
            .map_err(|_| PoolError::SessionBusy)?;
        self.forget(id).await;
        Ok(())
    }

    /// Merges, keeps or discards the worktree of a finished session. The
    /// session is unloaded first; a merge also waits until no agent works in
    /// the checkout it writes to.
    ///
    /// # Errors
    ///
    /// [`PoolError::SessionBusy`], [`PoolError::CheckoutBusy`],
    /// [`PoolError::NoWorktree`], or [`PoolError::Failed`] with Git's reason
    /// (a merge conflict applies nothing).
    pub(crate) async fn land(&self, id: SessionId, landing: Landing) -> Result<String, PoolError> {
        let _admission = self.admission.lock().await;
        self.ensure_not_landing(id)?;
        let waiting = self.waiting(id).await?.ok_or(PoolError::NoWorktree)?;
        self.free(id, &waiting).await?;
        let point = waiting.point();
        if landing == Landing::Merge {
            self.ensure_checkout_idle().await?;
        }
        let message = match landing {
            Landing::Merge => crate::recovery::merge(&self.storage, &point.id).await?,
            Landing::Keep => crate::recovery::keep(&self.storage, &point.id, None).await?,
            Landing::Discard => crate::recovery::discard(&self.storage, &point.id).await?,
        };
        Ok(message)
    }

    /// What conflicts between the session's worktree and the checkout. Reads
    /// only, so the session may keep working.
    ///
    /// # Errors
    ///
    /// As [`Self::preview`].
    pub(crate) async fn conflicts(
        &self,
        id: SessionId,
    ) -> Result<crate::recovery::ConflictSet, PoolError> {
        let waiting = self.waiting(id).await?.ok_or(PoolError::NoWorktree)?;
        Ok(crate::recovery::conflicts(&self.storage, &waiting.point().id).await?)
    }

    /// Settles those conflicts in the worktree of an idle session, which is
    /// unloaded first. The checkout is only read.
    ///
    /// # Errors
    ///
    /// [`PoolError::SessionBusy`], [`PoolError::NoWorktree`], or
    /// [`PoolError::Finish`] with the reason nothing was settled.
    pub(crate) async fn settle_conflicts(
        &self,
        id: SessionId,
        revision: &str,
        choices: &crate::recovery::Choices,
    ) -> Result<crate::recovery::Settled, PoolError> {
        let _admission = self.admission.lock().await;
        self.ensure_not_landing(id)?;
        let waiting = self.waiting(id).await?.ok_or(PoolError::NoWorktree)?;
        self.free(id, &waiting).await?;
        let point = waiting.point();
        Ok(crate::recovery::settle_conflicts(&self.storage, &point.id, revision, choices).await?)
    }

    /// Refuses while an agent works in the checkout itself.
    async fn ensure_checkout_idle(&self) -> Result<(), PoolError> {
        let checkout: Vec<_> = self
            .slots()
            .values()
            .filter(|slot| slot.workspace.is_none())
            .map(|slot| slot.controller.clone())
            .collect();
        for controller in checkout {
            if controller.is_busy().await {
                return Err(PoolError::CheckoutBusy);
            }
        }
        Ok(())
    }

    /// What `id` can commit: its worktree's whole change, or files from the
    /// checkout. Reads only.
    ///
    /// # Errors
    ///
    /// [`PoolError::Failed`] when storage or Git fails.
    pub(crate) async fn finish_preview(
        &self,
        id: SessionId,
        title: &str,
    ) -> Result<crate::finish::FinishPreview, PoolError> {
        if let Some(waiting) = self.waiting(id).await? {
            let point = waiting.point();
            // Committing here ends the worktree, so there is no earlier branch.
            return Ok(
                crate::recovery::preview_worktree(&self.storage, &point.id, title, None).await?,
            );
        }
        let mut owned = self.storage.session_changed_paths(id).await?;
        // A loaded session may be ahead of what it last saved.
        if let Some(controller) = self.get(id)
            && let Ok((_, sink)) = controller.snapshot().await
        {
            owned.extend(crate::finish::changed_paths(&sink.transcript()));
        }
        Ok(crate::finish::preview(self.storage.home_dir(), &self.root, &owned, title).await?)
    }

    /// Makes the commit the user decided on. A worktree session is unloaded
    /// first and its worktree is gone afterwards.
    ///
    /// # Errors
    ///
    /// [`PoolError::SessionBusy`] while a worktree's own agent runs,
    /// [`PoolError::CheckoutBusy`] while an agent works in a checkout the
    /// commit involves or another commit runs, or [`PoolError::Finish`] with
    /// the reason nothing was committed.
    pub(crate) async fn finish(
        &self,
        id: SessionId,
        request: &crate::finish::CommitRequest,
    ) -> Result<crate::finish::CommitReceipt, PoolError> {
        let _finishing = self
            .finishing
            .try_lock()
            .map_err(|_| PoolError::CheckoutBusy)?;
        let waiting = {
            let _admission = self.admission.lock().await;
            let waiting = self.waiting(id).await?;
            if let Some(waiting) = &waiting {
                self.free(id, waiting).await?;
                self.set_landing(Some(id));
            }
            if waiting.is_none() || request.destination == crate::finish::Destination::Current {
                self.ensure_checkout_idle()
                    .await
                    .inspect_err(|_| self.set_landing(None))?;
            }
            waiting
        };
        let result = match waiting {
            Some(waiting) => {
                crate::recovery::commit_worktree(
                    &self.storage,
                    &waiting.point().id,
                    request,
                    crate::recovery::WorktreeAfter::Remove,
                )
                .await
            }
            None => crate::finish::commit(self.storage.home_dir(), &self.root, request).await,
        };
        self.set_landing(None);
        let receipt = result?;
        // The commit is made; losing this record only costs a shortcut later.
        if let Err(error) = self
            .storage
            .record_session_commit(id, &receipt.branch, &receipt.commit)
            .await
        {
            tracing::warn!(error = %format!("{error:#}"), "commit not linked to its session");
        }
        Ok(receipt)
    }

    /// Look up the latest saved session commit without contacting the forge.
    pub(super) async fn last_commit(
        &self,
        id: SessionId,
    ) -> Result<Option<crate::finish::SessionCommit>, PoolError> {
        Ok(crate::finish::Publisher::new(&self.root)
            .last_commit(&self.storage, id)
            .await?)
    }

    /// Where the branch this session committed to would be pushed. Reads only.
    ///
    /// # Errors
    ///
    /// [`PoolError::Finish`] when it cannot be published from here.
    pub(crate) async fn publish_preview(
        &self,
        id: SessionId,
    ) -> Result<crate::finish::PublishPreview, PoolError> {
        Ok(crate::finish::Publisher::new(&self.root)
            .session_preview(&self.storage, id, None)
            .await?)
    }

    /// Pushes what the user agreed to and opens a draft pull request.
    ///
    /// # Errors
    ///
    /// [`PoolError::Finish`] when the branch or destination moved since, or
    /// Git or GitHub refused.
    pub(crate) async fn publish(
        &self,
        id: SessionId,
        request: &crate::finish::PublishRequest,
    ) -> Result<crate::finish::PublishReceipt, PoolError> {
        let _finishing = self
            .finishing
            .try_lock()
            .map_err(|_| PoolError::CheckoutBusy)?;
        let saved = self.storage.session_branch(id).await?;
        if saved.is_none_or(|saved| saved.branch != request.branch) {
            return Err(crate::finish::FinishError::Changed.into());
        }
        let receipt = crate::finish::Publisher::new(&self.root)
            .publish(request, &self.storage, id)
            .await?;
        self.storage
            .record_session_pull_request(id, &receipt.branch, &receipt.commit, &receipt.url)
            .await?;
        Ok(receipt)
    }

    /// The session's pull request and its checks, if one was opened.
    ///
    /// # Errors
    ///
    /// [`PoolError::Failed`] when GitHub cannot be read, or [`PoolError::Finish`]
    /// if the session moved to a different pull request during the lookup.
    pub(crate) async fn pull_request(
        &self,
        id: SessionId,
    ) -> Result<Option<crate::finish::PullRequest>, PoolError> {
        self.pull_request_from(id, &crate::finish::Publisher::new(&self.root))
            .await
    }

    pub(super) async fn pull_request_from(
        &self,
        id: SessionId,
        publisher: &crate::finish::Publisher,
    ) -> Result<Option<crate::finish::PullRequest>, PoolError> {
        let Some(saved) = self.storage.session_branch(id).await? else {
            return Ok(None);
        };
        let Some(url) = &saved.pull_request_url else {
            return Ok(None);
        };
        let mut pr = publisher.status(url, &saved.commit).await?;
        // A commit on the same branch keeps its link. A late reply must
        // never turn that new commit green or offer an old failure to fix.
        let Some(current) = self
            .storage
            .session_branch(id)
            .await?
            .filter(|current| current.pull_request_url.is_some())
        else {
            return Ok(None);
        };
        if current.branch != saved.branch || current.pull_request_url != saved.pull_request_url {
            return Err(crate::finish::FinishError::Changed.into());
        }
        if current.commit != saved.commit {
            pr.checks = crate::finish::Checks::default();
        }
        Ok(Some(pr))
    }

    async fn waiting(&self, id: SessionId) -> anyhow::Result<Option<Waiting>> {
        RecoveryWorkspace::waiting(&self.storage, &self.root, id).await
    }

    /// Makes sure no agent of `id` works on what `waiting` holds.
    async fn free(&self, id: SessionId, waiting: &Waiting) -> Result<(), PoolError> {
        match waiting {
            Waiting::Session(_) => self.release_locked(id).await,
            // The session works elsewhere, so it can stay loaded.
            Waiting::Combined(_) => match self.get(id) {
                Some(controller) if controller.is_busy().await => Err(PoolError::SessionBusy),
                _ => Ok(()),
            },
        }
    }

    fn set_landing(&self, id: Option<SessionId>) {
        *self
            .landing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = id;
    }

    /// Its worktree is being committed, so it can neither load nor land.
    fn ensure_not_landing(&self, id: SessionId) -> Result<(), PoolError> {
        let landing = *self
            .landing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if landing == Some(id) {
            return Err(PoolError::SessionBusy);
        }
        Ok(())
    }

    /// Previews landing the session's worktree: its change and how a merge
    /// would go now. Reads only, so it needs no admission and the session
    /// may keep working.
    ///
    /// # Errors
    ///
    /// [`PoolError::NoWorktree`] when the session has none to land, and
    /// [`PoolError::Failed`] when Git fails.
    pub(crate) async fn preview(
        &self,
        id: SessionId,
    ) -> Result<crate::recovery::WorktreePreview, PoolError> {
        let waiting = self.waiting(id).await?.ok_or(PoolError::NoWorktree)?;
        Ok(crate::recovery::preview(&self.storage, &waiting.point().id).await?)
    }

    /// Drains every session. Ownership of any that fails to drain is kept.
    ///
    /// # Errors
    ///
    /// The first session that did not drain in time.
    pub(crate) async fn shutdown(&self, timeout: Duration) -> anyhow::Result<()> {
        self.closed.store(true, Ordering::Release);
        self.queue.stop().await;
        let _admission = self.admission.lock().await;
        let controllers: Vec<_> = self
            .slots()
            .iter()
            .map(|(id, slot)| (*id, slot.controller.clone()))
            .collect();
        let results = futures::future::join_all(
            controllers
                .iter()
                .map(|(_, controller)| controller.shutdown(timeout)),
        )
        .await;
        let mut first = None;
        for ((id, _), result) in controllers.into_iter().zip(results) {
            match result {
                Ok(()) => self.forget(id).await,
                Err(error) => {
                    first.get_or_insert(error);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}
