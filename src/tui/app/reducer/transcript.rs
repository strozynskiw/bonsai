use crate::tui::event::{AppAction, Focus, ModalKind};

use super::super::{
    AppState, ModalReturn, ModalSelection, MouseArea, PlanPosition, PlanSelection, SelectionKind,
    TranscriptItem, next_mouse_click,
};
use super::ActionResult;

pub(super) fn handle(app: &mut AppState, action: AppAction) -> ActionResult {
    match action {
        AppAction::TranscriptClick {
            position,
            kind,
            extend,
            column,
            row,
        } => {
            if app.is_selectable_item(position.item) {
                app.focus = Focus::Transcript;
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
        AppAction::TranscriptDrag {
            position,
            scroll_delta,
        } => {
            if app.is_selectable_item(position.item) {
                app.focus = Focus::Transcript;
                app.selection.group_tool = None;
                app.selection.transcript_focus = Some(position.item);
                app.scroll.transcript_autoscroll = false;
                app.scroll.scroll_transcript_focus_into_view = false;
                if scroll_delta != 0 {
                    app.scroll.transcript_scroll =
                        crate::tui::app::reducer::scroll::clamped_scroll_usize(
                            app.scroll.transcript_scroll,
                            scroll_delta,
                        );
                }
                app.apply_transcript_drag(position);
                app.selection.pointer_selecting = true;
            }
        }
        AppAction::PlanClick {
            position,
            kind,
            column,
            row,
        } => {
            app.focus = Focus::Plan;
            app.selection.transcript = None;
            app.selection.group_tool = None;
            app.selection.transcript_focus = None;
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
        AppAction::PlanDrag {
            position,
            scroll_delta,
        } => {
            app.focus = Focus::Plan;
            app.selection.transcript = None;
            app.selection.group_tool = None;
            if scroll_delta != 0 {
                app.scroll.plan_scroll = crate::tui::app::reducer::scroll::clamped_scroll(
                    app.scroll.plan_scroll,
                    scroll_delta,
                );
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
        AppAction::ModalClick {
            offset,
            kind,
            column,
            row,
        } => {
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
        AppAction::ModalDrag { offset } => {
            if let Some(sel) = app.modal_ui.modal_selection {
                app.modal_ui.modal_selection = Some(ModalSelection {
                    anchor: sel.anchor,
                    caret: offset,
                });
                app.selection.pointer_selecting = true;
            }
        }
        AppAction::PointerSelectionEnd => {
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
        AppAction::ExtendTranscriptCursor(delta) => {
            if matches!(app.focus, Focus::Transcript) {
                app.extend_transcript_cursor(delta);
                app.auto_copy_text_selection();
            }
        }
        AppAction::TranscriptSelectAll => {
            if matches!(app.focus, Focus::Transcript) {
                app.select_all_transcript();
                app.auto_copy_text_selection();
            }
        }
        AppAction::ClearSelection => {
            app.modal_ui.modal_selection = None;
            if matches!(app.focus, Focus::Input) {
                app.composer.clear_selection();
            } else if matches!(app.focus, Focus::Plan) {
                app.selection.plan = None;
            } else {
                app.selection.transcript = None;
                if matches!(app.focus, Focus::Transcript) {
                    app.selection.group_tool = None;
                    app.selection.transcript_focus = None;
                    app.scroll.scroll_transcript_focus_into_view = false;
                }
            }
        }
        AppAction::MoveTranscriptFocus(delta) => {
            if matches!(app.focus, Focus::Transcript) {
                app.selection.group_tool = None;
                app.move_transcript_focus(delta);
            }
        }
        AppAction::FocusTranscriptFirst => {
            if matches!(app.focus, Focus::Transcript) && !app.transcript.is_empty() {
                app.selection.group_tool = None;
                app.set_transcript_focus(0);
            }
        }
        AppAction::FocusTranscriptLast => {
            if matches!(app.focus, Focus::Transcript)
                && let Some(index) = app.transcript.len().checked_sub(1)
            {
                app.selection.group_tool = None;
                app.set_transcript_focus(index);
            }
        }
        AppAction::OpenFocusedDetail => {
            if matches!(app.focus, Focus::Transcript)
                && let Some(index) = app
                    .selection
                    .transcript_focus
                    .filter(|index| *index < app.transcript.len())
            {
                let group_id = match &app.transcript[index] {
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
                    app.modal_ui.modal_scroll = 0;
                    app.modal_ui.modal_return_focus = Some(Focus::Transcript);
                    app.modal = if let Some(tool_id) = tool_id {
                        Some(ModalKind::Detail(
                            crate::tui::event::DetailModal::ToolDetail { tool_id },
                        ))
                    } else {
                        Some(ModalKind::Detail(
                            crate::tui::event::DetailModal::BlockDetail { item_index: index },
                        ))
                    };
                    app.focus = Focus::Modal;
                }
            }
        }
        AppAction::OpenPlanFindings => {
            if !app.plan.findings.is_empty() {
                app.open_modal(
                    ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail {
                        index: 0,
                    }),
                    ModalReturn::Pane(Focus::Plan),
                );
            }
        }
        AppAction::CyclePlanFinding(delta) => {
            if let Some(ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail {
                index,
            })) = app.modal
            {
                let count = app.plan.findings.len();
                if count > 0 {
                    let next = (index as i64 + delta as i64).clamp(0, count as i64 - 1) as usize;
                    if next != index {
                        app.modal_ui.modal_scroll = 0;
                        app.modal = Some(ModalKind::Detail(
                            crate::tui::event::DetailModal::PlanFindingDetail { index: next },
                        ));
                    }
                }
            }
        }
        AppAction::OpenFindingEvidence => {
            if let Some(ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail {
                index,
            })) = app.modal
            {
                // Jump to the first evidence id that still resolves to a tool
                // card in the live transcript (same-session best effort).
                let tool_id =
                    app.plan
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
                    app.modal_ui.modal_scroll = 0;
                    app.modal_ui.modal_return_focus = Some(Focus::Plan);
                    app.modal = Some(ModalKind::Detail(
                        crate::tui::event::DetailModal::ToolDetail { tool_id },
                    ));
                }
            }
        }
        AppAction::OpenToolDetail(tool_id) => {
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
        AppAction::OpenDiffPreview(tool_id) => {
            if app
                .tool_activity(&tool_id)
                .and_then(|activity| activity.diff.clone())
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
        action => return ActionResult::unhandled(action),
    }
    ActionResult::Handled
}
