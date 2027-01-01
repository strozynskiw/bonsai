//! The services one runtime is made of, each set up by its own step.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Result;
use tokio::sync::Mutex;

use super::{
    RepoMapMode, RuntimeBuildRequest, RuntimeCapabilities, SandboxPreferenceMode, SubagentWakeMode,
    WaitMode, restore_interactive_sandbox_preferences,
};
use crate::background::BackgroundTaskRegistry;
use crate::config::Config;
use crate::context::ProjectContextSnapshot;
use crate::extension::status::ExtensionRegistry;
use crate::lsp::LspHub;
use crate::permissions::PermissionManager;
use crate::plan::{PlanDoc, SharedPlanStore};
use crate::startup::StartupTimer;
use crate::todo::{SharedTodoStore, TodoStore};
use crate::tool::registry_assembly::{SessionTitleToolDeps, ToolRegistryDeps};
use crate::tool::{AuthorizationLedger, ProjectInfoRuntime, ReadTracker};

/// Everything the tools and the agent share in one runtime.
pub(super) struct Services {
    pub(super) permissions: PermissionManager,
    pub(super) domain_permissions: PermissionManager,
    pub(super) workspace: Workspace,
    pub(super) todo_store: SharedTodoStore,
    pub(super) plan_store: SharedPlanStore,
    pub(super) processes: Processes,
    pub(super) subagent_model_overrides: crate::subagent::SubagentModelOverrides,
    pub(super) resources: Resources,
    pub(super) project_context: ProjectContextSnapshot,
    pub(super) project_info: Arc<ProjectInfoRuntime>,
    pub(super) peer_bus: Arc<crate::peer::PeerBus>,
    pub(super) extensions: Arc<ExtensionRegistry>,
    pub(super) mcp_hub: Arc<crate::mcp::McpHub>,
    pub(super) hooks: Arc<crate::hooks::HookEngine>,
    pub(super) episode_store: Option<crate::episode::SharedEpisodeStore>,
    deferred_mcp: Arc<crate::tool::DeferredTools>,
    ledger: AuthorizationLedger,
}

impl Services {
    pub(super) async fn start(
        request: &RuntimeBuildRequest,
        capabilities: RuntimeCapabilities,
        startup: &mut StartupTimer,
    ) -> Result<Self> {
        let storage = &request.storage;
        let project_id = storage
            .ensure_project(&request.session_project_root)
            .await?;
        let mut permissions = PermissionManager::load(storage.clone(), project_id).await?;
        let domain_permissions =
            PermissionManager::load_domains(storage.clone(), project_id).await?;
        let workspace = Workspace::open(request)?;
        startup.record("policy_and_config");

        let processes = Processes::start(request, &workspace.config, capabilities).await;
        let builtin_subagent_settings = crate::subagent::SharedBuiltinSubagentSettings::new(
            storage.load_builtin_subagent_settings().await?,
        );
        request
            .interaction
            .set_question_timeout(workspace.config.question_timeout);
        let ledger = authorization_ledger(request, &workspace.config, &processes.sandbox);

        let resources = Resources::load(
            request,
            workspace.trusted,
            project_id,
            builtin_subagent_settings,
        );
        let project_context =
            project_context(request, workspace.trusted, &resources, capabilities).await?;
        let project_info = project_info(request, workspace.trusted).await;
        let peer_bus = Arc::new(crate::peer::PeerBus::new(
            storage.clone(),
            request.active_session_id.clone(),
            request.session_project_root.clone(),
        ));
        resources.memory.attach_peer_bus(peer_bus.clone());

        let mcp_permissions = PermissionManager::load_mcp(storage.clone(), project_id).await?;
        startup.record("project_context");
        let extensions = Arc::new(ExtensionRegistry::new());
        let (mcp_hub, deferred_mcp) = start_mcp(
            request,
            &workspace.config,
            &processes.sandbox,
            mcp_permissions.clone(),
            &extensions,
            &ledger,
        )
        .await?;
        startup.record("mcp");

        let hook_permissions = PermissionManager::load_hooks(storage.clone(), project_id).await?;
        permissions.attach_extensions(mcp_permissions, hook_permissions.clone());
        request
            .interaction
            .bind_rules([permissions.clone(), domain_permissions.clone()]);
        let hooks = start_hooks(
            request,
            &workspace.config,
            &processes.sandbox,
            hook_permissions,
            &extensions,
            &ledger,
        )
        .await;

        Ok(Self {
            permissions,
            domain_permissions,
            workspace,
            todo_store: Arc::new(Mutex::new(TodoStore::new())),
            plan_store: Arc::new(Mutex::new(PlanDoc::default())),
            processes,
            subagent_model_overrides: Arc::new(StdMutex::new(HashMap::new())),
            resources,
            project_context,
            project_info,
            peer_bus,
            extensions,
            mcp_hub,
            hooks,
            episode_store: crate::episode::episodes_enabled()
                .then(crate::episode::SharedEpisodeStore::default),
            deferred_mcp,
            ledger,
        })
    }

    /// What the tool registries are built from.
    pub(super) fn tool_deps(
        &self,
        request: &RuntimeBuildRequest,
        capabilities: RuntimeCapabilities,
    ) -> ToolRegistryDeps {
        let storage = &request.storage;
        let active_session_id = &request.active_session_id;
        ToolRegistryDeps {
            project_root: request.project_root.clone(),
            config: Some(self.workspace.config.clone()),
            read_tracker: self.workspace.read_tracker.clone(),
            path_evidence: self.workspace.path_evidence.clone(),
            read_folders: self.workspace.read_folders.clone(),
            project_info_runtime: self.project_info.clone(),
            permissions: self.permissions.clone(),
            domain_permissions: self.domain_permissions.clone(),
            interaction: request.interaction.clone(),
            todo_store: self.todo_store.clone(),
            plan_store: self.plan_store.clone(),
            background_tasks: self.processes.background_tasks.clone(),
            terminals: self.processes.terminals.clone(),
            waits: match capabilities.wait_mode {
                WaitMode::Parkable => crate::tool::waits::WaitCapability::Parkable(
                    self.processes.background_wakes.clone(),
                ),
                WaitMode::Inline => crate::tool::waits::WaitCapability::Inline,
            },
            yolo_mode: request.yolo_mode.clone(),
            sandbox: self.processes.sandbox.clone(),
            workspace_locks: crate::tool::WorkspaceLockContext::new(
                request.project_root.clone(),
                storage.clone(),
                active_session_id.clone(),
            ),
            verification_scheduler: if self.workspace.trusted {
                crate::tool::VerificationSchedulerContext::new(
                    request.project_root.clone(),
                    storage.clone(),
                    active_session_id.clone(),
                )
            } else {
                crate::tool::VerificationSchedulerContext::disabled()
            },
            session_title: SessionTitleToolDeps {
                storage: storage.clone(),
                active_session_id: active_session_id.clone(),
            },
            skills: self.resources.skills.clone(),
            subagent_provider_factory: Some(crate::model_resolution::subagent_provider_factory(
                request.registry.clone(),
                request.session_store.clone(),
                Some(request.model_catalog.clone()),
                self.subagent_model_overrides.clone(),
            )),
            subagent_background_wake: capabilities.subagent_wake == SubagentWakeMode::Background,
            subagents: self.processes.subagents.clone(),
            custom_agents: self.resources.custom_agents.clone(),
            builtin_subagent_settings: self.resources.builtin_subagent_settings.clone(),
            peer_bus: Some(self.peer_bus.clone()),
            memory: Some(self.resources.memory.clone()),
            mcp_tools: Vec::new(),
            deferred_mcp: Some(self.deferred_mcp.clone()),
            extensions: self.extensions.clone(),
            hooks: self.hooks.clone(),
            authorization_ledger: self.ledger.clone(),
            episode_store: self.episode_store.clone(),
        }
    }
}

/// The project folder as this runtime may use it, and its settings.
pub(super) struct Workspace {
    pub(super) trusted: bool,
    pub(super) config: Arc<Config>,
    pub(super) read_tracker: ReadTracker,
    pub(super) read_folders: crate::tool::ReadFolders,
    pub(super) lsp_hub: Arc<LspHub>,
    path_evidence: crate::tool::PathEvidence,
}

impl Workspace {
    fn open(request: &RuntimeBuildRequest) -> Result<Self> {
        let RuntimeBuildRequest {
            storage,
            project_root,
            session_project_root,
            ..
        } = request;
        let trusted = matches!(
            request.workspace_trust.state(),
            crate::workspace_trust::WorkspaceTrust::Trusted
        );
        let path_evidence = if trusted {
            crate::tool::PathEvidence::new(project_root)?
        } else {
            crate::tool::PathEvidence::restricted(project_root)?
        };
        let read_folders = crate::tool::ReadFolders::new(
            crate::tool::SessionPlaces {
                workspace: project_root.clone(),
                project: session_project_root.clone(),
                state: storage.home_dir().to_path_buf(),
            },
            &request.add_dirs,
        )
        .map_err(|error| anyhow::anyhow!("--add-dir: {error}"))?;
        let lsp_hub =
            Arc::new(LspHub::new(project_root.clone()).with_path_evidence(path_evidence.clone()));
        if !trusted {
            tracing::warn!(
                surface = request.surface.label(),
                root = %session_project_root.display(),
                "workspace is restricted; project configuration and instructions are inert"
            );
        }
        let config = Arc::new(if trusted {
            crate::config::load(project_root, storage.home_dir())
        } else {
            crate::config::load_without_project_config(project_root, storage.home_dir())
        });
        for diagnostic in &config.diagnostics {
            tracing::warn!(%diagnostic, "config diagnostic");
        }
        Ok(Self {
            trusted,
            config,
            read_tracker: ReadTracker::new(),
            read_folders,
            lsp_hub,
            path_evidence,
        })
    }
}

/// The sandbox and the registries of what runs in it.
pub(super) struct Processes {
    pub(super) sandbox: crate::sandbox::CommandSandbox,
    pub(super) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(super) terminals: Arc<crate::terminal::TerminalRegistry>,
    pub(super) background_wakes: Arc<crate::background_wake::BackgroundWakeCoordinator>,
    pub(super) subagents: Arc<crate::subagent::SubagentRegistry>,
}

impl Processes {
    async fn start(
        request: &RuntimeBuildRequest,
        config: &Config,
        capabilities: RuntimeCapabilities,
    ) -> Self {
        let storage = &request.storage;
        let sandbox = crate::sandbox::CommandSandbox::from_config(
            crate::sandbox::detect_backend(),
            &request.project_root,
            &config.sandbox,
        );
        if capabilities.sandbox_preferences == SandboxPreferenceMode::PersistedInteractive {
            restore_interactive_sandbox_preferences(storage, config, &sandbox).await;
        }
        let background_tasks = Arc::new(BackgroundTaskRegistry::with_sandbox(sandbox.clone()));
        let terminals = Arc::new(crate::terminal::TerminalRegistry::with_sandbox(
            sandbox.clone(),
        ));
        let background_wakes = Arc::new(crate::background_wake::BackgroundWakeCoordinator::new(
            storage.clone(),
            request.active_session_id.clone(),
            background_tasks.clone(),
            terminals.clone(),
        ));
        if let Err(error) = storage.cancel_stale_background_wakes().await {
            tracing::warn!(%error, "failed to invalidate stale process-local background waits");
        }
        Self {
            sandbox,
            background_tasks,
            terminals,
            background_wakes,
            subagents: Arc::new(crate::subagent::SubagentRegistry::new()),
        }
    }
}

/// What the user and the project add to the agent, within workspace trust.
pub(super) struct Resources {
    pub(super) skills: crate::resource::skill::SharedSkillRegistry,
    pub(super) custom_agents: crate::resource::agent::SharedAgentRegistry,
    pub(super) builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings,
    pub(super) commands: crate::resource::command::SharedCommandRegistry,
    pub(super) memory: Arc<crate::memory::MemoryService>,
}

impl Resources {
    fn load(
        request: &RuntimeBuildRequest,
        trusted: bool,
        project_id: i64,
        builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings,
    ) -> Self {
        let root = &request.project_root;
        Self {
            skills: load_skills(root, trusted),
            custom_agents: load_custom_agents(root, trusted),
            builtin_subagent_settings,
            commands: crate::resource::command::SharedCommandRegistry::load(root, trusted),
            memory: Arc::new(crate::memory::MemoryService::load(
                request.storage.home_dir(),
                root,
                request.storage.clone(),
                project_id,
            )),
        }
    }
}

fn authorization_ledger(
    request: &RuntimeBuildRequest,
    config: &Config,
    sandbox: &crate::sandbox::CommandSandbox,
) -> AuthorizationLedger {
    AuthorizationLedger::new(
        request.storage.clone(),
        request.active_session_id.clone(),
        sandbox.clone(),
        request.yolo_mode.clone(),
    )
    .with_reviewer(config.approval_reviewer.as_deref().map(|model| {
        crate::model_resolution::approval_reviewer(
            request.registry.clone(),
            request.session_store.clone(),
            request.model_catalog.clone(),
            model,
        )
    }))
}

/// Whether the session works in a worktree instead of the project folder.
fn in_worktree(request: &RuntimeBuildRequest) -> bool {
    request.project_root != request.session_project_root
}

/// What the model is told about the project.
async fn project_context(
    request: &RuntimeBuildRequest,
    trusted: bool,
    resources: &Resources,
    capabilities: RuntimeCapabilities,
) -> Result<ProjectContextSnapshot> {
    let root = &request.project_root;
    let source = &request.session_project_root;
    let in_worktree = in_worktree(request);
    let skills = crate::resource::skill::snapshot(&resources.skills);
    let snapshot = if trusted && in_worktree {
        crate::context::project_context_in_worktree(root, source)
    } else if trusted {
        crate::context::project_context_snapshot(root)
    } else {
        crate::context::restricted_project_context_snapshot(root)
    };
    let mut context = snapshot
        .with_skills_index(skills.index_section())
        .with_smol_skills_index(skills.user_index_section())
        .with_agents_index(crate::tool::agents_index_section_with_settings(
            &crate::resource::agent::snapshot(&resources.custom_agents),
            &resources.builtin_subagent_settings.snapshot(),
        ))
        .with_memory_index(resources.memory.index_section());
    if in_worktree {
        context = context.with_isolated_worktree(source);
    }
    if capabilities.repo_map == RepoMapMode::Eager {
        // A cold scan parses the whole project; other sessions keep running.
        let root = root.clone();
        let map = tokio::task::spawn_blocking(move || crate::tool::build_repo_map(&root)).await?;
        context = context.with_repo_map(map);
    }
    Ok(context)
}

async fn project_info(request: &RuntimeBuildRequest, trusted: bool) -> Arc<ProjectInfoRuntime> {
    let session_store = request.session_store.lock().await;
    let provider = Some(crate::model_resolution::project_info_provider_state(
        &request.registry,
        &session_store,
    ));
    Arc::new(if trusted && in_worktree(request) {
        ProjectInfoRuntime::new(provider).in_worktree(&request.session_project_root, None)
    } else if trusted {
        ProjectInfoRuntime::new(provider)
    } else {
        ProjectInfoRuntime::restricted(provider)
    })
}

async fn start_mcp(
    request: &RuntimeBuildRequest,
    config: &Config,
    sandbox: &crate::sandbox::CommandSandbox,
    permissions: PermissionManager,
    extensions: &Arc<ExtensionRegistry>,
    ledger: &AuthorizationLedger,
) -> Result<(Arc<crate::mcp::McpHub>, Arc<crate::tool::DeferredTools>)> {
    let gate = Arc::new(crate::extension::gate::ExtensionGate::new(
        permissions,
        request.interaction.clone(),
        request.yolo_mode.clone(),
        ledger.clone(),
    ));
    let storage = &request.storage;
    let runtime = crate::mcp::McpRuntime::new(
        gate,
        extensions.clone(),
        sandbox.clone(),
        request.project_root.clone(),
        crate::session::CredentialStore::with_home(storage.home_dir()),
        storage.credential_persistence().await?.unwrap_or_default(),
    );
    Ok(crate::mcp::McpHub::start_discovery(config, runtime).await)
}

async fn start_hooks(
    request: &RuntimeBuildRequest,
    config: &Config,
    sandbox: &crate::sandbox::CommandSandbox,
    permissions: PermissionManager,
    extensions: &Arc<ExtensionRegistry>,
    ledger: &AuthorizationLedger,
) -> Arc<crate::hooks::HookEngine> {
    let llm: Arc<dyn crate::provider::Provider> = {
        let session_store = request.session_store.lock().await;
        Arc::from(crate::model_resolution::build_provider_for_optional_model(
            &request.registry,
            &session_store,
            Some(&request.model_catalog),
            Some("fast"),
        ))
    };
    let policy = crate::hooks::HookExecutionPolicy::new(
        sandbox.clone(),
        ledger.clone(),
        request.yolo_mode.clone(),
    );
    let runtime = crate::hooks::HookRuntimeDeps::new(
        request.project_root.clone(),
        permissions,
        request.interaction.clone(),
        extensions.clone(),
        policy,
    )
    .with_llm(llm);
    Arc::new(crate::hooks::HookEngine::build_with_runtime(config, runtime).await)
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
