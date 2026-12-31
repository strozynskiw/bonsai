//! Execution runtime actions.

use super::*;
use crate::tui::event::{
    CoreAction, EffectAction, InputAction, ModalAction, ModalControlAction, PickerAction,
};

#[cfg(unix)]
pub(super) async fn apply_rewind_picker(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    state: &mut PersistenceCommandState<'_>,
    mode: crate::recovery::rewind::RewindMode,
    confirmed: Option<i64>,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::RewindPicker {
        checkpoints,
        cursor,
    })) = &app.modal
    else {
        return;
    };
    let Some(id) = checkpoints.get(*cursor).map(|(id, _)| *id) else {
        return;
    };
    let result = async {
        anyhow::ensure!(
            !app.task_state.is_busy(),
            "Rewind is unavailable while a run is active"
        );
        let mut agent = deps
            .agent
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Rewind is unavailable while a run is active"))?;
        anyhow::ensure!(
            agent.is_idle_in_background().await,
            "Finish or stop active background work before rewinding"
        );
        let transcript = checkpoint_transcript(app);
        if confirmed.is_none() {
            let summary = crate::recovery::rewind::preview_rewind(
                &deps.storage,
                *state.current_session_id,
                id,
                &deps.project_root,
                transcript.len(),
                agent.workspace_trust(),
                mode,
            )
            .await?;
            app.modal_ui.confirmation =
                Some(crate::tui::event::PendingConfirmation::Rewind { mode, id, summary });
            return Ok(());
        }
        if confirmed.is_some_and(|target| target != id) {
            anyhow::bail!("The selected checkpoint changed. Preview it again.");
        }
        let rewound = crate::tui::run::apply_session_rewind(
            &deps.storage,
            *state.current_session_id,
            id,
            &deps.project_root,
            &transcript,
            agent.workspace_trust(),
            mode,
        )
        .await?;
        if let Some(conversation) = rewound.conversation {
            agent
                .restore_checkpoint_conversation(conversation, rewound.episodes)
                .await;
        } else {
            agent.invalidate_after_code_rewind().await;
        }
        app.latest_context_report = Some(agent.context_report());
        app.transcript = rewound
            .transcript
            .into_iter()
            .map(crate::tui::transcript::TranscriptItem::from)
            .collect::<Vec<_>>()
            .into();
        app.reset_next_execution_group_id();
        app.selection.transcript = None;
        app.selection.transcript_focus = None;
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        app.reduce(AppAction::Scroll(
            crate::tui::event::ScrollAction::ScrollBottom,
        ));
        app.composer.offer_text(rewound.prompt);
        state.signatures.reset();
        anyhow::Ok(())
    }
    .await;
    if let Err(error) = result {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
    }
}

/// Create the selected fork, then close so Bonsai can reopen in its worktree.
#[cfg(unix)]
async fn apply_fork_picker(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    current: crate::storage::SessionId,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ForkPicker {
        checkpoints,
        cursor,
        ..
    })) = &app.modal
    else {
        return;
    };
    let Some(checkpoint) = checkpoints.get(*cursor).map(|(id, _)| *id) else {
        return;
    };
    let result = fork_current_session(app, deps, current, checkpoint).await;
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    match result {
        Ok(fork) => app.reopen_in(fork),
        Err(error) => push_command_message(app, CommandOutputKind::Error, &format!("{error:#}")),
    }
}

#[cfg(unix)]
async fn fork_current_session(
    app: &AppState,
    deps: &RuntimeActionDeps,
    current: crate::storage::SessionId,
    checkpoint: i64,
) -> anyhow::Result<crate::storage::SessionId> {
    use crate::recovery::fork::{ForkSource, fork_session};
    const BUSY: &str = "Finish or stop active work before forking";
    anyhow::ensure!(!app.task_state.is_busy(), BUSY);
    let agent = deps.agent.try_lock().map_err(|_| anyhow::anyhow!(BUSY))?;
    anyhow::ensure!(agent.is_idle_in_background().await, BUSY);
    // Read the saved decision: trust given during setup applies here at once.
    let project = deps
        .storage
        .ensure_project(&deps.session_project_root)
        .await?;
    let trust =
        crate::workspace_trust::WorkspaceTrustGate::load(deps.storage.clone(), project).await?;
    anyhow::ensure!(
        trust.state() == crate::workspace_trust::WorkspaceTrust::Trusted,
        "Trust this project first: a fork copies it into a new Git worktree."
    );
    let transcript = checkpoint_transcript(app);
    Ok(fork_session(
        &deps.storage,
        &deps.session_project_root,
        ForkSource {
            session: current,
            checkpoint,
            transcript: &transcript,
            admission: None,
        },
    )
    .await?)
}

/// The rows a checkpoint's saved position counts.
#[cfg(unix)]
fn checkpoint_transcript(app: &AppState) -> Vec<crate::protocol::TranscriptItem> {
    app.transcript
        .iter()
        .filter(|item| item.counts_toward_checkpoint())
        .map(crate::protocol::TranscriptItem::from)
        .collect()
}

pub(super) async fn submit_review_scope_picker(
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: Arc<RuntimeActionDeps>,
    current_session_id: crate::storage::SessionId,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ReviewScopePicker { cursor })) =
        app.modal.clone()
    else {
        tracing::debug!("ReviewScopePickerSubmit ignored: no picker modal");
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    let scopes = crate::agent::ReviewScope::all();
    let scope = scopes[cursor.min(scopes.len().saturating_sub(1))];
    review_changes(
        app,
        tasks,
        deps.agent.clone(),
        scope,
        deps.sink.clone(),
        ReviewCanvasPreflightDeps::new(&deps.storage, current_session_id, &deps.plan_store),
    )
    .await;
}

pub(super) async fn submit_busy_command(
    app: &mut AppState,
    tasks: &TaskController,
    deps: Arc<RuntimeActionDeps>,
    state: &mut PersistenceCommandState<'_>,
) {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand {
        input,
        rows,
        cursor,
    })) = app.modal.clone()
    else {
        tracing::debug!("BusyCommandSubmit ignored: no busy-command modal");
        return;
    };
    let Some(row) = rows.get(cursor.min(rows.len().saturating_sub(1))) else {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        return;
    };

    match row.action {
        BusyCommandAction::QueueDeferred => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            queue_deferred_command(app, input);
        }
        BusyCommandAction::OpenReadOnly => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            // Same executor as the running composer path
            // (`handle_running_slash_command`): per-command non-idle behavior
            // is declared once in `crate::commands::busy_behavior_for` and
            // must not fork per dispatch surface.
            apply_non_idle_read_only_command(&input, app, deps.persistence_deps(), state).await;
        }
        BusyCommandAction::CancelCurrentRun => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            let queued_ids = app.queued_input_ids();
            if let Err(err) = tasks.cancel_agent_messages(&queued_ids) {
                app.reduce(AppAction::Core(CoreAction::Agent(
                    crate::tui::event::UiEvent::Error(err),
                )));
            }
            app.reduce(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::DropQueuedInput,
            )));
            tasks.cancel();
            app.reduce(AppAction::Core(CoreAction::SetTaskState(
                TaskState::Cancelling,
            )));
        }
        BusyCommandAction::Dismiss => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
        }
    }
}

pub(super) fn queue_deferred_command(app: &mut AppState, input: String) {
    let label = input.trim().to_string();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredCommand { input, label },
    )));
}

pub(super) fn queue_deferred_model_selection(
    app: &mut AppState,
    input: String,
    selection: ModelSelection,
) {
    let label = input.trim().to_string();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredModelSelection {
            input,
            label,
            selection,
        },
    )));
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let tasks = &mut *context.tasks;
    let state = &mut *context.state;
    let deps = &context.deps;
    match action {
        AppAction::Effect(EffectAction::AnswerConfirmation(accept)) => {
            use crate::tui::event::PendingConfirmation;
            let pending = app.modal_ui.confirmation.take();
            if !accept {
                return ControlFlow::Break(());
            }
            match pending {
                Some(PendingConfirmation::Project {
                    family,
                    decision,
                    request,
                }) if prompts::project_request(app, family) == Some(request)
                    && deps.interaction.is_pending(request).await =>
                {
                    prompts::respond_to_prompt_decision(
                        app,
                        deps.interaction.clone(),
                        family,
                        decision,
                    );
                }
                #[cfg(unix)]
                Some(PendingConfirmation::Rewind { mode, id, .. }) => {
                    apply_rewind_picker(app, deps.as_ref(), state, mode, Some(id)).await;
                }
                _ => {}
            }
        }
        #[cfg(unix)]
        AppAction::Effect(EffectAction::CheckpointMove(delta)) => {
            if let Some(ModalKind::Picker(
                crate::tui::event::PickerModal::RewindPicker {
                    checkpoints,
                    cursor,
                }
                | crate::tui::event::PickerModal::ForkPicker {
                    checkpoints,
                    cursor,
                    ..
                },
            )) = app.modal.as_mut()
            {
                *cursor = cursor
                    .saturating_add_signed(isize::from(delta))
                    .min(checkpoints.len().saturating_sub(1));
            }
        }
        #[cfg(unix)]
        AppAction::Effect(EffectAction::RewindSubmit(mode)) => {
            apply_rewind_picker(app, deps.as_ref(), state, mode, None).await;
        }
        #[cfg(unix)]
        AppAction::Effect(EffectAction::ForkSubmit) => {
            apply_fork_picker(app, deps.as_ref(), *state.current_session_id).await;
        }
        AppAction::Picker(PickerAction::ReviewScopePickerSubmit) => {
            submit_review_scope_picker(app, tasks, deps.clone(), *state.current_session_id).await;
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::BusyCommand(
            crate::tui::event::BusyCommandModalAction::Submit,
        ))) => {
            submit_busy_command(app, tasks, deps.clone(), state).await;
        }
        AppAction::Picker(PickerAction::StartPlanChoiceSubmit) => {
            start_selected_plan(app, tasks, deps, *state.current_session_id).await;
        }
        AppAction::Core(CoreAction::ImplementPlan) => {
            start_plan_implementation(app, tasks, deps, *state.current_session_id).await;
        }
        AppAction::Modal(ModalAction::OpenTaskList) => {
            open_background_task_list(app, &deps.background_tasks, &deps.terminals).await;
        }
        AppAction::Modal(ModalAction::TaskListDeleteSelected) => {
            start_delete_selected_background_task(
                app,
                deps.background_tasks.clone(),
                deps.terminals.clone(),
                deps.runtime_sender.clone(),
            );
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

async fn start_selected_plan(
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: &RuntimeActionDeps,
    current_session_id: crate::storage::SessionId,
) {
    use crate::tui::event::StartPlanMode;

    let mode = match app.selected_start_plan_mode() {
        Some(StartPlanMode::Parallel) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            if run_plan_in_parallel(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                deps.plan_store.clone(),
            )
            .await
            {
                mark_started_saved_plan(app, &deps.storage, current_session_id).await;
            }
            return;
        }
        Some(StartPlanMode::KeepContext) => crate::agent::PlanContextMode::Keep,
        Some(StartPlanMode::CleanContext) | None => crate::agent::PlanContextMode::Clean,
    };
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    if implement_plan_with_context(
        app,
        tasks,
        deps.agent.clone(),
        deps.sink.clone(),
        deps.todo_store.clone(),
        deps.plan_store.clone(),
        mode,
    )
    .await
    {
        mark_started_saved_plan(app, &deps.storage, current_session_id).await;
    }
}

async fn start_plan_implementation(
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: &RuntimeActionDeps,
    current_session_id: crate::storage::SessionId,
) {
    if implement_plan(
        app,
        tasks,
        deps.agent.clone(),
        deps.sink.clone(),
        deps.todo_store.clone(),
        deps.plan_store.clone(),
    )
    .await
    {
        mark_started_saved_plan(app, &deps.storage, current_session_id).await;
    }
}
