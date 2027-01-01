use crate::tui::event::{
    BusyCommandModalAction, McpServersAction, ModalControlAction, ModalKind, ModePickerAction,
    SandboxAction, ThemePickerAction,
};

use super::super::super::{AppState, move_index, step_cursor};
use super::move_mode_cursor;

pub(super) fn handle(app: &mut AppState, action: ModalControlAction) {
    match action {
        ModalControlAction::McpServers(McpServersAction::Move(delta)) => {
            if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::McpServers {
                rows,
                cursor,
            })) = &mut app.modal
                && step_cursor(cursor, delta, rows.len())
            {
                app.modal_ui.modal_scroll = 0;
            }
        }
        ModalControlAction::McpServers(
            McpServersAction::Toggle | McpServersAction::Reload | McpServersAction::Authorize,
        ) => {
            // Runtime effect: handled by `tui::runtime_actions`.
        }
        ModalControlAction::Sandbox(SandboxAction::Move(delta)) => {
            if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SandboxStatus {
                cursor,
            })) = &mut app.modal
            {
                *cursor = move_index(*cursor, delta, 1);
            }
        }
        ModalControlAction::Sandbox(SandboxAction::Toggle) => {
            // Runtime effect: handled by `tui::runtime_actions`.
        }
        ModalControlAction::ThemePicker(ThemePickerAction::Move(delta)) => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker {
                cursor,
                ..
            })) = &mut app.modal
            {
                let max = crate::tui::theme::auto::picker_len().saturating_sub(1);
                *cursor = move_index(*cursor, delta, max);
            }
        }
        ModalControlAction::ThemePicker(
            ThemePickerAction::UseFor(_) | ThemePickerAction::Submit | ThemePickerAction::Cancel,
        ) => {
            // Runtime effect: preview persistence / cancel restore is handled by
            // `tui::runtime_actions`.
        }
        ModalControlAction::BusyCommand(BusyCommandModalAction::Move(delta)) => {
            if let Some(ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand {
                rows,
                cursor,
                ..
            })) = &mut app.modal
            {
                step_cursor(cursor, delta, rows.len());
            }
        }
        ModalControlAction::BusyCommand(BusyCommandModalAction::Submit) => {
            // Runtime effect: `tui::runtime_actions` queues, opens, cancels, or dismisses.
        }
        ModalControlAction::ModePicker(ModePickerAction::Move(delta)) => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModePicker {
                rows,
                cursor,
            })) = &mut app.modal
            {
                *cursor = move_mode_cursor(rows, *cursor, delta);
            }
        }
        ModalControlAction::ModePicker(ModePickerAction::Cycle(_)) => {
            // Runtime effect: handled by `tui::runtime_actions` so it can apply
            // the resolved mode selection to its owning state.
        }
    }
}
