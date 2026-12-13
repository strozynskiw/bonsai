use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use super::sink::{SessionEvent, SessionSink};
use crate::completion_report::CompletionStatus;
use crate::interaction::{InteractionOutcome, InteractionRequest, InteractionService};
use crate::output::{OutputSink, SharedSink};
use crate::runtime::{RuntimeBuildRequest, RuntimeBuilder, RuntimeCore, SurfaceKind};
use crate::storage::{SessionId, SessionRunSelection, Storage};

#[cfg(unix)]
mod rewind;
#[cfg(unix)]
pub(crate) use rewind::{CheckpointList, ForkRequest, RewindError, RewindRequest};

/// Operator-owned construction. Requests cannot change workspace or authority.
#[async_trait]
pub(crate) trait SessionFactory: Send + Sync {
    /// Builds the runtime for `id`. Tools act in `execution_root`: the
    /// workspace itself, or a managed worktree of it for a parallel agent.
    /// The session stays recorded under the workspace either way.
    async fn build(
        &self,
        id: SessionId,
        interaction: Arc<InteractionService>,
        active: crate::tool::SharedActiveSessionId,
        execution_root: &Path,
    ) -> Result<RuntimeCore>;
}

/// ACP shares its editor-owned knob; parallel browser agents own separate knobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutonomyScope {
    Shared,
    PerSession,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum MessageIntent<'a> {
    Prompt,
    Review {
        display: &'a str,
        comments: &'a [crate::protocol::SentReview],
        files: &'a [String],
    },
    RetryAfter(Option<&'a str>),
}

pub(super) const QUESTION_HEADER: &str = "Read-only review questions\n\n";
pub(super) const FIX_HEADER: &str = "Review fixes for ";

fn review_paths(root: &Path, files: &[String]) -> Result<HashSet<PathBuf>> {
    files
        .iter()
        .map(|file| {
            let path = Path::new(file);
            let relative = path.strip_prefix(root).unwrap_or(path);
            anyhow::ensure!(
                !file.trim().is_empty()
                    && !file.contains('\0')
                    && relative.file_name().is_some()
                    && crate::tool::is_safe_relative_path(relative),
                "Review fixes require exact workspace paths"
            );
            Ok(relative.components().collect())
        })
        .collect()
}

pub(crate) struct SessionRuntime {
    pub(crate) root: PathBuf,
    pub(crate) storage: Storage,
    pub(crate) catalog: Arc<crate::model_catalog::ModelCatalog>,
    pub(crate) registry: Arc<crate::provider::ProviderRegistry>,
    pub(crate) session: crate::session::SessionStore,
    pub(crate) budget: crate::run_budget::RunBudget,
    pub(crate) autonomy: crate::yolo::YoloMode,
    pub(crate) autonomy_scope: AutonomyScope,
    pub(crate) trust: crate::workspace_trust::WorkspaceTrustGate,
}

#[async_trait]
impl SessionFactory for SessionRuntime {
    async fn build(
        &self,
        id: SessionId,
        interaction: Arc<InteractionService>,
        active: crate::tool::SharedActiveSessionId,
        execution_root: &Path,
    ) -> Result<RuntimeCore> {
        let snapshot = self
            .storage
            .load_runtime_session_snapshot(id)
            .await?
            .context("Missing session")?;
        let mut session = self.session.clone();
        session.ensure_provider(&snapshot.summary.provider_id);
        let selected = session.session_mut(&snapshot.summary.provider_id);
        selected.model = snapshot.summary.model.clone();
        selected.reasoning = snapshot.summary.reasoning;
        session.set_current_kind_id(&snapshot.summary.provider_id);
        let autonomy = match self.autonomy_scope {
            AutonomyScope::Shared => self.autonomy.clone(),
            AutonomyScope::PerSession => {
                let saved = self.storage.session_approval_level(id).await?;
                let ceiling = self.storage.approval_level().await?.unwrap_or_default();
                let level = saved.unwrap_or(self.autonomy.level()).min(ceiling);
                if saved.is_some_and(|saved| saved > ceiling) {
                    self.storage.set_session_approval_level(id, level).await?;
                }
                crate::yolo::YoloMode::with_level(level)
            }
        };
        RuntimeBuilder::new(RuntimeBuildRequest {
            surface: SurfaceKind::Server,
            storage: self.storage.clone(),
            project_root: execution_root.to_path_buf(),
            session_project_root: self.root.clone(),
            model_catalog: self.catalog.clone(),
            registry: self.registry.clone(),
            session_store: Arc::new(Mutex::new(session)),
            run_budget: self.budget,
            interaction,
            active_session_id: active,
            yolo_mode: autonomy,
            current_session_id: Some(id),
            system_prompt_suffix: None,
            workspace_trust: self.trust.clone(),
        })
        .build()
        .await
    }
}

/// Why `resume` could not claim a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ClaimError {
    /// Another process holds the claim, or its heartbeat is still inside the
    /// liveness fence (a crashed owner becomes claimable once it goes stale).
    #[error("Session is still owned by another live bonsai process")]
    Live,
    #[error("Session does not exist")]
    NotFound,
    #[error("Session belongs to a different workspace")]
    DifferentProject,
}

/// Latest turn to reach a terminal state in this loaded session. A client
/// can miss the entire running interval between two session-list polls.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct FinishedRun {
    run_id: String,
    status: CompletionStatus,
}

#[derive(Debug, Clone)]
pub(crate) struct ControlSnapshot {
    pub(crate) session_id: SessionId,
    pub(crate) run_id: Option<String>,
    pub(crate) last_finished: Option<FinishedRun>,
    pub(crate) state: String,
    pub(crate) pending: Vec<InteractionRequest>,
    pub(crate) failure: Option<String>,
    /// The persona a loaded session runs, kept with the session so a reload
    /// brings it back; only the mode and start commands change it.
    pub(crate) mode: SessionMode,
    pub(crate) supports_images: bool,
}

/// The built-in personas a browser can choose for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionMode {
    #[default]
    Coding,
    /// The read-only plan agent, which writes only the plan document.
    Planning,
}

impl SessionMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Coding => "coding",
            Self::Planning => "planning",
        }
    }

    /// Reads a stored mode; anything unknown is the coding agent.
    pub(crate) fn parse(value: &str) -> Self {
        if value == "planning" {
            Self::Planning
        } else {
            Self::Coding
        }
    }

    const fn agent(self) -> crate::agent::AgentMode {
        match self {
            Self::Coding => crate::agent::AgentMode::Coding,
            Self::Planning => crate::agent::AgentMode::Planning,
        }
    }
}

/// What a server turn runs: the user's message, or the plan handoff that
/// the TUI's `/start` performs.
#[derive(Debug)]
enum TurnInput {
    Prompt,
    Review {
        display: String,
        comments: Vec<crate::protocol::SentReview>,
        files: HashSet<PathBuf>,
    },
    Images(Vec<crate::storage::SessionImage>),
    PlanComment {
        display: String,
    },
    Plan {
        plan: Box<crate::plan::PlanDoc>,
        phase: Option<usize>,
    },
}

/// How a plan start request ended.
#[derive(Debug)]
pub(crate) enum StartPlan {
    Started(crate::storage::ServerCommand),
    Busy,
    NoPlan,
    NoPhase,
}

/// How a task-status change ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskToggle {
    /// The plan's revision after the change (unchanged when it already held).
    Updated(u64),
    /// The plan changed since the caller read `revision`.
    Stale(u64),
    NoTask,
}

/// A revision-bound save of the current canvas.
#[derive(Debug)]
pub(crate) enum PlanSave {
    Saved(crate::storage::SavedPlanSummary),
    Stale,
    Empty,
}

/// Admission result for a revision-bound planner comment.
#[derive(Debug)]
pub(crate) enum PlanCommentResult {
    Sent(crate::storage::ServerCommand),
    Busy,
    Stale,
    Invalid,
}

/// The task text a plan run records, as the TUI words it.
fn plan_task_goal(plan: &crate::plan::PlanDoc, phase: Option<usize>) -> String {
    let title = plan.title.trim();
    match (title.is_empty(), phase) {
        (true, None) => "Implement plan".to_owned(),
        (true, Some(phase)) => format!("Implement plan (phase {})", phase + 1),
        (false, None) => format!("Implement plan: {title}"),
        (false, Some(phase)) => format!("Implement plan: {title} (phase {})", phase + 1),
    }
}

/// Shared domain data only; neither provider wire messages nor ratatui state.
#[derive(Debug, Clone)]
pub(crate) struct SessionSnapshot {
    pub(crate) control: ControlSnapshot,
    pub(crate) watermark: u64,
    pub(crate) transcript: Vec<crate::protocol::TranscriptItem>,
    /// Absolute transcript entry where the current provider attempt began.
    pub(crate) attempt_start: Option<usize>,
    pub(crate) status: Option<String>,
    pub(crate) queued_followups: Vec<String>,
    pub(crate) plan: crate::plan::PlanDoc,
    pub(crate) todos: Vec<crate::todo::TodoItem>,
    pub(crate) goal: Option<crate::goal::GoalRecord>,
    pub(crate) goal_elapsed_ms: Option<u64>,
    pub(crate) budget: crate::run_budget::RunBudget,
    pub(crate) usage: (u64, u64, Option<u64>),
}

#[derive(Debug)]
pub(crate) enum GoalControl {
    Set(String),
    Pause,
    Resume,
    Clear,
}

#[derive(Debug, Clone, Copy)]
struct LiveGoalRun {
    task_id: crate::storage::TaskRunId,
    started_at: std::time::Instant,
}

type SharedGoalClock = Arc<std::sync::Mutex<Option<LiveGoalRun>>>;

fn live_goal_runtime(clock: &SharedGoalClock) -> Option<(crate::storage::TaskRunId, Duration)> {
    clock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|run| (run.task_id, run.started_at.elapsed()))
}

struct Loaded {
    id: SessionId,
    core: Arc<Mutex<RuntimeCore>>,
    autonomy: crate::yolo::YoloMode,
    sink: Arc<SessionSink>,
    inspections: super::inspection::InspectionSources,
    interaction: Arc<InteractionService>,
    control: Arc<Mutex<ControlSnapshot>>,
    cancellation: CancellationToken,
    ownership: CancellationToken,
    services: Arc<SessionServices>,
    todo_store: crate::todo::SharedTodoStore,
    plan_store: crate::plan::SharedPlanStore,
    goal: crate::goal::GoalService,
    goal_clock: SharedGoalClock,
    run_budget: crate::run_budget::RunBudget,
    worker: Option<tokio::task::JoinHandle<()>>,
    followups: Option<ServerFollowups>,
    busy: crate::storage::SharedBusyFlag,
    storage: Storage,
    released: bool,
}

struct ServerFollowups {
    run: String,
    goal_id: String,
    next_id: u64,
    sender: mpsc::UnboundedSender<crate::agent::QueuedUserMessageCommand>,
    wake: Arc<tokio::sync::Notify>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        self.ownership.cancel();
        self.cancellation.cancel();
        if self.released {
            return;
        }
        // A cancelled caller or failed bounded shutdown does not abandon children.
        // The detached cleanup owns the OS claim until the actual futures settle.
        let core = self.core.clone();
        let services = self.services.clone();
        let storage = self.storage.clone();
        let id = self.id;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let core = core.lock().await;
                loop {
                    core.agent.cancel_running_subagents();
                    let _ = core
                        .background_tasks
                        .stop_all_running(Duration::from_secs(1))
                        .await;
                    let _ = core
                        .terminals
                        .stop_all_running(Duration::from_secs(1))
                        .await;
                    if !core.agent.has_active_subagent_runs()
                        && !core.background_tasks.has_running().await
                        && core
                            .terminals
                            .list()
                            .await
                            .iter()
                            .all(|t| t.status.is_finished())
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let _ = storage.finish_session_run(id).await;
                let _ = storage
                    .finish_active_session_at_disconnect(
                        id,
                        crate::storage::SessionStatus::Interrupted,
                    )
                    .await;
                drop(services);
            });
        }
    }
}

struct SessionServices {
    _owner: crate::storage::SessionOwnerGuard,
    heartbeat: tokio::task::JoinHandle<()>,
    prompts: tokio::task::JoinHandle<()>,
    domain: std::sync::Mutex<Option<AbortTask>>,
}

impl Drop for SessionServices {
    fn drop(&mut self) {
        self.heartbeat.abort();
        self.prompts.abort();
    }
}

struct AbortTask(tokio::task::JoinHandle<()>);
impl Drop for AbortTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct State {
    loaded: Option<Loaded>,
    closed: bool,
}

/// Commands serialize under `state`; the worker never holds that mutex.
/// A loaded session retains ownership until explicit drain, including children.
pub(crate) struct Controller {
    root: PathBuf,
    /// Where tools act; `root` unless this session runs in a worktree.
    execution_root: PathBuf,
    storage: Storage,
    factory: Arc<dyn SessionFactory>,
    state: Mutex<State>,
}

impl Controller {
    pub(crate) fn new(
        root: &Path,
        storage: Storage,
        factory: Arc<dyn SessionFactory>,
    ) -> Result<Self> {
        let root = root.canonicalize()?;
        Ok(Self {
            execution_root: root.clone(),
            root,
            storage,
            factory,
            state: Mutex::new(State {
                loaded: None,
                closed: false,
            }),
        })
    }

    /// Runs this controller's session in `path` (a managed worktree of the
    /// workspace) instead of the workspace itself.
    #[must_use]
    pub(crate) fn in_worktree(mut self, path: &Path) -> Self {
        self.execution_root = path.to_path_buf();
        self
    }

    /// Create durable state only. It does not acquire an execution slot or run a model.
    pub(crate) async fn create(&self, selection: &SessionRunSelection) -> Result<SessionId> {
        let state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        create_session(&self.storage, &self.root, selection).await
    }

    /// Claim and restore without calling the model. Another loaded session must
    /// first be drained; idle foreground does not imply idle children.
    pub(crate) async fn resume(
        &self,
        id: SessionId,
        selection: &SessionRunSelection,
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        if let Some(loaded) = &state.loaded {
            anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
            anyhow::ensure!(
                loaded.control.lock().await.failure.is_none(),
                "Session requires recovery"
            );
            return Ok(());
        }
        let owner = self
            .storage
            .try_session_owner(id)?
            .ok_or(ClaimError::Live)?;
        match self
            .storage
            .claim_session_with_owner(&self.root, id, Some(selection), &owner)
            .await?
        {
            crate::storage::ResumeSessionOutcome::Resumed => {}
            crate::storage::ResumeSessionOutcome::Live => return Err(ClaimError::Live.into()),
            crate::storage::ResumeSessionOutcome::NotFound => {
                return Err(ClaimError::NotFound.into());
            }
            crate::storage::ResumeSessionOutcome::DifferentProject => {
                return Err(ClaimError::DifferentProject.into());
            }
        }
        let result = tokio::time::timeout(Duration::from_secs(30), self.load(id, owner))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Session initialization timed out")));
        match result {
            Ok(loaded) => {
                state.loaded = Some(loaded);
                Ok(())
            }
            Err(error) => {
                self.storage
                    .mark_session_status(id, crate::storage::SessionStatus::Interrupted)
                    .await?;
                Err(error)
            }
        }
    }

    async fn load(
        &self,
        id: SessionId,
        owner: crate::storage::SessionOwnerGuard,
    ) -> Result<Loaded> {
        self.storage.interrupt_abandoned_server_commands(id).await?;
        let snapshot = self
            .storage
            .load_runtime_session_snapshot(id)
            .await?
            .context("Session disappeared after claim")?;
        let sink = SessionSink::new(snapshot.transcript.clone());
        let (interaction, mut receiver) = InteractionService::new();
        let interaction = Arc::new(interaction);
        let control = Arc::new(Mutex::new(ControlSnapshot {
            session_id: id,
            run_id: None,
            last_finished: None,
            state: "idle".into(),
            pending: Vec::new(),
            failure: None,
            mode: SessionMode::Coding,
            supports_images: false,
        }));
        // Install the receiver before runtime construction: hooks can ask trust
        // questions while building. Unattended bootstrap must fail closed.
        let (boot_tx, mut boot_rx) = mpsc::channel(1);
        let prompts = tokio::spawn({
            let control = control.clone();
            let sink = sink.clone();
            let interaction = interaction.clone();
            async move {
                let mut booting = true;
                loop {
                    tokio::select! {
                        signal = boot_rx.recv(), if booting => {
                            if signal.is_none() { break; }
                            booting = false;
                        }
                        request = receiver.recv() => {
                            let Some(request) = request else { break; };
                            if booting {
                                let _ = interaction.respond(request_id(&request), deny(&request)).await;
                            } else {
                                let mut state = control.lock().await;
                                state.pending.push(request.clone());
                                sink.publish(SessionEvent::Interaction(request));
                            }
                        }
                    }
                }
            }
        });
        let active = Arc::new(Mutex::new(Some(id)));
        self.storage
            .register_peer_execution_root(id, &self.execution_root)
            .await?;
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ownership_cancel = CancellationToken::new();
        let heartbeat = tokio::spawn({
            let storage = self.storage.clone();
            let control = control.clone();
            let cancel = ownership_cancel.clone();
            let busy = busy.clone();
            async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(3));
                loop {
                    ticker.tick().await;
                    if let Err(error) = storage
                        .record_session_heartbeat(
                            id,
                            busy.load(std::sync::atomic::Ordering::Acquire),
                        )
                        .await
                    {
                        cancel.cancel();
                        let mut state = control.lock().await;
                        state.failure = Some(format!(
                            "Session heartbeat lost: {}",
                            crate::redact::redact(&error.to_string())
                        ));
                        state.state = "failed".into();
                        break;
                    }
                }
            }
        });
        let services = Arc::new(SessionServices {
            _owner: owner,
            heartbeat,
            prompts,
            domain: std::sync::Mutex::new(None),
        });
        let mut core = self
            .factory
            .build(
                id,
                interaction.clone(),
                active.clone(),
                &self.execution_root,
            )
            .await?;
        crate::runtime::session::restore(
            &mut core.agent,
            &self.storage,
            id,
            &core.todo_store,
            &core.plan_store,
            Some(&snapshot),
        )
        .await?;
        control.lock().await.supports_images = crate::model_resolution::model_supports_vision(
            &core.registry,
            Some(&core.model_catalog),
            &snapshot.summary.provider_id,
            &snapshot.summary.model,
        );
        let mode = self
            .storage
            .session_agent_mode(id)
            .await?
            .map_or(SessionMode::Coding, |mode| SessionMode::parse(&mode));
        if mode != SessionMode::Coding {
            core.agent.set_mode(mode.agent());
            control.lock().await.mode = mode;
        }
        // Reattach the durable goal before exposing this runtime. Binding
        // pauses an interrupted active goal; it never starts autonomous work.
        core.agent.goal.bind(self.storage.clone(), id).await?;
        core.agent.defer_goal_finalization = true;
        let goal = core.agent.goal.clone();
        goal.set_change_listener({
            let sink = sink.clone();
            Arc::new(move |record| sink.goal_updated(record))
        })
        .await;
        sink.context_updated(core.agent.context_report());
        let _ = boot_tx.send(()).await;
        crate::storage::activate_session_heartbeat(&self.storage, &active, id).await?;
        anyhow::ensure!(
            !ownership_cancel.is_cancelled(),
            "Session heartbeat lost during initialization"
        );
        let inspections = super::inspection::InspectionSources::new(&core);
        let domain = AbortTask(tokio::spawn({
            let plan = core.plan_store.clone();
            let todos = core.todo_store.clone();
            let sink = sink.clone();
            let inspections = inspections.clone();
            async move {
                let mut timer = tokio::time::interval(Duration::from_millis(50));
                let mut inspection_tick = 0u8;
                loop {
                    timer.tick().await;
                    {
                        let plan = plan.lock().await;
                        let todos = todos.lock().await;
                        sink.domain_updated(&plan, todos.todos());
                    }
                    inspection_tick = (inspection_tick + 1) % 5;
                    if inspection_tick == 0 {
                        inspections.refresh(&sink).await;
                    }
                }
            }
        }));
        *services
            .domain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(domain);
        let todo_store = core.todo_store.clone();
        let plan_store = core.plan_store.clone();
        let run_budget = core.run_budget;
        let autonomy = core.agent.yolo_mode();
        let goal_clock = Arc::new(std::sync::Mutex::new(None));
        Ok(Loaded {
            id,
            core: Arc::new(Mutex::new(core)),
            autonomy,
            sink,
            inspections,
            interaction,
            control,
            cancellation: ownership_cancel.child_token(),
            ownership: ownership_cancel,
            services,
            todo_store,
            plan_store,
            goal,
            goal_clock,
            run_budget,
            worker: None,
            followups: None,
            busy,
            storage: self.storage.clone(),
            released: false,
        })
    }

    /// The live knob is available while the worker holds its runtime lock.
    pub(crate) async fn autonomy_level(&self) -> Option<crate::tool::ApprovalLevel> {
        self.state
            .lock()
            .await
            .loaded
            .as_ref()
            .map(|loaded| loaded.autonomy.level())
    }

    /// Set only this loaded agent's policy, persisting before applying it.
    ///
    /// # Errors
    /// Fails when this session is not loaded or its policy cannot be saved.
    pub(crate) async fn set_autonomy(
        &self,
        id: SessionId,
        level: crate::tool::ApprovalLevel,
    ) -> Result<()> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        self.storage.set_session_approval_level(id, level).await?;
        loaded.autonomy.set_level(level);
        Ok(())
    }

    /// Refresh inherited defaults and lower every live policy to the operator cap.
    /// Explicit policies stay independent of the legacy server-wide knob.
    ///
    /// # Errors
    /// Fails if stored policy cannot be read or a lowered cap cannot be saved.
    pub(crate) async fn refresh_autonomy(
        &self,
        default: crate::tool::ApprovalLevel,
        ceiling: crate::tool::ApprovalLevel,
    ) -> Result<()> {
        let state = self.state.lock().await;
        if let Some(loaded) = &state.loaded {
            let saved = self.storage.session_approval_level(loaded.id).await?;
            let level = saved.unwrap_or(default).min(ceiling);
            if saved.is_some_and(|saved| saved > ceiling) {
                self.storage
                    .set_session_approval_level(loaded.id, level)
                    .await?;
            }
            loaded.autonomy.set_level(level);
        }
        Ok(())
    }

    pub(crate) async fn message(
        &self,
        id: SessionId,
        request: &str,
        prompt: &str,
    ) -> Result<crate::storage::ServerCommand> {
        self.admit_message(id, request, prompt, MessageIntent::Prompt, Vec::new())
            .await
    }

    /// Retry an idle failed run without ever delivering into a running goal.
    /// A replayed request returns its recorded receipt before checking the fence.
    ///
    /// # Errors
    /// Fails if another run replaced the failure, the session is busy, or the
    /// latest run did not fail. `None` names a freshly resumed archived session.
    pub(crate) async fn retry_message(
        &self,
        id: SessionId,
        request: &str,
        prompt: &str,
        after_run: Option<&str>,
    ) -> Result<crate::storage::ServerCommand> {
        self.admit_message(
            id,
            request,
            prompt,
            MessageIntent::RetryAfter(after_run),
            Vec::new(),
        )
        .await
    }

    pub(crate) async fn admit_message(
        &self,
        id: SessionId,
        request: &str,
        prompt: &str,
        intent: MessageIntent<'_>,
        images: Vec<crate::storage::SessionImage>,
    ) -> Result<crate::storage::ServerCommand> {
        anyhow::ensure!(
            !request.is_empty()
                && request.len() <= 128
                && (!prompt.trim().is_empty() || !images.is_empty()),
            "Invalid message or request ID"
        );
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_mut().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        let references = images
            .iter()
            .map(|image| image.reference.clone())
            .collect::<Vec<_>>();
        if let Some(command) = self
            .storage
            .server_command_with_images(id, request, prompt, &references)
            .await?
        {
            return Ok(command);
        }
        if !images.is_empty() && !loaded.control.lock().await.supports_images {
            return Err(super::images::UnsupportedModel.into());
        }
        let mut review = match intent {
            MessageIntent::Review {
                display,
                files,
                comments,
            } => Some((
                comments.to_vec(),
                display.to_owned(),
                review_paths(&self.execution_root, files)?,
            )),
            _ => None,
        };
        if let MessageIntent::RetryAfter(after_run) = intent {
            let control = loaded.control.lock().await;
            anyhow::ensure!(
                control.run_id.as_deref() == after_run,
                "The failed run changed"
            );
            anyhow::ensure!(
                loaded
                    .worker
                    .as_ref()
                    .is_none_or(|worker| worker.is_finished()),
                "Session is busy"
            );
            anyhow::ensure!(control.failure.is_none(), "Session requires local recovery");
            let transcript = loaded.sink.transcript();
            let failed = transcript
                .iter()
                .rev()
                .find_map(|item| match item {
                    crate::protocol::TranscriptItem::CompletionReport(report) => {
                        Some(report.status == crate::completion_report::CompletionStatus::Failed)
                    }
                    _ => None,
                })
                .unwrap_or(false);
            anyhow::ensure!(failed, "The latest run did not fail");
            // After a restart only the transcript survives. A matching prefix
            // can only narrow a retry's tools, never grant new capabilities.
            if let Some(text) = transcript.iter().rev().find_map(|item| match item {
                crate::protocol::TranscriptItem::UserMessage { text }
                | crate::protocol::TranscriptItem::ReviewMessage { text, .. } => {
                    Some(text.as_str())
                }
                crate::protocol::TranscriptItem::UserImageMessage { .. } => Some(""),
                _ => None,
            }) {
                if text.starts_with(QUESTION_HEADER) {
                    review = Some((
                        Vec::new(),
                        format!("{QUESTION_HEADER}{prompt}"),
                        HashSet::new(),
                    ));
                } else if let Some(rest) = text.strip_prefix(FIX_HEADER) {
                    // The first line is a JSON array, independent of any
                    // embedded newlines in filenames or historical code.
                    let (encoded, _) = rest.split_once('\n').context("Incomplete Fix scope")?;
                    let paths: Vec<String> = serde_json::from_str(encoded)?;
                    review = Some((
                        Vec::new(),
                        format!("{FIX_HEADER}{encoded}\n\n{prompt}"),
                        review_paths(&self.execution_root, &paths)?,
                    ));
                }
            }
        }
        if let Some((comments, display, files)) = review {
            anyhow::ensure!(
                images.is_empty(),
                "Review replies do not accept attachments"
            );
            anyhow::ensure!(
                files.is_empty() || loaded.control.lock().await.mode == SessionMode::Coding,
                "Fix requests require the coding agent"
            );
            anyhow::ensure!(
                loaded
                    .worker
                    .as_ref()
                    .is_none_or(|worker| worker.is_finished())
                    && loaded.goal.active_run_lease().await.is_none(),
                "Review replies need an idle session"
            );
            return self
                .spawn_run(
                    loaded,
                    id,
                    request,
                    prompt,
                    TurnInput::Review {
                        display,
                        files,
                        comments,
                    },
                )
                .await;
        }
        if loaded
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            let active = loaded.goal.snapshot().await;
            let queue = loaded.followups.as_mut().context("Session is busy")?;
            anyhow::ensure!(
                !loaded.cancellation.is_cancelled()
                    && active.as_ref().is_some_and(
                        |g| g.state == crate::goal::GoalState::Active && g.id == queue.goal_id
                    ),
                "Session is busy"
            );
            anyhow::ensure!(queue.next_id < 64, "Goal follow-up queue is full");
            if loaded.sink.queued_image_bytes()
                + references.iter().map(|image| image.byte_len).sum::<usize>()
                > super::images::MAX_QUEUED_IMAGE_BYTES
            {
                return Err(super::images::QueueFull.into());
            }
            let message_id = queue.next_id;
            queue.next_id += 1;
            self.storage
                .admit_server_followup_with_images(
                    id, request, prompt, &queue.run, message_id, &images,
                )
                .await?;
            let registered =
                loaded
                    .sink
                    .register_followup(&queue.run, message_id, request, prompt, &references);
            let sent = registered
                && queue
                    .sender
                    .send(crate::agent::QueuedUserMessageCommand::Send(
                        crate::agent::QueuedUserMessage {
                            id: message_id,
                            display_text: prompt.into(),
                            transcript_text: prompt.into(),
                            input: super::images::user_input(prompt, &images),
                        },
                    ))
                    .is_ok();
            if sent {
                queue.wake.notify_one();
            } else {
                self.storage
                    .interrupt_server_command(id, request, &queue.run)
                    .await?;
                self.storage
                    .record_followup_delivery(
                        id,
                        request,
                        &queue.run,
                        crate::protocol::FollowUpState::Interrupted,
                    )
                    .await?;
                loaded
                    .sink
                    .reject_followup(&queue.run, request, prompt, &references);
            }
            return Ok(crate::storage::ServerCommand {
                run_id: queue.run.clone(),
                state: if sent { "accepted" } else { "interrupted" }.into(),
            });
        }
        self.spawn_run(
            loaded,
            id,
            request,
            prompt,
            if images.is_empty() {
                TurnInput::Prompt
            } else {
                TurnInput::Images(images)
            },
        )
        .await
    }

    /// Validate a selected plan range and send its author's comment to the
    /// read-only planner. Successful retries survive later plan revisions.
    ///
    /// # Errors
    /// Fails when this controller does not own the session, the request ID
    /// conflicts, or persistence fails.
    pub(crate) async fn comment_plan(
        &self,
        id: SessionId,
        request: &str,
        comment: &crate::plan::PlanComment,
    ) -> Result<PlanCommentResult> {
        let prompt = comment.prompt()?;
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_mut().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        if let Some(command) = self.storage.server_command(id, request, &prompt).await? {
            return Ok(PlanCommentResult::Sent(command));
        }
        if loaded
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            return Ok(PlanCommentResult::Busy);
        }
        let plan = loaded.plan_store.lock().await;
        if comment.selection.revision != plan.revision {
            return Ok(PlanCommentResult::Stale);
        }
        if !comment.is_valid() || !comment.selection.matches(&plan) {
            return Ok(PlanCommentResult::Invalid);
        }
        drop(plan);
        self.storage
            .set_session_agent_mode(id, SessionMode::Planning.as_str())
            .await?;
        {
            let mut core = loaded.core.lock().await;
            core.agent.set_mode(SessionMode::Planning.agent());
            loaded.sink.context_updated(core.agent.context_report());
        }
        loaded.control.lock().await.mode = SessionMode::Planning;
        let command = self
            .spawn_run(
                loaded,
                id,
                request,
                &prompt,
                TurnInput::PlanComment {
                    display: comment.display_text(),
                },
            )
            .await?;
        Ok(PlanCommentResult::Sent(command))
    }

    /// Switch an idle loaded session between the coding and plan agents.
    /// The conversation is kept; the agent's tools and persona change.
    ///
    /// # Errors
    ///
    /// Fails when the session is not the loaded one or a run is in progress.
    pub(crate) async fn set_mode(&self, id: SessionId, mode: SessionMode) -> Result<()> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        anyhow::ensure!(
            loaded.worker.as_ref().is_none_or(|w| w.is_finished()),
            "Session is busy"
        );
        self.storage
            .set_session_agent_mode(id, mode.as_str())
            .await?;
        let mut core = loaded.core.lock().await;
        core.agent.set_mode(mode.agent());
        loaded.sink.context_updated(core.agent.context_report());
        loaded.control.lock().await.mode = mode;
        Ok(())
    }

    /// Hand the session's plan to the coding agent and run it, as the TUI's
    /// `/start` does: a fresh context seeded with the plan and its todos.
    /// `phase` limits the run to one phase of a phased plan.
    ///
    /// # Errors
    ///
    /// Fails when the session is busy, not loaded, or has no plan, or when
    /// `phase` names no phase.
    pub(crate) async fn start_plan(
        &self,
        id: SessionId,
        request: &str,
        phase: Option<usize>,
    ) -> Result<StartPlan> {
        anyhow::ensure!(
            !request.is_empty() && request.len() <= 128,
            "Invalid request ID"
        );
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_mut().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        let plan = loaded.plan_store.lock().await.clone();
        let prompt = plan_task_goal(&plan, phase);
        if let Some(command) = self.storage.server_command(id, request, &prompt).await? {
            return Ok(StartPlan::Started(command));
        }
        if loaded.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(StartPlan::Busy);
        }
        if plan.is_empty() {
            return Ok(StartPlan::NoPlan);
        }
        if phase.is_some_and(|p| p >= plan.phases.len()) {
            return Ok(StartPlan::NoPhase);
        }
        let command = self
            .spawn_run(
                loaded,
                id,
                request,
                &prompt,
                TurnInput::Plan {
                    plan: Box::new(plan),
                    phase,
                },
            )
            .await?;
        Ok(StartPlan::Started(command))
    }

    /// Mark one plan task done or open, by position: `phase` is the phase
    /// index (`None` for a flat plan's tasks) and `index` the task within it.
    /// `revision` is the plan the caller saw, so a toggle never lands on a
    /// task the planner has since rewritten. An idle session saves the plan
    /// at once; a running one saves it with the run.
    ///
    /// # Errors
    ///
    /// Fails when the session is not the loaded one or saving fails.
    pub(crate) async fn set_task_status(
        &self,
        id: SessionId,
        revision: u64,
        phase: Option<usize>,
        index: usize,
        status: crate::plan::PlanTaskStatus,
    ) -> Result<TaskToggle> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        let updated = {
            let mut plan = loaded.plan_store.lock().await;
            if plan.revision != revision {
                return Ok(TaskToggle::Stale(plan.revision));
            }
            let task = match phase {
                Some(phase) => plan
                    .phases
                    .get_mut(phase)
                    .and_then(|p| p.tasks.get_mut(index)),
                None => plan.tasks.get_mut(index),
            };
            let Some(task) = task else {
                return Ok(TaskToggle::NoTask);
            };
            if task.status != status {
                task.status = status;
                plan.revision = plan.revision.saturating_add(1);
            }
            plan.revision
        };
        if loaded.worker.as_ref().is_none_or(|w| w.is_finished()) {
            let core = loaded.core.lock().await;
            crate::runtime::session::persist(
                &self.storage,
                id,
                &core.agent,
                &core.todo_store,
                &core.plan_store,
                &loaded.sink.transcript(),
            )
            .await?;
        }
        Ok(TaskToggle::Updated(updated))
    }

    /// Freeze exactly the plan revision the caller saw into the library.
    ///
    /// # Errors
    /// Fails when this controller does not own the session or storage fails.
    pub(crate) async fn save_plan(&self, id: SessionId, revision: u64) -> Result<PlanSave> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        let plan = loaded.plan_store.lock().await.clone();
        if plan.revision != revision {
            return Ok(PlanSave::Stale);
        }
        if plan.title.trim().is_empty()
            || (plan.sections.is_empty()
                && plan.questions.is_empty()
                && plan.tasks.is_empty()
                && plan.phases.is_empty()
                && plan.findings.is_empty())
        {
            return Ok(PlanSave::Empty);
        }
        Ok(PlanSave::Saved(
            self.storage.save_session_plan_to_library(id, &plan).await?,
        ))
    }

    /// Replace the loaded session's plan, as the plan agent's tools would.
    #[cfg(test)]
    pub(crate) async fn replace_plan_for_test(&self, plan: crate::plan::PlanDoc) {
        let state = self.state.lock().await;
        if let Some(loaded) = &state.loaded {
            *loaded.plan_store.lock().await = plan;
        }
    }

    /// The loaded agent's built-in persona.
    #[cfg(test)]
    pub(crate) async fn agent_mode_for_test(&self) -> Option<crate::agent::AgentMode> {
        let core = {
            let state = self.state.lock().await;
            state.loaded.as_ref()?.core.clone()
        };
        let core = core.lock().await;
        core.agent.active_persona().builtin()
    }

    /// Admit and spawn a new foreground run on an idle loaded session.
    async fn spawn_run(
        &self,
        loaded: &mut Loaded,
        id: SessionId,
        request: &str,
        prompt: &str,
        mut input: TurnInput,
    ) -> Result<crate::storage::ServerCommand> {
        anyhow::ensure!(
            loaded.control.lock().await.failure.is_none(),
            "Session requires recovery after failed persistence"
        );
        let goal = loaded.goal.active_run_lease().await;
        let mut control = loaded.control.lock().await;
        if matches!(input, TurnInput::Plan { .. }) {
            // The handoff switches to the coding agent before the run.
            self.storage
                .set_session_agent_mode(id, SessionMode::Coding.as_str())
                .await?;
            control.mode = SessionMode::Coding;
        }
        let run = uuid::Uuid::now_v7().to_string();
        let images = match &input {
            TurnInput::Images(images) => images.as_slice(),
            _ => &[],
        };
        self.storage
            .admit_server_command_with_images(id, request, prompt, &run, images)
            .await?;
        loaded.cancellation = loaded.ownership.child_token();
        loaded
            .busy
            .store(true, std::sync::atomic::Ordering::Release);
        control.run_id = Some(run.clone());
        control.state = "running".into();
        drop(control);
        let checkpoint_position = match &mut input {
            TurnInput::Review {
                display, comments, ..
            } if !comments.is_empty() => {
                loaded
                    .sink
                    .review_message(display, &run, std::mem::take(comments))
            }
            TurnInput::PlanComment { display } | TurnInput::Review { display, .. } => {
                loaded.sink.user_message(display)
            }
            TurnInput::Images(images) if !images.is_empty() => {
                let references = images
                    .iter()
                    .map(|image| image.reference.clone())
                    .collect::<Vec<_>>();
                loaded.sink.user_image_message(prompt, &references)
            }
            _ => loaded.sink.user_message(prompt),
        };
        loaded.sink.publish(SessionEvent::Lifecycle {
            run_id: Some(run.clone()),
            state: "running".into(),
        });
        let (sender, receiver) = mpsc::unbounded_channel();
        let wake = Arc::new(tokio::sync::Notify::new());
        loaded.followups = goal.as_ref().map(|goal| {
            loaded.sink.begin_followups(&run);
            ServerFollowups {
                run: run.clone(),
                goal_id: goal.record.id.clone(),
                next_id: 0,
                sender,
                wake: wake.clone(),
            }
        });
        loaded.worker = Some(tokio::spawn(execute(TurnJob {
            core: loaded.core.clone(),
            sink: loaded.sink.clone(),
            inspections: loaded.inspections.clone(),
            control: loaded.control.clone(),
            storage: self.storage.clone(),
            id,
            run: run.clone(),
            prompt: prompt.to_owned(),
            input,
            checkpoint_position,
            request: request.to_owned(),
            initial_goal: goal,
            queued_messages: receiver,
            wake,
            goal_clock: loaded.goal_clock.clone(),
            cancel: loaded.cancellation.clone(),
            busy: loaded.busy.clone(),
            services: loaded.services.clone(),
        })));
        Ok(crate::storage::ServerCommand {
            run_id: run,
            state: "accepted".into(),
        })
    }

    /// Share MCP metadata with the ACP command menu, without a second runtime.
    pub(crate) async fn mcp_state(
        &self,
    ) -> Result<(Option<Arc<crate::mcp::McpHub>>, CancellationToken)> {
        let (core, ownership) = {
            let state = self.state.lock().await;
            let loaded = state.loaded.as_ref().context("No loaded session")?;
            (loaded.core.clone(), loaded.ownership.clone())
        };
        let core = core.lock().await;
        Ok((core.agent.mcp_hub().cloned(), ownership))
    }

    pub(crate) async fn snapshot(&self) -> Result<(ControlSnapshot, Arc<SessionSink>)> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("No loaded session")?;
        Ok((loaded.control.lock().await.clone(), loaded.sink.clone()))
    }

    /// Read current todo counts without contending on the executing engine.
    pub(crate) async fn todo_progress(&self) -> Option<crate::storage::server_api::TodoProgress> {
        let store = self.state.lock().await.loaded.as_ref()?.todo_store.clone();
        let todos = store.lock().await;
        Some(crate::storage::server_api::TodoProgress::from_todos(
            todos.todos(),
        ))
    }

    /// Read child evidence without acquiring the worker's runtime lock.
    pub(crate) async fn inspection(
        &self,
        session: SessionId,
        id: &crate::protocol::inspection::InspectionId,
    ) -> Option<(crate::protocol::inspection::ToolInspection, bool)> {
        let (sink, sources) = {
            let state = self.state.lock().await;
            let loaded = state
                .loaded
                .as_ref()
                .filter(|loaded| loaded.id == session)?;
            (loaded.sink.clone(), loaded.inspections.clone())
        };
        sources.read(&sink, id).await
    }

    pub(crate) async fn subscribe(
        &self,
    ) -> Result<(
        SessionSnapshot,
        tokio::sync::broadcast::Receiver<super::sink::OrderedEvent>,
    )> {
        let (snapshot, receiver, _) = self.subscribe_stream().await?;
        Ok((snapshot, receiver))
    }

    /// Obtain the replay owner under the same session fence as the snapshot.
    pub(crate) async fn subscribe_stream(
        &self,
    ) -> Result<(
        SessionSnapshot,
        tokio::sync::broadcast::Receiver<super::sink::OrderedEvent>,
        Arc<SessionSink>,
    )> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("No loaded session")?;
        let control = loaded.control.lock().await;
        // Match the publisher's lock order and retain domain guards through
        // subscription so no domain event can overtake these snapshot values.
        let plan = loaded.plan_store.lock().await;
        let todos = loaded.todo_store.lock().await;
        loaded.sink.domain_updated(&plan, todos.todos());
        let (goal, subscription) = loaded
            .goal
            .with_snapshot(|goal| {
                let goal = goal.cloned();
                loaded.sink.goal_updated(goal.clone());
                (goal, loaded.sink.subscribe_snapshot())
            })
            .await;
        let live = live_goal_runtime(&loaded.goal_clock);
        let sink = loaded.sink.clone();
        let mut snapshot = SessionSnapshot {
            control: control.clone(),
            watermark: subscription.watermark,
            transcript: subscription.transcript,
            attempt_start: subscription.attempt_start,
            status: (control.state == "running")
                .then_some(subscription.status)
                .flatten(),
            queued_followups: subscription.queued_followups,
            plan: plan.clone(),
            todos: todos.todos().to_vec(),
            goal,
            goal_elapsed_ms: None,
            budget: loaded.run_budget,
            usage: loaded.sink.usage(),
        };
        drop(todos);
        drop(plan);
        drop(control);
        drop(state);
        if let Some(goal) = &snapshot.goal {
            snapshot.goal_elapsed_ms = Some(
                self.storage
                    .goal_elapsed_ms(snapshot.control.session_id, &goal.id, live)
                    .await?,
            );
        }
        Ok((snapshot, subscription.events, sink))
    }

    /// Read recorded goal time and, when available, the verified live run.
    pub(crate) async fn goal_elapsed_ms(&self, id: SessionId, goal_id: &str) -> Result<u64> {
        let live = {
            let state = self.state.lock().await;
            state
                .loaded
                .as_ref()
                .filter(|loaded| loaded.id == id)
                .and_then(|loaded| live_goal_runtime(&loaded.goal_clock))
        };
        self.storage.goal_elapsed_ms(id, goal_id, live).await
    }

    /// True while the loaded session or any of its children still runs, or
    /// a prompt waits on it, or it requires recovery.
    pub(crate) async fn is_busy(&self) -> bool {
        self.ensure_idle().await.is_err()
    }

    async fn ensure_idle(&self) -> Result<()> {
        {
            let state = self.state.lock().await;
            if let Some(loaded) = &state.loaded {
                anyhow::ensure!(
                    loaded.control.lock().await.failure.is_none(),
                    "Session requires recovery before it can be unloaded"
                );
                anyhow::ensure!(
                    loaded.worker.as_ref().is_none_or(|w| w.is_finished()),
                    "Session is busy"
                );
                let core = loaded.core.lock().await;
                anyhow::ensure!(
                    !core.agent.has_active_subagent_runs()
                        && !core.background_tasks.has_running().await
                        && core
                            .terminals
                            .list()
                            .await
                            .iter()
                            .all(|t| t.status.is_finished()),
                    "Children are busy"
                );
            }
        }
        Ok(())
    }

    /// Release only an actually idle runtime; never cancel another token's work.
    pub(crate) async fn release_idle(&self) -> Result<()> {
        self.ensure_idle().await?;
        self.release(Duration::from_secs(5)).await
    }

    pub(crate) async fn interrupt(&self, id: SessionId) -> Result<()> {
        self.interrupt_run(id, None).await
    }

    /// Cancel only the displayed run when the caller identifies it. Keep the
    /// admission lock from the identity check through cancellation so a new
    /// turn cannot replace the token while a delayed Stop is being handled.
    ///
    /// # Errors
    /// Fails if the session is not loaded or the requested run is no longer active.
    pub(crate) async fn interrupt_run(&self, id: SessionId, run: Option<&str>) -> Result<()> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("No loaded session")?;
        anyhow::ensure!(loaded.id == id, "Wrong session");
        if let Some(run) = run {
            let control = loaded.control.lock().await;
            anyhow::ensure!(
                control.state == "running" && control.run_id.as_deref() == Some(run),
                "Run is no longer active"
            );
        }
        loaded.cancellation.cancel();
        deny_pending(loaded).await;
        Ok(())
    }

    /// Change goal intent without starting a run. Replacing or pausing a goal
    /// cancels any foreground work that could still be pursuing the old intent.
    pub(crate) async fn control_goal(
        &self,
        id: SessionId,
        action: GoalControl,
    ) -> Result<Option<crate::goal::GoalRecord>> {
        use crate::goal::GoalState;
        if let GoalControl::Set(objective) = &action {
            anyhow::ensure!(
                !objective.trim().is_empty(),
                "Goal objective must not be empty"
            );
            anyhow::ensure!(
                objective.trim().chars().count() <= 16_384,
                "Goal objective exceeds 16384 characters"
            );
        }
        let state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_ref().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Wrong session");
        anyhow::ensure!(
            loaded.control.lock().await.failure.is_none(),
            "Session requires recovery after failed persistence"
        );
        let current = loaded.goal.snapshot().await;
        let busy = loaded
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished());
        let cancel = match action {
            GoalControl::Set(objective) => {
                loaded.goal.set(&objective).await?;
                busy
            }
            GoalControl::Pause => {
                let goal = current.as_ref().context("No goal to pause")?;
                anyhow::ensure!(goal.state == GoalState::Active, "Goal is not active");
                loaded
                    .goal
                    .transition(&goal.id, GoalState::Paused, Some("Paused by user."))
                    .await?;
                anyhow::ensure!(
                    loaded.goal.snapshot().await.is_some_and(
                        |record| record.id == goal.id && record.state == GoalState::Paused
                    ),
                    "Goal changed before it could be paused"
                );
                busy
            }
            GoalControl::Resume => {
                anyhow::ensure!(!busy, "Wait for the current run to stop before resuming");
                let goal = current.as_ref().context("No goal to resume")?;
                anyhow::ensure!(
                    matches!(goal.state, GoalState::Paused | GoalState::Blocked),
                    "Goal cannot be resumed from its current state"
                );
                loaded
                    .goal
                    .transition(&goal.id, GoalState::Active, None)
                    .await?;
                false
            }
            GoalControl::Clear => {
                if current.is_some() {
                    loaded.goal.clear().await?;
                }
                busy && current.is_some_and(|goal| goal.state == GoalState::Active)
            }
        };
        if cancel {
            loaded.cancellation.cancel();
            deny_pending(loaded).await;
        }
        Ok(loaded.goal.snapshot().await)
    }

    pub(crate) async fn respond(
        &self,
        id: SessionId,
        run: &str,
        request: u64,
        outcome: InteractionOutcome,
    ) -> Result<()> {
        let state = self.state.lock().await;
        let loaded = state.loaded.as_ref().context("No loaded session")?;
        anyhow::ensure!(
            loaded.id == id && !loaded.cancellation.is_cancelled(),
            "Wrong or cancelled session"
        );
        let mut control = loaded.control.lock().await;
        anyhow::ensure!(control.run_id.as_deref() == Some(run), "Stale run");
        let index = control
            .pending
            .iter()
            .position(|r| request_id(r) == request)
            .context("Stale interaction")?;
        anyhow::ensure!(
            loaded.interaction.is_pending(request).await,
            "Stale interaction"
        );
        validate_answer(&control.pending[index], &outcome)?;
        loaded
            .interaction
            .respond(request, outcome)
            .await
            .map_err(|_| anyhow::anyhow!("Interaction cancelled"))?;
        control.pending.remove(index);
        loaded
            .sink
            .publish(SessionEvent::InteractionResolved(request));
        Ok(())
    }

    /// Drain before relinquishing ownership. On timeout the slot and claim are
    /// retained: a failed shutdown is never permission to start another session.
    pub(crate) async fn shutdown(&self, timeout: Duration) -> Result<()> {
        self.state.lock().await.closed = true;
        self.release(timeout).await
    }

    /// Explicitly relinquish an idle or cancelled session before switching.
    pub(crate) async fn release(&self, timeout: Duration) -> Result<()> {
        tokio::time::timeout(timeout, self.drain())
            .await
            .context("Session drain timed out; ownership retained")?
    }

    async fn drain(&self) -> Result<()> {
        let timeout = Duration::from_secs(5);
        let mut state = self.state.lock().await;
        let Some(loaded) = state.loaded.as_mut() else {
            return Ok(());
        };
        loaded.cancellation.cancel();
        deny_pending(loaded).await;
        if let Some(worker) = &mut loaded.worker {
            tokio::time::timeout(timeout, &mut *worker)
                .await
                .context("Session drain timed out; ownership retained")??;
        }
        loaded.worker = None;
        let core = loaded.core.lock().await;
        core.agent.cancel_running_subagents();
        let _ = core.background_tasks.stop_all_running(timeout).await;
        let _ = core.terminals.stop_all_running(timeout).await;
        anyhow::ensure!(
            !core.agent.has_active_subagent_runs()
                && !core.background_tasks.has_running().await
                && core
                    .terminals
                    .list()
                    .await
                    .iter()
                    .all(|terminal| terminal.status.is_finished()),
            "Session children did not drain"
        );
        // Teardown bookkeeping is best effort. The worker is joined and every
        // child is stopped, so no execution can continue, while a storage
        // hiccup here would otherwise keep the slot and the claim and make the
        // controller un-shutdownable: every retry replays the same failing
        // write. The last committed snapshot stays durable — crash recovery
        // promotes it — so record the loss instead of retaining ownership.
        loaded.sink.settle_running_tools();
        let still_clean = loaded.control.lock().await.failure.is_none();
        if still_clean
            && let Err(error) = crate::runtime::session::persist(
                &self.storage,
                loaded.id,
                &core.agent,
                &core.todo_store,
                &core.plan_store,
                &loaded.sink.transcript(),
            )
            .await
        {
            tracing::warn!(
                error = %format!("{error:#}"),
                session = loaded.id.as_i64(),
                "final session snapshot was not persisted while draining"
            );
        }
        let last_completed = loaded
            .sink
            .transcript()
            .iter()
            .rev()
            .find(|item| {
                matches!(
                    item,
                    crate::protocol::TranscriptItem::CompletionReport(_)
                        | crate::protocol::TranscriptItem::UserMessage { .. }
                        | crate::protocol::TranscriptItem::ReviewMessage { .. }
                )
            })
            .and_then(|item| match item {
                crate::protocol::TranscriptItem::CompletionReport(report) => Some(report.status),
                _ => None,
            });
        if let Err(error) = self
            .storage
            .finish_active_session_at_disconnect(
                loaded.id,
                last_completed.map_or(crate::storage::SessionStatus::Interrupted, |status| {
                    status.session_status()
                }),
            )
            .await
        {
            tracing::warn!(
                error = %format!("{error:#}"),
                session = loaded.id.as_i64(),
                "interrupted status was not recorded while draining"
            );
        }
        drop(core);
        loaded.released = true;
        state.loaded = None;
        Ok(())
    }
}

/// Durable state for a new session of `root`; it stays unloaded and idle.
pub(crate) async fn create_session(
    storage: &Storage,
    root: &Path,
    selection: &SessionRunSelection,
) -> Result<SessionId> {
    storage.start_server_session(root, selection, None).await
}

async fn deny_pending(loaded: &Loaded) {
    let pending = std::mem::take(&mut loaded.control.lock().await.pending);
    for request in pending {
        let _ = loaded
            .interaction
            .respond(request_id(&request), deny(&request))
            .await;
        loaded
            .sink
            .publish(SessionEvent::InteractionResolved(request_id(&request)));
    }
}

pub(super) fn request_id(request: &InteractionRequest) -> u64 {
    match request {
        InteractionRequest::Permission { request_id, .. }
        | InteractionRequest::SandboxEscalation { request_id, .. }
        | InteractionRequest::WebDomain { request_id, .. }
        | InteractionRequest::Question { request_id, .. }
        | InteractionRequest::ExtensionTool { request_id, .. }
        | InteractionRequest::HookTrust { request_id, .. } => *request_id,
    }
}

fn deny(request: &InteractionRequest) -> InteractionOutcome {
    match request {
        InteractionRequest::SandboxEscalation { .. } => {
            InteractionOutcome::SandboxEscalation(crate::interaction::EscalationDecision::Deny)
        }
        InteractionRequest::Question { .. } => InteractionOutcome::Question(None),
        _ => InteractionOutcome::Permission(crate::interaction::PermissionDecision::Deny),
    }
}

fn validate_answer(request: &InteractionRequest, answer: &InteractionOutcome) -> Result<()> {
    let valid = match (request, answer) {
        (
            InteractionRequest::SandboxEscalation { .. },
            InteractionOutcome::SandboxEscalation(_),
        ) => true,
        (
            InteractionRequest::Question {
                options, multiple, ..
            },
            InteractionOutcome::Question(Some(crate::interaction::InteractionAnswer::Choices(
                indices,
            ))),
        ) => {
            !indices.is_empty()
                && (*multiple || indices.len() == 1)
                && indices.iter().all(|i| *i < options.len())
                && indices
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == indices.len()
        }
        (InteractionRequest::Question { .. }, InteractionOutcome::Question(None)) => true,
        (
            InteractionRequest::Permission { .. }
            | InteractionRequest::WebDomain { .. }
            | InteractionRequest::ExtensionTool { .. }
            | InteractionRequest::HookTrust { .. },
            InteractionOutcome::Permission(_),
        ) => true,
        _ => false,
    };
    anyhow::ensure!(valid, "Response does not match interaction");
    Ok(())
}

/// Everything one spawned server turn owns, moved into the worker task.
struct TurnJob {
    core: Arc<Mutex<RuntimeCore>>,
    sink: Arc<SessionSink>,
    inspections: super::inspection::InspectionSources,
    control: Arc<Mutex<ControlSnapshot>>,
    storage: Storage,
    id: SessionId,
    run: String,
    prompt: String,
    input: TurnInput,
    checkpoint_position: usize,
    request: String,
    initial_goal: Option<crate::goal::GoalRunLease>,
    queued_messages: mpsc::UnboundedReceiver<crate::agent::QueuedUserMessageCommand>,
    wake: Arc<tokio::sync::Notify>,
    goal_clock: SharedGoalClock,
    cancel: CancellationToken,
    busy: crate::storage::SharedBusyFlag,
    /// Held for the turn's lifetime so session services outlive the worker.
    services: Arc<SessionServices>,
}

async fn execute(job: TurnJob) {
    let TurnJob {
        core,
        sink,
        inspections,
        control,
        storage,
        id,
        run,
        prompt,
        input,
        checkpoint_position,
        request,
        initial_goal,
        mut queued_messages,
        wake,
        goal_clock,
        cancel,
        busy,
        services: _services,
    } = job;
    let mut core = core.lock().await;
    let result = execute_turn(
        &mut core,
        &sink,
        &storage,
        id,
        ServerTurn {
            run: &run,
            prompt: &prompt,
            input,
            checkpoint_position,
            request: &request,
            goal: initial_goal.as_ref(),
            queued_messages: &mut queued_messages,
            wake: &wake,
            inspections: &inspections,
        },
        &goal_clock,
        cancel.clone(),
    )
    .await;
    *goal_clock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    if result.is_err() {
        queued_messages.close();
        let (delivered, pending) = sink.close_followups(&run);
        for request in delivered.iter().chain(pending.iter()) {
            if let Err(error) = storage.interrupt_server_command(id, request, &run).await {
                tracing::warn!(%error, "failed to interrupt follow-up");
            }
        }
        for (requests, delivery) in [
            (&delivered, crate::protocol::FollowUpState::Delivered),
            (&pending, crate::protocol::FollowUpState::Interrupted),
        ] {
            for request in requests {
                if let Err(error) = storage
                    .record_followup_delivery(id, request, &run, delivery)
                    .await
                {
                    tracing::warn!(%error, "failed to record follow-up delivery");
                }
            }
        }
        for request_id in pending {
            sink.publish_followup_interruption(&run, &request_id);
        }
        cancel.cancel();
        core.agent.cancel_running_subagents();
        let _ = core
            .background_tasks
            .stop_all_running(Duration::from_secs(5))
            .await;
        let _ = core
            .terminals
            .stop_all_running(Duration::from_secs(5))
            .await;
        let _ = storage.finish_session_run(id).await;
        sink.settle_running_tools();
        if let Some(goal) = &initial_goal
            && let Err(error) = core
                .agent
                .goal
                .transition_for_run(
                    goal,
                    crate::goal::GoalState::Blocked,
                    Some("Server execution or persistence failed."),
                )
                .await
        {
            tracing::warn!(%error, "failed to reconcile goal after server failure");
        }
    }
    busy.store(false, std::sync::atomic::Ordering::Release);
    let mut state = control.lock().await;
    state.pending.clear();
    let status = match result {
        Ok(status) if state.failure.is_none() => {
            state.state = "idle".into();
            status
        }
        result => {
            state.state = "failed".into();
            if let Err(error) = result {
                state.failure = Some(crate::redact::redact(&format!("{error:#}")).into_owned());
            }
            CompletionStatus::Failed
        }
    };
    state.last_finished = Some(FinishedRun {
        run_id: run.clone(),
        status,
    });
    sink.publish(SessionEvent::Lifecycle {
        run_id: Some(run),
        state: state.state.clone(),
    });
}

struct ServerTurn<'a> {
    run: &'a str,
    prompt: &'a str,
    input: TurnInput,
    checkpoint_position: usize,
    request: &'a str,
    goal: Option<&'a crate::goal::GoalRunLease>,
    queued_messages: &'a mut mpsc::UnboundedReceiver<crate::agent::QueuedUserMessageCommand>,
    wake: &'a tokio::sync::Notify,
    inspections: &'a super::inspection::InspectionSources,
}

async fn execute_turn(
    core: &mut RuntimeCore,
    sink: &Arc<SessionSink>,
    storage: &Storage,
    id: SessionId,
    turn: ServerTurn<'_>,
    goal_clock: &SharedGoalClock,
    cancel: CancellationToken,
) -> Result<CompletionStatus> {
    use crate::agent::{AgentRunResult, WaitReason};
    use crate::output::OutputSink;
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};
    let ServerTurn {
        run,
        prompt,
        input,
        checkpoint_position,
        request,
        goal,
        queued_messages,
        wake,
        inspections,
    } = turn;
    let task = match goal {
        Some(goal) => {
            storage
                .start_task_run_with_goal_id(id, None, &goal.record.id, &goal.record.objective)
                .await?
        }
        None => {
            // Task history requires a label. Keep image-only model input empty;
            // this display label is never injected as a user instruction.
            let label = if prompt.trim().is_empty() && matches!(input, TurnInput::Images(_)) {
                "Image message"
            } else {
                prompt
            };
            storage.start_task_run(id, None, label).await?
        }
    };
    let active_ms = storage.begin_session_run(id).await?;
    let session_policy = crate::timing::TimingPolicy::from_env();
    // A server turn enforces the session budget against what the session already
    // spent, exactly like the TUI and headless surfaces: restore the durable
    // counters before the run records its own.
    let restored_compute_ms = storage
        .session_active_compute_ms(id)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to load session compute time for a server turn");
            0
        });
    core.agent
        .restore_session_time(restored_compute_ms, active_ms);
    let selected = crate::run_budget::select_runtime_timeout(
        None,
        core.run_budget.max_run_duration(),
        core.run_budget.max_session_active_duration(),
        active_ms,
        session_policy,
    );
    let budget_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _timer = selected.map(|(duration, _)| {
        AbortTask(tokio::spawn({
            let cancel = cancel.clone();
            let hit = budget_hit.clone();
            async move {
                tokio::time::sleep(duration).await;
                hit.store(true, std::sync::atomic::Ordering::Release);
                cancel.cancel();
            }
        }))
    });
    let verification_before = core.agent.verification_runs().len();
    let review_before = core.agent.self_review_runs().len();
    let authorization_before = storage
        .recent_authorization_decisions(id, 1)
        .await?
        .first()
        .map(|decision| decision.id)
        .unwrap_or(0);
    sink.begin_completion_run();
    core.agent.begin_timing_run();
    if goal.is_some() {
        *goal_clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(LiveGoalRun {
            task_id: task.id,
            started_at: std::time::Instant::now(),
        });
    }
    let shared_sink: SharedSink = sink.clone();
    // Subscribe before execution so a fast background completion cannot race registration.
    let mut wakes = core.background_wakes.subscribe();
    let mut result = if cancel.is_cancelled() {
        Ok(AgentRunResult::Interrupted(String::new()))
    } else if selected.is_some_and(|(duration, _)| duration.is_zero()) {
        Err(anyhow::Error::new(
            selected
                .and_then(|(_, reason)| reason)
                .context("Missing budget reason")?,
        ))
    } else {
        match input {
            TurnInput::Review { files, .. } => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.checkpoint_position = Some(checkpoint_position);
                Box::pin(core.agent.run_review_reply(
                    input,
                    files,
                    cancel.clone(),
                    shared_sink.clone(),
                ))
                .await
            }
            TurnInput::PlanComment { .. } => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.checkpoint_position = Some(checkpoint_position);
                input.completion_contract =
                    Some(crate::agent::TaskCompletionContract::plan_action());
                core.agent
                    .run_with_borrowed_queue(
                        input,
                        cancel.clone(),
                        shared_sink.clone(),
                        queued_messages,
                    )
                    .await
            }
            TurnInput::Prompt => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.checkpoint_position = Some(checkpoint_position);
                core.agent
                    .run_with_borrowed_queue(
                        input,
                        cancel.clone(),
                        shared_sink.clone(),
                        queued_messages,
                    )
                    .await
            }
            TurnInput::Images(images) => {
                let mut input = super::images::user_input(prompt, &images);
                input.checkpoint_position = Some(checkpoint_position);
                drop(images);
                core.agent
                    .run_with_borrowed_queue(
                        input,
                        cancel.clone(),
                        shared_sink.clone(),
                        queued_messages,
                    )
                    .await
            }
            TurnInput::Plan { plan, phase } => {
                if let Some(saved) = storage
                    .session_summary(id)
                    .await?
                    .and_then(|session| session.source_plan_id)
                {
                    storage.mark_plan_started(saved, id).await?;
                }
                // The operator's run budget applies, unlike the TUI's
                // larger plan-run turn limit.
                let seeded = core
                    .agent
                    .implement_plan_from_with_context(
                        &plan,
                        phase,
                        crate::agent::PlanContextMode::Clean,
                    )
                    .await;
                sink.context_updated(core.agent.context_report());
                if seeded {
                    core.agent
                        .continue_with_borrowed_queue(
                            cancel.clone(),
                            shared_sink.clone(),
                            queued_messages,
                        )
                        .await
                } else {
                    Ok(AgentRunResult::Completed(String::new()))
                }
            }
        }
    };
    while let Ok(AgentRunResult::Waiting(wait)) = &result {
        let waiting = wait.clone();
        let ready: Result<()> = loop {
            tokio::select! {
                () = cancel.cancelled() => { break Ok(()); }
                () = wake.notified() => { if sink.has_pending_followups(run) { break Ok(()); } }
                ready = async {
                    match waiting.clone() {
                        WaitReason::BackgroundWork(wait) => loop {
                            let wake = wakes.recv().await.context("Background wake stream lost; explicit recovery required")?;
                            if wake.wait == wait {
                                core.agent.push_background_work_wake(&wake);
                                break;
                            }
                        },
                        WaitReason::Subagents(_) => { while core.subagents.has_active_detached() && !core.subagents.agent_wake_ready() {
                            core.subagents.wait_for_any_detached(Duration::from_millis(100)).await;
                        } },
                        WaitReason::Peer(wait) => {
                            while !core.peer_bus.recheck_wake_subscription(wait).await? && core.peer_bus.pending_inbox_count().await? == 0 {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        },
                        WaitReason::StartNewPlan => bail!("Planning surface handoff requires explicit user action"),
                    }
                    Ok(())
                } => break ready,
            }
        };
        if cancel.is_cancelled() {
            break;
        }
        if let Err(error) = ready {
            result = Err(error);
            break;
        }
        if !core.agent.goal.automatic_work_allowed().await {
            break;
        }
        result = core
            .agent
            .continue_with_borrowed_queue(cancel.clone(), shared_sink.clone(), queued_messages)
            .await;
    }
    queued_messages.close();
    let (mut delivered, pending) = sink.close_followups(run);
    delivered.push(request.to_owned());
    // Retain slot until the actual futures and processes have settled.
    core.agent.cancel_running_subagents();
    let background = core
        .background_tasks
        .stop_all_running(Duration::from_secs(5))
        .await;
    let terminals = core
        .terminals
        .stop_all_running(Duration::from_secs(5))
        .await;
    let drain = tokio::time::timeout(Duration::from_secs(5), async {
        while core.agent.has_active_subagent_runs() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    anyhow::ensure!(
        drain.is_ok()
            && background.iter().all(|b| b.status.is_finished())
            && terminals.iter().all(|t| t.status.is_finished()),
        "Children did not drain; session retains ownership"
    );
    inspections.refresh(sink).await;
    sink.settle_running_tools();
    let active_ms = storage.finish_session_run(id).await?;
    let exhaustion = if budget_hit.load(std::sync::atomic::Ordering::Acquire) {
        selected.and_then(|(_, reason)| reason)
    } else {
        result
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<crate::run_budget::RunBudgetExhaustion>())
            .copied()
    };
    let status = if exhaustion.is_some() {
        crate::completion_report::CompletionStatus::BudgetExhausted
    } else if cancel.is_cancelled() || matches!(&result, Ok(AgentRunResult::Interrupted(_))) {
        crate::completion_report::CompletionStatus::Interrupted
    } else {
        match &result {
            Ok(AgentRunResult::Completed(_)) => {
                crate::completion_report::CompletionStatus::Completed
            }
            Ok(AgentRunResult::Incomplete { failure, .. }) => match failure.outcome {
                crate::agent::CompletionFailureOutcome::Unverified => {
                    crate::completion_report::CompletionStatus::Unverified
                }
                crate::agent::CompletionFailureOutcome::Blocked => {
                    crate::completion_report::CompletionStatus::Blocked
                }
                crate::agent::CompletionFailureOutcome::Failed => {
                    crate::completion_report::CompletionStatus::Failed
                }
                crate::agent::CompletionFailureOutcome::Cancelled => {
                    crate::completion_report::CompletionStatus::Interrupted
                }
            },
            Ok(AgentRunResult::Waiting(_)) => crate::completion_report::CompletionStatus::Blocked,
            _ => crate::completion_report::CompletionStatus::Failed,
        }
    };
    {
        let plan = core.plan_store.lock().await;
        let todos = core.todo_store.lock().await;
        sink.domain_updated(&plan, todos.todos());
    }
    let evidence = sink.completion_evidence();
    let verification = core
        .agent
        .verification_runs()
        .get(verification_before..)
        .and_then(|runs| runs.last())
        .cloned();
    let review = core
        .agent
        .self_review_runs()
        .get(review_before..)
        .and_then(|runs| runs.last())
        .cloned();
    let status = crate::completion_report::classify_completion_status(
        status,
        &evidence,
        verification.as_ref(),
    );
    let decisions = storage
        .recent_authorization_decisions(id, 500)
        .await?
        .into_iter()
        .filter(|decision| decision.id > authorization_before)
        .collect::<Vec<_>>();
    let report = crate::completion_report::CompletionReport::from_evidence(
        status,
        evidence,
        crate::completion_report::CompletionSessionEvidence {
            completion_guard: core.agent.completion_guard_trace(),
            verification,
            review,
            authorization_decisions: &decisions,
            usage: core.agent.usage_totals(),
            session_budget: core
                .agent
                .session_budget_usage()
                .with_session_wall_ms(active_ms),
            budget_exhaustion: exhaustion,
        },
    );
    if report.status == crate::completion_report::CompletionStatus::Failed
        && let Err(error) = &result
    {
        tracing::warn!(error = %crate::redact::redact(&format!("{error:#}")), "server execution failed");
        sink.error(super::contract::EXECUTION_FAILED_MESSAGE);
    }
    let mut transcript = sink.transcript();
    transcript.push(crate::protocol::TranscriptItem::CompletionReport(Box::new(
        report.clone(),
    )));
    crate::runtime::session::persist(
        storage,
        id,
        &core.agent,
        &core.todo_store,
        &core.plan_store,
        &transcript,
    )
    .await?;
    let outcome = match status {
        crate::completion_report::CompletionStatus::Completed => TaskOutcome::Succeeded,
        crate::completion_report::CompletionStatus::Interrupted => TaskOutcome::Cancelled,
        crate::completion_report::CompletionStatus::Blocked
        | crate::completion_report::CompletionStatus::BudgetExhausted => TaskOutcome::Blocked,
        _ => TaskOutcome::Failed,
    };
    let reason = outcome.requires_reason().then(|| {
        TaskTerminalReason::new(
            if exhaustion.is_some() {
                TaskTerminalReasonCode::BudgetExhausted
            } else if outcome == TaskOutcome::Cancelled {
                TaskTerminalReasonCode::UserCancelled
            } else {
                TaskTerminalReasonCode::ExecutionFailure
            },
            result
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .as_deref()
                .unwrap_or("Task did not satisfy its completion contract"),
        )
    });
    let timing = core.agent.take_timing_checkpoint();
    if !timing.is_empty()
        && let Err(error) = storage.checkpoint_task_run_timing(task.id, &timing).await
    {
        tracing::warn!(task_run_id = %task.id, error = %format!("{error:#}"), "failed to persist task timing");
    }
    storage
        .finish_task_run(task.id, outcome, reason.as_ref())
        .await?;
    storage
        .mark_session_termination(id, report.status.session_status(), exhaustion)
        .await?;
    storage.finish_server_commands(id, run, &delivered).await?;
    for request_id in pending {
        sink.publish_followup_interruption(run, &request_id);
    }
    sink.forget_followups(run);
    storage
        .api_audit(
            None,
            Some(id.as_i64()),
            Some(run),
            run,
            "completion",
            match outcome {
                TaskOutcome::Succeeded => "succeeded",
                TaskOutcome::Cancelled => "cancelled",
                TaskOutcome::Blocked => "blocked",
                _ => "failed",
            },
        )
        .await?;
    super::artifacts::Artifacts::new(storage.home_dir())?
        .publish_completion(storage, id.as_i64(), run, &report)
        .await?;
    if let Some(goal) = goal {
        let (state, reason) = crate::goal::terminal_from_completion_guarded(
            status,
            exhaustion,
            report.completion_guard.as_ref(),
        );
        core.agent
            .goal
            .transition_for_run(goal, state, reason.as_deref())
            .await?;
    }
    sink.completion(&report);
    Ok(report.status)
}
