//! From the assembled runtime to the first frame.
//!
//! The order of the steps in [`start`] matters. Each comment there says why a
//! step has to come before or after another.

use super::*;

/// The terminal, already set up.
pub(super) struct Screen {
    pub(super) terminal: TerminalSession,
    #[cfg(unix)]
    pub(super) tty_hangup_watch: TtyHangupWatch,
}

/// Set up the app, its session and its tasks for the event loop.
pub(super) async fn start(mut runtime: TuiRuntime, screen: Screen) -> Result<driver::TuiLoop> {
    let branch = git_branch(&runtime.project_root);
    let path_search = start_path_search(&runtime.project_root);
    let (ui_sender, ui_receiver) = mpsc::unbounded_channel();
    let (runtime_sender, runtime_receiver) = mpsc::unbounded_channel();
    let mut background_spawns = tokio::task::JoinSet::new();
    // Build the repository map off the startup path: a large repo's tree walk
    // must never block the first frame. It is injected into the agent's context
    // via `WorkspaceEvent::RepoMapReady` once ready.
    let repo_map_watch = spawn_repo_map_build(runtime.project_root.clone(), runtime_sender.clone());
    let update_config = runtime.agent.config().update.clone();
    spawn_startup_background_tasks(
        &runtime.project_root,
        &branch,
        &runtime.peer_bus,
        &runtime.storage,
        &update_config,
        &runtime_sender,
        &mut background_spawns,
    );
    let settings =
        load_startup_settings(&runtime.storage, &runtime.session_store, &runtime.registry).await?;
    let first_run_step = settings.first_run_step;
    let mut app = initial_app(&runtime, &settings, &screen.terminal, branch).await;
    if let Some(path_search) = path_search {
        app.set_path_search(path_search);
    }
    let NewSession {
        id: mut current_session_id,
        busy_flag,
        interrupted,
    } = open_session(&mut runtime, &app).await?;
    describe_session(&runtime, &mut app, current_session_id, first_run_step).await?;
    let last_model_cache_signature = {
        let guard = runtime.session_store.lock().await;
        app.sync_cached_model_choices(&guard, &runtime.registry, Some(&runtime.model_catalog));
        Some(cached_model_signature(&guard, &runtime.model_catalog))
    };
    app.modes.approval_level = runtime.agent.yolo_mode().level();
    app.sandbox = Some(runtime.agent.sandbox());
    app.read_folders = runtime.agent.read_folders().clone();

    let TuiRuntime {
        agent,
        add_dirs,
        workspace_trust,
        run_budget,
        run_session,
        session_store,
        registry,
        todo_store,
        plan_store,
        interaction_rx,
        interaction,
        storage,
        model_catalog,
        resume,
        active_session_id,
        background_tasks,
        terminals,
        background_wakes,
        subagents,
        permissions,
        domain_permissions,
        peer_bus,
        project_root,
        session_project_root,
        prompt,
        ..
    } = runtime;
    let goal_service = agent.goal.clone();
    let yolo_mode = agent.yolo_mode();
    // Cloned out before the agent disappears behind its mutex: memory UI
    // (busy-path /memory, manager actions) must reach the service without the
    // agent lock, which a running turn holds for its entire duration.
    let memory = agent.memory().cloned();
    // A fresh window has no usage to restore. Warm its local tokenizer on
    // the blocking pool without holding the agent lock across the first frame.
    let initial_tokenizer = resume.is_none().then(|| agent.warm_local_tokenizer());
    let subagent_runner = agent.subagent_runner_handle();
    let agent = Arc::new(Mutex::new(agent));
    let sink: SharedSink = Arc::new(TuiSink {
        sender: ui_sender,
        completion_evidence: crate::completion_report::CompletionEvidenceCollector::default(),
    });
    let action_deps = Arc::new(RuntimeActionDeps {
        interaction: interaction.clone(),
        runtime_sender,
        agent: agent.clone(),
        memory: memory.clone(),
        yolo_mode,
        session_store: session_store.clone(),
        permissions,
        domain_permissions,
        registry: registry.clone(),
        model_catalog: model_catalog.clone(),
        storage: storage.clone(),
        project_root: project_root.clone(),
        session_project_root: session_project_root.clone(),
        active_session_id: active_session_id.clone(),
        todo_store: todo_store.clone(),
        plan_store: plan_store.clone(),
        sink: sink.clone(),
        background_tasks: background_tasks.clone(),
        terminals: terminals.clone(),
        peer_bus: Some(peer_bus.clone()),
    });
    let tasks = task_controller(&action_deps, &app, run_budget, run_session, &subagents);
    let termination_requested = install_termination_signal_handler(&mut background_spawns);
    let background_events = background_tasks.subscribe();
    let terminal_events = terminals.subscribe();
    let background_wake_events = background_wakes.subscribe();
    let subagent_events = subagents.subscribe();
    let last_active_persona = app.persona.active_persona.clone();
    let mut persisted_signatures = PersistedSnapshotSignatures {
        transcript: transcript_signature(app.transcript.as_slice()),
        plan: plan_signature(&app.plan),
        todo: todo_signature(&app.todo),
        context: 0,
        context_controls: 0,
        usage: 0,
        verification: 0,
        self_review: 0,
        episodes: 0,
        read_folders: 0,
    };
    // Cheap dirty check so an unchanged interval never captures, clones, spawns,
    // or writes (#171). The gate resets itself when the active session rotates.
    let snapshot_flush_gate = SnapshotFlushGate::new(current_session_id);
    let fresh_session = current_session_id;
    if let Some(target) = resume {
        let mut persistence = PersistenceCommandState {
            current_session_id: &mut current_session_id,
            signatures: &mut persisted_signatures,
        };
        resume_target(target, &mut app, &action_deps, &mut persistence).await?;
    } else if !interrupted.is_empty() {
        // Actionable orientation hint, kept as an ephemeral banner rather than
        // a persisted transcript row so it can't pile up across resumes.
        app.set_session_hint(format_interrupted_sessions(&interrupted));
    }
    // Only now: a requested session can itself be old enough to remove, and
    // opening it above is what protects it.
    load_prompt_history(&mut app, &action_deps, &mut background_spawns);
    push_startup_notices(&mut app, &registry, &session_store, &agent).await;
    if let Some(prompt) = prompt {
        let in_session =
            (resume.is_none() || current_session_id != fresh_session).then_some(current_session_id);
        place_launch_prompt(&mut app, prompt, in_session);
    }
    // Restoring a session clears modals and invalidates outstanding answers
    // from the previous conversation. Ask only after the switch has settled,
    // before allowing release notes to claim an otherwise empty screen.
    let startup_trust =
        open_first_screen(&mut app, &action_deps, &workspace_trust, first_run_step).await;

    Ok(driver::TuiLoop {
        startup_trust,
        add_dirs,
        action_deps,
        agent,
        session_store,
        registry,
        todo_store,
        plan_store,
        interaction_rx,
        interaction,
        storage,
        model_catalog,
        active_session_id,
        background_tasks,
        terminals,
        subagents,
        subagent_runner,
        peer_bus,
        project_root,
        session_project_root,
        terminal: screen.terminal,
        ui_receiver,
        runtime_receiver,
        background_spawns,
        update_config,
        app,
        current_session_id,
        goal_service,
        busy_flag,
        last_model_cache_signature,
        memory,
        sink,
        tasks,
        termination_requested,
        background_events,
        terminal_events,
        background_wake_events,
        pending_background_work_wakes: Vec::new(),
        subagent_events,
        pending_background_wake: None,
        // Peer auto-wake: armed when inbound peer messages arrive while
        // the agent may be idle; carries the highest hop among them for the
        // anti-loop brake.
        pending_peer_wake: None,
        pending_peer_wait_recheck: None,
        // Holds the async-built repo map until the agent is free to take the lock,
        // and drains it deterministically at turn-start sites.
        repo_map: RepoMapInjector::new(repo_map_watch),
        initial_tokenizer,
        ctrl_c_prompt: None,
        last_typed: None,
        deferred_ui_event: None,
        terminal_input: TerminalInput::default(),
        terminal_input_health: TerminalInputHealth::default(),
        #[cfg(unix)]
        tty_hangup_watch: screen.tty_hangup_watch,
        next_persistence_flush: Instant::now(),
        redraw_requested: true,
        next_redraw_at: Instant::now(),
        next_goal_refresh_at: Instant::now(),
        pending_selection_auto_scroll: None,
        // Armed by `sync_plan_store_snapshot` when a planning run edits the canvas,
        // so its finish can snap the plan back to the summary at the top.
        plan_edited_pending: false,
        last_active_persona,
        persisted_signatures,
        pending_snapshot_flush: None,
        snapshot_flush_gate,
        attention: crate::tui::attention::AttentionTracker::default(),
        notify: crate::tui::attention::NotifyMode::from_env(),
    })
}

fn start_path_search(project_root: &Path) -> Option<crate::tui::path_search::PathSearch> {
    match crate::tui::path_search::PathSearch::start(project_root.to_path_buf()) {
        Ok(search) => Some(search),
        Err(err) => {
            tracing::warn!(error = %err, "failed to initialize fff path completion");
            None
        }
    }
}

/// The app with the saved provider, model and preferences, before it has a
/// session.
async fn initial_app(
    runtime: &TuiRuntime,
    settings: &StartupSettings,
    terminal: &TerminalSession,
    branch: Option<String>,
) -> AppState {
    let cwd = runtime
        .session_project_root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "workspace".to_string());
    let guard = runtime.session_store.lock().await;
    let provider = guard.current_kind_id().to_string();
    let model = guard.current_session().model.clone();
    let session_file = SessionStore::path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|err| format!("<unavailable: {err:#}>"));
    let authorized_provider_ids = runtime
        .registry
        .all()
        .iter()
        .filter_map(|factory| {
            let id = factory.metadata().id.as_ref();
            factory.is_authorized(guard.session(id)).then_some(id)
        })
        .collect::<Vec<_>>()
        .join(",");
    tracing::info!(
        provider = %provider,
        model = %model,
        session_file = %session_file,
        authorized_provider_ids = %authorized_provider_ids,
        provider_state = %guard.provider_state_summary(),
        "starting TUI with persisted provider"
    );
    let mut app = AppState::new(&provider, model, cwd, branch);
    app.reasoning = guard.current_session().reasoning;
    app.modes.serenity_mode = settings.serenity_mode;
    let configured = runtime.agent.config().vim_mode;
    app.modes.vim_mode_configured = configured.is_some();
    app.composer
        .set_vim(configured.unwrap_or(settings.vim_mode));
    app.modes.support_log_enabled = settings.support_log_enabled;
    app.modes.history_cleanup = settings.history_cleanup;
    app.modes.reduced_motion = runtime.accessibility.reduced_motion;
    app.modes.screen_reader_mode = runtime.accessibility.screen_reader;
    // Seed the copy-mode flag from the terminal's real capture state (off in
    // screen-reader mode, on otherwise); the loop reconciles the two after
    // every toggle from here on.
    app.modes.mouse_capture = terminal.mouse_capture();
    app.run_budget = runtime.run_budget;
    app.credential_persistence = settings.credential_persistence;
    if let Some(form) = app.auth_form_mut() {
        form.credential_persistence = settings.credential_persistence;
    }
    trust::bind_resources(
        &mut app,
        &runtime.agent,
        runtime.commands.clone(),
        runtime.subagent_model_overrides.clone(),
    );
    // Canonicalized so it matches the resolved absolute paths tools emit, letting
    // tool cards render project paths root-relative (`src/foo.rs`).
    app.workspace.project_root = runtime
        .project_root
        .canonicalize()
        .unwrap_or_else(|_| runtime.project_root.clone());
    app
}

struct NewSession {
    id: SessionId,
    /// Mirrored per frame, so peers see working vs idle.
    busy_flag: crate::storage::SharedBusyFlag,
    /// Earlier sessions of this project that never exited cleanly.
    interrupted: Vec<crate::storage::SessionSummary>,
}

/// Create this window's session and announce it to other Bonsai processes.
async fn open_session(runtime: &mut TuiRuntime, app: &AppState) -> Result<NewSession> {
    let TuiRuntime {
        agent,
        storage,
        session_store,
        active_session_id,
        session_project_root,
        ..
    } = runtime;
    let id = {
        let guard = session_store.lock().await;
        storage
            .start_lifecycle_session(
                session_project_root,
                guard.current_kind_id(),
                &guard.current_session().model,
                guard.current_session().reasoning,
            )
            .await?
    };
    let conversation_cache_key = storage.conversation_cache_key(id).await?;
    agent.goal.bind(storage.clone(), id).await?;
    agent.set_conversation_cache_key(&conversation_cache_key);
    agent.set_execution_lane(crate::agent::ExecutionLane::parent(id.to_string()));
    // Correlates this process's log file (keyed by pid + start-millis) with
    // the DB session id, so `bonsai.db` forensics and log tailing meet.
    tracing::info!(
        target: "bonsai::session",
        session_id = %id,
        "session attached to this process log"
    );
    storage
        .register_peer_execution_root(id, &app.workspace.project_root)
        .await?;
    crate::storage::activate_session_heartbeat(storage, active_session_id, id).await?;
    // Liveness heartbeat: lets concurrent bonsai processes in this project root
    // tell a live peer session from a crash leftover. The explicit
    // activation above handles the first stamp; this task keeps it fresh.
    let busy_flag: crate::storage::SharedBusyFlag = Default::default();
    crate::storage::spawn_heartbeat_writer(
        storage.clone(),
        active_session_id.clone(),
        busy_flag.clone(),
    );
    // Now that the new session row exists, promote any leftover `Active` rows for
    // this project to `Interrupted`: those are prior runs that never exited
    // cleanly. A clean quit leaves the prior row `Completed`, so it is skipped
    // here and produces no hint. The new session is excluded by id.
    let interrupted = match storage
        .promote_active_sessions_to_interrupted(session_project_root, id, 5)
        .await
    {
        Ok(sessions) => sessions,
        Err(err) => {
            tracing::warn!(error = %err, "failed to check interrupted sessions");
            Vec::new()
        }
    };
    Ok(NewSession {
        id,
        busy_flag,
        interrupted,
    })
}

/// Link the new session to the issue or recovery it was started for, and show
/// its name.
async fn describe_session(
    runtime: &TuiRuntime,
    app: &mut AppState,
    session_id: SessionId,
    first_run_step: Option<crate::onboarding::FirstRunStep>,
) -> Result<()> {
    let storage = &runtime.storage;
    let project_root = &runtime.session_project_root;
    if let Some(issue) = &runtime.issue {
        storage
            .record_session_issue(session_id, &issue.address)
            .await?;
        storage
            .seed_session_summary(session_id, &issue.title)
            .await?;
        app.composer.draft_issue_request(issue);
        // After a trust question, sending is the user's next step.
        app.onboarding.send_when_connected =
            first_run_step.is_some() || !runtime.workspace_trust.needs_prompt();
    }
    set_session_identity_or_default(app, storage, session_id, project_root).await;
    refresh_session_completion_choices(app, storage, project_root, session_id).await;
    if let Some(recovery_id) = runtime.recovery_id.as_ref() {
        if storage
            .recovery_point(recovery_id)
            .await?
            .session_id
            .is_none()
        {
            storage
                .attach_recovery_session(recovery_id, session_id)
                .await?;
        }
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Status(format!(
            "Working in a separate copy of the project. Your files change only when you apply it: `bonsai recovery inspect {recovery_id}`."
        )))));
    }
    tracing::info!(
        session_id = %session_id,
        database = %storage.db_path().display(),
        "started persisted session"
    );
    Ok(())
}

fn task_controller(
    deps: &RuntimeActionDeps,
    app: &AppState,
    run_budget: crate::run_budget::RunBudget,
    run_session: crate::runtime::run_session::RunSession,
    subagents: &Arc<crate::subagent::SubagentRegistry>,
) -> TaskController {
    let mut tasks = TaskController::new(deps.runtime_sender.clone());
    tasks.set_max_run_duration(run_budget.max_run_duration());
    tasks.configure_session_runtime_budget(
        deps.storage.clone(),
        deps.active_session_id.clone(),
        run_budget.max_session_active_duration(),
        subagents.clone(),
    );
    tasks.set_run_session(run_session);
    // The controller writes timing to storage; the run's ledger lives on this
    // agent. Sharing it is what lets a panicked run still hand over the
    // intervals it opened before the task row goes terminal.
    tasks.set_timing_agent(deps.agent.clone());
    tasks.set_persona_model_deps(crate::tui::task::PersonaModelDeps {
        agent: deps.agent.clone(),
        session_store: deps.session_store.clone(),
        registry: deps.registry.clone(),
        model_catalog: deps.model_catalog.clone(),
        custom_agents: app.resources.custom_agents.clone(),
    });
    tasks
}

/// Open the session that `--continue` or `--resume` asked for.
async fn resume_target(
    target: crate::cli::ResumeTarget,
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    persistence: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    let command_deps = PersistenceCommandDeps {
        storage: &deps.storage,
        agent: deps.agent.clone(),
        memory: deps.memory.clone(),
        session_store: deps.session_store.clone(),
        registry: deps.registry.clone(),
        model_catalog: deps.model_catalog.clone(),
        todo_store: deps.todo_store.clone(),
        plan_store: deps.plan_store.clone(),
        project_root: &deps.session_project_root,
        active_session_id: deps.active_session_id.clone(),
    };
    match target {
        crate::cli::ResumeTarget::Latest => {
            resume_latest_prior_session(
                app,
                command_deps,
                persistence,
                "No prior sessions for this project. Starting new session.",
                OtherCheckout::Refuse,
            )
            .await?;
        }
        crate::cli::ResumeTarget::Session(id) => {
            resume_session(SessionId::from_raw(id), app, command_deps, persistence).await?;
        }
    }
    Ok(())
}

/// Remove sessions past their age, then offer the project's earlier prompts.
fn load_prompt_history(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    background_spawns: &mut tokio::task::JoinSet<()>,
) {
    app.composer.begin_prompt_history_load();
    let storage = deps.storage.clone();
    let project = deps.session_project_root.clone();
    let sender = deps.runtime_sender.clone();
    background_spawns.spawn(async move {
        if let Err(err) = storage.clean_up_history().await {
            tracing::debug!(%err, "session cleanup failed");
        }
        let prompts = storage
            .recent_project_prompts(&project)
            .await
            .unwrap_or_else(|err| {
                tracing::debug!(%err, "prompt history unavailable");
                Vec::new()
            });
        let _ = sender.send(RuntimeEvent::Workspace(WorkspaceEvent::PromptHistory(
            prompts,
        )));
    });
}

/// Hold the prompt given on the command line until it can be sent.
///
/// A refused resume leaves the temporary session active and `in_session` is
/// `None`. Don't send the user's task into that different conversation.
fn place_launch_prompt(app: &mut AppState, prompt: String, in_session: Option<SessionId>) {
    app.composer.set_text(prompt.clone());
    app.onboarding.launch_prompt = Some(prompt);
    if in_session.is_some() {
        app.onboarding.launch_in = in_session;
    } else {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "No session resumed. Your message is kept as a draft.",
        );
    }
}

/// Open the setup, the trust question or the release notes, whichever comes
/// first. Returns where the answer to the trust question arrives.
async fn open_first_screen(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    workspace_trust: &crate::workspace_trust::WorkspaceTrustGate,
    first_run_step: Option<crate::onboarding::FirstRunStep>,
) -> Option<tokio::sync::oneshot::Receiver<Result<crate::workspace_trust::WorkspaceTrust>>> {
    if let Some(step) = first_run_step {
        app.onboarding.workspace_restricted = !workspace_trust.needs_prompt()
            && workspace_trust.state() == crate::workspace_trust::WorkspaceTrust::Restricted;
        crate::tui::runtime_actions::open_first_run_step(app, step);
        return None;
    }
    if workspace_trust.needs_prompt() {
        let interaction = deps.interaction.clone();
        return Some(workspace_trust.prompt_after_startup(interaction, &deps.session_project_root));
    }
    if app.onboarding.launch_prompt.is_none() && app.modal.is_none() {
        let releases = crate::whats_new::take_unseen(&deps.storage).await;
        if !releases.is_empty() {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
                crate::tui::event::DetailModal::WhatsNew { releases },
            ))));
        }
    }
    None
}

/// Starts the long-lived background watchers and one-shot startup tasks.
/// None of them block the first frame; failures are logged and non-fatal.
fn spawn_startup_background_tasks(
    project_root: &std::path::Path,
    branch: &Option<String>,
    peer_bus: &Arc<crate::peer::PeerBus>,
    storage: &crate::storage::Storage,
    update_config: &crate::config::UpdateConfig,
    runtime_sender: &mpsc::UnboundedSender<RuntimeEvent>,
    background_spawns: &mut tokio::task::JoinSet<()>,
) {
    // Keep the header's branch label in sync with `git checkout`/`switch` made
    // outside the app; the initial value was read once into `branch` above.
    spawn_branch_watcher(
        project_root.to_path_buf(),
        branch.clone(),
        runtime_sender.clone(),
        background_spawns,
    );
    // Inter-agent message watcher: claims inbound messages every
    // couple of seconds and surfaces them as blue chat messages.
    spawn_peer_watcher(peer_bus.clone(), runtime_sender.clone(), background_spawns);
    // Boot-time retention for the message bus; failures are non-fatal.
    {
        let storage = storage.clone();
        background_spawns.spawn(async move {
            if let Err(err) = storage.purge_stale_peer_state().await {
                tracing::debug!(%err, "peer message purge failed");
            }
        });
    }
    // Native self-update: check for a newer signed release in the background
    // and surface at most one composer-meta notice. Startup is never blocked
    // and failures stay silent (debug log only). The config clone outlives the
    // block so `/update` reuses it without taking the agent lock.
    {
        let bonsai_home = storage.home_dir().to_path_buf();
        let update_config = update_config.clone();
        let update_sender = runtime_sender.clone();
        background_spawns.spawn(async move {
            let outcome = crate::update::run_startup_update(&bonsai_home, &update_config).await;
            tracing::debug!(?outcome, "startup self-update finished");
            if let Some(notice) = crate::update::startup_notice(&outcome) {
                let _ = update_sender.send(RuntimeEvent::Update(UpdateEvent::Notice(notice)));
            }
        });
    }
}

/// Persisted preferences and onboarding state read before the first frame.
struct StartupSettings {
    credential_persistence: crate::session::CredentialPersistence,
    first_run_step: Option<crate::onboarding::FirstRunStep>,
    serenity_mode: bool,
    vim_mode: bool,
    support_log_enabled: bool,
    history_cleanup: crate::storage::HistoryCleanup,
}

async fn load_startup_settings(
    storage: &crate::storage::Storage,
    session_store: &Arc<Mutex<SessionStore>>,
    registry: &ProviderRegistry,
) -> Result<StartupSettings> {
    let credential_persistence_preference = storage.credential_persistence().await?;
    let credential_persistence = credential_persistence_preference.unwrap_or_default();
    let first_run_progress = storage.first_run_progress().await?;
    let has_authorized_provider = {
        let session = session_store.lock().await;
        registry.all().iter().any(|factory| {
            let provider_id = factory.metadata().id.as_ref();
            factory.is_authorized(session.session(provider_id))
        })
    };
    let first_run_step = crate::onboarding::initial_step(
        first_run_progress,
        credential_persistence_preference.is_some(),
        has_authorized_provider,
    );
    if first_run_step.is_some() {
        storage
            .mark_first_run_checkpoint(crate::onboarding::FirstRunCheckpoint::Started)
            .await?;
    }
    // Presentation preference, restored before the first frame like the
    // theme; a read failure degrades to the normal view rather than failing
    // startup.
    let serenity_mode = storage.serenity_mode().await.unwrap_or(false);
    let vim_mode = storage.vim_mode().await.unwrap_or(false);
    // Arm the opt-in lifecycle log as early as possible: the tracing layer is
    // already installed, so flipping the gate is all "enabled" means.
    let support_log_enabled = storage.support_log_enabled().await.unwrap_or(false);
    let history_cleanup = storage.history_cleanup().await.unwrap_or_default();
    crate::logging::set_support_log_enabled(support_log_enabled);
    Ok(StartupSettings {
        credential_persistence,
        first_run_step,
        serenity_mode,
        vim_mode,
        support_log_enabled,
        history_cleanup,
    })
}

/// Surfaces keyring recovery and config diagnostics once, up front.
pub(super) async fn push_startup_notices(
    app: &mut AppState,
    registry: &ProviderRegistry,
    session_store: &Arc<Mutex<SessionStore>>,
    agent: &Arc<Mutex<Agent>>,
) {
    if let Some(notice) = keyring_recovery_notice(registry, &*session_store.lock().await) {
        push_command_message(app, CommandOutputKind::Status, &notice);
    }

    // Config diagnostics: a broken `.bonsai/config.toml` entry never
    // fails startup, but it must not fail *silently* either — surface it once,
    // up front, alongside the pointer to `/config validate` for detail.
    let config_diagnostics = agent.lock().await.config().diagnostics.clone();
    if !config_diagnostics.is_empty() {
        let lines: Vec<String> = config_diagnostics.iter().map(ToString::to_string).collect();
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!(
                "config: {} diagnostic(s) — see /config validate\n{}",
                lines.len(),
                lines.join("\n")
            ),
        );
    }
}
