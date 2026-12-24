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
    deps: Arc<RuntimeActionDeps>,
    persistence: &mut PersistenceCommandState<'_>,
    ctx: ToplevelCommandCtx<'_>,
) -> bool {
    if let Some(action) = crate::commands::registry::submit_action(input) {
        submit::execute(
            action,
            submit::SubmitContext {
                input,
                app,
                tasks,
                deps,
                persistence,
                ctx,
            },
        )
        .await;
        return true;
    }
    if matches!(app.task_state, TaskState::Running | TaskState::Shell) {
        if input.starts_with('/')
            && handle_running_slash_command(
                input,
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
    deps: Arc<RuntimeActionDeps>,
    persistence: &mut PersistenceCommandState<'_>,
) {
    tracing::trace!(command = command.name, "dispatching idle command");
    idle::execute(
        command.action,
        idle::IdleContext {
            input,
            argument: command.argument,
            app,
            tasks,
            deps,
            persistence,
        },
    )
    .await;
}

mod submit;

mod idle;
