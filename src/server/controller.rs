use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use super::sink::{SessionEvent, SessionSink};
use crate::completion_report::CompletionStatus;
use crate::interaction::{InteractionOutcome, InteractionRequest, InteractionService};
use crate::output::OutputSink;
use crate::runtime::run_session::RunKeepAlive;
use crate::runtime::{RuntimeBuildRequest, RuntimeBuilder, RuntimeCore, SurfaceKind};
use crate::storage::{SessionId, SessionRunSelection, Storage};

mod context;
mod turn;
pub(crate) use context::ContextEditOutcome;
use turn::{ServerTurn, execute_turn};

mod rewind;
pub(crate) use rewind::{CheckpointList, ForkRequest, RewindError, RewindRequest};

/// How often prompts are checked for ones that nothing waits for any more.
const WITHDRAWN_PROMPT_INTERVAL: Duration = Duration::from_secs(1);

/// Operator-owned construction. Requests cannot change workspace or authority.
#[async_trait]
pub(crate) trait SessionFactory: Send + Sync {
    /// Builds the runtime for the claimed session. Tools act in `execution_root`: the
    /// workspace itself, or a managed worktree of it for a parallel agent.
    /// The session stays recorded under the workspace either way.
    async fn build(
        &self,
        summary: &crate::storage::SessionSummary,
        interaction: Arc<InteractionService>,
        active: crate::tool::SharedActiveSessionId,
        execution_root: &Path,
    ) -> Result<RuntimeCore>;

    /// Points an idle, already built runtime at the model `summary` names.
    /// The conversation, tools, MCP servers and hooks stay as they are.
    async fn install_model(
        &self,
        summary: &crate::storage::SessionSummary,
        core: &mut RuntimeCore,
    ) -> Result<()>;
}

/// Whether a model change reached a runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelInstall {
    /// The loaded runtime now uses the model.
    Installed,
    /// Nothing is loaded; the model applies when the session loads.
    NotLoaded,
}

/// ACP shares its editor-owned knob; parallel browser agents own separate knobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutonomyScope {
    Shared,
    PerSession,
}

/// Only an occupied worker can be retried by an idle-only client.
#[derive(Debug, thiserror::Error)]
#[error("Session is busy")]
pub(crate) struct SessionBusy;

/// Why a "Run checks" request started nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ChecksRefused {
    /// The project has no configured or detected command of the wanted kind.
    #[error("No check command was detected or configured")]
    Unavailable,
    /// The plan agent cannot run project commands.
    #[error("Checks require the coding agent")]
    PlanMode,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum MessageIntent<'a> {
    Prompt,
    /// The task the user entered in the new chat form.
    QueuedGoal(&'a str),
    IdleOnly,
    Review {
        display: &'a str,
        comments: &'a [crate::protocol::SentReview],
        files: &'a [String],
    },
    RetryAfter(Option<&'a str>),
    QueuedAfter(&'a str),
    /// Join exactly this run at its next model call. Never starts another run.
    IntoRun(&'a str),
}

struct ReviewReply {
    comments: Vec<crate::protocol::SentReview>,
    display: String,
    files: HashSet<PathBuf>,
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
    pub(super) connections: Option<Arc<super::provider_setup::Connections>>,
    pub(crate) budget: crate::run_budget::RunBudget,
    pub(crate) autonomy: crate::yolo::YoloMode,
    pub(crate) autonomy_scope: AutonomyScope,
    pub(crate) trust: crate::workspace_trust::WorkspaceTrustGate,
}

impl SessionRuntime {
    /// Apply the durable binding only to this runtime's working copy.
    pub(super) async fn session_for(
        &self,
        summary: &crate::storage::SessionSummary,
    ) -> Result<crate::session::SessionStore> {
        let mut session = match &self.connections {
            Some(connections) => connections.session.lock().await.clone(),
            None => self.session.clone(),
        };
        let factory = self
            .registry
            .lookup(&summary.provider_id)
            .with_context(|| format!("Unknown provider '{}'", summary.provider_id))?;
        crate::model_resolution::restore_model(
            &mut session,
            &self.catalog,
            factory.metadata(),
            &summary.model,
            summary.reasoning,
        );
        // Another window can have picked a size since this server started.
        session.context_sizes = self.storage.context_sizes().await?;
        Ok(session)
    }
}

#[async_trait]
impl SessionFactory for SessionRuntime {
    async fn build(
        &self,
        summary: &crate::storage::SessionSummary,
        interaction: Arc<InteractionService>,
        active: crate::tool::SharedActiveSessionId,
        execution_root: &Path,
    ) -> Result<RuntimeCore> {
        let id = summary.id;
        let session = self.session_for(summary).await?;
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
        // A browser chat keeps the mode it started with, whatever is chosen in
        // the terminal or for other chats later.
        let work_mode = match self.autonomy_scope {
            AutonomyScope::Shared => None,
            AutonomyScope::PerSession => {
                let mode = match self.storage.session_work_mode(id).await? {
                    Some(mode) => mode,
                    None => {
                        let mode = self.storage.starting_work_mode().await?;
                        self.storage.set_session_work_mode(id, mode).await?;
                        mode
                    }
                };
                Some(mode)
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
            add_dirs: Vec::new(),
            work_mode,
            workspace_trust: self.trust.clone(),
        })
        .build()
        .await
    }

    async fn install_model(
        &self,
        summary: &crate::storage::SessionSummary,
        core: &mut RuntimeCore,
    ) -> Result<()> {
        let session = self.session_for(summary).await?;
        crate::commands::rebuild_agent_provider(
            &mut core.agent,
            &core.registry,
            &session,
            Some(&core.model_catalog),
        );
        *core.session_store.lock().await = session;
        Ok(())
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
    QueuedGoal {
        objective: String,
        images: Vec<crate::storage::SessionImage>,
    },
    /// Resume the latest request after its run failed or was stopped.
    Resume(Vec<crate::storage::SessionImage>),
    Review {
        display: String,
        comments: Vec<crate::protocol::SentReview>,
        files: HashSet<PathBuf>,
    },
    Images(Vec<crate::storage::SessionImage>),
    PlanComment {
        display: String,
        input: Box<crate::agent::UserInput>,
    },
    Plan {
        plan: Box<crate::plan::PlanDoc>,
        phase: Option<usize>,
    },
    /// Give each open task of the plan to an agent of its own.
    ParallelPlan {
        plan: Box<crate::plan::PlanDoc>,
        store: crate::plan::SharedPlanStore,
    },
    /// Run the project's checks and report, without a model turn.
    Checks(crate::verification::VerificationWorkflow),
}

impl TurnInput {
    /// Whether an open-ended message can join this turn. Review replies, plan
    /// comments and check runs have a fixed scope the message would not fit,
    /// and a parallel plan has no model turn of its own to read it.
    fn takes_messages(&self) -> bool {
        match self {
            Self::Prompt
            | Self::QueuedGoal { .. }
            | Self::Resume(_)
            | Self::Images(_)
            | Self::Plan { .. } => true,
            Self::Review { .. }
            | Self::PlanComment { .. }
            | Self::ParallelPlan { .. }
            | Self::Checks(_) => false,
        }
    }
}

/// What part of a plan to carry out, and by how many agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanExtent {
    Whole,
    /// One phase, counted from zero.
    Phase(usize),
    /// Every open task, each by an agent of its own.
    Parallel,
}

/// How a plan start request ended.
#[derive(Debug)]
pub(crate) enum StartPlan {
    Started(crate::storage::ServerCommand),
    Busy,
    NoPlan,
    NoPhase,
    /// The plan's tasks cannot be given to several agents.
    NotParallel,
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
fn plan_task_goal(plan: &crate::plan::PlanDoc, extent: PlanExtent) -> String {
    let mut goal = "Implement plan".to_owned();
    if extent == PlanExtent::Parallel {
        goal.push_str(" in parallel");
    }
    let title = plan.title.trim();
    if !title.is_empty() {
        goal.push_str(&format!(": {title}"));
    }
    if let PlanExtent::Phase(phase) = extent {
        goal.push_str(&format!(" (phase {})", phase + 1));
    }
    goal
}

/// Shared domain data only; neither provider wire messages nor ratatui state.
#[derive(Debug, Clone)]
pub(crate) struct SessionSnapshot {
    /// Display only, from this agent's live sandbox.
    pub(crate) sandbox: &'static str,
    pub(crate) control: ControlSnapshot,
    pub(crate) watermark: u64,
    pub(crate) transcript: Vec<crate::protocol::TranscriptItem>,
    pub(crate) transcript_total: usize,
    pub(crate) transcript_offset: usize,
    /// The last entry on this page is an unsaved attempt notice.
    pub(crate) unsaved_result: bool,
    /// Absolute transcript entry where the current provider attempt began.
    pub(crate) attempt_start: Option<usize>,
    pub(crate) status: Option<String>,
    /// Provisional answer text of the run in progress.
    pub(crate) draft: Option<String>,
    pub(crate) queued_followups: Vec<String>,
    pub(crate) plan: crate::plan::PlanDoc,
    pub(crate) todos: Vec<crate::todo::TodoItem>,
    pub(crate) goal: Option<crate::goal::GoalRecord>,
    pub(crate) goal_elapsed_ms: Option<u64>,
    pub(crate) budget: crate::run_budget::RunBudget,
    pub(crate) usage: (u64, u64, Option<u64>),
    pub(crate) context: super::sink::ContextSize,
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
    sandbox: crate::sandbox::CommandSandbox,
    unsaved_result: bool,
    core: Arc<Mutex<RuntimeCore>>,
    autonomy: crate::yolo::YoloMode,
    sink: Arc<SessionSink>,
    inspections: super::inspection::InspectionSources,
    side_questions: Arc<crate::agent::side_question::SideQuestions>,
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
    verification: crate::config::VerificationConfig,
    worker: Option<tokio::task::JoinHandle<()>>,
    followups: Option<ServerFollowups>,
    busy: crate::storage::SharedBusyFlag,
    storage: Storage,
    released: bool,
}

struct ServerFollowups {
    run: String,
    /// The goal this run serves. Its messages must not outlive it.
    goal_id: Option<String>,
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
                core.run_session.wait_for_cleanup().await;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseMode {
    IdleOnly,
    Cancel,
}

struct State {
    loaded: Option<Loaded>,
    closed: bool,
}

/// Adds what a side question cost to its session, however the question ended.
struct SaveUsage {
    core: Arc<Mutex<RuntimeCore>>,
    storage: Storage,
    session: SessionId,
}

impl Drop for SaveUsage {
    fn drop(&mut self) {
        let (core, storage) = (self.core.clone(), self.storage.clone());
        let session = Arc::new(Mutex::new(Some(self.session)));
        tokio::spawn(async move {
            if let Err(error) =
                crate::agent::side_question::save_usage(&*core, &storage, &session).await
            {
                tracing::warn!(error = %format!("{error:#}"), "failed to save side question usage");
            }
        });
    }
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
        let mut snapshot = self
            .storage
            .load_runtime_session_snapshot(id)
            .await?
            .context("Session disappeared after claim")?;
        let sink = SessionSink::new(std::mem::take(&mut snapshot.transcript));
        let (interaction, receiver) = InteractionService::new();
        let interaction = Arc::new(interaction);
        let control = Self::idle_control(id);
        let (boot_tx, prompts) = Self::spawn_prompts(&control, &sink, &interaction, receiver);
        let active = Arc::new(Mutex::new(Some(id)));
        self.storage
            .register_peer_execution_root(id, &self.execution_root)
            .await?;
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ownership_cancel = CancellationToken::new();
        let heartbeat = self.spawn_heartbeat(id, &control, &ownership_cancel, &busy);
        let services = Arc::new(SessionServices {
            _owner: owner,
            heartbeat,
            prompts,
            domain: std::sync::Mutex::new(None),
        });
        let mut core = self
            .factory
            .build(
                &snapshot.summary,
                interaction.clone(),
                active.clone(),
                &self.execution_root,
            )
            .await?;
        self.restore_core(id, &mut core, &snapshot, &control, &sink)
            .await?;
        let goal = core.agent.goal.clone();
        let _ = boot_tx.send(()).await;
        crate::storage::activate_session_heartbeat(&self.storage, &active, id).await?;
        anyhow::ensure!(
            !ownership_cancel.is_cancelled(),
            "Session heartbeat lost during initialization"
        );
        let inspections = Self::watch_domain(&core, &sink, &services);
        let todo_store = core.todo_store.clone();
        let plan_store = core.plan_store.clone();
        let run_budget = core.run_budget;
        let verification = core.agent.verification_config().clone();
        let autonomy = core.agent.yolo_mode();
        let side_questions = core.agent.side_questions();
        let goal_clock = Arc::new(std::sync::Mutex::new(None));
        Ok(Loaded {
            side_questions,
            id,
            sandbox: core.agent.sandbox(),
            unsaved_result: snapshot.summary.has_unsaved_result(),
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
            verification,
            worker: None,
            followups: None,
            busy,
            storage: self.storage.clone(),
            released: false,
        })
    }
    fn idle_control(id: SessionId) -> Arc<Mutex<ControlSnapshot>> {
        Arc::new(Mutex::new(ControlSnapshot {
            session_id: id,
            run_id: None,
            last_finished: None,
            state: "idle".into(),
            pending: Vec::new(),
            failure: None,
            mode: SessionMode::Coding,
            supports_images: false,
        }))
    }
    fn spawn_prompts(
        control: &Arc<Mutex<ControlSnapshot>>,
        sink: &Arc<SessionSink>,
        interaction: &Arc<InteractionService>,
        mut receiver: mpsc::UnboundedReceiver<InteractionRequest>,
    ) -> (mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
        // Install the receiver before runtime construction: hooks can ask trust
        // questions while building. Unattended bootstrap must fail closed.
        let (boot_tx, mut boot_rx) = mpsc::channel(1);
        let prompts = tokio::spawn({
            let control = control.clone();
            let sink = sink.clone();
            let interaction = interaction.clone();
            async move {
                let mut booting = true;
                let mut withdrawn = tokio::time::interval(WITHDRAWN_PROMPT_INTERVAL);
                loop {
                    tokio::select! {
                        _ = withdrawn.tick() => drop_withdrawn(&control, &sink, &interaction).await,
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
        (boot_tx, prompts)
    }
    fn spawn_heartbeat(
        &self,
        id: SessionId,
        control: &Arc<Mutex<ControlSnapshot>>,
        ownership_cancel: &CancellationToken,
        busy: &crate::storage::SharedBusyFlag,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn({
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
        })
    }
    async fn restore_core(
        &self,
        id: SessionId,
        core: &mut RuntimeCore,
        snapshot: &crate::storage::SessionSnapshot,
        control: &Mutex<ControlSnapshot>,
        sink: &Arc<SessionSink>,
    ) -> Result<()> {
        crate::runtime::session::restore(
            &mut core.agent,
            &self.storage,
            id,
            &core.todo_store,
            &core.plan_store,
            Some(snapshot),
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
        core.agent
            .goal
            .set_change_listener({
                let sink = sink.clone();
                Arc::new(move |record| sink.goal_updated(record))
            })
            .await;
        sink.context_updated(core.agent.context_report());
        Ok(())
    }
    fn watch_domain(
        core: &RuntimeCore,
        sink: &Arc<SessionSink>,
        services: &SessionServices,
    ) -> super::inspection::InspectionSources {
        let inspections = super::inspection::InspectionSources::new(core);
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
        inspections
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
    /// Fails if another run replaced the recoverable turn, the session is busy, or the
    /// last turn neither failed nor stopped. `None` names a freshly resumed archived session.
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
        let review = match intent {
            MessageIntent::Prompt | MessageIntent::QueuedGoal(_) | MessageIntent::IdleOnly => None,
            MessageIntent::IntoRun(run) => {
                anyhow::ensure!(
                    loaded
                        .followups
                        .as_ref()
                        .is_some_and(|queue| queue.run == run)
                        && loaded
                            .worker
                            .as_ref()
                            .is_some_and(|worker| !worker.is_finished()),
                    "The run already ended"
                );
                None
            }
            MessageIntent::QueuedAfter(run) => {
                let control = loaded.control.lock().await;
                anyhow::ensure!(
                    control.run_id.as_deref() == Some(run)
                        && control.failure.is_none()
                        && control.pending.is_empty()
                        && loaded
                            .worker
                            .as_ref()
                            .is_none_or(|worker| worker.is_finished()),
                    "Queued reply no longer follows the displayed run"
                );
                None
            }
            MessageIntent::Review {
                display,
                files,
                comments,
            } => Some(ReviewReply {
                comments: comments.to_vec(),
                display: display.to_owned(),
                files: review_paths(&self.execution_root, files)?,
            }),
            MessageIntent::RetryAfter(after) => self.retry_review(loaded, after, prompt).await?,
        };
        if let Some(review) = review {
            anyhow::ensure!(
                images.is_empty(),
                "Review replies do not accept attachments"
            );
            return self.admit_review(loaded, request, prompt, review).await;
        }
        if loaded
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            if matches!(
                intent,
                MessageIntent::IdleOnly | MessageIntent::QueuedGoal(_)
            ) {
                return Err(SessionBusy.into());
            }
            // Without an explicit target, only a goal takes messages mid-run.
            anyhow::ensure!(
                matches!(intent, MessageIntent::IntoRun(_))
                    || loaded
                        .followups
                        .as_ref()
                        .is_some_and(|queue| queue.goal_id.is_some()),
                "Session is busy"
            );
            return self
                .admit_followup(loaded, request, prompt, &images, &references)
                .await;
        }
        // The run can end between the check above and here.
        anyhow::ensure!(
            !matches!(intent, MessageIntent::IntoRun(_)),
            "The run already ended"
        );
        self.spawn_run(
            loaded,
            id,
            request,
            prompt,
            if matches!(intent, MessageIntent::RetryAfter(_)) {
                TurnInput::Resume(images)
            } else if let MessageIntent::QueuedGoal(objective) = intent {
                anyhow::ensure!(prompt == super::queue::START_GOAL, "Invalid goal launch");
                TurnInput::QueuedGoal {
                    objective: objective.to_owned(),
                    images,
                }
            } else if images.is_empty() {
                TurnInput::Prompt
            } else {
                TurnInput::Images(images)
            },
        )
        .await
    }
    async fn retry_review(
        &self,
        loaded: &Loaded,
        after_run: Option<&str>,
        prompt: &str,
    ) -> Result<Option<ReviewReply>> {
        let control = loaded.control.lock().await;
        anyhow::ensure!(control.run_id.as_deref() == after_run, "The run changed");
        anyhow::ensure!(
            loaded
                .worker
                .as_ref()
                .is_none_or(|worker| worker.is_finished()),
            "Session is busy"
        );
        anyhow::ensure!(control.failure.is_none(), "Session requires local recovery");
        let transcript = loaded.sink.transcript();
        let recoverable = transcript
            .iter()
            .rev()
            .find_map(|item| match item {
                crate::protocol::TranscriptItem::CompletionReport(report) => Some(matches!(
                    report.status,
                    CompletionStatus::Failed | CompletionStatus::Interrupted
                )),
                _ => None,
            })
            .unwrap_or(false);
        // The saved transcript can end with an older recoverable request.
        // An unsaved attempt supersedes it and has no prompt to replay.
        anyhow::ensure!(
            !loaded.unsaved_result && recoverable,
            "The latest run cannot be continued"
        );
        // After a restart only the transcript survives. A matching prefix
        // can only narrow a retry's tools, never grant new capabilities.
        if let Some(text) = transcript.iter().rev().find_map(|item| match item {
            crate::protocol::TranscriptItem::UserMessage { text }
            | crate::protocol::TranscriptItem::ReviewMessage { text, .. } => Some(text.as_str()),
            crate::protocol::TranscriptItem::UserImageMessage { .. } => Some(""),
            _ => None,
        }) {
            if text.starts_with(QUESTION_HEADER) {
                return Ok(Some(ReviewReply {
                    comments: Vec::new(),
                    display: format!("{QUESTION_HEADER}{prompt}"),
                    files: HashSet::new(),
                }));
            } else if let Some(rest) = text.strip_prefix(FIX_HEADER) {
                // The first line is a JSON array, independent of any
                // embedded newlines in filenames or historical code.
                let (encoded, _) = rest.split_once('\n').context("Incomplete Fix scope")?;
                let paths: Vec<String> = serde_json::from_str(encoded)?;
                return Ok(Some(ReviewReply {
                    comments: Vec::new(),
                    display: format!("{FIX_HEADER}{encoded}\n\n{prompt}"),
                    files: review_paths(&self.execution_root, &paths)?,
                }));
            }
        }
        Ok(None)
    }
    /// Run the project's own checks in an idle coding session.
    ///
    /// # Errors
    /// [`ChecksRefused`] when no command fits or the session plans,
    /// [`SessionBusy`] while anything runs, otherwise a storage failure.
    pub(crate) async fn run_checks(
        &self,
        id: SessionId,
        request: &str,
        kind: Option<crate::verification::VerificationKind>,
    ) -> Result<crate::storage::ServerCommand> {
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_mut().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        let workflow = crate::verification::VerificationProfile::resolve(
            &self.execution_root,
            &loaded.verification,
        )
        .check_run(kind)
        .ok_or(ChecksRefused::Unavailable)?;
        if let Some(command) = self
            .storage
            .server_command_with_images(id, request, &workflow.prompt, &[])
            .await?
        {
            return Ok(command);
        }
        if loaded
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
            || loaded.goal.active_run_lease().await.is_some()
        {
            return Err(SessionBusy.into());
        }
        if loaded.control.lock().await.mode != SessionMode::Coding {
            return Err(ChecksRefused::PlanMode.into());
        }
        let prompt = workflow.prompt.clone();
        self.spawn_run(loaded, id, request, &prompt, TurnInput::Checks(workflow))
            .await
    }

    async fn admit_review(
        &self,
        loaded: &mut Loaded,
        request: &str,
        prompt: &str,
        review: ReviewReply,
    ) -> Result<crate::storage::ServerCommand> {
        let id = loaded.id;
        let ReviewReply {
            comments,
            display,
            files,
        } = review;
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
        self.spawn_run(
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
        .await
    }

    async fn admit_followup(
        &self,
        loaded: &mut Loaded,
        request: &str,
        prompt: &str,
        images: &[crate::storage::SessionImage],
        references: &[crate::protocol::ImageReference],
    ) -> Result<crate::storage::ServerCommand> {
        let id = loaded.id;
        let active = loaded.goal.snapshot().await;
        let queue = loaded.followups.as_mut().context("Session is busy")?;
        anyhow::ensure!(
            !loaded.cancellation.is_cancelled()
                && queue.goal_id.as_ref().is_none_or(|goal_id| {
                    active.as_ref().is_some_and(|goal| {
                        goal.state == crate::goal::GoalState::Active && goal.id == *goal_id
                    })
                }),
            "Session is busy"
        );
        anyhow::ensure!(queue.next_id < 64, "Follow-up queue is full");
        if loaded.sink.queued_image_bytes()
            + references.iter().map(|image| image.byte_len).sum::<usize>()
            > super::images::MAX_QUEUED_IMAGE_BYTES
        {
            return Err(super::images::QueueFull.into());
        }
        let message_id = queue.next_id;
        queue.next_id += 1;
        self.storage
            .admit_server_followup_with_images(id, request, prompt, &queue.run, message_id, images)
            .await?;
        let registered = loaded
            .sink
            .register_followup(&queue.run, message_id, request, prompt, references);
        let sent = registered
            && queue
                .sender
                .send(crate::agent::QueuedUserMessageCommand::Send(
                    crate::agent::QueuedUserMessage {
                        id: message_id,
                        display_text: prompt.into(),
                        transcript_text: prompt.into(),
                        input: super::images::user_input(prompt, images),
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
                .reject_followup(&queue.run, request, prompt, references);
        }
        Ok(crate::storage::ServerCommand {
            run_id: queue.run.clone(),
            state: if sent { "accepted" } else { "interrupted" }.into(),
        })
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
        let input = comment.planner_input(&plan)?;
        drop(plan);
        let command = self
            .run_planner(loaded, id, request, &prompt, comment.display_text(), input)
            .await?;
        Ok(PlanCommentResult::Sent(command))
    }

    /// Have the planner draft `goal` as tasks for several agents. `None` while
    /// the session is busy.
    ///
    /// # Errors
    /// Fails when this controller does not own the session, the request ID
    /// conflicts, or persistence fails.
    pub(crate) async fn split_goal(
        &self,
        id: SessionId,
        request: &str,
        goal: &str,
    ) -> Result<Option<crate::storage::ServerCommand>> {
        let prompt = crate::plan::split_goal_prompt(goal);
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_mut().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        if let Some(command) = self.storage.server_command(id, request, &prompt).await? {
            return Ok(Some(command));
        }
        if loaded.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(None);
        }
        let display = format!("/batch {goal}");
        let mut input = crate::agent::UserInput::from_text(&prompt);
        input.discovery = crate::tool::discovery::DiscoveryMode::BatchDraft;
        self.run_planner(loaded, id, request, &prompt, display, input)
            .await
            .map(Some)
    }

    /// Switch an idle session to the planner. Keep the command key, visible
    /// transcript and model input distinct.
    async fn run_planner(
        &self,
        loaded: &mut Loaded,
        id: SessionId,
        request: &str,
        prompt: &str,
        display: String,
        input: crate::agent::UserInput,
    ) -> Result<crate::storage::ServerCommand> {
        self.storage
            .set_session_agent_mode(id, SessionMode::Planning.as_str())
            .await?;
        {
            let mut core = loaded.core.lock().await;
            core.agent.set_mode(SessionMode::Planning.agent());
            loaded.sink.context_updated(core.agent.context_report());
        }
        loaded.control.lock().await.mode = SessionMode::Planning;
        let input = TurnInput::PlanComment {
            display,
            input: Box::new(input),
        };
        self.spawn_run(loaded, id, request, prompt, input).await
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

    /// Change the model of the loaded session in place, only while it and its
    /// children are idle. Clients keep their stream and history.
    ///
    /// # Errors
    ///
    /// [`SessionBusy`] while anything runs; otherwise fails when the model
    /// cannot be saved or installed, leaving the old one in use.
    pub(crate) async fn set_model(
        &self,
        id: SessionId,
        next: &SessionRunSelection,
    ) -> Result<ModelInstall> {
        let state = self.state.lock().await;
        let Some(loaded) = state.loaded.as_ref() else {
            return Ok(ModelInstall::NotLoaded);
        };
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        Self::ensure_idle(&state).await.map_err(|_| SessionBusy)?;
        let previous = self
            .storage
            .session_summary(id)
            .await?
            .context("Session disappeared")?;
        let mut summary = previous.clone();
        summary.provider_id.clone_from(&next.provider_id);
        summary.model.clone_from(&next.model);
        summary.reasoning = next.reasoning;
        let mut core = loaded.core.lock().await;
        self.factory.install_model(&summary, &mut core).await?;
        if let Err(error) = self
            .storage
            .set_session_run_selection(id, &next.provider_id, &next.model, next.reasoning)
            .await
        {
            self.factory.install_model(&previous, &mut core).await?;
            return Err(error);
        }
        let supports_images = crate::model_resolution::model_supports_vision(
            &core.registry,
            Some(&core.model_catalog),
            &next.provider_id,
            &next.model,
        );
        loaded.control.lock().await.supports_images = supports_images;
        loaded.sink.context_updated(core.agent.context_report());
        Ok(ModelInstall::Installed)
    }

    /// Change how much goes out with each request of this chat, only while
    /// idle. A chat that is not loaded uses it from its next load.
    ///
    /// # Errors
    ///
    /// Fails with `SessionBusy` while work runs, or when it cannot be saved.
    pub(crate) async fn set_work_mode(
        &self,
        id: SessionId,
        mode: crate::work_mode::WorkMode,
    ) -> Result<()> {
        let state = self.state.lock().await;
        let Some(loaded) = state.loaded.as_ref() else {
            return self.storage.set_session_work_mode(id, mode).await;
        };
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        Self::ensure_idle(&state).await.map_err(|_| SessionBusy)?;
        self.storage.set_session_work_mode(id, mode).await?;
        let mut core = loaded.core.lock().await;
        core.agent.set_work_mode(mode);
        loaded.sink.context_updated(core.agent.context_report());
        Ok(())
    }

    /// Hand the session's plan to the coding agent and run it, as the TUI's
    /// `/start` does: a fresh context seeded with the plan and its todos.
    /// `extent` limits the run to one phase of a phased plan, or gives each
    /// open task to an agent of its own.
    ///
    /// # Errors
    ///
    /// Fails when the session is not loaded or the run cannot be saved.
    pub(crate) async fn start_plan(
        &self,
        id: SessionId,
        request: &str,
        extent: PlanExtent,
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
        let prompt = plan_task_goal(&plan, extent);
        if let Some(command) = self.storage.server_command(id, request, &prompt).await? {
            return Ok(StartPlan::Started(command));
        }
        if loaded.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(StartPlan::Busy);
        }
        if plan.is_empty() {
            return Ok(StartPlan::NoPlan);
        }
        let input = match extent {
            PlanExtent::Phase(phase) if phase >= plan.phases.len() => {
                return Ok(StartPlan::NoPhase);
            }
            PlanExtent::Parallel if plan.validate_parallel_tasks().is_err() => {
                return Ok(StartPlan::NotParallel);
            }
            PlanExtent::Parallel => TurnInput::ParallelPlan {
                plan: Box::new(plan),
                store: loaded.plan_store.clone(),
            },
            PlanExtent::Phase(phase) => TurnInput::Plan {
                plan: Box::new(plan),
                phase: Some(phase),
            },
            PlanExtent::Whole => TurnInput::Plan {
                plan: Box::new(plan),
                phase: None,
            },
        };
        let command = self.spawn_run(loaded, id, request, &prompt, input).await?;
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

    /// The provider and model the loaded agent would call next.
    #[cfg(test)]
    pub(crate) async fn agent_model_for_test(&self) -> Option<(String, String)> {
        let core = {
            let state = self.state.lock().await;
            state.loaded.as_ref()?.core.clone()
        };
        let core = core.lock().await;
        let session = core.session_store.lock().await;
        let identity = core.agent.active_model_identity_for_test()?;
        assert_eq!(
            identity,
            &crate::model_resolution::active_model_identity(&session),
            "the agent and its session settings name the same model"
        );
        Some((identity.provider_id.to_string(), identity.model.clone()))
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
        if let TurnInput::QueuedGoal { objective, .. } = &input {
            anyhow::ensure!(
                goal.as_ref()
                    .is_some_and(|lease| lease.record.objective == objective.trim()),
                "Queued goal changed"
            );
        }
        let mut control = loaded.control.lock().await;
        if matches!(
            input,
            TurnInput::Plan { .. } | TurnInput::ParallelPlan { .. }
        ) {
            // The handoff switches to the coding agent before the run.
            self.storage
                .set_session_agent_mode(id, SessionMode::Coding.as_str())
                .await?;
            control.mode = SessionMode::Coding;
        }
        let run = uuid::Uuid::now_v7().to_string();
        let images = match &input {
            TurnInput::Images(images)
            | TurnInput::Resume(images)
            | TurnInput::QueuedGoal { images, .. } => images.as_slice(),
            _ => &[],
        };
        self.storage
            .admit_server_command_with_images(id, request, prompt, &run, images)
            .await?;
        loaded.cancellation = loaded.ownership.child_token();
        loaded
            .busy
            .store(true, std::sync::atomic::Ordering::Release);
        loaded.unsaved_result = false;
        control.run_id = Some(run.clone());
        control.state = "running".into();
        drop(control);
        let checkpoint_position = Self::record_input(&loaded.sink, &run, prompt, &mut input);
        loaded.sink.publish(SessionEvent::Lifecycle {
            run_id: Some(run.clone()),
            state: "running".into(),
        });
        let (sender, receiver) = mpsc::unbounded_channel();
        let wake = Arc::new(tokio::sync::Notify::new());
        loaded.followups = (goal.is_some() || input.takes_messages()).then(|| {
            loaded.sink.begin_followups(&run);
            ServerFollowups {
                run: run.clone(),
                goal_id: goal.as_ref().map(|goal| goal.record.id.clone()),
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
    fn record_input(sink: &SessionSink, run: &str, prompt: &str, input: &mut TurnInput) -> usize {
        match input {
            TurnInput::Review {
                display, comments, ..
            } if !comments.is_empty() => {
                sink.review_message(display, run, std::mem::take(comments))
            }
            // Match the terminal's goal transcript and keep arbitrary task text
            // distinct from the review action prefixes checked on retry.
            TurnInput::QueuedGoal { objective, images } => {
                let display = format!("/goal {objective}");
                if images.is_empty() {
                    sink.user_message(&display)
                } else {
                    let references = images
                        .iter()
                        .map(|image| image.reference.clone())
                        .collect::<Vec<_>>();
                    sink.user_image_message(&display, &references)
                }
            }
            // The command list belongs to approvals and results. Keep the
            // full prompt for request identity and the agent's history.
            TurnInput::Checks(workflow) => sink.user_message(match workflow.kind {
                crate::verification::VerificationKind::Test => "Run the tests",
                crate::verification::VerificationKind::Build => "Run the build",
            }),
            TurnInput::PlanComment { display, .. } | TurnInput::Review { display, .. } => {
                sink.user_message(display)
            }
            TurnInput::Images(images) | TurnInput::Resume(images) if !images.is_empty() => {
                let references = images
                    .iter()
                    .map(|image| image.reference.clone())
                    .collect::<Vec<_>>();
                sink.user_image_message(prompt, &references)
            }
            _ => sink.user_message(prompt),
        }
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

    /// Answer a question about the chat without adding it to the chat, also
    /// while a run holds the runtime. `None` when the session is not loaded.
    pub(crate) async fn ask(
        &self,
        session: SessionId,
        question: &str,
    ) -> Option<Result<String, crate::agent::side_question::SideQuestionError>> {
        let (core, side_questions, closing) = {
            let state = self.state.lock().await;
            let loaded = state
                .loaded
                .as_ref()
                .filter(|loaded| loaded.id == session)?;
            (
                loaded.core.clone(),
                loaded.side_questions.clone(),
                loaded.ownership.child_token(),
            )
        };
        // A client that goes away drops this future. The cost still counts.
        let _saved = SaveUsage {
            core: core.clone(),
            storage: self.storage.clone(),
            session,
        };
        Some(side_questions.ask(&*core, question, closing).await)
    }

    pub(crate) async fn subscribe(
        &self,
    ) -> Result<(
        SessionSnapshot,
        tokio::sync::broadcast::Receiver<super::sink::OrderedEvent>,
    )> {
        // Exports and internal consumers need the actual transcript.
        let (snapshot, receiver, _) = self.subscribe_window(|total| 0..total, false).await?;
        Ok((snapshot, receiver))
    }

    /// Copy only the newest page under the same session fence as the replay
    /// owner. The stream may trim more rows to fit its byte budget.
    pub(crate) async fn subscribe_stream(
        &self,
    ) -> Result<(
        SessionSnapshot,
        tokio::sync::broadcast::Receiver<super::sink::OrderedEvent>,
        Arc<SessionSink>,
    )> {
        self.subscribe_window(
            |total| total.saturating_sub(super::contract::SNAPSHOT_ENTRIES)..total,
            true,
        )
        .await
    }

    pub(crate) async fn page(
        &self,
        select: impl FnOnce(usize) -> std::ops::Range<usize>,
    ) -> Result<SessionSnapshot> {
        Ok(self.subscribe_window(select, true).await?.0)
    }

    async fn subscribe_window(
        &self,
        select: impl FnOnce(usize) -> std::ops::Range<usize>,
        display: bool,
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
        let (goal, subscription, unsaved_result) = loaded
            .goal
            .with_snapshot(|goal| {
                let goal = goal.cloned();
                loaded.sink.goal_updated(goal.clone());
                // Count a display-only final row before selecting the page.
                // Keep it out of the recorder, replay log and agent history.
                let notice = display && loaded.unsaved_result && control.failure.is_none();
                let mut include = false;
                let mut view = loaded.sink.subscribe_window(|total| {
                    let range = select(total + usize::from(notice));
                    include = notice && range.contains(&total);
                    range
                });
                view.total += usize::from(notice);
                if include {
                    view.transcript
                        .push(super::contract::unsaved_result_notice());
                }
                (goal, view, include)
            })
            .await;
        let live = live_goal_runtime(&loaded.goal_clock);
        let sink = loaded.sink.clone();
        #[cfg(test)]
        self.storage.read_counts.copied.fetch_add(
            subscription.transcript.len(),
            std::sync::atomic::Ordering::Relaxed,
        );
        let mut snapshot = SessionSnapshot {
            sandbox: loaded.sandbox.network_summary(),
            control: control.clone(),
            watermark: subscription.watermark,
            transcript: subscription.transcript,
            transcript_total: subscription.total,
            transcript_offset: subscription.offset,
            unsaved_result,
            attempt_start: subscription.attempt_start,
            status: (control.state == "running")
                .then_some(subscription.status)
                .flatten(),
            draft: subscription.draft,
            queued_followups: subscription.queued_followups,
            plan: plan.clone(),
            todos: todos.todos().to_vec(),
            goal,
            goal_elapsed_ms: None,
            budget: loaded.run_budget,
            usage: loaded.sink.usage(),
            context: loaded.sink.context_size(),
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

    /// True while a worker or child is active, or recovery is required.
    pub(crate) async fn is_busy(&self) -> bool {
        let state = self.state.lock().await;
        Self::ensure_idle(&state).await.is_err()
    }

    async fn ensure_idle(state: &State) -> Result<()> {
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
        Ok(())
    }

    /// Check idle and drain under the same admission lock. A new prompt must
    /// either claim the slot first or observe that it has been released.
    pub(crate) async fn release_idle(&self) -> Result<()> {
        self.release_with(ReleaseMode::IdleOnly, Duration::from_secs(5))
            .await
    }

    #[cfg(test)]
    pub(super) async fn hold_admission_for_test(&self) -> impl Drop + '_ {
        self.state.lock().await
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
        self.release_with(ReleaseMode::Cancel, timeout).await
    }

    async fn release_with(&self, mode: ReleaseMode, timeout: Duration) -> Result<()> {
        tokio::time::timeout(timeout, self.drain(mode))
            .await
            .context("Session drain timed out; ownership retained")?
    }

    async fn drain(&self, mode: ReleaseMode) -> Result<()> {
        let timeout = Duration::from_secs(5);
        let mut state = self.state.lock().await;
        if mode == ReleaseMode::IdleOnly {
            Self::ensure_idle(&state).await?;
        }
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
        core.run_session.wait_for_cleanup().await;
        self.settle_disconnect(loaded, &core).await;
        drop(core);
        loaded.released = true;
        state.loaded = None;
        Ok(())
    }
    async fn settle_disconnect(&self, loaded: &Loaded, core: &RuntimeCore) {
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

/// Take prompts off every client once nothing waits for them, such as a
/// question whose tool call ended or whose time ran out.
async fn drop_withdrawn(
    control: &Mutex<ControlSnapshot>,
    sink: &SessionSink,
    interaction: &InteractionService,
) {
    // Answers hold the same lock, so an answered prompt is never seen here.
    let mut state = control.lock().await;
    let mut index = 0;
    while let Some(id) = state.pending.get(index).map(request_id) {
        if interaction.is_pending(id).await {
            index += 1;
        } else {
            state.pending.remove(index);
            sink.publish(SessionEvent::InteractionResolved(id));
        }
    }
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
        (_, InteractionOutcome::DenyAndExplain(text)) => {
            request.explained_denial().is_some()
                && crate::interaction::valid_single_line_reply(text)
        }
        (
            InteractionRequest::SandboxEscalation { kind, .. },
            InteractionOutcome::SandboxEscalation(answer),
        ) => kind.accepts(answer),
        (
            InteractionRequest::Question {
                options,
                multiple,
                allow_custom,
                ..
            },
            InteractionOutcome::Question(Some(answer)),
        ) => {
            use crate::interaction::{InteractionAnswer, valid_single_line_reply};
            let valid = |indices: &[usize]| {
                !indices.is_empty()
                    && (*multiple || indices.len() == 1)
                    && indices.iter().all(|i| *i < options.len())
                    && indices.iter().collect::<HashSet<_>>().len() == indices.len()
            };
            match answer {
                InteractionAnswer::Choices(indices) => valid(indices),
                InteractionAnswer::Annotated { choices, note } => {
                    *allow_custom && valid(choices) && valid_single_line_reply(note)
                }
                InteractionAnswer::Text(text) if options.is_empty() => {
                    text.len() <= crate::interaction::MAX_TEXT_ANSWER_BYTES
                }
                InteractionAnswer::Text(text) => *allow_custom && valid_single_line_reply(text),
                InteractionAnswer::Recommended(_) => false,
            }
        }
        (InteractionRequest::Question { .. }, InteractionOutcome::Question(None)) => true,
        (InteractionRequest::Permission { scope, .. }, InteractionOutcome::Permission(answer)) => {
            scope.accepts(answer)
        }
        (
            InteractionRequest::WebDomain { .. }
            | InteractionRequest::ExtensionTool { .. }
            | InteractionRequest::HookTrust { .. },
            InteractionOutcome::Permission(answer),
        ) => !matches!(
            answer,
            crate::interaction::PermissionDecision::AllowSimilar
                | crate::interaction::PermissionDecision::AskSeparately
        ),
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
        services,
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
            keep_alive: RunKeepAlive::new(services.clone()),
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
        interrupt_turn_followups(&storage, &sink, id, &run).await;
        cancel.cancel();
        reconcile_failed_turn(&mut core, &storage, id, &sink, initial_goal.as_ref()).await;
    }
    // The last report was taken inside the run, with the run's own tool set.
    sink.context_updated(core.agent.context_report());
    busy.store(false, std::sync::atomic::Ordering::Release);
    finish_turn_state(&control, &sink, run, result).await;
}

async fn interrupt_turn_followups(storage: &Storage, sink: &SessionSink, id: SessionId, run: &str) {
    let (delivered, pending) = sink.close_followups(run);
    for request in delivered.iter().chain(pending.iter()) {
        if let Err(error) = storage.interrupt_server_command(id, request, run).await {
            tracing::warn!(%error, "failed to interrupt follow-up");
        }
    }
    for (requests, delivery) in [
        (&delivered, crate::protocol::FollowUpState::Delivered),
        (&pending, crate::protocol::FollowUpState::Interrupted),
    ] {
        for request in requests {
            if let Err(error) = storage
                .record_followup_delivery(id, request, run, delivery)
                .await
            {
                tracing::warn!(%error, "failed to record follow-up delivery");
            }
        }
    }
    for request_id in pending {
        sink.publish_followup_interruption(run, &request_id);
    }
}

async fn reconcile_failed_turn(
    core: &mut RuntimeCore,
    storage: &Storage,
    id: SessionId,
    sink: &SessionSink,
    goal: Option<&crate::goal::GoalRunLease>,
) {
    core.agent.cancel_running_subagents();
    let _ = core.stop_processes(Duration::from_secs(5)).await;
    core.run_session.wait_for_cleanup().await;
    let _ = storage.finish_session_run(id).await;
    sink.settle_running_tools();
    if let Some(goal) = goal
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

async fn finish_turn_state(
    control: &Mutex<ControlSnapshot>,
    sink: &SessionSink,
    run: String,
    result: Result<CompletionStatus>,
) {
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

#[cfg(test)]
mod answer_tests {
    use super::*;
    use crate::interaction::{InteractionAnswer, QuestionOption};

    #[test]
    fn deny_and_explain_is_a_bounded_one_line_answer_to_actions_only() {
        use crate::server::contract::Answer;
        let decode = |value| serde_json::from_value::<Answer>(value).ok()?.outcome().ok();
        let answer =
            |text: &str| decode(serde_json::json!({"kind":"deny_and_explain","text":text}));
        let valid = answer(&"é".repeat(256)).unwrap();
        for bad in [
            "",
            "  ",
            "a\nb",
            "a\rb",
            "a\tb",
            "a\u{2028}b",
            "a\u{2029}b",
            &"é".repeat(257),
        ] {
            assert!(answer(bad).is_none());
        }
        for kind in ["permission", "sandbox", "deny_and_explain"] {
            assert!(
                decode(serde_json::json!({"kind":kind,"text":"no","decision":"allow_once"}))
                    .is_none()
            );
        }
        for request in [
            InteractionRequest::Permission {
                request_id: 1,
                scope: crate::interaction::ApprovalScope::Files,
                command: "write".into(),
                origin: None,
            },
            InteractionRequest::SandboxEscalation {
                request_id: 2,
                kind: crate::interaction::SandboxEscalationKind::DestructiveCommandAndSandbox,
                command: "command".into(),
                origin: None,
            },
            InteractionRequest::WebDomain {
                request_id: 3,
                url: "https://example.test/".into(),
                host: "example.test".into(),
                redirected_from: None,
                origin: None,
            },
            InteractionRequest::ExtensionTool {
                request_id: 4,
                id: "mcp.example.tool".into(),
                server: "example".into(),
                capabilities: vec![],
                args_preview: String::new(),
            },
        ] {
            assert!(validate_answer(&request, &valid).is_ok());
        }
        for request in [
            InteractionRequest::Question {
                request_id: 5,
                prompt: "Branch?".into(),
                header: None,
                options: vec![],
                multiple: false,
                allow_custom: false,
                origin: None,
            },
            InteractionRequest::HookTrust {
                request_id: 6,
                name: "hook".into(),
                event: "PreToolUse".into(),
                action_kind: "shell".into(),
                action_preview: "echo".into(),
            },
        ] {
            assert!(validate_answer(&request, &valid).is_err());
        }
    }

    #[tokio::test]
    async fn custom_question_replies_are_validated_for_the_exact_prompt() {
        use crate::server::contract::{Answer, interaction};
        use crate::tool::{Tool, ToolOutput, question::QuestionTool};
        use serde_json::json;

        let (service, mut rx) = crate::interaction::InteractionService::new();
        let service = Arc::new(service);
        let tool = QuestionTool::new(service.clone());
        let fixed = InteractionRequest::Question {
            request_id: 1,
            prompt: "Trust?".into(),
            header: None,
            options: vec![
                QuestionOption::new("Yes", ""),
                QuestionOption::new("No", ""),
            ],
            multiple: false,
            allow_custom: false,
            origin: None,
        };
        let decode = |value| serde_json::from_value::<Answer>(value).ok()?.outcome().ok();
        for (value, expected) in [
            (
                json!({"kind":"question","text":"Use C"}),
                "Custom answer: Use C",
            ),
            (
                json!({"kind":"question","choices":[1],"note":"Use a fixture"}),
                "Selected: B · Note: Use a fixture",
            ),
        ] {
            let mut answer = std::pin::pin!(tool.execute(json!({
                "question": "Which option?", "options": [{"label":"A"},{"label":"B"}], "wait_for_answer": true
            })));
            assert!(futures::poll!(answer.as_mut()).is_pending());
            let request = rx.recv().await.unwrap();
            let wire = interaction(&request);
            assert_eq!(wire["allow_custom"], true);
            for bad in [
                json!({"kind":"question","text":"  "}),
                json!({"kind":"question","text":"é".repeat(257)}),
                json!({"kind":"question","note":"Skip"}),
                json!({"kind":"question","choices":[],"note":"Skip"}),
                json!({"kind":"question","choices":[0,1],"note":"Both"}),
                json!({"kind":"question","choices":[2],"note":"None"}),
                json!({"kind":"question","choices":[1],"note":" "}),
                json!({"kind":"question","choices":[1],"note":"a\nb"}),
                json!({"kind":"question","choices":[1],"note":"a","text":"other"}),
            ] {
                assert!(decode(bad).is_none_or(|a| validate_answer(&request, &a).is_err()));
            }
            let reply = decode(value).unwrap();
            assert!(validate_answer(&fixed, &reply).is_err());
            assert!(validate_answer(&request, &reply).is_ok());
            service
                .respond(wire["request_id"].as_u64().unwrap(), reply)
                .await
                .unwrap();
            assert!(matches!(answer.await.unwrap(), ToolOutput::Text(text) if text == expected));
        }
    }

    #[test]
    fn a_question_takes_only_the_kind_of_answer_it_asked_for() {
        let question = |options| InteractionRequest::Question {
            request_id: 1,
            prompt: "Which branch?".into(),
            header: None,
            options,
            multiple: false,
            allow_custom: false,
            origin: None,
        };
        let text = |len: usize| {
            InteractionOutcome::Question(Some(InteractionAnswer::Text("a".repeat(len))))
        };
        let choice = InteractionOutcome::Question(Some(InteractionAnswer::Choices(vec![0])));
        let typed = question(Vec::new());
        assert!(validate_answer(&typed, &text(0)).is_ok());
        assert!(validate_answer(&typed, &text(512)).is_ok());
        assert!(validate_answer(&typed, &text(513)).is_err());
        assert!(validate_answer(&typed, &choice).is_err());
        assert!(validate_answer(&typed, &InteractionOutcome::Question(None)).is_ok());
        let choices = question(vec![QuestionOption::new("main", "")]);
        assert!(validate_answer(&choices, &choice).is_ok());
        assert!(validate_answer(&choices, &text(4)).is_err());
    }
}
