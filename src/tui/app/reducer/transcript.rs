use crate::tui::event::TranscriptAction;
use crate::tui::event::{Focus, ModalKind};

use super::super::{
    AppState, ModalReturn, ModalSelection, MouseArea, PlanPosition, PlanSelection, SelectionKind,
    TranscriptItem, next_mouse_click,
};

pub(super) fn handle(app: &mut AppState, action: TranscriptAction) {
    match action {
        TranscriptAction::Inspect(action) => crate::tui::inspect::handle(app, action),
        TranscriptAction::TranscriptClick {
            position,
            kind,
            extend,
            column,
            row,
        } => transcript_click(app, position, kind, extend, column, row),
        TranscriptAction::TranscriptDrag {
            position,
            scroll_delta,
        } => transcript_drag(app, position, scroll_delta),
        TranscriptAction::PlanClick {
            position,
            kind,
            column,
            row,
        } => plan_click(app, position, kind, column, row),
        TranscriptAction::PlanDrag {
            position,
            scroll_delta,
        } => plan_drag(app, position, scroll_delta),
        TranscriptAction::ModalClick {
            offset,
            kind,
            column,
            row,
        } => modal_click(app, offset, kind, column, row),
        TranscriptAction::ModalDrag { offset } => modal_drag(app, offset),
        TranscriptAction::PointerSelectionEnd => pointer_selection_end(app),
        TranscriptAction::ExtendTranscriptCursor(delta) => extend_transcript_cursor(app, delta),
        TranscriptAction::TranscriptSelectAll => transcript_select_all(app),
        TranscriptAction::ClearSelection => clear_selection(app),
        TranscriptAction::MoveTranscriptFocus(delta) => move_transcript_focus(app, delta),
        TranscriptAction::FocusTranscriptFirst => focus_transcript_first(app),
        TranscriptAction::FocusTranscriptLast => focus_transcript_last(app),
        TranscriptAction::OpenFocusedDetail => open_focused_detail(app),
        TranscriptAction::OpenPlanFindings => open_plan_findings(app),
        TranscriptAction::CyclePlanFinding(delta) => cycle_plan_finding(app, delta),
        TranscriptAction::OpenFindingEvidence => open_finding_evidence(app),
        TranscriptAction::ToolFind(action) => crate::tui::tool_find::handle(app, action),
        TranscriptAction::SelectToolTab(tab) => {
            let ui = &mut app.modal_ui;
            if ui.tool_tab != tab {
                ui.tool_find = None;
                let position = &mut ui.tool_positions[ui.tool_tab as usize];
                position.scroll = ui.modal_scroll;
                // Two key presses can arrive between draws. Keep the last
                // known width until this tab has actually rendered again.
                if let Some(body) = ui.modal_body_rect.take() {
                    position.body = Some(body);
                }
                ui.tool_tab = tab;
                ui.modal_scroll = ui.tool_positions[tab as usize].scroll;
                ui.modal_selection = None;
            }
        }
        TranscriptAction::OpenToolDetail(tool_id) => open_tool_detail(app, tool_id),
        TranscriptAction::OpenDiffPreview(tool_id) => open_diff_preview(app, tool_id),
    }
}

fn transcript_click(
    app: &mut AppState,
    position: crate::tui::app::TranscriptPosition,
    kind: crate::tui::app::SelectionKind,
    extend: bool,
    column: u16,
    row: u16,
) {
    if app.is_selectable_item(position.item) {
        app.focus = Focus::Transcript;
        app.selection.plan = None;
        app.composer.clear_selection();
        app.selection.group_tool = None;
        app.selection.transcript_focus = Some(position.item);
        app.scroll.transcript_autoscroll = false;
        app.scroll.scroll_transcript_focus_into_view = false;
        match kind {
            SelectionKind::Word => app.apply_transcript_word_select(position),
            SelectionKind::Line => app.apply_transcript_line_select(position),
            _ => app.apply_transcript_click(position, extend),
        }
        // A pointer gesture has begun; the selection is copied once the
        // button is released (PointerSelectionEnd), not on every tick.
        app.selection.pointer_selecting = true;
        app.selection.last_click = Some(next_mouse_click(
            app.selection.last_click,
            MouseArea::Transcript,
            column,
            row,
        ));
    }
}

fn transcript_drag(
    app: &mut AppState,
    position: crate::tui::app::TranscriptPosition,
    scroll_delta: i16,
) {
    if app.is_selectable_item(position.item) {
        app.focus = Focus::Transcript;
        app.selection.plan = None;
        app.composer.clear_selection();
        app.selection.group_tool = None;
        app.selection.transcript_focus = Some(position.item);
        app.scroll.transcript_autoscroll = false;
        app.scroll.scroll_transcript_focus_into_view = false;
        if scroll_delta != 0 {
            app.scroll.transcript_scroll = crate::tui::app::reducer::scroll::clamped_scroll_usize(
                app.scroll.transcript_scroll,
                scroll_delta,
            );
        }
        app.apply_transcript_drag(position);
        app.selection.pointer_selecting = true;
    }
}

fn plan_click(
    app: &mut AppState,
    position: crate::tui::app::PlanPosition,
    kind: crate::tui::app::SelectionKind,
    column: u16,
    row: u16,
) {
    app.focus = Focus::Plan;
    app.composer.clear_selection();
    app.selection.transcript_focus = None;
    app.selection.transcript = None;
    app.selection.group_tool = None;
    match kind {
        SelectionKind::Word => {
            app.selection.plan = crate::tui::widgets::plan::word_selection(app, position)
        }
        SelectionKind::Line => {
            app.selection.plan = Some(PlanSelection {
                anchor: PlanPosition {
                    line: position.line,
                    grapheme: 0,
                    width: position.width,
                },
                caret: crate::tui::widgets::plan::line_end_position(app, position),
            });
        }
        SelectionKind::Position => {
            app.selection.plan = Some(PlanSelection {
                anchor: position,
                caret: position,
            });
        }
    }
    app.selection.pointer_selecting = true;
    app.selection.last_click = Some(next_mouse_click(
        app.selection.last_click,
        MouseArea::Plan,
        column,
        row,
    ));
}

fn plan_drag(app: &mut AppState, position: crate::tui::app::PlanPosition, scroll_delta: i16) {
    app.focus = Focus::Plan;
    app.composer.clear_selection();
    app.selection.transcript_focus = None;
    app.selection.transcript = None;
    app.selection.group_tool = None;
    if scroll_delta != 0 {
        app.scroll.plan_scroll =
            crate::tui::app::reducer::scroll::clamped_scroll(app.scroll.plan_scroll, scroll_delta);
    }
    let anchor = app
        .selection
        .plan
        .map(|selection| selection.anchor)
        .unwrap_or(position);
    app.selection.plan = Some(PlanSelection {
        anchor,
        caret: position,
    });
    app.selection.pointer_selecting = true;
}

fn modal_click(
    app: &mut AppState,
    offset: usize,
    kind: crate::tui::app::SelectionKind,
    column: u16,
    row: u16,
) {
    // Clear non-modal selections.
    app.selection.transcript = None;
    app.selection.plan = None;
    app.selection.group_tool = None;
    let body_lines = app.modal_ui.modal_body_lines.borrow();
    let plain = crate::tui::widgets::modal::modal_body_plain_text(&body_lines);
    match kind {
        SelectionKind::Word => {
            let (start, end) = crate::tui::text_bounds::word_bounds_at(&plain, offset);
            if start != end {
                app.modal_ui.modal_selection = Some(ModalSelection {
                    anchor: start,
                    caret: end,
                });
            }
        }
        SelectionKind::Line => {
            let (start, end) = crate::tui::text_bounds::line_bounds_at(&plain, offset);
            if start != end {
                app.modal_ui.modal_selection = Some(ModalSelection {
                    anchor: start,
                    caret: end,
                });
            }
        }
        SelectionKind::Position => {
            app.modal_ui.modal_selection = Some(ModalSelection {
                anchor: offset,
                caret: offset,
            });
            app.selection.pointer_selecting = true;
        }
    }
    app.selection.last_click = Some(next_mouse_click(
        app.selection.last_click,
        MouseArea::Modal,
        column,
        row,
    ));
    drop(body_lines);
    // Word and line selections copy immediately.
    if !app.selection.pointer_selecting {
        app.copy_modal_selection();
    }
}

fn modal_drag(app: &mut AppState, offset: usize) {
    if let Some(sel) = app.modal_ui.modal_selection {
        app.modal_ui.modal_selection = Some(ModalSelection {
            anchor: sel.anchor,
            caret: offset,
        });
        app.selection.pointer_selecting = true;
    }
}

fn pointer_selection_end(app: &mut AppState) {
    // Copy the pointer-made selection exactly once, on button release,
    // so the notice reflects the final selection rather than a mid-drag
    // prefix. The flag keeps stray mouse-ups (clicks that opened a tool
    // card, scrollbar drags, …) from re-copying a stale selection.
    if app.selection.pointer_selecting {
        app.selection.pointer_selecting = false;
        if app.modal_ui.modal_selection.is_some() {
            app.copy_modal_selection();
        } else {
            app.auto_copy_text_selection();
        }
    }
}

fn extend_transcript_cursor(app: &mut AppState, delta: i16) {
    if matches!(app.focus, Focus::Transcript) {
        app.selection.plan = None;
        app.composer.clear_selection();
        app.extend_transcript_cursor(delta);
        app.auto_copy_text_selection();
    }
}

fn transcript_select_all(app: &mut AppState) {
    if matches!(app.focus, Focus::Transcript) {
        app.selection.plan = None;
        app.composer.clear_selection();
        app.select_all_transcript();
        app.auto_copy_text_selection();
    }
}

fn clear_selection(app: &mut AppState) {
    app.modal_ui.modal_selection = None;
    app.composer.clear_selection();
    app.selection.plan = None;
    app.selection.transcript = None;
    app.selection.group_tool = None;
    app.selection.transcript_focus = None;
    app.scroll.scroll_transcript_focus_into_view = false;
}

fn move_transcript_focus(app: &mut AppState, delta: i16) {
    if matches!(app.focus, Focus::Transcript) {
        app.selection.group_tool = None;
        app.move_transcript_focus(delta);
    }
}

fn focus_transcript_first(app: &mut AppState) {
    if matches!(app.focus, Focus::Transcript) && !app.transcript.is_empty() {
        app.selection.group_tool = None;
        app.set_transcript_focus(0);
    }
}

fn focus_transcript_last(app: &mut AppState) {
    if matches!(app.focus, Focus::Transcript)
        && let Some(index) = app.transcript.len().checked_sub(1)
    {
        app.selection.group_tool = None;
        app.set_transcript_focus(index);
    }
}

fn open_focused_detail(app: &mut AppState) {
    if matches!(app.focus, Focus::Transcript)
        && let Some(index) = app
            .selection
            .transcript_focus
            .filter(|index| *index < app.transcript.len())
    {
        let group_id = match &app.transcript[index] {
            TranscriptItem::ExecutionGroup(group)
                if !app.modes.serenity_mode
                    && group.tools.len() == 1
                    && crate::tui::widgets::transcript::compact_call(&group.tools[0]) =>
            {
                let tool_id = group.tools[0].id.clone();
                app.open_modal(
                    ModalKind::Detail(crate::tui::event::DetailModal::ToolDetail { tool_id }),
                    ModalReturn::Pane(Focus::Transcript),
                );
                return;
            }
            TranscriptItem::ExecutionGroup(group) => Some(group.id),
            _ => None,
        };
        let tool_id = match &app.transcript[index] {
            TranscriptItem::ToolActivity(activity) => Some(activity.id.clone()),
            _ => None,
        };
        if let Some(group_id) = group_id {
            if app.modes.serenity_mode {
                app.toggle_execution_group_expansion(group_id);
            } else {
                app.set_execution_group_tool_selection(group_id, 0);
            }
        } else {
            let detail = match tool_id {
                Some(tool_id) => crate::tui::event::DetailModal::ToolDetail { tool_id },
                None => crate::tui::event::DetailModal::BlockDetail { item_index: index },
            };
            app.open_modal(
                ModalKind::Detail(detail),
                ModalReturn::Pane(Focus::Transcript),
            );
        }
    }
}

fn open_plan_findings(app: &mut AppState) {
    if !app.plan.findings.is_empty() {
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail { index: 0 }),
            ModalReturn::Pane(Focus::Plan),
        );
    }
}

fn cycle_plan_finding(app: &mut AppState, delta: i16) {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail { index })) =
        &mut app.modal
    else {
        return;
    };
    let count = app.plan.findings.len();
    if count > 0 {
        let next = (*index as i64 + delta as i64).clamp(0, count as i64 - 1) as usize;
        if next != *index {
            app.modal_ui.modal_scroll = 0;
            *index = next;
        }
    }
}

fn open_finding_evidence(app: &mut AppState) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail { index })) =
        app.modal
    {
        // Jump to the first evidence id that still resolves to a tool
        // card in the live transcript (same-session best effort).
        let tool_id = app
            .plan
            .findings_in_severity_order()
            .get(index)
            .and_then(|finding| {
                finding
                    .source_ids
                    .iter()
                    .find(|id| app.tool_activity(id).is_some())
                    .cloned()
            });
        if let Some(tool_id) = tool_id {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::ToolDetail { tool_id }),
                crate::tui::app::ModalReturn::Pane(Focus::Plan),
            );
        }
    }
}

fn open_tool_detail(app: &mut AppState, tool_id: String) {
    let focused_tool = app.focus_tool_for_activation(&tool_id);
    let return_to = if focused_tool || app.inline_selection_matches_tool(&tool_id) {
        ModalReturn::Pane(Focus::Transcript)
    } else {
        ModalReturn::Input
    };
    app.open_modal(
        ModalKind::Detail(crate::tui::event::DetailModal::ToolDetail { tool_id }),
        return_to,
    );
}

fn open_diff_preview(app: &mut AppState, tool_id: String) {
    if let Some(selected) = app
        .tool_activity(&tool_id)
        .filter(|tool| tool.accepted_edit())
    {
        let state = crate::tui::inspect::Inspection::new(
            app,
            crate::tui::inspect::Start::Changes,
            Some(selected),
        );
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::Inspect(Box::new(state))),
            ModalReturn::Caller,
        );
        return;
    }
    if app
        .tool_activity(&tool_id)
        .and_then(|activity| activity.diff.as_ref())
        .is_some()
    {
        let return_to = if app.inline_selection_matches_tool(&tool_id) {
            ModalReturn::Pane(Focus::Transcript)
        } else {
            ModalReturn::Input
        };
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::DiffPreview { tool_id }),
            return_to,
        );
    }
}
