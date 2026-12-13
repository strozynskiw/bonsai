//! Submit-time slash-command routing: the always-available commands and the
//! idle-only dispatch that may start runtime work.

use super::*;

/// Read-only handles the top-level submit commands need besides the app,
/// task controller and runtime deps.
pub(super) struct ToplevelCommandCtx<'a> {
    pub(super) subagents: &'a crate::subagent::SubagentRegistry,
    pub(super) peer_bus: &'a crate::peer::PeerBus,
    pub(super) update_config: &'a crate::config::UpdateConfig,
    pub(super) goal: &'a crate::goal::GoalService,
}

/// Handle the always-available and running-state submit commands (the `/`
/// commands that work in any task state, plus running-slash-command routing and
/// queueing). Returns `true` when the submit was fully handled and the caller
/// should `continue` the frame; `false` when it falls through to idle
/// slash-command dispatch / starting a run. Extracted from `run`'s Submit
/// handling; the wide local list collapses into the `RuntimeActionDeps` bundle
/// plus the persistence cursor and three registries not carried by it.
pub(super) async fn handle_toplevel_submit_command(
    input: &str,
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: RuntimeActionDeps<'_>,
    persistence: &mut PersistenceCommandState<'_>,
    ctx: ToplevelCommandCtx<'_>,
) -> bool {
    if let Some(command) = crate::goal::GoalCommand::parse(input) {
        app.reduce(AppAction::SubmitCommandInput(input.to_string()));
        if let Err(error) = super::goal::handle_goal_command(command, app, tasks, ctx.goal).await {
            push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
        }
        return true;
    }
    if input.trim() == "/questions" {
        app.reduce(AppAction::SubmitCommandInput(input.to_string()));
        let pending = deps.interaction.pending_questions().await;
        if pending.is_empty() {
            push_command_message(app, CommandOutputKind::Status, "No pending questions.");
        } else {
            let (tx, mut rx) = mpsc::unbounded_channel();
            for question in pending {
                let _ = tx.send(question);
            }
            apply_interaction_request(app, &mut rx);
        }
        return true;
    }
    if app.handle_copy_command(input) {
        app.reduce(AppAction::SubmitCommandInput(input.to_string()));
        return true;
    }
    if open_tasks_command_if_exact(input, app, &deps.background_tasks, &deps.terminals).await {
        return true;
    }
    if matches!(input.trim(), "/subagents" | "/subtasks") {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        app.reduce(AppAction::RefreshSubtaskList {
            subtasks: ctx.subagents.list(),
        });
        app.reduce(AppAction::OpenSubtaskList);
        return true;
    }
    if input.trim() == "/peers" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        let peers = ctx.peer_bus.overview().await.unwrap_or_default();
        app.reduce(AppAction::OpenPeerList { peers });
        return true;
    }
    if input.trim() == "/refresh" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        handle_runtime_action(AppAction::StartRefresh, app, tasks, deps, persistence).await;
        return true;
    }
    // `/usage` works in any task state, like `/peers`: the dashboard reads only
    // persisted aggregates.
    if input.trim() == "/usage" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        match deps.storage.load_usage_dashboard().await {
            Ok(dashboard) => {
                app.reduce(AppAction::OpenUsageDashboard {
                    dashboard: Box::new(dashboard),
                });
            }
            Err(err) => push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Failed to load usage analytics: {err:#}"),
            ),
        }
        return true;
    }
    // `/bonsai` is pure decoration and works in any task state. Deliberately no
    // transcript echo — an echoed command would end the empty-transcript welcome
    // screen the hero tree lives on.
    if input.trim() == "/bonsai" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        app.reduce(AppAction::ReplantBonsai);
        return true;
    }
    // `/select` toggles copy mode in any task state — the typed fallback for
    // Ctrl+G. The draw loop reconciles the real terminal to the flag.
    if input.trim() == "/select" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        app.reduce(AppAction::ToggleMouseCapture);
        return true;
    }
    // `/permissions` works in any task state and needs the shared manager.
    if matches!(input.split_whitespace().next(), Some("/permissions")) {
        app.reduce(AppAction::ScrollBottom);
        app.reduce(AppAction::SubmitCommandInput(input.to_string()));
        apply_permissions_command(
            input,
            app,
            &deps.permissions,
            &deps.domain_permissions,
            deps.storage,
            Some(*persistence.current_session_id),
        )
        .await;
        return true;
    }
    // `/agents` works in any task state: the browser reads the shared registry
    // and builtin-subagent settings handles — never the agent lock, which a
    // running turn holds for its entire duration.
    if input.trim() == "/agents" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        let rows = crate::tui::agent_composer::browser_rows_with_settings(
            &crate::resource::agent::snapshot(&app.custom_agents),
            &app.builtin_subagents.snapshot(),
        );
        app.reduce(AppAction::OpenModal(ModalKind::Manager(
            crate::tui::event::ManagerModal::AgentBrowser { rows, cursor: 0 },
        )));
        return true;
    }
    // `/skills` works in any task state: rows build from the shared registry
    // handle plus the loaded-skills mirror — never the agent lock.
    if input.trim() == "/skills" {
        app.reduce(AppAction::SubmitCommandInput(input.trim().to_string()));
        let rows = crate::tui::skill_manager::skill_rows(
            &crate::resource::skill::snapshot(&app.skills),
            &app.loaded_skills,
        );
        app.reduce(AppAction::OpenModal(ModalKind::Manager(
            crate::tui::event::ManagerModal::SkillManager { rows, cursor: 0 },
        )));
        return true;
    }
    // `/update` works in any task state: the forced update runs in its own
    // detached background task and never touches the agent or conversation.
    if input.trim() == "/update" {
        app.reduce(AppAction::ScrollBottom);
        app.reduce(AppAction::SubmitCommandInput(input.to_string()));
        spawn_update_command(
            app,
            tasks.runtime_sender(),
            deps.storage.home_dir().to_path_buf(),
            ctx.update_config.clone(),
        );
        return true;
    }
    // `/providers` works in any task state: the manager reads from the model
    // catalog and registry without touching the conversation.
    if matches!(input.split_whitespace().next(), Some("/providers")) {
        app.reduce(AppAction::ScrollBottom);
        app.reduce(AppAction::SubmitCommandInput(input.to_string()));
        let providers_args = input.strip_prefix("/providers").unwrap_or("").trim();
        crate::tui::runtime_actions::handle_providers_command(providers_args, app, deps).await;
        return true;
    }
    if matches!(app.task_state, TaskState::Running) {
        if input.starts_with('/')
            && handle_running_slash_command(
                input,
                app,
                PersistenceCommandDeps {
                    storage: deps.storage,
                    agent: deps.agent.clone(),
                    memory: deps.memory.clone(),
                    session_store: deps.session_store.clone(),
                    registry: deps.registry.clone(),
                    model_catalog: deps.model_catalog.clone(),
                    todo_store: deps.todo_store.clone(),
                    plan_store: deps.plan_store.clone(),
                    project_root: deps.session_project_root,
                    active_session_id: deps.active_session_id.clone(),
                },
                &deps.yolo_mode,
                persistence,
            )
            .await
        {
            return true;
        }
        enqueue_running_follow_up(
            app,
            &*tasks,
            FollowUpDelivery::Queue,
            &deps.registry,
            Some(&deps.model_catalog),
        );
        return true;
    }
    matches!(
        app.task_state,
        TaskState::Command | TaskState::Cancelling | TaskState::Exiting
    )
}

/// Dispatch an idle-state `/`-command parsed from a composer submit. Extracted
/// from `run`'s Submit handling: every dependency it needs is already carried by
/// the `RuntimeActionDeps` bundle plus the persistence cursor, so it takes the
/// same compact shape as `handle_runtime_action` rather than a wide local list.
/// The caller echoes the command and `continue`s the frame after this returns.
pub(super) async fn handle_idle_slash_command(
    command: IdleSlashCommand<'_>,
    input: &str,
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: RuntimeActionDeps<'_>,
    persistence: &mut PersistenceCommandState<'_>,
) {
    match command {
        IdleSlashCommand::Theme(arg) => {
            if arg.is_empty() {
                open_theme_picker(app);
            } else {
                apply_theme_command(arg, app, deps.project_root, deps.session_store.clone()).await;
            }
        }
        IdleSlashCommand::Start => {
            open_start_plan_choice(app, &deps.plan_store).await;
        }
        IdleSlashCommand::Continue => {
            // Resume from the first pending phase, skipping the StartPlanChoice modal.
            implement_plan_with_context(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                deps.todo_store.clone(),
                deps.plan_store.clone(),
                crate::agent::PlanContextMode::Keep,
            )
            .await;
        }
        IdleSlashCommand::Test => {
            run_test_profile(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                deps.project_root,
            )
            .await;
        }
        IdleSlashCommand::Build => {
            run_build_profile(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                deps.project_root,
            )
            .await;
        }
        IdleSlashCommand::Retry => {
            retry_last_turn(
                input,
                app,
                tasks,
                RetryCommandDeps {
                    agent: deps.agent.clone(),
                    sink: deps.sink.clone(),
                    session_store: deps.session_store.clone(),
                    registry: deps.registry.clone(),
                    model_catalog: deps.model_catalog.clone(),
                    storage: deps.storage,
                    session_id: *persistence.current_session_id,
                },
            )
            .await;
        }
        IdleSlashCommand::Commit => {
            commit_changes(app, tasks, deps.agent.clone(), deps.sink.clone()).await;
        }
        IdleSlashCommand::Init => {
            initialize_agents_md(app, tasks, deps.agent.clone(), deps.sink.clone()).await;
        }
        IdleSlashCommand::InitWithArgs => {
            push_command_message(app, CommandOutputKind::Error, "Usage: /init");
        }
        IdleSlashCommand::PullRequest => {
            create_pull_request(app, tasks, deps.agent.clone(), deps.sink.clone()).await;
        }
        IdleSlashCommand::Review => {
            if !app.task_state.is_busy() {
                app.reduce(AppAction::OpenModal(ModalKind::Picker(
                    crate::tui::event::PickerModal::ReviewScopePicker { cursor: 0 },
                )));
            }
        }
        #[cfg(unix)]
        IdleSlashCommand::Rewind => {
            match deps
                .storage
                .list_turn_checkpoints(*persistence.current_session_id)
                .await
            {
                Ok(checkpoints) if !checkpoints.is_empty() => {
                    app.reduce(AppAction::OpenModal(ModalKind::Picker(
                        crate::tui::event::PickerModal::RewindPicker {
                            checkpoints,
                            cursor: 0,
                        },
                    )));
                }
                Ok(_) => push_command_message(
                    app,
                    CommandOutputKind::Status,
                    "No turn checkpoints are available in this session.",
                ),
                Err(error) => push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("Could not list turn checkpoints: {error:#}"),
                ),
            }
        }
        IdleSlashCommand::SecurityReview => {
            security_review_changes(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                ReviewCanvasPreflightDeps::new(
                    deps.storage,
                    *persistence.current_session_id,
                    &deps.plan_store,
                ),
            )
            .await;
        }
        IdleSlashCommand::Mode => {
            // Rows are seeded by the reducer from current app state; pass an empty
            // placeholder so OpenModal can rebind them.
            app.reduce(AppAction::OpenModal(ModalKind::Picker(
                crate::tui::event::PickerModal::ModePicker {
                    rows: Vec::new(),
                    cursor: 0,
                },
            )));
        }
        IdleSlashCommand::Settings => {
            // SMOL lives on the agent, so seed here (with the lock) rather than in
            // the reducer.
            let smol_profile = { deps.agent.lock().await.smol_profile() };
            let rows = crate::tui::settings::seed_settings_rows(app, smol_profile);
            let cursor = crate::tui::settings::first_selectable(&rows);
            app.reduce(AppAction::OpenModal(ModalKind::Manager(
                crate::tui::event::ManagerModal::Settings { rows, cursor },
            )));
        }
        IdleSlashCommand::Wizard => {
            match local_model_wizard_state_for_input(
                input,
                &deps.model_catalog,
                deps.storage.home_dir(),
                app.credential_persistence,
            )
            .await
            {
                Ok(state) => {
                    app.reduce(AppAction::OpenModal(ModalKind::Wizard(
                        crate::tui::event::WizardModal::LocalModelWizard {
                            state: Box::new(state),
                        },
                    )));
                }
                Err(message) => {
                    push_command_message(app, CommandOutputKind::Error, &message);
                }
            }
        }
        IdleSlashCommand::Providers(args) => {
            crate::tui::runtime_actions::handle_providers_command(args, app, deps).await;
        }
        IdleSlashCommand::Skills => {
            let rows = crate::tui::skill_manager::skill_rows(
                &crate::resource::skill::snapshot(&app.skills),
                &app.loaded_skills,
            );
            app.reduce(AppAction::OpenModal(ModalKind::Manager(
                crate::tui::event::ManagerModal::SkillManager { rows, cursor: 0 },
            )));
        }
        IdleSlashCommand::AgentComposer => {
            app.reduce(AppAction::OpenModal(ModalKind::Wizard(
                crate::tui::event::WizardModal::AgentComposer {
                    state: Box::new(crate::tui::agent_composer::AgentComposerState::new()),
                },
            )));
        }
        IdleSlashCommand::AgentBrowser => {
            let rows = crate::tui::agent_composer::browser_rows_with_settings(
                &crate::resource::agent::snapshot(&app.custom_agents),
                &app.builtin_subagents.snapshot(),
            );
            app.reduce(AppAction::OpenModal(ModalKind::Manager(
                crate::tui::event::ManagerModal::AgentBrowser { rows, cursor: 0 },
            )));
        }
        IdleSlashCommand::Model => {
            open_cached_model_picker(
                app,
                deps.session_store.clone(),
                deps.registry.clone(),
                deps.model_catalog.clone(),
            )
            .await;
        }
        IdleSlashCommand::Ctx => {
            open_context_modal_with_preview(app, deps.agent.clone(), tasks.is_busy(), false).await;
        }
        IdleSlashCommand::Episodes => {
            if app.latest_context_report.is_some() {
                app.reduce(AppAction::OpenEpisodesModal);
            } else {
                push_command_message(
                    app,
                    CommandOutputKind::Status,
                    "Context report is not available yet.",
                );
            }
        }
        IdleSlashCommand::Autonomy => {
            apply_autonomy_command(input, app, &deps.yolo_mode, deps.storage).await;
        }
        IdleSlashCommand::SelfReview => {
            apply_self_review_command(
                input,
                app,
                deps.agent.clone(),
                &deps.session_store,
                &deps.registry,
                &deps.model_catalog,
                deps.storage,
                true,
            )
            .await;
        }
        IdleSlashCommand::Pure => {
            apply_pure_command(input, app, deps.agent.clone(), true).await;
        }
        IdleSlashCommand::Smol => {
            apply_smol_command(input, app, deps.agent.clone(), deps.storage, true).await;
        }
        IdleSlashCommand::Serenity => {
            apply_serenity_command(input, app, deps.storage).await;
        }
        IdleSlashCommand::Sandbox => {
            apply_sandbox_command(input, app, deps.storage).await;
        }
        IdleSlashCommand::Persistence(command) => {
            if let Err(err) = apply_persistence_command(
                command,
                app,
                PersistenceCommandDeps {
                    storage: deps.storage,
                    agent: deps.agent.clone(),
                    memory: deps.memory.clone(),
                    session_store: deps.session_store.clone(),
                    registry: deps.registry.clone(),
                    model_catalog: deps.model_catalog.clone(),
                    todo_store: deps.todo_store.clone(),
                    plan_store: deps.plan_store.clone(),
                    project_root: deps.session_project_root,
                    active_session_id: deps.active_session_id.clone(),
                },
                persistence,
            )
            .await
            {
                push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
            }
        }
    }
}
