use std::collections::HashSet;

use super::*;
use crate::tui::event::ModalKind;

fn context_wire_row_ids(
    report: &crate::agent::ContextReport,
    expanded: &HashSet<String>,
) -> Vec<String> {
    let Some(preview) = &report.payload_preview else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for section in &preview.wire_sections {
        collect_context_wire_row_ids(section, expanded, &mut ids);
    }
    ids.push(CONTEXT_WIRE_RAW_JSON_ID.to_string());
    ids
}

fn collect_context_wire_row_ids(
    section: &crate::provider::ProviderWireSection,
    expanded: &HashSet<String>,
    ids: &mut Vec<String>,
) {
    ids.push(section.id.clone());
    if expanded.contains(&section.id) {
        for child in &section.children {
            collect_context_wire_row_ids(child, expanded, ids);
        }
    }
}

impl AppState {
    pub(crate) fn inspector(&self) -> Option<&ContextInspector> {
        match &self.modal {
            Some(ModalKind::Detail(crate::tui::event::DetailModal::Context(view))) => Some(view),
            _ => None,
        }
    }

    pub(crate) fn inspector_mut(&mut self) -> Option<&mut ContextInspector> {
        match &mut self.modal {
            Some(ModalKind::Detail(crate::tui::event::DetailModal::Context(view))) => Some(view),
            _ => None,
        }
    }

    pub(crate) fn context_state(&self) -> &ContextModalState {
        static EMPTY: std::sync::LazyLock<ContextModalState> =
            std::sync::LazyLock::new(ContextModalState::default);
        self.inspector().map_or(&EMPTY, |view| &view.state)
    }
}

impl ContextInspector {
    pub(crate) fn new(report: crate::agent::ContextReport) -> Self {
        let expanded = report.default_expanded_node_ids();
        Self {
            report,
            state: ContextModalState {
                expanded,
                ..Default::default()
            },
        }
    }
    pub(crate) fn visible_context_node_ids(&self) -> Vec<String> {
        let report = &self.report;
        report.visible_node_ids(&self.state.expanded)
    }

    pub(crate) fn visible_context_wire_row_ids(&self) -> Vec<String> {
        let report = &self.report;
        context_wire_row_ids(report, &self.state.wire_expanded)
    }

    /// Turn `seq`s selectable in the Turns view, oldest first, capped to the
    /// most recent [`CONTEXT_TURNS_ROW_LIMIT`]. The renderer must derive its
    /// turn rows from the same window or cursor and display drift apart.
    pub(crate) fn visible_context_turn_seqs(&self) -> Vec<usize> {
        let report = &self.report;
        visible_context_turn_seqs(report)
    }

    pub(crate) fn selected_context_node_id(&self) -> Option<String> {
        let ids = self.visible_context_node_ids();
        ids.get(self.state.cursor.min(ids.len().saturating_sub(1)))
            .cloned()
    }

    pub(crate) fn selected_context_wire_row_id(&self) -> Option<String> {
        let ids = self.visible_context_wire_row_ids();
        ids.get(self.state.wire_cursor.min(ids.len().saturating_sub(1)))
            .cloned()
    }

    pub(crate) fn selected_context_turn_seq(&self) -> Option<usize> {
        let seqs = self.visible_context_turn_seqs();
        seqs.get(self.state.turns_cursor.min(seqs.len().saturating_sub(1)))
            .copied()
    }

    pub(super) fn move_context_cursor(&mut self, delta: i16) {
        let max = self.visible_context_node_ids().len().saturating_sub(1);
        self.state.cursor = move_index(self.state.cursor, delta, max);
    }

    pub(super) fn move_context_wire_cursor(&mut self, delta: i16) {
        let max = self.visible_context_wire_row_ids().len().saturating_sub(1);
        self.state.wire_cursor = move_index(self.state.wire_cursor, delta, max);
    }

    pub(super) fn clamp_context_cursor(&mut self) {
        let max = self.visible_context_node_ids().len().saturating_sub(1);
        self.state.cursor = self.state.cursor.min(max);
    }

    pub(super) fn clamp_context_wire_cursor(&mut self) {
        let max = self.visible_context_wire_row_ids().len().saturating_sub(1);
        self.state.wire_cursor = self.state.wire_cursor.min(max);
    }

    pub(super) fn move_context_turns_cursor(&mut self, delta: i16) {
        let max = self.visible_context_turn_seqs().len().saturating_sub(1);
        self.state.turns_cursor = move_index(self.state.turns_cursor, delta, max);
    }

    pub(super) fn clamp_context_turns_cursor(&mut self) {
        let max = self.visible_context_turn_seqs().len().saturating_sub(1);
        self.state.turns_cursor = self.state.turns_cursor.min(max);
    }
}

/// Shared cap window for the Turns view: the seqs of the most recent
/// [`CONTEXT_TURNS_ROW_LIMIT`] turns, oldest first.
pub(crate) fn visible_context_turn_seqs(report: &crate::agent::ContextReport) -> Vec<usize> {
    let skip = report
        .usage_turns
        .len()
        .saturating_sub(CONTEXT_TURNS_ROW_LIMIT);
    report
        .usage_turns
        .iter()
        .skip(skip)
        .map(|turn| turn.seq)
        .collect()
}
