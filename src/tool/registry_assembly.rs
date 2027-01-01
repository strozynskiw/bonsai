//! Assembles the per-profile tool registries (coding, planning, SMOL,
//! subagent) from runtime dependencies. Extracted from bootstrap so registry
//! composition evolves separately from startup wiring.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::background::BackgroundTaskRegistry;
use crate::permissions::PermissionManager;
use crate::storage::Storage;
use crate::tool::agent::{
    CheckoutAccess, CheckoutHost, CheckoutTools, Elsewhere, FolderContext, ToolPolicy,
};
use crate::tool::apply_patch::ApplyPatchTool;
use crate::tool::credential_reads::CredentialGate;
use crate::tool::exclusive::ExclusiveResources;
use crate::tool::git::GitTool;
use crate::tool::glob::GlobTool;
use crate::tool::grep::GrepTool;
use crate::tool::memory_write::MemoryWriteTool;
use crate::tool::peers::PeersTool;
use crate::tool::plan::{
    PlanFindingsTool, PlanPatchSectionTool, PlanReplaceDraftTool, PlanTasksTool,
};
use crate::tool::profile::{RegistrationStage, ToolFactoryKey, ToolProfile, descriptors_for};
use crate::tool::question::QuestionTool;
use crate::tool::recall::RecallTool;
use crate::tool::set_session_title::SetSessionTitleTool;
use crate::tool::skill::SkillTool;
use crate::tool::start_new_plan::StartNewPlanTool;
use crate::tool::symbol_search::SymbolSearchTool;
use crate::tool::tasks::TasksTool;
use crate::tool::terminal::TerminalTool;
use crate::tool::todo_write::TodoWriteTool;
use crate::tool::websearch::WebSearchTool;
use crate::tool::write_scope::WriteScope;
use crate::tool::{
    ActionPolicy, AgentTool, BashExecutionPolicy, BashRuntimeDeps, BashTool, EditTool,
    ProjectInfoRuntime, ProjectInfoTool, ReadRegionTool, ReadSymbolTool, ReadTool, ReadTracker,
    SharedActiveSessionId, SubagentRunner, SubagentToolRegistryFactory, Tool, ToolRegistry,
    WriteTool,
};

pub(crate) struct ToolRegistryDeps {
    pub(crate) project_root: std::path::PathBuf,
    /// The project's settings. `None` in evals: subagents get no worktrees
    /// there and commands share no exclusive resources.
    pub(crate) config: Option<Arc<crate::config::Config>>,
    pub(crate) read_tracker: ReadTracker,
    pub(crate) path_evidence: crate::tool::PathEvidence,
    pub(crate) read_folders: crate::tool::ReadFolders,
    pub(crate) project_info_runtime: Arc<ProjectInfoRuntime>,
    pub(crate) permissions: PermissionManager,
    /// Per-domain allowlist for the WebFetch tool. A separate manager from
    /// `permissions` (different `kind` namespace), so bash and domain rules never
    /// match each other.
    pub(crate) domain_permissions: PermissionManager,
    pub(crate) interaction: Arc<crate::interaction::InteractionService>,
    pub(crate) todo_store: crate::todo::SharedTodoStore,
    pub(crate) plan_store: crate::plan::SharedPlanStore,
    pub(crate) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(crate) terminals: Arc<crate::terminal::TerminalRegistry>,
    pub(crate) waits: super::waits::WaitCapability,
    pub(crate) yolo_mode: crate::yolo::YoloMode,
    pub(crate) sandbox: crate::sandbox::CommandSandbox,
    pub(crate) workspace_locks: crate::tool::WorkspaceLockContext,
    /// Cross-process verification scheduler. `disabled` keeps every Bash tool on
    /// the ordinary execution path.
    pub(crate) verification_scheduler: crate::tool::VerificationSchedulerContext,
    pub(crate) session_title: SessionTitleToolDeps,
    pub(crate) skills: crate::resource::skill::SharedSkillRegistry,
    /// Provider factory for nested subagents. `None` disables the `agent`
    /// tool (e.g. in evals), so no subagents are spawnable there.
    pub(crate) subagent_provider_factory: Option<crate::tool::SubagentProviderFactory>,
    /// Whether this session has a background wake path that drains completed
    /// detached subagents back into the parent agent.
    pub(crate) subagent_background_wake: bool,
    /// Live registry of subagent runs, shared with the `/subagents` view.
    pub(crate) subagents: Arc<crate::subagent::SubagentRegistry>,
    /// User-defined custom agents, shared with the `agent` tool.
    pub(crate) custom_agents: crate::resource::agent::SharedAgentRegistry,
    /// Durable settings for compiled delegated subagents, shared with every
    /// agent-tool instance and the interactive editor.
    pub(crate) builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings,
    /// Inter-agent communication bus (peers P2). `None` disables the `peers`
    /// tool (evals stay deterministic; no peer surface exists there).
    pub(crate) peer_bus: Option<Arc<crate::peer::PeerBus>>,
    /// Persistent memory. `None` disables the `memory_write` tool
    /// (evals stay deterministic and never touch the user's memory stores).
    pub(crate) memory: Option<Arc<crate::memory::MemoryService>>,
    /// Discovered MCP tools, already connected — registration only
    /// needs the collision guard, not another round-trip. Empty in evals.
    pub(crate) deferred_mcp: Option<Arc<super::DeferredTools>>,
    pub(crate) mcp_tools: Vec<Arc<crate::mcp::McpTool>>,
    /// Shared extension status store, for the collision-degrade path
    /// and later `/mcp`/`/hooks` commands.
    pub(crate) extensions: Arc<crate::extension::status::ExtensionRegistry>,
    /// The hooks engine, for bash and the file-mutation tools.
    pub(crate) hooks: Arc<crate::hooks::HookEngine>,
    pub(crate) authorization_ledger: crate::tool::AuthorizationLedger,
    /// Episode ledger for the `recall` tool. `Some` only when the episodes
    /// feature is on for this session; `None` keeps every registry tail
    /// byte-identical to the pre-episodes wire arrays.
    pub(crate) episode_store: Option<crate::episode::SharedEpisodeStore>,
}

/// The shared instances of the read-only exploration core — the tools every
/// registry (coding, planning, subagent) offers. `project_info`/`read`/`grep`
/// are NOT here: they bind a read tracker / info runtime, so each registry
/// supplies its own instances to [`ReadOnlyCore::insert_into`].
struct ReadOnlyCore {
    glob: Arc<GlobTool>,
    symbol: Arc<SymbolSearchTool>,
    git: Arc<GitTool>,
}

#[derive(Clone, Default)]
struct ToolInstances {
    tools: HashMap<ToolFactoryKey, Arc<dyn Tool>>,
}

impl ToolInstances {
    fn insert(&mut self, key: ToolFactoryKey, tool: Arc<dyn Tool>) {
        let previous = self.tools.insert(key, tool);
        assert!(
            previous.is_none(),
            "duplicate tool factory binding: {key:?}"
        );
    }

    fn get(&self, key: ToolFactoryKey) -> Option<Arc<dyn Tool>> {
        self.tools.get(&key).cloned()
    }

    fn register_stage(
        &self,
        registry: &mut ToolRegistry,
        profile: ToolProfile,
        stage: RegistrationStage,
    ) {
        for descriptor in descriptors_for(profile, stage) {
            let Some(tool) = self.tools.get(&descriptor.factory) else {
                assert!(
                    descriptor.optional(profile),
                    "missing required {profile:?} tool binding: {} ({:?})",
                    descriptor.name,
                    descriptor.factory
                );
                continue;
            };
            assert_eq!(tool.name(), descriptor.name);
            assert_eq!(tool.effect_policy(), descriptor.effect);
            assert_eq!(tool.parallel_policy(), descriptor.parallel);
            registry.register(tool.clone());
        }
    }
}

/// Bind all tracked reads to a single lane and its workspace. The parent
/// profiles share these instances, while each child gets fresh evidence.
struct TrackedReads {
    read: Arc<dyn Tool>,
    region: Arc<dyn Tool>,
    symbol: Arc<dyn Tool>,
    grep: Arc<dyn Tool>,
}

impl TrackedReads {
    fn new(
        root: &Path,
        tracker: &ReadTracker,
        evidence: &super::PathEvidence,
        folders: &super::ReadFolders,
        policy: &ActionPolicy,
    ) -> Self {
        let gate = CredentialGate::new(policy.clone());
        Self {
            read: Arc::new(
                ReadTool::new(root.to_owned(), tracker.clone())
                    .with_path_evidence(evidence.clone())
                    .with_folders(folders.clone())
                    .with_credential_gate(gate.clone()),
            ),
            region: Arc::new(
                ReadRegionTool::new(root.to_owned(), tracker.clone())
                    .with_path_evidence(evidence.clone())
                    .with_folders(folders.clone())
                    .with_credential_gate(gate.clone()),
            ),
            symbol: Arc::new(
                ReadSymbolTool::new(root.to_owned(), tracker.clone())
                    .with_path_evidence(evidence.clone())
                    .with_folders(folders.clone())
                    .with_credential_gate(gate.clone()),
            ),
            grep: Arc::new(
                GrepTool::new(root.to_owned(), tracker.clone())
                    .with_path_evidence(evidence.clone())
                    .with_folders(folders.clone())
                    .with_credential_gate(gate.clone()),
            ),
        }
    }
}

impl ReadOnlyCore {
    fn insert_into(
        &self,
        instances: &mut ToolInstances,
        project_info: Arc<dyn Tool>,
        reads: TrackedReads,
    ) {
        instances.insert(ToolFactoryKey::ProjectInfo, project_info);
        instances.insert(ToolFactoryKey::Read, reads.read);
        instances.insert(ToolFactoryKey::Glob, self.glob.clone());
        instances.insert(ToolFactoryKey::Grep, reads.grep);
        instances.insert(ToolFactoryKey::SymbolSearch, self.symbol.clone());
        instances.insert(ToolFactoryKey::Git, self.git.clone());
        instances.insert(ToolFactoryKey::ReadRegion, reads.region);
        instances.insert(ToolFactoryKey::ReadSymbol, reads.symbol);
    }
}

/// Shared policy and resources for file mutations across registries.
/// Each lane supplies its own read tracker.
struct MutationTools<'a> {
    project_root: &'a Path,
    yolo_mode: &'a crate::yolo::YoloMode,
    hooks: &'a Arc<crate::hooks::HookEngine>,
    workspace_locks: &'a crate::tool::WorkspaceLockContext,
    action_policy: &'a ActionPolicy,
    memory: Option<&'a Arc<crate::memory::MemoryService>>,
}
impl MutationTools<'_> {
    fn insert(&self, instances: &mut ToolInstances, read_tracker: &ReadTracker) {
        let Self {
            project_root,
            yolo_mode,
            hooks,
            workspace_locks,
            action_policy,
            memory,
        } = *self;
        instances.insert(
            ToolFactoryKey::Write,
            Arc::new(
                WriteTool::with_hooks_and_locks(
                    project_root.to_path_buf(),
                    read_tracker.clone(),
                    yolo_mode.clone(),
                    hooks.clone(),
                    workspace_locks.clone(),
                    action_policy.clone(),
                )
                .with_memory(memory.cloned()),
            ),
        );
        instances.insert(
            ToolFactoryKey::ApplyPatch,
            Arc::new(
                ApplyPatchTool::with_hooks_and_locks(
                    project_root.to_path_buf(),
                    read_tracker.clone(),
                    yolo_mode.clone(),
                    hooks.clone(),
                    workspace_locks.clone(),
                    action_policy.clone(),
                )
                .with_memory(memory.cloned()),
            ),
        );
        instances.insert(
            ToolFactoryKey::Edit,
            Arc::new(
                EditTool::with_hooks_and_locks(
                    project_root.to_path_buf(),
                    read_tracker.clone(),
                    yolo_mode.clone(),
                    hooks.clone(),
                    workspace_locks.clone(),
                    action_policy.clone(),
                )
                .with_memory(memory.cloned()),
            ),
        );
    }
}

/// The plan-canvas mutation tools, planning-registry only. `session_title` is
/// threaded in so `plan_replace_draft` can mirror the new title onto the active
/// session; it's cloned out before `SetSessionTitleTool` is built above so the
/// same storage and active-session handle are reused.
fn insert_plan_tools(
    instances: &mut ToolInstances,
    plan_store: crate::plan::SharedPlanStore,
    session_title: SessionTitleToolDeps,
) {
    instances.insert(
        ToolFactoryKey::PlanReplaceDraft,
        Arc::new(PlanReplaceDraftTool::new(
            plan_store.clone(),
            session_title.storage.clone(),
            session_title.active_session_id,
        )),
    );
    instances.insert(
        ToolFactoryKey::PlanPatchSection,
        Arc::new(PlanPatchSectionTool::new(plan_store.clone())),
    );
    instances.insert(
        ToolFactoryKey::PlanTasks,
        Arc::new(PlanTasksTool::new(plan_store.clone())),
    );
    instances.insert(
        ToolFactoryKey::PlanFindings,
        Arc::new(PlanFindingsTool::new(plan_store)),
    );
}

pub(crate) fn build_tool_registries(
    deps: ToolRegistryDeps,
) -> (
    Arc<ToolRegistry>,
    Arc<ToolRegistry>,
    Arc<ToolRegistry>,
    Option<SubagentRunner>,
) {
    let ToolRegistryDeps {
        project_root,
        config,
        read_tracker,
        path_evidence,
        read_folders,
        project_info_runtime,
        permissions,
        domain_permissions,
        interaction,
        todo_store,
        plan_store,
        background_tasks,
        terminals,
        waits,
        yolo_mode,
        sandbox,
        workspace_locks,
        verification_scheduler,
        session_title,
        skills,
        subagent_provider_factory,
        subagent_background_wake,
        subagents,
        custom_agents,
        builtin_subagent_settings,
        peer_bus,
        memory,
        mcp_tools,
        deferred_mcp,
        extensions,
        hooks,
        authorization_ledger,
        episode_store,
    } = deps;

    let exclusive = config
        .as_ref()
        .map(|config| {
            ExclusiveResources::new(
                session_title.storage.home_dir(),
                project_root.clone(),
                &config.worktree,
            )
        })
        .unwrap_or_default();
    let action_policy = ActionPolicy::with_ledger(
        permissions.clone(),
        interaction.clone(),
        yolo_mode.clone(),
        authorization_ledger.clone(),
    );
    let reads = TrackedReads::new(
        &project_root,
        &read_tracker,
        &path_evidence,
        &read_folders,
        &action_policy,
    );
    let skill_tool = Arc::new(SkillTool::new(skills.clone()));
    let project_info_tool = Arc::new(ProjectInfoTool::new(
        project_root.clone(),
        project_info_runtime.clone(),
    ));
    let core = ReadOnlyCore {
        glob: Arc::new(
            GlobTool::new(project_root.clone())
                .with_path_evidence(path_evidence.clone())
                .with_folders(read_folders.clone()),
        ),
        symbol: Arc::new(
            SymbolSearchTool::new(project_root.clone())
                .with_path_evidence(path_evidence.clone())
                .with_folders(read_folders.clone()),
        ),
        git: Arc::new(
            if path_evidence.allows_git_inspection() {
                GitTool::new(project_root.clone())
            } else {
                GitTool::restricted(project_root.clone())
            }
            .with_credential_gate(CredentialGate::new(action_policy.clone())),
        ),
    };
    let question_tool = Arc::new(QuestionTool::new(interaction.clone()));
    let terminal_tool = Arc::new(TerminalTool::new(
        terminals.clone(),
        action_policy.clone(),
        waits.clone(),
    ));
    // WebFetch: one shared instance across the coding/planning/subagent
    // registries so the per-domain allowlist is consistent wherever it's granted.
    let webfetch_tool = Arc::new(crate::tool::WebFetchTool::new(
        domain_permissions,
        interaction.clone(),
        yolo_mode.clone(),
        sandbox.clone(),
        authorization_ledger.clone(),
    ));
    let websearch_tool = Arc::new(WebSearchTool::new(webfetch_tool.clone()));

    let mutation_tools = MutationTools {
        project_root: &project_root,
        yolo_mode: &yolo_mode,
        hooks: &hooks,
        workspace_locks: &workspace_locks,
        action_policy: &action_policy,
        memory: memory.as_ref(),
    };
    // The `agent` tool runs nested subagents. Built-ins use a read-only
    // subset and custom agents scope from the grantable template registry. Both
    // omit the `agent` tool itself, so a subagent cannot spawn subagents.
    let subagent_runner = subagent_provider_factory.map(|provider_factory| {
        let subagent_read_tracker = ReadTracker::new();
        // A separate project_info runtime, so a subagent's `project_info`
        // advertises its own read-only toolset rather than the parent's
        // (which includes write/edit/bash/agent the subagent does not have).
        let subagent_info_runtime = Arc::new(project_info_runtime.fork(None));
        // Read-only tools that must bind the subagent's *own* read tracker /
        // project-info runtime (the rest are shared clones of the parent's).
        let sub_project_info: Arc<dyn Tool> = Arc::new(ProjectInfoTool::new(
            project_root.clone(),
            subagent_info_runtime.clone(),
        ));
        let sub_reads = TrackedReads::new(
            &project_root,
            &subagent_read_tracker,
            &path_evidence,
            &read_folders,
            &action_policy,
        );
        // The read-only set built-in subagents run with (and a custom agent's
        // default when it declares no `tools:`).
        let mut subagent_instances = ToolInstances::default();
        core.insert_into(&mut subagent_instances, sub_project_info, sub_reads);
        subagent_instances.insert(ToolFactoryKey::Skill, skill_tool.clone());
        subagent_instances.insert(ToolFactoryKey::Question, question_tool.clone());
        // The full grantable set a *custom* subagent's `tools:` scopes from:
        // the read-only set plus mutating tools and web fetch. These template
        // tools supply names/schemas for scoping;
        // the runner replaces tracker-bound tools with fresh instances for each
        // nested run before execution.
        let mut full_sub_instances = subagent_instances.clone();
        mutation_tools.insert(&mut full_sub_instances, &subagent_read_tracker);
        full_sub_instances.insert(
            ToolFactoryKey::Bash,
            Arc::new(BashTool::from_runtime(BashRuntimeDeps::new(
                project_root.clone(),
                permissions.clone(),
                subagent_read_tracker.clone(),
                interaction.clone(),
                background_tasks.clone(),
                terminals.clone(),
                BashExecutionPolicy::new(
                    yolo_mode.clone(),
                    sandbox.clone(),
                    hooks.clone(),
                    authorization_ledger.clone(),
                )
                .with_verification_scheduler(verification_scheduler.clone())
                .with_exclusive(exclusive.clone()),
            ))),
        );
        full_sub_instances.insert(ToolFactoryKey::Terminal, terminal_tool.clone());
        full_sub_instances.insert(ToolFactoryKey::WebFetch, webfetch_tool.clone());
        let mut subagent_registry = ToolRegistry::new();
        subagent_registry.set_authorization_ledger(authorization_ledger.clone());
        subagent_instances.register_stage(
            &mut subagent_registry,
            ToolProfile::BuiltinSubagent,
            RegistrationStage::Standard,
        );
        let mut full_sub_registry = ToolRegistry::new();
        full_sub_registry.set_authorization_ledger(authorization_ledger.clone());
        full_sub_instances.register_stage(
            &mut full_sub_registry,
            ToolProfile::CustomSubagent,
            RegistrationStage::Standard,
        );
        // MCP effects are not an enforced read-only contract. Keep built-ins
        // and unscoped custom agents read-only; explicit custom tool grants may
        // opt into MCP through the full registry and retain the ExtensionGate.
        crate::mcp::register_mcp_tools(&mut full_sub_registry, &mcp_tools, &extensions);
        if let Some(deferred) = &deferred_mcp {
            full_sub_registry.set_deferred_tools(deferred.clone());
        }
        let run_deps = SubagentToolRunDeps {
            place: Place::Project,
            exclusive: exclusive.clone(),
            path_evidence: path_evidence.clone(),
            read_folders: read_folders.clone(),
            skills: None,
            project_root: project_root.clone(),
            permissions: permissions.clone(),
            interaction: interaction.clone(),
            background_tasks: background_tasks.clone(),
            terminals: terminals.clone(),
            yolo_mode: yolo_mode.clone(),
            sandbox: sandbox.clone(),
            hooks: hooks.clone(),
            workspace_locks: workspace_locks.clone(),
            authorization_ledger: authorization_ledger.clone(),
            memory: memory.clone(),
        };
        let registry_factory = subagent_tool_registry_factory(run_deps.clone());
        let runner = SubagentRunner::new_with_registry_factory(
            provider_factory,
            Arc::new(subagent_registry),
            Arc::new(full_sub_registry),
            registry_factory,
            subagent_info_runtime,
            subagents.clone(),
            project_root.clone(),
        )
        .skills(skills.clone())
        .read_folders(read_folders.clone())
        .policy(ToolPolicy {
            yolo_mode: yolo_mode.clone(),
            sandbox: sandbox.clone(),
            interaction: interaction.clone(),
        });
        let runner = match config {
            Some(config) => runner.with_checkouts(CheckoutHost::new(
                session_title.storage.clone(),
                session_title.active_session_id.clone(),
                config,
                {
                    let run_deps = run_deps.clone();
                    Arc::new(move |access| run_deps.for_checkout(access))
                },
                {
                    let storage = session_title.storage.clone();
                    Arc::new(move |folder| {
                        let (run_deps, storage) = (run_deps.clone(), storage.clone());
                        Box::pin(async move { run_deps.for_folder(&storage, folder).await })
                    })
                },
            )),
            None => runner,
        };
        if subagent_background_wake {
            runner.with_background_wake()
        } else {
            runner
        }
    });
    // The same runner backs the `agent` tool and the parent's self-review pass,
    // so both share one `/subagents` registry and concurrency cap. `agent` is
    // the single delegation tool in the schema; models that reach for the
    // Claude-style `task` name land on it via the registry's dispatch alias
    // instead of a second identical schema entry.
    let agent_tool = subagent_runner.clone().map(|runner| {
        Arc::new(AgentTool::new_with_settings(
            runner,
            custom_agents.clone(),
            builtin_subagent_settings.clone(),
        ))
    });

    let bash_tool = Arc::new(
        BashTool::from_runtime(BashRuntimeDeps::new(
            project_root.clone(),
            permissions,
            read_tracker.clone(),
            interaction.clone(),
            background_tasks.clone(),
            terminals.clone(),
            BashExecutionPolicy::new(
                yolo_mode.clone(),
                sandbox.clone(),
                hooks.clone(),
                authorization_ledger.clone(),
            )
            .with_verification_scheduler(verification_scheduler)
            .with_exclusive(exclusive),
        ))
        .with_scoped_http(webfetch_tool.clone()),
    );
    let mut coding_instances = ToolInstances::default();
    coding_instances.insert(ToolFactoryKey::Read, reads.read.clone());
    mutation_tools.insert(&mut coding_instances, &read_tracker);
    coding_instances.insert(ToolFactoryKey::Bash, bash_tool.clone());
    coding_instances.insert(ToolFactoryKey::Terminal, terminal_tool.clone());
    coding_instances.insert(ToolFactoryKey::Glob, core.glob.clone());
    coding_instances.insert(ToolFactoryKey::Grep, reads.grep.clone());
    coding_instances.insert(ToolFactoryKey::Skill, skill_tool.clone());
    coding_instances.insert(
        ToolFactoryKey::StartNewPlan,
        Arc::new(StartNewPlanTool::new(interaction.clone())),
    );
    if let Some(agent_tool) = &agent_tool {
        coding_instances.insert(ToolFactoryKey::Agent, agent_tool.clone());
    }
    let todo_write_tool = Arc::new(TodoWriteTool::new(todo_store));
    coding_instances.insert(ToolFactoryKey::TodoWrite, todo_write_tool.clone());
    let set_session_title_tool = Arc::new(SetSessionTitleTool::new(
        session_title.storage.clone(),
        session_title.active_session_id.clone(),
    ));
    coding_instances.insert(
        ToolFactoryKey::SetSessionTitle,
        set_session_title_tool.clone(),
    );
    coding_instances.insert(
        ToolFactoryKey::Tasks,
        Arc::new(TasksTool::with_subagents_and_terminals(
            background_tasks.clone(),
            subagents.clone(),
            terminals.clone(),
            waits.clone(),
        )),
    );
    // Inter-agent messaging (peers P2): coding only — planning/review are
    // read-only surfaces, subagents stay off the bus, and eval passes `None`.
    if let Some(peer_bus) = &peer_bus {
        coding_instances.insert(
            ToolFactoryKey::Peers,
            Arc::new(PeersTool::new(peer_bus.clone(), waits.can_park())),
        );
    }
    coding_instances.insert(ToolFactoryKey::Question, question_tool);
    // Memory capture: one shared instance for the two write surfaces,
    // coding and planning. Appended last in each so the existing tool arrays
    // stay byte-stable for prompt caching. Ungated like `todowrite` (confined
    // to the two memory dirs; the rendered diff is the transparency).
    let memory_write_tool = memory
        .as_ref()
        .map(|memory| Arc::new(MemoryWriteTool::new(memory.clone())));
    if let Some(memory_write_tool) = &memory_write_tool {
        coding_instances.insert(ToolFactoryKey::MemoryWrite, memory_write_tool.clone());
    }
    // WebFetch: appended last so the existing tool array stays byte-stable
    // for prompt caching. Not in SMOL (kept tiny).
    coding_instances.insert(ToolFactoryKey::WebFetch, webfetch_tool.clone());
    // WebSearch follows WebFetch so existing prompt prefixes remain stable. It
    // shares WebFetch's network authorization and never enters SMOL.
    if websearch_tool.is_configured() {
        coding_instances.insert(ToolFactoryKey::WebSearch, websearch_tool.clone());
    }
    let recall_tool = episode_store.as_ref().map(|episode_store| {
        Arc::new(RecallTool::new(
            episode_store.clone(),
            session_title.storage.clone(),
            session_title.active_session_id.clone(),
        ))
    });
    if let Some(recall_tool) = &recall_tool {
        coding_instances.insert(ToolFactoryKey::Recall, recall_tool.clone());
    }
    let mut coding = ToolRegistry::new();
    coding.set_authorization_ledger(authorization_ledger.clone());
    coding_instances.register_stage(
        &mut coding,
        ToolProfile::Coding,
        RegistrationStage::Standard,
    );
    // MCP tools: appended after the built-in web tools, in the (server, tool) sorted
    // order `McpHub::connect_and_discover` already produced — the next
    // byte-stable seam, ahead of any `AfterExtensions` registration (episode
    // recall) so that tail keeps its own stability. Every agent profile
    // registers them (see the planning, SMOL and subagent registries above) so
    // no agent is missing an extension surface the parent has. A wire-name
    // collision degrades that server visibly instead of shadowing the builtin.
    crate::mcp::register_mcp_tools(&mut coding, &mcp_tools, &extensions);
    if let Some(deferred) = &deferred_mcp {
        coding.set_deferred_tools(deferred.clone());
    }
    // Episode recall: appended after every
    // existing builtin/MCP registration so the disabled path preserves the
    // existing tool arrays byte-for-byte. Deliberately absent from SMOL and
    // the subagent registries in v1.
    coding_instances.register_stage(
        &mut coding,
        ToolProfile::Coding,
        RegistrationStage::AfterExtensions,
    );
    let mut smol_instances = ToolInstances::default();
    // read/write/edit are the same instances the coding registry binds, so
    // SMOL mutations share the coding read tracker, hooks, and action policy;
    // exact-string edits replace the fragile scripted-sed rewrites small
    // models were previously steered toward.
    smol_instances.insert(ToolFactoryKey::Read, reads.read.clone());
    for key in [ToolFactoryKey::Write, ToolFactoryKey::Edit] {
        let tool = coding_instances
            .get(key)
            .expect("coding instances bind write/edit");
        smol_instances.insert(key, tool);
    }
    smol_instances.insert(
        ToolFactoryKey::Bash,
        Arc::new(
            bash_tool.with_shared_session_and_output_budget(crate::tool::BashOutputBudget::smol()),
        ),
    );
    smol_instances.insert(ToolFactoryKey::Terminal, terminal_tool.clone());
    smol_instances.insert(ToolFactoryKey::TodoWrite, todo_write_tool);
    smol_instances.insert(ToolFactoryKey::SetSessionTitle, set_session_title_tool);
    if crate::resource::skill::snapshot(&skills).has_user_skills() {
        smol_instances.insert(ToolFactoryKey::Skill, skill_tool.clone());
    }
    let mut smol = ToolRegistry::new();
    smol.set_authorization_ledger(authorization_ledger.clone());
    smol_instances.register_stage(&mut smol, ToolProfile::Smol, RegistrationStage::Standard);
    crate::mcp::register_mcp_tools(&mut smol, &mcp_tools, &extensions);
    if let Some(deferred) = &deferred_mcp {
        smol.set_deferred_tools(deferred.clone());
    }

    let mut planning_instances = ToolInstances::default();
    core.insert_into(&mut planning_instances, project_info_tool, reads);
    planning_instances.insert(ToolFactoryKey::Bash, Arc::new(bash_tool.for_planning()));
    planning_instances.insert(
        ToolFactoryKey::Question,
        Arc::new(QuestionTool::new(interaction.clone()).waiting()),
    );
    planning_instances.insert(ToolFactoryKey::Skill, skill_tool);
    if let Some(agent_tool) = agent_tool {
        planning_instances.insert(ToolFactoryKey::Agent, agent_tool);
    }
    insert_plan_tools(&mut planning_instances, plan_store, session_title);
    #[cfg(unix)]
    planning_instances.insert(
        ToolFactoryKey::ReadDocs,
        Arc::new(super::read_docs::ReadDocsTool),
    );
    planning_instances.insert(ToolFactoryKey::WebFetch, webfetch_tool);
    if websearch_tool.is_configured() {
        planning_instances.insert(ToolFactoryKey::WebSearch, websearch_tool);
    }
    if let Some(memory_write_tool) = memory_write_tool {
        planning_instances.insert(ToolFactoryKey::MemoryWrite, memory_write_tool);
    }
    if let Some(recall_tool) = recall_tool {
        planning_instances.insert(ToolFactoryKey::Recall, recall_tool);
    }
    let mut planning = ToolRegistry::new();
    planning.set_authorization_ledger(authorization_ledger.clone());
    planning_instances.register_stage(
        &mut planning,
        ToolProfile::Planning,
        RegistrationStage::Standard,
    );
    crate::mcp::register_mcp_tools(&mut planning, &mcp_tools, &extensions);
    if let Some(deferred) = &deferred_mcp {
        planning.set_deferred_tools(deferred.clone());
    }
    planning_instances.register_stage(
        &mut planning,
        ToolProfile::Planning,
        RegistrationStage::AfterExtensions,
    );

    (
        Arc::new(coding),
        Arc::new(planning),
        Arc::new(smol),
        subagent_runner,
    )
}

/// Whether a subagent's tool can be bound to another checkout of the project.
/// External tools cannot: nobody knows which files they use.
pub(crate) fn works_in_checkout(name: &str) -> bool {
    super::profile::descriptor_for(ToolProfile::CustomSubagent, name).is_some()
}

/// Where a subagent's tools work.
#[derive(Debug, Clone)]
enum Place {
    /// The project folder. Tools without state of their own are the parent's.
    Project,
    /// A checkout of its own, where only these files may be written.
    Checkout { paths: Option<Arc<WriteScope>> },
}

#[derive(Clone)]
struct SubagentToolRunDeps {
    place: Place,
    exclusive: ExclusiveResources,
    path_evidence: super::PathEvidence,
    read_folders: super::ReadFolders,
    /// The skills of another folder. The project's are in the parent's tool.
    skills: Option<crate::resource::skill::SharedSkillRegistry>,
    project_root: PathBuf,
    permissions: PermissionManager,
    interaction: Arc<crate::interaction::InteractionService>,
    background_tasks: Arc<BackgroundTaskRegistry>,
    terminals: Arc<crate::terminal::TerminalRegistry>,
    yolo_mode: crate::yolo::YoloMode,
    sandbox: crate::sandbox::CommandSandbox,
    hooks: Arc<crate::hooks::HookEngine>,
    workspace_locks: crate::tool::WorkspaceLockContext,
    authorization_ledger: crate::tool::AuthorizationLedger,
    memory: Option<Arc<crate::memory::MemoryService>>,
}

impl SubagentToolRunDeps {
    /// The same tools for work in a checkout: nothing they start, read or
    /// write is shared with the project folder.
    fn for_checkout(&self, access: CheckoutAccess) -> CheckoutTools {
        let CheckoutAccess {
            reads,
            root,
            build,
            environment,
            paths,
        } = access;
        let sandbox = self
            .sandbox
            .for_checkout(&root, build.as_deref(), environment);
        let background_tasks = Arc::new(BackgroundTaskRegistry::with_sandbox(sandbox.clone()));
        let terminals = Arc::new(crate::terminal::TerminalRegistry::with_sandbox(
            sandbox.clone(),
        ));
        let deps = Self {
            place: Place::Checkout { paths },
            read_folders: match reads {
                super::agent::ReadScope::Session => self.read_folders.clone(),
                super::agent::ReadScope::Checkout => super::ReadFolders::default(),
            },
            hooks: Arc::new(self.hooks.for_checkout(root.clone(), sandbox.clone())),
            workspace_locks: crate::tool::WorkspaceLockContext::disabled(root.clone()),
            project_root: root,
            background_tasks: background_tasks.clone(),
            terminals: terminals.clone(),
            sandbox: sandbox.clone(),
            memory: None,
            ..self.clone()
        };
        CheckoutTools {
            memory: self
                .memory
                .as_ref()
                .map(|memory| Arc::new(memory.for_task(&self.project_root))),
            registry_factory: subagent_tool_registry_factory(deps),
            background_tasks,
            terminals,
            sandbox,
        }
    }

    /// The same tools for tasks in another folder that the user opened and
    /// trusts. Settings, approvals, hooks and skills are that folder's own.
    async fn for_folder(&self, storage: &Storage, root: PathBuf) -> anyhow::Result<Elsewhere> {
        let project = storage.ensure_project(&root).await?;
        let config = Arc::new(crate::config::load(&root, storage.home_dir()));
        let sandbox = self.sandbox.for_project(&root, &config.sandbox);
        let hooks = self
            .hooks
            .for_project(
                root.clone(),
                &config,
                PermissionManager::load_hooks(storage.clone(), project).await?,
                self.interaction.clone(),
                sandbox.clone(),
            )
            .await;
        let context = FolderContext {
            root: root.clone(),
            skills: crate::resource::skill::shared_registry(
                crate::resource::skill::SkillRegistry::load(&root),
            ),
            read_folders: self.read_folders.seen_from(&root),
        };
        let deps = Self {
            memory: self
                .memory
                .as_ref()
                .map(|memory| Arc::new(memory.for_project(&root, project))),
            read_folders: context.read_folders.clone(),
            skills: Some(context.skills.clone()),
            permissions: PermissionManager::load(storage.clone(), project).await?,
            project_root: root,
            sandbox,
            hooks: Arc::new(hooks),
            ..self.clone()
        };
        Ok(Elsewhere {
            config,
            tools: Arc::new(move |access| deps.for_checkout(access)),
            context,
        })
    }

    fn registry_for_run(
        &self,
        source: &ToolRegistry,
        runtime: Arc<ProjectInfoRuntime>,
        read_tracker: ReadTracker,
    ) -> anyhow::Result<Arc<ToolRegistry>> {
        let evidence = self.path_evidence.fork_for_root(&self.project_root)?;
        let reads = TrackedReads::new(
            &self.project_root,
            &read_tracker,
            &evidence,
            &self.read_folders,
            &self.action_policy(),
        );
        let own = matches!(self.place, Place::Checkout { .. })
            .then(|| self.checkout_tools(&evidence))
            .unwrap_or_default();
        let mut isolated = ToolRegistry::new();
        isolated.set_authorization_ledger(self.authorization_ledger.clone());
        for name in source.names() {
            isolated.register(self.tool_for_run(
                &name,
                &reads,
                &own,
                source,
                runtime.clone(),
                read_tracker.clone(),
            )?);
        }
        Ok(Arc::new(isolated))
    }

    /// Tools the project's subagents take from the parent, bound to this
    /// checkout.
    fn checkout_tools(&self, evidence: &super::PathEvidence) -> ToolInstances {
        let root = &self.project_root;
        let git = if evidence.allows_git_inspection() {
            GitTool::new(root.clone())
        } else {
            GitTool::restricted(root.clone())
        };
        let mut tools = ToolInstances::default();
        tools.insert(
            ToolFactoryKey::Glob,
            Arc::new(
                GlobTool::new(root.clone())
                    .with_path_evidence(evidence.clone())
                    .with_folders(self.read_folders.clone()),
            ),
        );
        tools.insert(
            ToolFactoryKey::SymbolSearch,
            Arc::new(
                SymbolSearchTool::new(root.clone())
                    .with_path_evidence(evidence.clone())
                    .with_folders(self.read_folders.clone()),
            ),
        );
        tools.insert(
            ToolFactoryKey::Git,
            Arc::new(git.with_credential_gate(CredentialGate::new(self.action_policy()))),
        );
        tools.insert(
            ToolFactoryKey::Terminal,
            Arc::new(TerminalTool::new(
                self.terminals.clone(),
                self.action_policy(),
                super::waits::WaitCapability::Inline,
            )),
        );
        if let Some(skills) = &self.skills {
            tools.insert(
                ToolFactoryKey::Skill,
                Arc::new(SkillTool::new(skills.clone())),
            );
        }
        tools
    }

    fn tool_for_run(
        &self,
        name: &str,
        reads: &TrackedReads,
        own: &ToolInstances,
        source: &ToolRegistry,
        runtime: Arc<ProjectInfoRuntime>,
        read_tracker: ReadTracker,
    ) -> anyhow::Result<Arc<dyn Tool>> {
        use ToolFactoryKey as Key;
        let key =
            super::profile::descriptor_for(ToolProfile::CustomSubagent, name).map(|d| d.factory);
        let tool: Arc<dyn Tool> = match key {
            Some(Key::ProjectInfo) => {
                Arc::new(ProjectInfoTool::new(self.project_root.clone(), runtime))
            }
            Some(Key::Read) => reads.read.clone(),
            Some(Key::ReadRegion) => reads.region.clone(),
            Some(Key::ReadSymbol) => reads.symbol.clone(),
            Some(Key::Grep) => reads.grep.clone(),
            Some(Key::Write) => Arc::new(
                WriteTool::with_hooks_and_locks(
                    self.project_root.clone(),
                    read_tracker,
                    self.yolo_mode.clone(),
                    self.hooks.clone(),
                    self.workspace_locks.clone(),
                    self.action_policy(),
                )
                .with_memory(self.memory.clone()),
            ),
            Some(Key::ApplyPatch) => Arc::new(
                ApplyPatchTool::with_hooks_and_locks(
                    self.project_root.clone(),
                    read_tracker,
                    self.yolo_mode.clone(),
                    self.hooks.clone(),
                    self.workspace_locks.clone(),
                    self.action_policy(),
                )
                .with_memory(self.memory.clone()),
            ),
            Some(Key::Edit) => Arc::new(
                EditTool::with_hooks_and_locks(
                    self.project_root.clone(),
                    read_tracker,
                    self.yolo_mode.clone(),
                    self.hooks.clone(),
                    self.workspace_locks.clone(),
                    self.action_policy(),
                )
                .with_memory(self.memory.clone()),
            ),
            Some(Key::Bash) => Arc::new(BashTool::from_runtime(BashRuntimeDeps::new(
                self.project_root.clone(),
                self.permissions.clone(),
                read_tracker,
                self.interaction.clone(),
                self.background_tasks.clone(),
                self.terminals.clone(),
                BashExecutionPolicy::new(
                    self.yolo_mode.clone(),
                    self.sandbox.clone(),
                    self.hooks.clone(),
                    self.authorization_ledger.clone(),
                )
                .with_exclusive(self.exclusive.clone()),
            ))),
            key => key
                .and_then(|key| own.get(key))
                .or_else(|| source.get(name))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "subagent registry entry '{name}' disappeared while preparing a run"
                    )
                })?,
        };
        Ok(tool)
    }
    fn action_policy(&self) -> ActionPolicy {
        ActionPolicy::with_ledger(
            self.permissions.clone(),
            self.interaction.clone(),
            self.yolo_mode.clone(),
            self.authorization_ledger.clone(),
        )
        .with_paths(match &self.place {
            Place::Project => None,
            Place::Checkout { paths } => paths.clone(),
        })
    }
}

fn subagent_tool_registry_factory(deps: SubagentToolRunDeps) -> SubagentToolRegistryFactory {
    Arc::new(move |source, runtime, read_tracker| {
        deps.registry_for_run(source, runtime, read_tracker)
    })
}

pub(crate) struct SessionTitleToolDeps {
    pub(crate) storage: Storage,
    pub(crate) active_session_id: SharedActiveSessionId,
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use tokio::sync::Mutex;

    use super::{SessionTitleToolDeps, ToolRegistryDeps, build_tool_registries};
    use crate::background::BackgroundTaskRegistry;
    use crate::permissions::PermissionManager;
    use crate::plan::PlanDoc;
    use crate::todo::TodoStore;
    use crate::tool::profile::{ToolProfile, descriptor_for};
    use crate::tool::{ReadTracker, ToolRegistry};

    pub(crate) fn fixture(db: &crate::storage::test_utils::TestStorage) -> ToolRegistryDeps {
        let project_root = db.project_path().to_path_buf();
        let (interaction, _rx) = crate::interaction::InteractionService::new();
        ToolRegistryDeps {
            project_root: project_root.clone(),
            config: None,
            read_tracker: ReadTracker::new(),
            path_evidence: crate::tool::PathEvidence::new(&project_root).unwrap(),
            read_folders: Default::default(),
            project_info_runtime: Arc::new(crate::tool::ProjectInfoRuntime::default()),
            permissions: PermissionManager::memory_only(),
            domain_permissions: PermissionManager::memory_only_domains(),
            interaction: Arc::new(interaction),
            todo_store: Arc::new(Mutex::new(TodoStore::new())),
            plan_store: Arc::new(Mutex::new(PlanDoc::default())),
            background_tasks: Arc::new(BackgroundTaskRegistry::new()),
            terminals: Arc::new(crate::terminal::TerminalRegistry::new()),
            waits: crate::tool::waits::WaitCapability::Inline,
            yolo_mode: crate::yolo::YoloMode::new(),
            sandbox: crate::sandbox::CommandSandbox::disabled(),
            verification_scheduler: crate::tool::VerificationSchedulerContext::disabled(),
            workspace_locks: crate::tool::WorkspaceLockContext::disabled(project_root.clone()),
            session_title: SessionTitleToolDeps {
                storage: db.storage.clone(),
                active_session_id: Arc::new(Mutex::new(None)),
            },
            skills: crate::resource::skill::shared_registry(
                crate::resource::skill::SkillRegistry::empty(),
            ),
            subagent_provider_factory: None,
            subagent_background_wake: false,
            subagents: Arc::new(crate::subagent::SubagentRegistry::new()),
            custom_agents: crate::resource::agent::shared_registry(
                crate::resource::agent::AgentRegistry::empty(),
            ),
            builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings::default(),
            peer_bus: None,
            memory: None,
            mcp_tools: Vec::new(),
            deferred_mcp: None,
            extensions: Arc::new(crate::extension::status::ExtensionRegistry::new()),
            hooks: Arc::new(crate::hooks::HookEngine::disabled()),
            authorization_ledger: crate::tool::AuthorizationLedger::disabled(),
            episode_store: None,
        }
    }

    fn assert_schema_contract(name: &str, schema: &serde_json::Value) {
        if let Some(fields) = schema["properties"].as_object() {
            for key in schema["required"].as_array().into_iter().flatten() {
                let key = key.as_str().expect("required field names must be strings");
                assert!(
                    fields.contains_key(key),
                    "{name} requires undeclared field {key}"
                );
            }
            for (field, child) in fields {
                assert_schema_contract(&format!("{name}.{field}"), child);
            }
        }
        if schema["type"] == "array" {
            assert!(
                schema["items"].is_object(),
                "missing item schema for {name}"
            );
            assert_schema_contract(name, &schema["items"]);
        }
        for (lower, upper) in [("minimum", "maximum"), ("minItems", "maxItems")] {
            if let (Some(min), Some(max)) = (schema[lower].as_f64(), schema[upper].as_f64()) {
                assert!(min <= max, "inverted bounds for {name}");
            }
        }
    }

    fn assert_profile_contract(profile: ToolProfile, registry: &ToolRegistry) {
        for name in registry.names() {
            let descriptor = descriptor_for(profile, &name)
                .unwrap_or_else(|| panic!("missing {profile:?} descriptor for {name}"));
            let tool = registry.get(&name).expect("registered tool must resolve");
            assert!(
                !tool.description().trim().is_empty(),
                "missing description for {name}"
            );
            let schema = tool.parameters_schema();
            assert_eq!(schema["type"], "object", "argument schema for {name}");
            assert_schema_contract(&name, &schema);
            assert_eq!(tool.effect_policy(), descriptor.effect, "effect for {name}");
            assert_eq!(
                tool.parallel_policy(),
                descriptor.parallel,
                "parallel policy for {name}"
            );
        }
    }

    /// Every toolset that can show file contents asks before a credential file,
    /// and a plain file never asks.
    #[cfg(unix)]
    #[tokio::test]
    async fn every_toolset_asks_before_showing_a_credential_file() {
        use crate::interaction::{
            ApprovalScope, InteractionOutcome, InteractionRequest, PermissionDecision,
        };
        use serde_json::json;

        const SECRET: &str = "SECRET_VALUE";
        let db = crate::storage::test_utils::TestStorage::new().await;
        let root = db.project_path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("certs")).unwrap();
        for file in [".env", "certs/server.key", "plain.txt", ".env.example"] {
            std::fs::write(root.join(file), format!("{SECRET}\n")).unwrap();
        }
        std::os::unix::fs::symlink(".env", root.join("notes.txt")).unwrap();
        std::fs::write(
            root.join("id_rsa.py"),
            format!("def key():\n    {SECRET}\n"),
        )
        .unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "-A", "-f"]);
        git(&["commit", "-qm", "all"]);

        let asks = [
            ("read", json!({"path": ".env"})),
            ("read", json!({"path": "notes.txt"})),
            ("read", json!({"path": "certs/server.key"})),
            (
                "read_region",
                json!({"path": ".env", "start_line": 1, "end_line": 1}),
            ),
            ("read_symbol", json!({"path": "id_rsa.py", "query": "key"})),
            (
                "grep",
                json!({"pattern": "SECRET", "path": "certs/server.key", "mode": "content"}),
            ),
            ("git", json!({"op": "show", "target": "HEAD:.env"})),
            ("git", json!({"op": "show", "path": ".env"})),
            ("git", json!({"op": "blame", "path": ".env"})),
        ];
        let runs = [
            ("read", json!({"path": "plain.txt"})),
            ("read", json!({"path": ".env.example"})),
            (
                "grep",
                json!({"pattern": "SECRET", "path": "plain.txt", "mode": "content"}),
            ),
            ("git", json!({"op": "blame", "path": "plain.txt"})),
        ];

        let (interaction, mut prompts) = crate::interaction::InteractionService::new();
        let interaction = Arc::new(interaction);
        let deps = ToolRegistryDeps {
            project_root: root.clone(),
            path_evidence: crate::tool::PathEvidence::new(&root).unwrap(),
            read_folders: Default::default(),
            interaction: interaction.clone(),
            yolo_mode: crate::yolo::YoloMode::with_level(crate::tool::ApprovalLevel::Balanced),
            subagent_provider_factory: Some(Arc::new(|_, _| {
                Box::pin(async { unreachable!("no subagent runs here") })
            })),
            ..fixture(&db)
        };
        let (coding, planning, smol, runner) = build_tool_registries(deps);
        let runner = runner.unwrap();
        for (toolset, registry) in [
            ("coding", coding.as_ref()),
            ("planning", planning.as_ref()),
            ("smol", smol.as_ref()),
            ("read-only subagent", runner.read_only_registry()),
            ("custom subagent", runner.full_registry()),
        ] {
            for (name, args) in &asks {
                let Some(tool) = registry.get(name) else {
                    continue;
                };
                for (decision, shown) in [
                    (PermissionDecision::Deny, false),
                    (PermissionDecision::AllowOnce, true),
                ] {
                    let answer = async {
                        let Some(InteractionRequest::Permission {
                            request_id, scope, ..
                        }) = prompts.recv().await
                        else {
                            panic!("{toolset} {name} {args}: expected a permission prompt");
                        };
                        assert_eq!(scope, ApprovalScope::FileRead);
                        let _ = interaction
                            .respond(request_id, InteractionOutcome::Permission(decision))
                            .await;
                    };
                    let call = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                        tokio::join!(tool.execute(args.clone()), answer)
                    });
                    let (result, ()) = call
                        .await
                        .unwrap_or_else(|_| panic!("{toolset} {name} {args} did not ask"));
                    assert_eq!(
                        format!("{result:?}").contains(SECRET),
                        shown,
                        "{toolset} {name} {args}: {result:?}"
                    );
                }
            }
            for (name, args) in &runs {
                let Some(tool) = registry.get(name) else {
                    continue;
                };
                let result = tool.execute(args.clone()).await;
                assert!(
                    format!("{result:?}").contains(SECRET),
                    "{toolset} {name} {args}: {result:?}"
                );
            }
            if let Some(grep) = registry.get("grep") {
                let all = json!({"pattern": "SECRET", "mode": "content"});
                let result = format!("{:?}", grep.execute(all).await);
                assert!(result.contains("plain.txt:1:SECRET_VALUE"), "{result}");
                assert!(!result.contains("server.key:1:"), "{result}");
                assert!(
                    result.contains("certs/server.key: matches, not shown"),
                    "{result}"
                );
            }
            assert!(prompts.try_recv().is_err(), "{toolset} asked needlessly");
        }
    }

    #[tokio::test]
    async fn planning_registry_omits_mutating_tools() {
        let db = crate::storage::test_utils::TestStorage::new().await;
        let (coding, planning, smol, _runner) = build_tool_registries(fixture(&db));

        // The planning persona drives the canvas through question and the
        // plan_* tools, so discovery must never hide them there.
        let (_, advertised) = crate::tool::discovery::ToolDiscovery::default()
            .project(planning.clone())
            .unwrap();
        assert_eq!(planning.get("read_docs").is_some(), cfg!(unix));
        assert!(advertised.get("read_docs").is_none());
        for name in ["question", "plan_replace_draft", "plan_tasks"] {
            assert!(
                advertised.get(name).is_some(),
                "planning must advertise {name} up front"
            );
        }

        let websearch_configured = coding.get("websearch").is_some();
        const TOOL_SCHEMA_TOKEN_BUDGET: usize = 1_500;
        let estimator = crate::provider::PromptEstimator::for_tests(
            "gpt-4o",
            crate::provider::TokenCounterKind::Tiktoken,
            None,
        );
        for schema in coding
            .to_openai_tools()
            .into_iter()
            .chain(planning.to_openai_tools())
        {
            let bytes = serde_json::to_vec(&schema).unwrap();
            let tokens = estimator.estimate_tool_schema_tokens_for_report_from_bytes(&bytes);
            assert!(
                tokens <= TOOL_SCHEMA_TOKEN_BUDGET,
                "{} grew to {tokens} schema tokens (budget {TOOL_SCHEMA_TOKEN_BUDGET})",
                schema.function.name,
            );
        }
        let mut expected_coding = vec![
            "read",
            "glob",
            "grep",
            "write",
            "edit",
            "bash",
            "terminal",
            "skill",
            "todowrite",
            "set_session_title",
            "tasks",
            "question",
            "webfetch",
            "start_new_plan",
        ];
        if websearch_configured {
            expected_coding.insert(expected_coding.len() - 1, "websearch");
        }
        assert_eq!(coding.names().collect::<Vec<_>>(), expected_coding);

        let mut expected_planning = vec![
            "project_info",
            "read",
            "glob",
            "grep",
            "symbol_search",
            "git",
            "read_region",
            "read_symbol",
            "bash",
            "question",
            "skill",
            "plan_replace_draft",
            "plan_patch_section",
            "plan_tasks",
            "plan_findings",
            #[cfg(unix)]
            "read_docs",
            "webfetch",
        ];
        if websearch_configured {
            expected_planning.push("websearch");
        }
        assert_eq!(planning.names().collect::<Vec<_>>(), expected_planning);
        assert_eq!(
            smol.names().collect::<Vec<_>>(),
            [
                "read",
                "write",
                "edit",
                "bash",
                "terminal",
                "todowrite",
                "set_session_title"
            ]
        );
        assert_profile_contract(ToolProfile::Coding, &coding);
        assert_profile_contract(ToolProfile::Planning, &planning);
        assert_profile_contract(ToolProfile::Smol, &smol);

        for tool in [
            "terminal",
            "write",
            "edit",
            "todowrite",
            "set_session_title",
            "tasks",
        ] {
            assert!(
                planning.get(tool).is_none(),
                "planning registry must not include {tool}"
            );
            assert!(
                coding.get(tool).is_some(),
                "coding registry must include {tool}"
            );
        }

        for tool in [
            "read",
            "write",
            "edit",
            "bash",
            "terminal",
            "todowrite",
            "set_session_title",
        ] {
            assert!(
                smol.get(tool).is_some(),
                "SMOL registry must include {tool}"
            );
        }

        for tool in ["project_info", "apply_patch", "glob", "grep", "agent"] {
            assert!(smol.get(tool).is_none(), "SMOL registry must omit {tool}");
        }

        for tool in [
            "project_info",
            "read",
            "read_region",
            "read_symbol",
            "glob",
            "grep",
            "symbol_search",
            "git",
            "question",
            "skill",
            "webfetch",
        ] {
            assert!(
                planning.get(tool).is_some(),
                "planning registry must include {tool}"
            );
        }

        for tool in ["read", "glob", "grep", "question", "skill", "webfetch"] {
            assert!(
                coding.get(tool).is_some(),
                "coding registry must include {tool}"
            );
        }

        for tool in [
            "project_info",
            "read_region",
            "read_symbol",
            "symbol_search",
            "git",
            "apply_patch",
            "diagnostics",
        ] {
            assert!(
                coding.get(tool).is_none(),
                "the coding registry no longer carries {tool}"
            );
        }

        for tool in ["webfetch", "websearch"] {
            assert!(smol.get(tool).is_none(), "SMOL registry must omit {tool}");
        }
        assert_eq!(
            planning.get("websearch").is_some(),
            websearch_configured,
            "coding and planning must agree on websearch availability"
        );

        // The LSP navigation tools were retired in #243.
        for tool in [
            "definition",
            "references",
            "hover",
            "workspace_symbol",
            "rename_symbol",
        ] {
            assert!(coding.get(tool).is_none(), "{tool} must stay retired");
            assert!(planning.get(tool).is_none(), "{tool} must stay retired");
        }

        for tool in [
            "plan_replace_draft",
            "plan_patch_section",
            "plan_tasks",
            "plan_findings",
        ] {
            assert!(
                planning.get(tool).is_some(),
                "planning registry must include {tool}"
            );
            assert!(
                coding.get(tool).is_none(),
                "coding registry must not include {tool}"
            );
        }
    }

    #[tokio::test]
    async fn memory_write_registers_at_coding_and_planning_tails() {
        let db = crate::storage::test_utils::TestStorage::new().await;
        let home_dir = tempfile::TempDir::new().unwrap();
        let memory = Arc::new(crate::memory::MemoryService::load(
            home_dir.path(),
            db.project_path(),
            db.storage.clone(),
            0,
        ));
        let (coding, planning, smol, _runner) = build_tool_registries(ToolRegistryDeps {
            memory: Some(memory),
            ..fixture(&db)
        });

        // Both write surfaces carry the tool; SMOL stays memory-free.
        assert!(coding.get("memory_write").is_some());
        assert!(planning.get("memory_write").is_some());
        assert!(smol.get("memory_write").is_none());
        // Appended at planning's tail: the byte-stable seam for prompt caching.
        assert_eq!(planning.names().last().as_deref(), Some("memory_write"));
        // No episode store → no recall anywhere, and the tail is unchanged.
        assert!(coding.get("recall").is_none());
        assert!(planning.get("recall").is_none());
    }

    #[tokio::test]
    async fn recall_registers_at_registry_tails_only_with_an_episode_store() {
        let db = crate::storage::test_utils::TestStorage::new().await;
        let (coding, planning, smol, _runner) = build_tool_registries(ToolRegistryDeps {
            episode_store: Some(crate::episode::SharedEpisodeStore::default()),
            ..fixture(&db)
        });

        // Recall rides both conversational registries at their byte-stable
        // tails; SMOL deliberately stays without it in v1.
        assert_eq!(coding.names().last().as_deref(), Some("recall"));
        assert_eq!(planning.names().last().as_deref(), Some("recall"));
        assert!(smol.get("recall").is_none());
    }

    #[tokio::test]
    async fn agent_tool_registered_only_when_subagent_factory_present() {
        async fn registries(
            factory: Option<crate::tool::SubagentProviderFactory>,
        ) -> (
            Arc<crate::tool::ToolRegistry>,
            Arc<crate::tool::ToolRegistry>,
            Arc<crate::tool::ToolRegistry>,
            Option<crate::tool::SubagentRunner>,
        ) {
            let db = crate::storage::test_utils::TestStorage::new().await;
            build_tool_registries(ToolRegistryDeps {
                subagent_provider_factory: factory,
                ..fixture(&db)
            })
        }

        // The factory is captured but never invoked during registration, so an
        // unreachable closure is a safe stand-in.
        let factory: crate::tool::SubagentProviderFactory = Arc::new(
            |_agent: String, _chain: crate::subagent::SubagentModelChain| {
                Box::pin(async {
                    unreachable!("provider factory must not run during registration")
                })
            },
        );
        let (coding, planning, _smol, runner) = registries(Some(factory)).await;
        assert!(coding.get("agent").is_some(), "coding must include agent");
        assert!(
            planning.get("agent").is_some(),
            "planning must include agent"
        );
        let runner = runner.expect("subagent factory must build a runner");
        assert_eq!(
            runner.read_only_registry().names().collect::<Vec<_>>(),
            [
                "project_info",
                "read",
                "glob",
                "grep",
                "symbol_search",
                "git",
                "read_region",
                "read_symbol",
                "skill",
                "question",
            ]
        );
        assert_eq!(
            runner.full_registry().names().collect::<Vec<_>>(),
            [
                "project_info",
                "read",
                "glob",
                "grep",
                "symbol_search",
                "git",
                "read_region",
                "read_symbol",
                "write",
                "apply_patch",
                "edit",
                "bash",
                "terminal",
                "skill",
                "question",
                "webfetch",
            ]
        );
        assert_profile_contract(ToolProfile::BuiltinSubagent, runner.read_only_registry());
        assert_profile_contract(ToolProfile::CustomSubagent, runner.full_registry());

        let (coding, planning, _smol, _) = registries(None).await;
        assert!(
            coding.get("agent").is_none(),
            "coding omits agent w/o factory"
        );
        assert!(
            planning.get("agent").is_none(),
            "planning omits agent w/o factory"
        );
    }

    #[tokio::test]
    async fn mcp_tools_preserve_read_only_subagents() {
        let db = crate::storage::test_utils::TestStorage::new().await;
        let deps = fixture(&db);
        let interaction = deps.interaction.clone();
        let extensions = deps.extensions.clone();
        // A real discovered tool set from the in-process fake server, registering
        // through the same path `McpHub::connect_and_discover` uses.
        let mcp_tools = crate::mcp::test_support::register_fake_server(
            crate::config::DeclaredCapabilities::default(),
            Vec::new(),
            crate::mcp::test_support::gate_with(
                PermissionManager::memory_only(),
                interaction.clone(),
            ),
            extensions.clone(),
        )
        .await;
        assert!(!mcp_tools.is_empty(), "the fake server advertises tools");

        let factory: crate::tool::SubagentProviderFactory = Arc::new(
            |_agent: String, _chain: crate::subagent::SubagentModelChain| {
                Box::pin(async {
                    unreachable!("provider factory must not run during registration")
                })
            },
        );
        let (coding, planning, smol, runner) = build_tool_registries(ToolRegistryDeps {
            subagent_provider_factory: Some(factory),
            mcp_tools,
            ..deps
        });
        let runner = runner.expect("subagent factory must build a runner");

        assert!(
            !runner
                .read_only_registry()
                .names()
                .any(|name| crate::extension::is_mcp_wire_name(&name)),
            "built-ins and unscoped custom agents must not inherit MCP tools"
        );
        let agent = coding.get("agent").expect("agent tool is registered");
        for name in ["explore", "research", "review", "security-review"] {
            assert_eq!(
                agent.delegation_is_read_only(&serde_json::json!({"agent": name})),
                Some(true),
                "{name} must remain eligible for read-only background delegation with MCP enabled"
            );
        }

        for (profile, registry) in [
            ("coding", &coding),
            ("planning", &planning),
            ("SMOL", &smol),
            ("custom subagent", runner.full_registry()),
        ] {
            assert!(
                registry.get("mcp__fake__echo").is_some(),
                "{profile} must carry the discovered MCP tools"
            );

            // Extensions sit after the built-ins: the byte-stable prompt-cache
            // seam. (An `AfterExtensions` addition such as episode recall would
            // follow it; this session has none configured.)
            let names: Vec<String> = registry.names().collect();
            let first_mcp = names
                .iter()
                .position(|name| name.starts_with("mcp__"))
                .unwrap_or_else(|| panic!("{profile} registers the MCP tools"));
            assert!(first_mcp > 0, "{profile}: built-ins precede extensions");
            assert!(
                names[first_mcp..]
                    .iter()
                    .all(|name| name.starts_with("mcp__")),
                "{profile}: no builtin is registered after the extension seam: {names:?}"
            );
        }
    }

    /// Prompt caches hold the tool array as it was sent, so a tool that moves
    /// costs every running chat its cache.
    #[tokio::test]
    async fn every_registry_offers_its_tools_in_a_fixed_order() {
        let db = crate::storage::test_utils::TestStorage::new().await;
        let home_dir = tempfile::TempDir::new().unwrap();
        let memory = Arc::new(crate::memory::MemoryService::load(
            home_dir.path(),
            db.project_path(),
            db.storage.clone(),
            0,
        ));
        let deps = fixture(&db);
        let mcp_tools = crate::mcp::test_support::register_fake_server(
            crate::config::DeclaredCapabilities::default(),
            Vec::new(),
            crate::mcp::test_support::gate_with(
                PermissionManager::memory_only(),
                deps.interaction.clone(),
            ),
            deps.extensions.clone(),
        )
        .await;
        let peer_bus = Arc::new(crate::peer::PeerBus::new(
            db.storage.clone(),
            deps.session_title.active_session_id.clone(),
            db.project_path().to_path_buf(),
        ));
        let factory: crate::tool::SubagentProviderFactory = Arc::new(
            |_agent: String, _chain: crate::subagent::SubagentModelChain| {
                Box::pin(async {
                    unreachable!("provider factory must not run during registration")
                })
            },
        );
        let (coding, planning, smol, runner) = build_tool_registries(ToolRegistryDeps {
            memory: Some(memory),
            peer_bus: Some(peer_bus),
            episode_store: Some(crate::episode::SharedEpisodeStore::default()),
            subagent_provider_factory: Some(factory),
            mcp_tools,
            ..deps
        });
        let runner = runner.expect("subagent factory must build a runner");
        // Only offered where a search service is configured.
        let names = |registry: &ToolRegistry| {
            registry
                .names()
                .filter(|name| name != "websearch")
                .collect::<Vec<_>>()
                .join(" ")
        };

        let mut planning_tools =
            "project_info read glob grep symbol_search git read_region read_symbol \
             bash question skill agent plan_replace_draft plan_patch_section \
             plan_tasks plan_findings read_docs webfetch memory_write \
             mcp__fake__do_write mcp__fake__echo mcp__fake__read_note recall"
                .to_owned();
        if cfg!(not(unix)) {
            planning_tools = planning_tools.replace(" read_docs", "");
        }
        assert_eq!(
            names(&coding),
            "read glob grep write edit bash terminal skill agent todowrite \
             set_session_title tasks peers question memory_write webfetch \
             start_new_plan mcp__fake__do_write mcp__fake__echo mcp__fake__read_note \
             recall"
        );
        assert_eq!(names(&planning), planning_tools);
        assert_eq!(
            names(&smol),
            "read write edit bash terminal todowrite set_session_title \
             mcp__fake__do_write mcp__fake__echo mcp__fake__read_note"
        );
        assert_eq!(
            names(runner.read_only_registry()),
            "project_info read glob grep symbol_search git read_region read_symbol \
             skill question"
        );
        assert_eq!(
            names(runner.full_registry()),
            "project_info read glob grep symbol_search git read_region read_symbol \
             write apply_patch edit bash terminal skill question webfetch \
             mcp__fake__do_write mcp__fake__echo mcp__fake__read_note"
        );
    }
}
