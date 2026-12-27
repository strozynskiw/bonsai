//! Cached and lock-free busy command handlers registered on CommandSpec.

use super::*;
use crate::commands::actions::{BusyReadAction, ImmediateAction};
use crate::tui::event::{ContextAction, ModalAction};

/// Resources that can be used without acquiring the running agent mutex.
pub(super) struct BusyContext<'a, 'state> {
    pub(super) input: &'a str,
    pub(super) app: &'a mut AppState,
    pub(super) deps: PersistenceCommandDeps<'a>,
    pub(super) state: &'a mut PersistenceCommandState<'state>,
}

impl std::fmt::Debug for BusyContext<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BusyContext").finish_non_exhaustive()
    }
}

/// A local future borrowing the event loop.
type CommandFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>;
pub(super) fn execute_read<'a, 'state>(
    action: BusyReadAction,
    context: BusyContext<'a, 'state>,
) -> CommandFuture<'a> {
    match action {
        BusyReadAction::Agents => agents(context),
        BusyReadAction::Ctx => ctx(context),
        BusyReadAction::Episodes => episodes(context),
        BusyReadAction::Help => help(context),
        BusyReadAction::Keys => keys(context),
        BusyReadAction::Memory => memory(context),
        BusyReadAction::Model => model(context),
        BusyReadAction::Perf => perf(context),
        BusyReadAction::Persistence => persistence(context),
        BusyReadAction::Providers => providers(context),
        BusyReadAction::Pure => pure(context),
        BusyReadAction::Sandbox => sandbox(context),
        BusyReadAction::SelfReview => self_review(context),
        BusyReadAction::Serenity => serenity(context),
        BusyReadAction::Skills => skills(context),
        BusyReadAction::Smol => smol(context),
        BusyReadAction::Tasks => tasks(context),
    }
}

pub(super) fn execute_immediate<'a, 'state>(
    action: ImmediateAction,
    context: BusyContext<'a, 'state>,
    yolo: &'a YoloMode,
) -> CommandFuture<'a> {
    match action {
        ImmediateAction::AddDir => add_dir(context),
        ImmediateAction::Authorize => authorize(context),
        ImmediateAction::Autonomy => autonomy(context, yolo),
        ImmediateAction::MemoryForget => memory_forget(context),
        ImmediateAction::Mode => mode(context),
        ImmediateAction::Persistence => persistence(context),
        ImmediateAction::Pure => pure(context),
        ImmediateAction::Remember => remember(context),
        ImmediateAction::Review => review(context),
        ImmediateAction::Sandbox => sandbox(context),
        ImmediateAction::SelfReview => self_review(context),
        ImmediateAction::Serenity => serenity(context),
        ImmediateAction::Smol => smol(context),
        ImmediateAction::Theme => theme(context),
    }
}

/// Execute the registered ctx command.
fn ctx<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        if input.split_whitespace().nth(1) == Some("size") {
            open_context_size_picker(
                app,
                deps.session_store.clone(),
                deps.registry.clone(),
                deps.model_catalog.clone(),
            )
            .await;
        } else if app.latest_context_report.is_some() {
            app.reduce(AppAction::Context(ContextAction::OpenContextModal));
        } else {
            push_command_message(app, CommandOutputKind::Status, CTX_UNAVAILABLE_WHILE_BUSY);
        }
    })
}

/// Execute the registered episodes command.
fn episodes<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        if app.latest_context_report.is_some() {
            app.reduce(AppAction::Context(ContextAction::OpenEpisodesModal));
        } else {
            push_command_message(app, CommandOutputKind::Status, CTX_UNAVAILABLE_WHILE_BUSY);
        }
    })
}

/// Execute the registered keys command.
fn keys<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
            crate::tui::event::DetailModal::Help,
        ))));
    })
}

/// Execute the registered help command.
fn help<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
            crate::tui::event::DetailModal::CommandHelp,
        ))));
    })
}

/// Execute the registered perf command.
fn perf<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        open_cached_usage_report_modal(app);
    })
}

/// Execute the registered model command.
fn model<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, deps, .. } = context;

        open_cached_model_picker(
            app,
            deps.session_store.clone(),
            deps.registry.clone(),
            deps.model_catalog.clone(),
        )
        .await;
    })
}

/// Execute the registered memory command.
fn memory<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        match deps.memory.as_deref() {
            // The manager works off the file store directly — no agent lock,
            // which a running turn holds until it finishes.
            Some(memory) => {
                if let Some(modal) = crate::tui::task::memory_command_modal(input, memory) {
                    app.reduce(AppAction::Modal(ModalAction::OpenModal(modal)));
                } else {
                    push_command_message(
                        app,
                        CommandOutputKind::Error,
                        crate::commands::memory::MEMORY_USAGE,
                    );
                }
            }
            None => push_command_message(
                app,
                CommandOutputKind::Status,
                "Memory is unavailable in this session.",
            ),
        };
    })
}

/// Execute the registered sandbox command.
fn sandbox<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_sandbox_command(input, app, deps.storage).await;
    })
}

/// Execute the registered self review command.
fn self_review<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_self_review_command(
            input,
            app,
            crate::tui::run::commands::SelfReviewContext {
                idle_agent: None,
                session_store: &deps.session_store,
                registry: &deps.registry,
                model_catalog: &deps.model_catalog,
                storage: deps.storage,
            },
        )
        .await
    })
}

/// Execute the registered smol command.
fn smol<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_smol_command(input, app, deps.agent.clone(), deps.storage, false).await;
    })
}

/// Execute the registered pure command.
fn pure<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_pure_command(input, app, deps.agent.clone(), false).await;
    })
}

/// Execute the registered serenity command.
fn serenity<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_serenity_command(input, app, deps.storage).await;
    })
}

/// Execute the registered tasks command.
fn tasks<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let _ = context;
    })
}

/// Execute the registered agents command.
fn agents<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        let rows = crate::tui::agent_composer::browser_rows_with_settings(
            &crate::resource::agent::snapshot(&app.resources.custom_agents),
            &app.resources.builtin_subagents.snapshot(),
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser { rows, cursor: 0 }),
        )));
    })
}

/// Execute the registered skills command.
fn skills<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        let rows = crate::tui::skill_manager::skill_rows(
            &crate::resource::skill::snapshot(&app.resources.skills),
            &app.resources.loaded_skills,
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager { rows, cursor: 0 }),
        )));
    })
}

/// Execute the registered providers command.
fn providers<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, deps, .. } = context;

        // Defense-in-depth: `/providers` is normally caught by the
        // any-task-state block in event_loop.rs, which opens the real
        // provider manager with full RuntimeActionDeps.
        // DEFERRED: this path only carries PersistenceCommandDeps — the
        // manager also needs InteractionService, the runtime sender, and
        // the background-task registry, none of which are threaded here.
        // Until they are, fall back to the cached model picker and say so.
        push_command_message(
            app,
            CommandOutputKind::Status,
            "The full provider manager is unavailable on this path; showing the cached model picker instead.",
        );
        open_cached_model_picker(
            app,
            deps.session_store.clone(),
            deps.registry.clone(),
            deps.model_catalog.clone(),
        )
        .await;
    })
}

/// Execute the registered persistence command.
fn persistence<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input,
            app,
            deps,
            state,
        } = context;
        if let Some(command) = persistence_command(input)
            && let Err(err) = apply_persistence_command(command, app, deps, state).await
        {
            push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
        }
    })
}

/// Execute the registered autonomy command.
fn autonomy<'a, 'state>(
    context: BusyContext<'a, 'state>,
    yolo_mode: &'a YoloMode,
) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_autonomy_command(input, app, yolo_mode, deps.storage).await;
    })
}

/// Execute the registered add-dir command. The running agent shares the list.
fn add_dir<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { input, app, .. } = context;
        let (kind, message) = match crate::commands::add_dir(input, &app.read_folders) {
            Ok(message) => (CommandOutputKind::Status, message),
            Err(message) => (CommandOutputKind::Error, message),
        };
        push_command_message(app, kind, &message);
    })
}

/// Execute the registered remember command.
fn remember<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_remember_command(input, app, deps.memory.as_deref()).await;
    })
}

/// Execute the registered memory forget command.
fn memory_forget<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        apply_memory_forget_command(input, app, deps.memory.as_deref()).await;
    })
}

/// Execute the registered mode command.
fn mode<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModePicker {
                rows: Vec::new(),
                cursor: 0,
            },
        ))));
    })
}

/// Execute the registered theme command.
fn theme<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext {
            input, app, deps, ..
        } = context;

        let arg =
            crate::commands::registry::idle_command(input).map_or("", |command| command.argument);
        if arg.is_empty() {
            open_theme_picker(app);
        } else {
            apply_theme_command(arg, app, deps.project_root, deps.session_store.clone()).await;
        }
    })
}

/// Execute the registered review command.
fn review<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, input, .. } = context;
        if input.trim() != "/review" {
            push_command_message(
                app,
                CommandOutputKind::Error,
                "External reviews require an idle agent.",
            );
            return;
        }

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ReviewScopePicker { cursor: 0 },
        ))));
    })
}

/// Execute the registered authorize command.
fn authorize<'a, 'state>(context: BusyContext<'a, 'state>) -> CommandFuture<'a> {
    Box::pin(async move {
        let BusyContext { app, .. } = context;

        push_command_message(
            app,
            CommandOutputKind::Status,
            "Use /authorize when the agent is idle to open the provider picker.",
        );
    })
}
