//! Theme runtime actions.

use super::*;
use crate::tui::event::{ModalAction, ModalControlAction};

pub(super) async fn submit_theme_picker(
    app: &mut AppState,
    session_store: Arc<Mutex<SessionStore>>,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker { cursor, .. })) =
        app.modal.clone()
    else {
        return;
    };
    let Some(palette) = crate::tui::theme::theme_at(cursor) else {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        return;
    };
    crate::tui::theme::set_theme(palette.name);
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    if let Err(err) = persist_current_theme(session_store).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Theme applied but could not be saved: {err:#}"),
        );
    }
}

pub(super) fn cancel_theme_picker(app: &mut AppState) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker {
        original_theme, ..
    })) = app.modal.clone()
    else {
        return;
    };
    crate::tui::theme::set_theme(&original_theme);
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::Move(delta),
        ))) => {
            app.reduce(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ThemePicker(crate::tui::event::ThemePickerAction::Move(delta)),
            )));
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker {
                cursor,
                ..
            })) = &app.modal
                && let Some(palette) = crate::tui::theme::theme_at(*cursor)
            {
                crate::tui::theme::set_theme(palette.name);
            }
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::Submit,
        ))) => {
            submit_theme_picker(app, deps.session_store.clone()).await;
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::Cancel,
        ))) => {
            cancel_theme_picker(app);
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
