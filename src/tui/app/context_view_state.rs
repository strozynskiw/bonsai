use std::collections::HashSet;

use super::*;
use crate::context_view::{
    ContextControlAction, ContextEdit, ContextHint, ContextItem, ContextOverview,
};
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
            overview: ContextOverview::from_report(&report),
            report,
            state: ContextModalState {
                expanded,
                ..Default::default()
            },
        }
    }
    /// Show a newer report, keeping the cursor on the same row.
    pub(super) fn refresh(&mut self, report: crate::agent::ContextReport) {
        let selected = self.selected_overview_row();
        self.overview = ContextOverview::from_report(&report);
        self.report = report;
        let overview = &self.overview;
        self.state
            .overview
            .ticked
            .retain(|id| overview.item(id).is_some());
        let rows = self.overview_rows();
        let cursor = selected
            .and_then(|key| rows.iter().position(|row| *row == key))
            .unwrap_or(self.state.overview.cursor);
        self.state.overview.cursor = cursor.min(rows.len().saturating_sub(1));
        self.clamp_context_cursor();
        self.clamp_context_wire_cursor();
        self.clamp_context_turns_cursor();
    }

    /// The overview's selectable rows, top to bottom.
    pub(crate) fn overview_rows(&self) -> Vec<OverviewKey> {
        let mut rows = Vec::new();
        for group in &self.overview.categories {
            let key = OverviewKey::Category(group.category);
            let open = self.state.overview.open.contains(&key);
            rows.push(key);
            if open {
                rows.extend(
                    group
                        .items
                        .iter()
                        .map(|item| OverviewKey::Item(item.id.clone())),
                );
            }
        }
        if !self.overview.on_demand.is_empty() {
            rows.push(OverviewKey::OnDemand);
        }
        rows
    }

    pub(crate) fn selected_overview_row(&self) -> Option<OverviewKey> {
        self.overview_rows()
            .into_iter()
            .nth(self.state.overview.cursor)
    }

    pub(crate) fn selected_overview_item(&self) -> Option<&ContextItem> {
        match self.selected_overview_row()? {
            OverviewKey::Item(id) => self.overview.item(&id),
            OverviewKey::Category(_) | OverviewKey::OnDemand => None,
        }
    }

    /// The ticked rows, or the selected one when nothing is ticked.
    pub(crate) fn overview_targets(&self) -> Vec<&ContextItem> {
        if self.state.overview.ticked.is_empty() {
            return self.selected_overview_item().into_iter().collect();
        }
        self.overview
            .items()
            .filter(|item| self.state.overview.ticked.contains(&item.id))
            .collect()
    }

    /// What `action` means for the current targets: turn it on, or off when
    /// every one of them already has it.
    ///
    /// # Errors
    ///
    /// Returns what to tell the user when no target accepts the action.
    pub(crate) fn overview_edit(
        &self,
        action: ContextControlAction,
    ) -> Result<(Vec<String>, ContextEdit), &'static str> {
        let targets = self.overview_targets();
        if targets.is_empty() {
            return Err("Open a category with Enter, then choose an item.");
        }
        let allowed = targets
            .into_iter()
            .filter(|item| item.controls.allows(action))
            .collect::<Vec<_>>();
        if allowed.is_empty() {
            return Err(match action {
                ContextControlAction::ToggleStub => "Only files and tool output can be shortened.",
                ContextControlAction::RestoreSummarySource => {
                    "Only a summary can be turned back into the original."
                }
                ContextControlAction::TogglePin | ContextControlAction::ToggleDropNextTurn => {
                    "This is part of every request and can't be changed here."
                }
            });
        }
        let on = ContextEdit::new(action, true);
        let edit = if allowed.iter().all(|item| on.holds(item.state)) {
            ContextEdit::new(action, false)
        } else {
            on
        };
        Ok((
            allowed
                .iter()
                .filter(|item| !edit.holds(item.state))
                .map(|item| item.id.clone())
                .collect(),
            edit,
        ))
    }

    pub(super) fn move_overview_cursor(&mut self, delta: i16) {
        let max = self.overview_rows().len().saturating_sub(1);
        self.state.overview.cursor = move_index(self.state.overview.cursor, delta, max);
    }

    pub(super) fn select_overview_row(&mut self, key: &OverviewKey) {
        if let Some(index) = self.overview_rows().iter().position(|row| row == key) {
            self.state.overview.cursor = index;
        }
    }

    pub(super) fn set_overview_open(&mut self, key: OverviewKey, open: bool) {
        if open {
            self.state.overview.open.insert(key);
            self.state.reveal_expanded = true;
        } else {
            self.state.overview.open.remove(&key);
        }
    }

    pub(super) fn toggle_overview_tick(&mut self) {
        let Some(item) = self.selected_overview_item() else {
            self.state.overview.notice =
                Some("Open a category with Enter, then tick its items.".to_string());
            return;
        };
        if !item.controls.any() {
            self.state.overview.notice =
                Some("This is part of every request and can't be changed here.".to_string());
            return;
        }
        let id = item.id.clone();
        if !self.state.overview.ticked.remove(&id) {
            self.state.overview.ticked.insert(id);
        }
    }

    /// Tick the rows the hint is about and open their categories.
    pub(super) fn tick_hinted_rows(&mut self) {
        let Some(ContextHint::LargeResults { ids, .. }) = self.overview.hint.clone() else {
            return;
        };
        let categories = self
            .overview
            .categories
            .iter()
            .filter(|group| group.items.iter().any(|item| ids.contains(&item.id)))
            .map(|group| OverviewKey::Category(group.category))
            .collect::<Vec<_>>();
        self.state.overview.open.extend(categories);
        if let Some(first) = ids.first() {
            self.select_overview_row(&OverviewKey::Item(first.clone()));
        }
        self.state.overview.ticked = ids.into_iter().collect();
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
