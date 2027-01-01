//! Lock-free submit handlers registered on their command declarations.

use super::*;
use crate::commands::actions::SubmitAction;
use crate::tui::event::{CoreAction, EffectAction, InputAction, ModalAction, ScrollAction};

/// Resources for a command that can be submitted in any task state.
pub(super) struct SubmitContext<'a, 'state> {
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
type SubmitFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>;
pub(super) fn execute<'a, 'state>(
    action: SubmitAction,
    context: SubmitContext<'a, 'state>,
) -> SubmitFuture<'a> {
    match action {
        SubmitAction::Agents => agents(context),
        SubmitAction::Bonsai => bonsai(context),
        SubmitAction::SideQuestion => side_question(context),
        SubmitAction::Work => inspect(context, crate::tui::inspect::Start::Work),
        SubmitAction::Changes => inspect(context, crate::tui::inspect::Start::Changes),
        SubmitAction::Find => inspect(context, crate::tui::inspect::Start::Find),
        SubmitAction::Copy => copy(context),
        SubmitAction::Goal => goal(context),
        SubmitAction::Peers => peers(context),
        SubmitAction::Permissions => permissions(context),
        SubmitAction::Providers => providers(context),
        SubmitAction::Questions => questions(context),
        SubmitAction::Refresh => refresh(context),
        SubmitAction::Select => select(context),
        SubmitAction::Skills => skills(context),
        SubmitAction::Subagents => subagents(context),
        SubmitAction::Tasks => tasks(context),
        SubmitAction::Update => update(context),
        SubmitAction::Usage => usage(context),
        SubmitAction::WhatsNew => whats_new(context),
    }
}

/// Apply the registered `/goal` submit operation.
fn goal<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn questions<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        let pending = deps.interaction.pending_questions().await;
        if pending.is_empty() {
            push_transient_notice(app, "No pending questions.");
        } else {
            let (tx, mut rx) = mpsc::unbounded_channel();
            for question in pending {
                let _ = tx.send(question);
            }
            apply_interaction_request(app, &mut rx);
        }
    })
}

/// Apply the registered `/btw` submit operation.
fn side_question<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;
        let question = input
            .trim()
            .split_once(char::is_whitespace)
            .map_or("", |(_, question)| question.trim());
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        if question.is_empty() {
            if !app.reopen_side_question() {
                app.composer.offer_text(Some("/btw ".to_owned()));
                push_transient_notice(app, "Type your question after /btw, then press Enter.");
            }
            return;
        }
        let (request_id, cancellation) = app.open_side_question(question);
        let side_questions = app.resources.side_questions.clone();
        let question = question.to_owned();
        crate::tui::runtime_actions::spawn_panicked(async move {
            let result = side_questions
                .ask(&deps.agent, &question, cancellation)
                .await;
            let _ = deps.runtime_sender.send(RuntimeEvent::Modal(
                crate::tui::event::ModalEvent::SideQuestionAnswered { request_id, result },
            ));
            if let Err(error) = crate::agent::side_question::save_usage(
                &deps.agent,
                &deps.storage,
                &deps.active_session_id,
            )
            .await
            {
                tracing::warn!(error = %format!("{error:#}"), "failed to save side question usage");
            }
        });
    })
}

/// Apply the registered `/copy` submit operation.
fn copy<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;
        app.handle_copy_command(input);
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
    })
}

/// Apply the registered `/tasks` submit operation.
fn tasks<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input, app, deps, ..
        } = context;
        open_tasks_command_if_exact(input, app, &deps.background_tasks, &deps.terminals).await;
    })
}

/// Apply the registered `/subagents` submit operation.
fn subagents<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn peers<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn refresh<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn usage<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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

/// Consume the local command without starting an agent turn.
fn inspect<'a, 'state>(
    context: SubmitContext<'a, 'state>,
    start: crate::tui::inspect::Start,
) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext {
            input,
            app,
            deps,
            ctx,
            ..
        } = context;
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_owned(),
        )));
        let action = crate::tui::inspect::Action::Open(start).into();
        prepare_inspection(&action, app, &deps, ctx.subagents).await;
        app.reduce(action);
    })
}

/// Apply the registered `/bonsai` submit operation.
fn bonsai<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        app.reduce(AppAction::Core(CoreAction::ReplantBonsai));
    })
}

/// Apply the registered `/select` submit operation.
fn select<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        app.reduce(AppAction::Core(CoreAction::ToggleMouseCapture));
    })
}

/// Apply the registered `/permissions` submit operation.
fn permissions<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn agents<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn skills<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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

/// Apply the registered `/whats-new` submit operation.
fn whats_new<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
    Box::pin(async move {
        let SubmitContext { input, app, .. } = context;

        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.trim().to_string(),
        )));
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
            crate::tui::event::DetailModal::WhatsNew {
                releases: crate::whats_new::latest(),
            },
        ))));
    })
}

/// Apply the registered `/update` submit operation.
fn update<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
fn providers<'a, 'state>(context: SubmitContext<'a, 'state>) -> SubmitFuture<'a> {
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
