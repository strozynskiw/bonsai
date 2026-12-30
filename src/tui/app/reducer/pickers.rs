use crate::tui::event::{
    AgentComposerAction, LocalModelWizardAction, ModalAction, ModelPickerAction,
    PermissionsManagerAction, PickerAction, PlanPickerAction, ProviderManagerAction,
};
use crate::tui::event::{AppAction, ModalKind, PickerModal};

use super::super::{AppState, ModelPickerPane, move_index, step_cursor};

pub(super) fn handle(app: &mut AppState, action: PickerAction) {
    match action {
        PickerAction::ApiKeyInputChar(ch) => api_key_input_char(app, ch),
        PickerAction::ApiKeyInputBackspace => api_key_input_backspace(app),
        PickerAction::ApiKeyInputPaste(text) => api_key_input_paste(app, text),
        PickerAction::ApiKeyInputMoveField(delta) => api_key_input_move_field(app, delta),
        PickerAction::ApiKeyOriginCycle(delta) => {
            if let Some(form) = app.auth_form_mut() {
                form.cycle_origin(delta);
            }
        }
        PickerAction::ApiKeyPersistenceToggle => {
            if let Some(form) = app.auth_form_mut() {
                form.credential_persistence = form.credential_persistence.cycled();
            }
        }
        PickerAction::AuthorizeProviderPickerMove(delta) => {
            authorize_provider_picker_move(app, delta)
        }
        PickerAction::AuthorizeProviderPickerInputChar(ch) => {
            authorize_provider_picker_input_char(app, ch)
        }
        PickerAction::AuthorizeProviderPickerInputBackspace => {
            authorize_provider_picker_input_backspace(app)
        }
        PickerAction::UnauthorizeProviderPickerMove(delta) => {
            unauthorize_provider_picker_move(app, delta)
        }
        PickerAction::UnauthorizeProviderPickerInputChar(ch) => {
            unauthorize_provider_picker_input_char(app, ch)
        }
        PickerAction::UnauthorizeProviderPickerInputBackspace => {
            unauthorize_provider_picker_input_backspace(app)
        }
        PickerAction::ReviewScopePickerMove(delta) => review_scope_picker_move(app, delta),
        PickerAction::LocalModelWizard(action) => local_model_wizard(app, action),

        PickerAction::ModelPicker(action) => model_picker(app, action),

        PickerAction::EditPromptFilter(edit) => {
            if let Some(ModalKind::Picker(PickerModal::PromptHistory { query, cursor })) =
                &mut app.modal
                && query.edit(edit)
            {
                *cursor = 0;
            }
        }
        PickerAction::MovePrompt(delta) => {
            if let Some(ModalKind::Picker(PickerModal::PromptHistory { query, cursor })) =
                &mut app.modal
            {
                step_cursor(
                    cursor,
                    delta,
                    app.composer.prompt_matches(&query.text).count(),
                );
            }
        }
        PickerAction::RecallPrompt => {
            let Some(ModalKind::Picker(PickerModal::PromptHistory { query, cursor })) = &app.modal
            else {
                return;
            };
            let Some((index, _)) = app.composer.prompt_matches(&query.text).nth(*cursor) else {
                return;
            };
            app.dismiss_modal();
            app.composer.recall_history(index);
            app.scroll.composer_follow = true;
            app.recompute_completion();
        }
        PickerAction::History(action) => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::History(state))) =
                &mut app.modal
            {
                use crate::tui::event::HistoryAction::*;
                match action {
                    Move(delta) => {
                        let len = state.row_count();
                        step_cursor(&mut state.cursor, delta, len);
                    }
                    Enter if state.project.is_none() && !state.projects.is_empty() => {
                        state.project = Some(state.cursor);
                        state.cursor = 0;
                    }
                    Back if state.confirming => state.confirming = false,
                    Back if let Some(project) = state.project.take() => state.cursor = project,
                    Delete if !state.projects.is_empty() => state.confirming = true,
                    _ => return,
                }
                state.notice.clear();
                app.modal_ui.modal_scroll = 0;
                app.modal_ui.modal_selection = None;
                app.modal_ui.modal_body_rect.set(None);
            }
        }
        PickerAction::SessionBrowse(action) => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker(picker))) =
                &mut app.modal
            {
                picker.update(action);
            }
        }
        PickerAction::PlanPicker(action) => plan_picker(app, action),

        PickerAction::PlanOpenChoiceMove(delta) => plan_open_choice_move(app, delta),
        PickerAction::StartPlanChoiceMove(delta) => start_plan_choice_move(app, delta),
        PickerAction::BudgetWarningMove(delta) => budget_warning_move(app, delta),
        // The runtime owns the storage and execution effects.
        PickerAction::ApiKeyInputSubmit
        | PickerAction::AuthorizeProviderPickerSubmit
        | PickerAction::UnauthorizeProviderPickerSubmit
        | PickerAction::UnauthorizeConfirmSubmit
        | PickerAction::ReviewScopePickerSubmit
        | PickerAction::SessionToggleArchive
        | PickerAction::SessionPickerSubmit
        | PickerAction::SessionPickerDeleteSelected
        | PickerAction::PlanOpenChoiceSubmit
        | PickerAction::StartPlanChoiceSubmit
        | PickerAction::BudgetWarningSubmit
        | PickerAction::PlanDeleteConfirmSubmit
        | PickerAction::SessionDeleteConfirmSubmit => {}
        PickerAction::SetActiveSavedPlan(plan_id) => {
            app.session.saved_plan_id = plan_id;
        }
        PickerAction::AgentComposer(action) => agent_composer(app, action),

        PickerAction::AgentBrowserMove(delta) => agent_browser_move(app, delta),
        PickerAction::ProviderManager(action) => provider_manager(app, action),

        PickerAction::PermissionsManager(action) => permissions_manager(app, action),

        PickerAction::ProviderDetailBack => provider_detail_back(app),
        PickerAction::SkillManagerMove(delta) => skill_manager_move(app, delta),
    }
}

fn api_key_input_char(app: &mut AppState, ch: char) {
    if let Some(input) = app.active_auth_input_mut() {
        input.push(ch);
    }
}

fn api_key_input_backspace(app: &mut AppState) {
    if let Some(input) = app.active_auth_input_mut() {
        input.pop();
    }
}

fn api_key_input_paste(app: &mut AppState, text: String) {
    let cleaned = text.replace("\r\n", "\n").replace('\r', "\n");
    for line in cleaned.split('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && let Some(input) = app.active_auth_input_mut()
        {
            input.push_str(trimmed);
        }
    }
}

fn api_key_input_move_field(app: &mut AppState, delta: i16) {
    if app.uses_structured_auth_form() {
        let endpoint_form = app.uses_endpoint_auth_form();
        let Some(form) = app.auth_form_mut() else {
            return;
        };
        let has_origins = !form.origins.is_empty();
        form.provider_auth_field =
            form.provider_auth_field
                .moved(delta, endpoint_form, has_origins);
    }
}

fn authorize_provider_picker_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker {
        providers,
        query,
        cursor,
        ..
    })) = &mut app.modal
    {
        let max = crate::tui::pickers::filter_authorize_providers(providers, query)
            .len()
            .saturating_sub(1);
        *cursor = move_index(*cursor, delta, max);
    }
}

fn authorize_provider_picker_input_char(app: &mut AppState, ch: char) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker {
        query,
        cursor,
        ..
    })) = &mut app.modal
    {
        query.push(ch);
        *cursor = 0;
    }
}

fn authorize_provider_picker_input_backspace(app: &mut AppState) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker {
        query,
        cursor,
        ..
    })) = &mut app.modal
    {
        query.pop();
        *cursor = 0;
    }
}

fn unauthorize_provider_picker_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::UnauthorizeProviderPicker {
        providers,
        query,
        cursor,
        ..
    })) = &mut app.modal
    {
        let max = crate::tui::pickers::filter_authorize_providers(providers, query)
            .len()
            .saturating_sub(1);
        *cursor = move_index(*cursor, delta, max);
    }
}

fn unauthorize_provider_picker_input_char(app: &mut AppState, ch: char) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::UnauthorizeProviderPicker {
        query,
        cursor,
        ..
    })) = &mut app.modal
    {
        query.push(ch);
        *cursor = 0;
    }
}

fn unauthorize_provider_picker_input_backspace(app: &mut AppState) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::UnauthorizeProviderPicker {
        query,
        cursor,
        ..
    })) = &mut app.modal
    {
        query.pop();
        *cursor = 0;
    }
}

fn review_scope_picker_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::ReviewScopePicker { cursor })) =
        &mut app.modal
    {
        step_cursor(cursor, delta, crate::agent::ReviewScope::all().len());
    }
}

fn plan_open_choice_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanOpenChoice {
        cursor, ..
    })) = &mut app.modal
    {
        *cursor = move_index(*cursor, delta, 1);
    }
}

fn start_plan_choice_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::StartPlanChoice {
        modes,
        cursor,
    })) = &mut app.modal
    {
        *cursor = move_index(*cursor, delta, modes.len().saturating_sub(1));
    }
}

fn budget_warning_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::BudgetWarning {
        cursor, ..
    })) = &mut app.modal
    {
        *cursor = move_index(*cursor, delta, 1);
    }
}

fn agent_browser_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser {
        rows,
        cursor,
    })) = &mut app.modal
    {
        step_cursor(cursor, delta, rows.len());
    }
}

fn provider_detail_back(app: &mut AppState) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::ProviderDetail { detail })) =
        app.modal.take()
    {
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
                offset: Default::default(),
                rows: detail.return_rows,
                filter: detail.return_filter,
                // Return to the narrowed list with shortcuts live, not mid-type.
                searching: false,
                cursor: detail.return_cursor,
            }),
        )));
    }
}

fn skill_manager_move(app: &mut AppState, delta: i16) {
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager {
        rows,
        cursor,
    })) = &mut app.modal
    {
        step_cursor(cursor, delta, rows.len());
        // Changing selection resets the detail pane to the top.
        app.modal_ui.modal_scroll = 0;
    }
}

fn local_model_wizard(app: &mut AppState, action: LocalModelWizardAction) {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { state })) =
        &mut app.modal
    else {
        return;
    };
    if state.loading {
        return;
    }
    match action {
        LocalModelWizardAction::InputChar(ch) => {
            state.input_char(ch);
        }
        LocalModelWizardAction::MoveTextCursor(delta) => {
            state.move_text_cursor(delta);
        }
        LocalModelWizardAction::Backspace => {
            state.backspace();
        }
        LocalModelWizardAction::Paste(text) => {
            state.paste(&text);
        }
        LocalModelWizardAction::MoveField(delta) => {
            state.move_field(delta);
        }
        LocalModelWizardAction::MoveModel(delta) => {
            state.move_model(delta);
        }
        LocalModelWizardAction::CycleChoice(delta) => {
            state.cycle_setup_choice(delta);
        }
        LocalModelWizardAction::Toggle => match state.step {
            crate::tui::local_model_wizard::LocalModelWizardStep::Setup => {
                state.toggle_setup_choice();
            }
            crate::tui::local_model_wizard::LocalModelWizardStep::SelectModels => {
                state.toggle_selected_model();
            }
            crate::tui::local_model_wizard::LocalModelWizardStep::Metadata => {
                state.toggle_tool_calls();
            }
            crate::tui::local_model_wizard::LocalModelWizardStep::Review => {}
        },
        LocalModelWizardAction::Submit => match state.step {
            crate::tui::local_model_wizard::LocalModelWizardStep::SelectModels => {
                state.submit_selection();
            }
            crate::tui::local_model_wizard::LocalModelWizardStep::Metadata => {
                state.submit_metadata();
            }
            crate::tui::local_model_wizard::LocalModelWizardStep::Setup
            | crate::tui::local_model_wizard::LocalModelWizardStep::Review => {}
        },
        LocalModelWizardAction::Back => {
            state.back();
        }
    }
}

fn model_picker(app: &mut AppState, action: ModelPickerAction) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
        entries,
        state: picker,
    })) = &mut app.modal
    else {
        return;
    };
    match action {
        ModelPickerAction::InputChar(ch) if picker.active_pane == ModelPickerPane::Size => {
            if let Some(entry) = picker.selected_model(entries)
                && ch.is_ascii_alphanumeric()
                && picker.typed_size.len() < 9
            {
                picker.size_cursor = picker.size_choices(entry).len();
                picker.typed_size.push(ch);
            }
        }
        ModelPickerAction::InputBackspace if picker.active_pane == ModelPickerPane::Size => {
            picker.typed_size.pop();
        }
        ModelPickerAction::InputChar(ch) => {
            picker.filter.push(ch);
            reset_filtered_models(picker, entries);
        }
        ModelPickerAction::InputBackspace => {
            picker.filter.pop();
            reset_filtered_models(picker, entries);
        }
        ModelPickerAction::Move(delta) => match picker.active_pane {
            ModelPickerPane::Provider => {
                let max = AppState::model_picker_provider_rows(entries, &picker.filter)
                    .len()
                    .saturating_sub(1);
                picker.provider_cursor = move_index(picker.provider_cursor, delta, max);
                picker.cursor = picker.first_model_row(entries);
                picker.model_offset = 0;
                picker.reasoning_offset = 0;
                picker.sync_setting_cursors(entries);
            }
            ModelPickerPane::Model => {
                let max = picker.model_row_count(entries).saturating_sub(1);
                picker.cursor = move_index(picker.cursor, delta, max);
                picker.sync_setting_cursors(entries);
            }
            ModelPickerPane::Reasoning => {
                if let Some(entry) = picker.selected_model(entries) {
                    let choices = AppState::model_picker_reasoning_choices(entry);
                    let max = choices.len().saturating_sub(1);
                    picker.reasoning_cursor = move_index(picker.reasoning_cursor, delta, max);
                }
            }
            ModelPickerPane::Size => {
                if let Some(entry) = picker.selected_model(entries) {
                    let max = picker.size_choices(entry).len();
                    picker.size_cursor = move_index(picker.size_cursor, delta, max);
                }
            }
        },
        ModelPickerAction::MovePane(delta) => {
            picker.active_pane = picker.active_pane.moved(delta, picker.target.panes());
        }
        ModelPickerAction::AssignShortcut(_key) => {
            // Runtime effect: persist the selected model/reasoning as a shortcut binding.
        }
        ModelPickerAction::Submit => {
            // Runtime effect: `tui::runtime_actions` resolves the filtered
            // selection and switches provider/model.
        }
    }
}

fn plan_picker(app: &mut AppState, action: PlanPickerAction) {
    match action {
        PlanPickerAction::InputChar(ch) => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker {
                query,
                cursor,
                ..
            })) = &mut app.modal
            {
                query.push(ch);
                *cursor = 0;
            }
        }
        PlanPickerAction::InputBackspace => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker {
                query,
                cursor,
                ..
            })) = &mut app.modal
            {
                query.pop();
                *cursor = 0;
            }
        }
        PlanPickerAction::Move(delta) => {
            if let Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker {
                plans,
                query,
                cursor,
            })) = &mut app.modal
            {
                let max = AppState::plan_picker_filtered_plans(plans, query)
                    .len()
                    .saturating_sub(1);
                *cursor = move_index(*cursor, delta, max);
            }
        }
        PlanPickerAction::Submit | PlanPickerAction::DeleteSelected => {
            // Runtime effect: `tui::runtime_actions` owns storage-backed
            // plan picker transitions.
        }
    }
}

fn agent_composer(app: &mut AppState, action: AgentComposerAction) {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        &mut app.modal
    else {
        return;
    };
    if state.generating {
        return;
    }
    match action {
        AgentComposerAction::InputChar(ch) => {
            state.input_char(ch);
        }
        AgentComposerAction::Backspace => {
            state.backspace();
        }
        AgentComposerAction::Paste(text) => {
            state.paste(&text);
        }
        AgentComposerAction::Move(delta) => {
            state.move_selection(delta);
        }
        AgentComposerAction::Toggle(delta) => {
            state.toggle(delta);
        }
        AgentComposerAction::DeleteModel => {
            state.clear_focused_model();
        }
        AgentComposerAction::Back => {
            state.back();
        }
        AgentComposerAction::NextPage => {
            state.next_page();
        }
        AgentComposerAction::Submit => {
            // Runtime handles the terminal `Review` step (writes the file); for the
            // earlier steps it returns `Unhandled`, so advance the state here.
            state.submit();
        }
        AgentComposerAction::Cursor(motion) => {
            state.cursor(motion);
        }
        AgentComposerAction::DeleteForward => {
            state.delete_forward();
        }
        AgentComposerAction::InsertNewline => {
            state.insert_newline();
        }
        AgentComposerAction::ExtendDescription | AgentComposerAction::OpenModelPicker => {}
    }
}

fn provider_manager(app: &mut AppState, action: ProviderManagerAction) {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
        rows,
        filter,
        searching,
        cursor,
        ..
    })) = &mut app.modal
    else {
        return;
    };
    match action {
        ProviderManagerAction::Move(delta) => {
            let max = crate::tui::provider_manager::provider_manager_filtered(rows, filter)
                .len()
                .saturating_sub(1);
            *cursor = move_index(*cursor, delta, max);
        }
        ProviderManagerAction::BeginSearch => {
            *searching = true;
        }
        ProviderManagerAction::SearchChar(ch) => {
            if *searching {
                filter.push(ch);
                *cursor = 0;
            }
        }
        ProviderManagerAction::SearchBackspace => {
            if *searching {
                filter.pop();
                *cursor = 0;
            }
        }
        ProviderManagerAction::SearchExit => {
            *searching = false;
        }
        ProviderManagerAction::ClearFilter => {
            filter.clear();
            *searching = false;
            *cursor = 0;
        }
        ProviderManagerAction::Add
        | ProviderManagerAction::Edit
        | ProviderManagerAction::ShowDetail
        | ProviderManagerAction::Remove => {}
    }
}

fn permissions_manager(app: &mut AppState, action: PermissionsManagerAction) {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::PermissionsManager {
        rows,
        filter,
        searching,
        cursor,
        ..
    })) = &mut app.modal
    else {
        return;
    };
    match action {
        PermissionsManagerAction::Move(delta) => {
            let max = crate::tui::permissions_manager::permission_manager_filtered(rows, filter)
                .len()
                .saturating_sub(1);
            *cursor = move_index(*cursor, delta, max);
        }
        PermissionsManagerAction::BeginSearch => {
            *searching = true;
        }
        PermissionsManagerAction::SearchChar(ch) => {
            if *searching {
                filter.push(ch);
                *cursor = 0;
            }
        }
        PermissionsManagerAction::SearchBackspace => {
            if *searching {
                filter.pop();
                *cursor = 0;
            }
        }
        PermissionsManagerAction::SearchExit => {
            *searching = false;
        }
        PermissionsManagerAction::ClearFilter => {
            filter.clear();
            *searching = false;
            *cursor = 0;
        }
        PermissionsManagerAction::Delete => {}
    }
}

fn reset_filtered_models(
    picker: &mut crate::tui::app::ModelPickerState,
    entries: &[crate::tui::pickers::ModelOption],
) {
    picker.active_pane = ModelPickerPane::Model;
    picker.provider_cursor = 0;
    picker.provider_offset = 0;
    picker.model_offset = 0;
    picker.reasoning_offset = 0;
    picker.cursor = picker.first_model_row(entries);
    picker.sync_setting_cursors(entries);
}
