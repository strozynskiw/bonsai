//! Idle command handlers selected by the central command registry.

use super::*;
use crate::commands::actions::IdleAction;
use crate::tui::event::{ContextAction, ModalAction};

/// Event-loop resources for one admitted idle command.
pub(super) struct IdleContext<'a, 'state> {
    pub(super) input: &'a str,
    pub(super) argument: &'a str,
    pub(super) app: &'a mut AppState,
    pub(super) tasks: &'a mut TaskController,
    pub(super) deps: Arc<RuntimeActionDeps>,
    pub(super) persistence: &'a mut PersistenceCommandState<'state>,
}

impl std::fmt::Debug for IdleContext<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdleContext").finish_non_exhaustive()
    }
}

/// A local future borrowing the event loop.
type CommandFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>;
pub(super) fn execute<'a, 'state>(
    action: IdleAction,
    context: IdleContext<'a, 'state>,
) -> CommandFuture<'a> {
    match action {
        IdleAction::AgentBrowser => agent_browser(context),
        IdleAction::AgentComposer => agent_composer(context),
        IdleAction::Autonomy => autonomy(context),
        IdleAction::Batch => batch(context),
        IdleAction::Build => build(context),
        IdleAction::ContinuePlan => continue_plan(context),
        IdleAction::ContextSize => context_size(context),
        IdleAction::Ctx => ctx(context),
        IdleAction::Episodes => episodes(context),
        IdleAction::DescribeBug => describe_bug(context),
        IdleAction::ExternalReview => external_review(context),
        IdleAction::Finish => finish(context),
        #[cfg(unix)]
        IdleAction::Fork => fork(context),
        IdleAction::Init => init(context),
        IdleAction::InitWithArgs => init_with_args(context),
        IdleAction::Mode => mode(context),
        IdleAction::Model => model(context),
        IdleAction::Persistence => persistence(context),
        IdleAction::Providers => providers(context),
        IdleAction::PullRequest => pull_request(context),
        IdleAction::Pure => pure(context),
        IdleAction::Retry => retry(context),
        IdleAction::Review => review(context),
        IdleAction::Rewind => rewind(context),
        IdleAction::Sandbox => sandbox(context),
        IdleAction::SecurityReview => security_review(context),
        IdleAction::SelfReview => self_review(context),
        IdleAction::Serenity => serenity(context),
        IdleAction::Settings => settings(context),
        IdleAction::Skills => skills(context),
        IdleAction::Smol => smol(context),
        IdleAction::Start => start(context),
        IdleAction::Test => test(context),
        IdleAction::Theme => theme(context),
        IdleAction::Wizard => wizard(context),
    }
}

/// Execute the registered theme command.
fn theme<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            argument,
            app,
            deps,
            ..
        } = context;

        if argument.is_empty() {
            open_theme_picker(app);
        } else {
            apply_theme_command(
                argument,
                app,
                &deps.project_root,
                deps.session_store.clone(),
            )
            .await;
        }
    })
}

/// Execute the registered start command.
fn start<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, deps, .. } = context;

        open_start_plan_choice(app, &deps.plan_store).await;
    })
}

/// Carry out the current plan with an agent for each task.
fn batch<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app,
            tasks,
            deps,
            persistence,
            ..
        } = context;

        if run_plan_in_parallel(
            app,
            tasks,
            deps.agent.clone(),
            deps.sink.clone(),
            deps.plan_store.clone(),
        )
        .await
        {
            mark_started_saved_plan(app, &deps.storage, *persistence.current_session_id).await;
        }
    })
}

/// Execute the registered continue command.
fn continue_plan<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app, tasks, deps, ..
        } = context;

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
    })
}

/// Execute the registered test command.
fn test<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app, tasks, deps, ..
        } = context;

        run_test_profile(
            app,
            tasks,
            deps.agent.clone(),
            deps.sink.clone(),
            &deps.project_root,
        )
        .await;
    })
}

/// Execute the registered build command.
fn build<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app, tasks, deps, ..
        } = context;

        run_build_profile(
            app,
            tasks,
            deps.agent.clone(),
            deps.sink.clone(),
            &deps.project_root,
        )
        .await;
    })
}

/// Execute the registered retry command.
fn retry<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input,
            app,
            tasks,
            deps,
            ..
        } = context;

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
            },
        )
        .await;
    })
}

/// Open the form that commits finished work.
fn finish<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let session = *context.persistence.current_session_id;
        crate::tui::runtime_actions::open_finish(context.app, &context.deps, session);
    })
}

/// Execute the registered init command.
fn init<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app, tasks, deps, ..
        } = context;

        initialize_agents_md(app, tasks, deps.agent.clone(), deps.sink.clone()).await;
    })
}

/// Execute the registered init with args command.
fn init_with_args<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        push_command_message(app, CommandOutputKind::Error, "Usage: /init");
    })
}

/// Show where this session's branch would be pushed, and ask.
fn pull_request<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let session = *context.persistence.current_session_id;
        crate::tui::runtime_actions::open_publish(context.app, &context.deps, session);
    })
}

/// Execute the registered review command.
fn review<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        if !app.task_state.is_busy() {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
                crate::tui::event::PickerModal::ReviewScopePicker { cursor: 0 },
            ))));
        }
    })
}

/// Run as a cancellable local command, outside the agent's message loop.
fn external_review<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app,
            tasks,
            deps,
            argument,
            ..
        } = context;
        let mut words = argument.split_whitespace();
        if words.next() != Some("external") {
            push_command_message(
                app,
                CommandOutputKind::Error,
                "Use /review or /review external [reviewer-id].",
            );
            return;
        }
        let args = words.map(str::to_owned).collect();
        match tasks.start_external_review(
            args,
            app.command_generation(),
            deps.agent.clone(),
            deps.sink.clone(),
            deps.project_root.clone(),
        ) {
            Ok(()) => app.reduce(AppAction::Core(CoreAction::SetTaskState(
                TaskState::Command,
            ))),
            Err(error) => app.reduce(AppAction::Core(CoreAction::Runtime(
                RuntimeEvent::TaskPanicked(error),
            ))),
        };
    })
}

#[cfg(unix)]
/// Execute the registered rewind command.
fn rewind<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    open_checkpoints(context, |checkpoints, _| {
        crate::tui::event::PickerModal::RewindPicker {
            checkpoints,
            cursor: 0,
        }
    })
}

#[cfg(unix)]
/// Execute the registered fork command.
fn fork<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    open_checkpoints(context, |checkpoints, isolated| {
        crate::tui::event::PickerModal::ForkPicker {
            checkpoints,
            cursor: 0,
            isolated,
        }
    })
}

/// List this session's saved prompts. `picker` also learns whether the session
/// works in its own worktree.
#[cfg(unix)]
fn open_checkpoints<'a, 'state>(
    context: IdleContext<'a, 'state>,
    picker: fn(Vec<(i64, String)>, bool) -> crate::tui::event::PickerModal,
) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app,
            deps,
            persistence,
            ..
        } = context;

        match deps
            .storage
            .list_turn_checkpoints(*persistence.current_session_id)
            .await
        {
            Ok(checkpoints) if !checkpoints.is_empty() => {
                let isolated = deps.project_root != deps.session_project_root;
                app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
                    picker(checkpoints, isolated),
                ))));
            }
            Ok(_) => push_transient_notice(app, "No turn checkpoints are available in this chat."),
            Err(error) => push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Could not list turn checkpoints: {error:#}"),
            ),
        }
    })
}

/// Execute the registered security review command.
fn security_review<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app,
            tasks,
            deps,
            persistence,
            ..
        } = context;

        security_review_changes(
            app,
            tasks,
            deps.agent.clone(),
            deps.sink.clone(),
            ReviewCanvasPreflightDeps::new(
                &deps.storage,
                *persistence.current_session_id,
                &deps.plan_store,
            ),
        )
        .await;
    })
}

/// Execute the registered mode command.
fn mode<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        // Rows are seeded by the reducer from current app state; pass an empty
        // placeholder so OpenModal can rebind them.
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModePicker {
                rows: Vec::new(),
                cursor: 0,
            },
        ))));
    })
}

/// Execute the registered settings command.
fn settings<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, deps, .. } = context;

        // SMOL lives on the agent, so seed here (with the lock) rather than in
        // the reducer.
        let smol_profile = { deps.agent.lock().await.smol_profile() };
        let rows = crate::tui::settings::seed_settings_rows(app, smol_profile);
        let cursor = crate::tui::settings::first_selectable(&rows);
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor }),
        )));
    })
}

/// Execute the registered wizard command.
fn wizard<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        match local_model_wizard_state_for_input(
            input,
            &deps.model_catalog,
            deps.storage.home_dir(),
            app.credential_persistence,
        )
        .await
        {
            Ok(state) => {
                app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
                    crate::tui::event::WizardModal::LocalModelWizard {
                        state: Box::new(state),
                    },
                ))));
            }
            Err(message) => {
                push_command_message(app, CommandOutputKind::Error, &message);
            }
        }
    })
}

/// Execute the registered providers command.
fn providers<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            argument,
            app,
            deps,
            ..
        } = context;

        crate::tui::runtime_actions::handle_providers_command(argument, app, deps).await;
    })
}

/// Execute the registered skills command.
fn skills<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        let rows = crate::tui::skill_manager::skill_rows(
            &crate::resource::skill::snapshot(&app.resources.skills),
            &app.resources.loaded_skills,
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager { rows, cursor: 0 }),
        )));
    })
}

/// Execute the registered agent composer command.
fn agent_composer<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
            crate::tui::event::WizardModal::AgentComposer {
                state: Box::new(crate::tui::agent_composer::AgentComposerState::new()),
            },
        ))));
    })
}

/// Execute the registered agent browser command.
fn agent_browser<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        let rows = crate::tui::agent_composer::browser_rows_with_settings(
            &crate::resource::agent::snapshot(&app.resources.custom_agents),
            &app.resources.builtin_subagents.snapshot(),
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser { rows, cursor: 0 }),
        )));
    })
}

/// Execute the registered model command.
fn model<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, deps, .. } = context;

        open_cached_model_picker(
            app,
            deps.session_store.clone(),
            deps.registry.clone(),
            deps.model_catalog.clone(),
        )
        .await;
    })
}

/// `/ctx size`: the model picker, on the current model's context sizes.
fn context_size<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, deps, .. } = context;

        open_context_size_picker(
            app,
            deps.session_store.clone(),
            deps.registry.clone(),
            deps.model_catalog.clone(),
        )
        .await;
    })
}

/// Execute the registered ctx command.
fn ctx<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            app, tasks, deps, ..
        } = context;

        open_context_modal_with_preview(app, deps.agent.clone(), tasks.is_busy(), false).await;
    })
}

/// Execute the registered episodes command.
fn episodes<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext { app, .. } = context;

        app.reduce(AppAction::Context(ContextAction::OpenEpisodesModal));
    })
}

/// `/bug` needs a description, so leave the command ready to complete.
fn describe_bug<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let app = context.app;
        app.composer.offer_text(Some("/bug ".to_owned()));
        push_transient_notice(app, "Describe the problem, then press Enter.");
    })
}

/// Execute the registered autonomy command.
fn autonomy<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        apply_autonomy_command(input, app, &deps.yolo_mode, &deps.storage).await;
    })
}

/// Execute the registered self review command.
fn self_review<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        apply_self_review_command(
            input,
            app,
            crate::tui::run::commands::SelfReviewContext {
                idle_agent: Some(&deps.agent),
                session_store: &deps.session_store,
                registry: &deps.registry,
                model_catalog: &deps.model_catalog,
                storage: &deps.storage,
            },
        )
        .await;
    })
}

/// Execute the registered pure command.
fn pure<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        apply_pure_command(input, app, deps.agent.clone(), true).await;
    })
}

/// Execute the registered smol command.
fn smol<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        apply_smol_command(input, app, deps.agent.clone(), &deps.storage, true).await;
    })
}

/// Execute the registered serenity command.
fn serenity<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        apply_serenity_command(input, app, &deps.storage).await;
    })
}

/// Execute the registered sandbox command.
fn sandbox<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input, app, deps, ..
        } = context;

        apply_sandbox_command(input, app, &deps.storage).await;
    })
}

/// Execute the registered persistence command.
fn persistence<'a, 'state>(context: IdleContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let IdleContext {
            input,
            app,
            deps,
            persistence,
            ..
        } = context;
        let Some(command) = persistence_command(input) else {
            push_command_message(
                app,
                CommandOutputKind::Error,
                "No persistence command is registered for this input.",
            );
            return;
        };

        if let Err(err) = apply_persistence_command(
            command,
            app,
            PersistenceCommandDeps {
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
            },
            persistence,
        )
        .await
        {
            push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
        }
    })
}
