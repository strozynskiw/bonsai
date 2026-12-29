//! The `AgentBuilder` used to assemble an [`Agent`]. Fields are `pub(super)` so
//! [`Agent::build`] (in the module root) can consume them.

use super::*;

const REVIEW_TOOL_NAMES: [&str; 11] = [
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
    // Findings tools: review is read-only w.r.t. *files*, but recording a
    // structured finding on the plan canvas (like the planner writes the canvas)
    // is allowed, so review output survives as data, not just transcript prose.
    "plan_findings",
];

/// Fallback SMOL subset projected from the coding registry when no assembled
/// SMOL registry is injected. Keep the names and order in sync with the
/// `ToolProfile::Smol` column of the tool descriptor table; the projection adds
/// the discovered MCP tools after them, like the assembled registry does.
const SMOL_TOOL_NAMES: [&str; 7] = [
    "read",
    "write",
    "edit",
    "bash",
    "terminal",
    "todowrite",
    "set_session_title",
];
/// SMOL with user-provided skills: the `skill` tool joins the minimal set so
/// the skills advertised by the SMOL prompt's user-skills index stay loadable.
/// Built-in skills are not advertised in SMOL, so without user skills the tool
/// (and its schema cost) is omitted entirely.
const SMOL_TOOL_NAMES_WITH_SKILLS: [&str; 8] = [
    "read",
    "write",
    "edit",
    "bash",
    "terminal",
    "todowrite",
    "set_session_title",
    "skill",
];

struct AgentInitialization {
    budget: SessionBudget,
    smol_registry: Arc<ToolRegistry>,
    review_registry: Arc<ToolRegistry>,
    read_only_registry: Arc<ToolRegistry>,
    conversation_cache_key: String,
    tool_call_identities: crate::provider::ToolCallIdentityStore,
    native_replay: crate::provider::NativeReplayStore,
    scoped_steering: crate::context::ScopedSteeringState,
}

impl Agent {
    pub(crate) fn builder(
        provider: Box<dyn Provider>,
        coding_registry: Arc<ToolRegistry>,
        planning_registry: Arc<ToolRegistry>,
        read_tracker: ReadTracker,
        project_root: PathBuf,
    ) -> AgentBuilder {
        AgentBuilder::new(
            provider,
            coding_registry,
            planning_registry,
            read_tracker,
            project_root,
        )
    }

    /// Project a named subset of `source` into a fresh registry (skipping names
    /// the source doesn't have). The shared mechanism behind the read-mostly
    /// personas. Discovered MCP tools ride along in `source` order after the
    /// named subset: every agent runs with the parent's extension surface (each
    /// call re-enters the shared extension gate), and a projection must not
    /// silently drop what the parent was told to use. SMOL is the one exception
    /// — see [`Self::smol_registry_from`].
    fn registry_subset(source: &Arc<ToolRegistry>, names: &[&str]) -> Arc<ToolRegistry> {
        let mut registry = ToolRegistry::new();
        for name in names {
            if let Some(tool) = source.get(name) {
                registry.register(tool);
            }
        }
        for name in source.names() {
            if crate::extension::is_mcp_wire_name(&name)
                && !source.is_live_extension(&name)
                && let Some(tool) = source.get(&name)
            {
                registry.register(tool);
            }
        }
        registry.inherit_deferred_tools(source, |_| true);
        Arc::new(registry)
    }

    fn review_registry_from(planning_registry: &Arc<ToolRegistry>) -> Arc<ToolRegistry> {
        // Review owns exhaustive inspection of its captured diff. It remains
        // read-only and cannot delegate that responsibility through `agent`.
        Self::registry_subset(planning_registry, &REVIEW_TOOL_NAMES)
    }

    fn read_only_registry_from(coding_registry: &Arc<ToolRegistry>) -> Arc<ToolRegistry> {
        use crate::tool::profile::{RegistrationStage, ToolProfile, descriptors_for};

        let names = descriptors_for(ToolProfile::BuiltinSubagent, RegistrationStage::Standard)
            .into_iter()
            .map(|descriptor| descriptor.name)
            .chain(std::iter::once("agent"))
            .collect::<Vec<_>>();
        Self::registry_subset(coding_registry, &names)
    }

    fn smol_registry_from(
        coding_registry: &Arc<ToolRegistry>,
        has_user_skills: bool,
    ) -> Arc<ToolRegistry> {
        let names: &[&str] = if has_user_skills {
            &SMOL_TOOL_NAMES_WITH_SKILLS
        } else {
            &SMOL_TOOL_NAMES
        };
        // Deliberately NOT `registry_subset`: SMOL is the small-context persona,
        // and riding along every discovered MCP tool defeats it outright. A host
        // with a handful of MCP servers configured carries ~100 MCP schemas
        // (~27k tokens) — more than the whole 7-tool SMOL set — which on a local
        // model is the difference between "fits" and "48% of the window spent on
        // tool definitions". Callers who need the extension surface turn SMOL off.
        let mut registry = ToolRegistry::new();
        for name in names {
            if let Some(tool) = coding_registry.get(name) {
                registry.register(tool);
            }
        }
        Arc::new(registry)
    }

    #[cfg(test)]
    pub fn new(
        provider: Box<dyn Provider>,
        coding_registry: Arc<ToolRegistry>,
        planning_registry: Arc<ToolRegistry>,
        read_tracker: ReadTracker,
        system_context: String,
        project_root: PathBuf,
    ) -> Result<Self> {
        Self::builder(
            provider,
            coding_registry,
            planning_registry,
            read_tracker,
            project_root,
        )
        .system_context(system_context)
        .build()
    }

    fn build(mut builder: AgentBuilder) -> Result<Self> {
        let budget = Self::session_budget_from(&builder);
        let smol_preference = builder.smol_preference;
        let review_registry = Self::review_registry_from(&builder.planning_registry);
        let read_only_registry = Self::read_only_registry_from(&builder.coding_registry);
        let smol_registry = builder.smol_registry.take().unwrap_or_else(|| {
            Self::smol_registry_from(
                &builder.coding_registry,
                crate::resource::skill::snapshot(&builder.skills).has_user_skills(),
            )
        });

        let conversation_cache_key = crate::provider::new_conversation_cache_key();
        let tool_call_identities = crate::provider::ToolCallIdentityStore::default();
        let native_replay = crate::provider::NativeReplayStore::default();
        builder
            .provider
            .set_native_replay_store(native_replay.clone());
        builder
            .provider
            .set_tool_call_identity_store(tool_call_identities.clone());
        builder
            .provider
            .set_conversation_cache_key(&conversation_cache_key);
        let scoped_steering = crate::context::ScopedSteeringState::new(
            &builder.project_root,
            builder.workspace_trust == crate::workspace_trust::WorkspaceTrust::Trusted,
        );
        let mut agent = Self::initialize(
            builder,
            AgentInitialization {
                budget,
                smol_registry,
                review_registry,
                read_only_registry,
                conversation_cache_key,
                tool_call_identities,
                native_replay,
                scoped_steering,
            },
        );
        agent.messages.push(agent.active_system_message());
        agent.rebuild_project_system_context();
        agent.set_smol_preference(smol_preference);
        agent.refresh_project_info_runtime();
        Ok(agent)
    }

    fn session_budget_from(builder: &AgentBuilder) -> SessionBudget {
        SessionBudget {
            max_iterations: builder.max_iterations.unwrap_or(DEFAULT_MAX_ITERATIONS),
            unlimited_turns: builder.max_iterations.is_none(),
            max_generation_duration: builder.max_generation_duration,
            max_streamed_chars: builder.max_streamed_chars,
            max_tool_duration: builder.max_tool_duration,
            max_run_duration: builder.max_run_duration,
            max_parallel_subagents: builder.max_parallel_subagents,
            max_session_billed_tokens: builder.max_session_billed_tokens,
            max_session_turns: builder.max_session_turns,
            max_session_output_chars: builder.max_session_output_chars,
            max_session_active_seconds: builder.max_session_active_seconds,
            max_session_cost_micros: builder.max_session_cost_micros,
            alert_session_billed_tokens: builder.alert_session_billed_tokens,
            alert_session_turns: builder.alert_session_turns,
            alert_session_active_seconds: builder.alert_session_active_seconds,
            alert_session_cost_micros: builder.alert_session_cost_micros,
            context_budget_tokens: builder.context_budget_tokens.max(1),
            context_sizes: None,
        }
    }
    // Keep the field mapping explicit. All setup that depends on the builder
    // has already happened, and mode activation requires a complete agent.
    fn initialize(builder: AgentBuilder, initial: AgentInitialization) -> Self {
        let AgentInitialization {
            budget,
            smol_registry,
            review_registry,
            read_only_registry,
            conversation_cache_key,
            tool_call_identities,
            native_replay,
            scoped_steering,
        } = initial;
        let mode = AgentMode::Coding;
        Self {
            mutation_transcript: None,
            session_storage: None,
            #[cfg(unix)]
            rewind: Default::default(),
            provider: builder.provider,
            tool_call_identities,
            native_replay,
            native_response_bindings: Default::default(),
            native_source_response_bindings: Default::default(),
            provider_fallback: None,
            provider_fallback_model_observer: None,
            conversation_cache_key,
            tool_registry: builder.coding_registry.clone(),
            registries: ToolRegistrySet {
                coding: builder.coding_registry,
                planning: builder.planning_registry,
                smol: smol_registry,
                review: review_registry,
                pure: Arc::new(ToolRegistry::new()),
                read_only: read_only_registry,
            },
            background_tasks: Arc::new(BackgroundTaskRegistry::new()),
            terminals: Arc::new(crate::terminal::TerminalRegistry::new()),
            auto_background_verification: builder.auto_background_verification,
            background_wakes: None,
            peer_bus: None,
            pending_peer_delivery_receipts: BTreeMap::new(),
            mode,
            smol_preference: crate::smol::SmolPreference::Off,
            smol_mode: false,
            pure_mode: false,
            active_persona: ActivePersona::Builtin(mode),
            read_tracker: builder.read_tracker,
            lsp_hub: builder.lsp_hub,
            todo_store: None,
            completion: CompletionGuardState::default(),
            goal: crate::goal::GoalService::default(),
            goal_run_lease: None,
            active_run_tool_schema: None,
            planning_stage: Default::default(),
            finalization: FinalizationState::default(),
            messages: Vec::new(),
            budget,
            context_gc_trigger_percent: builder.context_gc_trigger_percent,
            transcript_logger: TranscriptLogger::from_env().map(Arc::new),
            checkpoint_logger: (builder.execution_lane.kind == ExecutionLaneKind::Parent)
                .then(CheckpointLogger::from_env)
                .flatten(),
            system_context: builder.system_context,
            system_prompt_suffix: builder.system_prompt_suffix,
            project_context: builder.project_context,
            scoped_steering,
            advisories: Advisories::default(),
            project_root: builder.project_root,
            refresh_volatile: false,
            usage: SessionUsage::default(),
            timing: Arc::new(crate::timing::TimingLedger::system(
                crate::timing::TimingPolicy::from_env(),
            )),
            restored_session_time: crate::agent::timing::RestoredSessionTime::default(),
            active_model_identity: builder.active_model_identity,
            execution_lane: builder.execution_lane,
            worker_checkpoint: WorkerCheckpoint::Ready,
            retry_backoff: RetryBackoff::Exponential,
            usage_limit_wait: UsageLimitWait::Never,
            message_ids: vec![format_context_message_id(0)],
            next_message_id: 1,
            prompt_estimator: PromptEstimator::default(),
            tool_schema_cache: StdMutex::new(HashMap::new()),
            report_discovery: StdMutex::default(),
            caches: PerfCaches::default(),
            last_background_status_report: None,
            delivered_background_wake: None,
            volatile_terminal_context: None,
            tool_context_details: HashMap::new(),
            read_evidence: ReadEvidenceMap::default(),
            next_subagent_launch_group_id: 1,
            context_controls: HashMap::new(),
            summary_sources: HashMap::new(),
            summary_source_stable_ids: HashMap::new(),
            compaction_events: Vec::new(),
            pending_context_rewrite: PendingContextRewrite::default(),
            episode_eviction_count: 0,
            eager_episode_eviction: builder.eager_episode_eviction,
            yolo_mode: builder.yolo_mode,
            tool_prompts: builder.tool_prompts,
            sandbox: builder.sandbox,
            workspace_trust: builder.workspace_trust,
            read_folders: builder.read_folders,
            project_info_runtime: builder.project_info_runtime,
            self_review: SelfReviewState::with_mode(builder.self_review),
            self_review_runs: Vec::new(),
            interaction: builder.interaction,
            skills: builder.skills,
            loaded_skills: std::collections::BTreeSet::new(),
            memory: builder.memory,
            custom_agents: builder.custom_agents,
            builtin_subagent_settings: builder.builtin_subagent_settings,
            subagent_runner: builder.subagent_runner,
            tool_origin: builder.tool_origin,
            config: builder.config,
            mcp_hub: builder.mcp_hub,
            input_cancellation: None,
            extensions: builder.extensions,
            hooks: builder.hooks,
            verification: VerificationState::default(),
            pending_session_rotation_snapshot: None,
            last_retryable_turn: false,
            episode_store: builder.episode_store,
        }
    }
}

pub(crate) struct AgentBuilder {
    pub(super) provider: Box<dyn Provider>,
    pub(super) coding_registry: Arc<ToolRegistry>,
    pub(super) planning_registry: Arc<ToolRegistry>,
    pub(super) smol_registry: Option<Arc<ToolRegistry>>,
    pub(super) read_tracker: ReadTracker,
    pub(super) lsp_hub: Option<Arc<LspHub>>,
    pub(super) project_root: PathBuf,
    pub(super) system_context: String,
    pub(super) system_prompt_suffix: Option<String>,
    pub(super) project_context: Option<ProjectContextSnapshot>,
    /// `None` in tests/evals without a run selection; usage turns then carry no
    /// per-turn model attribution and analytics fall back to the session model.
    pub(super) active_model_identity: Option<ActiveModelIdentity>,
    pub(super) execution_lane: ExecutionLane,
    pub(super) context_budget_tokens: usize,
    pub(super) context_gc_trigger_percent: usize,
    pub(super) smol_preference: crate::smol::SmolPreference,
    /// Off in eval harnesses so scripted mock bash calls stay foreground and
    /// deterministic (a mock cannot wait on a dynamically-assigned task id).
    pub(super) auto_background_verification: bool,
    pub(super) max_generation_duration: Option<Duration>,
    pub(super) max_streamed_chars: Option<usize>,
    pub(super) max_tool_duration: Option<Duration>,
    pub(super) max_run_duration: Option<Duration>,
    pub(super) max_parallel_subagents: usize,
    pub(super) max_session_billed_tokens: Option<u64>,
    pub(super) max_session_turns: Option<usize>,
    pub(super) max_session_output_chars: Option<usize>,
    pub(super) max_session_active_seconds: Option<u64>,
    pub(super) max_session_cost_micros: Option<u64>,
    pub(super) alert_session_billed_tokens: Option<u64>,
    pub(super) alert_session_turns: Option<usize>,
    pub(super) alert_session_active_seconds: Option<u64>,
    pub(super) alert_session_cost_micros: Option<u64>,
    pub(super) yolo_mode: YoloMode,
    pub(super) tool_prompts: Option<Arc<InteractionService>>,
    pub(super) sandbox: CommandSandbox,
    pub(super) workspace_trust: crate::workspace_trust::WorkspaceTrust,
    pub(super) read_folders: crate::tool::ReadFolders,
    pub(super) project_info_runtime: Option<Arc<ProjectInfoRuntime>>,
    pub(super) self_review: SelfReviewMode,
    pub(super) interaction: Option<Arc<InteractionService>>,
    pub(super) skills: SharedSkillRegistry,
    pub(super) memory: Option<Arc<crate::memory::MemoryService>>,
    pub(super) custom_agents: crate::resource::agent::SharedAgentRegistry,
    pub(super) builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings,
    pub(super) subagent_runner: Option<SubagentRunner>,
    pub(super) tool_origin: Option<String>,
    pub(super) max_iterations: Option<usize>,
    pub(super) config: Arc<crate::config::Config>,
    /// `None` in evals/tests, which never connect to real MCP servers.
    pub(super) mcp_hub: Option<Arc<crate::mcp::McpHub>>,
    pub(super) extensions: Arc<crate::extension::status::ExtensionRegistry>,
    pub(super) hooks: Arc<crate::hooks::HookEngine>,
    /// Episode ledger. `None` keeps every episode hook inert (subagents and
    /// isolated unit tests); production callers wire it by default unless the
    /// explicit `BONSAI_EPISODES=0` kill switch is set.
    pub(super) episode_store: Option<crate::episode::SharedEpisodeStore>,
    pub(super) eager_episode_eviction: bool,
}

impl AgentBuilder {
    pub(super) fn new(
        provider: Box<dyn Provider>,
        coding_registry: Arc<ToolRegistry>,
        planning_registry: Arc<ToolRegistry>,
        read_tracker: ReadTracker,
        project_root: PathBuf,
    ) -> Self {
        Self {
            provider,
            coding_registry,
            planning_registry,
            smol_registry: None,
            read_tracker,
            lsp_hub: None,
            project_root,
            system_context: String::new(),
            system_prompt_suffix: None,
            project_context: None,
            active_model_identity: None,
            execution_lane: ExecutionLane::default(),
            context_budget_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
            context_gc_trigger_percent: configured_context_gc_trigger_percent(),
            smol_preference: crate::smol::SmolPreference::Off,
            auto_background_verification: true,
            max_generation_duration: None,
            max_streamed_chars: None,
            max_tool_duration: None,
            max_run_duration: None,
            max_parallel_subagents: crate::run_budget::MAX_CONCURRENT_SUBAGENTS,
            max_session_billed_tokens: None,
            max_session_turns: None,
            max_session_output_chars: None,
            max_session_active_seconds: None,
            max_session_cost_micros: None,
            alert_session_billed_tokens: None,
            alert_session_turns: None,
            alert_session_active_seconds: None,
            alert_session_cost_micros: None,
            yolo_mode: YoloMode::new(),
            tool_prompts: None,
            sandbox: CommandSandbox::disabled(),
            workspace_trust: crate::workspace_trust::WorkspaceTrust::Trusted,
            read_folders: crate::tool::ReadFolders::default(),
            project_info_runtime: None,
            self_review: SelfReviewMode::default(),
            interaction: None,
            skills: crate::resource::skill::shared_registry(SkillRegistry::empty()),
            memory: None,
            custom_agents: crate::resource::agent::shared_registry(AgentRegistry::empty()),
            builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings::default(),
            subagent_runner: None,
            tool_origin: None,
            max_iterations: None,
            config: Arc::new(crate::config::Config::empty()),
            mcp_hub: None,
            extensions: Arc::new(crate::extension::status::ExtensionRegistry::new()),
            hooks: Arc::new(crate::hooks::HookEngine::disabled()),
            episode_store: None,
            eager_episode_eviction: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn system_context(mut self, system_context: impl Into<String>) -> Self {
        self.system_context = system_context.into();
        self.project_context = None;
        self
    }

    pub(crate) fn project_context_snapshot(
        mut self,
        project_context: ProjectContextSnapshot,
    ) -> Self {
        self.system_context = match self.provider.project_state_cache_strategy() {
            crate::provider::ProjectStateCacheStrategy::MutableSystemTail => {
                // IMPORTANT COMPATIBILITY: providers without an explicit
                // rolling-history policy keep their verified system-tail
                // representation. Do not apply append-only state globally.
                project_context.render()
            }
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory => {
                // IMPORTANT CACHE INVARIANT: only the byte-stable half belongs
                // in message zero; changing state is appended later.
                project_context.cacheable_prefix()
            }
        };
        self.project_context = Some(project_context);
        self
    }

    pub(crate) fn system_prompt_suffix(mut self, suffix: impl Into<String>) -> Self {
        let suffix = suffix.into();
        self.system_prompt_suffix = (!suffix.trim().is_empty()).then_some(suffix);
        self
    }

    pub(crate) fn context_budget_tokens(mut self, context_budget_tokens: usize) -> Self {
        self.context_budget_tokens = context_budget_tokens;
        self
    }

    #[cfg(test)]
    pub(crate) fn context_gc_trigger_percent(mut self, percent: usize) -> Self {
        debug_assert!(
            (MIN_CONTEXT_GC_TRIGGER_PERCENT..=MAX_CONTEXT_GC_TRIGGER_PERCENT).contains(&percent)
        );
        self.context_gc_trigger_percent = percent;
        self
    }

    pub(crate) fn smol_preference(mut self, smol_preference: crate::smol::SmolPreference) -> Self {
        self.smol_preference = smol_preference;
        self
    }

    /// Disable auto-backgrounding of known-slow verification commands. Eval
    /// harnesses turn this off so scripted mock tool turns run foreground and
    /// stay deterministic: a mock script cannot wait on a dynamic task id, and
    /// the completion guard rejects completion while background tasks run.
    pub(crate) fn auto_background_verification(mut self, enabled: bool) -> Self {
        self.auto_background_verification = enabled;
        self
    }

    pub(crate) fn run_budget(mut self, budget: crate::run_budget::RunBudget) -> Self {
        self.max_iterations = budget.max_turns;
        self.max_generation_duration = budget.max_generation_duration();
        self.max_streamed_chars = budget.max_output_chars;
        self.max_tool_duration = budget.max_tool_duration();
        self.max_run_duration = budget.max_run_duration();
        self.max_parallel_subagents = budget.parallel_subagents();
        self.max_session_billed_tokens = budget.max_session_billed_tokens;
        self.max_session_turns = budget.max_session_turns;
        self.max_session_output_chars = budget.max_session_output_chars;
        self.max_session_active_seconds = budget.max_session_active_seconds;
        self.max_session_cost_micros = budget.max_session_cost_micros;
        self.alert_session_billed_tokens = budget.alert_session_billed_tokens;
        self.alert_session_turns = budget.alert_session_turns;
        self.alert_session_active_seconds = budget.alert_session_active_seconds;
        self.alert_session_cost_micros = budget.alert_session_cost_micros;
        self
    }

    pub(crate) fn active_model_identity(mut self, identity: ActiveModelIdentity) -> Self {
        self.active_model_identity = Some(identity);
        self
    }

    pub(crate) fn execution_lane(mut self, lane: ExecutionLane) -> Self {
        self.execution_lane = lane;
        self
    }

    pub(crate) fn smol_registry(mut self, smol_registry: Arc<ToolRegistry>) -> Self {
        self.smol_registry = Some(smol_registry);
        self
    }

    pub(crate) fn yolo_mode(mut self, yolo_mode: YoloMode) -> Self {
        self.yolo_mode = yolo_mode;
        self
    }

    /// See [`Agent::tool_prompts`].
    pub(crate) fn tool_prompts(mut self, interaction: Arc<InteractionService>) -> Self {
        self.tool_prompts = Some(interaction);
        self
    }

    pub(crate) fn lsp_hub(mut self, lsp_hub: Arc<LspHub>) -> Self {
        self.lsp_hub = Some(lsp_hub);
        self
    }

    pub(crate) fn sandbox(mut self, sandbox: CommandSandbox) -> Self {
        self.sandbox = sandbox;
        self
    }

    pub(crate) fn read_folders(mut self, folders: crate::tool::ReadFolders) -> Self {
        self.read_folders = folders;
        self
    }

    pub(crate) fn workspace_trust(
        mut self,
        workspace_trust: crate::workspace_trust::WorkspaceTrust,
    ) -> Self {
        self.workspace_trust = workspace_trust;
        self
    }

    pub(crate) fn project_info_runtime(mut self, runtime: Arc<ProjectInfoRuntime>) -> Self {
        self.project_info_runtime = Some(runtime);
        self
    }

    pub(crate) fn self_review_mode(mut self, mode: SelfReviewMode) -> Self {
        self.self_review = mode;
        self
    }

    pub(crate) fn interaction(mut self, interaction: Arc<InteractionService>) -> Self {
        self.interaction = Some(interaction);
        self
    }

    pub(crate) fn skills(mut self, skills: SharedSkillRegistry) -> Self {
        self.skills = skills;
        self
    }

    pub(crate) fn memory(mut self, memory: Arc<crate::memory::MemoryService>) -> Self {
        self.memory = Some(memory);
        self
    }

    pub(crate) fn custom_agents(
        mut self,
        custom_agents: crate::resource::agent::SharedAgentRegistry,
    ) -> Self {
        self.custom_agents = custom_agents;
        self
    }

    pub(crate) fn builtin_subagent_settings(
        mut self,
        settings: crate::subagent::SharedBuiltinSubagentSettings,
    ) -> Self {
        self.builtin_subagent_settings = settings;
        self
    }

    pub(crate) fn subagent_runner(mut self, runner: Option<SubagentRunner>) -> Self {
        self.subagent_runner = runner;
        self
    }

    pub(crate) fn tool_origin(mut self, origin: impl Into<String>) -> Self {
        self.tool_origin = Some(origin.into());
        self
    }

    /// The layered `.bonsai/config.toml` view, for `/config` and
    /// (later) the extension/MCP/hooks runtimes. Defaults to
    /// [`crate::config::Config::empty`] so evals and unit tests that never
    /// call this still build.
    pub(crate) fn config(mut self, config: Arc<crate::config::Config>) -> Self {
        self.config = config;
        self
    }

    /// The connected MCP hub, for `/mcp enable|disable|reload`. `None`
    /// outside interactive/headless runs (evals stay deterministic; no MCP
    /// surface exists there).
    pub(crate) fn mcp_hub(mut self, mcp_hub: Arc<crate::mcp::McpHub>) -> Self {
        self.mcp_hub = Some(mcp_hub);
        self
    }

    /// Shared extension status store, for `/mcp`'s per-server view.
    pub(crate) fn extensions(
        mut self,
        extensions: Arc<crate::extension::status::ExtensionRegistry>,
    ) -> Self {
        self.extensions = extensions;
        self
    }

    /// The hooks engine. Defaults to [`crate::hooks::HookEngine::disabled`]
    /// so evals and unit tests that never call this still build.
    pub(crate) fn hooks(mut self, hooks: Arc<crate::hooks::HookEngine>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Wire the episode ledger (task-scoped context lifecycle). Callers gate on
    /// [`crate::episode::episodes_enabled`]; an unwired agent has zero episode
    /// behavior.
    pub(crate) fn episode_store(mut self, store: crate::episode::SharedEpisodeStore) -> Self {
        self.episode_store = Some(store);
        self
    }

    pub(crate) fn eager_episode_eviction(mut self, enabled: bool) -> Self {
        self.eager_episode_eviction = enabled;
        self
    }

    /// Cap the agent's tool-call iterations. Subagents set this low to
    /// bound a runaway nested run.
    pub(crate) fn max_iterations(mut self, max_iterations: usize) -> Self {
        self.max_iterations = Some(max_iterations.max(1));
        self
    }

    pub(crate) fn build(self) -> Result<Agent> {
        Agent::build(self)
    }
}
