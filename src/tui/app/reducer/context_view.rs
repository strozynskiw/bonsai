use crate::tui::event::ContextAction;
use crate::tui::event::ModalKind;

use super::super::{AppState, ContextInspector, ContextViewMode, ModalReturn, OverviewKey};

pub(super) fn handle(app: &mut AppState, action: ContextAction) {
    match action {
        ContextAction::OpenContextModal => open_context_modal(app),
        ContextAction::OpenEpisodesModal => open_episodes_modal(app),
        ContextAction::OpenContextPreviewModal(report) => open_context_preview_modal(app, *report),
        ContextAction::RefreshContextModal(report) => refresh_context_modal(app, *report),
        ContextAction::ContextMove(delta) => {
            if let Some(view) = app.inspector_mut() {
                context_move(view, delta);
            }
        }
        ContextAction::ContextToggleSelected => {
            if let Some(view) = app.inspector_mut() {
                context_toggle_selected(view);
            }
        }
        ContextAction::ContextClick { row_index } => {
            if let Some(view) = app.inspector_mut() {
                context_click(view, row_index);
            }
        }
        ContextAction::ContextExpandSelected => {
            if let Some(view) = app.inspector_mut() {
                context_expand_selected(view);
            }
        }
        ContextAction::ContextCollapseSelected => {
            if let Some(view) = app.inspector_mut() {
                context_collapse_selected(view);
            }
        }
        ContextAction::ContextToggleView => context_switch_view(app, ContextViewMode::cycled),
        ContextAction::ContextPreviousView => {
            context_switch_view(app, ContextViewMode::cycled_back);
        }
        ContextAction::ContextTickSelected => {
            if let Some(view) = overview_mut(app) {
                view.toggle_overview_tick();
            }
        }
        ContextAction::ContextTickHinted => {
            if let Some(view) = overview_mut(app) {
                view.tick_hinted_rows();
            }
        }
        ContextAction::ContextCompact => {
            if let Some(view) = overview_mut(app) {
                view.state.overview.confirm_compact = true;
                view.state.overview.notice = Some(
                    "Press c again to compact: older messages become a short summary.".to_string(),
                );
            }
        }
        ContextAction::ContextPinSelected
        | ContextAction::ContextDropSelected
        | ContextAction::ContextStubSelected
        | ContextAction::ContextRestoreSelected
        | ContextAction::ContextUndo => {}
    }
}

/// The inspector when it shows the overview. Whatever the user does next
/// replaces the last notice.
fn overview_mut(app: &mut AppState) -> Option<&mut ContextInspector> {
    let view = app
        .inspector_mut()
        .filter(|view| view.state.view_mode.is_overview())?;
    clear_notice(view);
    Some(view)
}

fn clear_notice(view: &mut ContextInspector) {
    view.state.manual_scroll = false;
    view.state.overview.notice = None;
    view.state.overview.confirm_compact = false;
}

fn open_context_modal(app: &mut AppState) {
    if let Some(report) = app.latest_context_report.clone() {
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::context(report)),
            ModalReturn::Caller,
        );
    }
}

fn open_episodes_modal(app: &mut AppState) {
    // The first token report is built asynchronously on fresh sessions.
    // Open the empty ledger immediately without populating the report cache.
    let rows = app
        .latest_context_report
        .as_ref()
        .map(|report| report.episodes.clone())
        .unwrap_or_default();
    app.open_modal(
        ModalKind::Detail(crate::tui::event::DetailModal::Episodes { rows, cursor: 0 }),
        ModalReturn::Caller,
    );
}

fn open_context_preview_modal(app: &mut AppState, report: crate::agent::ContextReport) {
    app.open_modal(
        ModalKind::Detail(crate::tui::event::DetailModal::context(report)),
        ModalReturn::Caller,
    );
}

fn refresh_context_modal(app: &mut AppState, report: crate::agent::ContextReport) {
    app.latest_context_report = Some(report.clone());
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::Context(current))) =
        &mut app.modal
    {
        current.refresh(report);
    }
}

fn context_move(view: &mut ContextInspector, delta: i16) {
    clear_notice(view);
    if view.state.view_mode.is_overview() {
        view.move_overview_cursor(delta);
    } else if view.state.view_mode.is_wire() {
        view.move_context_wire_cursor(delta);
    } else if view.state.view_mode.is_turns() {
        view.move_context_turns_cursor(delta);
    } else {
        view.move_context_cursor(delta);
    }
}

fn toggle_overview_row(view: &mut ContextInspector) {
    if let Some(key) = view.selected_overview_row() {
        let open = view.state.overview.open.contains(&key);
        view.set_overview_open(key, !open);
    }
}

fn context_toggle_selected(view: &mut ContextInspector) {
    if view.state.view_mode.is_overview() {
        clear_notice(view);
        toggle_overview_row(view);
    } else if view.state.view_mode.is_wire() {
        if let Some(id) = view.selected_context_wire_row_id() {
            view.state.manual_scroll = false;
            if !view.state.wire_expanded.remove(&id) {
                view.state.wire_expanded.insert(id);
                view.state.reveal_expanded = true;
            }
            view.clamp_context_wire_cursor();
        }
    } else if view.state.view_mode.is_turns() {
        if let Some(seq) = view.selected_context_turn_seq() {
            view.state.manual_scroll = false;
            if !view.state.turns_expanded.remove(&seq) {
                view.state.turns_expanded.insert(seq);
                view.state.reveal_expanded = true;
            }
        }
    } else if let Some(id) = view.selected_context_node_id() {
        view.state.manual_scroll = false;
        if !view.state.expanded.remove(&id) {
            view.state.expanded.insert(id);
            view.state.reveal_expanded = true;
        }
        view.clamp_context_cursor();
    }
}

fn context_click(view: &mut ContextInspector, row_index: usize) {
    if view.state.view_mode.is_overview() {
        clear_notice(view);
        let max = view.overview_rows().len().saturating_sub(1);
        view.state.overview.cursor = row_index.min(max);
        toggle_overview_row(view);
        return;
    }
    if view.state.view_mode.is_wire() {
        let max = view.visible_context_wire_row_ids().len().saturating_sub(1);
        view.state.wire_cursor = row_index.min(max);
        view.state.manual_scroll = false;
        if let Some(id) = view.selected_context_wire_row_id() {
            if !view.state.wire_expanded.remove(&id) {
                view.state.wire_expanded.insert(id);
                view.state.reveal_expanded = true;
            }
            view.clamp_context_wire_cursor();
        }
        return;
    }
    if view.state.view_mode.is_turns() {
        let max = view.visible_context_turn_seqs().len().saturating_sub(1);
        view.state.turns_cursor = row_index.min(max);
        view.state.manual_scroll = false;
        if let Some(seq) = view.selected_context_turn_seq()
            && !view.state.turns_expanded.remove(&seq)
        {
            view.state.turns_expanded.insert(seq);
            view.state.reveal_expanded = true;
        }
        return;
    }
    let max = view.visible_context_node_ids().len().saturating_sub(1);
    view.state.cursor = row_index.min(max);
    view.state.manual_scroll = false;
    if let Some(id) = view.selected_context_node_id() {
        if !view.state.expanded.remove(&id) {
            view.state.expanded.insert(id);
            view.state.reveal_expanded = true;
        }
        view.clamp_context_cursor();
    }
}

fn context_expand_selected(view: &mut ContextInspector) {
    if view.state.view_mode.is_overview() {
        clear_notice(view);
        if let Some(key) = view.selected_overview_row() {
            view.set_overview_open(key, true);
        }
    } else if view.state.view_mode.is_wire() {
        if let Some(id) = view.selected_context_wire_row_id() {
            view.state.manual_scroll = false;
            view.state.wire_expanded.insert(id);
            view.state.reveal_expanded = true;
        }
    } else if view.state.view_mode.is_turns() {
        if let Some(seq) = view.selected_context_turn_seq() {
            view.state.manual_scroll = false;
            view.state.turns_expanded.insert(seq);
            view.state.reveal_expanded = true;
        }
    } else if let Some(id) = view.selected_context_node_id() {
        view.state.manual_scroll = false;
        view.state.expanded.insert(id);
        view.state.reveal_expanded = true;
    }
}

/// Close the selected row; on one already closed, go up to its category.
fn collapse_overview_row(view: &mut ContextInspector) {
    let Some(key) = view.selected_overview_row() else {
        return;
    };
    if let OverviewKey::Item(id) = &key
        && !view.state.overview.open.contains(&key)
    {
        let parent = view
            .overview
            .categories
            .iter()
            .find(|group| group.items.iter().any(|item| item.id == *id))
            .map(|group| OverviewKey::Category(group.category));
        if let Some(parent) = parent {
            view.select_overview_row(&parent);
        }
        return;
    }
    view.set_overview_open(key, false);
}

fn context_collapse_selected(view: &mut ContextInspector) {
    if view.state.view_mode.is_overview() {
        clear_notice(view);
        collapse_overview_row(view);
    } else if view.state.view_mode.is_wire() {
        if let Some(id) = view.selected_context_wire_row_id() {
            view.state.manual_scroll = false;
            view.state.wire_expanded.remove(&id);
            view.clamp_context_wire_cursor();
        }
    } else if view.state.view_mode.is_turns() {
        if let Some(seq) = view.selected_context_turn_seq() {
            view.state.manual_scroll = false;
            view.state.turns_expanded.remove(&seq);
        }
    } else if let Some(id) = view.selected_context_node_id() {
        view.state.manual_scroll = false;
        view.state.expanded.remove(&id);
        view.clamp_context_cursor();
    }
}

fn context_switch_view(app: &mut AppState, next: fn(ContextViewMode) -> ContextViewMode) {
    if let Some(view) = app.inspector_mut() {
        view.state.view_mode = next(view.state.view_mode);
        clear_notice(view);
        app.modal_ui.modal_scroll = 0;
    }
}
