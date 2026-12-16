//! Sessions runtime actions.

use super::*;
use crate::tui::event::{EffectAction, ModalAction, PickerAction};

pub(super) async fn submit_session_picker(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
    state: &mut PersistenceCommandState<'_>,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker { sessions, cursor })) =
        app.modal.clone()
    else {
        tracing::debug!("SessionPickerSubmit ignored: no picker modal");
        return;
    };
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Session resume cannot run while the agent is running.",
        );
        return;
    }
    let Some(session) = sessions.get(cursor.min(sessions.len().saturating_sub(1))) else {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        return;
    };
    if let Err(err) = resume_session(session.id, app, deps.persistence_deps(), state).await {
        push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
    }
}

pub(super) fn open_selected_plan_choice(app: &mut AppState) {
    let Some(plan) = app.selected_saved_plan() else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::PlanOpenChoice { plan, cursor: 0 },
    ))));
}

pub(super) fn open_selected_plan_delete_confirm(app: &mut AppState) {
    let Some(plan) = app.selected_saved_plan() else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDelete { plan }),
    )));
}

pub(super) async fn submit_plan_open_choice(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
    state: &mut PersistenceCommandState<'_>,
) {
    let Some((plan, mode)) = app.selected_plan_open_mode() else {
        return;
    };
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Saved plans cannot be opened while the agent is running.",
        );
        return;
    }
    if let Err(err) = open_saved_plan(plan, mode, app, deps.persistence_deps(), state).await {
        push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
    }
}

pub(super) async fn submit_plan_delete_confirm(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDelete { plan })) =
        app.modal.clone()
    else {
        return;
    };
    if let Err(err) =
        delete_saved_plan_from_picker(app, &deps.storage, &deps.session_project_root, plan).await
    {
        push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
    }
}

pub(super) fn open_selected_session_delete_confirm(app: &mut AppState) {
    let Some(session) = app.selected_session() else {
        return;
    };
    // Guard: don't allow deleting the currently active session.
    if Some(session.id) == app.session.id {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Cannot delete the active session.",
        );
        return;
    }
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Confirm(crate::tui::event::ConfirmModal::SessionDelete { session }),
    )));
}

pub(super) async fn submit_session_delete_confirm(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::SessionDelete { session })) =
        app.modal.clone()
    else {
        return;
    };
    match deps
        .storage
        .forget_session(&deps.session_project_root, session.id)
        .await
    {
        Ok(crate::storage::ForgetSessionOutcome::Forgotten) => {
            if Some(session.id) == app.session.id {
                app.session.id = None;
            }
            // Refresh the session picker list, removing the deleted session
            // and excluding the active session.
            match deps
                .storage
                .recent_sessions_for_project(&deps.session_project_root, i64::MAX)
                .await
            {
                Ok(sessions) => {
                    let active_id = *deps.active_session_id.lock().await;
                    let sessions: Vec<_> = sessions
                        .into_iter()
                        .filter(|s| Some(s.id) != active_id)
                        .collect();
                    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
                        crate::tui::event::PickerModal::SessionPicker {
                            sessions,
                            cursor: 0,
                        },
                    ))));
                    push_command_message(
                        app,
                        CommandOutputKind::Status,
                        &format!("Deleted session \"{}\".", session.name),
                    );
                }
                Err(err) => {
                    app.reduce(AppAction::Modal(ModalAction::CloseModal));
                    push_command_message(
                        app,
                        CommandOutputKind::Error,
                        &format!("Session deleted but failed to refresh picker: {err:#}"),
                    );
                }
            }
        }
        Ok(crate::storage::ForgetSessionOutcome::Live) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            push_command_message(
                app,
                CommandOutputKind::Error,
                "Cannot delete a live session with an active heartbeat.",
            );
        }
        Ok(crate::storage::ForgetSessionOutcome::NotFound) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Session #{} not found.", session.id),
            );
        }
        Ok(crate::storage::ForgetSessionOutcome::DifferentProject) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            push_command_message(
                app,
                CommandOutputKind::Error,
                "Session belongs to a different project.",
            );
        }
        Err(err) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            push_command_message(app, CommandOutputKind::Error, &format!("{err:#}"));
        }
    }
}

/// Confirmed `/discard` for a *saved* plan: delete the library record, then clear
/// the canvas. On a delete error the canvas is left intact so the user can retry
/// rather than orphaning the working plan.
pub(super) async fn submit_plan_discard_confirm(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDiscard {
        saved_plan_id,
        ..
    })) = app.modal.clone()
    else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    match deps.storage.delete_saved_plan(saved_plan_id).await {
        Ok(_) => {
            clear_canvas_plan(app, &deps.plan_store).await;
            push_command_message(
                app,
                CommandOutputKind::Status,
                &format!("Discarded plan and deleted saved #{saved_plan_id}."),
            );
        }
        Err(err) => push_command_message(app, CommandOutputKind::Error, &format!("{err:#}")),
    }
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let state = &mut *context.state;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::History(
            action @ (crate::tui::event::HistoryAction::Open
            | crate::tui::event::HistoryAction::Confirm),
        )) => {
            if let Err(error) = manage_history(app, deps, action).await {
                app.reduce(AppAction::Modal(ModalAction::CloseModal));
                push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
            }
        }
        AppAction::Picker(PickerAction::SessionPickerSubmit) => {
            submit_session_picker(app, deps.clone(), state).await;
        }
        AppAction::Picker(PickerAction::SessionPickerDeleteSelected) => {
            open_selected_session_delete_confirm(app);
        }
        AppAction::Picker(PickerAction::PlanPicker(
            crate::tui::event::PlanPickerAction::Submit,
        )) => {
            open_selected_plan_choice(app);
        }
        AppAction::Picker(PickerAction::PlanPicker(
            crate::tui::event::PlanPickerAction::DeleteSelected,
        )) => {
            open_selected_plan_delete_confirm(app);
        }
        AppAction::Picker(PickerAction::PlanOpenChoiceSubmit) => {
            submit_plan_open_choice(app, deps.clone(), state).await;
        }
        AppAction::Picker(PickerAction::PlanDeleteConfirmSubmit) => {
            submit_plan_delete_confirm(app, deps.clone()).await;
        }
        AppAction::Picker(PickerAction::SessionDeleteConfirmSubmit) => {
            submit_session_delete_confirm(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::PlanDiscardConfirmSubmit) => {
            submit_plan_discard_confirm(app, deps.clone()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

async fn manage_history(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    action: crate::tui::event::HistoryAction,
) -> anyhow::Result<()> {
    use crate::tui::event::{HistoryAction, HistoryPicker, PickerModal};
    let mut next = HistoryPicker::default();
    let mut restore = None;
    if let HistoryAction::Confirm = action {
        let Some(ModalKind::Picker(PickerModal::History(state))) = &app.modal else {
            return Ok(());
        };
        let targets = state.targets();
        let Some(first) = targets.first().filter(|_| state.confirming) else {
            return Ok(());
        };
        let ids = targets.iter().map(|row| row.agent.id).collect::<Vec<_>>();
        let scope = state
            .project
            .is_none()
            .then_some(crate::storage::SessionListScope::Tasks);
        next.notice = if deps
            .active_session_id
            .lock()
            .await
            .is_some_and(|id| ids.contains(&id.as_i64()))
        {
            "Active session included. Run /new first.".into()
        } else {
            match deps.storage.forget_history(&first.path, &ids, scope).await {
                Ok(true) if ids.len() == 1 => "Deleted 1 session.".into(),
                Ok(true) => format!("Deleted {} sessions.", ids.len()),
                Ok(false) => "History changed or a session is live. Nothing deleted.".into(),
                Err(error) => error.to_string(),
            }
        };
        restore = state.project.map(|_| first.project);
        next.cursor = state.cursor;
    }
    let mut indexes = std::collections::HashMap::new();
    for row in crate::storage::Storage::desktop_history(deps.storage.db_path()).await? {
        let index = indexes.entry(row.project).or_insert_with(|| {
            next.projects.push(Vec::new());
            next.projects.len() - 1
        });
        next.projects[*index].push(row);
    }
    next.project = restore.and_then(|id| indexes.get(&id).copied());
    let len = next
        .selected_project()
        .map_or(next.projects.len(), |p| p.len());
    next.cursor = next.cursor.min(len.saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        PickerModal::History(next),
    ))));
    Ok(())
}
