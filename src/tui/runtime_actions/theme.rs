//! Theme runtime actions.

use super::*;
use crate::tui::event::{ModalAction, ModalControlAction};
use crate::tui::theme::auto;

pub(super) async fn submit_theme_picker(
    app: &mut AppState,
    session_store: Arc<Mutex<SessionStore>>,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker { cursor, .. })) =
        app.modal.clone()
    else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    match auto::picker_theme(cursor) {
        Some(name) => {
            auto::choose(name);
        }
        None => {
            auto::follow();
            report_auto_theme(app);
        }
    }
    save(app, session_store).await;
}

/// Uses the selected theme for one side of the automatic choice. The picker
/// stays open to choose the other one.
async fn use_for(
    background: auto::Background,
    app: &mut AppState,
    session_store: Arc<Mutex<SessionStore>>,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker {
        cursor,
        original_theme,
    })) = &mut app.modal
    else {
        return;
    };
    let Some(name) = auto::picker_theme(*cursor) else {
        return;
    };
    auto::use_for(background, name);
    *original_theme = crate::tui::theme::current_theme_name().to_string();
    auto::preview(*cursor);
    save(app, session_store).await;
}

async fn save(app: &mut AppState, session_store: Arc<Mutex<SessionStore>>) {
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
            {
                auto::preview(*cursor);
            }
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ThemePicker(
            crate::tui::event::ThemePickerAction::UseFor(background),
        ))) => {
            use_for(background, app, deps.session_store.clone()).await;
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
