use crate::tui::event::ExecutionGroupAction;
use crate::tui::event::{Focus, ModalKind};

use super::super::{AppState, ModalReturn};

pub(super) fn handle(app: &mut AppState, action: ExecutionGroupAction) {
    match action {
        ExecutionGroupAction::OpenExecutionGroup { group_id } => {
            open_execution_group(app, group_id)
        }
        ExecutionGroupAction::ToggleExecutionGroup { group_id } => {
            app.toggle_execution_group_expansion(group_id);
        }
        ExecutionGroupAction::ExecutionGroupMoveSelection { delta } => {
            execution_group_move_selection(app, delta)
        }
        ExecutionGroupAction::ClearExecutionGroupSelection => {
            app.selection.group_tool = None;
        }
        ExecutionGroupAction::OpenSelectedExecutionGroupTool => {
            open_selected_execution_group_tool(app)
        }
        ExecutionGroupAction::OpenSelectedExecutionGroupDiff => {
            open_selected_execution_group_diff(app)
        }
    }
}

fn open_execution_group(app: &mut AppState, group_id: u64) {
    if let Some(index) = app.execution_group_index(group_id) {
        app.selection.group_tool = None;
        app.focus = Focus::Transcript;
        if app
            .execution_group(group_id)
            .is_some_and(|group| !group.tools.is_empty())
        {
            app.set_execution_group_tool_selection(group_id, 0);
        } else {
            app.set_transcript_focus(index);
        }
    }
}

fn execution_group_move_selection(app: &mut AppState, delta: i16) {
    let Some(selection) = app.selection.group_tool else {
        return;
    };
    if let Some(next_selected) =
        app.move_execution_group_selection(selection.group_id, selection.selected_tool, delta)
    {
        app.set_execution_group_tool_selection(selection.group_id, next_selected);
    }
}

fn open_selected_execution_group_tool(app: &mut AppState) {
    if let Some(tool_id) = app
        .selected_execution_group_tool()
        .map(|activity| activity.id.clone())
    {
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::ToolDetail { tool_id }),
            ModalReturn::Pane(Focus::Transcript),
        );
    }
}

fn open_selected_execution_group_diff(app: &mut AppState) {
    if let Some(selected) = app
        .selected_execution_group_tool()
        .filter(|tool| tool.recorded_changes().is_some())
    {
        let state = crate::tui::inspect::Inspection::new(
            app,
            crate::tui::inspect::Start::Changes,
            Some(selected),
        );
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::Inspect(Box::new(state))),
            ModalReturn::Pane(Focus::Transcript),
        );
        return;
    }
    if let Some(tool_id) = app
        .selected_execution_group_tool()
        .filter(|activity| activity.diff.is_some())
        .map(|activity| activity.id.clone())
    {
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::DiffPreview { tool_id }),
            ModalReturn::Pane(Focus::Transcript),
        );
    }
}
