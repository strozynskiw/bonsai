use crate::tui::event::{ConfirmModal, DetailModal, ManagerModal, PickerModal, WizardModal};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, ScrollbarOrientation, ScrollbarState, Wrap};

use crate::agent::ContextReport;
pub(super) use crate::background::{BackgroundTaskSnapshot, BackgroundTaskStatus};
use crate::commands::inventory::ProviderOption;
use crate::diff::FileDiff;
pub(super) use crate::subagent::{SubagentSnapshot, SubagentStatus};
use crate::tui::app::{
    AppState, CONTEXT_WIRE_RAW_JSON_ID, ContextViewMode, ModelPickerPane, ProviderAuthField,
    ToolActivity, ToolStatus, TranscriptItem,
};
use crate::tui::event::{ModalKind, ModeRow, PlanOpenMode, StartPlanMode, SubtaskListPane};
use crate::tui::pickers::ModelOption;
use crate::tui::theme;
use crate::tui::widgets::transcript;

const TOOL_DETAIL_DIFF_MAX_ROWS: usize = 80;
const DIFF_PREVIEW_MAX_ROWS: usize = 240;
const ARG_PREVIEW_MAX_CHARS: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QuestionPromptMetrics {
    pub body_height: u16,
    pub max_scroll: u16,
    pub selected_start: u16,
    pub selected_end: u16,
}

mod agent_browser;
mod agent_composer;
mod auth;
mod busy;
mod common;
mod confirm;
use confirm::Confirmation;
mod context;
mod context_overview;
mod context_turns;
mod detail;
mod doctor;
mod episodes;
mod finish;
mod help;
pub(crate) use help::shortcuts_text;
mod hints;
mod list_detail;
mod local_model;
mod mcp;
mod memory;
mod mode;
mod model;
mod onboarding;
pub(crate) use onboarding::safety_choices_fit;
mod peers;
mod perf;
mod permissions;
mod picker_common;
mod prompt;
mod providers;
mod refresh;
mod rows;
mod sandbox;
mod saved;
mod settings;
mod side_question;
mod skill_manager;
mod subtasks;
mod table;
mod tasks;
mod theme_picker;
mod usage;
mod usage_heatmap;
mod usage_tabs;
mod whats_new;

use agent_browser::*;
use agent_composer::*;
use auth::*;
use busy::*;
pub(crate) use common::*;
use context::*;
use context_turns::*;
pub(crate) use detail::recorded_agent_detail;
use detail::*;
use doctor::*;
use episodes::*;
pub(crate) use help::filtered_help_rows;
use help::*;
use hints::*;
use list_detail::*;
use local_model::*;
use mcp::*;
use memory::*;
use mode::*;
pub(crate) use model::model_picker_capacities;
use model::render_model_picker;
use onboarding::*;
use peers::*;
use perf::*;
use permissions::render_permissions_manager;
pub(super) use picker_common::truncate_ascii;
use prompt::*;
use providers::*;
use refresh::*;
use rows::*;
use sandbox::*;
use saved::*;
use settings::*;
use skill_manager::*;
use subtasks::*;
use table::*;
use tasks::*;
use theme_picker::*;
use usage::*;
use whats_new::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextModalMetrics {
    pub body_height: u16,
    pub max_scroll: u16,
    /// First visual row of the selected row's line (auto-follow anchor).
    pub selected_line: Option<u16>,
    /// One past the last visual row of the selected row's block — its sources,
    /// preview, and child rows — so an expand can reveal what it opened.
    pub selected_block_end: Option<u16>,
}

pub(crate) fn decision_obscured(app: &AppState, area: Rect) -> bool {
    let Some(kind) = &app.modal else {
        return false;
    };
    if matches!(kind, ModalKind::Detail(DetailModal::Inspect(_)))
        || (matches!(kind, ModalKind::Detail(DetailModal::ToolDetail { .. }))
            && app.modal_ui.tool_find.is_some())
    {
        return area.width < 40 || area.height < 10;
    }
    let decision = crate::tui::event::PromptFamily::of_modal(kind).is_some()
        || kind.is_confirmation()
        || matches!(
            kind,
            ModalKind::Detail(DetailModal::QuestionPrompt { .. })
                | ModalKind::Picker(PickerModal::BudgetWarning { .. } | PickerModal::Finish(_))
        )
        || app.modal_ui.confirmation.is_some();
    #[cfg(unix)]
    let decision = decision
        || matches!(
            kind,
            ModalKind::Picker(PickerModal::RewindPicker { .. } | PickerModal::ForkPicker { .. })
        );
    decision && (area.width < 40 || area.height < 10)
}

pub fn render(f: &mut Frame, area: Rect, app: &AppState) {
    let Some(kind) = app.modal.as_ref() else {
        return;
    };

    // Reset the selectable-body cache every frame; the renderers below that
    // support text selection repopulate it. Without this, swapping to a modal
    // that doesn't cache (pickers, context) would leave the previous modal's
    // body behind, and clicks would resolve against invisible text.
    app.modal_ui.modal_body_lines.borrow_mut().clear();
    app.modal_ui.modal_body_rect.set(None);
    app.modal_ui.tool_tab_targets.set(Default::default());

    if decision_obscured(app, area) {
        let escape = if app.modal_ui.confirmation.is_some() {
            "back"
        } else if crate::tui::event::PromptFamily::of_modal(kind).is_some() {
            "deny"
        } else {
            "cancel"
        };
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(format!("Resize to 40 × 10\nEsc {escape}")).style(theme::panel()),
            area,
        );
        return;
    }

    // Reading surfaces (tool detail, diff) get a large window; everything
    // else stays a compact dialog.
    let modal = modal_area(area, kind);
    f.render_widget(Clear, modal);

    match kind {
        ModalKind::Wizard(item) => render_wizard(item, f, modal, app),
        ModalKind::Detail(item) => render_detail(item, f, modal, app),
        ModalKind::Picker(item) => render_picker(item, f, modal, app),
        ModalKind::Confirm(item) => Confirmation::new(item).render(f, modal, app),
        ModalKind::Manager(item) => render_manager(item, f, modal, app),
    }
}

fn render_wizard(item: &WizardModal, f: &mut Frame, modal: Rect, app: &AppState) {
    match item {
        WizardModal::Onboarding { step, cursor } => {
            render_onboarding(f, modal, app, *step, *cursor)
        }
        WizardModal::LocalModelWizard { state } => {
            render_local_model_wizard(f, modal, state, app.modal_ui.modal_scroll)
        }
        WizardModal::MemoryAddWizard { state } => render_memory_wizard(f, modal, app, state),
        WizardModal::AgentComposer { state } => {
            render_agent_composer(f, modal, state, app.modal_ui.modal_scroll)
        }
    }
}

/// Layout, scrolling and rendering must measure the same confirmation text.
fn confirmation(item: &DetailModal) -> Option<ConfirmPrompt> {
    match item {
        DetailModal::PermissionPrompt {
            command,
            origin,
            scope,
            ..
        } => Some(permission_prompt(command, origin.as_deref(), *scope)),
        DetailModal::SandboxEscalationPrompt {
            command,
            origin,
            kind,
            ..
        } => Some(sandbox_escalation_prompt(command, origin.as_deref(), *kind)),
        DetailModal::WebDomainPrompt {
            url,
            host,
            redirected_from,
            origin,
            ..
        } => Some(web_domain_prompt(
            host,
            url,
            redirected_from.as_deref(),
            origin.as_deref(),
        )),
        DetailModal::ExtensionToolPrompt {
            id,
            server,
            capabilities,
            args_preview,
            ..
        } => Some(extension_tool_prompt(
            id,
            server,
            capabilities,
            args_preview,
        )),
        DetailModal::HookTrustPrompt {
            name,
            event,
            action_kind,
            action_preview,
            ..
        } => Some(hook_trust_prompt(name, event, action_kind, action_preview)),
        _ => None,
    }
}

fn render_detail_prompt(item: &DetailModal, f: &mut Frame, modal: Rect, app: &AppState) {
    match item {
        DetailModal::ApiKeyPrompt { provider_id, .. } => {
            render_api_key_prompt(f, modal, app, provider_id)
        }
        DetailModal::QuestionPrompt {
            prompt,
            header,
            origin,
            options,
            multiple,
            cursor,
            selected,
            ..
        } => render_question_prompt(
            f,
            modal,
            QuestionPromptView {
                prompt,
                header: header.as_deref(),
                origin: origin.as_deref(),
                options,
                multiple: *multiple,
                cursor: *cursor,
                selected,
                typed: app.modal_ui.typed_at_question,
                mode: &app.modal_ui.question_mode,
                answer: app.modal_ui.question_answer.1.parts(),
            },
            app.modal_ui.modal_scroll,
        ),
        _ => {
            if let Some(prompt) = confirmation(item) {
                render_confirm_prompt(f, modal, app, &prompt, app.modal_ui.modal_scroll)
            }
        }
    }
}

fn render_detail(item: &DetailModal, f: &mut Frame, modal: Rect, app: &AppState) {
    match item {
        DetailModal::Help => render_help(f, modal, app),
        DetailModal::SavedSearch(query) => render_saved_search(f, modal, query),
        DetailModal::CommandHelp => render_command_help(f, modal, app),
        DetailModal::Context(view) => {
            let report = &view.report;
            render_context(f, modal, app, report)
        }
        DetailModal::Episodes { rows, cursor } => render_episodes(f, modal, app, rows, *cursor),
        DetailModal::PlainText { title, lines } => render_plain_text(f, modal, app, title, lines),
        DetailModal::WhatsNew { releases } => render_whats_new(f, modal, app, releases),
        DetailModal::SideQuestion(text) => side_question::render(f, modal, app, text),
        DetailModal::PerfReport { title, lines } => render_perf_report(f, modal, app, title, lines),
        DetailModal::ToolDetail { tool_id } => render_tool_detail(f, modal, app, tool_id),
        DetailModal::BlockDetail { item_index } => render_block_detail(f, modal, app, *item_index),
        DetailModal::PlanFindingDetail { index } => {
            render_plan_finding_detail(f, modal, app, *index)
        }
        DetailModal::Inspect(state) => crate::tui::inspect::render(f, modal, app, state),
        DetailModal::DiffPreview { tool_id } => render_diff_preview(f, modal, app, tool_id),
        DetailModal::BusyCommand {
            input,
            rows,
            cursor,
        } => render_busy_command(f, modal, input, rows, *cursor),
        DetailModal::Refresh {
            sources, cursor, ..
        } => render_refresh(f, modal, app, sources, *cursor),
        DetailModal::UsageDashboard { dashboard, tab } => {
            render_usage_dashboard(f, modal, app, dashboard, *tab)
        }
        DetailModal::ApiKeyPrompt { .. }
        | DetailModal::PermissionPrompt { .. }
        | DetailModal::SandboxEscalationPrompt { .. }
        | DetailModal::WebDomainPrompt { .. }
        | DetailModal::ExtensionToolPrompt { .. }
        | DetailModal::HookTrustPrompt { .. }
        | DetailModal::QuestionPrompt { .. } => render_detail_prompt(item, f, modal, app),
    }
}

fn render_picker(item: &PickerModal, f: &mut Frame, modal: Rect, app: &AppState) {
    match item {
        PickerModal::AuthorizeProviderPicker {
            offset,
            providers,
            query,
            cursor,
        } => render_authorize_provider_picker(f, modal, offset, providers, query, *cursor),
        PickerModal::UnauthorizeProviderPicker {
            offset,
            providers,
            query,
            cursor,
        } => render_unauthorize_provider_picker(f, modal, offset, providers, query, *cursor),
        PickerModal::ModelPicker { entries, state } => {
            render_model_picker(f, modal, state, entries);
            if app.active_mode() == crate::agent::AgentMode::Planning
                && matches!(state.target, crate::tui::app::ModelPickerTarget::Session)
            {
                f.render_widget(
                    Paragraph::new(" Planning · F6 use Coding model ")
                        .style(theme::label(theme::palette().tool)),
                    Rect::new(
                        modal.x.saturating_add(2),
                        modal.y,
                        modal.width.saturating_sub(4).min(32),
                        modal.height.min(1),
                    ),
                );
            }
        }
        PickerModal::History(state) if state.confirming => {
            Confirmation::history(state).render(f, modal, app)
        }
        PickerModal::History(state) => render_history(f, modal, state),
        PickerModal::PromptHistory { query, cursor } => {
            render_prompt_history(f, modal, app, query, *cursor)
        }
        PickerModal::SessionPicker(picker) => render_session_picker(f, modal, picker),
        PickerModal::PlanPicker {
            plans,
            query,
            cursor,
        } => render_plan_picker(f, modal, plans, query, *cursor),
        PickerModal::PlanOpenChoice { plan, cursor } => {
            render_plan_open_choice(f, modal, app, plan, *cursor)
        }
        PickerModal::StartPlanChoice { modes, cursor } => {
            render_start_plan_choice(f, modal, app, modes, *cursor)
        }
        PickerModal::BudgetWarning { usage, cursor, .. } => {
            render_budget_warning(f, modal, app, *usage, *cursor)
        }
        PickerModal::ReviewScopePicker { cursor } => {
            render_review_scope_picker(f, modal, app, *cursor)
        }
        PickerModal::Finish(form) => finish::render_finish(f, modal, app, form),
        PickerModal::RewindPicker {
            checkpoints,
            cursor,
        } => {
            let layout = rewind_layout(checkpoints, *cursor, decision_inner_width(modal));
            let layout =
                if let Some(crate::tui::event::PendingConfirmation::Rewind { summary, .. }) =
                    &app.modal_ui.confirmation
                {
                    (
                        vec![modal_heading(summary)],
                        layout.1,
                        vec![footer_hint_line(&[
                            ("Y", "confirm rewind"),
                            ("Esc", "back"),
                        ])],
                    )
                } else {
                    layout
                };
            render_decision_popup(f, modal, app, "Rewind", layout);
        }
        PickerModal::ForkPicker {
            checkpoints,
            cursor,
            isolated,
        } => {
            let width = decision_inner_width(modal);
            let layout = fork_layout(checkpoints, *cursor, *isolated, width);
            render_decision_popup(f, modal, app, "Fork", layout);
        }
        PickerModal::ThemePicker {
            cursor,
            original_theme,
        } => render_theme_picker(f, modal, *cursor, original_theme),
        PickerModal::ModePicker { rows, cursor } => render_mode_picker(f, modal, rows, *cursor),
    }
}

fn render_manager(item: &ManagerModal, f: &mut Frame, modal: Rect, app: &AppState) {
    match item {
        ManagerModal::AgentBrowser { rows, cursor } => {
            render_agent_browser(f, modal, rows, *cursor)
        }
        ManagerModal::ProviderManager {
            offset,
            rows,
            filter,
            searching,
            cursor,
        } => render_provider_manager(f, modal, offset, rows, filter, *searching, *cursor),
        ManagerModal::ProviderDetail { detail } => {
            render_provider_detail(f, modal, app, detail, app.modal_ui.modal_scroll)
        }
        ManagerModal::SkillManager { rows, cursor } => {
            render_skill_manager(f, modal, app, rows, *cursor)
        }
        ManagerModal::MemoryManager { rows, cursor } => {
            render_memory_manager(f, modal, app, rows, *cursor)
        }
        ManagerModal::PermissionsManager {
            rows,
            filter,
            searching,
            cursor,
        } => render_permissions_manager(f, modal, rows, filter, *searching, *cursor),
        ManagerModal::Settings { rows, cursor } => {
            render_settings(f, modal, rows, *cursor, app.notices.project_reload_pending)
        }
        ManagerModal::McpServers { rows, cursor } => {
            render_mcp_servers(f, modal, app, rows, *cursor)
        }
        ManagerModal::SandboxStatus { cursor } => render_sandbox_status(f, modal, app, *cursor),
        ManagerModal::Doctor { report, cursor } => render_doctor(f, modal, report, *cursor),
        ManagerModal::TaskList { tasks, cursor } => render_task_list(f, modal, app, tasks, *cursor),
        ManagerModal::PeerList { peers, cursor } => render_peer_list(f, modal, peers, *cursor),
        ManagerModal::SubtaskList {
            subtasks,
            cursor,
            pane,
        } => render_subtask_list(f, modal, app, subtasks, *cursor, *pane),
    }
}

#[cfg(test)]
mod tests;
