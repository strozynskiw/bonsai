use crate::tui::event::RunEvent;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
#[cfg(test)]
use tokio_util::sync::CancellationToken;

use crate::agent::{
    Agent, AgentMode, AgentRunResult, QueuedUserMessage, QueuedUserMessageCommand, RunCancellation,
    UserInput,
};
use crate::commands::{
    CommandMessageKind, CommandModalRequest, MemoryCommandRequest, handle_command_with_catalog,
    parse_memory_command,
};
use crate::completion_report::{
    CompletionReport, CompletionSessionEvidence, CompletionStatus, classify_completion_status,
};
use crate::model_catalog::ModelCatalog;
use crate::output::SharedSink;
use crate::plan::PlanDoc;
use crate::provider::ProviderRegistry;
use crate::runtime::execution::{
    ContextUpdate, ExecutionContext, ExecutionInput, ExecutionRequest,
};
use crate::runtime::run_session::{
    RunLease, RunLimits, RunRequest, RunSession, TaskConclusion, TaskRequest as TaskRunIntent,
};
use crate::session::{CredentialPersistence, SessionStore};
use crate::session_activity::SessionActivity;
use crate::storage::{
    SessionId, Storage, TaskOutcome, TaskRunId, TaskTerminalReason, TaskTerminalReasonCode,
};
use crate::subagent::SubagentRegistry;
use crate::task_intent::TaskPromptKind;
use crate::tui::event::{
    CommandOutcomeEvent, CommandOutputEvent, ModalKind, ProviderRunSelection, RuntimeEvent, UiError,
};
use crate::tui::run::{ReviewCanvasPreflightDeps, protect_canvas_before_review};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    AgentRun,
    Command,
    /// A `!` command from the composer: real tool work, but no agent run.
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewWorkflow {
    General,
    Security,
}

mod agent_run;
mod command_task;
#[cfg(test)]
mod outcome_tests;

struct TuiExecution {
    retry_model: Option<Box<crate::model_role::ModelShortcutSelection>>,
    agent: Arc<tokio::sync::Mutex<Agent>>,
    sink: SharedSink,
    persona: crate::agent::ActivePersona,
    queued_messages: Vec<QueuedUserMessage>,
    intent: TaskRunIntent,
    request: ExecutionRequest,
    context_update: ContextUpdate,
}

struct ActiveTask {
    started_at: Instant,
    kind: TaskKind,
    handle: JoinHandle<()>,
    cancellation: Option<RunCancellation>,
    queued_messages: Option<mpsc::UnboundedSender<QueuedUserMessageCommand>>,
    agent_persona: Option<crate::agent::ActivePersona>,
    task_run_id: Option<Arc<tokio::sync::Mutex<Option<TaskRunId>>>>,
}

#[derive(Debug)]
pub(crate) enum LiveTaskRuntime {
    Inactive,
    PendingIdentity,
    Running(TaskRunId, Duration),
}

#[derive(Clone)]
struct SessionRuntimeBudget {
    storage: Storage,
    active_session_id: crate::tool::SharedActiveSessionId,
    max_active_duration: Option<Duration>,
    /// Clock the session active-time budget consumes. Captured once when the
    /// runtime budget is installed so enforcement and the deadline selection
    /// cannot disagree, and so a test can pin either policy.
    timing_policy: crate::timing::TimingPolicy,
    activity: RunSession,
    subagents: Arc<SubagentRegistry>,
}

type SessionTiming = RunLease;

/// The clock the cumulative session active-time budget consumes.
///
/// Read from the same environment the runtime built the ledger with
/// (`TimingPolicy::from_env`), so enforcement and reporting never disagree about
/// which clock a run is charged on.
fn session_timing_policy() -> crate::timing::TimingPolicy {
    crate::timing::TimingPolicy::from_env()
}

#[derive(Clone)]
struct CompletionRunContext {
    verification_start: usize,
    agent: Arc<tokio::sync::Mutex<Agent>>,
    sink: SharedSink,
}

/// Runtime services required to execute a slash command task.
#[derive(Clone)]
pub(crate) struct CommandTaskDeps {
    pub(in crate::tui) agent: Arc<tokio::sync::Mutex<Agent>>,
    pub(in crate::tui) session_store: Arc<tokio::sync::Mutex<SessionStore>>,
    pub(in crate::tui) project_root: PathBuf,
    pub(in crate::tui) registry: Arc<ProviderRegistry>,
    pub(in crate::tui) model_catalog: Arc<ModelCatalog>,
    pub(in crate::tui) storage: Option<Storage>,
    pub(in crate::tui) credential_persistence: CredentialPersistence,
    /// The built-in mode active at dispatch, so `/model` in the command task
    /// records the selection against that mode's per-mode model entry.
    pub(in crate::tui) active_mode: Option<crate::agent::AgentMode>,
}

impl std::fmt::Debug for CommandTaskDeps {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandTaskDeps")
            .field("agent", &"<shared>")
            .field("session_store", &"<shared>")
            .field("project_root", &self.project_root)
            .field("registry", &"<shared>")
            .field("model_catalog", &"<shared>")
            .field("has_storage", &self.storage.is_some())
            .field("credential_persistence", &self.credential_persistence)
            .finish()
    }
}

#[derive(Debug, Clone, Copy)]
struct CompletionEvidenceBaseline {
    usage: crate::agent::UsageBaseline,
    verification_runs: usize,
    self_review_runs: usize,
    authorization_decision_id: Option<i64>,
}

/// Everything needed to resolve and apply a persona's model at run dispatch:
/// the per-mode `/model` entries live in the session store, a custom persona's
/// `model:` in the agent registry. Registry/catalog handles are replaced on
/// `/refresh` — the event loop re-installs fresh deps then.
#[derive(Clone)]
pub(crate) struct PersonaModelDeps {
    pub(crate) agent: Arc<tokio::sync::Mutex<Agent>>,
    pub(crate) session_store: Arc<tokio::sync::Mutex<SessionStore>>,
    pub(crate) registry: Arc<ProviderRegistry>,
    pub(crate) model_catalog: Arc<ModelCatalog>,
    pub(crate) custom_agents: crate::resource::agent::SharedAgentRegistry,
}

/// Resolve exactly once at admission. A retry overrides the persona for
/// this dispatch and never changes the persona's saved model binding.
async fn apply_run_model(
    deps: &PersonaModelDeps,
    persona: &crate::agent::ActivePersona,
    retry: Option<&crate::model_role::ModelShortcutSelection>,
    session_id: Option<crate::storage::SessionId>,
) -> anyhow::Result<Option<ProviderRunSelection>> {
    use crate::commands::model_switch::{
        PreparedSelection, desired_persona_model_input, resolve_model_input_with_reasoning,
    };
    let session = deps.session_store.clone().lock_owned().await;
    let catalog = Some(deps.model_catalog.as_ref());
    let (model, reasoning) = if let Some(shortcut) = retry {
        (
            crate::model_resolution::ResolvedModelSelection::from(shortcut),
            shortcut.reasoning,
        )
    } else {
        let Some(input) = desired_persona_model_input(persona, &session, &deps.custom_agents)
        else {
            return Ok(None);
        };
        let Some(target) =
            resolve_model_input_with_reasoning(&deps.registry, &session, catalog, &input)
        else {
            return Ok(None);
        };
        target
    };
    if retry.is_none() && model.matches_active(&session, &deps.registry, catalog, reasoning) {
        return Ok(None);
    }
    let selection = PreparedSelection::new(
        &deps.registry,
        &session,
        catalog,
        &model,
        reasoning,
        Default::default(),
        None,
    )?;
    let next = ProviderRunSelection::from(selection.candidate());
    commit_selection(session, deps.agent.clone(), selection, session_id, None).await?;
    Ok(Some(next))
}

pub(crate) async fn apply_persona_model(
    deps: &PersonaModelDeps,
    persona: &crate::agent::ActivePersona,
    session_id: Option<crate::storage::SessionId>,
) -> Option<ProviderRunSelection> {
    match apply_run_model(deps, persona, None, session_id).await {
        Ok(selection) => selection,
        Err(err) => {
            tracing::warn!(%err, "failed to persist persona model switch");
            None
        }
    }
}

/// Once persistence starts, the commit owns the session guard until both
/// mirrors are current. Aborting a command only detaches its waiter. The
/// provider cannot change between a successful save and installation.
pub(in crate::tui) async fn commit_selection(
    mut session: tokio::sync::OwnedMutexGuard<SessionStore>,
    agent: Arc<tokio::sync::Mutex<Agent>>,
    selection: crate::commands::model_switch::PreparedSelection,
    session_id: Option<crate::storage::SessionId>,
    notify: Option<mpsc::UnboundedSender<RuntimeEvent>>,
) -> anyhow::Result<(
    tokio::sync::OwnedMutexGuard<SessionStore>,
    crate::agent::ContextReport,
)> {
    tokio::spawn(async move {
        selection.save(session_id).await?;
        let mut agent = agent.lock().await;
        selection.install(&mut session, &mut agent);
        // The command waiter can be cancelled during the save. Publish the
        // committed state in lock order, independent of its command generation.
        if let (Some(session_id), Some(sender)) = (session_id, notify) {
            let _ = sender.send(RuntimeEvent::Run(
                crate::tui::event::RunEvent::ModelCommitted {
                    session_id,
                    selection: Box::new(ProviderRunSelection::from(&*session)),
                },
            ));
        }
        Ok((session, agent.context_report()))
    })
    .await?
}

pub struct TaskController {
    // Retries and automatic continuations of a repair must keep its limits.
    // The form's session drops its last strong reference on commit or switch.
    repair: Option<(PathBuf, std::sync::Weak<Vec<String>>)>,
    active: Option<ActiveTask>,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    max_run_duration: Option<Duration>,
    session_runtime_budget: Option<SessionRuntimeBudget>,
    /// The agent the event loop shares with every dispatch, so a run that dies
    /// without reaching its own checkpoint can still hand over its timing.
    ///
    /// A panicked run drops the context it was spawned with, and that context
    /// held the only ledger handle the completion path uses. The ledger itself
    /// lives on this agent, with the run's intervals still open, so the failure
    /// path accounts for them the same way every other terminal path does.
    timing_agent: Option<Arc<tokio::sync::Mutex<Agent>>>,
    /// When set, every agent-run dispatch first applies the run persona's
    /// model (see [`apply_persona_model`]); `None` (tests) skips the step.
    persona_model_deps: Option<PersonaModelDeps>,
}

/// Per-phase turn budget for plan-implementation runs. Phases are isolated
/// runs that may need more iterations than a typical conversation; this limit
/// is higher than the default conversation budget (375) to give phases room
/// to complete their work without hitting the ceiling.
const PLAN_PHASE_MAX_TURNS: usize = 500;

impl TaskController {
    pub fn new(sender: mpsc::UnboundedSender<RuntimeEvent>) -> Self {
        Self {
            active: None,
            repair: None,
            sender,
            max_run_duration: None,
            session_runtime_budget: None,
            timing_agent: None,
            persona_model_deps: None,
        }
    }

    /// Share the agent every dispatch runs on, so a panicked run's timing can
    /// still be checkpointed before its task row becomes terminal.
    pub(crate) fn set_timing_agent(&mut self, agent: Arc<tokio::sync::Mutex<Agent>>) {
        self.timing_agent = Some(agent);
    }

    /// Install (or refresh, after `/refresh` swaps registry/catalog) the deps
    /// used to apply a persona's model at every agent-run dispatch.
    pub(crate) fn set_persona_model_deps(&mut self, deps: PersonaModelDeps) {
        self.persona_model_deps = Some(deps);
    }

    pub(crate) fn persona_model_deps(&self) -> Option<&PersonaModelDeps> {
        self.persona_model_deps.as_ref()
    }

    pub(crate) fn set_max_run_duration(&mut self, duration: Option<Duration>) {
        self.max_run_duration = duration;
    }

    pub(crate) fn configure_session_runtime_budget(
        &mut self,
        storage: Storage,
        active_session_id: crate::tool::SharedActiveSessionId,
        max_active_duration: Option<Duration>,
        subagents: Arc<SubagentRegistry>,
    ) {
        let activity = self
            .session_runtime_budget
            .as_ref()
            .map(|runtime| runtime.activity.clone())
            .unwrap_or_else(|| RunSession::new(storage.clone(), subagents.clone()));
        self.session_runtime_budget = Some(SessionRuntimeBudget {
            activity,
            storage,
            active_session_id,
            max_active_duration,
            timing_policy: session_timing_policy(),
            subagents,
        });
    }

    /// Bind the task adapter to its engine runtime's persistent activity owner.
    pub(crate) fn set_run_session(&mut self, session: RunSession) {
        if let Some(runtime) = &mut self.session_runtime_budget {
            runtime.activity = session;
        }
    }

    /// Pin the clock the session active-time budget consumes.
    #[cfg(test)]
    pub(crate) fn set_session_time_policy(&mut self, policy: crate::timing::TimingPolicy) {
        if let Some(runtime) = self.session_runtime_budget.as_mut() {
            runtime.timing_policy = policy;
        }
    }

    /// The clock the session active-time budget consumes right now.
    fn session_time_policy(&self) -> crate::timing::TimingPolicy {
        self.session_runtime_budget
            .as_ref()
            .map_or_else(session_timing_policy, |runtime| runtime.timing_policy)
    }

    pub(crate) fn set_max_session_active_duration(&mut self, duration: Option<Duration>) {
        if let Some(runtime) = self.session_runtime_budget.as_mut() {
            runtime.max_active_duration = duration;
        }
    }

    /// Reconcile the durable union activity segment after runtime/subagent
    /// events. Its result drives the header timer and peer busy heartbeat.
    pub(crate) async fn reconcile_session_activity(
        &self,
    ) -> anyhow::Result<Option<SessionActivity>> {
        let Some(runtime) = &self.session_runtime_budget else {
            return Ok(None);
        };
        runtime.activity.reconcile().await.map(Some)
    }

    pub(crate) async fn session_activity_is_active(&self) -> bool {
        let Some(runtime) = &self.session_runtime_budget else {
            return false;
        };
        runtime.subagents.has_running() || runtime.activity.is_active().await
    }

    pub(crate) fn session_active_budget_exhausted(&self, active_run_ms: u64) -> bool {
        let Some(runtime) = &self.session_runtime_budget else {
            return false;
        };
        RunLimits::new(None, runtime.max_active_duration)
            .with_policy(self.session_time_policy())
            .session_wall_exhaustion(active_run_ms)
            .is_some()
    }

    pub fn runtime_sender(&self) -> mpsc::UnboundedSender<RuntimeEvent> {
        self.sender.clone()
    }

    /// Shared spawn machinery for every agent run: reject if a task is already
    /// active, wire the cancellation token and queued-message channel (pre-seeding
    /// `queued_messages`), spawn the run future, and translate its result into the
    /// `AgentFinished` runtime event. `run` builds the per-variant future from the
    /// cancellation token and the queue receiver.
    fn spawn_agent_task<F, Fut>(
        &mut self,
        agent_persona: crate::agent::ActivePersona,
        retry_model: Option<Box<crate::model_role::ModelShortcutSelection>>,
        queued_messages: Vec<QueuedUserMessage>,
        task_run_intent: TaskRunIntent,
        completion: Option<CompletionRunContext>,
        run: F,
    ) -> Result<(), UiError>
    where
        F: FnOnce(
                RunCancellation,
                mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
                Option<crate::goal::GoalRunLease>,
            ) -> Fut
            + Send
            + 'static,
        Fut: std::future::Future<Output = anyhow::Result<AgentRunResult>> + Send + 'static,
    {
        if self.active.is_some() {
            return Err(UiError::new(
                "Task already running",
                "Wait for the current task to finish before starting another one.",
            ));
        }

        let cancellation = RunCancellation::split();
        let (queue_sender, queue_receiver) = mpsc::unbounded_channel();
        for message in queued_messages {
            queue_sender
                .send(QueuedUserMessageCommand::Send(message))
                .map_err(|_err| {
                    UiError::new(
                        "Cannot queue message",
                        "The agent stopped accepting queued messages.",
                    )
                })?;
        }
        let active_task_run_id = Arc::new(tokio::sync::Mutex::new(None));
        let job = agent_run::AgentRunJob {
            sender: self.sender.clone(),
            max_run_duration: self.max_run_duration,
            budget: self.session_runtime_budget.clone(),
            persona_model_deps: self.persona_model_deps.clone(),
            persona: agent_persona.clone(),
            retry_model,
            intent: task_run_intent,
            completion,
            task_run_id: active_task_run_id.clone(),
            cancellation: cancellation.clone(),
            queue: queue_receiver,
            run,
        };
        let _ = self.sender.send(RuntimeEvent::Run(RunEvent::Started));
        let handle = match self
            .repair
            .as_ref()
            .and_then(|(root, files)| files.upgrade().map(|paths| (root.clone(), paths)))
        {
            Some((root, paths)) => tokio::spawn(async move {
                crate::tool::repair_scope::within(&root, &paths, Box::pin(job.run_to_end())).await
            }),
            None => tokio::spawn(job.run_to_end()),
        };

        self.active = Some(ActiveTask {
            started_at: Instant::now(),
            kind: TaskKind::AgentRun,
            handle,
            cancellation: Some(cancellation),
            queued_messages: Some(queue_sender),
            agent_persona: Some(agent_persona),
            task_run_id: Some(active_task_run_id),
        });
        Ok(())
    }

    fn spawn_execution(&mut self, execution: TuiExecution) -> Result<(), UiError> {
        let TuiExecution {
            retry_model,
            agent,
            sink,
            persona,
            queued_messages,
            intent,
            request,
            context_update,
        } = execution;
        let completion = CompletionRunContext {
            verification_start: 0,
            agent: agent.clone(),
            sink: sink.clone(),
        };
        self.spawn_agent_task(
            persona,
            retry_model,
            queued_messages,
            intent,
            Some(completion),
            move |cancellation, mut queue, goal| async move {
                let mut agent = agent.lock().await;
                request
                    .with_admitted_goal(goal)
                    .execute(
                        &mut agent,
                        ExecutionContext::new(cancellation, sink)
                            .with_queue(&mut queue)
                            .with_context_update(context_update),
                    )
                    .await
            },
        )
    }

    pub(in crate::tui) fn set_repair_scope(
        &mut self,
        root: &std::path::Path,
        files: Option<&Arc<Vec<String>>>,
    ) {
        self.repair = files.map(|paths| (root.to_path_buf(), Arc::downgrade(paths)));
    }

    pub fn start_agent_run(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        input: UserInput,
        sink: SharedSink,
        persona: crate::agent::ActivePersona,
    ) -> Result<(), UiError> {
        self.start_agent_run_inner(agent, input, sink, persona, Vec::new())
    }

    pub fn start_focused_coding_run(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        prompt: String,
        completion_contract: crate::agent::TaskCompletionContract,
        sink: SharedSink,
    ) -> Result<(), UiError> {
        let task_goal = prompt.clone();
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona: crate::agent::ActivePersona::Builtin(AgentMode::Coding),
            queued_messages: Vec::new(),
            intent: TaskRunIntent::Start(task_goal),
            request: ExecutionRequest::new(ExecutionInput::FocusedCoding {
                prompt,
                contract: completion_contract,
            }),
        })
    }

    pub fn start_verification_run(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        workflow: crate::verification::VerificationWorkflow,
        sink: SharedSink,
    ) -> Result<(), UiError> {
        let task_goal = workflow.prompt.clone();
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona: crate::agent::ActivePersona::Builtin(AgentMode::Coding),
            queued_messages: Vec::new(),
            intent: TaskRunIntent::Start(task_goal),
            request: ExecutionRequest::new(ExecutionInput::Verification(workflow)),
        })
    }

    /// Continue the latest human turn from the existing context without
    /// replaying its prompt.
    pub fn start_agent_retry(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        sink: SharedSink,
        persona: crate::agent::ActivePersona,
        retry_model: Option<Box<crate::model_role::ModelShortcutSelection>>,
    ) -> Result<(), UiError> {
        let request = ExecutionRequest::new(ExecutionInput::Retry).with_persona(persona.clone());
        self.spawn_execution(TuiExecution {
            retry_model,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona,
            queued_messages: Vec::new(),
            intent: TaskRunIntent::RetryLatest,
            request,
        })
    }

    pub fn start_agent_run_with_queued(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        input: UserInput,
        sink: SharedSink,
        persona: crate::agent::ActivePersona,
        queued_messages: Vec<QueuedUserMessage>,
    ) -> Result<(), UiError> {
        self.start_agent_run_inner(agent, input, sink, persona, queued_messages)
    }

    /// Continue the current conversation under a newly selected persona after
    /// a completed planning transition. No new user turn is appended:
    /// `set_persona` swaps the registry and injects the
    /// transition system message, then the model generates from the existing
    /// context so it builds the plan on the canvas instead of re-grounding.
    pub fn start_persona_switch_continuation(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        sink: SharedSink,
        persona: crate::agent::ActivePersona,
    ) -> Result<(), UiError> {
        let request = ExecutionRequest::new(ExecutionInput::Continue).with_persona(persona.clone());
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona,
            queued_messages: Vec::new(),
            intent: TaskRunIntent::RetryLatest,
            request,
        })
    }

    fn start_agent_run_inner(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        input: UserInput,
        sink: SharedSink,
        persona: crate::agent::ActivePersona,
        queued_messages: Vec<QueuedUserMessage>,
    ) -> Result<(), UiError> {
        let task_goal = if input.text.trim().is_empty() {
            "Image-based user request".to_string()
        } else {
            input.text.clone()
        };
        let intent = if TaskPromptKind::classify(&input.text).is_continuation() {
            TaskRunIntent::ContinueLatestOrStart(task_goal)
        } else {
            TaskRunIntent::Start(task_goal)
        };
        let request =
            ExecutionRequest::new(ExecutionInput::Prompt(input)).with_persona(persona.clone());
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona,
            queued_messages,
            intent,
            request,
        })
    }

    /// Start an "implement plan" run: pre-seeds the agent with the plan's
    /// todo list when the plan has tasks, resets the conversation to focus on
    /// execution, and ships the plan markdown as the only user message before
    /// dispatching the run loop.
    #[cfg(test)]
    pub fn start_implement_plan(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        plan: PlanDoc,
        sink: SharedSink,
        phase: Option<usize>,
    ) -> Result<(), UiError> {
        self.start_implement_plan_with_context(
            agent,
            plan,
            sink,
            phase,
            crate::agent::PlanContextMode::Clean,
        )
    }

    pub fn start_implement_plan_with_context(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        plan: PlanDoc,
        sink: SharedSink,
        phase: Option<usize>,
        context_mode: crate::agent::PlanContextMode,
    ) -> Result<(), UiError> {
        let task_goal = if plan.title.trim().is_empty() {
            "Implement plan".to_string()
        } else if let Some(phase) = phase {
            format!("Implement plan: {} (phase {})", plan.title, phase + 1)
        } else {
            format!("Implement plan: {}", plan.title)
        };
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona: crate::agent::ActivePersona::Builtin(AgentMode::Coding),
            queued_messages: Vec::new(),
            intent: TaskRunIntent::Start(task_goal),
            // Plan phases retain the TUI's larger turn allowance.
            request: ExecutionRequest::new(ExecutionInput::Plan {
                plan: Box::new(plan),
                phase,
                context: context_mode,
            })
            .with_max_turns(PLAN_PHASE_MAX_TURNS),
        })
    }

    /// Start a run that gives each open task of `plan` to an agent of its own.
    pub fn start_parallel_plan(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        plan: PlanDoc,
        store: crate::plan::SharedPlanStore,
        sink: SharedSink,
    ) -> Result<(), UiError> {
        let title = plan.title.trim();
        let task_goal = if title.is_empty() {
            "Implement plan in parallel".to_string()
        } else {
            format!("Implement plan in parallel: {title}")
        };
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona: crate::agent::ActivePersona::Builtin(AgentMode::Coding),
            queued_messages: Vec::new(),
            intent: TaskRunIntent::Start(task_goal),
            request: ExecutionRequest::new(ExecutionInput::ParallelPlan {
                plan: Box::new(plan),
                store,
            }),
        })
    }

    /// Begin a "review pending changes" run. Mirrors plan implementation: seeds
    /// the agent with the diff for `scope` and
    /// a review instruction, then dispatches the run loop. The agent stays in
    /// `Review` mode with read-only tools. When the scope has no changes the
    /// run loop is skipped.
    pub(in crate::tui) async fn start_review(
        &mut self,
        app: &mut crate::tui::app::AppState,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        scope: crate::agent::ReviewScope,
        sink: SharedSink,
        preflight: ReviewCanvasPreflightDeps<'_>,
    ) -> Result<bool, UiError> {
        self.start_review_workflow(app, agent, scope, sink, preflight, ReviewWorkflow::General)
            .await
    }

    /// Begin the curated `/security-review` workflow in the same enforced
    /// read-only review persona.
    pub(in crate::tui) async fn start_security_review(
        &mut self,
        app: &mut crate::tui::app::AppState,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        scope: crate::agent::ReviewScope,
        sink: SharedSink,
        preflight: ReviewCanvasPreflightDeps<'_>,
    ) -> Result<bool, UiError> {
        self.start_review_workflow(app, agent, scope, sink, preflight, ReviewWorkflow::Security)
            .await
    }

    async fn start_review_workflow(
        &mut self,
        app: &mut crate::tui::app::AppState,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        scope: crate::agent::ReviewScope,
        sink: SharedSink,
        preflight: ReviewCanvasPreflightDeps<'_>,
        workflow: ReviewWorkflow,
    ) -> Result<bool, UiError> {
        if self.active.is_some() {
            return Err(UiError::new(
                "Task already running",
                "Wait for the current task to finish before starting another one.",
            ));
        }

        let mut guard = agent.lock().await;
        if guard.workspace_trust() == crate::workspace_trust::WorkspaceTrust::Restricted {
            return Err(UiError::new(
                "Review unavailable",
                "Git-based review may execute repository-configured filters. Trust the workspace and restart Bonsai to enable it.",
            ));
        }
        let has_changes = match workflow {
            ReviewWorkflow::General => guard.review_pending_changes(scope).await,
            ReviewWorkflow::Security => guard.security_review_pending_changes(scope).await,
        };
        sink.context_updated(guard.context_report());
        drop(guard);
        if !has_changes {
            return Ok(false);
        }

        protect_canvas_before_review(app, preflight)
            .await
            .map_err(|err| UiError::new("Review setup failed", format!("{err:#}")))?;

        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Quiet,
            agent,
            sink,
            persona: crate::agent::ActivePersona::Builtin(AgentMode::Review),
            queued_messages: Vec::new(),
            intent: TaskRunIntent::Start(match workflow {
                ReviewWorkflow::General => "Review pending changes".to_string(),
                ReviewWorkflow::Security => "Security-review pending changes".to_string(),
            }),
            request: ExecutionRequest::new(ExecutionInput::Continue),
        })?;
        Ok(true)
    }

    pub fn start_agent_resume(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        sink: SharedSink,
        mode: AgentMode,
    ) -> Result<(), UiError> {
        let persona = crate::agent::ActivePersona::Builtin(mode);
        let request = ExecutionRequest::new(ExecutionInput::Continue).with_persona(persona.clone());
        self.spawn_execution(TuiExecution {
            retry_model: None,
            context_update: ContextUpdate::Emit,
            agent,
            sink,
            persona,
            queued_messages: Vec::new(),
            intent: TaskRunIntent::ContinueActive,
            request,
        })
    }

    pub fn start_command(
        &mut self,
        input: String,
        generation: u64,
        deps: CommandTaskDeps,
    ) -> Result<(), UiError> {
        let job = command_task::CommandJob {
            input,
            generation,
            deps,
            runtime: self.session_runtime_budget.clone(),
        };
        self.spawn_command(job.run(self.sender.clone()))
    }

    /// Run a `!` command from the composer. It has no task row, completion
    /// report or goal: those describe model work.
    pub(in crate::tui) fn start_shell_command(
        &mut self,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        command: String,
        sink: SharedSink,
        persona: crate::agent::ActivePersona,
    ) -> Result<(), UiError> {
        if self.active.is_some() {
            return Err(UiError::new(
                "Task already running",
                "Wait for the current task to finish before starting another one.",
            ));
        }
        let cancellation = RunCancellation::split();
        let token = cancellation.foreground_token();
        let sender = self.sender.clone();
        let handle = tokio::spawn(async move {
            let mut agent = agent.lock().await;
            // Re-applying a custom persona would announce a switch.
            if agent.active_persona() != &persona {
                agent.set_persona(persona);
            }
            let result = agent.run_user_command(&command, token, sink).await;
            drop(agent);
            let result = result
                .map(|_| ())
                .map_err(|err| UiError::new("Command did not run", format!("{err:#}")));
            if let Err(err) = sender.send(RuntimeEvent::Run(RunEvent::ShellFinished(result))) {
                tracing::warn!(%err, "failed to deliver shell-finished event");
            }
        });
        self.active = Some(ActiveTask {
            started_at: Instant::now(),
            kind: TaskKind::Shell,
            handle,
            cancellation: Some(cancellation),
            queued_messages: None,
            agent_persona: None,
            task_run_id: None,
        });
        Ok(())
    }

    fn spawn_command(
        &mut self,
        work: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<(), UiError> {
        if self.active.is_some() {
            return Err(UiError::new(
                "Task already running",
                "Wait for the current task to finish before starting another one.",
            ));
        }
        let handle = tokio::spawn(work);

        self.active = Some(ActiveTask {
            started_at: Instant::now(),
            kind: TaskKind::Command,
            handle,
            cancellation: None,
            queued_messages: None,
            agent_persona: None,
            task_run_id: None,
        });
        Ok(())
    }

    pub fn queue_agent_message(&self, message: QueuedUserMessage) -> Result<(), UiError> {
        let Some(active) = &self.active else {
            return Err(UiError::new(
                "No active agent run",
                "The agent finished before the message could be queued.",
            ));
        };
        if !matches!(active.kind, TaskKind::AgentRun) {
            return Err(UiError::new(
                "Cannot queue message",
                "Messages can only be queued while the agent is running.",
            ));
        }
        let Some(sender) = &active.queued_messages else {
            return Err(UiError::new(
                "Cannot queue message",
                "The active task is not accepting queued messages.",
            ));
        };
        sender
            .send(QueuedUserMessageCommand::Send(message))
            .map_err(|err| {
                let text = match err.0 {
                    QueuedUserMessageCommand::Send(message) => message.display_text,
                    QueuedUserMessageCommand::Cancel(id) => format!("cancel queued message {id}"),
                };
                UiError::new(
                    "Cannot queue message",
                    format!("The agent stopped accepting queued messages: {text}"),
                )
            })
    }

    pub fn cancel_agent_message(&self, id: u64) -> Result<(), UiError> {
        let Some(active) = &self.active else {
            return Ok(());
        };
        if !matches!(active.kind, TaskKind::AgentRun) {
            return Ok(());
        }
        let Some(sender) = &active.queued_messages else {
            return Ok(());
        };
        sender
            .send(QueuedUserMessageCommand::Cancel(id))
            .map_err(|_err| {
                UiError::new(
                    "Cannot cancel queued message",
                    "The agent stopped accepting queued message updates.",
                )
            })
    }

    pub fn cancel_agent_messages(&self, ids: &[u64]) -> Result<(), UiError> {
        for id in ids {
            self.cancel_agent_message(*id)?;
        }
        Ok(())
    }

    pub fn active_agent_persona(&self) -> Option<&crate::agent::ActivePersona> {
        self.active
            .as_ref()
            .and_then(|active| active.agent_persona.as_ref())
    }

    pub fn active_agent_mode(&self) -> Option<AgentMode> {
        self.active_agent_persona()
            .and_then(crate::agent::ActivePersona::builtin)
    }

    pub fn cancel(&self) {
        if let Some(active) = &self.active
            && let Some(cancellation) = &active.cancellation
        {
            cancellation.cancel_all();
        }
    }

    pub fn interrupt_foreground(&self) {
        if let Some(active) = &self.active
            && let Some(cancellation) = &active.cancellation
        {
            cancellation.interrupt_foreground();
        }
    }

    pub fn abort(&mut self) {
        if let Some(active) = self.active.take() {
            if let Some(cancellation) = &active.cancellation {
                cancellation.cancel_all();
            }
            active.handle.abort();
        }
    }

    pub async fn poll_finished(&mut self) -> Option<TaskKind> {
        let finished = self
            .active
            .as_ref()
            .is_some_and(|active| active.handle.is_finished());
        if !finished {
            return None;
        }

        let active = self.active.take()?;
        if let Err(err) = active.handle.await {
            if matches!(active.kind, TaskKind::AgentRun)
                && let Some(runtime) = &self.session_runtime_budget
                && let Some(task_run_id) = active.task_run_id
                && let Some(task_run_id) = *task_run_id.lock().await
            {
                let reason = TaskTerminalReason::new(
                    TaskTerminalReasonCode::ExecutionFailure,
                    &format!("Agent task panicked: {err}"),
                );
                // A panicked run never reaches its own checkpoint, and the
                // context it was spawned with died with it, so account for what
                // it recorded from the handle the event loop shares. The task
                // row must not go terminal with the run's intervals unrecorded:
                // a crash is exactly when the breakdown is worth having.
                persist_timing_from_agent_bounded(
                    self.session_runtime_budget.as_ref(),
                    self.timing_agent.as_ref(),
                    Some(task_run_id),
                )
                .await;
                if let Err(persist_err) = runtime
                    .activity
                    .settle(
                        task_run_id,
                        TaskConclusion {
                            outcome: TaskOutcome::Failed,
                            reason: Some(reason),
                        },
                    )
                    .await
                {
                    tracing::warn!(
                        error = %format!("{persist_err:#}"),
                        "failed to persist panicked task outcome"
                    );
                }
            }
            if let Err(send_err) = self.sender.send(RuntimeEvent::TaskPanicked(UiError::new(
                "Task panicked",
                format!("task panicked: {}", err),
            ))) {
                tracing::warn!(%send_err, "failed to deliver task-panicked event");
            }
        }
        Some(active.kind)
    }

    /// True while a spawned task is still running. Used by logging to record
    /// whether the app exited with a save mid-flight.
    pub fn is_busy(&self) -> bool {
        self.active.is_some()
    }

    /// A run identity is live only while its foreground handle is still running.
    /// An unavailable identity must not be mistaken for a finished run.
    pub(crate) fn live_task_runtime(&self) -> LiveTaskRuntime {
        let Some(active) = self.active.as_ref() else {
            return LiveTaskRuntime::Inactive;
        };
        if active.handle.is_finished() {
            return LiveTaskRuntime::Inactive;
        }
        let Some(task_run_id) = active.task_run_id.as_ref() else {
            return LiveTaskRuntime::Inactive;
        };
        let Ok(id) = task_run_id.try_lock() else {
            return LiveTaskRuntime::PendingIdentity;
        };
        match *id {
            Some(id) => LiveTaskRuntime::Running(id, active.started_at.elapsed()),
            None => LiveTaskRuntime::PendingIdentity,
        }
    }
}

async fn begin_task_run(
    runtime: Option<&SessionRuntimeBudget>,
    session_id: Option<SessionId>,
    intent: TaskRunIntent,
) -> anyhow::Result<Option<TaskRunId>> {
    let (Some(runtime), Some(session_id)) = (runtime, session_id) else {
        return Ok(None);
    };
    runtime.activity.start_task(session_id, intent).await
}

async fn attach_task_episode(
    runtime: Option<&SessionRuntimeBudget>,
    task_run_id: Option<TaskRunId>,
    completion: Option<&CompletionRunContext>,
) -> anyhow::Result<()> {
    let (Some(runtime), Some(task_run_id), Some(completion)) = (runtime, task_run_id, completion)
    else {
        return Ok(());
    };
    let episode_seq = completion.agent.lock().await.active_episode_seq();
    if let Some(episode_seq) = episode_seq {
        runtime
            .storage
            .attach_task_run_episode(task_run_id, episode_seq)
            .await?;
    }
    Ok(())
}

/// Persist the run's typed timing before its task row becomes terminal.
///
/// The agent owns the ledger and the task controller owns storage, so this is
/// the one place in the TUI where both are in scope. A write failure is logged,
/// never fatal: the task outcome is the primary evidence and the runtime
/// breakdown is diagnostic.
async fn persist_task_timing(
    runtime: Option<&SessionRuntimeBudget>,
    completion: Option<&CompletionRunContext>,
    task_run_id: Option<TaskRunId>,
) {
    persist_timing_from_agent(
        runtime,
        completion.map(|context| &context.agent),
        task_run_id,
    )
    .await;
}

/// Checkpoint whatever the run recorded, closing the intervals it left open.
///
/// Split from [`persist_task_timing`] because a panicked run has no completion
/// context left to read: the agent the event loop shares is then the only handle
/// on the ledger, and the intervals the dead run opened are still open on it.
async fn persist_timing_from_agent(
    runtime: Option<&SessionRuntimeBudget>,
    agent: Option<&Arc<tokio::sync::Mutex<Agent>>>,
    task_run_id: Option<TaskRunId>,
) {
    let (Some(runtime), Some(agent), Some(task_run_id)) = (runtime, agent, task_run_id) else {
        return;
    };
    let checkpoint = agent.lock().await.take_timing_checkpoint();
    persist_timing_checkpoint(runtime, task_run_id, &checkpoint).await;
}

/// How long the crash path will wait for the shared agent before giving up.
///
/// Long enough to lose only to a genuinely stuck holder, short enough that a
/// crash cannot freeze the UI event loop it runs on.
const PANIC_CHECKPOINT_LOCK_BUDGET: Duration = Duration::from_millis(250);

/// The same write as [`persist_timing_from_agent`], bounded for the crash path.
///
/// This one runs on the UI event loop, in `poll_finished`, where parking behind
/// another holder of the shared agent would stall the TUI. It takes the lock if
/// it is free, waits a bounded moment if it is not, and otherwise records that
/// the breakdown was lost rather than waiting on a lock it does not need.
async fn persist_timing_from_agent_bounded(
    runtime: Option<&SessionRuntimeBudget>,
    agent: Option<&Arc<tokio::sync::Mutex<Agent>>>,
    task_run_id: Option<TaskRunId>,
) {
    let (Some(runtime), Some(agent), Some(task_run_id)) = (runtime, agent, task_run_id) else {
        return;
    };
    let guard = match agent.try_lock() {
        Ok(guard) => guard,
        Err(_) => match tokio::time::timeout(PANIC_CHECKPOINT_LOCK_BUDGET, agent.lock()).await {
            Ok(guard) => guard,
            Err(_) => {
                tracing::warn!(
                    task_run_id = %task_run_id,
                    "shared agent stayed locked; the crashed run's timing could not be checkpointed"
                );
                return;
            }
        },
    };
    let checkpoint = guard.take_timing_checkpoint();
    drop(guard);
    persist_timing_checkpoint(runtime, task_run_id, &checkpoint).await;
}

/// Write one run's timing increments, closing nothing: the checkpoint produced
/// them already. A write failure is logged, never fatal.
async fn persist_timing_checkpoint(
    runtime: &SessionRuntimeBudget,
    task_run_id: TaskRunId,
    checkpoint: &crate::timing::TimingCheckpoint,
) {
    runtime.activity.checkpoint(task_run_id, checkpoint).await;
}

async fn finish_task_run(
    runtime: Option<&SessionRuntimeBudget>,
    task_run_id: Option<TaskRunId>,
    completion: Option<&CompletionRunContext>,
    outcome: TaskOutcome,
    reason: Option<TaskTerminalReason>,
) -> anyhow::Result<()> {
    let (Some(runtime), Some(task_run_id)) = (runtime, task_run_id) else {
        return Ok(());
    };
    let (checkpoint, checks) = match completion {
        Some(context) => {
            let session_id = (*runtime.active_session_id.lock().await)
                .ok_or_else(|| anyhow::anyhow!("No active session for task completion"))?;
            let agent = context.agent.lock().await;
            anyhow::ensure!(
                agent.parent_session_id().is_none_or(|id| id == session_id),
                "Session changed before task completion"
            );
            let checks = agent
                .verification_checkpoint_needed(context.verification_start)
                .then(|| (session_id, agent.verification_runs().to_vec()));
            (Some(agent.take_timing_checkpoint()), checks)
        }
        None => (None, None),
    };
    runtime
        .activity
        .complete_with_checks(
            task_run_id,
            checkpoint,
            TaskConclusion { outcome, reason },
            checks,
        )
        .await?;
    Ok(())
}

async fn block_goal_after_failure(
    completion: Option<&CompletionRunContext>,
    goal: Option<&crate::goal::GoalRunLease>,
    reason: &str,
) {
    let (Some(context), Some(goal)) = (completion, goal) else {
        return;
    };
    let service = context.agent.lock().await.goal.clone();
    if let Err(error) = service
        .transition_for_run(goal, crate::goal::GoalState::Blocked, Some(reason))
        .await
    {
        tracing::warn!(%error, "failed to persist goal failure state");
    }
}

async fn finish_task_after_persistence_failure(
    runtime: Option<&SessionRuntimeBudget>,
    task_run_id: Option<TaskRunId>,
    completion: Option<&CompletionRunContext>,
) {
    let reason = TaskTerminalReason::new(
        TaskTerminalReasonCode::ExecutionFailure,
        &UiError::session_save_reason(),
    );
    if let Err(err) = finish_task_run(
        runtime,
        task_run_id,
        completion,
        TaskOutcome::Failed,
        Some(reason),
    )
    .await
    {
        tracing::warn!(error = %format!("{err:#}"), "failed to persist task outcome after persistence error");
    }
}

fn apply_completion_report_status(
    outcome: &mut crate::tui::event::AgentRunOutcome,
    status: CompletionStatus,
) {
    use crate::tui::event::AgentRunOutcome;
    if status == CompletionStatus::Failed
        && (matches!(outcome, AgentRunOutcome::Completed)
            || matches!(outcome, AgentRunOutcome::Incomplete(failure)
                if failure.outcome == crate::agent::CompletionFailureOutcome::Unverified))
    {
        *outcome = AgentRunOutcome::Failed;
    }
}

async fn finish_task_for_outcome(
    runtime: Option<&SessionRuntimeBudget>,
    task_run_id: Option<TaskRunId>,
    completion: Option<&CompletionRunContext>,
    outcome: &crate::tui::event::AgentRunOutcome,
    report: Option<&CompletionReport>,
) -> anyhow::Result<()> {
    match tui_task_conclusion(outcome, report) {
        Some(terminal) => {
            finish_task_run(
                runtime,
                task_run_id,
                completion,
                terminal.outcome,
                terminal.reason,
            )
            .await
        }
        None => {
            persist_task_timing(runtime, completion, task_run_id).await;
            Ok(())
        }
    }
}

fn tui_task_conclusion(
    outcome: &crate::tui::event::AgentRunOutcome,
    report: Option<&CompletionReport>,
) -> Option<TaskConclusion> {
    use crate::tui::event::AgentRunOutcome;
    let (outcome, reason) = match outcome {
        AgentRunOutcome::Completed => (TaskOutcome::Succeeded, None),
        AgentRunOutcome::Incomplete(failure) => return Some(incomplete_task_conclusion(failure)),
        AgentRunOutcome::Failed => {
            return Some(TaskConclusion::failed(
                report
                    .and_then(|report| report.verification.as_ref())
                    .map(|verification| verification.status),
                &report
                    .map(|report| report.caveats.join(" "))
                    .unwrap_or_else(|| "The agent run ended with unresolved failures.".to_string()),
            ));
        }
        AgentRunOutcome::Interrupted => (
            TaskOutcome::Cancelled,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::UserCancelled,
                "The user interrupted the active task.",
            )),
        ),
        AgentRunOutcome::BudgetExhausted(exhaustion) => (
            TaskOutcome::Blocked,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::BudgetExhausted,
                &exhaustion.to_string(),
            )),
        ),
        AgentRunOutcome::Waiting(_) => return None,
    };
    Some(TaskConclusion { outcome, reason })
}

fn incomplete_task_conclusion(failure: &crate::agent::CompletionGuardFailure) -> TaskConclusion {
    let (outcome, code) = match failure.outcome {
        crate::agent::CompletionFailureOutcome::Unverified => (
            TaskOutcome::Blocked,
            TaskTerminalReasonCode::VerificationFailure,
        ),
        crate::agent::CompletionFailureOutcome::Blocked => (
            TaskOutcome::Blocked,
            if failure.gaps.iter().any(|gap| {
                matches!(
                    gap,
                    crate::agent::CompletionGap::VerificationMissing
                        | crate::agent::CompletionGap::VerificationStale
                        | crate::agent::CompletionGap::VerificationBlocked(_)
                )
            }) {
                TaskTerminalReasonCode::VerificationFailure
            } else {
                TaskTerminalReasonCode::ExecutionFailure
            },
        ),
        crate::agent::CompletionFailureOutcome::Failed => (
            TaskOutcome::Failed,
            TaskTerminalReasonCode::ExecutionFailure,
        ),
        crate::agent::CompletionFailureOutcome::Cancelled => (
            TaskOutcome::Cancelled,
            TaskTerminalReasonCode::UserCancelled,
        ),
    };
    TaskConclusion {
        outcome,
        reason: Some(TaskTerminalReason::new(code, failure.compact_detail())),
    }
}

async fn capture_completion_baseline(
    context: &CompletionRunContext,
    runtime: Option<&SessionRuntimeBudget>,
    session_id: Option<SessionId>,
) -> CompletionEvidenceBaseline {
    let (usage, verification_runs, self_review_runs) = {
        let agent = context.agent.lock().await;
        (
            crate::agent::UsageBaseline::capture(&agent),
            agent.verification_report_baseline(),
            agent.self_review_runs().len(),
        )
    };
    let authorization_decision_id = match (runtime, session_id) {
        (Some(runtime), Some(session_id)) => {
            match runtime
                .storage
                .recent_authorization_decisions(session_id, 1)
                .await
            {
                Ok(records) => Some(records.first().map_or(0, |record| record.id)),
                Err(err) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %format!("{err:#}"),
                        "failed to capture TUI authorization evidence baseline"
                    );
                    None
                }
            }
        }
        _ => None,
    };
    CompletionEvidenceBaseline {
        usage,
        verification_runs,
        self_review_runs,
        authorization_decision_id,
    }
}

async fn build_completion_report(
    context: &CompletionRunContext,
    baseline: CompletionEvidenceBaseline,
    outcome: &mut crate::tui::event::AgentRunOutcome,
    runtime: Option<&SessionRuntimeBudget>,
    session_id: Option<SessionId>,
    active_run_ms: u64,
) -> Option<CompletionReport> {
    use crate::tui::event::AgentRunOutcome;
    if matches!(outcome, AgentRunOutcome::Waiting(_)) {
        return None;
    }
    let (completion_guard, verification, review, usage, session_budget) = {
        let mut agent = context.agent.lock().await;
        agent
            .revalidate_verification_for_delivery(baseline.verification_runs)
            .await;
        if matches!(outcome, AgentRunOutcome::Completed)
            && let Some(failure) = agent.unconfirmed_requested_verification()
        {
            *outcome = AgentRunOutcome::Incomplete(failure);
        }
        (
            agent.completion_guard_trace(),
            run_local_last(agent.verification_runs(), baseline.verification_runs),
            run_local_last(agent.self_review_runs(), baseline.self_review_runs),
            agent.usage_totals(),
            agent
                .session_budget_usage()
                .with_session_wall_ms(active_run_ms),
        )
    };
    let (base_status, budget_exhaustion) = match outcome {
        AgentRunOutcome::Completed => (CompletionStatus::Completed, None),
        AgentRunOutcome::Incomplete(failure) => (
            match failure.outcome {
                crate::agent::CompletionFailureOutcome::Unverified => CompletionStatus::Unverified,
                crate::agent::CompletionFailureOutcome::Blocked => CompletionStatus::Blocked,
                crate::agent::CompletionFailureOutcome::Failed => CompletionStatus::Failed,
                crate::agent::CompletionFailureOutcome::Cancelled => CompletionStatus::Interrupted,
            },
            None,
        ),
        AgentRunOutcome::Failed => (CompletionStatus::Failed, None),
        AgentRunOutcome::Interrupted => (CompletionStatus::Interrupted, None),
        AgentRunOutcome::BudgetExhausted(reason) => {
            (CompletionStatus::BudgetExhausted, Some(*reason))
        }
        AgentRunOutcome::Waiting(_) => return None,
    };
    let authorization_decisions = match (runtime, session_id, baseline.authorization_decision_id) {
        (Some(runtime), Some(session_id), Some(baseline_id)) => {
            match runtime
                .storage
                .recent_authorization_decisions(session_id, 500)
                .await
            {
                Ok(records) => records
                    .into_iter()
                    .filter(|record| record.id > baseline_id)
                    .collect(),
                Err(err) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %format!("{err:#}"),
                        "failed to load TUI authorization completion evidence"
                    );
                    Vec::new()
                }
            }
        }
        _ => Vec::new(),
    };
    let evidence = context.sink.completion_evidence().unwrap_or_default();
    let status = classify_completion_status(base_status, &evidence, verification.as_ref());
    Some(CompletionReport::from_evidence(
        status,
        evidence,
        CompletionSessionEvidence {
            completion_guard,
            verification,
            review,
            authorization_decisions: &authorization_decisions,
            usage,
            session_budget,
            budget_exhaustion,
        },
    ))
}

fn run_local_last<T: Clone>(records: &[T], baseline: usize) -> Option<T> {
    records.get(baseline..)?.last().cloned()
}

async fn begin_session_timing(
    runtime: Option<&SessionRuntimeBudget>,
    max_run_duration: Option<Duration>,
    cancellation: RunCancellation,
) -> anyhow::Result<Option<SessionTiming>> {
    let Some(runtime) = runtime else {
        return Ok(None);
    };
    let session_id = *runtime.active_session_id.lock().await;
    let Some(session_id) = session_id else {
        anyhow::bail!("No active session is available for run timing");
    };
    runtime
        .activity
        .begin(RunRequest {
            session_id,
            limits: RunLimits::new(max_run_duration, runtime.max_active_duration)
                .with_policy(runtime.timing_policy),
            cancellation,
            keep_alive: None,
        })
        .await
        .map(Some)
}

async fn finish_session_timing(lease: Option<&mut RunLease>) -> anyhow::Result<u64> {
    match lease {
        Some(lease) => Ok(lease.finish_main().await?.active_run_ms),
        None => Ok(0),
    }
}

pub(in crate::tui) fn memory_command_modal(
    input: &str,
    memory: &crate::memory::MemoryService,
) -> Option<ModalKind> {
    let request = parse_memory_command(input).ok()?;
    let rows = memory.store().entries();
    match request {
        MemoryCommandRequest::List => Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::MemoryManager { rows, cursor: 0 },
        )),
        MemoryCommandRequest::View { name } => {
            let cursor = memory
                .store()
                .get(&name)
                .and_then(|entry| {
                    rows.iter()
                        .position(|row| row.tier == entry.tier && row.name == entry.name)
                })
                .unwrap_or_else(|| rows.len().saturating_sub(1));
            Some(ModalKind::Manager(
                crate::tui::event::ManagerModal::MemoryManager { rows, cursor },
            ))
        }
        MemoryCommandRequest::Forget { .. } => None,
    }
}

fn suppress_redundant_tui_status(input: &str, message: &crate::commands::CommandMessage) -> bool {
    if message.kind != CommandMessageKind::Status {
        return false;
    }

    match input.split_whitespace().next() {
        Some("/model") => message.text.starts_with("Model set to "),
        Some("/autonomy") => {
            matches!(
                crate::commands::parse_autonomy_command(input),
                Ok(crate::commands::AutonomyCommandRequest::Set(_))
            ) && message.text.starts_with("Autonomy set to ")
        }
        Some("/yolo") => {
            matches!(
                crate::commands::parse_yolo_command(input),
                Ok(crate::commands::YoloCommandRequest::Set(_)
                    | crate::commands::YoloCommandRequest::Toggle)
            ) && message.text.starts_with("Autonomy set to ")
        }
        Some("/self-review") => {
            matches!(
                crate::commands::parse_self_review_command(input),
                Ok(crate::commands::SelfReviewCommandRequest::Set(_))
            ) && message.text.starts_with("Self-review set to ")
        }
        Some("/sandbox") => {
            matches!(
                crate::commands::parse_sandbox_command(input),
                Ok(crate::commands::SandboxCommandRequest::Set(_)
                    | crate::commands::SandboxCommandRequest::SetNet(_))
            ) && is_redundant_sandbox_status(&message.text)
        }
        _ => false,
    }
}

fn is_redundant_sandbox_status(text: &str) -> bool {
    text == "Sandbox disabled."
        || text.starts_with("Sandbox enabled (")
        || text == "Network egress denied."
        || text == "Network egress allowed."
}

fn perf_report_title(input: &str) -> Option<&'static str> {
    match input.split_whitespace().next() {
        Some("/perf") => Some("Performance"),
        Some("/cost") => Some("Usage"),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) async fn resumed_completion_report(
    agent: Arc<tokio::sync::Mutex<Agent>>,
    drain: impl std::future::Future<Output = ()> + Send + 'static,
) -> CompletionReport {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(sender);
    let (mut context, _) = tests::completion_context();
    context.agent = agent;
    tasks
        .spawn_agent_task(
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
            None,
            Vec::new(),
            TaskRunIntent::ContinueActive,
            Some(context),
            move |_, _, _| async move {
                drain.await;
                Ok(AgentRunResult::Completed(String::new()))
            },
        )
        .unwrap();
    assert!(matches!(
        receiver.recv().await,
        Some(RuntimeEvent::Run(RunEvent::Started))
    ));
    let Some(RuntimeEvent::Run(RunEvent::CompletionReport(report))) = receiver.recv().await else {
        panic!("expected completion report");
    };
    *report
}

#[cfg(test)]
pub(super) async fn fail_model_save(storage: &Storage) {
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_binding BEFORE INSERT ON user_preferences
            WHEN NEW.key = 'mode_models_json' BEGIN SELECT RAISE(ABORT, 'binding failure'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn live_goal_timer_distinguishes_pending_identity_from_inactive_run() {
        let (sender, _receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        assert!(matches!(
            tasks.live_task_runtime(),
            LiveTaskRuntime::Inactive
        ));
        let identity = Arc::new(tokio::sync::Mutex::new(None));
        tasks.active = Some(ActiveTask {
            started_at: Instant::now(),
            kind: TaskKind::AgentRun,
            handle: tokio::spawn(std::future::pending()),
            cancellation: None,
            queued_messages: None,
            agent_persona: None,
            task_run_id: Some(identity.clone()),
        });
        assert!(matches!(
            tasks.live_task_runtime(),
            LiveTaskRuntime::PendingIdentity
        ));
        let mut guard = identity.lock().await;
        *guard = Some(TaskRunId::from_raw(42));
        assert!(matches!(
            tasks.live_task_runtime(),
            LiveTaskRuntime::PendingIdentity
        ));
        drop(guard);
        assert!(
            matches!(tasks.live_task_runtime(), LiveTaskRuntime::Running(id, _) if id == TaskRunId::from_raw(42))
        );
        let active = tasks.active.take().unwrap();
        active.handle.abort();
        let _ = active.handle.await;
        assert!(matches!(
            tasks.live_task_runtime(),
            LiveTaskRuntime::Inactive
        ));
    }

    #[test]
    fn repeated_failures_override_unverified_outcomes_before_persistence() {
        use crate::tui::event::AgentRunOutcome;
        let mut outcome = AgentRunOutcome::Incomplete(crate::agent::CompletionGuardFailure {
            outcome: crate::agent::CompletionFailureOutcome::Unverified,
            gaps: vec![crate::agent::CompletionGap::VerificationMissing],
            detail: "Work completed; verification not confirmed.".into(),
        });
        let evidence = crate::completion_report::CompletionEvidenceSnapshot {
            repeated_tool_failure: true,
            ..Default::default()
        };
        let status = crate::completion_report::classify_completion_status(
            CompletionStatus::Unverified,
            &evidence,
            None,
        );
        apply_completion_report_status(&mut outcome, status);
        assert!(matches!(outcome, AgentRunOutcome::Failed));
    }

    #[test]
    fn unverified_report_does_not_promote_or_erase_incomplete_outcome() {
        use crate::tui::event::AgentRunOutcome;
        let mut outcome = AgentRunOutcome::Incomplete(crate::agent::CompletionGuardFailure {
            outcome: crate::agent::CompletionFailureOutcome::Unverified,
            gaps: vec![crate::agent::CompletionGap::VerificationStale],
            detail: "Work completed; verification not confirmed.".into(),
        });
        apply_completion_report_status(&mut outcome, CompletionStatus::Unverified);
        assert!(matches!(outcome, AgentRunOutcome::Incomplete(failure)
            if failure.outcome == crate::agent::CompletionFailureOutcome::Unverified));
    }

    struct NoopProvider;

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for NoopProvider {
        async fn stream(
            &self,
            _messages: &[async_openai::types::chat::ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<crate::provider::StreamedResponse> {
            Err(crate::provider::ProviderFailure::configuration(
                "noop provider must not be invoked",
            ))
        }
    }

    #[derive(Default)]
    struct CompletionSink {
        evidence: crate::completion_report::CompletionEvidenceCollector,
    }

    impl crate::output::OutputSink for CompletionSink {
        fn begin_completion_run(&self) {
            self.evidence.begin_run();
        }

        fn completion_evidence(
            &self,
        ) -> Option<crate::completion_report::CompletionEvidenceSnapshot> {
            Some(self.evidence.snapshot())
        }

        fn tool_started(&self, id: &str, name: &str, arguments: &str) {
            self.evidence.record_tool_started(id, name, arguments);
        }

        fn tool_finished(
            &self,
            id: &str,
            result: &str,
            status: crate::output::ToolExecutionStatus,
        ) {
            self.evidence.record_tool_result(id, result, status, None);
        }
    }

    pub(super) fn completion_context() -> (CompletionRunContext, SharedSink) {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let agent = Agent::new(
            Box::new(NoopProvider),
            Arc::new(crate::tool::ToolRegistry::new()),
            Arc::new(crate::tool::ToolRegistry::new()),
            fixture.read_tracker,
            String::new(),
            fixture.project_root,
        )
        .unwrap();
        let sink: SharedSink = Arc::new(CompletionSink::default());
        (
            CompletionRunContext {
                verification_start: 0,
                agent: Arc::new(tokio::sync::Mutex::new(agent)),
                sink: sink.clone(),
            },
            sink,
        )
    }

    fn status(text: &str) -> crate::commands::CommandMessage {
        crate::commands::CommandMessage {
            kind: CommandMessageKind::Status,
            text: text.to_string(),
        }
    }

    fn error(text: &str) -> crate::commands::CommandMessage {
        crate::commands::CommandMessage {
            kind: CommandMessageKind::Error,
            text: text.to_string(),
        }
    }

    #[test]
    fn tui_status_filter_suppresses_state_switch_confirmations() {
        assert!(suppress_redundant_tui_status(
            "/model 1",
            &status("Model set to gpt-5.5")
        ));
        assert!(suppress_redundant_tui_status(
            "/yolo",
            &status("Autonomy set to yolo.")
        ));
        assert!(suppress_redundant_tui_status(
            "/autonomy balanced",
            &status("Autonomy set to balanced.")
        ));
        assert!(suppress_redundant_tui_status(
            "/self-review off",
            &status("Self-review set to off.")
        ));
        assert!(suppress_redundant_tui_status(
            "/sandbox net on",
            &status("Network egress denied.")
        ));
    }

    #[test]
    fn tui_status_filter_keeps_explicit_reports_warnings_and_errors() {
        assert!(!suppress_redundant_tui_status(
            "/autonomy status",
            &status("Autonomy is balanced.")
        ));
        assert!(!suppress_redundant_tui_status(
            "/model 1",
            &status("Context window reduced from 200k to 128k tokens.")
        ));
        assert!(!suppress_redundant_tui_status(
            "/model nope",
            &error("Unknown model 'nope'.")
        ));
        assert!(!suppress_redundant_tui_status(
            "/sandbox net on",
            &status(
                "Network egress set to denied, but the active backend (none) can't enforce it."
            )
        ));
    }

    #[test]
    fn provider_auth_failure_detail_includes_recovery_action() {
        let error =
            anyhow::Error::new(crate::provider::ProviderFailure::http(401, "expired", None));

        let detail = crate::provider::agent_failure_detail(&error);

        assert!(detail.contains("provider HTTP error (401)"));
        assert!(detail.contains("Action:"));
        assert!(detail.contains("/authorize"));
    }

    #[tokio::test]
    async fn terminal_usage_is_durable_when_the_task_outcome_becomes_visible() {
        use crate::agent::{ContextRewriteKind, UsageTurnStatus};
        use crate::storage::test_utils::{TestStorage, usage_turn};
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let session = fixture.start_session().await;
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(session))),
            None,
            Arc::new(SubagentRegistry::new()),
        );
        let (completion, _) = completion_context();
        // Observe the database at the outcome write, without racing a UI
        // heartbeat or forcing a clean exit to flush the agent.
        let mut tx = storage.begin_write().await.unwrap();
        sqlx::query("CREATE TABLE observed_usage(count_at_finish INTEGER)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("CREATE TRIGGER observe_usage AFTER UPDATE OF outcome ON task_runs
           WHEN OLD.outcome IS NULL AND NEW.outcome IS NOT NULL BEGIN
           INSERT INTO observed_usage SELECT COUNT(*) FROM usage_turns WHERE session_id = NEW.session_id;
           END").execute(&mut *tx).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_third BEFORE INSERT ON usage_turns
           WHEN NEW.seq = 3 BEGIN SELECT RAISE(ABORT, 'usage unavailable'); END",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();

        for (index, expected) in [
            TaskOutcome::Succeeded,
            TaskOutcome::Cancelled,
            TaskOutcome::Failed,
            TaskOutcome::Failed,
            TaskOutcome::Succeeded,
        ]
        .into_iter()
        .enumerate()
        {
            if index == 4 {
                let mut tx = storage.begin_write().await.unwrap();
                sqlx::query("DROP TRIGGER reject_third")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
            let agent = completion.agent.clone();
            tasks
                .spawn_agent_task(
                    crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                    None,
                    Vec::new(),
                    TaskRunIntent::Start(format!("Check {index}")),
                    Some(completion.clone()),
                    move |_token, _queue, _goal| async move {
                        let mut agent = agent.lock().await;
                        let mut turns = agent.usage_turns().to_vec();
                        let status = if index == 1 {
                            UsageTurnStatus::Interrupted
                        } else {
                            UsageTurnStatus::Reported
                        };
                        let mut turn = usage_turn(index + 1, status, ContextRewriteKind::None);
                        if index == 0 {
                            // This provider first reports cache usage in the next task.
                            turn.cache_measured_input_tokens = None;
                            turn.cache_read_input_tokens = None;
                            turn.cache_creation_input_tokens = None;
                            turn.actual_cache_read_percent = None;
                        }
                        turns.push(turn);
                        let total = index as u64 + 1;
                        agent.restore_usage_totals(total * 1000, total * 200, None, None, None);
                        agent.restore_usage_turns(turns);
                        if index == 1 {
                            Ok(AgentRunResult::Interrupted(String::new()))
                        } else {
                            Ok(AgentRunResult::Completed("done".into()))
                        }
                    },
                )
                .unwrap();
            let result = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let RuntimeEvent::Run(RunEvent::Finished(result)) =
                        receiver.recv().await.unwrap()
                    {
                        break result;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(
                result.is_err(),
                matches!(index, 2 | 3),
                "response {}",
                index + 1
            );
            tokio::time::timeout(Duration::from_secs(10), async {
                while tasks.poll_finished().await.is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let saved = storage
                .load_session_snapshot(session)
                .await
                .unwrap()
                .unwrap();
            let task = saved.summary.latest_task.unwrap();
            assert_eq!(task.outcome, Some(expected));
            if let Err(error) = &result {
                assert!(!format!("{error:?}").contains("usage unavailable"));
                assert!(!error.detail.contains("error returned from database"));
                assert!(error.detail.contains("disk") && error.detail.contains("/doctor"));
                let reason = task.terminal_reason.unwrap();
                assert_eq!(reason.code, TaskTerminalReasonCode::ExecutionFailure);
                assert!(!reason.detail.contains("usage unavailable"));
                assert!(reason.detail.contains("/doctor"));
            }
            let count = if index == 4 { 5 } else { (index + 1).min(2) };
            assert!(saved.usage_turns.iter().map(|turn| turn.seq).eq(1..=count));
            assert_eq!(saved.usage_turns.len(), count);
            assert_eq!(saved.summary.prompt_token_count, count as i64 * 1000);
            assert_eq!(saved.summary.completion_token_count, count as i64 * 200);
            let first = &saved.usage_turns[0];
            if count == 1 {
                assert_eq!(first.cache_measured_input_tokens, None);
            } else {
                assert_eq!(saved.usage_turns[1].status, UsageTurnStatus::Interrupted);
                assert_eq!(first.cache_measured_input_tokens, Some(1000));
                assert_eq!(first.cache_read_input_tokens, Some(0));
                assert_eq!(first.actual_cache_read_percent, Some(0));
                assert_eq!(saved.usage_turns[1].cache_read_input_tokens, Some(400));
            }
        }
        let mut tx = storage.begin_write().await.unwrap();
        let observed: Vec<i64> =
            sqlx::query_scalar("SELECT count_at_finish FROM observed_usage ORDER BY rowid")
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert_eq!(observed, [1, 2, 2, 2, 5]);
    }

    #[tokio::test]
    async fn completed_tui_run_persists_success_independently_from_session() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let active_session_id = Arc::new(tokio::sync::Mutex::new(Some(session_id)));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            active_session_id,
            None,
            Arc::new(SubagentRegistry::new()),
        );
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Implement issue 138".to_string()),
                None,
                |_token, _queue, _goal| async move { Ok(AgentRunResult::Completed("done".to_string())) },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::Completed
            ))))
        ));
        let session = fixture
            .storage
            .session_summary(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.status, crate::storage::SessionStatus::Active);
        assert_eq!(
            session.latest_task.and_then(|task| task.outcome),
            Some(TaskOutcome::Succeeded)
        );
    }

    #[tokio::test]
    async fn continuation_task_run_reuses_the_latest_persisted_goal() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let first = fixture
            .storage
            .start_task_run(session_id, None, "Fix issue 173")
            .await
            .unwrap();
        fixture
            .storage
            .finish_task_run(first.id, TaskOutcome::Succeeded, None)
            .await
            .unwrap();
        for placeholder in ["continue", "try again"] {
            let poisoned = fixture
                .storage
                .start_task_run(session_id, None, placeholder)
                .await
                .unwrap();
            let reason = TaskTerminalReason::new(
                TaskTerminalReasonCode::ExecutionFailure,
                "Legacy runtime stored a continuation as a new task.",
            );
            fixture
                .storage
                .finish_task_run(poisoned.id, TaskOutcome::Failed, Some(&reason))
                .await
                .unwrap();
        }
        let runtime = SessionRuntimeBudget {
            storage: fixture.storage.clone(),
            active_session_id: Arc::new(tokio::sync::Mutex::new(Some(session_id))),
            max_active_duration: None,
            timing_policy: crate::timing::TimingPolicy::ActiveCompute,
            activity: RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new())),
            subagents: Arc::new(SubagentRegistry::new()),
        };

        let resumed_id = begin_task_run(
            Some(&runtime),
            Some(session_id),
            TaskRunIntent::ContinueLatestOrStart("try again".to_string()),
        )
        .await
        .unwrap()
        .expect("continuation should have a task run");
        let resumed = fixture
            .storage
            .latest_task_run(session_id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(resumed.id, resumed_id);
        assert_eq!(resumed.goal_id, first.goal_id);
        assert_eq!(resumed.goal, "Fix issue 173");
    }

    #[tokio::test]
    async fn abort_defers_task_terminalization_to_the_shutdown_owner() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let active_session_id = Arc::new(tokio::sync::Mutex::new(Some(session_id)));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            active_session_id,
            None,
            Arc::new(SubagentRegistry::new()),
        );
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Keep one deterministic shutdown writer".to_string()),
                None,
                |_token, _queue, _goal| async move {
                    std::future::pending::<anyhow::Result<AgentRunResult>>().await
                },
            )
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let active = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(task) = fixture.storage.active_task_run(session_id).await.unwrap() {
                    break task;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("task run should start before the timeout");

        tasks.abort();
        tokio::task::yield_now().await;

        assert_eq!(
            fixture
                .storage
                .active_task_run(session_id)
                .await
                .unwrap()
                .map(|task| task.id),
            Some(active.id)
        );
    }

    #[tokio::test]
    async fn task_storage_error_keeps_diagnostics_out_of_the_event_and_terminal_reason() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let mut tx = fixture.storage.begin_write().await.unwrap();
        let db_error = sqlx::query("SELECT * FROM private_task_marker")
            .execute(&mut *tx)
            .await
            .unwrap_err();
        tx.rollback().await.unwrap();
        let failure = anyhow::Error::from(db_error).context("private task context");
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(session))),
            None,
            Arc::new(SubagentRegistry::new()),
        );
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Check the renderer".to_string()),
                None,
                move |_token, _queue, _goal| async move { Err(failure) },
            )
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let Some(RuntimeEvent::Run(RunEvent::Finished(Err(error)))) = receiver.recv().await else {
            panic!("a failed storage operation must terminate the run as an error");
        };
        let task = fixture
            .storage
            .latest_task_run(session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.outcome, Some(TaskOutcome::Failed));
        let reason = task.terminal_reason.as_ref().unwrap();
        assert_eq!(reason.code, TaskTerminalReasonCode::ExecutionFailure);
        for detail in [&error.detail, &reason.detail] {
            assert!(
                !detail.contains("private_task_marker") && !detail.contains("private task context")
            );
            assert!(detail.contains("disk") && detail.contains("/doctor"));
        }
        // Late cleanup must leave the original failure intact.
        let closed = fixture
            .storage
            .finish_task_run(task.id, TaskOutcome::Succeeded, None)
            .await
            .unwrap();
        assert_eq!(closed, task);
    }

    #[tokio::test]
    async fn provider_failure_persists_typed_failed_task_reason() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let active_session_id = Arc::new(tokio::sync::Mutex::new(Some(session_id)));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            active_session_id,
            None,
            Arc::new(SubagentRegistry::new()),
        );
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Call provider".to_string()),
                None,
                |_token, _queue, _goal| async move {
                    Err(anyhow::Error::new(
                        crate::provider::ProviderFailure::configuration("invalid endpoint"),
                    ))
                },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Finished(Err(_))))
        ));
        let task = fixture
            .storage
            .latest_task_run(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.outcome, Some(TaskOutcome::Failed));
        assert_eq!(
            task.terminal_reason.map(|reason| reason.code),
            Some(TaskTerminalReasonCode::ProviderFailure)
        );
    }

    #[tokio::test]
    async fn foreground_interrupt_keeps_detached_cancellation_channel_live() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        let (foreground_seen_tx, foreground_seen_rx) = tokio::sync::oneshot::channel();
        let (full_cancel_seen_tx, full_cancel_seen_rx) = tokio::sync::oneshot::channel();
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::ContinueActive,
                None,
                |cancellation, _queue, _goal| async move {
                    cancellation.foreground_token().cancelled().await;
                    let detached_was_cancelled =
                        cancellation.detached_subagents_token().is_cancelled();
                    let _ = foreground_seen_tx.send(detached_was_cancelled);
                    cancellation.detached_subagents_token().cancelled().await;
                    let _ = full_cancel_seen_tx.send(());
                    Ok(AgentRunResult::Interrupted(String::new()))
                },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        tasks.interrupt_foreground();
        assert!(
            !tokio::time::timeout(Duration::from_secs(1), foreground_seen_rx)
                .await
                .unwrap()
                .unwrap()
        );

        tasks.cancel();
        tokio::time::timeout(Duration::from_secs(1), full_cancel_seen_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::Interrupted
            ))))
        ));
    }

    #[tokio::test]
    async fn run_budget_cancels_a_foreground_task() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.set_max_run_duration(Some(Duration::from_millis(10)));
        let (completion, _) = completion_context();
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::ContinueActive,
                Some(completion),
                |token, _queue, _goal| async move {
                    token.foreground_token().cancelled().await;
                    Ok(AgentRunResult::Interrupted(String::new()))
                },
            )
            .unwrap();

        let started = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(started, RuntimeEvent::Run(RunEvent::Started)));
        let report_event = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        let RuntimeEvent::Run(RunEvent::CompletionReport(report)) = report_event else {
            panic!("expected completion report before terminal event");
        };
        assert_eq!(
            report.status,
            crate::completion_report::CompletionStatus::BudgetExhausted
        );
        assert!(
            report
                .render_compact()
                .contains("Budget · exhausted: run exhausted")
        );
        let event = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            event,
            RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::BudgetExhausted(
                    crate::run_budget::RunBudgetExhaustion::RunTime { .. }
                )
            )))
        ));
    }

    #[tokio::test]
    async fn repeated_tool_failure_emits_failed_report_and_terminal_outcome() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        let (completion, sink) = completion_context();
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::ContinueActive,
                Some(completion),
                move |_token, _queue, _goal| async move {
                    // The demotion needs a detected loop (the same invocation
                    // failing repeatedly) — a single adaptive failure now stays
                    // a Completed-with-caveat, not a failure.
                    for call in ["call-1", "call-2", "call-3"] {
                        sink.tool_started(call, "bash", r#"{"command":"cargo test"}"#);
                        sink.tool_finished(
                            call,
                            "tests failed",
                            crate::output::ToolExecutionStatus::Failed,
                        );
                    }
                    Ok(AgentRunResult::Completed(String::new()))
                },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let Some(RuntimeEvent::Run(RunEvent::CompletionReport(report))) = receiver.recv().await
        else {
            panic!("expected typed completion report");
        };
        assert_eq!(
            report.status,
            crate::completion_report::CompletionStatus::Failed
        );
        assert!(report.caveats.iter().any(|caveat| caveat.contains("tool")));
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::Failed
            ))))
        ));
    }

    #[tokio::test]
    async fn replaced_goal_ignores_a_stale_tui_completion() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        let (completion, _) = completion_context();
        let service = completion.agent.lock().await.goal.clone();
        let first = service.set("first objective").await.unwrap();
        let worker = service.clone();
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::ContinueActive,
                Some(completion),
                move |_, _, lease| async move {
                    let admitted = lease.unwrap();
                    assert_eq!(admitted.record.id, first.id);
                    worker.set("replacement objective").await?;
                    assert!(admitted.is_invalidated());
                    Ok(AgentRunResult::Interrupted(String::new()))
                },
            )
            .unwrap();
        while let Some(event) = receiver.recv().await {
            if let RuntimeEvent::Run(RunEvent::Finished(result)) = event {
                result.unwrap();
                break;
            }
        }
        let current = service.snapshot().await.unwrap();
        assert_eq!(current.objective, "replacement objective");
        assert_eq!(current.state, crate::goal::GoalState::Active);
    }

    #[tokio::test]
    async fn goal_waits_for_classified_completion_evidence() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        let (completion, sink) = completion_context();
        let agent = completion.agent.clone();
        let goal = agent.lock().await.goal.clone();
        goal.set("Implement a tested feature").await.unwrap();
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::ContinueActive,
                Some(completion),
                move |_token, _queue, lease| async move {
                    let service = agent.lock().await.goal.clone();
                    let lease = lease.unwrap();
                    assert!(service.snapshot_for_run(&lease).await.is_some());
                    service.claim_completion(&lease).await.unwrap();
                    for call in ["call-1", "call-2", "call-3"] {
                        sink.tool_started(call, "bash", r#"{"command":"cargo test"}"#);
                        sink.tool_finished(
                            call,
                            "tests failed",
                            crate::output::ToolExecutionStatus::Failed,
                        );
                    }
                    Ok(AgentRunResult::Completed(String::new()))
                },
            )
            .unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let Some(RuntimeEvent::Run(RunEvent::CompletionReport(report))) = receiver.recv().await
        else {
            panic!("expected completion report");
        };
        assert_eq!(report.status, CompletionStatus::Failed);
        assert_eq!(
            goal.snapshot().await.unwrap().state,
            crate::goal::GoalState::Blocked
        );
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::Failed
            ))))
        ));
    }

    #[tokio::test]
    async fn interrupted_run_emits_interrupted_completion_caveat() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        let (completion, _) = completion_context();
        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::ContinueActive,
                Some(completion),
                |_token, _queue, _goal| async move { Ok(AgentRunResult::Interrupted(String::new())) },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let Some(RuntimeEvent::Run(RunEvent::CompletionReport(report))) = receiver.recv().await
        else {
            panic!("expected typed completion report");
        };
        assert_eq!(report.status, CompletionStatus::Interrupted);
        assert_eq!(
            report.caveats,
            vec!["Run was interrupted; partial work may remain."]
        );
        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::Interrupted
            ))))
        ));
    }

    #[test]
    fn cumulative_session_timeout_wins_when_less_time_remains() {
        assert_eq!(
            crate::run_budget::select_budget_timeout(
                Some(Duration::from_secs(10)),
                Some(Duration::from_secs(60)),
                55_000,
                crate::timing::TimingPolicy::WallClock,
            ),
            Some((
                Duration::from_secs(5),
                crate::run_budget::RunBudgetExhaustion::SessionTime {
                    limit_seconds: 60,
                    used_seconds: 55,
                    clock: crate::run_budget::SessionTimeClock::WallClock,
                }
            ))
        );
    }

    #[tokio::test]
    async fn exhausted_session_time_prevents_another_foreground_run() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        fixture.storage.begin_session_run(session_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        fixture
            .storage
            .finish_session_run(session_id)
            .await
            .unwrap();
        let active_session_id = Arc::new(tokio::sync::Mutex::new(Some(session_id)));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            active_session_id,
            Some(Duration::from_millis(1)),
            Arc::new(SubagentRegistry::new()),
        );
        // The wall-clock opt-in is the only policy that charges wall time, so pin
        // it: the default policy leaves this run to the agent's turn-boundary
        // compute check instead.
        tasks.set_session_time_policy(crate::timing::TimingPolicy::WallClock);
        let invoked = Arc::new(AtomicBool::new(false));
        let invoked_by_run = invoked.clone();

        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Budget-limited task".to_string()),
                None,
                move |_token, _queue, _goal| async move {
                    invoked_by_run.store(true, Ordering::Release);
                    Ok(AgentRunResult::Completed(String::new()))
                },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let event = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            event,
            RuntimeEvent::Run(RunEvent::Finished(Ok(
                crate::tui::event::AgentRunOutcome::BudgetExhausted(
                    crate::run_budget::RunBudgetExhaustion::SessionTime { .. }
                )
            )))
        ));
        assert!(!invoked.load(Ordering::Acquire));
        let task = fixture
            .storage
            .latest_task_run(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.outcome, Some(TaskOutcome::Blocked));
        assert_eq!(
            task.terminal_reason.map(|reason| reason.code),
            Some(TaskTerminalReasonCode::BudgetExhausted)
        );
    }

    #[tokio::test]
    async fn a_panicked_run_still_persists_the_timing_it_recorded() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let (sender, _receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(session_id))),
            None,
            Arc::new(SubagentRegistry::new()),
        );
        let (completion, _) = completion_context();
        let ledger = Arc::new(crate::timing::TimingLedger::system(
            crate::timing::TimingPolicy::ActiveCompute,
        ));
        completion
            .agent
            .lock()
            .await
            .set_timing_ledger(ledger.clone());
        // The event loop shares this handle, so it is the one the failure path
        // can still reach once the run's own context is gone.
        tasks.set_timing_agent(completion.agent.clone());

        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Crashing task".to_string()),
                Some(completion),
                move |_token, _queue, _goal| async move {
                    // Left open on purpose: a crash cannot close what it opened.
                    let _model = ledger.begin(
                        crate::timing::TimingCategory::ModelRequest,
                        crate::timing::TimingLane::Parent,
                        Some("model"),
                        None,
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    panic!("simulated agent crash");
                },
            )
            .unwrap();

        // The failure path lives in `poll_finished`, exactly as the event loop
        // drives it, so the test has to drive it too.
        let mut finished = None;
        for _ in 0..200 {
            if let Some(kind) = tasks.poll_finished().await {
                finished = Some(kind);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(finished.is_some(), "the controller must observe the crash");

        let task = fixture
            .storage
            .latest_task_run(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.outcome, Some(TaskOutcome::Failed));
        let timing = fixture
            .storage
            .task_run_timing(task.id)
            .await
            .unwrap()
            .expect("a crashed run still has to account for its elapsed interval");
        assert!(
            timing.summed_ms(crate::timing::TimingCategory::ModelRequest) > 0,
            "the open interval must be closed and recorded: {timing:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_run_still_persists_the_timing_it_recorded() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let (sender, _receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(session_id))),
            None,
            Arc::new(SubagentRegistry::new()),
        );
        let (completion, _) = completion_context();
        let ledger = Arc::new(crate::timing::TimingLedger::system(
            crate::timing::TimingPolicy::ActiveCompute,
        ));
        completion
            .agent
            .lock()
            .await
            .set_timing_ledger(ledger.clone());
        tasks.set_timing_agent(completion.agent.clone());

        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Failing task".to_string()),
                Some(completion),
                move |_token, _queue, _goal| async move {
                    // A provider failure reaches the controller as `Err`, so the
                    // run never takes its own checkpoint with these open.
                    let _model = ledger.begin(
                        crate::timing::TimingCategory::ModelRequest,
                        crate::timing::TimingLane::Parent,
                        Some("model"),
                        None,
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    Err(anyhow::anyhow!("provider exploded"))
                },
            )
            .unwrap();

        let mut finished = None;
        for _ in 0..200 {
            if let Some(kind) = tasks.poll_finished().await {
                finished = Some(kind);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            finished.is_some(),
            "the controller must observe the failure"
        );

        let task = fixture
            .storage
            .latest_task_run(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.outcome, Some(TaskOutcome::Failed));
        let timing = fixture
            .storage
            .task_run_timing(task.id)
            .await
            .unwrap()
            .expect("a failed run still has to account for its elapsed interval");
        assert!(
            timing.summed_ms(crate::timing::TimingCategory::ModelRequest) > 0,
            "the open interval must be closed and recorded: {timing:?}"
        );
    }

    #[tokio::test]
    async fn active_compute_policy_does_not_block_a_run_on_spent_wall_time() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        fixture.storage.begin_session_run(session_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        fixture
            .storage
            .finish_session_run(session_id)
            .await
            .unwrap();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender);
        tasks.configure_session_runtime_budget(
            fixture.storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(session_id))),
            Some(Duration::from_millis(1)),
            Arc::new(SubagentRegistry::new()),
        );
        tasks.set_session_time_policy(crate::timing::TimingPolicy::ActiveCompute);
        let invoked = Arc::new(AtomicBool::new(false));
        let invoked_by_run = invoked.clone();

        tasks
            .spawn_agent_task(
                crate::agent::ActivePersona::Builtin(AgentMode::Coding),
                None,
                Vec::new(),
                TaskRunIntent::Start("Compute-limited task".to_string()),
                None,
                move |_token, _queue, _goal| async move {
                    invoked_by_run.store(true, Ordering::Release);
                    Ok(AgentRunResult::Completed(String::new()))
                },
            )
            .unwrap();

        assert!(matches!(
            receiver.recv().await,
            Some(RuntimeEvent::Run(RunEvent::Started))
        ));
        let event = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            !matches!(
                event,
                RuntimeEvent::Run(RunEvent::Finished(Ok(
                    crate::tui::event::AgentRunOutcome::BudgetExhausted(_)
                )))
            ),
            "wall time already spent must not preflight-block a compute budget"
        );
        assert!(
            invoked.load(Ordering::Acquire),
            "the run must reach the agent, which charges compute at turn boundaries"
        );
    }
}
