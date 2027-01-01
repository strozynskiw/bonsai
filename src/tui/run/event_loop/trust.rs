//! Apply a local trust choice between turns, keeping the terminal, session
//! identity, composer, transcript and any connected provider in place.

use super::*;
use crate::workspace_trust::{WorkspaceTrust, WorkspaceTrustGate};

pub(super) fn bind_resources(
    app: &mut AppState,
    agent: &Agent,
    commands: crate::resource::command::SharedCommandRegistry,
    subagent_model_overrides: crate::subagent::SubagentModelOverrides,
) {
    app.refresh_agent_mirrors(agent);
    app.resources.subagent_model_overrides = subagent_model_overrides;
    // Share the agent's live custom-agent registry so the persona cycle + composer
    // label resolve custom personas (composer edits hot-swap it).
    app.resources.custom_agents = agent.custom_agents_handle();
    // Hot-swap handles for `/skills` and `/agents`: both must open mid-run,
    // and a running turn holds the agent lock for its entire duration, so
    // their rows build from these instead of locking the agent.
    app.resources.skills = agent.skills_handle();
    app.resources.side_questions = agent.side_questions();
    app.resources.custom_commands = commands;
    app.resources.keys = agent.config().keys.clone();
    app.resources.builtin_subagents = agent.builtin_subagent_settings_handle();
}

impl driver::TuiLoop {
    /// Both setup and the one-time question for an existing installation
    /// enqueue decisions only after the permission write succeeds.
    pub(super) async fn apply_saved_trust(&mut self) -> Result<bool> {
        use tokio::sync::oneshot::error::TryRecvError;
        if let Some(receiver) = self.startup_trust.as_mut() {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Closed) => self.app.onboarding.launch_in = None,
                Ok(Ok(decision)) => self.app.onboarding.saved_trust = Some(decision),
                Ok(Err(error)) => {
                    self.app.onboarding.launch_in = None;
                    push_command_message(
                        &mut self.app,
                        CommandOutputKind::Error,
                        &format!("Could not save workspace trust: {error:#}"),
                    );
                }
            }
            self.startup_trust = None;
        }
        let Some(decision) = self.app.onboarding.saved_trust else {
            return Ok(false);
        };
        let trusted = decision == WorkspaceTrust::Trusted;
        if trusted == self.app.workspace.trusted {
            self.app.onboarding.saved_trust = None;
            return Ok(false);
        }
        if self.tasks.is_busy()
            || !matches!(self.app.task_state, TaskState::Idle)
            || self.app.modal.is_some()
            || self.subagents.has_running()
            || self.background_tasks.has_running().await
            || self.terminals.has_running().await
        {
            return Ok(false);
        }

        self.app.onboarding.saved_trust = None;
        if let Err(error) = Box::pin(self.replace_runtime(decision)).await {
            // Never continue with more privileges than the user's choice.
            if !trusted {
                return Err(error.context("Could not switch to restricted mode"));
            }
            self.app.onboarding.send_when_connected = false;
            self.app.onboarding.launch_in = None;
            self.app.notices.project_reload_pending = true;
            push_command_message(
                &mut self.app,
                CommandOutputKind::Error,
                &format!(
                    "Project settings could not load. This session remains restricted. Quit and run bonsai -c {} to retry. {error:#}",
                    self.current_session_id
                ),
            );
        }
        Ok(true)
    }

    async fn replace_runtime(&mut self, decision: WorkspaceTrust) -> Result<()> {
        let id = self.current_session_id;
        let storage = &self.storage;
        let project_id = storage.ensure_project(&self.session_project_root).await?;
        let gate = WorkspaceTrustGate::load(storage.clone(), project_id).await?;
        anyhow::ensure!(
            !gate.needs_prompt() && gate.state() == decision,
            "The workspace trust decision changed"
        );

        // Use the ordinary durable resume boundary for history, usage, plans,
        // evidence and tool-call identities. Never create a second session.
        let persona = {
            let mut agent = self.agent.lock().await;
            persistence::persist_required_snapshot(
                storage,
                id,
                &mut self.app,
                &mut agent,
                &mut self.persisted_signatures,
            )
            .await?;
            agent.active_persona().clone()
        };
        let snapshot = storage
            .load_runtime_session_snapshot(id)
            .await?
            .context("Session unavailable while applying workspace trust")?;
        let model_catalog =
            crate::bootstrap::start_tui_catalog(storage, &self.project_root, &gate)?;
        let registry = Arc::new(ProviderRegistry::from_catalog(&model_catalog));
        let (interaction, interaction_rx) = InteractionService::new();
        let mut runtime =
            crate::runtime::RuntimeBuilder::new(crate::runtime::RuntimeBuildRequest {
                surface: crate::runtime::SurfaceKind::Tui,
                storage: storage.clone(),
                project_root: self.project_root.clone(),
                session_project_root: self.session_project_root.clone(),
                model_catalog,
                registry,
                session_store: self.session_store.clone(),
                run_budget: self.app.run_budget,
                interaction: Arc::new(interaction),
                active_session_id: self.active_session_id.clone(),
                yolo_mode: self.action_deps.yolo_mode.clone(),
                current_session_id: None,
                system_prompt_suffix: None,
                add_dirs: self.add_dirs.clone(),
                work_mode: Some(self.app.modes.work_modes.active()),
                workspace_trust: gate,
            })
            .rebuild_after_trust()
            .await?;
        runtime.agent.goal.bind(storage.clone(), id).await?;
        runtime
            .agent
            .set_execution_lane(crate::agent::ExecutionLane::parent(id.to_string()));
        runtime.agent.set_persona(persona);
        crate::runtime::session::restore(
            &mut runtime.agent,
            storage,
            id,
            &runtime.todo_store,
            &runtime.plan_store,
            Some(&snapshot),
        )
        .await?;
        // Append-only providers normally keep the saved prefix on resume.
        // This time the old prefix was built under a different trust boundary.
        runtime.agent.refresh_system_context_message();
        let theme = self.session_store.lock().await.theme.clone();

        // No fallible work or event dispatch between replacing the agent and
        // rebinding the controller, pickers, event streams and slash commands.
        self.interaction_rx = interaction_rx;
        self.install_runtime(runtime);
        for error in crate::tui::theme::init_theme_files(
            &self.project_root,
            self.storage.home_dir(),
            decision,
        ) {
            tracing::warn!(%error, "skipping invalid theme file");
        }
        if !theme.is_empty() {
            crate::tui::theme::set_theme(&theme);
        }
        self.app.notices.project_reload_pending = false;
        push_startup_notices(
            &mut self.app,
            &self.registry,
            &self.session_store,
            &self.agent,
        )
        .await;
        Ok(())
    }

    fn install_runtime(&mut self, runtime: RuntimeCore) {
        bind_resources(
            &mut self.app,
            &runtime.agent,
            runtime.commands,
            runtime.subagent_model_overrides,
        );
        if let Some(vim) = runtime.agent.config().vim_mode {
            self.app.composer.set_vim(vim);
        }
        self.app.modes.vim_mode_configured = runtime.agent.config().vim_mode.is_some();
        self.update_config = runtime.agent.config().update.clone();
        self.memory = runtime.agent.memory().cloned();
        self.goal_service = runtime.agent.goal.clone();
        self.app.sandbox = Some(runtime.agent.sandbox());
        self.app.read_folders = runtime.agent.read_folders().clone();
        self.subagent_runner = runtime.agent.subagent_runner_handle();
        self.agent = Arc::new(Mutex::new(runtime.agent));
        self.registry = runtime.registry;
        self.model_catalog = runtime.model_catalog;
        self.last_model_cache_signature = None;
        self.todo_store = runtime.todo_store;
        self.plan_store = runtime.plan_store;
        self.interaction = runtime.interaction;
        self.background_tasks = runtime.background_tasks;
        self.terminals = runtime.terminals;
        self.peer_bus = runtime.peer_bus;
        self.subagents = runtime.subagents;
        self.background_events = self.background_tasks.subscribe();
        self.terminal_events = self.terminals.subscribe();
        self.background_wake_events = runtime.background_wakes.subscribe();
        self.subagent_events = self.subagents.subscribe();
        self.repo_map = RepoMapInjector::new(self.repo_map.watch.clone());

        self.tasks.configure_session_runtime_budget(
            self.storage.clone(),
            self.active_session_id.clone(),
            self.app.run_budget.max_session_active_duration(),
            self.subagents.clone(),
        );
        self.tasks.set_run_session(runtime.run_session);
        self.tasks.set_timing_agent(self.agent.clone());
        self.tasks
            .set_persona_model_deps(crate::tui::task::PersonaModelDeps {
                agent: self.agent.clone(),
                session_store: self.session_store.clone(),
                registry: self.registry.clone(),
                model_catalog: self.model_catalog.clone(),
                custom_agents: self.app.resources.custom_agents.clone(),
            });
        let deps = Arc::make_mut(&mut self.action_deps);
        deps.agent = self.agent.clone();
        deps.memory = self.memory.clone();
        deps.registry = self.registry.clone();
        deps.model_catalog = self.model_catalog.clone();
        deps.permissions = runtime.permissions;
        deps.domain_permissions = runtime.domain_permissions;
        deps.todo_store = self.todo_store.clone();
        deps.plan_store = self.plan_store.clone();
        deps.interaction = self.interaction.clone();
        deps.background_tasks = self.background_tasks.clone();
        deps.terminals = self.terminals.clone();
        deps.peer_bus = Some(self.peer_bus.clone());
    }
}
