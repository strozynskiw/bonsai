use crate::tui::event::{MemoryAddWizardAction, ModalAction};
use crate::tui::event::{ModalKind, ModeRow, SubtaskListPane, UsageTab};

mod low_volume;
mod mode_picker_seeding;
use mode_picker_seeding::seed_mode_picker_rows;

use super::super::{AppState, ModalReturn, ModelPickerPane, move_index, step_cursor};

/// Replace a modal list's rows while preserving its selection: if the
/// previously selected id still exists the cursor follows it, otherwise the old
/// cursor is clamped to the new bounds. Returns `true` when the selected row
/// changed position or the list emptied; the scroll reset on that stays with
/// the caller because it differs per list (the peer list intentionally has
/// none).
fn replace_keeping_selection<T, Id: PartialEq + Clone>(
    items: &mut Vec<T>,
    cursor: &mut usize,
    fresh: Vec<T>,
    id_of: impl Fn(&T) -> &Id,
) -> bool {
    let previous_cursor = *cursor;
    let previous_id = items.get(previous_cursor).map(|item| id_of(item).clone());
    *items = fresh;
    *cursor = previous_id
        .and_then(|id| items.iter().position(|item| *id_of(item) == id))
        .unwrap_or_else(|| previous_cursor.min(items.len().saturating_sub(1)));
    items.is_empty() || previous_cursor != *cursor
}

pub(super) fn handle(app: &mut AppState, action: ModalAction) {
    match action {
        ModalAction::EditSavedSearch(edit) => {
            if let Some(ModalKind::Detail(crate::tui::event::DetailModal::SavedSearch(query))) =
                &mut app.modal
            {
                query.edit(edit);
            }
        }
        ModalAction::FilterHelp(edit) => {
            if app.modal_ui.help_filter.edit(edit) {
                app.modal_ui.help_cursor = Some(0);
                app.modal_ui.modal_scroll = 0;
            }
        }
        ModalAction::MoveHelp(delta) => {
            let count = crate::tui::widgets::modal::filtered_help_rows(app).len();
            app.modal_ui.help_cursor = Some(move_index(
                app.modal_ui.help_cursor.unwrap_or(0),
                delta,
                count.saturating_sub(1),
            ));
        }
        ModalAction::InsertHelpCommand => {
            let rows = crate::tui::widgets::modal::filtered_help_rows(app);
            if let Some(name) = rows
                .get(app.modal_ui.help_cursor.unwrap_or(0))
                .and_then(|row| row.label.split_whitespace().next())
                .filter(|name| name.starts_with('/'))
            {
                app.dismiss_modal();
                if app.input().is_empty() {
                    app.composer.set_text(format!("{name} "));
                    app.recompute_completion();
                } else {
                    app.set_session_toast("Draft kept. Clear it before inserting a command.");
                }
            }
        }
        ModalAction::Controls(action) => low_volume::handle(app, action),
        ModalAction::OpenTaskList => open_task_list(app),
        ModalAction::RefreshTaskList { tasks } => refresh_task_list(app, tasks),
        ModalAction::TaskListMove(delta) => task_list_move(app, delta),
        ModalAction::TaskListDeleteSelected => {
            // Runtime effect: `tui::runtime_actions` owns the async
            // background-task registry.
        }
        ModalAction::SetTaskListStatus(status) => {
            app.notices.task_list_status = status;
        }
        ModalAction::OpenPeerList { peers } => open_peer_list(app, peers),
        ModalAction::RefreshPeerList { peers } => refresh_peer_list(app, peers),
        ModalAction::PeerListMove(delta) => peer_list_move(app, delta),
        ModalAction::DoctorMove(delta) => doctor_move(app, delta),
        ModalAction::OpenUsageDashboard { dashboard } => open_usage_dashboard(app, dashboard),
        ModalAction::UsageDashboardCycleTab(steps) => usage_dashboard_cycle_tab(app, steps),
        ModalAction::UsageDashboardSelectTab(selected) => usage_dashboard_select_tab(app, selected),
        ModalAction::RefreshMove(delta) => refresh_move(app, delta),
        ModalAction::RefreshClose => {
            app.dismiss_modal();
        }
        ModalAction::RefreshSourceUpdate {
            generation,
            index,
            source,
        } => refresh_source_update(app, generation, index, source),
        ModalAction::RefreshFinished { generation } => {
            // All sources settled — the modal stays open so the user can read
            // the diffs; closure is an explicit Esc/Enter. We keep this arm so
            // the RuntimeEvent → AppAction bridge has a reducer no-op target
            // (the task state is managed by the runtime handler).
            let _ = generation;
        }
        ModalAction::OpenSubtaskList => open_subtask_list(app),
        ModalAction::RefreshSubtaskList { subtasks } => refresh_subtask_list(app, subtasks),
        ModalAction::SubtaskListMove(delta) => subtask_list_move(app, delta),
        ModalAction::SubtaskListSetPane(next) => subtask_list_set_pane(app, next),
        ModalAction::SubtaskListTogglePane => subtask_list_toggle_pane(app),
        ModalAction::SubtaskClearModelOverride => subtask_clear_model_override(app),
        ModalAction::EpisodesMove(delta) => episodes_move(app, delta),
        ModalAction::DraftEpisodeRecall => draft_episode_recall(app),
        ModalAction::OpenModal(kind) => open_modal(app, kind),
        ModalAction::CloseModal => close_modal(app),
        ModalAction::CopySideAnswer => {
            if let Some(answer) = app.side_answer().map(str::to_owned) {
                app.copy_text_to_clipboard(&answer, "Copied the answer.");
            }
        }
        ModalAction::ExplainDenial => {
            if app.modal_ui.confirmation.is_none()
                && let Some((request, _)) = app.modal.as_ref().and_then(ModalKind::denial_target)
            {
                app.modal_ui.confirmation = Some(crate::tui::event::PendingConfirmation::Denial {
                    request,
                    explanation: Default::default(),
                });
            }
        }
        ModalAction::DenialEdit(edit) => {
            if let Some(crate::tui::event::PendingConfirmation::Denial { explanation, .. }) =
                &mut app.modal_ui.confirmation
            {
                explanation.edit(edit);
            }
        }
        ModalAction::PromptDecision { .. } | ModalAction::SubmitDenial(_) => {
            // Runtime effect: `tui::runtime_actions::respond_to_prompt_decision`
            // responds through the interaction service using the modal's
            // request id (and emits the audit banner for approved sandbox
            // escalations).
        }
        ModalAction::ResetPermissionToolTimer { command, at } => {
            app.reset_permission_tool_timer(&command, at);
        }
        ModalAction::QuestionReply(mode) => {
            use crate::tui::event::{DetailModal::QuestionPrompt, QuestionMode};
            if !matches!(app.modal_ui.question_mode, QuestionMode::Fixed)
                && let Some(ModalKind::Detail(QuestionPrompt {
                    cursor,
                    selected,
                    multiple,
                    reveal_cursor,
                    ..
                })) = &mut app.modal
            {
                // A hidden question is rebuilt from the original options.
                // Going back must restore the choices this note refers to.
                if let QuestionMode::Note(choices) = &app.modal_ui.question_mode {
                    if *multiple {
                        for (index, checked) in selected.iter_mut().enumerate() {
                            *checked = choices.contains(&index);
                        }
                    } else if let Some(first) = choices.first() {
                        *cursor = *first;
                    }
                }
                *reveal_cursor = !mode.editing();
                app.modal_ui.question_mode = mode;
                app.modal_ui.question_answer.1 = Default::default();
                app.modal_ui.modal_scroll = 0;
                app.modal_ui.typed_at_question = false;
            }
        }
        ModalAction::QuestionMove(delta) => question_move(app, delta),
        ModalAction::QuestionToggle => question_toggle(app),
        ModalAction::QuestionEdit(edit) => {
            app.modal_ui.question_answer.1.edit(edit);
        }
        ModalAction::QuestionSubmit => {
            // Runtime effect: finalized by `tui::runtime_actions` with the
            // current request id.
        }
        ModalAction::QuestionCancel => {
            // Runtime effect: finalized by `tui::runtime_actions` with the
            // current request id.
        }
        ModalAction::MemoryManagerMove(delta) => memory_manager_move(app, delta),
        ModalAction::MemoryManagerToggleEnabled
        | ModalAction::MemoryManagerDelete
        | ModalAction::MemoryManagerAdd
        | ModalAction::MemoryManagerEdit => {
            // Runtime effect: handled by `tui::runtime_actions`.
        }
        ModalAction::MemoryAddWizard(action) => memory_add_wizard(app, action),

        ModalAction::SettingsMove(delta) => settings_move(app, delta),
        ModalAction::OnboardingMove(delta) => onboarding_move(app, delta),
        ModalAction::OnboardingType(ch) => {
            app.composer.reset_navigation();
            app.composer.insert_char(ch);
            app.onboarding.typing = true;
        }
        ModalAction::OnboardingSubmit => {
            // Runtime effect: persist the selected default before closing.
        }
    }
}

/// Clamp a list-backed modal's opening cursor to its row count, in place.
/// One shared table instead of a bespoke clone-and-clamp block per variant:
/// a caller may pass a stale cursor (reopening a picker whose rows shrank),
/// and an out-of-range cursor must never survive into the rendered modal.
/// Variants without a cursor — or whose cursor is seeded elsewhere
/// (`ModelPicker`, `ModePicker`) — fall through untouched.
fn clamp_open_cursor(kind: &mut ModalKind) {
    let (cursor, max) = match kind {
        ModalKind::Detail(crate::tui::event::DetailModal::Episodes { rows, cursor }) => {
            (cursor, rows.len().saturating_sub(1))
        }
        ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker(picker)) => {
            let max = picker.rows().len().saturating_sub(1);
            (&mut picker.cursor, max)
        }
        ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker {
            plans,
            query,
            cursor,
        }) => {
            let max = AppState::plan_picker_filtered_plans(plans, query)
                .len()
                .saturating_sub(1);
            (cursor, max)
        }
        ModalKind::Picker(crate::tui::event::PickerModal::PlanOpenChoice { cursor, .. })
        | ModalKind::Picker(crate::tui::event::PickerModal::BudgetWarning { cursor, .. }) => {
            (cursor, 1)
        }
        ModalKind::Picker(crate::tui::event::PickerModal::StartPlanChoice { modes, cursor }) => {
            (cursor, modes.len().saturating_sub(1))
        }
        ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker {
            providers,
            query,
            cursor,
            ..
        })
        | ModalKind::Picker(crate::tui::event::PickerModal::UnauthorizeProviderPicker {
            providers,
            query,
            cursor,
            ..
        }) => {
            let max = crate::tui::pickers::filter_authorize_providers(providers, query)
                .len()
                .saturating_sub(1);
            (cursor, max)
        }
        ModalKind::Manager(manager) => return clamp_manager_cursor(manager),
        ModalKind::Picker(crate::tui::event::PickerModal::ReviewScopePicker { cursor }) => (
            cursor,
            crate::agent::ReviewScope::all().len().saturating_sub(1),
        ),
        ModalKind::Picker(crate::tui::event::PickerModal::ThemePicker { cursor, .. }) => (
            cursor,
            crate::tui::theme::auto::picker_len().saturating_sub(1),
        ),
        ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand { rows, cursor, .. }) => {
            (cursor, rows.len().saturating_sub(1))
        }
        _ => return,
    };
    *cursor = (*cursor).min(max);
}

/// Index of the first selectable value row, used as the initial cursor when
/// the `/mode` picker opens so it never starts on a non-cyclable header.
fn first_value_row(rows: &[ModeRow]) -> usize {
    rows.iter().position(ModeRow::is_value).unwrap_or(0)
}

/// Move the `/mode` cursor by `delta` over value rows only, skipping headers
/// so the selection never lands on a non-cyclable axis label. Clamps to the
/// first/last value row.
pub(super) fn move_mode_cursor(rows: &[ModeRow], current: usize, delta: i16) -> usize {
    let values: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.is_value())
        .map(|(index, _)| index)
        .collect();
    let Some(last) = values.len().checked_sub(1) else {
        return current;
    };
    // Position of `current` among the value rows: the value at or after the
    // cursor, falling back to the last one if the cursor sits past them all.
    let pos = values
        .iter()
        .position(|&index| index >= current)
        .unwrap_or(last);
    values[move_index(pos, delta, last)]
}

/// Move the `/settings` cursor among visible, selectable rows.
fn move_settings_cursor(
    rows: &[crate::tui::event::SettingsRow],
    current: usize,
    delta: i16,
) -> usize {
    let selectable: Vec<usize> = crate::tui::settings::visible_rows(rows)
        .filter(|(_, row)| row.is_selectable())
        .map(|(index, _)| index)
        .collect();
    let Some(last) = selectable.len().checked_sub(1) else {
        return current;
    };
    let pos = selectable
        .iter()
        .position(|&index| index >= current)
        .unwrap_or(last);
    selectable[move_index(pos, delta, last)]
}

fn open_task_list(app: &mut AppState) {
    // Reopening replaces whatever modal is up, so it can be taken.
    let (tasks, cursor) =
        if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::TaskList {
            tasks,
            cursor,
        })) = app.modal.take()
        {
            let max = tasks.len().saturating_sub(1);
            (tasks, cursor.min(max))
        } else {
            (app.background_tasks.clone(), 0)
        };
    app.open_modal(
        ModalKind::Manager(crate::tui::event::ManagerModal::TaskList { tasks, cursor }),
        ModalReturn::Caller,
    );
}

fn refresh_task_list(app: &mut AppState, tasks: Vec<crate::background::BackgroundTaskSnapshot>) {
    app.background_tasks = tasks;
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::TaskList {
        tasks: current_tasks,
        cursor,
    })) = &mut app.modal
        && replace_keeping_selection(
            current_tasks,
            cursor,
            app.background_tasks.clone(),
            |task| &task.id,
        )
    {
        app.modal_ui.modal_scroll = 0;
    }
}

fn task_list_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::TaskList { tasks, cursor })) =
        &mut app.modal
        && step_cursor(cursor, delta, tasks.len())
    {
        app.modal_ui.modal_scroll = 0;
    }
}

fn open_peer_list(app: &mut AppState, peers: Vec<crate::peer::PeerOverview>) {
    let cursor = if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::PeerList {
        cursor,
        ..
    })) = &app.modal
    {
        (*cursor).min(peers.len().saturating_sub(1))
    } else {
        0
    };
    app.open_modal(
        ModalKind::Manager(crate::tui::event::ManagerModal::PeerList { peers, cursor }),
        ModalReturn::Caller,
    );
}

fn refresh_peer_list(app: &mut AppState, peers: Vec<crate::peer::PeerOverview>) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::PeerList {
        peers: current_peers,
        cursor,
    })) = &mut app.modal
    {
        // Preserve the selected peer across refreshes by session id.
        replace_keeping_selection(current_peers, cursor, peers, |peer| &peer.id);
    }
}

fn peer_list_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::PeerList { peers, cursor })) =
        &mut app.modal
    {
        step_cursor(cursor, delta, peers.len());
    }
}

fn doctor_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::Doctor { report, cursor })) =
        &mut app.modal
    {
        step_cursor(cursor, delta, report.checks.len());
    }
}

fn open_usage_dashboard(app: &mut AppState, dashboard: Box<crate::storage::UsageDashboard>) {
    let tab = if let Some(ModalKind::Detail(crate::tui::event::DetailModal::UsageDashboard {
        tab,
        ..
    })) = &app.modal
    {
        *tab
    } else {
        UsageTab::Activity
    };
    app.open_modal(
        ModalKind::Detail(crate::tui::event::DetailModal::UsageDashboard { dashboard, tab }),
        ModalReturn::Caller,
    );
}

fn usage_dashboard_cycle_tab(app: &mut AppState, steps: i8) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::UsageDashboard { tab, .. })) =
        &mut app.modal
    {
        let next = tab.cycled(steps);
        usage_dashboard_select_tab(app, next);
    }
}

fn usage_dashboard_select_tab(app: &mut AppState, selected: UsageTab) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::UsageDashboard { tab, .. })) =
        &mut app.modal
        && *tab != selected
    {
        app.modal_ui.usage_offsets[*tab as usize] = app.modal_ui.modal_scroll;
        *tab = selected;
        app.modal_ui.modal_scroll = app.modal_ui.usage_offsets[selected as usize];
        app.modal_ui.modal_selection = None;
    }
}

fn refresh_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::Refresh {
        sources, cursor, ..
    })) = &mut app.modal
        && step_cursor(cursor, delta, sources.len())
    {
        app.modal_ui.modal_scroll = 0;
    }
}

fn refresh_source_update(
    app: &mut AppState,
    generation: u64,
    index: usize,
    source: crate::commands::RefreshSourceState,
) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::Refresh {
        sources,
        generation: modal_gen,
        ..
    })) = &mut app.modal
    {
        if *modal_gen != generation {
            return;
        }
        if index < sources.len() {
            sources[index] = source;
        }
    }
}

fn open_subtask_list(app: &mut AppState) {
    let (subtasks, cursor, pane) =
        if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList {
            subtasks,
            cursor,
            pane,
        })) = app.modal.take()
        {
            let max = subtasks.len().saturating_sub(1);
            (subtasks, cursor.min(max), pane)
        } else {
            (app.delegation.subtasks.clone(), 0, SubtaskListPane::List)
        };
    app.open_modal(
        ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList {
            subtasks,
            cursor,
            pane,
        }),
        ModalReturn::Caller,
    );
}

fn refresh_subtask_list(app: &mut AppState, subtasks: Vec<crate::subagent::SubagentSnapshot>) {
    app.delegation.subtasks = subtasks.clone();
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList {
        subtasks: current,
        cursor,
        ..
    })) = &mut app.modal
        && replace_keeping_selection(current, cursor, subtasks, |sub| &sub.id)
    {
        app.modal_ui.modal_scroll = 0;
    }
}

fn subtask_list_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList {
        subtasks,
        cursor,
        pane,
    })) = &mut app.modal
    {
        *pane = SubtaskListPane::List;
        if step_cursor(cursor, delta, subtasks.len()) {
            app.modal_ui.modal_scroll = 0;
        }
    }
}

fn subtask_list_set_pane(app: &mut AppState, next: SubtaskListPane) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList { pane, .. })) =
        &mut app.modal
    {
        *pane = next;
    }
}

fn subtask_list_toggle_pane(app: &mut AppState) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList { pane, .. })) =
        &mut app.modal
    {
        *pane = pane.toggled();
    }
}

fn subtask_clear_model_override(app: &mut AppState) {
    // `d` reverts the selected agent to the default (session) model by
    // dropping its pending override; the next delegation inherits again.
    if let Some(agent) = app.selected_subtask().map(|sub| sub.agent.clone()) {
        app.resources
            .subagent_model_overrides
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(agent.as_ref());
    }
}

fn draft_episode_recall(app: &mut AppState) {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::Episodes { rows, cursor })) =
        &app.modal
    else {
        return;
    };
    let Some(row) = rows.get(*cursor).filter(|row| row.archived_messages > 0) else {
        return;
    };
    // Only the numeric identifier crosses into the composer. Titles, cards
    // and tool output are historical data and must never become instructions.
    let seq = row.seq;
    app.dismiss_modal();
    if !app.input().is_empty() {
        app.set_session_toast("Draft kept. Clear it before drafting a recall request.");
        return;
    }
    app.focus = crate::tui::app::Focus::Input;
    app.composer.insert_text(&format!(
        "Recall episode #{seq} and summarize its decisions, evidence and unfinished work. "
    ));
    app.recompute_completion();
}

fn episodes_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::Episodes { rows, cursor })) =
        &mut app.modal
        && step_cursor(cursor, delta, rows.len())
    {
        app.modal_ui.modal_scroll = 0;
    }
}

fn open_modal(app: &mut AppState, mut kind: ModalKind) {
    if let ModalKind::Detail(crate::tui::event::DetailModal::Context(report)) = &kind {
        app.latest_context_report = Some(report.report.clone());
    }
    if let ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker { entries, state }) =
        &mut kind
    {
        seed_model_picker(app, entries, state);
    }
    if let ModalKind::Picker(crate::tui::event::PickerModal::ModePicker { .. }) = &kind {
        let rows = seed_mode_picker_rows(app);
        // Open on the first cyclable value so the cursor never starts
        // on a non-selectable header.
        let cursor = first_value_row(&rows);
        kind = ModalKind::Picker(crate::tui::event::PickerModal::ModePicker { rows, cursor });
    }
    clamp_open_cursor(&mut kind);
    app.open_modal(kind, ModalReturn::Input);
}

fn seed_model_picker(
    app: &mut AppState,
    entries: &[crate::tui::pickers::ModelOption],
    picker: &mut crate::tui::app::ModelPickerState,
) {
    app.choices.cached_model_choices = entries.to_vec();
    picker.used = app
        .latest_context_report
        .as_ref()
        .map(crate::agent::ContextReport::used_tokens);
    picker.filter.clear();
    picker.active_pane = ModelPickerPane::Model;
    use crate::tui::app::ModelPickerTarget;
    let composer_selection = match &picker.target {
        ModelPickerTarget::ComposerPrimary(state) => {
            Some((state.selected_model(), state.selected_effort()))
        }
        ModelPickerTarget::ComposerBackup(state) => Some((
            state.selected_fallback_model(),
            state.selected_fallback_effort(),
        )),
        ModelPickerTarget::Session
        | ModelPickerTarget::Subagent(_)
        | ModelPickerTarget::SelfReview => None,
    }
    .map(|(selector, effort)| (selector.map(str::to_string), effort.map(str::to_string)));
    let providers = AppState::model_picker_provider_rows(entries, &picker.filter);
    let selected_connection = composer_selection
        .as_ref()
        .and_then(|(selector, _)| selector.as_deref())
        .and_then(|selector| selector.split_once(':'))
        .map(|(connection, _)| connection);
    picker.provider_cursor = selected_connection
        .and_then(|connection| {
            providers
                .iter()
                .position(|entry| entry.connection_id == connection)
        })
        .or_else(|| {
            providers
                .iter()
                .position(|entry| entry.provider_id == app.provider)
        })
        .unwrap_or(0);
    picker.provider_offset = 0;
    picker.cursor = picker.first_model_row(entries);
    picker.model_offset = 0;
    picker.reasoning_offset = 0;
    select_model_row(app, picker, entries, composer_selection);
}
fn select_model_row(
    app: &AppState,
    picker: &mut crate::tui::app::ModelPickerState,
    entries: &[crate::tui::pickers::ModelOption],
    composer_selection: Option<(Option<String>, Option<String>)>,
) {
    if picker.selected_provider(entries).is_some() {
        let models = picker.filtered_models(entries);
        let reset_rows = usize::from(picker.target.reset_label().is_some());
        let selected_model = composer_selection
            .as_ref()
            .and_then(|(selector, _)| selector.as_deref())
            .and_then(|selector| selector.split_once(':'))
            .map(|(_, model)| model);
        let selected_model =
            selected_model.or_else(|| (!picker.target.is_composer()).then_some(app.model.as_str()));
        picker.cursor = selected_model
            .and_then(|selected_model| {
                models
                    .iter()
                    .position(|model| model.matches_model(selected_model))
            })
            .map(|cursor| cursor + reset_rows)
            .unwrap_or_else(|| {
                if picker.target.is_composer()
                    && composer_selection
                        .as_ref()
                        .is_some_and(|(selector, _)| selector.is_none())
                {
                    0
                } else {
                    picker.first_model_row(entries)
                }
            });
        picker.sync_setting_cursors(entries);
        if let Some((_, Some(effort))) = composer_selection
            && let Some(entry) = picker.selected_model(entries)
        {
            let reasoning = crate::provider::ReasoningSelection::parse(&effort).unwrap_or_default();
            picker.reasoning_cursor = AppState::model_picker_reasoning_choices(entry)
                .iter()
                .position(|candidate| *candidate == reasoning)
                .unwrap_or(0);
        }
    } else {
        picker.reasoning_cursor = 0;
    }
}

fn close_modal(app: &mut AppState) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        request_id,
        ..
    })) = app.modal.as_ref()
    {
        app.modal_ui.hidden_questions.insert(*request_id);
    }
    if matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::SideQuestion(_)
        ))
    ) {
        app.side_question_closed();
    }
    use crate::tui::app::ModelPickerTarget;
    let target = app
        .picker_state_mut()
        .map(|picker| std::mem::take(&mut picker.target));
    app.dismiss_modal();
    app.notices.task_list_status = None;
    if let Some(
        ModelPickerTarget::ComposerPrimary(state) | ModelPickerTarget::ComposerBackup(state),
    ) = target
    {
        app.open_modal(
            ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state }),
            ModalReturn::Input,
        );
    }
}

fn question_move(app: &mut AppState, delta: i16) {
    app.modal_ui.typed_at_question = false;
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        cursor,
        reveal_cursor,
        options,
        ..
    })) = &mut app.modal
    {
        let max = options.len().saturating_sub(1);
        if delta.is_negative() {
            *cursor = cursor.saturating_sub(delta.unsigned_abs() as usize);
        } else {
            *cursor = cursor.saturating_add(delta as usize);
        }
        *cursor = (*cursor).min(max);
        *reveal_cursor = true;
    }
}

fn question_toggle(app: &mut AppState) {
    if let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        cursor,
        selected,
        multiple,
        ..
    })) = &mut app.modal
        && *multiple
        && let Some(value) = selected.get_mut(*cursor)
    {
        *value = !*value;
    }
}

fn memory_manager_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager { rows, cursor })) =
        &mut app.modal
        && step_cursor(cursor, delta, rows.len())
    {
        app.modal_ui.modal_scroll = 0;
    }
}

fn settings_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor })) =
        &mut app.modal
    {
        *cursor = move_settings_cursor(rows, *cursor, delta);
    }
}

fn onboarding_move(app: &mut AppState, delta: i16) {
    app.onboarding.typing = false;
    if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::Onboarding { step, cursor })) =
        &mut app.modal
    {
        *cursor = move_index(*cursor, delta, step.choice_count().saturating_sub(1));
    }
}

fn memory_add_wizard(app: &mut AppState, action: MemoryAddWizardAction) {
    use crate::tui::memory_manager::{MemoryWizardField, MemoryWizardStep};
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state })) =
        &mut app.modal
    else {
        return;
    };
    let details = matches!(state.step, MemoryWizardStep::Details);
    match action {
        MemoryAddWizardAction::MoveField(delta) => {
            if details {
                state.move_field(delta);
            }
        }
        MemoryAddWizardAction::InputChar(ch) => {
            state.input_char(ch);
        }
        MemoryAddWizardAction::Backspace => {
            state.backspace();
        }
        MemoryAddWizardAction::CycleValue(delta) => {
            if details {
                match state.field {
                    MemoryWizardField::Tier => state.cycle_tier(delta),
                    MemoryWizardField::Type => state.cycle_type(delta),
                    MemoryWizardField::Enabled | MemoryWizardField::Description => {}
                }
            }
        }
        MemoryAddWizardAction::ToggleValue => {
            if details && matches!(state.field, MemoryWizardField::Enabled) {
                state.toggle_enabled();
            }
        }
        MemoryAddWizardAction::Submit => {
            if !matches!(state.step, MemoryWizardStep::Review) {
                state.submit();
            }
        }
        MemoryAddWizardAction::Back => {
            state.back();
        }
    }
}

fn clamp_manager_cursor(manager: &mut crate::tui::event::ManagerModal) {
    use crate::tui::event::ManagerModal;
    let (cursor, max) = match manager {
        ManagerModal::ProviderManager {
            rows,
            filter,
            cursor,
            ..
        } => {
            let max = crate::tui::provider_manager::provider_manager_filtered(rows, filter)
                .len()
                .saturating_sub(1);
            (cursor, max)
        }
        ManagerModal::McpServers { rows, cursor } => (cursor, rows.len().saturating_sub(1)),
        ManagerModal::MemoryManager { rows, cursor } => (cursor, rows.len().saturating_sub(1)),
        ManagerModal::PermissionsManager {
            rows,
            filter,
            cursor,
            ..
        } => {
            let max = crate::tui::permissions_manager::permission_manager_filtered(rows, filter)
                .len()
                .saturating_sub(1);
            (cursor, max)
        }
        _ => return,
    };
    *cursor = (*cursor).min(max);
}
