//! The interactive TUI frame loop, split out of `run` so the loop's state is a
//! named struct instead of ~60 locals.

use crate::tui::event::{CoreAction, InputAction, ModalAction, PickerAction, ScrollAction};

use super::*;

/// Why a frame ended.
pub(super) enum Flow {
    /// Run the next frame.
    Continue,
    /// Leave the loop and shut the TUI down.
    Exit,
}

/// Per-frame scratch shared by the phases of [`TuiLoop::tick`].
struct Frame {
    started: Instant,
    persist: Duration,
    needs_redraw: bool,
    has_terminal_event: bool,
}

impl Frame {
    /// Frame budget watch: everything between here and the event poll runs on
    /// the UI thread, and a slow segment freezes the app — keypresses (including
    /// the Ctrl+C exit dance) queue unread until the next poll. The warn in
    /// `draw_and_watch` names the culprit segment.
    fn begin() -> Self {
        Self {
            started: Instant::now(),
            persist: Duration::ZERO,
            needs_redraw: false,
            has_terminal_event: false,
        }
    }
}

/// Every handle and per-loop mutable value one frame needs.
pub(super) struct TuiLoop {
    pub(super) startup_trust:
        Option<tokio::sync::oneshot::Receiver<Result<crate::workspace_trust::WorkspaceTrust>>>,
    pub(super) add_dirs: Vec<String>,
    pub(super) action_deps: Arc<RuntimeActionDeps>,
    pub(super) agent: Arc<Mutex<Agent>>,
    pub(super) session_store: Arc<Mutex<SessionStore>>,
    pub(super) registry: Arc<ProviderRegistry>,
    pub(super) todo_store: Arc<Mutex<crate::todo::TodoStore>>,
    pub(super) plan_store: Arc<Mutex<crate::plan::PlanDoc>>,
    pub(super) interaction_rx: mpsc::UnboundedReceiver<crate::interaction::InteractionRequest>,
    pub(super) interaction: Arc<crate::interaction::InteractionService>,
    pub(super) storage: Storage,
    pub(super) model_catalog: Arc<crate::model_catalog::ModelCatalog>,
    pub(super) active_session_id: Arc<Mutex<Option<crate::storage::SessionId>>>,
    pub(super) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(super) terminals: Arc<TerminalRegistry>,
    pub(super) subagents: Arc<crate::subagent::SubagentRegistry>,
    pub(super) subagent_runner: Option<crate::tool::SubagentRunner>,
    pub(super) peer_bus: Arc<crate::peer::PeerBus>,
    pub(super) project_root: std::path::PathBuf,
    pub(super) session_project_root: std::path::PathBuf,
    pub(super) terminal: TerminalSession,
    pub(super) ui_receiver: mpsc::UnboundedReceiver<UiEvent>,
    pub(super) runtime_receiver: mpsc::UnboundedReceiver<RuntimeEvent>,
    pub(super) background_spawns: tokio::task::JoinSet<()>,
    pub(super) update_config: crate::config::UpdateConfig,
    pub(super) app: AppState,
    pub(super) current_session_id: SessionId,
    pub(super) goal_service: crate::goal::GoalService,
    pub(super) busy_flag: crate::storage::SharedBusyFlag,
    pub(super) last_model_cache_signature: Option<u64>,
    pub(super) memory: Option<Arc<crate::memory::MemoryService>>,
    pub(super) sink: SharedSink,
    pub(super) tasks: TaskController,
    pub(super) termination_requested: Arc<AtomicBool>,
    pub(super) background_events: tokio::sync::broadcast::Receiver<BackgroundTaskEvent>,
    pub(super) terminal_events: tokio::sync::broadcast::Receiver<TerminalEvent>,
    pub(super) background_wake_events:
        tokio::sync::broadcast::Receiver<crate::background_wake::BackgroundWorkWake>,
    pub(super) pending_background_work_wakes: Vec<crate::background_wake::BackgroundWorkWake>,
    pub(super) subagent_events: tokio::sync::broadcast::Receiver<crate::subagent::SubagentEvent>,
    pub(super) pending_background_wake: Option<Instant>,
    pub(super) pending_peer_wake: Option<PendingPeerWake>,
    pub(super) pending_peer_wait_recheck: Option<PendingPeerWaitRecheck>,
    pub(super) repo_map: RepoMapInjector,
    pub(super) initial_tokenizer: Option<tokio::task::JoinHandle<()>>,
    pub(super) ctrl_c_prompt: Option<CtrlCExitPrompt>,
    /// The last edit of a draft that has not been sent since.
    pub(super) last_typed: Option<Instant>,
    pub(super) deferred_ui_event: Option<UiEvent>,
    pub(super) terminal_input: TerminalInput,
    pub(super) terminal_input_health: TerminalInputHealth,
    #[cfg(unix)]
    pub(super) tty_hangup_watch: TtyHangupWatch,
    pub(super) next_persistence_flush: Instant,
    pub(super) redraw_requested: bool,
    pub(super) next_redraw_at: Instant,
    pub(super) next_goal_refresh_at: Instant,
    pub(super) pending_selection_auto_scroll: Option<PendingSelectionAutoScroll>,
    pub(super) plan_edited_pending: bool,
    pub(super) last_active_persona: crate::agent::ActivePersona,
    pub(super) persisted_signatures: PersistedSnapshotSignatures,
    pub(super) pending_snapshot_flush: Option<tokio::task::JoinHandle<PersistenceFlushResult>>,
    pub(super) snapshot_flush_gate: SnapshotFlushGate,
    pub(super) attention: crate::tui::attention::AttentionTracker,
    pub(super) notify: crate::tui::attention::NotifyMode,
}

impl TuiLoop {
    /// Run until exit or error. The caller owns teardown in both cases.
    pub(super) async fn drive(&mut self) -> Result<()> {
        loop {
            if matches!(self.tick().await?, Flow::Exit) {
                return Ok(());
            }
        }
    }

    async fn tick(&mut self) -> Result<Flow> {
        // Frame budget watch: everything between here and the event poll runs
        // on the UI thread, and a slow segment freezes the app — keypresses
        // (including the Ctrl+C exit dance) queue unread until the next poll.
        // Users report that as "the app hangs"; the warn below names the
        // culprit segment instead of leaving a dark zone in the log.
        let mut frame = Frame::begin();

        if let Some(flow) = self.begin_frame(&mut frame).await? {
            return Ok(flow);
        }
        if let Some(flow) = self.drain_inputs(&mut frame).await? {
            return Ok(flow);
        }
        frame.needs_redraw |= self.apply_saved_trust().await?;
        if let Some(flow) = self.drive_deferred_work(&mut frame).await? {
            return Ok(flow);
        }
        if let Some(flow) = self.refresh_snapshots(&mut frame).await? {
            return Ok(flow);
        }
        if let Some(flow) = self.draw_and_watch(&mut frame).await? {
            return Ok(flow);
        }
        self.signal_attention();
        if let Some(flow) = self.poll_terminal(&mut frame).await? {
            return Ok(flow);
        }
        if let Some(flow) = self.handle_terminal_event(&mut frame).await? {
            return Ok(flow);
        }
        if let Some(flow) = self.finish_frame().await? {
            return Ok(flow);
        }
        Ok(Flow::Continue)
    }

    /// Bell, title and opt-in desktop notice when a long run ends or a
    /// prompt starts waiting on the user.
    fn signal_attention(&mut self) {
        use crate::tui::attention;
        let (running, needs_input) = (
            attention::is_running(self.app.task_state),
            attention::needs_input(self.app.modal.as_ref()),
        );
        let event = self
            .attention
            .observe(running, needs_input, Instant::now())
            .filter(|_| self.notify != attention::NotifyMode::Off);
        if event.is_some() || running {
            // The title keeps the notice until work resumes.
            let notice = event.filter(|_| !running);
            self.redraw_requested |= self.app.activity.notice != notice;
            self.app.activity.notice = notice;
        }
        if let Some(event) = event {
            attention::signal(self.notify, event);
        }
    }

    /// Restores raw mode, reaps a finished snapshot flush, and handles
    /// termination and selection auto-scroll.
    async fn begin_frame(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        // Avoid drawing, restoring raw mode or reading EOF during debounce.
        #[cfg(unix)]
        if self.tty_hangup_watch.poll_hangup() {
            tracing::warn!("terminal disconnected; exiting TUI");
            self.tasks.abort();
            prepare_termination_shutdown(&mut self.app);
            return Ok(Some(Flow::Exit));
        }
        #[cfg(unix)]
        if self.tty_hangup_watch.consecutive_hangups > 0 {
            tokio::time::sleep(EVENT_POLL_TIMEOUT).await;
            return Ok(Some(Flow::Continue));
        }
        match self.terminal.ensure_raw_mode() {
            Ok(true) => {
                tracing::warn!(
                    "terminal raw mode was reset externally; restored it and discarded queued input"
                );
                frame.needs_redraw = true;
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "terminal raw mode was reset and could not be restored; disabled mouse capture"
                );
                if self.app.modes.mouse_capture {
                    self.app
                        .reduce(AppAction::Core(CoreAction::ToggleMouseCapture));
                }
            }
        }

        if self
            .pending_snapshot_flush
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
            && let Some(handle) = self.pending_snapshot_flush.take()
        {
            match handle.await {
                Ok(flush) => apply_persistence_flush_result(
                    flush,
                    self.current_session_id,
                    &mut self.app,
                    &self.agent,
                    &mut self.persisted_signatures,
                ),
                Err(error) => tracing::warn!(
                    session_id = %self.current_session_id,
                    error = %error,
                    "periodic snapshot task failed"
                ),
            }
        }

        // A SIGTERM/SIGHUP (terminal window closed, `kill`, logout) lands here
        // within a frame and exits through bounded cleanup. It is still an
        // interruption, not a successful completion: preserve the snapshot but
        // leave the session explicitly resumable.
        if self.termination_requested.load(Ordering::Relaxed) {
            tracing::info!(
                session_id = %self.current_session_id,
                "received termination signal; exiting cleanly"
            );
            self.tasks.abort();
            prepare_termination_shutdown(&mut self.app);
            return Ok(Some(Flow::Exit));
        }
        if let Some(pending) = self.pending_selection_auto_scroll
            && self.app.selection.pointer_selecting
            && Instant::now() >= pending.due_at
        {
            self.pending_selection_auto_scroll = handle_mouse_event(
                pending.mouse,
                &mut self.app,
                &mut self.ctrl_c_prompt,
                &mut self.terminal,
                &self.action_deps,
                &self.tasks,
                &self.subagents,
            )
            .await?
            .map(|mouse| PendingSelectionAutoScroll {
                mouse,
                due_at: Instant::now() + SELECTION_AUTO_SCROLL_INTERVAL,
            });
            frame.needs_redraw = true;
        } else if !self.app.selection.pointer_selecting {
            self.pending_selection_auto_scroll = None;
        }
        Ok(None)
    }

    /// Drains UI, peer, background, terminal, subagent and runtime channels into the app state.
    async fn drain_inputs(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        self.drain_ui_and_echoes(frame);
        self.drain_task_events(frame).await;
        self.drain_runtime(frame).await;
        // A stopped run must lose its cancellation notice on the first idle draw.
        frame.needs_redraw |=
            clear_stale_ctrl_c_prompt(&mut self.app, &mut self.ctrl_c_prompt, Instant::now());
        // Exit the loop as soon as a runtime event (e.g. a CommandFinished
        // with quit:true from /quit, or the runtime-reducer arm) flips us to
        // Exiting, so we skip one final draw before breaking below.
        if matches!(self.app.task_state, TaskState::Exiting) {
            tracing::info!(
                pending_task = self.tasks.is_busy(),
                "TUI exiting; run loop broken"
            );
            return Ok(Some(Flow::Exit));
        }
        Ok(None)
    }

    fn drain_ui_and_echoes(&mut self, frame: &mut Frame) {
        let mut changed_files = Vec::new();
        frame.needs_redraw |= apply_ui_events_for_frame(
            &mut self.app,
            &mut self.ui_receiver,
            &mut self.deferred_ui_event,
            &mut changed_files,
        );
        record_changed_files(&self.storage, self.current_session_id, changed_files);
        // Outgoing peer messages echo into this session's own chat as blue
        // `you → #N` messages at the send site.
        let peer_echoes = self.peer_bus.drain_echoes();
        if !peer_echoes.is_empty() {
            frame.needs_redraw = true;
        }
        for echo in peer_echoes {
            self.app.reduce(AppAction::Core(CoreAction::PeerMessage {
                source_message_id: None,
                delivery_receipt: None,
                session_id: echo.to_session_id.as_i64(),
                outgoing: true,
                text: echo.body,
            }));
        }
    }

    async fn drain_task_events(&mut self, frame: &mut Frame) {
        frame.needs_redraw |= drain_background_and_terminal_channels(
            &mut self.background_events,
            &mut self.terminal_events,
            &mut self.app,
            &self.background_tasks,
            &self.terminals,
            &mut self.pending_background_wake,
        )
        .await;
        frame.needs_redraw |= drain_background_work_wakes(
            &mut self.background_wake_events,
            &mut self.pending_background_work_wakes,
            &mut self.app,
            &mut self.tasks,
            &mut self.pending_background_wake,
            WakeHandles {
                agent: self.agent.clone(),
                sink: self.sink.clone(),
                background_tasks: &self.background_tasks,
                terminals: &self.terminals,
                subagents: &self.subagents,
                peer_bus: &self.peer_bus,
            },
        )
        .await;

        // Subagent activity: while `/subagents` is open, keep its snapshot fresh
        // so it updates live. Each snapshot deep-clones the run's activity and
        // result (up to ~18 KB), so the work stays gated on the modal being open.
        frame.needs_redraw |= drain_subagent_channel(
            &mut self.subagent_events,
            &mut self.app,
            &self.subagents,
            &mut self.pending_background_wake,
        );
    }

    async fn drain_runtime(&mut self, frame: &mut Frame) {
        let registry_before_drain = Arc::as_ptr(&self.registry);
        let catalog_before_drain = Arc::as_ptr(&self.model_catalog);
        frame.needs_redraw |= drain_runtime_events_for_frame(
            &mut self.runtime_receiver,
            &mut self.app,
            &self.tasks,
            RuntimeDrainState {
                ui_receiver: &mut self.ui_receiver,
                deferred_ui_event: &mut self.deferred_ui_event,
                current_session_id: &mut self.current_session_id,
                persisted_signatures: &mut self.persisted_signatures,
                model_catalog: &mut self.model_catalog,
                registry: &mut self.registry,
                last_model_cache_signature: &mut self.last_model_cache_signature,
                pending_peer_wake: &mut self.pending_peer_wake,
                pending_peer_wait_recheck: &mut self.pending_peer_wait_recheck,
                repo_map: &mut self.repo_map,
                background_spawns: &mut self.background_spawns,
            },
            RuntimeEventDrainDeps {
                storage: &self.storage,
                agent: &self.agent,
                active_session_id: &self.active_session_id,
                project_root: &self.session_project_root,
                plan_store: &self.plan_store,
                session_store: &self.session_store,
                background_tasks: &self.background_tasks,
                terminals: &self.terminals,
                peer_bus: &self.peer_bus,
                memory: &self.memory,
            },
        )
        .await;
        // A `/refresh` swapped the registry/catalog handles; re-install them in
        // the dispatcher's persona-model deps so future runs resolve models
        // against the fresh catalog.
        if Arc::as_ptr(&self.registry) != registry_before_drain
            || Arc::as_ptr(&self.model_catalog) != catalog_before_drain
        {
            RuntimeActionDeps::replace_catalog(
                &mut self.action_deps,
                self.registry.clone(),
                self.model_catalog.clone(),
            );
            self.tasks
                .set_persona_model_deps(crate::tui::task::PersonaModelDeps {
                    agent: self.agent.clone(),
                    session_store: self.session_store.clone(),
                    registry: self.registry.clone(),
                    model_catalog: self.model_catalog.clone(),
                    custom_agents: self.app.resources.custom_agents.clone(),
                });
        }
        // ToolStarted and SubagentEvent travel over separate channels. Reconcile
        // after every runtime drain so a completion observed on an earlier frame
        // still closes a transcript row that arrives later.
        frame.needs_redraw |= apply_completed_subagent_tool_calls(&mut self.app, &self.subagents);
        // The repo map also builds a report. Defer both until the local
        // tokenizer is warm, but never block input or send a stale report.
        if self
            .initial_tokenizer
            .as_ref()
            .is_some_and(|job| !job.is_finished())
        {
            return;
        }
        if let Some(report) = self.repo_map.try_apply_when_idle(&self.agent) {
            self.app.latest_context_report = Some(report);
            frame.needs_redraw = true;
        }
        if self.initial_tokenizer.is_some() {
            if self.app.latest_context_report.is_none() {
                let Ok(agent) = self.agent.try_lock() else {
                    return;
                };
                self.app.latest_context_report = Some(agent.context_report());
                frame.needs_redraw = true;
            }
            self.initial_tokenizer = None;
        }
    }

    /// Starts queued plans, deferred commands, wakes, interaction prompts and goals when the agent is free.
    async fn drive_deferred_work(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        self.drive_plan_and_queue(frame).await;
        self.drive_wakes(frame).await;
        if let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
            request_id,
            ..
        })) = self.app.modal.as_ref()
            && !self.interaction.is_pending(*request_id).await
        {
            self.app.dismiss_modal();
            push_command_message(
                &mut self.app,
                CommandOutputKind::Status,
                "Question resolved; work continues. Use /questions for pending questions.",
            );
            frame.needs_redraw = true;
        }
        for id in self.app.modal_ui.hidden_questions.clone() {
            if !self.interaction.is_pending(id).await {
                self.app.modal_ui.hidden_questions.remove(&id);
                frame.needs_redraw = true;
            }
        }
        if !is_typing(self.last_typed, Instant::now()) {
            frame.needs_redraw |=
                apply_interaction_request(&mut self.app, &mut self.interaction_rx);
        }
        frame.needs_redraw |= super::goal::maybe_start_goal(
            &mut self.app,
            &mut self.tasks,
            &self.goal_service,
            &self.agent,
            &self.sink,
        )
        .await;

        if Instant::now() >= self.next_goal_refresh_at {
            frame.needs_redraw |= super::goal::sync_goal_snapshot(
                &mut self.app,
                &self.tasks,
                &self.goal_service,
                &self.storage,
            )
            .await;
            self.next_goal_refresh_at = Instant::now() + Duration::from_secs(1);
        }

        Ok(None)
    }

    async fn drive_plan_and_queue(&mut self, frame: &mut Frame) {
        // Drive phase auto-advance from this unconditional per-frame site, not
        // only the poll_finished site. The AgentFinished reducer sets
        // phase_advance + Idle at the top-of-loop drain, which can land a frame
        // *after* poll_finished already reaped (take()s) the run handle — so a
        // poll_finished-only driver would miss the signal and the phased plan
        // would stall after the first phase. maybe_advance self-gates on
        // idle + !is_busy + phase_advance.take(), so it is a cheap no-op
        // otherwise. Deferred commands run before phase advancement at both
        // dispatch sites; queued user input remains last in the idle slot.
        // Starting a new plan protects and clears the previous canvas before
        // any deferred command can act on it. It takes priority over phase
        // advancement and queued work.
        let started_new_plan = maybe_start_new_plan(
            &mut self.app,
            &mut self.tasks,
            NewPlanContext {
                agent: self.agent.clone(),
                sink: self.sink.clone(),
                repo_map: &mut self.repo_map,
                storage: &self.storage,
                current_session_id: self.current_session_id,
                plan_store: self.plan_store.clone(),
            },
        )
        .await;
        frame.needs_redraw |= started_new_plan;
        frame.needs_redraw |=
            maybe_report_empty_fresh_plan(&mut self.app, &mut self.tasks, &self.plan_store).await;
        if !started_new_plan {
            let started_deferred = start_next_deferred_command_if_idle(
                &mut self.app,
                &mut self.tasks,
                self.agent.clone(),
                self.session_store.clone(),
                &self.project_root,
                DeferredCommandDeps {
                    registry: self.registry.clone(),
                    model_catalog: self.model_catalog.clone(),
                    storage: Some(&self.storage),
                },
            )
            .await;
            frame.needs_redraw |= started_deferred;
            let advanced = !started_deferred
                && maybe_advance_plan_phase(
                    &mut self.app,
                    &mut self.tasks,
                    self.agent.clone(),
                    self.sink.clone(),
                    self.todo_store.clone(),
                    self.plan_store.clone(),
                    &mut self.repo_map,
                )
                .await;
            frame.needs_redraw |= advanced;
            if !started_deferred && !advanced {
                frame.needs_redraw |= start_pending_queued_run_if_idle(
                    &mut self.app,
                    &mut self.tasks,
                    self.agent.clone(),
                    self.sink.clone(),
                    &mut self.repo_map,
                    &self.registry,
                    &self.model_catalog,
                )
                .await;
            }
        }
    }

    async fn drive_wakes(&mut self, frame: &mut Frame) {
        frame.needs_redraw |= maybe_start_background_wake(
            &mut self.pending_background_wake,
            &mut self.app,
            &mut self.tasks,
            WakeHandles {
                agent: self.agent.clone(),
                sink: self.sink.clone(),
                background_tasks: &self.background_tasks,
                terminals: &self.terminals,
                subagents: &self.subagents,
                peer_bus: &self.peer_bus,
            },
        )
        .await;
        frame.needs_redraw |= maybe_start_peer_wake(
            &mut self.pending_peer_wake,
            &mut self.app,
            &mut self.tasks,
            self.agent.clone(),
            self.sink.clone(),
            &self.peer_bus,
        )
        .await;
        maybe_recheck_peer_wait(
            &mut self.pending_peer_wait_recheck,
            &self.app,
            &self.tasks,
            &self.peer_bus,
        )
        .await;
    }

    /// Ticks animations, syncs todo/plan snapshots, flushes persistence and refreshes derived status.
    async fn refresh_snapshots(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        self.app.reduce(AppAction::Core(CoreAction::Tick));
        frame.needs_redraw |= crate::tui::inspect::poll(&mut self.app);
        if let Some(extensions) = &self.app.resources.extensions {
            let loading = extensions.loading_mcp_count();
            frame.needs_redraw |= loading != self.app.resources.mcp_loading || loading > 0;
            self.app.resources.mcp_loading = loading;
            if let Some(crate::tui::event::ModalKind::Manager(
                crate::tui::event::ManagerModal::McpServers { rows, .. },
            )) = &mut self.app.modal
            {
                let current = crate::tui::mcp::mcp_server_rows(extensions.mcp_snapshot());
                frame.needs_redraw |= *rows != current;
                *rows = current;
            }
        }
        // A growing bonsai animates at the poll cadence; without this the
        // idle loop repaints once a second and the growth would stutter.
        if self.app.bonsai_growing() {
            frame.needs_redraw = true;
        }
        frame.needs_redraw |= sync_todo_snapshot(&mut self.app, &self.todo_store);
        if let Ok(plan) = self.plan_store.try_lock() {
            frame.needs_redraw |= sync_plan_store_snapshot(
                &mut self.app,
                &plan,
                self.tasks.active_agent_mode(),
                &mut self.plan_edited_pending,
            );
        }
        let plan_run_busy = self.app.task_state.is_busy() || self.tasks.is_busy();
        frame.needs_redraw |= show_plan_top_when_ready(
            &mut self.app,
            self.tasks.active_agent_mode(),
            plan_run_busy,
            &mut self.plan_edited_pending,
        );

        frame.needs_redraw |= refresh_cached_model_choices(
            &mut self.app,
            &self.session_store,
            &self.registry,
            &self.model_catalog,
            &mut self.last_model_cache_signature,
        );
        if self.startup_trust.is_none()
            && self.app.onboarding.saved_trust.is_none()
            && (take_launch_prompt(&mut self.app, &self.tasks, self.current_session_id)
                || send_held_task(
                    &mut self.app,
                    &self.tasks,
                    &self.session_store,
                    &self.registry,
                ))
        {
            self.redraw_requested = true;
            return self.on_submit(KeyIntent::Submit).await;
        }

        self.schedule_snapshot_flush(frame);
        self.reconcile_activity(frame).await?;
        if mirror_run_status(&mut self.app, &self.tasks, &self.subagents, &self.busy_flag) {
            self.redraw_requested = true;
        }

        Ok(None)
    }

    fn schedule_snapshot_flush(&mut self, frame: &mut Frame) {
        let now = Instant::now();
        if now >= self.next_persistence_flush && self.pending_snapshot_flush.is_none() {
            // `is_busy` covers a run holding the agent lock (agent state can
            // change under it); the gate's bounded heartbeat covers anything
            // that settles just after a run releases it.
            if self.snapshot_flush_gate.needs_flush(
                self.current_session_id,
                &self.app,
                self.tasks.is_busy(),
            ) {
                let persist_started = Instant::now();
                self.pending_snapshot_flush = Some(spawn_changed_snapshot_flush(
                    &self.storage,
                    self.current_session_id,
                    &self.app,
                    &self.agent,
                    self.persisted_signatures,
                ));
                frame.persist = persist_started.elapsed();
            }
            self.next_persistence_flush = now + PERSISTENCE_FLUSH_INTERVAL;
        }
    }

    async fn reconcile_activity(&mut self, frame: &mut Frame) -> Result<()> {
        let activity = self.tasks.reconcile_session_activity().await?;
        if let Some(activity) = activity {
            if activity.active
                && !self.tasks.is_busy()
                && self
                    .tasks
                    .session_active_budget_exhausted(activity.active_run_ms)
            {
                if let Some(runner) = &self.subagent_runner {
                    runner.cancel_all_running();
                }
                frame.needs_redraw = true;
            }
            if activity.active {
                self.app.mark_run_started(Instant::now());
            } else {
                self.app.mark_run_finished(Instant::now());
            }
        }
        // The live session clock rides this same tick: the ledger is shared with
        // the interaction service and a snapshot is a lock-free read, so the
        // header can show what the run is charging without a new timer, a new
        // storage read, or the agent lock a live run holds. Only a live run gets
        // a reading: the ledger keeps the finished run's intervals until the next
        // run re-anchors, so an unguarded snapshot would keep advertising compute
        // beside the frozen run timer.
        let session_clock = if self.app.activity.started_at.is_some() {
            session_clock_label(self.interaction.timing().map(|ledger| ledger.snapshot()))
        } else {
            None
        };
        if self.app.activity.session_clock_label != session_clock {
            self.app.activity.session_clock_label = session_clock;
            frame.needs_redraw = true;
        }
        Ok(())
    }

    /// Draws when due, then checks exit and the slow-frame watchdog.
    async fn draw_and_watch(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        if frame.needs_redraw {
            self.redraw_requested = true;
        }
        let mut frame_draw = Duration::ZERO;
        let now = Instant::now();
        if should_draw_frame(self.redraw_requested, now, self.next_redraw_at) {
            let draw_started = Instant::now();
            draw_tui_frame(&mut self.terminal, &mut self.app)?;
            frame_draw = draw_started.elapsed();
            self.redraw_requested = false;
            self.next_redraw_at = Instant::now()
                + redraw_interval(
                    any_task_active(
                        &self.app,
                        &self.tasks,
                        &self.subagents,
                        &self.background_tasks,
                        &self.terminals,
                    )
                    .await,
                );
        }

        if matches!(self.app.task_state, TaskState::Exiting) {
            tracing::info!(
                pending_task = self.tasks.is_busy(),
                "TUI exiting; run loop broken"
            );
            return Ok(Some(Flow::Exit));
        }

        // Name the culprit when a frame's work starved the input path. 500ms is
        // 10 poll periods — users feel it as a hang, and a queued Ctrl+C exit
        // sits unread the whole time.
        let frame_work = frame.started.elapsed();
        if frame_work >= SLOW_FRAME_WARN_THRESHOLD {
            tracing::warn!(
                frame_work_ms = frame_work.as_millis() as u64,
                persist_ms = frame.persist.as_millis() as u64,
                draw_ms = frame_draw.as_millis() as u64,
                task_state = ?self.app.task_state,
                "slow UI frame; input (incl. Ctrl+C) was starved this long"
            );
        }

        Ok(None)
    }

    /// Polls for terminal input, recording poll health.
    async fn poll_terminal(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        self.terminal_input
            .put_back(super::super::terminal_background::take_typed());
        let poll_started_at = Instant::now();
        // CPU-time bracket around the blocking poll (no await between the two
        // readings, so both observe the same OS thread).
        let poll_cpu_started = thread_cpu_time();
        frame.has_terminal_event = match self.terminal_input.poll(EVENT_POLL_TIMEOUT) {
            Ok(has_event) => has_event,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => false,
            Err(err) => {
                tracing::warn!(error = %err, "terminal event poll failed; exiting TUI");
                self.tasks.abort();
                prepare_termination_shutdown(&mut self.app);
                return Ok(Some(Flow::Exit));
            }
        };
        let poll_cpu_spent = match (poll_cpu_started, thread_cpu_time()) {
            (Some(started), Some(ended)) => ended.saturating_sub(started),
            _ => Duration::ZERO,
        };
        if self.terminal_input_health.record_poll(
            frame.has_terminal_event,
            poll_started_at.elapsed(),
            poll_cpu_spent,
        ) {
            tracing::warn!(
                fast_empty_polls = self.terminal_input_health.fast_empty_polls,
                busy_empty_polls = self.terminal_input_health.busy_empty_polls,
                poll_timeout_ms = EVENT_POLL_TIMEOUT.as_millis() as u64,
                "terminal input appears disconnected; exiting TUI"
            );
            self.tasks.abort();
            prepare_termination_shutdown(&mut self.app);
            return Ok(Some(Flow::Exit));
        }
        // An open popup may be the theme picker, which shows a preview.
        if !frame.has_terminal_event
            && self.app.modal.is_none()
            && super::super::terminal_background::ask_again(self.last_typed)
        {
            self.redraw_requested = true;
        }

        Ok(None)
    }

    /// Reads and dispatches one terminal event (key, mouse, paste, resize).
    async fn handle_terminal_event(&mut self, frame: &mut Frame) -> Result<Option<Flow>> {
        if frame.has_terminal_event {
            let terminal_event = match self.terminal_input.read() {
                Ok(event) => Some(event),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => None,
                Err(err) => {
                    tracing::warn!(error = %err, "terminal event read failed; exiting TUI");
                    self.tasks.abort();
                    prepare_termination_shutdown(&mut self.app);
                    return Ok(Some(Flow::Exit));
                }
            };
            // Pointer motion is discarded wholesale (see
            // `terminal_event_is_pointer_motion`): it must not request a
            // redraw, clear the Ctrl+C prompt, or pay the terminal-size ioctl.
            let terminal_event = terminal_event.filter(|event| {
                self.pending_selection_auto_scroll.is_some()
                    || !terminal_event_is_pointer_motion(event)
            });
            if let Some(terminal_event) = terminal_event {
                self.redraw_requested = true;
                if terminal_event_requests_immediate_redraw(&terminal_event) {
                    let draw_started = Instant::now();
                    draw_tui_frame(&mut self.terminal, &mut self.app)?;
                    let frame_draw = draw_started.elapsed();
                    self.redraw_requested = false;
                    self.next_redraw_at = Instant::now()
                        + redraw_interval(
                            any_task_active(
                                &self.app,
                                &self.tasks,
                                &self.subagents,
                                &self.background_tasks,
                                &self.terminals,
                            )
                            .await,
                        );
                    if frame_draw >= SLOW_FRAME_WARN_THRESHOLD {
                        tracing::warn!(
                            draw_ms = frame_draw.as_millis() as u64,
                            task_state = ?self.app.task_state,
                            "slow immediate resize redraw"
                        );
                    }
                }
                match terminal_event {
                    Event::Key(key) => {
                        if let Some(flow) = self.on_key_event(key).await? {
                            return Ok(Some(flow));
                        }
                    }
                    Event::Mouse(mouse) => self.on_mouse_event(mouse).await?,
                    Event::Paste(text) => {
                        handle_paste_event(
                            text,
                            &mut self.app,
                            &mut self.ctrl_c_prompt,
                            &self.registry,
                            &self.model_catalog,
                        );
                    }
                    _ => {}
                }
            }
        }

        Ok(None)
    }

    /// Maps one key press to an intent and dispatches it: actions, submits,
    /// command input and plain character insertion.
    async fn on_key_event(&mut self, key: crossterm::event::KeyEvent) -> Result<Option<Flow>> {
        use crossterm::event::KeyCode;
        // A resize or the key opening a confirmation may still be waiting for
        // its first redraw. Never accept a destructive answer in that gap.
        if matches!(key.code, KeyCode::Enter | KeyCode::Char('y' | 'Y'))
            && self
                .app
                .modal
                .as_ref()
                .is_some_and(ModalKind::is_confirmation)
            && (self.app.modal_ui.modal_body_rect.get().is_none()
                || crate::tui::widgets::modal::decision_obscured(
                    &self.app,
                    self.terminal.terminal_mut().size()?.into(),
                ))
        {
            return Ok(None);
        }
        let intent = map_key(key, &self.app);
        if matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(
                ModalAction::OnboardingMove(_) | ModalAction::OnboardingSubmit
            ))
        ) && matches!(
            self.app.modal,
            Some(ModalKind::Wizard(
                crate::tui::event::WizardModal::Onboarding {
                    step: crate::onboarding::FirstRunStep::Safety,
                    ..
                }
            ))
        ) && !crate::tui::widgets::modal::safety_choices_fit(
            self.terminal.terminal_mut().size()?.into(),
        ) {
            return Ok(None);
        }
        if self.app.scroll.composer_hidden && requires_composer(&intent) {
            // The composer is not drawn on this short terminal: typing or
            // Enter here would edit or send a draft nobody can see.
            return Ok(None);
        }
        if clears_ctrl_c_prompt(&intent) {
            clear_ctrl_c_prompt(&mut self.app, &mut self.ctrl_c_prompt);
        }
        if requires_composer(&intent) {
            let edits = matches!(
                intent,
                KeyIntent::Insert(_) | KeyIntent::Action(AppAction::Input(_))
            );
            self.last_typed = edits.then(Instant::now);
        }
        match intent {
            KeyIntent::Action(action) => {
                if let Some(flow) = self.on_key_action(action).await? {
                    return Ok(Some(flow));
                }
            }
            KeyIntent::Quit => return Ok(Some(self.quit())),
            KeyIntent::CancelOrQuit => {
                if handle_ctrl_c(
                    &mut self.app,
                    &mut self.tasks,
                    &mut self.ctrl_c_prompt,
                    &self.subagents,
                    self.subagent_runner.as_ref(),
                ) {
                    return Ok(Some(Flow::Exit));
                }
            }
            KeyIntent::Steer => {
                steer_active_run(&mut self.app, &self.tasks);
            }
            KeyIntent::StopHint => set_ctrl_c_prompt(
                &mut self.app,
                &mut self.ctrl_c_prompt,
                CtrlCExitPromptKind::StopHint,
                Instant::now(),
            ),
            KeyIntent::EditDraft => {
                editor::edit_draft(
                    &mut self.terminal,
                    &mut self.app,
                    &self.termination_requested,
                )
                .await?;
                self.terminal_input = TerminalInput::default();
                self.last_typed = Some(Instant::now());
                self.redraw_requested = true;
            }
            KeyIntent::StopShell => {
                self.tasks.interrupt_foreground();
                self.app.activity.phase = Some("Stopping command".to_string());
            }
            intent @ (KeyIntent::Submit | KeyIntent::SubmitReplacement(_)) => {
                if let Some(flow) = self.on_submit(intent).await? {
                    return Ok(Some(flow));
                }
            }
            KeyIntent::Insert(ch) => {
                // Typing from another pane hands focus back to the composer
                // first; the keymap only does that with no modal open.
                if self.app.modal.is_none() && self.app.focus != Focus::Input {
                    self.app
                        .reduce(AppAction::Core(CoreAction::SetFocus(Focus::Input)));
                }
                self.app
                    .reduce(AppAction::Input(InputAction::InputChar(ch)));
            }
            KeyIntent::Noop => {}
        }
        Ok(None)
    }

    /// Dispatches a keybound [`AppAction`]: budget-warning submit, the
    /// `/subagents` refresh, then the runtime action table.
    async fn on_key_action(&mut self, action: AppAction) -> Result<Option<Flow>> {
        if matches!(action, AppAction::Picker(PickerAction::BudgetWarningSubmit)) {
            if let Some(submission) = take_budget_warning_submission(&mut self.app) {
                self.dispatch_submission(submission).await?;
            }
            return Ok(Some(Flow::Continue));
        }
        if matches!(action, AppAction::Context(ContextAction::ContextCompact))
            && self
                .app
                .inspector()
                .is_some_and(|view| view.state.overview.confirm_compact)
        {
            return self.compact_from_inspector().await;
        }
        prepare_inspection(&action, &mut self.app, &self.action_deps, &self.subagents).await;
        // The Alt+S keybind opens `/subagents` from the cached
        // snapshot; refresh it first so the modal opens to
        // current data even though live refresh (above) is
        // gated on the modal being open.
        if matches!(action, AppAction::Modal(ModalAction::OpenSubtaskList)) {
            self.app
                .reduce(AppAction::Modal(ModalAction::RefreshSubtaskList {
                    subtasks: self.subagents.list(),
                }));
        }
        let mut persistence = PersistenceCommandState {
            current_session_id: &mut self.current_session_id,
            signatures: &mut self.persisted_signatures,
        };
        let result = handle_runtime_action(
            action,
            &mut self.app,
            &mut self.tasks,
            self.action_deps.clone(),
            &mut persistence,
        )
        .await;
        if let RuntimeActionResult::Unhandled(action) = result {
            apply_action_with_task_side_effects(*action, &mut self.app, &self.tasks);
        }
        Ok(None)
    }

    /// Runs `/compact` for the context inspector. The composer carries the
    /// command, so whatever was being written there is put back afterwards.
    async fn compact_from_inspector(&mut self) -> Result<Option<Flow>> {
        if self.app.task_state.is_busy() {
            if let Some(view) = self.app.inspector_mut() {
                view.state.overview.confirm_compact = false;
                view.state.overview.notice =
                    Some("Wait until the current run ends, then try again.".to_string());
            }
            return Ok(None);
        }
        let draft = self.app.composer.content();
        self.app.reduce(AppAction::Modal(ModalAction::CloseModal));
        let flow = self
            .on_submit(KeyIntent::SubmitReplacement("/compact".to_string()))
            .await?;
        if self.app.composer.content().text.is_empty() {
            self.app.composer.restore_content(draft);
        }
        Ok(flow)
    }

    /// Handles Enter (and replacement submit): slash commands first, then
    /// starting or queueing a run.
    async fn on_submit(&mut self, intent: KeyIntent) -> Result<Option<Flow>> {
        if let KeyIntent::SubmitReplacement(replacement) = &intent {
            self.app
                .reduce(AppAction::Input(InputAction::CompleteInputTo(
                    replacement.clone(),
                )));
        }
        self.app.onboarding.launch_in = None;
        // A prompt argument is never a request to run a local shell command.
        if !self.app.is_launch_prompt()
            && submit_shell_draft(
                &mut self.app,
                &mut self.tasks,
                &self.agent,
                &self.action_deps.sink,
            )
        {
            return Ok(Some(Flow::Continue));
        }
        // Snapshot the composer once: `input` is the
        // placeholder display text used for slash-command
        // detection and the transcript, while
        // `submission.input` carries the expanded model
        // payload (chip text spliced in, images attached).
        let Some(mut submission) = resolve_composer_submit(&mut self.app) else {
            return Ok(Some(Flow::Continue));
        };
        let model_work = match &submission.route {
            SubmissionRoute::Composer(input) => submitted_input_dispatches_model_work(input),
            SubmissionRoute::LaunchPrompt
            | SubmissionRoute::CustomPrompt
            | SubmissionRoute::SplitGoal
            | SubmissionRoute::Queue(_) => true,
        };
        if matches!(self.app.task_state, TaskState::Idle)
            && model_work
            && hold_until_connected(&mut self.app, &submission, &self.action_deps).await
        {
            return Ok(Some(Flow::Continue));
        }
        if matches!(self.app.task_state, TaskState::Idle) && model_work {
            let Some(ready) =
                open_budget_warning_if_reached(&mut self.app, &self.tasks, &self.agent, submission)
                    .await
            else {
                return Ok(Some(Flow::Continue));
            };
            submission = ready;
        }
        self.dispatch_submission(submission).await
    }

    fn quit(&mut self) -> Flow {
        self.tasks.abort();
        clear_ctrl_c_prompt(&mut self.app, &mut self.ctrl_c_prompt);
        self.app.reduce(AppAction::Core(CoreAction::SetTaskState(
            TaskState::Exiting,
        )));
        Flow::Exit
    }

    async fn dispatch_submission(
        &mut self,
        submission: ResolvedSubmission,
    ) -> Result<Option<Flow>> {
        self.app.onboarding.launch_prompt = None;
        if let SubmissionRoute::Composer(input) = &submission.route {
            // As a command task, it would first wait for the agent and for a
            // context report nobody will read.
            if input.trim() == "/quit" && matches!(self.app.task_state, TaskState::Idle) {
                return Ok(Some(self.quit()));
            }
            let mut persistence = PersistenceCommandState {
                current_session_id: &mut self.current_session_id,
                signatures: &mut self.persisted_signatures,
            };
            if handle_toplevel_submit_command(
                input,
                &mut self.app,
                &mut self.tasks,
                self.action_deps.clone(),
                &mut persistence,
                ToplevelCommandCtx {
                    subagents: &self.subagents,
                    peer_bus: &self.peer_bus,
                    update_config: &self.update_config,
                    goal: &self.goal_service,
                },
            )
            .await
            {
                return Ok(Some(Flow::Continue));
            }
            if let Some(command) = idle_slash_command(input) {
                // Every inline command echoes into the
                // transcript the same way; the arms below do
                // only their distinctive work.
                self.app
                    .reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
                self.app
                    .reduce(AppAction::Input(InputAction::SubmitCommandInput(
                        input.clone(),
                    )));
                let mut persistence = PersistenceCommandState {
                    current_session_id: &mut self.current_session_id,
                    signatures: &mut self.persisted_signatures,
                };
                handle_idle_slash_command(
                    command,
                    input,
                    &mut self.app,
                    &mut self.tasks,
                    self.action_deps.clone(),
                    &mut persistence,
                )
                .await;
                return Ok(Some(Flow::Continue));
            }
        }
        if submit_and_start_run(
            submission,
            &mut self.app,
            &mut self.tasks,
            self.action_deps.clone(),
            &mut self.repo_map,
        )
        .await
        {
            return Ok(Some(Flow::Continue));
        }
        Ok(None)
    }

    /// Applies a mouse event, or just retargets the armed edge auto-scroll.
    async fn on_mouse_event(&mut self, mouse: crossterm::event::MouseEvent) -> Result<()> {
        // While edge auto-scroll is armed, all-motion events update
        // its stored pointer position. The timer above applies the
        // drag at a fixed cadence, rather than scrolling at the
        // terminal's potentially much higher motion-event rate.
        if matches!(mouse.kind, crossterm::event::MouseEventKind::Moved)
            && let Some(pending) = self.pending_selection_auto_scroll.as_mut()
        {
            pending.mouse = crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
                ..mouse
            };
        } else {
            self.pending_selection_auto_scroll = handle_mouse_event(
                mouse,
                &mut self.app,
                &mut self.ctrl_c_prompt,
                &mut self.terminal,
                &self.action_deps,
                &self.tasks,
                &self.subagents,
            )
            .await?
            .map(|mouse| PendingSelectionAutoScroll {
                mouse,
                due_at: Instant::now() + SELECTION_AUTO_SCROLL_INTERVAL,
            });
        }
        Ok(())
    }

    /// Reaps a finished agent task and reconciles persona changes.
    async fn finish_frame(&mut self) -> Result<Option<Flow>> {
        if reap_finished_task(&mut self.app, &mut self.tasks).await {
            self.redraw_requested = true;
            // Do not dispatch a replacement here. `AgentFinished` may still be
            // queued; the next frame drains it before the unconditional idle
            // dispatch site starts plans, commands, phases, or queued input.
            // A persona selected while the run was in flight was deliberately
            // not applied mid-run (the busy guard skipped it). Apply it now
            // that the run ended — completed, failed, or interrupted alike.
            // When one of the dispatchers above already started a follow-up
            // run, its busy guard makes this a no-op (each dispatch sets its
            // own persona anyway).
            sync_agent_mode_and_refresh(&mut self.app, self.agent.clone()).await;
            apply_idle_persona_model(&mut self.app, &self.tasks, &mut self.redraw_requested).await;
        }

        // After all event processing for the frame, a view change (Tab, `1`,
        // `2`, mouse, implement_plan, review_changes) means the selected agent
        // persona changed, so the tool-schema count in the persisted context
        // report is stale. Regenerate it before the next draw.
        //
        // A persona change never cancels an in-flight run: the running turn
        // captured its persona at dispatch and keeps it — the user may just be
        // peeking at the plan canvas mid-implementation, and the review agent's
        // first finding auto-opens that canvas under the reviewer's feet
        // (regression: session 7, the finding's own auto-open cancelled the
        // review 228µs after it was recorded). While busy this sync is a no-op
        // (its internal guard); the post-completion sync in the poll_finished
        // block applies the selection once the run ends, and every dispatch
        // path sets its persona explicitly, so the next user-sent run always
        // starts under the newly selected persona.
        if self.app.persona.active_persona != self.last_active_persona {
            self.last_active_persona = self.app.persona.active_persona.clone();
            sync_agent_mode_and_refresh(&mut self.app, self.agent.clone()).await;
            // Idle persona switch: apply the new persona's model right away so
            // the meta line names the model the next run will actually use.
            // While busy this skips; dispatch applies it when the run starts.
            apply_idle_persona_model(&mut self.app, &self.tasks, &mut self.redraw_requested).await;
            self.redraw_requested = true;
        }
        Ok(None)
    }
}

/// These intents edit or send the draft or cycle the autonomy indicator.
/// Drop them when the terminal cannot draw the composer and its footer
/// (see [`crate::tui::layout::composer_visible`]).
/// How long typing must pause before a prompt may open. A prompt answers to
/// single letters, so one opening mid-word would read the next as its answer.
const TYPING_PAUSE: Duration = Duration::from_secs(1);

fn is_typing(last_typed: Option<Instant>, now: Instant) -> bool {
    last_typed.is_some_and(|at| now.saturating_duration_since(at) < TYPING_PAUSE)
}

fn requires_composer(intent: &KeyIntent) -> bool {
    matches!(
        intent,
        KeyIntent::Submit
            | KeyIntent::SubmitReplacement(_)
            | KeyIntent::Steer
            | KeyIntent::EditDraft
            | KeyIntent::Insert(_)
            | KeyIntent::Action(
                AppAction::Input(_) | AppAction::Core(CoreAction::CycleApprovalLevel)
            )
    )
}

#[cfg(test)]
mod hidden_composer_tests {
    use super::*;

    #[test]
    fn a_prompt_waits_for_typing_to_pause() {
        let now = Instant::now();
        assert!(!is_typing(None, now), "nothing typed since the last send");
        assert!(is_typing(Some(now), now + TYPING_PAUSE / 2));
        assert!(!is_typing(Some(now), now + TYPING_PAUSE));
    }

    #[test]
    fn composer_edits_are_classified() {
        assert!(requires_composer(&KeyIntent::Submit));
        assert!(requires_composer(&KeyIntent::SubmitReplacement(
            "/help".to_string()
        )));
        assert!(requires_composer(&KeyIntent::Steer));
        assert!(requires_composer(&KeyIntent::EditDraft));
        assert!(requires_composer(&KeyIntent::Action(AppAction::Core(
            CoreAction::CycleApprovalLevel
        ))));
        assert!(requires_composer(&KeyIntent::Insert('x')));
        assert!(requires_composer(&KeyIntent::Action(AppAction::Input(
            InputAction::InputChar('x')
        ))));
        assert!(!requires_composer(&KeyIntent::CancelOrQuit));
        assert!(!requires_composer(&KeyIntent::Quit));
        assert!(!requires_composer(&KeyIntent::Action(AppAction::Scroll(
            ScrollAction::ScrollCurrent(-1)
        ))));
    }

    #[test]
    fn composer_height_threshold_is_ten_rows() {
        assert!(!crate::tui::layout::composer_visible(
            ratatui::layout::Rect::new(0, 0, 80, 9)
        ));
        assert!(crate::tui::layout::composer_visible(
            ratatui::layout::Rect::new(0, 0, 80, 10)
        ));
    }
}
