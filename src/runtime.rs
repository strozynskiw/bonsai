use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use tokio::sync::Mutex;

use crate::agent::{Agent, AgentMode, ExecutionLane};
use crate::background::BackgroundTaskRegistry;
use crate::interaction::InteractionService;
use crate::model_catalog::ModelCatalog;
use crate::permissions::PermissionManager;
use crate::plan::SharedPlanStore;
use crate::provider::ProviderRegistry;
use crate::run_budget::RunBudget;
use crate::session::SessionStore;
use crate::storage::{SessionId, Storage};
use crate::todo::SharedTodoStore;
use crate::tool::SharedActiveSessionId;

pub(crate) mod execution;
pub(crate) mod run_session;
mod services;
pub(crate) mod session;
pub(crate) mod transcript;

#[cfg(test)]
mod acceptance;

use services::Services;

/// Product surface whose shared runtime is being assembled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfaceKind {
    Tui,
    Headless,
    /// One slash command in `bonsai -p`: the engine a headless run would get,
    /// without a session of its own or session-start hooks.
    HeadlessCommand,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InteractionMode {
    Interactive,
    NonInteractive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoMapMode {
    Deferred,
    Eager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubagentWakeMode {
    Background,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitMode {
    Parkable,
    Inline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VolatileContextMode {
    RefreshEachTurn,
    Frozen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SandboxPreferenceMode {
    PersistedInteractive,
    ConfigOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionBindingMode {
    Deferred,
    Required,
}

/// Frozen capability contract for one product surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RuntimeCapabilities {
    interaction: InteractionMode,
    repo_map: RepoMapMode,
    subagent_wake: SubagentWakeMode,
    wait_mode: WaitMode,
    volatile_context: VolatileContextMode,
    sandbox_preferences: SandboxPreferenceMode,
    session_binding: SessionBindingMode,
}

impl SurfaceKind {
    const fn capabilities(self) -> RuntimeCapabilities {
        match self {
            Self::Tui => RuntimeCapabilities {
                interaction: InteractionMode::Interactive,
                repo_map: RepoMapMode::Deferred,
                subagent_wake: SubagentWakeMode::Background,
                wait_mode: WaitMode::Parkable,
                volatile_context: VolatileContextMode::RefreshEachTurn,
                sandbox_preferences: SandboxPreferenceMode::PersistedInteractive,
                session_binding: SessionBindingMode::Deferred,
            },
            Self::Server => RuntimeCapabilities {
                interaction: InteractionMode::Interactive,
                repo_map: RepoMapMode::Eager,
                subagent_wake: SubagentWakeMode::Background,
                wait_mode: WaitMode::Parkable,
                volatile_context: VolatileContextMode::RefreshEachTurn,
                sandbox_preferences: SandboxPreferenceMode::PersistedInteractive,
                session_binding: SessionBindingMode::Required,
            },
            Self::Headless => RuntimeCapabilities {
                interaction: InteractionMode::NonInteractive,
                repo_map: RepoMapMode::Eager,
                subagent_wake: SubagentWakeMode::Disabled,
                wait_mode: WaitMode::Inline,
                volatile_context: VolatileContextMode::Frozen,
                sandbox_preferences: SandboxPreferenceMode::ConfigOnly,
                session_binding: SessionBindingMode::Required,
            },
            Self::HeadlessCommand => RuntimeCapabilities {
                session_binding: SessionBindingMode::Deferred,
                ..Self::Headless.capabilities()
            },
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Tui => "TUI",
            Self::Headless => "headless",
            Self::HeadlessCommand => "headless command",
            Self::Server => "server",
        }
    }
}

/// Inputs whose construction or selection remains owned by the surface adapter.
pub(crate) struct RuntimeBuildRequest {
    pub(crate) surface: SurfaceKind,
    pub(crate) storage: Storage,
    pub(crate) project_root: PathBuf,
    pub(crate) session_project_root: PathBuf,
    pub(crate) model_catalog: Arc<ModelCatalog>,
    pub(crate) registry: Arc<ProviderRegistry>,
    pub(crate) session_store: Arc<Mutex<SessionStore>>,
    pub(crate) run_budget: RunBudget,
    pub(crate) interaction: Arc<InteractionService>,
    pub(crate) active_session_id: SharedActiveSessionId,
    pub(crate) yolo_mode: crate::yolo::YoloMode,
    pub(crate) current_session_id: Option<SessionId>,
    pub(crate) system_prompt_suffix: Option<String>,
    /// Folders outside the project named at launch, open for reading.
    pub(crate) add_dirs: Vec<String>,
    /// A work mode chosen for this session only. The saved one applies otherwise.
    pub(crate) work_mode: Option<crate::work_mode::WorkMode>,
    pub(crate) workspace_trust: crate::workspace_trust::WorkspaceTrustGate,
}

/// Shared services and configured Agent consumed by a thin surface adapter.
pub(crate) struct RuntimeCore {
    pub(crate) agent: Agent,
    pub(crate) run_session: run_session::RunSession,
    pub(crate) storage: Storage,
    pub(crate) session_store: Arc<Mutex<SessionStore>>,
    pub(crate) registry: Arc<ProviderRegistry>,
    pub(crate) model_catalog: Arc<ModelCatalog>,
    pub(crate) todo_store: SharedTodoStore,
    pub(crate) plan_store: SharedPlanStore,
    pub(crate) interaction: Arc<InteractionService>,
    pub(crate) active_session_id: SharedActiveSessionId,
    pub(crate) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(crate) terminals: Arc<crate::terminal::TerminalRegistry>,
    pub(crate) background_wakes: Arc<crate::background_wake::BackgroundWakeCoordinator>,
    pub(crate) subagents: Arc<crate::subagent::SubagentRegistry>,
    pub(crate) subagent_model_overrides: crate::subagent::SubagentModelOverrides,
    pub(crate) permissions: PermissionManager,
    pub(crate) domain_permissions: PermissionManager,
    pub(crate) peer_bus: Arc<crate::peer::PeerBus>,
    pub(crate) hooks: Arc<crate::hooks::HookEngine>,
    pub(crate) run_budget: RunBudget,
    /// Custom slash commands, loaded within the workspace trust boundary.
    pub(crate) commands: crate::resource::command::SharedCommandRegistry,
}

/// Whether all registered shell/terminal processes settled within their grace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessDrain {
    Finished,
    Pending,
}

impl RuntimeCore {
    /// Stop process registries in the same order before releasing session ownership.
    pub(crate) async fn stop_processes(&self, grace: std::time::Duration) -> ProcessDrain {
        let background = self.background_tasks.stop_all_running(grace).await;
        let terminals = self.terminals.stop_all_running(grace).await;
        if background.iter().all(|task| task.status.is_finished())
            && terminals
                .iter()
                .all(|terminal| terminal.status.is_finished())
        {
            ProcessDrain::Finished
        } else {
            ProcessDrain::Pending
        }
    }
}

/// Builds the surface-neutral runtime services and applies the explicit surface
/// capability contract at the few points where TUI and headless differ.
pub(crate) struct RuntimeBuilder {
    request: RuntimeBuildRequest,
}

#[derive(PartialEq, Eq)]
enum RuntimeStart {
    Launch,
    TrustChanged,
}

impl RuntimeBuilder {
    pub(crate) fn new(request: RuntimeBuildRequest) -> Self {
        Self { request }
    }

    /// Assemble the shared runtime.
    ///
    /// # Errors
    ///
    /// Returns an error when persistent policy state cannot be loaded, shared
    /// extension services cannot initialize, the selected provider is invalid,
    /// or the requested surface/session combination is inconsistent.
    pub(crate) async fn build(self) -> Result<RuntimeCore> {
        self.assemble(RuntimeStart::Launch).await
    }

    /// Keep a live TUI session. Its SessionStart hooks have already run.
    pub(crate) async fn rebuild_after_trust(self) -> Result<RuntimeCore> {
        if self.request.surface != SurfaceKind::Tui {
            bail!("Only the interactive terminal can change workspace trust");
        }
        self.assemble(RuntimeStart::TrustChanged).await
    }

    async fn assemble(self, start: RuntimeStart) -> Result<RuntimeCore> {
        let mut request = self.request;
        let surface = request.surface;
        let capabilities = surface.capabilities();
        let mut startup = crate::startup::StartupTimer::new(surface.label());
        // One ledger per runtime, shared by the agent (model, tool, and child
        // work) and the interaction service (permission and user waits), so both
        // halves of a run's elapsed time land in the same account. The
        // interaction service is rebuilt around the same shared channel state,
        // before any tool captures it.
        let timing: crate::timing::SharedTimingLedger = Arc::new(
            crate::timing::TimingLedger::system(crate::timing::TimingPolicy::from_env()),
        );
        let interaction = request.interaction.as_ref().clone();
        request.interaction = Arc::new(interaction.with_timing(timing.clone()));
        validate_session_binding(
            surface,
            capabilities.session_binding,
            request.current_session_id,
        )?;
        if let Some(id) = request.current_session_id {
            request
                .storage
                .register_peer_execution_root(id, &request.project_root)
                .await?;
        }
        // Neither a request's own choice nor the environment is saved.
        let work_modes = crate::work_mode::WorkModes::starting(
            match request.work_mode {
                Some(mode) => Some(mode),
                None => crate::work_mode::WorkMode::from_env()?,
            },
            request.storage.work_mode().await?,
        );

        let services = Services::start(&request, capabilities, &mut startup).await?;
        let mut agent = build_agent(&request, &services, work_modes, &mut startup).await?;
        startup.record("agent");
        attach_services(&mut agent, &request, &services, timing);
        if start == RuntimeStart::Launch && surface != SurfaceKind::HeadlessCommand {
            fire_session_start_hooks(&mut agent, &services.hooks).await;
        }
        startup.record("session_start_hooks");

        let processes = services.processes;
        Ok(RuntimeCore {
            agent,
            run_session: run_session::RunSession::new(
                request.storage.clone(),
                processes.subagents.clone(),
            ),
            storage: request.storage,
            session_store: request.session_store,
            registry: request.registry,
            model_catalog: request.model_catalog,
            todo_store: services.todo_store,
            plan_store: services.plan_store,
            interaction: request.interaction,
            active_session_id: request.active_session_id,
            background_tasks: processes.background_tasks,
            terminals: processes.terminals,
            background_wakes: processes.background_wakes,
            subagents: processes.subagents,
            subagent_model_overrides: services.subagent_model_overrides,
            permissions: services.permissions,
            domain_permissions: services.domain_permissions,
            peer_bus: services.peer_bus,
            hooks: services.hooks,
            run_budget: request.run_budget,
            commands: services.resources.commands,
        })
    }
}

/// Build the tools and the provider of the selected model, and the agent
/// that uses them.
async fn build_agent(
    request: &RuntimeBuildRequest,
    services: &Services,
    work_modes: crate::work_mode::WorkModes,
    startup: &mut crate::startup::StartupTimer,
) -> Result<Agent> {
    let capabilities = request.surface.capabilities();
    let (tool_registry, planning_registry, smol_registry, subagent_runner) =
        crate::tool::registry_assembly::build_tool_registries(
            services.tool_deps(request, capabilities),
        );
    let (provider, context_sizes, prompt_estimator, model_identity) = {
        let registry = &request.registry;
        let catalog = Some(&*request.model_catalog);
        let session_store = request.session_store.lock().await;
        (
            crate::model_resolution::build_provider(registry, &session_store, catalog),
            crate::model_resolution::context_sizes_for_current_model(
                registry,
                &session_store,
                catalog,
            ),
            crate::model_resolution::prompt_estimator_for_current_model_with_catalog(
                registry,
                &session_store,
                catalog,
            ),
            crate::model_resolution::active_model_identity(&session_store),
        )
    };
    startup.record("tools_and_provider");

    let Services {
        workspace,
        resources,
        ..
    } = services;
    let mut builder = Agent::builder(
        provider,
        tool_registry,
        planning_registry,
        workspace.read_tracker.clone(),
        request.project_root.clone(),
    )
    .smol_registry(smol_registry)
    .project_context_snapshot(services.project_context.clone())
    .context_budget_tokens(context_sizes.effective() as usize)
    .work_modes(work_modes)
    .active_model_identity(model_identity)
    .project_info_runtime(services.project_info.clone())
    .lsp_hub(workspace.lsp_hub.clone())
    .run_budget(request.run_budget)
    .yolo_mode(request.yolo_mode.clone())
    .sandbox(services.processes.sandbox.clone())
    .workspace_trust(request.workspace_trust.state())
    .read_folders(workspace.read_folders.clone())
    .self_review_mode(crate::self_review::SelfReviewMode::from_env().unwrap_or_default())
    .skills(resources.skills.clone())
    .memory(resources.memory.clone())
    .custom_agents(resources.custom_agents.clone())
    .builtin_subagent_settings(resources.builtin_subagent_settings.clone())
    .subagent_runner(subagent_runner)
    .config(workspace.config.clone())
    .mcp_hub(services.mcp_hub.clone())
    .extensions(services.extensions.clone())
    .hooks(services.hooks.clone());
    if capabilities.interaction == InteractionMode::Interactive {
        builder = builder.interaction(request.interaction.clone());
    }
    if let Some(session_id) = request.current_session_id {
        builder = builder.execution_lane(ExecutionLane::parent(session_id.to_string()));
    }
    if let Some(suffix) = request.system_prompt_suffix.as_deref() {
        builder = builder.system_prompt_suffix(suffix);
    }
    if let Some(episode_store) = &services.episode_store {
        builder = builder.episode_store(episode_store.clone());
    }
    let mut agent = builder.build()?;
    agent.set_context_sizes(context_sizes);
    agent.set_prompt_estimator(prompt_estimator);
    Ok(agent)
}

/// Give a built agent the services that are set after construction.
fn attach_services(
    agent: &mut Agent,
    request: &RuntimeBuildRequest,
    services: &Services,
    timing: crate::timing::SharedTimingLedger,
) {
    let surface = request.surface;
    if surface == SurfaceKind::Server {
        agent.use_planner_buttons();
    }
    agent.set_side_questions(crate::model_resolution::side_questions(
        request.registry.clone(),
        request.session_store.clone(),
        request.model_catalog.clone(),
    ));
    agent.enable_session_checkpoints(request.storage.clone());
    agent.set_timing_ledger(timing);
    if matches!(surface, SurfaceKind::Tui | SurfaceKind::Server) {
        agent.set_usage_limit_wait(crate::agent::UsageLimitWait::interactive());
    }
    if surface != SurfaceKind::Tui {
        agent.set_mode(AgentMode::Coding);
    }
    agent.set_todo_store(services.todo_store.clone());
    agent.set_background_tasks(services.processes.background_tasks.clone());
    agent.set_terminals(services.processes.terminals.clone());
    agent.set_background_wakes(services.processes.background_wakes.clone());
    agent.set_peer_bus(services.peer_bus.clone());
    agent.set_refresh_volatile(
        services.workspace.trusted
            && surface.capabilities().volatile_context == VolatileContextMode::RefreshEachTurn,
    );
}

fn validate_session_binding(
    surface: SurfaceKind,
    mode: SessionBindingMode,
    current_session_id: Option<SessionId>,
) -> Result<()> {
    match (mode, current_session_id) {
        (SessionBindingMode::Deferred, None) | (SessionBindingMode::Required, Some(_)) => Ok(()),
        (SessionBindingMode::Deferred, Some(_)) => {
            bail!(
                "{} runtime assembly must defer session binding",
                surface.label()
            )
        }
        (SessionBindingMode::Required, None) => {
            bail!(
                "{} runtime assembly requires an active session id",
                surface.label()
            )
        }
    }
}

/// Apply the operator's saved sandbox choices where neither the environment
/// nor the config decides.
pub(crate) async fn restore_interactive_sandbox_preferences(
    storage: &Storage,
    config: &crate::config::Config,
    sandbox: &crate::sandbox::CommandSandbox,
) {
    if std::env::var_os("BONSAI_SANDBOX").is_none()
        && let Ok(Some(enabled)) = storage.sandbox_enabled().await
    {
        sandbox.set_enabled(enabled);
    }
    if std::env::var_os("BONSAI_SANDBOX_NETWORK").is_none()
        && config.sandbox.deny_network.is_none()
        && let Ok(Some(mode)) = storage.sandbox_network_mode().await
    {
        sandbox.set_network_mode(mode);
    }
}

async fn fire_session_start_hooks(agent: &mut Agent, hooks: &Arc<crate::hooks::HookEngine>) {
    let session_start = hooks
        .fire(
            crate::hooks::HookEvent::SessionStart,
            crate::hooks::HookContext::default(),
        )
        .await;
    for warning in &session_start.warnings {
        tracing::warn!(%warning, "SessionStart hook warning");
    }
    if let crate::hooks::HookDecision::AddContext { text } = session_start.decision {
        agent.push_user_context_note(&crate::tool::wrap_untrusted_content(
            "hook:SessionStart",
            &text,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_capability_matrix_is_explicit_and_complete() {
        assert_eq!(
            SurfaceKind::Tui.capabilities(),
            RuntimeCapabilities {
                interaction: InteractionMode::Interactive,
                repo_map: RepoMapMode::Deferred,
                subagent_wake: SubagentWakeMode::Background,
                wait_mode: WaitMode::Parkable,
                volatile_context: VolatileContextMode::RefreshEachTurn,
                sandbox_preferences: SandboxPreferenceMode::PersistedInteractive,
                session_binding: SessionBindingMode::Deferred,
            }
        );
        assert_eq!(
            SurfaceKind::Headless.capabilities(),
            RuntimeCapabilities {
                interaction: InteractionMode::NonInteractive,
                repo_map: RepoMapMode::Eager,
                subagent_wake: SubagentWakeMode::Disabled,
                wait_mode: WaitMode::Inline,
                volatile_context: VolatileContextMode::Frozen,
                sandbox_preferences: SandboxPreferenceMode::ConfigOnly,
                session_binding: SessionBindingMode::Required,
            }
        );
        // A slash command sees what a run would, but starts no session.
        assert_eq!(
            SurfaceKind::HeadlessCommand.capabilities(),
            RuntimeCapabilities {
                session_binding: SessionBindingMode::Deferred,
                ..SurfaceKind::Headless.capabilities()
            }
        );
    }

    #[test]
    fn session_binding_matches_surface_lifecycle() {
        let session_id = SessionId::from_raw(42);

        assert!(
            validate_session_binding(SurfaceKind::Tui, SessionBindingMode::Deferred, None,).is_ok()
        );
        assert!(
            validate_session_binding(
                SurfaceKind::Headless,
                SessionBindingMode::Required,
                Some(session_id),
            )
            .is_ok()
        );
        assert!(
            validate_session_binding(
                SurfaceKind::Tui,
                SessionBindingMode::Deferred,
                Some(session_id),
            )
            .is_err()
        );
        assert!(
            validate_session_binding(SurfaceKind::Headless, SessionBindingMode::Required, None,)
                .is_err()
        );
    }
}
