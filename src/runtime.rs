use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Result, bail};
use tokio::sync::Mutex;

use crate::agent::{Agent, AgentMode, ExecutionLane};
use crate::background::BackgroundTaskRegistry;
use crate::interaction::InteractionService;
use crate::lsp::LspHub;
use crate::model_catalog::ModelCatalog;
use crate::permissions::PermissionManager;
use crate::plan::{PlanDoc, SharedPlanStore};
use crate::provider::ProviderRegistry;
use crate::run_budget::RunBudget;
use crate::session::SessionStore;
use crate::storage::{SessionId, Storage};
use crate::todo::{SharedTodoStore, TodoStore};
use crate::tool::{ProjectInfoRuntime, ReadTracker, SharedActiveSessionId};

pub(crate) mod execution;
pub(crate) mod run_session;
pub(crate) mod session;
pub(crate) mod transcript;

#[cfg(test)]
mod acceptance;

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
        let mut startup = crate::startup::StartupTimer::new(self.request.surface.label());
        let RuntimeBuildRequest {
            surface,
            storage,
            project_root,
            session_project_root,
            model_catalog,
            registry,
            session_store,
            run_budget,
            interaction,
            active_session_id,
            yolo_mode,
            current_session_id,
            system_prompt_suffix,
            add_dirs,
            work_mode,
            workspace_trust,
        } = self.request;
        // One ledger per runtime, shared by the agent (model, tool, and child
        // work) and the interaction service (permission and user waits), so both
        // halves of a run's elapsed time land in the same account. The
        // interaction service is rebuilt around the same shared channel state,
        // before any tool captures it.
        let timing: crate::timing::SharedTimingLedger = Arc::new(
            crate::timing::TimingLedger::system(crate::timing::TimingPolicy::from_env()),
        );
        let interaction = Arc::new(interaction.as_ref().clone().with_timing(timing.clone()));
        let capabilities = surface.capabilities();
        validate_session_binding(surface, capabilities.session_binding, current_session_id)?;
        if let Some(id) = current_session_id {
            storage
                .register_peer_execution_root(id, &project_root)
                .await?;
        }
        // Neither a request's own choice nor the environment is saved.
        let work_modes = crate::work_mode::WorkModes::starting(
            match work_mode {
                Some(mode) => Some(mode),
                None => crate::work_mode::WorkMode::from_env()?,
            },
            storage.work_mode().await?,
        );

        let project_id = storage.ensure_project(&session_project_root).await?;
        let mut permissions = PermissionManager::load(storage.clone(), project_id).await?;
        let domain_permissions =
            PermissionManager::load_domains(storage.clone(), project_id).await?;
        let workspace_trusted = matches!(
            workspace_trust.state(),
            crate::workspace_trust::WorkspaceTrust::Trusted
        );
        let read_tracker = ReadTracker::new();
        let path_evidence = if workspace_trusted {
            crate::tool::PathEvidence::new(&project_root)?
        } else {
            crate::tool::PathEvidence::restricted(&project_root)?
        };
        let read_folders = crate::tool::ReadFolders::new(
            crate::tool::SessionPlaces {
                workspace: project_root.clone(),
                project: session_project_root.clone(),
                state: storage.home_dir().to_path_buf(),
            },
            &add_dirs,
        )
        .map_err(|error| anyhow::anyhow!("--add-dir: {error}"))?;
        let lsp_hub =
            Arc::new(LspHub::new(project_root.clone()).with_path_evidence(path_evidence.clone()));
        if !workspace_trusted {
            tracing::warn!(
                surface = surface.label(),
                root = %session_project_root.display(),
                "workspace is restricted; project configuration and instructions are inert"
            );
        }

        let config = Arc::new(if workspace_trusted {
            crate::config::load(&project_root, storage.home_dir())
        } else {
            crate::config::load_without_project_config(&project_root, storage.home_dir())
        });
        startup.record("policy_and_config");
        for diagnostic in &config.diagnostics {
            tracing::warn!(%diagnostic, "config diagnostic");
        }

        let todo_store = Arc::new(Mutex::new(TodoStore::new()));
        let plan_store = Arc::new(Mutex::new(PlanDoc::default()));
        let sandbox = crate::sandbox::CommandSandbox::from_config(
            crate::sandbox::detect_backend(),
            &project_root,
            &config.sandbox,
        );
        if capabilities.sandbox_preferences == SandboxPreferenceMode::PersistedInteractive {
            restore_interactive_sandbox_preferences(&storage, &config, &sandbox).await;
        }
        let background_tasks = Arc::new(BackgroundTaskRegistry::with_sandbox(sandbox.clone()));
        let terminals = Arc::new(crate::terminal::TerminalRegistry::with_sandbox(
            sandbox.clone(),
        ));
        let background_wakes = Arc::new(crate::background_wake::BackgroundWakeCoordinator::new(
            storage.clone(),
            active_session_id.clone(),
            background_tasks.clone(),
            terminals.clone(),
        ));
        if let Err(error) = storage.cancel_stale_background_wakes().await {
            tracing::warn!(%error, "failed to invalidate stale process-local background waits");
        }
        let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
        let subagent_model_overrides = Arc::new(StdMutex::new(HashMap::new()));
        let builtin_subagent_settings = crate::subagent::SharedBuiltinSubagentSettings::new(
            storage.load_builtin_subagent_settings().await?,
        );
        interaction.set_question_timeout(config.question_timeout);
        let authorization_ledger = crate::tool::AuthorizationLedger::new(
            storage.clone(),
            active_session_id.clone(),
            sandbox.clone(),
            yolo_mode.clone(),
        )
        .with_reviewer(config.approval_reviewer.as_deref().map(|model| {
            crate::model_resolution::approval_reviewer(
                registry.clone(),
                session_store.clone(),
                model_catalog.clone(),
                model,
            )
        }));

        let skills = load_skills(&project_root, workspace_trusted);
        let custom_agents = load_custom_agents(&project_root, workspace_trusted);
        let commands =
            crate::resource::command::SharedCommandRegistry::load(&project_root, workspace_trusted);
        let memory = Arc::new(crate::memory::MemoryService::load(
            storage.home_dir(),
            &project_root,
            storage.clone(),
            project_id,
        ));
        let skills_snapshot = crate::resource::skill::snapshot(&skills);
        let in_worktree = project_root != session_project_root;
        let context_snapshot = if workspace_trusted && in_worktree {
            crate::context::project_context_in_worktree(&project_root, &session_project_root)
        } else if workspace_trusted {
            crate::context::project_context_snapshot(&project_root)
        } else {
            crate::context::restricted_project_context_snapshot(&project_root)
        };
        let mut project_context = context_snapshot
            .with_skills_index(skills_snapshot.index_section())
            .with_smol_skills_index(skills_snapshot.user_index_section())
            .with_agents_index(crate::tool::agents_index_section_with_settings(
                &crate::resource::agent::snapshot(&custom_agents),
                &builtin_subagent_settings.snapshot(),
            ))
            .with_memory_index(memory.index_section());
        if in_worktree {
            project_context = project_context.with_isolated_worktree(&session_project_root);
        }
        if capabilities.repo_map == RepoMapMode::Eager {
            // A cold scan parses the whole project; other sessions keep running.
            let root = project_root.clone();
            let map =
                tokio::task::spawn_blocking(move || crate::tool::build_repo_map(&root)).await?;
            project_context = project_context.with_repo_map(map);
        }
        let project_info_runtime = {
            let session_store = session_store.lock().await;
            let provider = Some(crate::model_resolution::project_info_provider_state(
                &registry,
                &session_store,
            ));
            Arc::new(if workspace_trusted && in_worktree {
                ProjectInfoRuntime::new(provider).in_worktree(&session_project_root, None)
            } else if workspace_trusted {
                ProjectInfoRuntime::new(provider)
            } else {
                ProjectInfoRuntime::restricted(provider)
            })
        };
        let peer_bus = Arc::new(crate::peer::PeerBus::new(
            storage.clone(),
            active_session_id.clone(),
            session_project_root.clone(),
        ));
        memory.attach_peer_bus(peer_bus.clone());

        let mcp_permissions = PermissionManager::load_mcp(storage.clone(), project_id).await?;
        startup.record("project_context");
        let extensions = Arc::new(crate::extension::status::ExtensionRegistry::new());
        let extension_gate = Arc::new(crate::extension::gate::ExtensionGate::new(
            mcp_permissions.clone(),
            interaction.clone(),
            yolo_mode.clone(),
            authorization_ledger.clone(),
        ));
        let (mcp_hub, deferred_mcp) = crate::mcp::McpHub::start_discovery(
            &config,
            crate::mcp::McpRuntime::new(
                extension_gate,
                extensions.clone(),
                sandbox.clone(),
                project_root.clone(),
                crate::session::CredentialStore::with_home(storage.home_dir()),
                storage.credential_persistence().await?.unwrap_or_default(),
            ),
        )
        .await;

        startup.record("mcp");

        let hook_permissions = PermissionManager::load_hooks(storage.clone(), project_id).await?;
        permissions.attach_extensions(mcp_permissions, hook_permissions.clone());
        interaction.bind_rules([permissions.clone(), domain_permissions.clone()]);
        let hook_llm_provider: Arc<dyn crate::provider::Provider> = {
            let session_store = session_store.lock().await;
            Arc::from(crate::model_resolution::build_provider_for_optional_model(
                &registry,
                &session_store,
                Some(&model_catalog),
                Some("fast"),
            ))
        };
        let hook_execution_policy = crate::hooks::HookExecutionPolicy::new(
            sandbox.clone(),
            authorization_ledger.clone(),
            yolo_mode.clone(),
        );
        let hook_runtime = crate::hooks::HookRuntimeDeps::new(
            project_root.clone(),
            hook_permissions,
            interaction.clone(),
            extensions.clone(),
            hook_execution_policy,
        )
        .with_llm(hook_llm_provider);
        let hooks =
            Arc::new(crate::hooks::HookEngine::build_with_runtime(&config, hook_runtime).await);

        let episode_store =
            crate::episode::episodes_enabled().then(crate::episode::SharedEpisodeStore::default);
        let deps = crate::tool::registry_assembly::ToolRegistryDeps {
            project_root: project_root.clone(),
            config: Some(config.clone()),
            read_tracker: read_tracker.clone(),
            path_evidence: path_evidence.clone(),
            read_folders: read_folders.clone(),
            project_info_runtime: project_info_runtime.clone(),
            permissions: permissions.clone(),
            domain_permissions: domain_permissions.clone(),
            interaction: interaction.clone(),
            todo_store: todo_store.clone(),
            plan_store: plan_store.clone(),
            background_tasks: background_tasks.clone(),
            terminals: terminals.clone(),
            waits: match capabilities.wait_mode {
                WaitMode::Parkable => {
                    crate::tool::waits::WaitCapability::Parkable(background_wakes.clone())
                }
                WaitMode::Inline => crate::tool::waits::WaitCapability::Inline,
            },
            yolo_mode: yolo_mode.clone(),
            sandbox: sandbox.clone(),
            workspace_locks: crate::tool::WorkspaceLockContext::new(
                project_root.clone(),
                storage.clone(),
                active_session_id.clone(),
            ),
            verification_scheduler: if workspace_trusted {
                crate::tool::VerificationSchedulerContext::new(
                    project_root.clone(),
                    storage.clone(),
                    active_session_id.clone(),
                )
            } else {
                crate::tool::VerificationSchedulerContext::disabled()
            },
            session_title: crate::tool::registry_assembly::SessionTitleToolDeps {
                storage: storage.clone(),
                active_session_id: active_session_id.clone(),
            },
            skills: skills.clone(),
            subagent_provider_factory: Some(crate::model_resolution::subagent_provider_factory(
                registry.clone(),
                session_store.clone(),
                Some(model_catalog.clone()),
                subagent_model_overrides.clone(),
            )),
            subagent_background_wake: capabilities.subagent_wake == SubagentWakeMode::Background,
            subagents: subagents.clone(),
            custom_agents: custom_agents.clone(),
            builtin_subagent_settings: builtin_subagent_settings.clone(),
            peer_bus: Some(peer_bus.clone()),
            memory: Some(memory.clone()),
            mcp_tools: Vec::new(),
            deferred_mcp: Some(deferred_mcp),
            extensions: extensions.clone(),
            hooks: hooks.clone(),
            authorization_ledger,
            episode_store: episode_store.clone(),
        };
        let (tool_registry, planning_registry, smol_registry, subagent_runner) =
            crate::tool::registry_assembly::build_tool_registries(deps);

        let (provider, context_sizes, prompt_estimator, model_identity) = {
            let session_store = session_store.lock().await;
            (
                crate::model_resolution::build_provider(
                    &registry,
                    &session_store,
                    Some(&model_catalog),
                ),
                crate::model_resolution::context_sizes_for_current_model(
                    &registry,
                    &session_store,
                    Some(&model_catalog),
                ),
                crate::model_resolution::prompt_estimator_for_current_model_with_catalog(
                    &registry,
                    &session_store,
                    Some(&model_catalog),
                ),
                crate::model_resolution::active_model_identity(&session_store),
            )
        };
        startup.record("tools_and_provider");

        let mut agent_builder = Agent::builder(
            provider,
            tool_registry,
            planning_registry,
            read_tracker,
            project_root,
        )
        .smol_registry(smol_registry)
        .project_context_snapshot(project_context)
        .context_budget_tokens(context_sizes.effective() as usize)
        .work_modes(work_modes)
        .active_model_identity(model_identity)
        .project_info_runtime(project_info_runtime)
        .lsp_hub(lsp_hub)
        .run_budget(run_budget)
        .yolo_mode(yolo_mode)
        .sandbox(sandbox)
        .workspace_trust(workspace_trust.state())
        .read_folders(read_folders)
        .self_review_mode(crate::self_review::SelfReviewMode::from_env().unwrap_or_default())
        .skills(skills)
        .memory(memory)
        .custom_agents(custom_agents)
        .builtin_subagent_settings(builtin_subagent_settings)
        .subagent_runner(subagent_runner)
        .config(config)
        .mcp_hub(mcp_hub)
        .extensions(extensions)
        .hooks(hooks.clone());
        if capabilities.interaction == InteractionMode::Interactive {
            agent_builder = agent_builder.interaction(interaction.clone());
        }
        if let Some(session_id) = current_session_id {
            agent_builder =
                agent_builder.execution_lane(ExecutionLane::parent(session_id.to_string()));
        }
        if let Some(suffix) = system_prompt_suffix.as_deref() {
            agent_builder = agent_builder.system_prompt_suffix(suffix);
        }
        if let Some(episode_store) = episode_store {
            agent_builder = agent_builder.episode_store(episode_store);
        }
        let mut agent = agent_builder.build()?;
        if surface == SurfaceKind::Server {
            agent.use_planner_buttons();
        }
        agent.set_side_questions(crate::model_resolution::side_questions(
            registry.clone(),
            session_store.clone(),
            model_catalog.clone(),
        ));
        agent.set_context_sizes(context_sizes);
        startup.record("agent");
        agent.enable_session_checkpoints(storage.clone());
        agent.set_timing_ledger(timing.clone());
        if matches!(surface, SurfaceKind::Tui | SurfaceKind::Server) {
            agent.set_usage_limit_wait(crate::agent::UsageLimitWait::interactive());
        }
        if surface != SurfaceKind::Tui {
            agent.set_mode(AgentMode::Coding);
        }
        agent.set_prompt_estimator(prompt_estimator);
        agent.set_todo_store(todo_store.clone());
        agent.set_background_tasks(background_tasks.clone());
        agent.set_terminals(terminals.clone());
        agent.set_background_wakes(background_wakes.clone());
        agent.set_peer_bus(peer_bus.clone());
        agent.set_refresh_volatile(
            workspace_trusted
                && capabilities.volatile_context == VolatileContextMode::RefreshEachTurn,
        );

        if start == RuntimeStart::Launch && surface != SurfaceKind::HeadlessCommand {
            fire_session_start_hooks(&mut agent, &hooks).await;
        }
        startup.record("session_start_hooks");

        let run_session = run_session::RunSession::new(storage.clone(), subagents.clone());
        Ok(RuntimeCore {
            agent,
            run_session,
            storage,
            session_store,
            registry,
            model_catalog,
            todo_store,
            plan_store,
            interaction,
            active_session_id,
            background_tasks,
            terminals,
            background_wakes,
            subagents,
            subagent_model_overrides,
            permissions,
            domain_permissions,
            peer_bus,
            hooks,
            run_budget,
            commands,
        })
    }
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

fn load_skills(
    project_root: &std::path::Path,
    workspace_trusted: bool,
) -> crate::resource::skill::SharedSkillRegistry {
    if workspace_trusted {
        crate::resource::skill::shared_registry(crate::resource::skill::SkillRegistry::load(
            project_root,
        ))
    } else {
        crate::resource::skill::shared_registry_untrusted(
            crate::resource::skill::SkillRegistry::load_untrusted(project_root),
        )
    }
}

fn load_custom_agents(
    project_root: &std::path::Path,
    workspace_trusted: bool,
) -> crate::resource::agent::SharedAgentRegistry {
    if workspace_trusted {
        crate::resource::agent::shared_registry(crate::resource::agent::AgentRegistry::load(
            project_root,
        ))
    } else {
        crate::resource::agent::shared_registry_untrusted(
            crate::resource::agent::AgentRegistry::load_untrusted(project_root),
        )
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
