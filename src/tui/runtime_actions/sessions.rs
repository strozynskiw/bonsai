//! Sessions runtime actions.

use super::*;
use crate::storage::SessionId;
use crate::tui::event::PickerModal;
use crate::tui::event::{EffectAction, ModalAction, PickerAction};
use crate::tui::run::{
    OtherCheckout, refresh_session_completion_choices, resume_session_or_reopen,
};
use crate::tui::session_picker::SessionPicker;

pub(super) async fn submit_session_picker(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
    state: &mut PersistenceCommandState<'_>,
) {
    let Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) = &mut app.modal else {
        return;
    };
    if app.task_state.is_busy() {
        picker.notice = "Cannot resume while the agent is running.".into();
        return;
    }
    let Some(id) = picker.selected().map(|row| row.id) else {
        return;
    };
    let result = resume_session_or_reopen(
        id,
        app,
        deps.persistence_deps(),
        state,
        OtherCheckout::Reopen,
    )
    .await;
    if *state.current_session_id != id && app.session.reopen.is_none() {
        let notice = match result {
            Err(err) => format!("{err:#}"),
            Ok(()) => format!("Could not resume #{id}. See the transcript for details."),
        };
        refresh_picker(app, &deps, *state.current_session_id, notice).await;
    }
}

async fn toggle_archive(app: &mut AppState, deps: &RuntimeActionDeps, current: SessionId) {
    let Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) = &app.modal else {
        return;
    };
    let Some(row) = picker.selected() else {
        return;
    };
    let notice = match deps
        .storage
        .toggle_session_archive(&deps.session_project_root, current, row)
        .await
    {
        Ok(()) if row.archived_at_ms.is_some() => format!("Restored #{} to Recent.", row.id),
        Ok(()) => format!("Archived #{}. Tab to Archived, then a to restore.", row.id),
        Err(error) => format!("{error:#}"),
    };
    refresh_picker(app, deps, current, notice).await;
}

async fn refresh_picker(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    current: SessionId,
    notice: String,
) {
    let root = &deps.session_project_root;
    refresh_session_completion_choices(app, &deps.storage, root, current).await;
    match SessionPicker::load(&deps.storage, root, current).await {
        Ok(rows) => {
            if let Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) = &mut app.modal {
                picker.replace(rows);
                picker.notice = notice;
            } else {
                let mut picker = SessionPicker::new(rows);
                picker.notice = notice;
                app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
                    PickerModal::SessionPicker(picker),
                ))));
            }
        }
        Err(error) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("{notice} Failed to refresh sessions: {error:#}"),
            );
        }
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
    // A refusal or a failed switch reports the error in the original chat.
    // Leaving the picker open would cover the message and capture input.
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Saved plans cannot be opened while the agent is running.",
        );
        return;
    }
    if let Err(err) = open_saved_plan(plan, mode, app, deps.persistence_deps(), state).await {
        let message = if err.is::<sqlx::Error>() {
            "Could not open this plan. Check /plans and run /doctor.".to_string()
        } else {
            format!("{err:#}")
        };
        push_command_message(app, CommandOutputKind::Error, &message);
        app.set_session_toast("Could not open plan. See chat.");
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
    let Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) = &app.modal else {
        return;
    };
    let Some(session) = picker.selected().cloned() else {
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
        ModalKind::Confirm(crate::tui::event::ConfirmModal::SessionDelete {
            session: Box::new(session),
        }),
    )));
}

async fn submit_session_delete_confirm(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    current: SessionId,
) {
    use crate::storage::ForgetSessionOutcome;
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::SessionDelete { session })) =
        &app.modal
    else {
        return;
    };
    let id = session.id;
    let notice = if id == current {
        "Cannot delete the active session.".to_string()
    } else {
        match deps
            .storage
            .forget_session(&deps.session_project_root, id)
            .await
        {
            Ok(ForgetSessionOutcome::Forgotten) => {
                app.composer.forget_prompts(&[id.as_i64()]);
                format!("Deleted session #{id}.")
            }
            Ok(ForgetSessionOutcome::Live) => format!("Cannot delete live session #{id}."),
            Ok(ForgetSessionOutcome::NotFound) => format!("Session #{id} not found."),
            Ok(ForgetSessionOutcome::DifferentProject) => {
                format!("Session #{id} belongs to another project.")
            }
            Err(err) => format!("{err:#}"),
        }
    };
    refresh_picker(app, deps, current, notice).await;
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
            | crate::tui::event::HistoryAction::Sessions
            | crate::tui::event::HistoryAction::Confirm),
        )) => {
            if let Err(error) = manage_history(app, deps, *state.current_session_id, action).await {
                app.reduce(AppAction::Modal(ModalAction::CloseModal));
                push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
            }
        }
        AppAction::Picker(PickerAction::SessionToggleArchive) => {
            toggle_archive(app, deps, *state.current_session_id).await;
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
            submit_session_delete_confirm(app, deps, *state.current_session_id).await;
        }
        AppAction::Effect(EffectAction::SubmitSavedSearch) => {
            if let Some(ModalKind::Detail(crate::tui::event::DetailModal::SavedSearch(query))) =
                &app.modal
                && !query.text.trim().is_empty()
            {
                let query = query.text.trim().to_owned();
                app.reduce(AppAction::Modal(ModalAction::CloseModal));
                if let Err(error) =
                    crate::tui::run::search_session_messages(&query, app, &deps.storage).await
                {
                    push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
                }
            }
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
    current: SessionId,
    action: crate::tui::event::HistoryAction,
) -> anyhow::Result<()> {
    use crate::tui::event::{HistoryAction, HistoryPicker, PickerModal};
    let parent = match &app.modal {
        Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) => picker.position(),
        Some(ModalKind::Picker(PickerModal::History(state))) => state.parent.clone(),
        _ => return Ok(()),
    };
    if matches!(action, HistoryAction::Sessions) {
        let rows = SessionPicker::load(&deps.storage, &deps.session_project_root, current).await?;
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            PickerModal::SessionPicker(SessionPicker::restore(rows, parent)),
        ))));
        return Ok(());
    }
    let mut next = HistoryPicker {
        parent,
        ..Default::default()
    };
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
                Ok(true) => {
                    app.composer.forget_prompts(&ids);
                    if ids.len() == 1 {
                        "Deleted 1 session.".into()
                    } else {
                        format!("Deleted {} sessions.", ids.len())
                    }
                }
                Ok(false) => "History changed or a session is live. Nothing deleted.".into(),
                Err(error) => error.to_string(),
            }
        };
        restore = state.project.map(|_| first.project);
        next.cursor = state.cursor;
    }
    next.projects = crate::tui::session_picker::history_projects(
        crate::storage::Storage::desktop_history(deps.storage.db_path()).await?,
    );
    next.project = restore.and_then(|id| {
        next.projects
            .iter()
            .position(|group| group.entries[0].project == id)
    });
    next.cursor = next.cursor.min(next.row_count().saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        PickerModal::History(next),
    ))));
    Ok(())
}
