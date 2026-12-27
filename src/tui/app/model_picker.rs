use super::AppState;
use crate::context_size::{SizeChange, SizeChoice, SizeError};
use crate::provider::ReasoningSelection;
use crate::tui::event::{ModalKind, PlanOpenMode};
use crate::tui::pickers::ModelOption;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelPickerPane {
    Provider,
    #[default]
    Model,
    Reasoning,
    /// The context size, saved for the model.
    Size,
}

/// Destination for a selection made in the shared model picker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ModelPickerTarget {
    #[default]
    Session,
    Subagent(String),
    SelfReview,
    ComposerPrimary(Box<crate::tui::agent_composer::AgentComposerState>),
    ComposerBackup(Box<crate::tui::agent_composer::AgentComposerState>),
}

impl ModelPickerTarget {
    pub(crate) const fn reset_label(&self) -> Option<&'static str> {
        match self {
            Self::ComposerPrimary(_) => Some("Parent default"),
            Self::ComposerBackup(_) => Some("No backup"),
            Self::Session | Self::Subagent(_) | Self::SelfReview => None,
        }
    }

    /// The panes this picker has, left to right. Only the chat's own model has
    /// a context size to pick here.
    pub(crate) const fn panes(&self) -> &'static [ModelPickerPane] {
        use ModelPickerPane::{Model, Provider, Reasoning, Size};
        match self {
            Self::Session => &[Provider, Model, Reasoning, Size],
            _ => &[Provider, Model, Reasoning],
        }
    }

    pub(crate) const fn is_composer(&self) -> bool {
        self.reset_label().is_some()
    }
}

/// Cursor, filter, and viewport state for the model picker modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelPickerState {
    pub target: ModelPickerTarget,
    pub filter: String,
    pub active_pane: ModelPickerPane,
    pub provider_cursor: usize,
    pub provider_offset: usize,
    pub cursor: usize,
    pub model_offset: usize,
    pub reasoning_cursor: usize,
    pub reasoning_offset: usize,
    pub(crate) size_cursor: usize,
    pub(crate) size_offset: usize,
    /// What was typed for a size of the user's own.
    pub(crate) typed_size: String,
    /// What the open chat holds, to warn about sizes it does not fit.
    pub(crate) used: Option<usize>,
}

impl ModelPickerState {
    /// Keep every cursor in view. Rows and capacities come in pane order.
    pub(crate) fn reconcile_offsets(&mut self, rows: [usize; 4], capacities: [usize; 4]) {
        let panes = [
            (&mut self.provider_offset, self.provider_cursor),
            (&mut self.model_offset, self.cursor),
            (&mut self.reasoning_offset, self.reasoning_cursor),
            (&mut self.size_offset, self.size_cursor),
        ];
        for (((offset, cursor), rows), capacity) in panes.into_iter().zip(rows).zip(capacities) {
            *offset = reconcile_viewport(*offset, cursor, rows, capacity);
        }
    }
}

/// Scroll-into-view for a windowed list: the cursor moves freely inside the
/// visible window and the window shifts only when the cursor crosses an edge.
/// Shared by the model picker panes and the provider manager list.
pub(crate) fn reconcile_viewport(
    offset: usize,
    cursor: usize,
    len: usize,
    capacity: usize,
) -> usize {
    if len == 0 {
        return 0;
    }
    let capacity = capacity.max(1).min(len);
    let cursor = cursor.min(len.saturating_sub(1));
    let offset = offset.min(len.saturating_sub(capacity));
    if cursor < offset {
        cursor
    } else if cursor >= offset.saturating_add(capacity) {
        cursor.saturating_add(1).saturating_sub(capacity)
    } else {
        offset
    }
}

/// The model picker shaped for one render: deduped provider rows, the models
/// under the selected provider (after filtering), and the selected model.
pub struct ModelPickerView<'a> {
    pub provider_rows: Vec<ModelOption>,
    pub filtered_models: Vec<&'a ModelOption>,
    pub selected_model: Option<&'a ModelOption>,
    pub reset_label: Option<&'static str>,
    pub reset_selected: bool,
}

impl ModelPickerPane {
    pub(super) fn moved(self, delta: i16, panes: &[Self]) -> Self {
        let current = panes.iter().position(|pane| *pane == self).unwrap_or(1);
        let next = if delta.is_negative() {
            current.saturating_sub(delta.unsigned_abs() as usize)
        } else {
            current.saturating_add(delta as usize)
        }
        .min(panes.len().saturating_sub(1));
        panes[next]
    }
}

impl AppState {
    pub(crate) fn selected_saved_plan(&self) -> Option<crate::storage::SavedPlanSummary> {
        let Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker {
            plans,
            query,
            cursor,
        })) = self.modal.as_ref()
        else {
            return None;
        };
        let filtered = Self::plan_picker_filtered_plans(plans, query);
        filtered
            .get((*cursor).min(filtered.len().saturating_sub(1)))
            .map(|plan| (*plan).clone())
    }

    pub(crate) fn selected_plan_open_mode(
        &self,
    ) -> Option<(crate::storage::SavedPlanSummary, PlanOpenMode)> {
        let Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanOpenChoice {
            plan,
            cursor,
        })) = self.modal.as_ref()
        else {
            return None;
        };
        let mode = match (*cursor).min(1) {
            0 => PlanOpenMode::CleanContext,
            _ => PlanOpenMode::ResumeSourceSession,
        };
        Some((plan.clone(), mode))
    }

    pub(crate) fn selected_start_plan_mode(&self) -> Option<crate::tui::event::StartPlanMode> {
        let Some(ModalKind::Picker(crate::tui::event::PickerModal::StartPlanChoice {
            modes,
            cursor,
        })) = self.modal.as_ref()
        else {
            return None;
        };
        modes.get(*cursor).or(modes.last()).copied()
    }

    /// Whether the displayed model's provider needs authorization.
    pub(crate) fn active_provider_needs_authorization(&self) -> bool {
        !self.choices.provider_choices.is_empty()
            && !self
                .choices
                .provider_choices
                .iter()
                .any(|choice| choice.provider_id == self.provider && choice.authorized)
    }

    pub fn sync_cached_model_choices(
        &mut self,
        session: &crate::session::SessionStore,
        registry: &crate::provider::ProviderRegistry,
        catalog: Option<&crate::model_catalog::ModelCatalog>,
    ) {
        self.choices.provider_choices =
            crate::commands::authorize_provider_choices(registry, session);
        self.choices.has_authorized_provider = self
            .choices
            .provider_choices
            .iter()
            .any(|choice| choice.authorized);
        self.choices.cached_model_choices =
            crate::tui::pickers::authorized_model_options(registry, session, catalog);
    }

    pub fn model_picker_provider_rows(entries: &[ModelOption], filter: &str) -> Vec<ModelOption> {
        // First entry per provider, in first-seen order — an O(n) seen-set
        // instead of the old O(n²) rescan.
        let mut seen = std::collections::HashSet::new();
        entries
            .iter()
            .filter(|entry| matches_query(entry, filter) && seen.insert(entry.provider_id.as_str()))
            .cloned()
            .collect()
    }

    pub fn model_picker_reasoning_choices(entry: &ModelOption) -> Vec<ReasoningSelection> {
        let mut values = vec![ReasoningSelection::Default];
        values.extend(entry.supported_reasoning.iter().copied());
        values.sort_by_cached_key(|selection| (selection.sort_rank(), selection.label()));
        // `ReasoningSelection::label` is unique for all current selections,
        // including token budgets, so adjacent equal labels are equal values
        // after sorting.
        values.dedup();
        values
    }

    pub fn plan_picker_filtered_plans<'a>(
        plans: &'a [crate::storage::SavedPlanSummary],
        query: &str,
    ) -> Vec<&'a crate::storage::SavedPlanSummary> {
        let query = query.trim().to_lowercase();
        plans
            .iter()
            .filter(|plan| {
                query.is_empty()
                    || plan.title.to_lowercase().contains(&query)
                    || plan.status.label().to_lowercase().contains(&query)
                    || plan
                        .branch
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&query)
                    || plan.id.to_string().contains(&query)
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn picker_state(&self) -> &ModelPickerState {
        let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker { state, .. })) =
            &self.modal
        else {
            panic!("expected model picker")
        };
        state
    }

    pub(crate) fn picker_state_mut(&mut self) -> Option<&mut ModelPickerState> {
        match &mut self.modal {
            Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
                state, ..
            })) => Some(state),
            _ => None,
        }
    }
}

fn matches_query(entry: &ModelOption, query: &str) -> bool {
    query.split_whitespace().all(|word| {
        entry.matches_filter(word)
            || entry
                .provider_label
                .to_lowercase()
                .contains(&word.to_lowercase())
            || entry
                .provider_id
                .to_lowercase()
                .contains(&word.to_lowercase())
    })
}

impl ModelPickerState {
    pub fn selected_provider<'a>(&self, entries: &'a [ModelOption]) -> Option<&'a ModelOption> {
        let providers = AppState::model_picker_provider_rows(entries, &self.filter);
        let selected = self.provider_cursor.min(providers.len().saturating_sub(1));
        let provider_id = providers.get(selected)?.provider_id.as_str();
        entries
            .iter()
            .find(|entry| entry.provider_id == provider_id)
    }

    pub fn filtered_models<'a>(&self, entries: &'a [ModelOption]) -> Vec<&'a ModelOption> {
        let Some(provider) = self.selected_provider(entries) else {
            return Vec::new();
        };
        let filter = self.filter.to_lowercase();
        entries
            .iter()
            .filter(|entry| entry.provider_id == provider.provider_id)
            .filter(|entry| matches_query(entry, &filter))
            .collect()
    }

    pub fn selected_model<'a>(&self, entries: &'a [ModelOption]) -> Option<&'a ModelOption> {
        let models = self.filtered_models(entries);
        let reset_rows = usize::from(self.target.reset_label().is_some());
        let selected = self.cursor.saturating_sub(reset_rows);
        (!self.reset_selected())
            .then(|| models.get(selected).copied())
            .flatten()
    }

    /// Shape the whole picker in one pass: the deduped provider rows, the models
    /// filtered to the selected provider, and the selected model. The render
    /// path builds this once per frame instead of re-deriving provider rows and
    /// the filtered list through three chained calls.
    pub fn view<'a>(&self, entries: &'a [ModelOption]) -> ModelPickerView<'a> {
        let provider_rows = AppState::model_picker_provider_rows(entries, &self.filter);
        let provider_cursor = self
            .provider_cursor
            .min(provider_rows.len().saturating_sub(1));
        let filtered_models = match provider_rows.get(provider_cursor) {
            Some(provider) => {
                let filter = self.filter.to_lowercase();
                entries
                    .iter()
                    .filter(|entry| entry.provider_id == provider.provider_id)
                    .filter(|entry| matches_query(entry, &filter))
                    .collect::<Vec<_>>()
            }
            None => Vec::new(),
        };
        let reset_label = self.target.reset_label();
        let reset_selected = reset_label.is_some() && self.cursor == 0;
        let model_cursor = self
            .cursor
            .saturating_sub(usize::from(reset_label.is_some()));
        let selected_model = (!reset_selected)
            .then(|| filtered_models.get(model_cursor).copied())
            .flatten();
        ModelPickerView {
            provider_rows,
            filtered_models,
            selected_model,
            reset_label,
            reset_selected,
        }
    }

    pub(crate) fn reset_selected(&self) -> bool {
        self.target.reset_label().is_some() && self.cursor == 0
    }

    pub(crate) fn model_row_count(&self, entries: &[ModelOption]) -> usize {
        self.filtered_models(entries).len() + usize::from(self.target.reset_label().is_some())
    }

    pub(crate) fn first_model_row(&self, entries: &[ModelOption]) -> usize {
        usize::from(
            self.target.reset_label().is_some() && !self.filtered_models(entries).is_empty(),
        )
    }

    pub fn selected_reasoning(&self, entry: &ModelOption) -> ReasoningSelection {
        let choices = AppState::model_picker_reasoning_choices(entry);
        let selected = self.reasoning_cursor.min(choices.len().saturating_sub(1));
        choices
            .get(selected)
            .copied()
            .unwrap_or(ReasoningSelection::Default)
    }

    /// The sizes on offer for a model. The last row takes a typed size.
    pub(crate) fn size_choices(&self, entry: &ModelOption) -> Vec<SizeChoice> {
        entry.sizes.choices(self.used)
    }

    /// What submitting does to the model's size.
    ///
    /// # Errors
    ///
    /// Fails when the typed size is not one this model can use.
    pub(crate) fn size_change(&self, entry: &ModelOption) -> Result<SizeChange, SizeError> {
        if self.target != ModelPickerTarget::Session {
            return Ok(SizeChange::Keep);
        }
        match self.size_choices(entry).get(self.size_cursor) {
            Some(choice) if choice.chosen => Ok(SizeChange::Keep),
            Some(choice) => Ok(SizeChange::Set(choice.tokens)),
            None if self.typed_size.is_empty() => Ok(SizeChange::Keep),
            None => entry.sizes.parse(&self.typed_size).map(SizeChange::Set),
        }
    }

    /// Point the reasoning and size panes at what the selected model uses now.
    pub(super) fn sync_setting_cursors(&mut self, entries: &[ModelOption]) {
        self.typed_size.clear();
        self.size_offset = 0;
        self.size_cursor = self
            .selected_model(entries)
            .and_then(|entry| {
                self.size_choices(entry)
                    .iter()
                    .position(|choice| choice.chosen)
            })
            .unwrap_or(0);
        let selected = self.selected_model(entries);
        let reasoning = selected.map(|entry| entry.reasoning).unwrap_or_default();
        let choices = selected
            .map(AppState::model_picker_reasoning_choices)
            .unwrap_or_else(|| vec![ReasoningSelection::Default]);
        self.reasoning_cursor = choices
            .iter()
            .position(|candidate| *candidate == reasoning)
            .unwrap_or(0);
    }
}

#[cfg(test)]
mod tests {
    use crate::tui::event::{ModalAction, PickerAction};

    use super::*;
    use crate::provider::{ReasoningEffort, ReasoningSelection};
    use crate::storage::{SavedPlanId, SavedPlanStatus, SessionId};
    use crate::tui::event::AppAction;

    fn app() -> AppState {
        AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        )
    }

    fn model_entry(provider_id: &str, provider_label: &str, model: &str) -> ModelOption {
        ModelOption {
            provider_id: provider_id.to_string(),
            connection_id: provider_id.to_string(),
            provider_label: provider_label.to_string(),
            model_id: None,
            model: model.to_string(),
            display_name: crate::tui::pickers::short_model_label(model).to_string(),
            reasoning: ReasoningSelection::default(),
            recommended_reasoning: None,
            discouraged_reasoning: Vec::new(),
            supported_reasoning: vec![
                ReasoningSelection::Low,
                ReasoningSelection::Medium,
                ReasoningSelection::High,
            ],
            shortcut_bindings: Vec::new(),
            parameter_preview: "default parameters".to_string(),
            pricing: None,
            context_window: None,
            sizes: Default::default(),
            features: Vec::new(),
            metadata_sources: crate::model_catalog::ResolvedModelMetadataSources::default(),
            catalog_drift: Vec::new(),
            unverified: false,
        }
    }

    #[test]
    fn provider_rows_keep_first_seen_order_with_interleaved_duplicates() {
        let entries = vec![
            model_entry("openai", "OpenAI", "gpt-a"),
            model_entry("anthropic", "Anthropic", "claude-a"),
            model_entry("openai", "OpenAI", "gpt-b"),
            model_entry("anthropic", "Anthropic", "claude-b"),
            model_entry("google", "Google", "gemini-a"),
        ];
        let rows = AppState::model_picker_provider_rows(&entries, "");
        let ids: Vec<&str> = rows.iter().map(|r| r.provider_id.as_str()).collect();
        assert_eq!(ids, ["openai", "anthropic", "google"]);
    }

    fn saved_plan(
        id: i64,
        title: &str,
        branch: Option<&str>,
        status: &str,
    ) -> crate::storage::SavedPlanSummary {
        crate::storage::SavedPlanSummary {
            id: SavedPlanId::from_raw(id),
            project_path: "/tmp/project".to_string(),
            title: title.to_string(),
            source_session_id: Some(SessionId::from_raw(id)),
            branch: branch.map(str::to_string),
            status: SavedPlanStatus::from_db_str(status),
            execution_session_id: None,
            saved_at_ms: 1_000,
            updated_at_ms: 1_000,
            section_count: 1,
            task_count: 2,
        }
    }

    #[test]
    fn search_filters_provider_groups_and_selects_the_displayed_model() {
        let entries = vec![
            model_entry("codex", "Codex", "gpt-a"),
            model_entry("other", "Other", "gpt-b"),
            model_entry("other", "Other", "different"),
        ];
        let state = ModelPickerState {
            filter: "OTHER gpt".into(),
            ..Default::default()
        };
        let view = state.view(&entries);
        assert_eq!(view.provider_rows.len(), 1);
        assert_eq!(view.provider_rows[0].provider_id, "other");
        assert_eq!(view.filtered_models.len(), 1);
        assert_eq!(state.selected_model(&entries).unwrap().model, "gpt-b");
    }

    #[test]
    fn model_picker_move_clamps_to_filtered_size() {
        let mut app = app();
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: vec![
                    model_entry("opencode", "OpenCode Go", "qwen3.7-max"),
                    model_entry("anthropic", "Anthropic", "claude"),
                ],
            },
        ))));
        // Filter down to a single entry, then overshoot the cursor.
        for ch in "qwen".chars() {
            app.reduce(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::InputChar(ch),
            )));
        }
        for _ in 0..40 {
            app.reduce(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::Move(1),
            )));
        }
        assert_eq!(
            app.picker_state().cursor,
            0,
            "cursor should clamp to the single filtered entry"
        );
    }

    #[test]
    fn opening_model_picker_keeps_modal_and_caches_choices() {
        let mut app = app();

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: vec![model_entry("opencode", "OpenCode Go", "qwen3.7-max")],
            },
        ))));

        assert!(matches!(
            app.modal,
            Some(ModalKind::Picker(
                crate::tui::event::PickerModal::ModelPicker { .. }
            ))
        ));
        assert_eq!(app.choices.cached_model_choices.len(), 1);
        assert_eq!(app.choices.cached_model_choices[0].model, "qwen3.7-max");
    }

    #[test]
    fn plan_picker_search_filters_and_keeps_selected_plan() {
        let mut app = app();
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanPicker {
                plans: vec![
                    saved_plan(1, "Parser cleanup", Some("main"), "draft"),
                    saved_plan(2, "Plan library", Some("feature/plans"), "started"),
                ],
                query: String::new(),
                cursor: 0,
            },
        ))));

        for ch in "library".chars() {
            app.reduce(AppAction::Picker(PickerAction::PlanPicker(
                crate::tui::event::PlanPickerAction::InputChar(ch),
            )));
        }

        assert!(matches!(
            app.modal,
            Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker { ref query, cursor: 0, .. })) if query == "library"
        ));
        let selected = app
            .selected_saved_plan()
            .expect("filtered plan should be selected");
        assert_eq!(selected.id, SavedPlanId::from_raw(2));
        assert_eq!(selected.title, "Plan library");

        app.reduce(AppAction::Picker(PickerAction::PlanPicker(
            crate::tui::event::PlanPickerAction::InputBackspace,
        )));
        assert!(matches!(
            app.modal,
            Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker { ref query, cursor: 0, .. })) if query == "librar"
        ));
    }

    #[test]
    fn plan_open_choice_defaults_to_clean_context_and_moves() {
        let mut app = app();
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanOpenChoice {
                plan: saved_plan(7, "Saved workflow", Some("main"), "draft"),
                cursor: 0,
            },
        ))));

        let (_, mode) = app
            .selected_plan_open_mode()
            .expect("open choice should be selected");
        assert_eq!(mode, PlanOpenMode::CleanContext);

        app.reduce(AppAction::Picker(PickerAction::PlanOpenChoiceMove(1)));

        let (_, mode) = app
            .selected_plan_open_mode()
            .expect("open choice should still be selected");
        assert_eq!(mode, PlanOpenMode::ResumeSourceSession);
    }

    #[test]
    fn start_plan_choice_defaults_to_clean_context_and_moves() {
        let mut app = app();
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::StartPlanChoice {
                modes: crate::tui::event::StartPlanMode::ALL,
                cursor: 0,
            },
        ))));

        assert_eq!(
            app.selected_start_plan_mode(),
            Some(crate::tui::event::StartPlanMode::CleanContext)
        );
        app.reduce(AppAction::Picker(PickerAction::StartPlanChoiceMove(1)));
        assert_eq!(
            app.selected_start_plan_mode(),
            Some(crate::tui::event::StartPlanMode::KeepContext)
        );
        app.reduce(AppAction::Picker(PickerAction::StartPlanChoiceMove(9)));
        assert_eq!(
            app.selected_start_plan_mode(),
            Some(crate::tui::event::StartPlanMode::Parallel)
        );
    }

    #[test]
    fn model_picker_pane_navigation_and_effort_selection_are_separate() {
        let mut app = app();
        let mut anthropic = model_entry("anthropic", "Anthropic", "claude");
        anthropic.supported_reasoning.clear();
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: vec![model_entry("codex", "Codex", "gpt-5.5"), anthropic],
            },
        ))));

        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::MovePane(-1),
        )));
        assert_eq!(app.picker_state().active_pane, ModelPickerPane::Provider);
        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::Move(1),
        )));
        assert_eq!(app.picker_state().provider_cursor, 1);
        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::MovePane(1),
        )));
        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::MovePane(1),
        )));
        assert_eq!(app.picker_state().active_pane, ModelPickerPane::Reasoning);
        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::Move(1),
        )));
        assert_eq!(
            app.picker_state().reasoning_cursor,
            0,
            "unsupported reasoning choices must not become selected"
        );
    }

    #[test]
    fn model_picker_uses_saved_effort_for_selected_model() {
        fn selected_reasoning(app: &AppState) -> ReasoningSelection {
            let entries = match &app.modal {
                Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
                    entries,
                    ..
                })) => entries,
                _ => panic!("model picker must be open"),
            };
            let entry = app
                .picker_state()
                .selected_model(entries)
                .expect("model should be selected");
            AppState::model_picker_reasoning_choices(entry)[app.picker_state().reasoning_cursor]
        }

        let mut app = app();
        app.model = "gpt-5.4-mini".to_string();
        let mut high = model_entry("codex", "Codex", "gpt-5.5");
        high.reasoning = ReasoningSelection::from_effort(ReasoningEffort::High);
        let mut low = model_entry("codex", "Codex", "gpt-5.4-mini");
        low.reasoning = ReasoningSelection::from_effort(ReasoningEffort::Low);

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: vec![high, low],
            },
        ))));
        assert_eq!(app.picker_state().cursor, 1);
        assert_eq!(selected_reasoning(&app), ReasoningSelection::Low);

        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::Move(i16::MIN),
        )));
        assert_eq!(app.picker_state().cursor, 0);
        assert_eq!(selected_reasoning(&app), ReasoningSelection::High);
    }

    #[test]
    fn viewport_follows_only_after_cursor_crosses_an_edge() {
        let mut state = ModelPickerState {
            cursor: 3,
            ..ModelPickerState::default()
        };
        state.reconcile_offsets([0, 12, 0, 0], [5, 5, 5, 5]);
        assert_eq!(
            state.model_offset, 0,
            "movement within the pane must not scroll"
        );

        state.cursor = 5;
        state.reconcile_offsets([0, 12, 0, 0], [5, 5, 5, 5]);
        assert_eq!(
            state.model_offset, 1,
            "crossing the bottom advances one row"
        );
        state.cursor = 7;
        state.reconcile_offsets([0, 12, 0, 0], [5, 5, 5, 5]);
        assert_eq!(state.model_offset, 3);

        state.cursor = 4;
        state.reconcile_offsets([0, 12, 0, 0], [5, 5, 5, 5]);
        assert_eq!(
            state.model_offset, 3,
            "reverse movement within the pane is stable"
        );
        state.cursor = 2;
        state.reconcile_offsets([0, 12, 0, 0], [5, 5, 5, 5]);
        assert_eq!(state.model_offset, 2, "crossing the top retreats one row");
    }

    #[test]
    fn viewport_handles_page_home_end_resize_and_result_shrink() {
        let mut state = ModelPickerState {
            cursor: 14,
            model_offset: 4,
            ..ModelPickerState::default()
        };
        state.reconcile_offsets([0, 20, 0, 0], [5, 5, 5, 5]);
        assert_eq!(
            state.model_offset, 10,
            "page movement makes its result visible"
        );

        state.cursor = 0;
        state.reconcile_offsets([0, 20, 0, 0], [5, 5, 5, 5]);
        assert_eq!(state.model_offset, 0, "Home reveals the first row");
        state.cursor = 19;
        state.reconcile_offsets([0, 20, 0, 0], [5, 5, 5, 5]);
        assert_eq!(state.model_offset, 15, "End reveals the last row");

        state.reconcile_offsets([0, 20, 0, 0], [5, 10, 5, 5]);
        assert_eq!(
            state.model_offset, 10,
            "a taller terminal clamps the offset"
        );
        state.cursor = 2;
        state.reconcile_offsets([0, 3, 0, 0], [5, 10, 5, 5]);
        assert_eq!(state.model_offset, 0, "shrinking results clamps the offset");
    }

    #[test]
    fn opening_filtering_and_provider_changes_reset_affected_offsets() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: vec![],
            },
        ));
        app.picker_state_mut().unwrap().provider_offset = 4;
        app.picker_state_mut().unwrap().model_offset = 5;
        app.picker_state_mut().unwrap().reasoning_offset = 2;
        let entries = vec![
            model_entry("codex", "Codex", "gpt-a"),
            model_entry("codex", "Codex", "gpt-b"),
            model_entry("anthropic", "Anthropic", "claude"),
        ];
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                entries,
                state: Default::default(),
            },
        ))));
        assert_eq!(app.picker_state().provider_offset, 0);
        assert_eq!(app.picker_state().model_offset, 0);
        assert_eq!(app.picker_state().reasoning_offset, 0);

        app.picker_state_mut().unwrap().model_offset = 1;
        app.picker_state_mut().unwrap().reasoning_offset = 1;
        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::InputChar('g'),
        )));
        assert_eq!(app.picker_state().model_offset, 0);
        assert_eq!(app.picker_state().reasoning_offset, 0);

        app.picker_state_mut().unwrap().active_pane = ModelPickerPane::Provider;
        app.picker_state_mut().unwrap().model_offset = 1;
        app.picker_state_mut().unwrap().reasoning_offset = 1;
        app.reduce(AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::Move(1),
        )));
        assert_eq!(app.picker_state().model_offset, 0);
        assert_eq!(app.picker_state().reasoning_offset, 0);
    }

    #[test]
    fn the_size_pane_offers_sizes_and_takes_a_typed_one() {
        use crate::tui::event::ModelPickerAction as Action;
        let mut app = app();
        let mut entry = model_entry("codex", "Codex", "test-model");
        entry.sizes.maximum = Some(500_000);
        entry.sizes.chosen = Some(200_000);
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                entries: vec![entry.clone()],
                state: Default::default(),
            },
        ))));
        let pick = |app: &mut AppState, action| {
            app.reduce(AppAction::Picker(PickerAction::ModelPicker(action)));
        };
        let change = |app: &AppState| app.picker_state().size_change(&entry);

        assert_eq!(change(&app), Ok(SizeChange::Keep), "opens on what is saved");
        pick(&mut app, Action::MovePane(2));
        assert_eq!(app.picker_state().active_pane, ModelPickerPane::Size);
        pick(&mut app, Action::Move(-1));
        assert_eq!(change(&app), Ok(SizeChange::Set(Some(128_000))));
        pick(&mut app, Action::Move(i16::MIN));
        assert_eq!(change(&app), Ok(SizeChange::Set(None)), "automatic");

        for ch in "90k".chars() {
            pick(&mut app, Action::InputChar(ch));
        }
        assert_eq!(app.picker_state().filter, "", "the filter is left alone");
        assert_eq!(change(&app), Ok(SizeChange::Set(Some(90_000))));
        for _ in 0..2 {
            pick(&mut app, Action::InputBackspace);
        }
        assert_eq!(change(&app), Err(SizeError::TooSmall(9)));
        pick(&mut app, Action::InputBackspace);
        assert_eq!(change(&app), Ok(SizeChange::Keep), "nothing typed");
    }

    #[test]
    fn only_the_chats_own_model_has_a_size_pane() {
        let last = |target: ModelPickerTarget| ModelPickerPane::Model.moved(9, target.panes());
        assert_eq!(last(ModelPickerTarget::Session), ModelPickerPane::Size);
        assert_eq!(
            last(ModelPickerTarget::SelfReview),
            ModelPickerPane::Reasoning
        );
    }

    #[test]
    fn composer_primary_open_preselects_current_model_and_effort() {
        let mut app = app();
        let mut state = crate::tui::agent_composer::AgentComposerState::new();
        state.field = crate::tui::agent_composer::AgentComposerField::Model;
        state.set_focused_model_selection(
            "anthropic:claude-b".to_string(),
            ReasoningSelection::High,
        );

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: ModelPickerState {
                    target: ModelPickerTarget::ComposerPrimary(Box::new(state)),
                    ..Default::default()
                },
                entries: vec![
                    model_entry("codex", "Codex", "gpt-a"),
                    model_entry("anthropic", "Anthropic", "claude-a"),
                    model_entry("anthropic", "Anthropic", "claude-b"),
                ],
            },
        ))));

        assert_eq!(app.picker_state().provider_cursor, 1);
        assert_eq!(
            app.picker_state().cursor,
            2,
            "reset row occupies cursor zero"
        );
        let entries = match app.modal.as_ref() {
            Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
                entries,
                ..
            })) => entries,
            _ => panic!("model picker should be open"),
        };
        let selected = app
            .picker_state()
            .selected_model(entries)
            .expect("configured primary should be selected");
        assert_eq!(selected.model, "claude-b");
        assert_eq!(
            app.picker_state().selected_reasoning(selected),
            ReasoningSelection::High
        );
    }

    #[test]
    fn composer_backup_open_is_independent_and_cancel_restores_state() {
        let mut app = app();
        let mut state = crate::tui::agent_composer::AgentComposerState::new();
        state.field = crate::tui::agent_composer::AgentComposerField::BackupModel;
        state.model.set_text("codex:gpt-a".to_string());
        state.effort_index = 4;
        state
            .set_focused_model_selection("anthropic:claude-b".to_string(), ReasoningSelection::Low);
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: ModelPickerState {
                    target: ModelPickerTarget::ComposerBackup(Box::new(state)),
                    ..Default::default()
                },
                entries: vec![
                    model_entry("codex", "Codex", "gpt-a"),
                    model_entry("anthropic", "Anthropic", "claude-b"),
                ],
            },
        ))));

        app.reduce(AppAction::Modal(ModalAction::CloseModal));

        let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            app.modal.as_ref()
        else {
            panic!("cancel should restore the composer");
        };
        assert_eq!(state.selected_model(), Some("codex:gpt-a"));
        assert_eq!(state.selected_effort(), Some("high"));
        assert_eq!(state.selected_fallback_model(), Some("anthropic:claude-b"));
        assert_eq!(state.selected_fallback_effort(), Some("low"));
    }

    #[test]
    fn composer_without_model_entries_keeps_reset_row() {
        let mut app = app();
        let state = crate::tui::agent_composer::AgentComposerState::new();

        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: ModelPickerState {
                    target: ModelPickerTarget::ComposerPrimary(Box::new(state)),
                    ..Default::default()
                },
                entries: Vec::new(),
            },
        ))));

        assert!(app.picker_state().reset_selected());
        assert_eq!(app.picker_state().model_row_count(&[]), 1);
    }
}
