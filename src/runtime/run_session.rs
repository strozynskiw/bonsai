//! Per-run lifetime shared by headless, server and interactive task adapters.
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::agent::{Agent, RunCancellation};
use crate::run_budget::{RunBudget, RunBudgetExhaustion, select_runtime_timeout};
use crate::session_activity::{ActivityClaim, SessionActivity, SessionActivityGate};
use crate::storage::{SessionId, Storage, TaskOutcome, TaskRun, TaskRunId, TaskTerminalReason};
use crate::subagent::SubagentRegistry;
use crate::timing::{TimingCheckpoint, TimingPolicy};
use anyhow::Result;

/// How a run overrides a saved limit without conflating absence and unlimited.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum LimitOverride<T> {
    #[default]
    Saved,
    Unlimited,
    Limited(T),
}

/// Surface input normalized before the shared engine receives its run budget.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BudgetOverrides {
    pub(crate) turns: LimitOverride<usize>,
    pub(crate) run_seconds: LimitOverride<u64>,
    pub(crate) generation_duration: Option<Duration>,
    pub(crate) output_chars: Option<usize>,
    pub(crate) tool_duration: Option<Duration>,
}

impl BudgetOverrides {
    /// Load the saved policy and apply only explicit run overrides.
    ///
    /// # Errors
    /// Returns storage/configuration errors from the saved budget.
    pub(crate) async fn load(self, storage: &Storage) -> Result<RunBudget> {
        let mut budget = storage.run_budget().await?;
        self.apply(&mut budget);
        Ok(budget)
    }

    fn apply(self, budget: &mut RunBudget) {
        match self.turns {
            LimitOverride::Saved => {}
            LimitOverride::Unlimited => budget.max_turns = None,
            LimitOverride::Limited(value) => budget.max_turns = Some(value),
        }
        match self.run_seconds {
            LimitOverride::Saved => {}
            LimitOverride::Unlimited => budget.max_run_seconds = None,
            LimitOverride::Limited(value) => budget.max_run_seconds = Some(value),
        }
        if let Some(duration) = self.generation_duration {
            budget.max_generation_seconds = Some(duration.as_secs());
        }
        if let Some(chars) = self.output_chars {
            budget.max_output_chars = Some(chars);
        }
        if let Some(duration) = self.tool_duration {
            budget.max_tool_seconds = Some(duration.as_secs());
        }
    }
}

/// Limits frozen for one dispatch. Explicit process timeouts retain their own cause.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunLimits {
    explicit: Option<Duration>,
    per_run: Option<Duration>,
    per_session: Option<Duration>,
    policy: TimingPolicy,
}

impl RunLimits {
    pub(crate) fn new(per_run: Option<Duration>, per_session: Option<Duration>) -> Self {
        Self {
            explicit: None,
            per_run,
            per_session,
            policy: TimingPolicy::from_env(),
        }
    }

    pub(crate) fn from_budget(budget: RunBudget) -> Self {
        Self::new(
            budget.max_run_duration(),
            budget.max_session_active_duration(),
        )
    }

    pub(crate) fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.explicit = timeout;
        self
    }

    pub(crate) fn with_policy(mut self, policy: TimingPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub(crate) fn policy(self) -> TimingPolicy {
        self.policy
    }

    fn wall_session_limit(self) -> Option<Duration> {
        self.per_session
            .filter(|_| matches!(self.policy(), TimingPolicy::WallClock))
    }

    /// Only the wall-clock opt-in can exhaust a budget from an activity reading.
    pub(crate) fn session_wall_exhaustion(self, active_run_ms: u64) -> Option<RunBudgetExhaustion> {
        let limit = self.wall_session_limit()?;
        let limit_ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
        (active_run_ms >= limit_ms).then_some(RunBudgetExhaustion::SessionTime {
            limit_seconds: limit.as_secs().max(1),
            used_seconds: active_run_ms.div_ceil(1_000),
            clock: crate::run_budget::SessionTimeClock::of(self.policy()),
        })
    }

    pub(crate) fn select(self, active_run_ms: u64) -> RunTimeout {
        RunTimeout {
            selected: select_runtime_timeout(
                self.explicit,
                self.per_run,
                self.per_session,
                active_run_ms,
                self.policy,
            ),
        }
    }
}

/// Durable task identity requested by an admitted prompt or continuation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskRequest {
    ExplicitGoal { id: String, objective: String },
    Start(String),
    ContinueLatestOrStart(String),
    ContinueActive,
    RetryLatest,
}

/// Retains an adapter's admission/session ownership until asynchronous cleanup settles.
#[derive(Clone)]
pub(crate) struct RunKeepAlive {
    _owner: Arc<dyn Send + Sync>,
}
impl RunKeepAlive {
    pub(crate) fn new<T: Send + Sync + 'static>(owner: Arc<T>) -> Self {
        Self { _owner: owner }
    }
}
impl std::fmt::Debug for RunKeepAlive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunKeepAlive").finish_non_exhaustive()
    }
}

/// Surface-neutral identity and limits for an admitted run.
#[derive(Debug, Clone)]
pub(crate) struct RunRequest {
    pub(crate) session_id: SessionId,
    pub(crate) limits: RunLimits,
    pub(crate) cancellation: RunCancellation,
    pub(crate) keep_alive: Option<RunKeepAlive>,
}

/// Durable clocks and deadline captured before a run records new intervals.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunStart {
    pub(crate) session_id: SessionId,
    pub(crate) active_run_ms: u64,
    pub(crate) active_compute_ms: u64,
    pub(crate) timeout: RunTimeout,
}

impl RunStart {
    /// Restore the cumulative allowance and give this dispatch a fresh run clock.
    pub(crate) fn install(self, agent: &mut Agent) {
        agent.restore_session_time(self.active_compute_ms, self.active_run_ms);
        agent.begin_timing_run();
    }
}

/// Owns the durable activity union and task settlement for a runtime.
#[derive(Debug, Clone)]
pub(crate) struct RunSession {
    storage: Storage,
    activity: SessionActivityGate,
    subagents: Arc<SubagentRegistry>,
    cleanup: Arc<CleanupState>,
}

impl RunSession {
    pub(crate) fn new(storage: Storage, subagents: Arc<SubagentRegistry>) -> Self {
        Self {
            activity: SessionActivityGate::new(storage.clone()),
            storage,
            subagents,
            cleanup: Arc::new(CleanupState::default()),
        }
    }

    /// Select/create the durable task before execution, keeping continuation
    /// placeholders out of task history and preserving explicit goal identity.
    ///
    /// # Errors
    /// Returns storage errors while creating or reopening the requested task.
    pub(crate) async fn start_task(
        &self,
        session_id: SessionId,
        request: TaskRequest,
    ) -> Result<Option<TaskRunId>> {
        let task = match request {
            TaskRequest::ExplicitGoal { id, objective } => Some(
                self.storage
                    .start_task_run_with_goal_id(session_id, None, &id, &objective)
                    .await?,
            ),
            TaskRequest::Start(prompt) => Some(
                self.storage
                    .start_task_run(session_id, None, &prompt)
                    .await?,
            ),
            TaskRequest::ContinueLatestOrStart(prompt) => match self
                .storage
                .retry_latest_substantive_task_run(session_id)
                .await?
            {
                Some(task) => Some(task),
                None => Some(
                    self.storage
                        .start_task_run(session_id, None, &prompt)
                        .await?,
                ),
            },
            TaskRequest::ContinueActive => self.storage.active_task_run(session_id).await?,
            TaskRequest::RetryLatest => self.storage.retry_latest_task_run(session_id).await?,
        };
        Ok(task.map(|task| task.id))
    }

    /// Recover abandoned intervals and claim this run's session activity.
    ///
    /// # Errors
    /// Returns storage/ownership errors when the durable activity cannot begin.
    pub(crate) async fn begin(&self, request: RunRequest) -> Result<RunLease> {
        // Detach activation from the caller's future: if it is cancelled while
        // SQLite is committing, the resulting lease is dropped only AFTER the
        // activation finishes, so cleanup cannot run ahead of that write.
        let session = self.clone();
        tokio::spawn(async move { session.activate(request).await }).await?
    }

    async fn activate(&self, request: RunRequest) -> Result<RunLease> {
        let session_id = request.session_id;
        // Retry any idle segment left by a transient cleanup write failure.
        // Live claims and authoritative children keep the segment open.
        self.activity
            .reconcile(self.subagents.has_running())
            .await?;
        let started = self.activity.begin_main(session_id).await?;
        let mut lease = RunLease {
            session: self.clone(),
            cancellation: request.cancellation,
            keep_alive: request.keep_alive,
            state: LeaseState::Active(started.claim),
            start: RunStart {
                session_id,
                active_run_ms: started.activity.active_run_ms,
                active_compute_ms: 0,
                timeout: request.limits.select(started.activity.active_run_ms),
            },
        };
        lease.start.active_compute_ms = self.storage.session_active_compute_ms(session_id).await
            .unwrap_or_else(|error| {
                tracing::warn!(%session_id, error = %format!("{error:#}"), "failed to load session compute time; enforcing from this run on");
                0
            });
        Ok(lease)
    }

    /// Reconcile detached activity without releasing another foreground claim.
    ///
    /// # Errors
    /// Returns an error if session timing cannot be persisted.
    pub(crate) async fn reconcile(&self) -> Result<SessionActivity> {
        self.activity.reconcile(self.subagents.has_running()).await
    }

    pub(crate) async fn is_active(&self) -> bool {
        self.activity.is_active().await
    }

    /// Await detached work without mistaking a foreground record for a child.
    /// Compute budgets remain the engine's turn-boundary responsibility; this
    /// waiter enforces only the optional wall-clock session allowance.
    ///
    /// # Errors
    /// Returns storage errors while closing/checkpointing the activity union.
    pub(crate) async fn settle_detached(
        &self,
        mut active_run_ms: u64,
        limits: RunLimits,
        shutdown: Duration,
        cancel_children: impl FnOnce(),
    ) -> Result<DetachedTail> {
        let mut exhaustion = None;
        while self.subagents.has_active_detached() {
            if let Some(reason) = limits.session_wall_exhaustion(active_run_ms) {
                cancel_children();
                exhaustion = Some(reason);
                let _ = self.subagents.wait_for_any_detached(shutdown).await;
                break;
            }
            let wait = limits
                .wall_session_limit()
                .map(|limit| {
                    let limit_ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
                    Duration::from_millis(limit_ms.saturating_sub(active_run_ms))
                })
                .unwrap_or(Duration::from_secs(1));
            let _ = self.subagents.wait_for_any_detached(wait).await;
            active_run_ms = self.reconcile().await?.active_run_ms;
        }
        // The cancellation callback terminalizes the registry synchronously.
        let active_run_ms = self.reconcile().await?.active_run_ms;
        Ok(DetachedTail {
            active_run_ms,
            exhaustion,
        })
    }

    /// Wait for already-enqueued lease cleanup before relinquishing admission.
    pub(crate) async fn wait_for_cleanup(&self) {
        loop {
            let changed = self.cleanup.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.cleanup.pending.load(Ordering::Acquire) == 0 {
                return;
            }
            changed.await;
        }
    }

    /// Record diagnostic timing before terminalizing the task. Existing adapters
    /// treat timing-write failure as diagnostic; task outcome writes remain fatal.
    pub(crate) async fn checkpoint(&self, task: TaskRunId, checkpoint: &TimingCheckpoint) {
        if checkpoint.is_empty() {
            return;
        }
        if let Err(error) = self
            .storage
            .checkpoint_task_run_timing(task, checkpoint)
            .await
        {
            tracing::warn!(task_run_id = %task, error = %format!("{error:#}"), "failed to persist task timing");
        }
    }

    /// Persist the adapter's typed terminal outcome.
    ///
    /// # Errors
    /// Returns storage or task-state errors without hiding the failure details.
    pub(crate) async fn settle(
        &self,
        task: TaskRunId,
        conclusion: TaskConclusion,
    ) -> Result<TaskRun> {
        self.complete(task, None, conclusion).await
    }

    /// Checkpoint timing before the task becomes terminal. The owned worker
    /// finishes this ordering even if the surface's waiting future is cancelled.
    ///
    /// # Errors
    /// Returns task-state/storage errors; diagnostic timing errors are logged.
    pub(crate) async fn complete(
        &self,
        task: TaskRunId,
        checkpoint: Option<TimingCheckpoint>,
        conclusion: TaskConclusion,
    ) -> Result<TaskRun> {
        self.complete_with_checks(task, checkpoint, conclusion, None)
            .await
    }

    /// The TUI may not get another frame to save checks after this outcome.
    /// Keep terminal writes in the owned cleanup worker even on cancellation.
    ///
    /// # Errors
    /// Returns task-state or verification persistence errors.
    pub(crate) async fn complete_with_checks(
        &self,
        task: TaskRunId,
        checkpoint: Option<TimingCheckpoint>,
        conclusion: TaskConclusion,
        checks: Option<(SessionId, Vec<crate::verification::VerificationRunRecord>)>,
    ) -> Result<TaskRun> {
        let session = self.clone();
        let pending = PendingCleanup::new(session.cleanup.clone());
        tokio::spawn(async move {
            let _pending = pending;
            if let Some((id, runs)) = checks {
                // Timing is additive. A stale completion must not charge
                // another session or a task which is already terminal.
                if let Some(checkpoint) = checkpoint
                    && !checkpoint.is_empty()
                    && let Some(owner) = session.storage.task_run(task).await?
                    && owner.session_id == id
                    && owner.outcome.is_none()
                {
                    session.checkpoint(task, &checkpoint).await;
                }
                return crate::persistence::flush::finish_task(
                    &session.storage,
                    id,
                    task,
                    conclusion.outcome,
                    conclusion.reason.as_ref(),
                    &runs,
                )
                .await;
            }
            if let Some(checkpoint) = checkpoint {
                session.checkpoint(task, &checkpoint).await;
            }
            session
                .storage
                .finish_task_run(task, conclusion.outcome, conclusion.reason.as_ref())
                .await
        })
        .await?
    }
}

/// A live foreground claim. Dropping an unfinished lease cancels its run tree
/// and releases only its own activity claim after any in-flight write settles.
#[derive(Debug)]
pub(crate) struct RunLease {
    session: RunSession,
    start: RunStart,
    cancellation: RunCancellation,
    keep_alive: Option<RunKeepAlive>,
    state: LeaseState,
}

#[derive(Debug)]
enum LeaseState {
    Active(ActivityClaim),
    Finished(SessionActivity),
    Dropped,
}

impl RunLease {
    /// A snapshot is copyable; ownership of the activity claim stays in the lease.
    pub(crate) fn start(&self) -> RunStart {
        self.start
    }

    /// Release the foreground claim once, retaining the union for live children.
    ///
    /// # Errors
    /// Returns storage errors; the lease retains its claim for cleanup or retry.
    pub(crate) async fn finish_main(&mut self) -> Result<SessionActivity> {
        let activity = match &self.state {
            LeaseState::Active(claim) => {
                self.session
                    .activity
                    .finish_main(claim, self.session.subagents.has_running())
                    .await?
            }
            LeaseState::Finished(activity) => return Ok(*activity),
            LeaseState::Dropped => anyhow::bail!("run lease has already been dropped"),
        };
        self.state = LeaseState::Finished(activity);
        Ok(activity)
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        let LeaseState::Active(claim) = std::mem::replace(&mut self.state, LeaseState::Dropped)
        else {
            return;
        };
        let session = self.session.clone();
        let session_id = self.start.session_id;
        let keep_alive = self.keep_alive.take();
        // Runtime shutdown/process death is recovered from the durable heartbeat
        // by the next process. Within a live runtime, cleanup owns the full write.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let pending = PendingCleanup::new(session.cleanup.clone());
            self.cancellation.cancel_all();
            runtime.spawn(async move {
                let _pending = pending;
                let _keep_alive = keep_alive;
                if let Err(error) = release_abandoned_claim(&session, &claim).await {
                    tracing::warn!(session_id = %session_id, error = %format!("{error:#}"), "failed to release abandoned run activity");
                }
            });
        } else {
            self.cancellation.cancel_all();
        }
    }
}

#[derive(Debug, Default)]
struct CleanupState {
    pending: AtomicUsize,
    changed: tokio::sync::Notify,
}

struct PendingCleanup(Arc<CleanupState>);
impl PendingCleanup {
    fn new(state: Arc<CleanupState>) -> Self {
        state.pending.fetch_add(1, Ordering::AcqRel);
        Self(state)
    }
}
impl Drop for PendingCleanup {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::AcqRel);
        self.0.changed.notify_waiters();
    }
}

async fn release_abandoned_claim(session: &RunSession, claim: &ActivityClaim) -> Result<()> {
    let mut updates = session.subagents.subscribe();
    session
        .activity
        .finish_main(claim, session.subagents.has_running())
        .await?;
    while session.subagents.has_running() {
        // Subscribe before release/liveness checks so a fast child completion
        // cannot be lost between the check and the wait.
        let _ = updates.recv().await;
    }
    session.activity.finish_main(claim, false).await?;
    Ok(())
}

/// A task outcome selected by its surface's completion/report contract.
#[derive(Debug)]
pub(crate) struct TaskConclusion {
    pub(crate) outcome: TaskOutcome,
    pub(crate) reason: Option<TaskTerminalReason>,
}

/// Settled wall-clock reading and any limit hit during detached work.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DetachedTail {
    pub(crate) active_run_ms: u64,
    pub(crate) exhaustion: Option<RunBudgetExhaustion>,
}

impl TaskConclusion {
    /// Preserve verification blockers distinctly from failed execution.
    pub(crate) fn failed(
        verification: Option<crate::verification::VerificationRunStatus>,
        detail: &str,
    ) -> Self {
        use crate::storage::TaskTerminalReasonCode;
        use crate::verification::VerificationRunStatus;
        Self {
            outcome: if verification == Some(VerificationRunStatus::Blocked) {
                TaskOutcome::Blocked
            } else {
                TaskOutcome::Failed
            },
            reason: Some(TaskTerminalReason::new(
                if matches!(
                    verification,
                    Some(VerificationRunStatus::Failed | VerificationRunStatus::Blocked)
                ) {
                    TaskTerminalReasonCode::VerificationFailure
                } else {
                    TaskTerminalReasonCode::ExecutionFailure
                },
                detail,
            )),
        }
    }
}

/// Selected deadline, including the distinction between process timeout and budget.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunTimeout {
    selected: Option<(Duration, Option<RunBudgetExhaustion>)>,
}

impl RunTimeout {
    #[cfg(test)]
    pub(crate) fn from_selection(
        selected: Option<(Duration, Option<RunBudgetExhaustion>)>,
    ) -> Self {
        Self { selected }
    }

    pub(crate) fn exhaustion(self) -> Option<RunBudgetExhaustion> {
        self.selected.and_then(|(_, reason)| reason)
    }

    pub(crate) fn preflight(self) -> Option<RunBudgetExhaustion> {
        self.selected
            .filter(|(duration, _)| duration.is_zero())
            .and_then(|(_, reason)| reason)
    }

    pub(crate) async fn wait(self) {
        match self.selected {
            Some((duration, _)) => tokio::time::sleep(duration).await,
            None => std::future::pending::<()>().await,
        }
    }

    /// Arm one timer; dropping/stopping its guard prevents a late cancellation.
    pub(crate) fn arm(self, cancellation: RunCancellation) -> RunDeadline {
        let expired = Arc::new(AtomicBool::new(false));
        let watch = self
            .selected
            .filter(|(duration, _)| !duration.is_zero())
            .map(|_| {
                let expired = expired.clone();
                RunWatch::new(tokio::spawn(async move {
                    self.wait().await;
                    expired.store(true, Ordering::Release);
                    cancellation.cancel_all();
                }))
            });
        RunDeadline { watch, expired }
    }
}

/// Deadline ownership; expiry stays observable after stopping the watcher.
#[derive(Debug)]
pub(crate) struct RunDeadline {
    watch: Option<RunWatch>,
    expired: Arc<AtomicBool>,
}

impl RunDeadline {
    pub(crate) fn stop(&self) {
        if let Some(watch) = &self.watch {
            watch.abort();
        }
    }
    pub(crate) fn expired(&self) -> bool {
        self.expired.load(Ordering::Acquire)
    }
}

/// A cancellation watcher that cannot outlive its run through an early return.
#[derive(Debug)]
pub(crate) struct RunWatch(tokio::task::JoinHandle<()>);

impl RunWatch {
    pub(crate) fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(handle)
    }
    pub(crate) fn abort(&self) {
        self.0.abort();
    }
}
impl Drop for RunWatch {
    fn drop(&mut self) {
        self.abort();
    }
}
impl Future for RunWatch {
    type Output = std::result::Result<(), tokio::task::JoinError>;
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(context)
    }
}

#[cfg(test)]
#[path = "run_session_tests.rs"]
mod tests;
