//! Lock-free submit handlers registered on their command declarations.

use super::*;
use crate::tui::event::{CoreAction, EffectAction, InputAction, ModalAction, ScrollAction};

/// Resources for a command that can be submitted in any task state.
pub(crate) struct SubmitContext<'a, 'state> {
    pub(super) input: &'a str,
    pub(super) app: &'a mut AppState,
    pub(super) tasks: &'a mut TaskController,
    pub(super) deps: Arc<RuntimeActionDeps>,
    pub(super) persistence: &'a mut PersistenceCommandState<'state>,
    pub(super) ctx: ToplevelCommandCtx<'a>,
}

impl std::fmt::Debug for SubmitContext<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmitContext")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

/// A submit operation borrowing the event loop for its duration.
pub(crate) type SubmitFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>;
/// A registered handler available before idle/running command routing.
pub(crate) type SubmitHandler = for<'a, 'state> fn(SubmitContext<'a, 'state>) -> SubmitFuture<'a>;

/// Apply the registered `/goal` submit operation.
pub(crate) fn goal<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input,
            app,
            tasks,
            ctx,
            ..
        } = context;
        let Some(command) = crate::goal::GoalCommand::parse(input) else {
            return;
        };
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        if let Err(error) = super::goal::handle_goal_command(command, app, tasks, ctx.goal).await {
            push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
        }
    })
}

/// Apply the registered `/questions` submit operation.
pub(crate) fn questions<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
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
    })
}

/// Apply the registered `/copy` submit operation.
pub(crate) fn copy<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;
        app.handle_copy_command(input);
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
    })
}

/// Apply the registered `/tasks` submit operation.
pub(crate) fn tasks<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;
        open_tasks_command_if_exact(input, app, &deps.background_tasks, &deps.terminals).await;
    })
}

/// Apply the registered `/subagents` submit operation.
pub(crate) fn subagents<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, ctx, ..
        } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        app.reduce(AppAction::Modal(ModalAction::RefreshSubtaskList {
            subtasks: ctx.subagents.list(),
        }));
        app.reduce(AppAction::Modal(ModalAction::OpenSubtaskList));
    })
}

/// Apply the registered `/peers` submit operation.
pub(crate) fn peers<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, ctx, ..
        } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        let peers = ctx.peer_bus.overview().await.unwrap_or_default();
        app.reduce(AppAction::Modal(ModalAction::OpenPeerList { peers }));
    })
}

/// Apply the registered `/refresh` submit operation.
pub(crate) fn refresh<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input,
            app,
            tasks,
            deps,
            persistence,
            ..
        } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        handle_runtime_action(
            AppAction::Effect(EffectAction::StartRefresh),
            app,
            tasks,
            deps,
            persistence,
        )
        .await;
    })
}

/// Apply the registered `/usage` submit operation.
pub(crate) fn usage<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        match deps.storage.load_usage_dashboard().await {
            Ok(dashboard) => {
                app.reduce(AppAction::Modal(ModalAction::OpenUsageDashboard {
                    dashboard: Box::new(dashboard),
                }));
            }
            Err(err) => push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Failed to load usage analytics: {err:#}"),
            ),
        }
    })
}

/// Apply the registered `/bonsai` submit operation.
pub(crate) fn bonsai<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        app.reduce(AppAction::Core(CoreAction::ReplantBonsai));
    })
}

/// Apply the registered `/select` submit operation.
pub(crate) fn select<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        app.reduce(AppAction::Core(CoreAction::ToggleMouseCapture));
    })
}

/// Apply the registered `/permissions` submit operation.
pub(crate) fn permissions<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input,
            app,
            deps,
            persistence,
            ..
        } = context;

        app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        apply_permissions_command(
            input,
            app,
            &deps.permissions,
            &deps.domain_permissions,
            &deps.storage,
            Some(*persistence.current_session_id),
        )
        .await;
    })
}

/// Apply the registered `/agents` submit operation.
pub(crate) fn agents<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        let rows = crate::tui::agent_composer::browser_rows_with_settings(
            &crate::resource::agent::snapshot(&app.resources.custom_agents),
            &app.resources.builtin_subagents.snapshot(),
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser { rows, cursor: 0 }),
        )));
    })
}

/// Apply the registered `/skills` submit operation.
pub(crate) fn skills<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        let rows = crate::tui::skill_manager::skill_rows(
            &crate::resource::skill::snapshot(&app.resources.skills),
            &app.resources.loaded_skills,
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager { rows, cursor: 0 }),
        )));
    })
}

/// Apply the registered `/update` submit operation.
pub(crate) fn update<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input,
            app,
            tasks,
            deps,
            ctx,
            ..
        } = context;

        app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        spawn_update_command(
            app,
            tasks.runtime_sender(),
            deps.storage.home_dir().to_path_buf(),
            ctx.update_config.clone(),
        );
    })
}

/// Apply the registered `/providers` submit operation.
pub(crate) fn providers<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;

        app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        let providers_args = input.strip_prefix("/providers").unwrap_or("").trim();
        crate::tui::runtime_actions::handle_providers_command(providers_args, app, deps).await;
    })
}
