use super::context::*;
use super::detail::*;
use super::episodes::*;
use super::mcp::*;
use super::perf::*;
use super::providers::*;
use super::skill_manager::*;
use super::subtasks::*;
use super::tasks::*;
use super::usage::*;
use super::*;

/// Rows every modal spends on chrome around its body: the two frame rows, the
/// header row, the blank row that separates the header from the body, the
/// footer row and the spacer above it. Content-sized footprints add their
/// measured body rows to this one constant instead of counting frame rows by
/// hand in every match arm.
pub(super) const MODAL_CHROME_ROWS: u16 = 6;

/// Columns the shared frame removes from a modal's width: two borders plus the
/// one-cell horizontal padding on each side. Content wraps at `width - this`.
pub(super) const MODAL_FRAME_COLUMNS: u16 = 4;

/// The five modal footprints. Width and height caps live here, so a new modal
/// picks an existing tier instead of inventing another percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModalFootprint {
    /// Decision dialogs: one question, one answer (confirms, choices).
    Prompt,
    /// Single-select lists (providers, themes, modes, sessions, plans).
    Picker,
    /// Wizards, forms and browsers, which need room for fields and columns.
    Form,
    /// Reading surfaces, managers and tables.
    Wide,
    /// Surfaces that own the whole terminal (Settings, onboarding).
    Full,
}

impl ModalFootprint {
    /// `(width percent, height cap percent)` of the terminal area.
    const fn percents(self) -> (u16, u16) {
        match self {
            Self::Prompt => (74, 70),
            Self::Picker => (74, 80),
            Self::Form => (86, 88),
            Self::Wide => (92, 92),
            Self::Full => (100, 100),
        }
    }

    /// Width floor for the tier: a prompt needs room for a wrapped question, a
    /// wizard for a field label beside its value.
    const fn min_width(self) -> u16 {
        match self {
            Self::Prompt => 60,
            Self::Picker => 48,
            Self::Form => 52,
            Self::Wide => 56,
            Self::Full => MIN_MODAL_WIDTH,
        }
    }

    /// Resolve only the tier's width inside `area`. Content-sized popups need the
    /// width before they can measure, because their rows depend on how the text
    /// wraps inside the frame.
    pub(super) fn width(self, area: Rect) -> u16 {
        let (percent_x, _) = self.percents();
        capped_width(area.width, percent_x, self.min_width())
    }

    /// Resolve the modal rect inside `area`. `content_rows` is the measured
    /// height (chrome plus body rows) for a content-sized popup; `None` lets the
    /// height track the tier's cap, which is what reading surfaces, tables and
    /// forms do by design.
    pub(super) fn area(self, area: Rect, content_rows: Option<u16>) -> Rect {
        if self == Self::Full {
            return area;
        }
        let (percent_x, percent_y) = self.percents();
        // Short terminals need their rows for content and decisions, not backdrop.
        if area.height <= 18 {
            return centered_rect_capped_in(
                area,
                percent_x,
                100,
                content_rows.unwrap_or(area.height),
                self.min_width(),
            );
        }
        // The tier's percentage caps the height either way: a short popup shrinks to
        // the rows it measured, and a long one stops at the cap and scrolls through
        // the shell instead of filling the screen.
        let cap = percentage_rows(area.height, percent_y).min(area.height.saturating_sub(1));
        let rows = content_rows.map_or(cap, |rows| rows.min(cap));
        centered_rect_capped_in(area, percent_x, percent_y, rows, self.min_width())
    }
}

fn percentage_rows(total: u16, percent: u16) -> u16 {
    ((u32::from(total) * u32::from(percent)) / 100) as u16
}

/// The horizontal half of [`centered_rect_capped_in`], shared with
/// [`ModalFootprint::width`] so a measured popup and its drawn rect can never
/// disagree about the inner width it wraps at.
fn capped_width(area_width: u16, percent_x: u16, min_width: u16) -> u16 {
    if area_width <= 82 {
        return area_width.saturating_sub(2).max(area_width.min(min_width));
    }
    percentage_rows(area_width, percent_x)
        .max(min_width.max(MIN_MODAL_WIDTH).min(area_width))
        .min(area_width)
}

/// Total rows a shell modal needs for measured `header_rows`, `body_rows` and
/// `footer_rows`: the two frame rows, the header plus its blank separator, the
/// body, and the footer plus the spacer above it. Mirrors
/// [`split_scrollable_modal_lines`], so a content-sized popup is filled exactly —
/// no leftover blank row, no guessed fudge. [`MODAL_CHROME_ROWS`] is this for a
/// one-row header and footer.
pub(super) fn shell_modal_rows(header_rows: u16, body_rows: u16, footer_rows: u16) -> u16 {
    let header = if header_rows > 0 {
        header_rows.saturating_add(1)
    } else {
        0
    };
    2u16.saturating_add(header)
        .saturating_add(body_rows)
        .saturating_add(footer_rows)
        .saturating_add(1)
}

// What an empty list says. The popup is sized from the same words it shows.
pub(super) const NO_MEMORY: &str = "No memory entries saved. Press a to add one.";
pub(super) const NO_PERMISSION_RULES: &str = "No editable rules. Approve a command with \"always for project\", or deny with \"never\", to add one.";
pub(super) const NO_TASKS: &str =
    "No background tasks. See /work for results or /subagents for delegated work.";
pub(super) const NO_SUBAGENTS: &str =
    "No subagents yet. See /agents for definitions or /work for results.";
pub(super) const NO_PLANS: &str = "No saved plans. Draft one in Plan mode, then run /save.";

/// Height of a list popup that has nothing to list but `message`.
fn empty_modal_rows(
    footprint: ModalFootprint,
    area: Rect,
    header_rows: u16,
    message: &'static str,
    footer_rows: u16,
) -> u16 {
    let width = footprint.width(area).saturating_sub(MODAL_FRAME_COLUMNS);
    let body = wrapped_lines_height(&[Line::from(message)], usize::from(width.max(1)));
    shell_modal_rows(header_rows, saturating_u16(body), footer_rows)
}

/// A reading-size popup that shrinks to its message while the list is empty.
fn wide_unless_empty<T>(area: Rect, rows: &[T], message: &'static str, footer_rows: u16) -> Rect {
    let rows = rows
        .is_empty()
        .then(|| empty_modal_rows(ModalFootprint::Wide, area, 0, message, footer_rows));
    ModalFootprint::Wide.area(area, rows)
}

pub(crate) fn modal_area(area: Rect, kind: &ModalKind) -> Rect {
    if area.height <= 18 && crate::tui::event::PromptFamily::of_modal(kind).is_some() {
        return ModalFootprint::Form.area(area, None);
    }
    match kind {
        ModalKind::Detail(item) => detail_area(item, area),
        ModalKind::Wizard(item) => wizard_area(item, area),
        ModalKind::Picker(item) => picker_area(item, area),
        ModalKind::Confirm(item) => Confirmation::new(item).area(area),
        ModalKind::Manager(item) => manager_area(item, area),
    }
}

fn detail_area_prompt(item: &DetailModal, area: Rect) -> Rect {
    match item {
        DetailModal::QuestionPrompt {
            prompt,
            origin,
            options,
            multiple,
            ..
        } => question_prompt_area(area, prompt, origin.as_deref(), options, *multiple),
        // Authorization forms are a handful of fields: size to them (the endpoint
        // form is the tallest at ~10 body rows) instead of taking 70% of the screen.
        DetailModal::ApiKeyPrompt { .. } => {
            ModalFootprint::Form.area(area, Some(10 + MODAL_CHROME_ROWS))
        }
        _ => {
            // A wrapped worker name and scope can push even a one-line change
            // below the fold. Use the taller form cap only on narrow terminals
            // where the measured prompt width and form width already agree.
            let footprint = match item {
                DetailModal::PermissionPrompt {
                    scope: crate::interaction::ApprovalScope::Files,
                    origin: Some(_),
                    ..
                } if ModalFootprint::Form.width(area) == ModalFootprint::Prompt.width(area) => {
                    ModalFootprint::Form
                }
                _ => ModalFootprint::Prompt,
            };
            footprint.area(
                area,
                confirmation(item).map(|prompt| confirm_prompt_rows(area, &prompt)),
            )
        }
    }
}

fn detail_area(item: &DetailModal, area: Rect) -> Rect {
    match item {
        DetailModal::Inspect(_) => area,
        // The tool reader fills the workspace. A one-column sliver of
        // transcript on either side used to look like a second frame.
        DetailModal::ToolDetail { .. } => area.inner(Margin {
            horizontal: 0,
            vertical: u16::from(area.height >= 16),
        }),
        DetailModal::BlockDetail { .. }
        | DetailModal::PlanFindingDetail { .. }
        | DetailModal::DiffPreview { .. }
        | DetailModal::Context(_)
        | DetailModal::Episodes { .. } => ModalFootprint::Wide.area(area, None),
        DetailModal::PlainText { lines, .. } => {
            let width = ModalFootprint::Wide
                .width(area)
                .saturating_sub(MODAL_FRAME_COLUMNS);
            let body = wrapped_lines_height(
                &super::perf::plain_text_lines(lines),
                usize::from(width.max(1)),
            );
            ModalFootprint::Wide.area(area, Some(shell_modal_rows(0, saturating_u16(body), 1)))
        }
        DetailModal::PerfReport { .. } => ModalFootprint::Wide.area(area, None),
        DetailModal::SavedSearch(_) => ModalFootprint::Prompt.area(area, Some(6)),
        DetailModal::WhatsNew { releases } => whats_new_area(area, releases),
        DetailModal::CommandHelp => ModalFootprint::Wide.area(area, None),
        DetailModal::BusyCommand { input, rows, .. } => {
            let rows_height = busy_command_rows(area, input, rows);
            ModalFootprint::Prompt.area(area, Some(rows_height))
        }
        DetailModal::Refresh { .. } => ModalFootprint::Wide.area(area, None),
        DetailModal::UsageDashboard { .. } => ModalFootprint::Wide.area(area, None),
        // The help sheet is a reading surface: two columns of key/command
        // descriptions, so it gets the reading footprint rather than a dialog.
        DetailModal::Help => ModalFootprint::Wide.area(area, None),
        DetailModal::QuestionPrompt { .. }
        | DetailModal::PermissionPrompt { .. }
        | DetailModal::SandboxEscalationPrompt { .. }
        | DetailModal::WebDomainPrompt { .. }
        | DetailModal::ExtensionToolPrompt { .. }
        | DetailModal::HookTrustPrompt { .. }
        | DetailModal::ApiKeyPrompt { .. } => detail_area_prompt(item, area),
    }
}

fn wizard_area(item: &WizardModal, area: Rect) -> Rect {
    match item {
        // First-run setup owns the whole screen: nothing behind it matters
        // yet, and the growing bonsai deserves the canvas.
        WizardModal::Onboarding { .. } => ModalFootprint::Full.area(area, None),
        WizardModal::LocalModelWizard { .. } => ModalFootprint::Form.area(area, None),
        WizardModal::MemoryAddWizard { .. } => ModalFootprint::Wide.area(area, None),
        WizardModal::AgentComposer { .. } => ModalFootprint::Form.area(area, None),
    }
}

fn picker_area(item: &PickerModal, area: Rect) -> Rect {
    match item {
        PickerModal::AuthorizeProviderPicker { providers, .. } => {
            // The legend and key hints each have their own footer row.
            let rows = shell_modal_rows(1, saturating_u16(providers.len().max(1)), 2);
            ModalFootprint::Picker.area(area, Some(rows))
        }
        PickerModal::UnauthorizeProviderPicker { providers, .. } => {
            let rows = (providers.len().max(1) as u16).saturating_add(MODAL_CHROME_ROWS);
            ModalFootprint::Picker.area(area, Some(rows))
        }
        PickerModal::ModelPicker { entries, state } => {
            // Measured from the panes' own row counts, so a short catalog gets a
            // short popup instead of inheriting the tier's 92%.
            let rows = model_picker_rows(area, entries, &state.target);
            ModalFootprint::Wide.area(area, Some(rows))
        }
        PickerModal::History(state) if state.confirming => Confirmation::history(state).area(area),
        PickerModal::History(state) => {
            let frame = ModalFootprint::Form;
            let width = frame.width(area).saturating_sub(MODAL_FRAME_COLUMNS).max(1) as usize;
            let footer = action_height(&history_footer(state, width), width);
            let rows = shell_modal_rows(
                0,
                saturating_u16(state.row_count().max(1)),
                saturating_u16(footer),
            );
            frame.area(area, Some(rows))
        }
        PickerModal::PromptHistory { .. } => ModalFootprint::Form.area(area, Some(16)),
        PickerModal::SessionPicker(_) => ModalFootprint::Form.area(area, None),
        PickerModal::PlanPicker { plans, .. } => {
            let rows = plans
                .is_empty()
                .then(|| empty_modal_rows(ModalFootprint::Form, area, 1, NO_PLANS, 2));
            ModalFootprint::Form.area(area, rows)
        }
        PickerModal::PlanOpenChoice { plan, cursor } => {
            let rows = plan_open_choice_rows(area, plan, *cursor);
            ModalFootprint::Prompt.area(area, Some(rows))
        }
        PickerModal::StartPlanChoice { modes, cursor } => {
            let rows = start_plan_choice_rows(area, modes, *cursor);
            ModalFootprint::Prompt.area(area, Some(rows))
        }
        PickerModal::BudgetWarning { usage, cursor, .. } => {
            let rows = budget_warning_rows(area, *usage, *cursor);
            ModalFootprint::Prompt.area(area, Some(rows))
        }
        PickerModal::ReviewScopePicker { cursor } => {
            let rows = review_scope_rows(area, *cursor);
            ModalFootprint::Prompt.area(area, Some(rows))
        }
        PickerModal::Finish(form) => {
            let width = decision_inner_width(area);
            let (header, body, footer) = super::finish::finish_layout(form, width);
            ModalFootprint::Prompt.area(area, Some(decision_rows(&header, &body, &footer, width)))
        }
        PickerModal::RewindPicker {
            checkpoints,
            cursor,
        } => {
            let width = decision_inner_width(area);
            let (header, body, footer) = rewind_layout(checkpoints, *cursor, width);
            ModalFootprint::Prompt.area(area, Some(decision_rows(&header, &body, &footer, width)))
        }
        #[cfg(unix)]
        PickerModal::ForkPicker {
            checkpoints,
            cursor,
            isolated,
        } => {
            let width = decision_inner_width(area);
            let (header, body, footer) = fork_layout(checkpoints, *cursor, *isolated, width);
            ModalFootprint::Prompt.area(area, Some(decision_rows(&header, &body, &footer, width)))
        }
        PickerModal::ThemePicker { .. } => {
            let rows_height =
                (theme::theme_count().max(1) as u16).saturating_add(MODAL_CHROME_ROWS);
            ModalFootprint::Picker.area(area, Some(rows_height))
        }
        PickerModal::ModePicker { rows, .. } => {
            let rows_height = (rows.len().max(1) as u16).saturating_add(MODAL_CHROME_ROWS);
            ModalFootprint::Picker.area(area, Some(rows_height))
        }
    }
}

fn manager_area(item: &ManagerModal, area: Rect) -> Rect {
    match item {
        ManagerModal::ProviderManager {
            rows,
            filter,
            searching,
            ..
        } => {
            // Measured from the renderer's own bands: an optional search header, one
            // row per provider, and the three-line detail/hint footer. A short catalog
            // must not take the whole 92% the tier allows.
            let header_rows = u16::from(*searching || !filter.is_empty());
            let rows = shell_modal_rows(header_rows, rows.len().max(1) as u16, 3);
            ModalFootprint::Wide.area(area, Some(rows))
        }
        ManagerModal::McpServers { rows, cursor } => {
            ModalFootprint::Wide.area(area, Some(mcp_servers_rows(area, rows, *cursor)))
        }
        ManagerModal::AgentBrowser { rows, .. } => {
            // Two rows each for the description and the key hints.
            let rows = shell_modal_rows(0, saturating_u16(rows.len().max(1)), 4);
            ModalFootprint::Form.area(area, Some(rows))
        }
        ManagerModal::SkillManager { .. } => ModalFootprint::Wide.area(area, None),
        ManagerModal::ProviderDetail { .. } => ModalFootprint::Wide.area(area, None),
        ManagerModal::MemoryManager { rows, .. } => wide_unless_empty(area, rows, NO_MEMORY, 2),
        ManagerModal::PermissionsManager { rows, .. } => {
            wide_unless_empty(area, rows, NO_PERMISSION_RULES, 2)
        }
        ManagerModal::Settings { .. } => ModalFootprint::Full.area(area, None),
        ManagerModal::SandboxStatus { .. } => {
            ModalFootprint::Prompt.area(area, Some(sandbox_status_rows(area)))
        }
        ManagerModal::Doctor { report, cursor } => {
            // Measured from `check_lines`: a check with remediation is more than
            // one row, so counting checks would under-size the popup.
            ModalFootprint::Wide.area(area, Some(doctor_rows(area, report, *cursor)))
        }
        // The status line that follows removing the last task has its own row.
        ManagerModal::TaskList { tasks, .. } => wide_unless_empty(area, tasks, NO_TASKS, 2),
        ManagerModal::SubtaskList { subtasks, .. } => {
            wide_unless_empty(area, subtasks, NO_SUBAGENTS, 1)
        }
        ManagerModal::PeerList { peers, .. } => {
            // Chrome plus one row per peer, capped so a crowded project scrolls
            // internally instead of filling the screen.
            let rows = (peers.len().max(1) as u16).saturating_add(MODAL_CHROME_ROWS);
            ModalFootprint::Form.area(area, Some(rows))
        }
    }
}

/// Rows the model picker needs for its widest pane: the filter row, the pane's
/// content rows (one per provider and per model, plus the model-chain reset
/// slot) with the two border rows every pane draws, and the two footer rows,
/// inside the frame. Capped at the wide tier's percentage so a large catalog
/// still windows its panes instead of growing past the footprint.
fn model_picker_rows(
    area: Rect,
    entries: &[ModelOption],
    target: &crate::tui::app::ModelPickerTarget,
) -> u16 {
    // The same dedupe key the provider pane uses (`model_picker_provider_rows`),
    // counted without cloning the entries on every frame.
    let mut seen = std::collections::HashSet::new();
    let providers = entries
        .iter()
        .filter(|entry| seen.insert(entry.provider_id.as_str()))
        .count();
    let models = entries.len().saturating_add(1);
    // A content row that lands on a pane's border is not a row the list can show.
    let body = models.max(providers).saturating_add(2).max(4) as u16;
    // Keep enough body for the orientation band: a two-model catalog should still
    // explain itself, and the tier cap still bounds the popup.
    let sized = target
        .panes()
        .contains(&crate::tui::app::ModelPickerPane::Size);
    let body = body.max(if sized && area.height >= 30 {
        // Room for reasoning and the context size, one above the other.
        super::model::MODEL_PICKER_SPLIT_ROWS
    } else {
        super::model::MODEL_PICKER_HELP_MIN_BODY_ROWS
    });
    // The footer band measures its own orientation lines, so the popup is sized from
    // the same width the picker draws them at.
    let inner_width = ModalFootprint::Wide
        .width(area)
        .saturating_sub(MODAL_FRAME_COLUMNS);
    let rows = 2u16 // frame
        .saturating_add(1) // filter
        .saturating_add(body)
        .saturating_add(super::model::model_picker_footer_rows(body, inner_width).0);
    let (_, percent_y) = ModalFootprint::Wide.percents();
    rows.min(percentage_rows(area.height, percent_y))
}

/// Resolve live follow and reflow before clamping. Other dialogs only need
/// their content-specific upper bound.
pub(crate) fn modal_scroll_position(app: &AppState, area: Rect) -> Option<u16> {
    let kind = app.modal.as_ref()?;
    if let ModalKind::Detail(DetailModal::ToolDetail { tool_id }) = kind {
        let activity = app.tool_activity(tool_id)?;
        return Some(tool_detail_scroll(modal_area(area, kind), activity, app));
    }
    max_modal_scroll(app, area).map(|limit| app.modal_ui.modal_scroll.min(limit))
}

pub(crate) fn max_modal_scroll(app: &AppState, area: Rect) -> Option<u16> {
    let kind = app.modal.as_ref()?;
    let modal = modal_area(area, kind);
    match kind {
        ModalKind::Detail(item) => max_detail_scroll(item, app, area, modal),
        ModalKind::Manager(item) => max_manager_scroll(item, app, modal),
        ModalKind::Wizard(item) => max_wizard_scroll(item, modal),
        ModalKind::Picker(item) => max_picker_scroll(item, modal),
        ModalKind::Confirm(item) => Some(Confirmation::new(item).scroll_limit(modal)),
    }
}

fn max_detail_scroll_prompt(item: &DetailModal, app: &AppState, modal: Rect) -> Option<u16> {
    match item {
        DetailModal::QuestionPrompt {
            prompt,
            origin,
            options,
            multiple,
            cursor,
            ..
        } => Some(
            question_prompt_metrics(
                modal,
                prompt,
                origin.as_deref(),
                options,
                *multiple,
                *cursor,
            )
            .max_scroll,
        ),
        _ => confirmation(item).map(|prompt| confirm_prompt_max_scroll(modal, app, &prompt)),
    }
}

fn max_detail_scroll(item: &DetailModal, app: &AppState, area: Rect, modal: Rect) -> Option<u16> {
    match item {
        DetailModal::Context(_) => {
            context_modal_metrics(app, area).map(|metrics| metrics.max_scroll)
        }
        DetailModal::Inspect(_) | DetailModal::SavedSearch(_) => None,
        DetailModal::Episodes { rows, cursor } => {
            Some(max_episode_detail_scroll(modal, rows, *cursor))
        }
        DetailModal::PlainText { lines, .. } => Some(plain_text_max_scroll(modal, lines)),
        DetailModal::PerfReport { lines, .. } => Some(perf_report_max_scroll(modal, lines)),
        DetailModal::WhatsNew { releases } => Some(whats_new_max_scroll(modal, releases)),
        DetailModal::CommandHelp => Some(super::help::command_help_max_scroll(app, modal)),
        DetailModal::ToolDetail { tool_id } => app
            .tool_activity(tool_id)
            .map(|activity| max_tool_detail_scroll(modal, activity, app)),
        DetailModal::DiffPreview { tool_id } => app
            .tool_activity(tool_id)
            .and_then(|activity| activity.diff.as_ref())
            .map(|diff| max_diff_preview_scroll(modal, diff)),
        DetailModal::Refresh {
            sources, cursor, ..
        } => Some(max_refresh_detail_scroll(
            modal,
            sources,
            (*cursor).min(sources.len().saturating_sub(1)),
        )),
        DetailModal::UsageDashboard { dashboard, tab } => {
            Some(usage_dashboard_max_scroll(modal, dashboard, *tab))
        }
        DetailModal::BlockDetail { item_index } => {
            Some(max_block_detail_scroll(modal, app, *item_index))
        }
        DetailModal::PlanFindingDetail { index } => Some(max_finding_scroll(modal, app, *index)),
        DetailModal::Help => Some(super::help::shortcut_max_scroll(modal, &app.resources.keys)),
        DetailModal::ApiKeyPrompt { .. } | DetailModal::BusyCommand { .. } => None,
        DetailModal::QuestionPrompt { .. }
        | DetailModal::PermissionPrompt { .. }
        | DetailModal::SandboxEscalationPrompt { .. }
        | DetailModal::WebDomainPrompt { .. }
        | DetailModal::ExtensionToolPrompt { .. }
        | DetailModal::HookTrustPrompt { .. } => max_detail_scroll_prompt(item, app, modal),
    }
}

fn max_manager_scroll(item: &ManagerModal, app: &AppState, modal: Rect) -> Option<u16> {
    match item {
        ManagerModal::TaskList { tasks, cursor } => Some(max_task_detail_scroll(
            modal,
            tasks,
            (*cursor).min(tasks.len().saturating_sub(1)),
        )),
        ManagerModal::SubtaskList {
            subtasks, cursor, ..
        } => Some(max_subtask_detail_scroll(
            app,
            modal,
            subtasks,
            (*cursor).min(subtasks.len().saturating_sub(1)),
        )),
        ManagerModal::SkillManager { rows, cursor } => Some(skill_detail_max_scroll(
            modal,
            rows,
            (*cursor).min(rows.len().saturating_sub(1)),
        )),
        ManagerModal::ProviderDetail { detail } => Some(provider_detail_max_scroll(modal, detail)),
        ManagerModal::MemoryManager { rows, cursor } => Some(memory_detail_max_scroll(
            modal,
            rows,
            (*cursor).min(rows.len().saturating_sub(1)),
        )),
        ManagerModal::McpServers { rows, cursor } => Some(mcp_detail_max_scroll(
            modal,
            rows,
            (*cursor).min(rows.len().saturating_sub(1)),
        )),
        ManagerModal::SandboxStatus { cursor } => Some(
            sandbox_lines(app, *cursor)
                .map(|(header, body, footer)| {
                    scrollable_modal_max_scroll(modal, &header, &footer, &body)
                })
                .unwrap_or(0),
        ),
        ManagerModal::AgentBrowser { .. }
        | ManagerModal::ProviderManager { .. }
        | ManagerModal::PermissionsManager { .. }
        | ManagerModal::Settings { .. }
        | ManagerModal::Doctor { .. }
        | ManagerModal::PeerList { .. } => None,
    }
}

fn max_wizard_scroll(item: &WizardModal, modal: Rect) -> Option<u16> {
    match item {
        WizardModal::MemoryAddWizard { state } => Some(memory_wizard_max_scroll(modal, state)),
        WizardModal::Onboarding { .. } => None,
        WizardModal::LocalModelWizard { state } => {
            Some(super::local_model::local_review_scroll(modal, state))
        }
        WizardModal::AgentComposer { state } => {
            Some(super::agent_composer::agent_review_scroll(modal, state))
        }
    }
}

fn max_picker_scroll(item: &PickerModal, modal: Rect) -> Option<u16> {
    match item {
        PickerModal::PlanOpenChoice { plan, cursor } => {
            let layout = plan_open_choice_layout(plan, *cursor, decision_inner_width(modal));
            Some(decision_max_scroll(modal, layout))
        }
        PickerModal::StartPlanChoice { modes, cursor } => {
            let layout = start_plan_choice_layout(modes, *cursor, decision_inner_width(modal));
            Some(decision_max_scroll(modal, layout))
        }
        PickerModal::BudgetWarning { usage, cursor, .. } => {
            let layout = budget_warning_layout(*usage, *cursor, decision_inner_width(modal));
            Some(decision_max_scroll(modal, layout))
        }
        PickerModal::ReviewScopePicker { cursor } => {
            let layout = review_scope_layout(*cursor, decision_inner_width(modal));
            Some(decision_max_scroll(modal, layout))
        }
        PickerModal::Finish(form) => {
            let layout = super::finish::visible_layout(form, modal);
            Some(decision_max_scroll(modal, layout))
        }
        PickerModal::RewindPicker {
            checkpoints,
            cursor,
        } => {
            let layout = rewind_layout(checkpoints, *cursor, decision_inner_width(modal));
            Some(decision_max_scroll(modal, layout))
        }
        #[cfg(unix)]
        PickerModal::ForkPicker {
            checkpoints,
            cursor,
            isolated,
        } => {
            let width = decision_inner_width(modal);
            let layout = fork_layout(checkpoints, *cursor, *isolated, width);
            Some(decision_max_scroll(modal, layout))
        }
        // The picker windows each pane against its own body height, so its modal
        // body never scrolls; an explicit zero keeps a stale offset from the
        // modal that preceded it out of the mouse hit-test.
        PickerModal::ModelPicker { .. } => Some(0),
        PickerModal::History(state) if state.confirming => {
            Some(Confirmation::history(state).scroll_limit(modal))
        }
        PickerModal::AuthorizeProviderPicker { .. }
        | PickerModal::UnauthorizeProviderPicker { .. }
        | PickerModal::History(_)
        | PickerModal::PromptHistory { .. }
        | PickerModal::SessionPicker(_)
        | PickerModal::PlanPicker { .. }
        | PickerModal::ThemePicker { .. }
        | PickerModal::ModePicker { .. } => None,
    }
}

fn memory_detail_max_scroll(
    area: Rect,
    rows: &[crate::memory::entry::MemoryEntry],
    cursor: usize,
) -> u16 {
    let Some(row) = rows.get(cursor.min(rows.len().saturating_sub(1))) else {
        return 0;
    };
    let (_, detail_area, _) = super::list_detail::list_detail_regions(
        area,
        super::list_detail::ListDetailSplit::Horizontal,
    );
    if detail_area.width == 0 || detail_area.height == 0 {
        return 0;
    }
    detail_max_scroll(
        super::list_detail::detail_pane_inner(detail_area),
        &super::memory::memory_detail_lines(row),
    )
}

fn memory_wizard_max_scroll(
    area: Rect,
    state: &crate::tui::memory_manager::MemoryAddWizardState,
) -> u16 {
    let inner = theme::frame("", true).inner(area);
    let footer = footer_hint_line(super::hints::memory_wizard_hints(state.step));
    let body = wizard_body_regions(inner, &[footer]).0;
    if state.step == crate::tui::memory_manager::MemoryWizardStep::Review {
        return detail_max_scroll(body, &super::memory::wizard_review_lines(state));
    }
    if body.width < 86 {
        return 0;
    }
    let detail_area =
        Layout::horizontal([Constraint::Percentage(46), Constraint::Percentage(54)]).split(body)[1];
    detail_max_scroll(
        super::list_detail::detail_pane_inner(detail_area),
        &super::memory::wizard_preview_lines(state),
    )
}

pub(crate) fn context_modal_metrics(app: &AppState, area: Rect) -> Option<ContextModalMetrics> {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::Context(view))) = app.modal.as_ref()
    else {
        return None;
    };
    let report = &view.report;
    let modal = modal_area(area, app.modal.as_ref()?);
    let body_area = context_body_regions(app, modal).body;
    let body_height = body_area.height.max(1);
    // All metrics are in *visual* (wrapped) rows — the same space the body
    // paragraph scrolls in. The row walkers count logical lines; the shared
    // offsets table converts, so a wrapped preview line can no longer make
    // auto-follow under-scroll and lose the cursor below the fold.
    let body_width = usize::from(body_area.width.max(1));
    let lines = context_modal_lines(app, report, body_width);
    let offsets = visual_line_offsets(&lines, body_width);
    let total_visual = offsets.last().copied().unwrap_or(0);
    let max_scroll = saturating_u16(total_visual.saturating_sub(body_height as usize));
    let visual_at = |logical: usize| offsets.get(logical).copied().unwrap_or(total_visual);
    let span = context_selected_span(app, report, body_width);
    Some(ContextModalMetrics {
        body_height,
        max_scroll,
        selected_line: span.map(|(start, _)| saturating_u16(visual_at(start))),
        selected_block_end: span.map(|(_, end)| saturating_u16(visual_at(end))),
    })
}

pub(crate) fn context_row_index_at(
    app: &AppState,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<usize> {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::Context(view))) = app.modal.as_ref()
    else {
        return None;
    };
    let report = &view.report;
    let modal = modal_area(area, app.modal.as_ref()?);
    let content = context_body_regions(app, modal).body;
    if !content.contains((column, row).into()) {
        return None;
    }

    // The click lands in visual (wrapped) rows; convert to the logical line
    // the row walkers count in. Any segment of a wrapped line maps back to
    // that line's row.
    let target_visual = usize::from(app.modal_ui.modal_scroll)
        .saturating_add(usize::from(row.saturating_sub(content.y)));
    let body_width = usize::from(content.width.max(1));
    let lines = context_modal_lines(app, report, body_width);
    let offsets = visual_line_offsets(&lines, body_width);
    let total_visual = offsets.last().copied().unwrap_or(0);
    if target_visual >= total_visual {
        return None;
    }
    let target_line = match offsets.binary_search(&target_visual) {
        Ok(index) => index.min(lines.len().saturating_sub(1)),
        Err(index) => index.saturating_sub(1),
    };
    if app.context_state().view_mode.is_wire() {
        return context_wire_row_index_at(app, report, target_line);
    }
    if app.context_state().view_mode.is_turns() {
        return context_turns_row_index_at(app, report, target_line);
    }
    let header = context_header_line_count(app, report);
    let line = target_line.checked_sub(header)?;
    if app.context_state().view_mode.is_overview() {
        return context_overview_row_index_at(app, line, body_width);
    }
    context_ledger_row_index_at(app, report, line, body_width)
}

/// A single dim message inside a titled frame — the "no longer available" /
/// "empty" placeholder every detail modal shows when its subject is gone.
pub(super) fn render_modal_notice(f: &mut Frame, area: Rect, title: &str, message: &str) {
    let footer = [footer_hint_line(&[("Esc", "close")])];
    let regions = split_scrollable_modal_lines(area, &[], &footer);
    render_modal_chrome(f, area, title, &regions, &[], &footer);
    f.render_widget(
        Paragraph::new(message)
            .style(theme::dim())
            .wrap(Wrap { trim: false }),
        regions.body,
    );
}

/// One dim line stating what a popup is for. Every modal header starts with one
/// of these, so a popup explains itself without the transcript behind it.
pub(super) fn modal_subtitle(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(text.into(), theme::dim()))
}

/// The actual decision or heading of a popup, in the accent colour the rest of
/// the TUI reserves for "this is the thing you are answering".
pub(super) fn modal_heading(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(
        text.into(),
        theme::label(theme::palette().tool),
    ))
}

/// The filter line every searchable list renders in its header: the live query
/// and a caret while the user is typing. One implementation, so the provider,
/// permission, saved-plan and authorize lists cannot drift apart.
pub(super) fn modal_search_header(area: Rect, query: &str, searching: bool) -> Line<'static> {
    modal_search_line(area, query, searching.then_some(""))
}

pub(super) fn modal_search_line(area: Rect, left: &str, right: Option<&str>) -> Line<'static> {
    use crate::tui::widgets::text::{filter_field, path_suffix};
    let prefix = "Search: ";
    let width = area.width.saturating_sub(MODAL_FRAME_COLUMNS) as usize;
    let room = width.saturating_sub(prefix.len());
    let field = match right {
        Some(right) => filter_field((left, right), room),
        None => path_suffix(left, room),
    };
    Line::from(vec![
        Span::styled(prefix, theme::muted()),
        Span::styled(field, theme::body(theme::palette().text)),
    ])
}

/// The body of an empty list: one dim, actionable sentence instead of a blank
/// pane.
pub(super) fn modal_empty_body(message: impl Into<String>) -> Vec<Line<'static>> {
    vec![Line::from(Span::styled(message.into(), theme::dim()))]
}

pub(crate) struct ScrollableRegions {
    pub header: Rect,
    pub body: Rect,
    pub footer: Rect,
}

/// Split a modal with a pre-sized header and a spacer above the action rows.
pub(crate) fn split_scrollable_modal(
    area: Rect,
    header_line_count: usize,
    footer_line_count: usize,
) -> ScrollableRegions {
    let inner = theme::frame(String::new(), true).inner(area);
    modal_regions(
        inner,
        header_line_count,
        footer_line_count.saturating_add(1),
    )
}

fn modal_regions(
    inner: Rect,
    header_line_count: usize,
    footer_line_count: usize,
) -> ScrollableRegions {
    // Reserve the action rows first. A long header may consume spare space,
    // but must never displace the body or a way out.
    let footer = u16::try_from(footer_line_count)
        .unwrap_or(u16::MAX)
        .min(inner.height.saturating_sub(1));
    let header = u16::try_from(header_line_count)
        .unwrap_or(u16::MAX)
        .min(inner.height.saturating_sub(footer + 1));
    ScrollableRegions {
        header: Rect::new(inner.x, inner.y, inner.width, header),
        body: Rect::new(
            inner.x,
            inner.y + header,
            inner.width,
            inner.height - header - footer,
        ),
        footer: Rect::new(inner.x, inner.bottom() - footer, inner.width, footer),
    }
}

/// Wrapped-row variant used by prompt renderers whose header/footer text can
/// span multiple rows on narrow terminals.
pub(crate) fn split_scrollable_modal_lines(
    area: Rect,
    header_lines: &[Line<'static>],
    footer_lines: &[Line<'static>],
) -> ScrollableRegions {
    let inner = theme::frame(String::new(), true).inner(area);
    let width = inner.width.max(1) as usize;
    let header = wrapped_lines_height(header_lines, width);
    let footer = action_height(footer_lines, width);
    // Spend spare rows on separation only after reserving three for evidence.
    // In a 40×10 approval the two gaps can otherwise hide half a command.
    let spare = usize::from(inner.height).saturating_sub(header + footer + 3);
    let footer_gap = usize::from(footer > 0 && spare > 0);
    let header_gap = usize::from(header > 0 && spare > footer_gap);
    modal_regions(inner, header + header_gap, footer + footer_gap)
}

pub(super) fn wrapped_lines_height(lines: &[Line<'static>], width: usize) -> usize {
    lines
        .iter()
        .map(|line| usize::from(wrapped_line_count(line, width)))
        .sum()
}

/// Max scroll of a detail pane: wrapped rows of `lines` at `inner.width` minus
/// `inner.height`. Callers pass the *same* lines they render, so the clamp
/// tracks the drawn content exactly.
pub(super) fn detail_max_scroll(inner: Rect, lines: &[Line<'static>]) -> u16 {
    let text = scroll_text_area(inner, lines);
    let body_height = text.height.max(1) as usize;
    selectable_rows(lines, text.width.max(1) as usize).saturating_sub(body_height) as u16
}

/// Where a scrollable body's text goes: the whole body, less a one-cell
/// gutter on the right for the scrollbar when the content overflows. Drawing,
/// scroll limits and click mapping all derive from this, so the bar never
/// paints over the last column of text and a click maps to what is drawn.
pub(super) fn scroll_text_area(body_area: Rect, lines: &[Line<'static>]) -> Rect {
    if body_area.width > 1
        && selectable_rows(lines, body_area.width as usize) > body_area.height as usize
    {
        Rect {
            width: body_area.width - 1,
            ..body_area
        }
    } else {
        body_area
    }
}

/// Map the first visible character to its new visual row. Keep the end
/// pinned if the reader had reached it. The two viewports must describe
/// the same logical lines, even when a scrollbar appears or disappears.
pub(super) fn reflow_scroll(
    lines: &[Line<'static>],
    previous: Rect,
    next: Rect,
    scroll: u16,
    max: u16,
) -> u16 {
    if scroll == 0 || max == 0 || previous.is_empty() || next.is_empty() {
        return scroll.min(max);
    }
    let old = scroll_text_area(previous, lines);
    let new = scroll_text_area(next, lines);
    let from = usize::from(old.width);
    let to = usize::from(new.width);
    let end = selectable_rows(lines, from).saturating_sub(usize::from(old.height));
    if usize::from(scroll) >= end {
        return max;
    }
    if from == to {
        return scroll.min(max);
    }
    let bytes = |row: &Line<'_>| row.spans.iter().map(|s| s.content.len()).sum::<usize>();
    let mut remaining = usize::from(scroll);
    let mut target = 0;
    for line in lines {
        let rows = wrap_selectable(line, from);
        if remaining < rows.len() {
            // Soft breaks preserve the original bytes, including spaces.
            // Compare whole wrapped rows so no grapheme can be split.
            let mut offset: usize = rows[..remaining].iter().map(bytes).sum();
            for row in wrap_selectable(line, to) {
                let len = bytes(&row);
                if offset < len || len == 0 {
                    break;
                }
                offset -= len;
                target += 1;
            }
            return target.min(usize::from(max)) as u16;
        }
        remaining -= rows.len();
        target += wrap_selectable(line, to).len();
    }
    max
}

/// Map a logical line and a byte within it to the same soft-wrapped
/// row that the tool reader draws, including the scrollbar gutter.
pub(super) fn match_scroll(
    body: Rect,
    lines: &[Line<'static>],
    line: usize,
    mut byte: usize,
    max: u16,
) -> u16 {
    let width = usize::from(scroll_text_area(body, lines).width.max(1));
    let mut row = selectable_rows(&lines[..line], width);
    if lines[line].width() > width {
        for part in wrap_selectable(&lines[line], width) {
            let len = part.spans.iter().map(|s| s.content.len()).sum::<usize>();
            if byte < len {
                break;
            }
            byte -= len;
            row += 1;
        }
    }
    row.saturating_sub(usize::from(body.height / 2))
        .min(usize::from(max)) as u16
}

/// Number of rows after soft wrapping.
fn selectable_rows(lines: &[Line<'static>], width: usize) -> usize {
    lines
        .iter()
        .map(|line| {
            if line.width() <= width {
                1
            } else {
                wrap_selectable(line, width).len().max(1)
            }
        })
        .sum()
}

/// Draw the frame, wrapped header and pinned footer, leaving the body to the caller.
/// Every modal chrome goes through here, so the title, the header gap and the
/// pinned footer cannot drift per popup.
pub(super) fn render_modal_chrome(
    f: &mut Frame,
    area: Rect,
    title: &str,
    regions: &ScrollableRegions,
    header_lines: &[Line<'static>],
    footer_lines: &[Line<'static>],
) {
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(Vec::new())
            .block(theme::frame(title.to_string(), true))
            .style(theme::panel()),
        area,
    );

    if regions.header.height > 0 && !header_lines.is_empty() {
        let mut lines = header_lines
            .iter()
            .flat_map(|l| wrap_line(l, regions.header.width as usize))
            .collect::<Vec<_>>();
        lines.push(Line::from(""));
        f.render_widget(Paragraph::new(lines).style(theme::panel()), regions.header);
    }

    if regions.footer.height > 0 && !footer_lines.is_empty() {
        // Bottom-align the hints so any spare row separates them from the body.
        render_actions(f, regions.footer, footer_lines);
    }
}

/// Keep each shortcut together with its verb. Fall back to the final actions
/// (typically Escape) if even a compact keyboard legend cannot fit.
pub(super) fn render_actions(f: &mut Frame, area: Rect, lines: &[Line<'static>]) {
    if area.is_empty() {
        return;
    }
    let mut rows = lines
        .iter()
        .flat_map(|l| action_rows(l, area.width as usize))
        .collect::<Vec<_>>();
    let skipped = rows.len().saturating_sub(area.height as usize);
    rows.drain(..skipped);
    let height = rows.len() as u16;
    f.render_widget(
        Paragraph::new(rows).style(theme::panel()),
        Rect {
            y: area.bottom() - height,
            height,
            ..area
        },
    );
}

pub(super) fn action_rows(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if line.width() <= width {
        return vec![line.clone()];
    }
    if line.spans.is_empty()
        || !line.spans.len().is_multiple_of(2)
        || !line
            .spans
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| pair[1].content.starts_with(' '))
    {
        return wrap_line(line, width);
    }
    let mut result = Vec::new();
    let mut current = Line::default();
    for pair in line.spans.as_chunks::<2>().0 {
        let key = pair[0].content.as_ref();
        let label = pair[1].content.trim_end();
        let size = unicode_width::UnicodeWidthStr::width(key)
            + unicode_width::UnicodeWidthStr::width(label);
        if current.width() > 0 && current.width() + size + 2 > width {
            result.push(std::mem::take(&mut current));
        }
        if current.width() > 0 {
            current.push_span("  ");
        }
        current.push_span(Span::styled(key.to_owned(), pair[0].style));
        current.push_span(Span::styled(label.to_owned(), pair[1].style));
        if current.width() > width {
            result.extend(wrap_line(&current, width));
            current = Line::default();
        }
    }
    if current.width() > 0 {
        result.push(current);
    }
    result
}

pub(super) fn action_height(lines: &[Line<'static>], width: usize) -> usize {
    lines
        .iter()
        .map(|l| {
            if l.width() <= width {
                1
            } else {
                action_rows(l, width).len()
            }
        })
        .sum()
}

/// Pre-wrap `body_lines` to `wrap_width` cells, applying selection highlighting
/// first. The one wrapper shared by drawing and by the scroll clamp.
pub(super) fn prewrap_body(
    body_lines: &[Line<'static>],
    selection: Option<(usize, usize)>,
    wrap_width: usize,
) -> Vec<Line<'static>> {
    let highlighted: Vec<Line<'static>>;
    let render_lines = if let Some((start, end)) = selection.filter(|(s, e)| s != e) {
        highlighted = modal_selection_highlight(body_lines, start, end);
        &highlighted
    } else {
        body_lines
    };
    let mut wrapped: Vec<Line<'static>> = Vec::new();
    for line in render_lines {
        if line.width() <= wrap_width {
            wrapped.push(line.clone());
        } else {
            // Retain whitespace at soft breaks and all original graphemes,
            // which `modal_resolve_position` relies on to map a click back to
            // a text offset; selectable bodies are tool output and diffs.
            wrapped.extend(wrap_selectable(line, wrap_width));
        }
    }
    wrapped
}

/// Draw a body the caller already windowed to fit (list pickers): the shared
/// wrapping, but no scrollbar, because the picker owns its window and never
/// scrolls — a bar would advertise movement that cannot happen.
pub(super) fn render_windowed_body(f: &mut Frame, body_area: Rect, body_lines: &[Line<'static>]) {
    let wrapped = prewrap_body(body_lines, None, body_area.width.max(1) as usize);
    f.render_widget(
        Paragraph::new(wrapped)
            .style(theme::panel())
            .wrap(Wrap { trim: false }),
        body_area,
    );
}

/// The chrome every wizard shares: a cleared frame titled with the step, and the
/// inner rect the wizard lays its own bands out in. Onboarding, the agent composer,
/// the local-model wizard and the memory form all open this way, so the frame, its
/// style and the `Clear` behind it have one owner.
pub(super) fn render_wizard_frame(f: &mut Frame, area: Rect, title: &str) -> Rect {
    let panel = theme::frame(title.to_string(), true);
    let inner = panel.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(panel.style(theme::panel()), area);
    inner
}

/// The same frame with the wizard's hint rows pinned to its bottom edge. Returns
/// the body rect between the title band and the footer, so a wizard only lays out
/// its own steps.
pub(super) fn render_wizard_chrome(
    f: &mut Frame,
    area: Rect,
    title: &str,
    footer: &[Line<'static>],
) -> Rect {
    let inner = render_wizard_frame(f, area, title);
    let (body, footer_area) = wizard_body_regions(inner, footer);
    if footer_area.height == 0 {
        return body;
    }
    render_actions(f, footer_area, footer);
    body
}

/// Split a wizard's inner rect into its body and its pinned hint band. Pure, so a
/// wizard that needs the body rect for cursor placement measures the same band the
/// chrome draws — including the rows a wrapped hint adds.
pub(super) fn wizard_body_regions(inner: Rect, footer: &[Line<'static>]) -> (Rect, Rect) {
    if inner.height == 0 || inner.width == 0 {
        return (Rect::default(), Rect::default());
    }
    let rows =
        action_height(footer, inner.width as usize).clamp(1, usize::from(inner.height)) as u16;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(rows)])
        .split(inner);
    (chunks[0], chunks[1])
}

/// Header, scrollable body and pinned footer of a modal.
#[derive(Clone, Copy)]
pub(super) struct ModalLines<'a> {
    pub(super) header: &'a [Line<'static>],
    pub(super) body: &'a [Line<'static>],
    pub(super) footer: &'a [Line<'static>],
}

/// Scroll offset and text selection of a modal body.
#[derive(Clone, Copy)]
pub(super) struct ModalScrollView {
    pub(super) scroll: u16,
    pub(super) selection: Option<(usize, usize)>,
}

/// Render-side caches the mouse handler reads to map screen coordinates back
/// to text: the unwrapped body lines and the body rectangle.
#[derive(Clone, Copy)]
pub(super) struct ModalCaches<'a> {
    pub(super) body: &'a std::cell::RefCell<Vec<Line<'static>>>,
    pub(super) body_rect: &'a std::cell::Cell<Option<Rect>>,
}

/// Draw a wrapped, scroll-clamped body and its scrollbar into `body_area`,
/// returning the scroll actually used. This is the one body renderer: the modal
/// shell and the nested list/detail pane both go through it, so no two
/// scrollbars can disagree about wrapping or clamping.
pub(super) fn render_scroll_body(
    f: &mut Frame,
    body_area: Rect,
    body_lines: &[Line<'static>],
    selection: Option<(usize, usize)>,
    modal_scroll: u16,
) -> u16 {
    // The body viewport accounts for wrap width so we can compute the real
    // line count after wrapping and clamp the scroll.
    let text_area = scroll_text_area(body_area, body_lines);
    let wrap_width = text_area.width.max(1) as usize;
    let body_height = text_area.height.max(1) as usize;
    let wrapped = prewrap_body(body_lines, selection, wrap_width);
    let max_scroll = wrapped.len().saturating_sub(body_height) as u16;
    let scroll = modal_scroll.min(max_scroll);

    // Clear the gutter too: a scrollbar track may leave cells unpainted.
    f.render_widget(Paragraph::new("").style(theme::panel()), body_area);
    // Rows already use the same character boundaries as hit testing.
    let body = Paragraph::new(wrapped)
        .style(theme::panel())
        .scroll((scroll, 0));
    f.render_widget(body, text_area);

    if text_area.width < body_area.width {
        let mut state = ScrollbarState::new(max_scroll as usize + 1)
            .position(scroll as usize)
            .viewport_content_length(body_height);
        let scrollbar = theme::scrollbar(ScrollbarOrientation::VerticalRight);
        f.render_stateful_widget(scrollbar, body_area, &mut state);
    }
    scroll
}

/// Render a modal split into a fixed header, a scrollable body, and a fixed
/// footer (always visible). This is the only modal chrome: list pickers and
/// list/detail modals lay their content out inside it instead of growing a
/// parallel implementation. Long content scrolls; the action hints stay pinned
/// to the bottom so a tall command or a long question cannot push them away.
pub(super) fn render_scrollable_modal(
    f: &mut Frame,
    area: Rect,
    title: &str,
    lines: ModalLines<'_>,
    view: ModalScrollView,
    caches: ModalCaches<'_>,
) {
    let ModalLines {
        header: header_lines,
        body: body_lines,
        footer: footer_lines,
    } = lines;
    let ModalScrollView {
        scroll: modal_scroll,
        selection,
    } = view;
    let ModalCaches {
        body: body_cache,
        body_rect: body_rect_cache,
    } = caches;
    let regions = split_scrollable_modal_lines(area, header_lines, footer_lines);
    render_modal_chrome(f, area, title, &regions, header_lines, footer_lines);

    // Cache the unwrapped body lines and body rect so the mouse handler can
    // resolve screen coordinates to grapheme offsets without re-generating
    // content or recomputing the layout.
    *body_cache.borrow_mut() = body_lines.to_vec();
    body_rect_cache.set(Some(regions.body));

    render_scroll_body(f, regions.body, body_lines, selection, modal_scroll);
}

pub(super) fn scrollable_modal_max_scroll(
    area: Rect,
    header_lines: &[Line<'static>],
    footer_lines: &[Line<'static>],
    body_lines: &[Line<'static>],
) -> u16 {
    let body_area = split_scrollable_modal_lines(area, header_lines, footer_lines).body;
    detail_max_scroll(body_area, body_lines)
}

/// One modal footer hint line from `(key, label)` pairs, in the shared style:
/// key names in body text, labels dimmed, pairs separated by two spaces —
/// `Enter select  Esc close`. Every modal footer should render through this so
/// the hint chrome cannot drift between modals.
pub(super) fn footer_hint_line(pairs: &[(&str, &str)]) -> Line<'static> {
    fit_footer_hint_line(pairs, usize::MAX)
}

pub(super) fn fit_footer_hint_line(pairs: &[(&str, &str)], width: usize) -> Line<'static> {
    crate::tui::widgets::key_hints::line(
        pairs,
        width,
        theme::label(theme::palette().tool),
        theme::dim(),
    )
}

/// The confirm/cancel hint pair every yes/no popup shares, so the wording and the
/// key list cannot drift between them.
pub(super) fn confirm_footer_hint() -> Line<'static> {
    footer_hint_line(hints::YES_NO)
}

/// The shared styled section label for modal reading surfaces. The accent bar
/// keeps section boundaries scannable when a modal stacks several sections
/// (arguments, authorization, changes, result) above dense body text.
pub(super) fn section_header(text: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled("▎ ", theme::body(theme::palette().tool)),
        Span::styled(text.to_string(), theme::label(theme::palette().tool)),
    ])
}

/// Wrap a styled line at exactly `width` cells, mid-word if needed. Only for
/// selectable scroll bodies, whose hit-testing walks the same char-wrapped
/// rows; prose and table cells use [`wrap_line`].
fn wrap_selectable(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthStr;
    // A token that cannot fit even on its own row must be split anyway.
    // Use the available columns beside its line number or diff prefix.
    // Highlighting may split a long token into several styled spans.
    if line
        .to_string()
        .split_whitespace()
        .any(|word| word.width() > width)
    {
        super::super::text::wrap_styled_cells(line, width)
    } else {
        super::super::text::wrap_styled_line(line, width)
    }
}

/// Wrap a styled line to `width` columns, breaking at spaces. A word wider
/// than the whole width is hard-broken; whitespace at a wrap point is dropped,
/// while the line's own leading indentation is kept. Styles survive per span.
pub(super) fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![line.clone()];
    }
    let mut wrapper = WordWrapper::new(width);
    for span in &line.spans {
        for token in split_word_tokens(span.content.as_ref()) {
            wrapper.push(token, span.style);
        }
    }
    let mut out = wrapper.finish();
    for wrapped in &mut out {
        wrapped.style = line.style;
    }
    out
}

/// Whitespace runs and non-whitespace runs, in order.
fn split_word_tokens(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let is_space = first.is_whitespace();
        let end = rest
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace() != is_space)
            .map_or(rest.len(), |(index, _)| index);
        let (token, tail) = rest.split_at(end);
        rest = tail;
        Some(token)
    })
}

/// Greedy word wrapper behind [`wrap_line`].
struct WordWrapper {
    width: usize,
    out: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    used: usize,
    /// Whitespace seen since the last word, emitted only if the next word
    /// lands on the same row.
    pending_space: Vec<(String, Style)>,
    pending_space_width: usize,
    /// Still on the first row before any word: leading indentation is kept.
    at_line_start: bool,
}

impl WordWrapper {
    fn new(width: usize) -> Self {
        Self {
            width,
            out: Vec::new(),
            spans: Vec::new(),
            used: 0,
            pending_space: Vec::new(),
            pending_space_width: 0,
            at_line_start: true,
        }
    }

    fn push(&mut self, token: &str, style: Style) {
        use unicode_width::UnicodeWidthStr;
        if token.chars().next().is_some_and(char::is_whitespace) {
            self.pending_space_width += token.width();
            self.pending_space.push((token.to_string(), style));
            return;
        }
        let word_width = token.width();
        if self.used > 0 && self.used + self.pending_space_width + word_width > self.width {
            self.break_row();
        } else {
            self.flush_space();
        }
        if word_width <= self.width.saturating_sub(self.used) {
            self.append(token, word_width, style);
        } else {
            self.hard_break(token, style);
        }
        self.at_line_start = false;
    }

    /// Emit the pending whitespace on the current row, clipped to the width.
    fn flush_space(&mut self) {
        use unicode_width::UnicodeWidthStr;
        for (space, style) in std::mem::take(&mut self.pending_space) {
            let room = self.width.saturating_sub(self.used);
            let take: String = space.chars().take(room).collect();
            if !take.is_empty() {
                self.used += take.width();
                self.spans.push(Span::styled(take, style));
            }
        }
        self.pending_space_width = 0;
    }

    fn break_row(&mut self) {
        self.out.push(Line::from(std::mem::take(&mut self.spans)));
        self.used = 0;
        self.pending_space.clear();
        self.pending_space_width = 0;
    }

    fn append(&mut self, text: &str, text_width: usize, style: Style) {
        self.used += text_width;
        self.spans.push(Span::styled(text.to_string(), style));
    }

    fn hard_break(&mut self, word: &str, style: Style) {
        use unicode_width::UnicodeWidthChar;
        let mut chunk = String::new();
        let mut chunk_width = 0usize;
        for ch in word.chars() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            if self.used + chunk_width + ch_width > self.width && (self.used + chunk_width) > 0 {
                let text = std::mem::take(&mut chunk);
                if !text.is_empty() {
                    self.append(&text, chunk_width, style);
                }
                chunk_width = 0;
                self.break_row();
            }
            chunk.push(ch);
            chunk_width += ch_width;
        }
        if !chunk.is_empty() {
            self.append(&chunk, chunk_width, style);
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        if self.at_line_start {
            // A whitespace-only line keeps its (clipped) whitespace.
            self.flush_space();
        }
        if !self.spans.is_empty() || self.out.is_empty() {
            self.out.push(Line::from(self.spans));
        }
        self.out
    }
}

pub(crate) fn question_prompt_metrics(
    area: Rect,
    prompt: &str,
    origin: Option<&str>,
    options: &[crate::interaction::QuestionOption],
    multiple: bool,
    cursor: usize,
) -> QuestionPromptMetrics {
    let header_lines = question_prompt_header_lines(prompt, origin, multiple);
    let footer_lines = question_prompt_footer_lines(options, multiple, false);
    let body_area = split_scrollable_modal_lines(area, &header_lines, &footer_lines).body;
    let wrap_width = body_area.width.max(1) as usize;
    let body_height = body_area.height.max(1);

    // Measure the exact lines the render draws. The checkbox glyph is a
    // constant four cells whether checked or not, so an empty `selected` yields
    // identical wrapped-row geometry — no need to thread selection through here.
    let body = question_prompt_body(options, multiple, cursor, &[], body_area.width);
    // Cumulative wrapped-row offset at the start of each logical line, plus the
    // grand total as the last entry.
    let mut wrapped_at = Vec::with_capacity(body.lines.len() + 1);
    let mut total_rows = 0u16;
    for line in &body.lines {
        wrapped_at.push(total_rows);
        total_rows = total_rows.saturating_add(wrapped_line_count(line, wrap_width));
    }
    wrapped_at.push(total_rows);

    let start_logical = body.option_offsets.get(cursor).copied().unwrap_or(0);
    let end_logical = body
        .option_offsets
        .get(cursor + 1)
        .copied()
        .unwrap_or(body.lines.len());
    let selected_start = wrapped_at.get(start_logical).copied().unwrap_or(0);
    let selected_end = wrapped_at
        .get(end_logical)
        .copied()
        .unwrap_or(total_rows)
        .max(selected_start.saturating_add(1));

    QuestionPromptMetrics {
        body_height,
        max_scroll: total_rows.saturating_sub(body_height),
        selected_start,
        selected_end,
    }
}

pub(super) fn wrapped_line_count(line: &Line<'static>, width: usize) -> u16 {
    if line.width() <= width {
        1
    } else {
        wrap_line(line, width).len().max(1) as u16
    }
}

/// Floor so a content-sized modal never collapses to an unreadable sliver: a
/// frame, one body row, one footer row and the footer spacer.
pub(super) const MIN_MODAL_HEIGHT: u16 = 6;
pub(super) const MIN_MODAL_WIDTH: u16 = 36;

/// The one sizing primitive: centre a box of `percent_x` width, with a height
/// that tracks `content_rows` yet never exceeds `percent_y` of the area (the
/// cap). Short dialogs stop getting tall vertical padding while long ones stay
/// capped and scroll internally. Passing the cap as `content_rows` makes the
/// height percentage-driven, which is how the footprint tiers whose height
/// should track the terminal are expressed.
pub(super) fn centered_rect_capped_in(
    area: Rect,
    percent_x: u16,
    percent_y: u16,
    content_rows: u16,
    min_width: u16,
) -> Rect {
    let cap = percentage_rows(area.height, percent_y)
        .min(area.height)
        .max(MIN_MODAL_HEIGHT.min(area.height));
    let height = content_rows.clamp(MIN_MODAL_HEIGHT.min(cap), cap);

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(area.height.saturating_sub(height) / 2),
            Constraint::Length(height),
            Constraint::Min(0),
        ])
        .split(area);

    let width = capped_width(area.width, percent_x, min_width);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(area.width.saturating_sub(width) / 2),
            Constraint::Length(width),
            Constraint::Min(0),
        ])
        .split(vertical[1]);
    horizontal[1]
}

pub(crate) fn question_prompt_area(
    area: Rect,
    prompt: &str,
    origin: Option<&str>,
    options: &[crate::interaction::QuestionOption],
    multiple: bool,
) -> Rect {
    let inner_width = ModalFootprint::Prompt
        .width(area)
        .saturating_sub(MODAL_FRAME_COLUMNS);
    let rows = question_prompt_rows(prompt, origin, options, multiple, inner_width);
    ModalFootprint::Prompt.area(area, Some(rows))
}

// ── Modal text selection helpers ──────────────────────────────────────────

/// Extract the plain text content of a `Vec<Line>`, joining lines with `\n`.
pub(crate) fn modal_body_plain_text(lines: &[Line<'static>]) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for span in &line.spans {
            out.push_str(span.content.as_ref());
        }
    }
    out
}

/// Resolve a screen `(column, row)` to a flat grapheme offset into the plain
/// text of the unwrapped `body_lines`, accounting for the modal frame chrome,
/// scroll offset, and soft-wrapping at `body_width`.
///
/// Returns `None` when the point is outside the body text area.
pub(crate) fn modal_resolve_position(
    column: u16,
    row: u16,
    body_lines: &[Line<'static>],
    scroll: u16,
    body_area: Rect,
) -> Option<usize> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    if body_area.width == 0 || body_area.height == 0 {
        return None;
    }
    if column < body_area.x || row < body_area.y || row >= body_area.bottom() {
        return None;
    }
    let text_area = scroll_text_area(body_area, body_lines);
    if column >= text_area.right() {
        return None;
    }
    let body_area = text_area;
    let wrap_width = body_area.width as usize;
    if wrap_width == 0 {
        return None;
    }
    let click_row_in_viewport = (row - body_area.y) as usize;
    let target_row = click_row_in_viewport + scroll as usize;
    let col_in_body = (column - body_area.x) as usize;

    let mut flat_offset: usize = 0;
    let mut wrapped_row = 0usize;
    for (line_idx, line) in body_lines.iter().enumerate() {
        if line_idx > 0 {
            // The newline between logical lines is a single grapheme in
            // the plain text but does NOT occupy a visual row in ratatui's
            // Paragraph.  Count it in flat_offset only.
            flat_offset += 1;
        }
        // Use the exact same soft breaks as paint, including whitespace.
        // A wide grapheme owns both cells, a soft break owns no offset.
        for visual in wrap_selectable(line, wrap_width) {
            let text = visual.to_string();
            let mut col = 0;
            for g in text.graphemes(true) {
                col += g.width();
                if wrapped_row == target_row && col_in_body < col {
                    return Some(flat_offset);
                }
                flat_offset += 1;
            }
            if wrapped_row == target_row {
                return Some(flat_offset);
            }
            wrapped_row += 1;
        }
    }
    None
}

/// Build a selection-highlighted copy of `body_lines` where graphemes in
/// `[sel_start, sel_end)` are painted with the selection background.
pub(crate) fn modal_selection_highlight(
    body_lines: &[Line<'static>],
    sel_start: usize,
    sel_end: usize,
) -> Vec<Line<'static>> {
    use unicode_segmentation::UnicodeSegmentation;

    let sel_bg = crate::tui::theme::palette().selection_bg;
    let base_style = crate::tui::theme::panel();

    let mut flat_offset: usize = 0;
    let mut result = Vec::with_capacity(body_lines.len());

    for (line_idx, line) in body_lines.iter().enumerate() {
        if line_idx > 0 {
            flat_offset += 1; // '\n' grapheme between lines
        }
        // Collect all graphemes in this line with their span style.
        let mut graphemes: Vec<(String, ratatui::style::Style)> = Vec::new();
        for span in &line.spans {
            let text: &str = span.content.as_ref();
            for g in text.graphemes(true) {
                graphemes.push((g.to_string(), span.style));
            }
        }
        if graphemes.is_empty() {
            result.push(line.clone());
            continue;
        }

        // Build highlighted spans.
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut current_text = String::new();
        let mut current_style: Option<ratatui::style::Style> = None;
        for (gi, (g, base)) in graphemes.iter().enumerate() {
            let g_offset = flat_offset + gi;
            let highlighted = g_offset >= sel_start && g_offset < sel_end;
            // Selection swaps the background only, keeping the span's fg so
            // colored content (diff rows, syntax accents) stays readable.
            let style = if highlighted { base.bg(sel_bg) } else { *base };
            if current_style.as_ref() != Some(&style) {
                if !current_text.is_empty() {
                    spans.push(Span::styled(
                        std::mem::take(&mut current_text),
                        current_style.unwrap_or(base_style),
                    ));
                }
                current_text.push_str(g);
                current_style = Some(style);
            } else {
                current_text.push_str(g);
            }
        }
        if !current_text.is_empty() {
            spans.push(Span::styled(
                current_text,
                current_style.unwrap_or(base_style),
            ));
        }
        result.push(Line::from(spans));
        flat_offset += graphemes.len();
    }
    result
}

/// Extract the substring of `plain_text` between grapheme offsets `[start, end)`.
pub(crate) fn modal_text_range(plain_text: &str, start: usize, end: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    plain_text
        .graphemes(true)
        .skip(start)
        .take(end - start)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped_text(line: Line<'static>, width: usize) -> Vec<String> {
        wrap_line(&line, width)
            .into_iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn wrap_line_breaks_at_spaces_not_mid_word() {
        let rows = wrapped_text(Line::from("open the native terminal pane"), 18);
        assert_eq!(rows, vec!["open the native", "terminal pane"]);
    }

    #[test]
    fn wrap_line_hard_breaks_only_words_wider_than_the_row() {
        let rows = wrapped_text(Line::from("see abcdefghijklmnop end"), 8);
        assert_eq!(rows, vec!["see", "abcdefgh", "ijklmnop", "end"]);
    }

    #[test]
    fn wrap_line_keeps_leading_indent_and_span_styles() {
        let bold = Style::default().add_modifier(ratatui::style::Modifier::BOLD);
        let line = Line::from(vec![
            Span::raw("  key "),
            Span::styled("context lifecycle", bold),
        ]);
        let wrapped = wrap_line(&line, 14);
        let rows: Vec<String> = wrapped
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert_eq!(rows, vec!["  key context", "lifecycle"]);
        assert!(wrapped[1].spans.iter().all(|span| span.style == bold));
    }

    #[test]
    fn reflow_keeps_the_first_visible_grapheme_and_end_of_output() {
        let lines = vec![
            Line::from("a"),
            Line::default(),
            Line::from("界界界界界界界界界界界界"),
            Line::from("four"),
            Line::from("five"),
            Line::from("six"),
            Line::from("end"),
        ];
        // Reserve one column for the scrollbar at all three widths.
        let wide = Rect::new(0, 0, 25, 3);
        let small = Rect::new(0, 0, 9, 3);
        let tiny = Rect::new(0, 0, 5, 3);
        let resize =
            |from, to, top| reflow_scroll(&lines, from, to, top, detail_max_scroll(to, &lines));
        assert_eq!(resize(wide, small, 3), 5); // "four"
        assert_eq!(resize(small, wide, 5), 3);
        assert_eq!(resize(small, tiny, 3), 4); // the fifth wide character
        assert_eq!(resize(tiny, small, 4), 3);
        assert_eq!(resize(wide, small, 4), 6); // pinned to "end"
        assert_eq!(resize(wide, small, 1), 1); // blank row
        assert_eq!(resize(wide, Rect::new(0, 0, 50, 20), 3), 0);
    }

    #[test]
    fn scrollbar_gutter_keeps_the_last_text_column_visible() {
        use ratatui::{Terminal, backend::TestBackend};
        let lines: Vec<Line<'static>> = (0..10)
            .map(|row| Line::from(format!("{row:02}|abcdefghijklmnopq")))
            .collect();
        let area = Rect::new(0, 0, 20, 4);
        let mut terminal = Terminal::new(TestBackend::new(20, 4)).expect("terminal");
        terminal
            .draw(|frame| {
                render_scroll_body(frame, area, &lines, None, 0);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..20).map(|x| buffer[(x, 0)].symbol()).collect();
        // 20 cells less the gutter: 19 cells of text, then the bar.
        assert!(text.starts_with("00|abcdefghijklmnop"), "{text:?}");
        assert_eq!(scroll_text_area(area, &lines).width, 19);
        assert_eq!(buffer[(0, 1)].symbol(), "q");
        assert_eq!(modal_resolve_position(19, 0, &lines, 0, area), None);
        // Clicking the second row lands on the wrapped tail `q`.
        assert_eq!(
            modal_resolve_position(0, 1, &lines, 0, area),
            Some(19),
            "click maps to the drawn wrap"
        );
    }

    #[test]
    fn scrollbar_wrap_and_clicks_use_the_same_graphemes() {
        let lines = vec![Line::from("a界e\u{301}👨‍👩‍👧‍👦bcd")];
        let body = Rect::new(0, 0, 5, 1);
        let text = scroll_text_area(body, &lines);
        assert_eq!(text.width, 4);
        let wrapped = prewrap_body(&lines, None, usize::from(text.width));
        assert_eq!(wrapped[0].to_string(), "a界e\u{301}");
        assert_eq!(wrapped[1].to_string(), "👨‍👩‍👧‍👦bc");
        assert_eq!(detail_max_scroll(body, &lines), 2);
        assert_eq!(modal_resolve_position(2, 0, &lines, 0, body), Some(1));
        assert_eq!(modal_resolve_position(2, 0, &lines, 1, body), Some(4));
        assert_eq!(modal_resolve_position(0, 0, &lines, 2, body), Some(6));
    }

    #[test]
    fn selectable_bodies_keep_character_wrapping_for_hit_tests() {
        let rows: Vec<String> = prewrap_body(&[Line::from("abc defgh")], None, 4)
            .into_iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert_eq!(rows, vec!["abc ", "defg", "h"]);
    }

    #[test]
    fn wrap_line_keeps_empty_and_fitting_lines_whole() {
        assert_eq!(wrapped_text(Line::from(""), 10), vec![""]);
        assert_eq!(wrapped_text(Line::from("a b"), 10), vec!["a b"]);
    }

    #[test]
    fn split_scrollable_modal_tiles_header_body_footer_on_a_tall_modal() {
        let area = Rect::new(0, 0, 40, 20);
        let regions = split_scrollable_modal(area, 2, 1);
        assert_eq!(regions.header.height, 2);
        assert_eq!(regions.footer.height, 2, "1 footer line + a blank spacer");
        assert!(regions.body.height >= 1);
        // The three regions tile the inner rect top to bottom with no gap.
        assert_eq!(regions.header.y + regions.header.height, regions.body.y);
        assert_eq!(regions.body.y + regions.body.height, regions.footer.y);
    }

    #[test]
    fn split_scrollable_modal_drops_header_when_too_short() {
        // Inner height barely fits the footer, so the header collapses and the
        // body keeps everything above the pinned footer.
        let area = Rect::new(0, 0, 40, 5);
        let regions = split_scrollable_modal(area, 2, 1);
        assert_eq!(regions.header.height, 0);
        assert_eq!(regions.footer.height, 2);
        assert!(regions.body.height >= 1);
    }

    #[test]
    fn header_lines_reserve_one_blank_row_above_the_body() {
        let area = Rect::new(0, 0, 40, 20);
        let header = vec![Line::from("Pick a theme")];
        let regions = split_scrollable_modal_lines(area, &header, &[]);
        assert_eq!(regions.header.height, 2, "one header row plus its gap");
        assert_eq!(regions.body.y, regions.header.y + 2);
        // An empty header reserves nothing, so a headerless picker keeps its rows.
        let bare = split_scrollable_modal_lines(area, &[], &[]);
        assert_eq!(bare.header.height, 0);
    }

    #[test]
    fn footprints_widen_with_the_tier() {
        let area = Rect::new(0, 0, 100, 40);
        assert_eq!(ModalFootprint::Prompt.area(area, None).width, 74);
        assert_eq!(ModalFootprint::Picker.area(area, None).width, 74);
        assert_eq!(ModalFootprint::Form.area(area, None).width, 86);
        assert_eq!(ModalFootprint::Wide.area(area, None).width, 92);
        assert_eq!(ModalFootprint::Full.area(area, None), area);
    }

    #[test]
    fn a_long_footer_wraps_instead_of_clipping() {
        // Six hint pairs cannot fit 60 columns on one row: the shell must reserve
        // a second footer row instead of clipping the tail.
        let area = Rect::new(0, 0, 60, 20);
        let footer = vec![footer_hint_line(&[
            ("Up/Down", "move"),
            ("Enter", "select"),
            ("Space", "toggle"),
            ("a", "add"),
            ("d", "delete"),
            ("Esc", "close"),
        ])];
        let regions = split_scrollable_modal_lines(area, &[], &footer);
        assert!(
            regions.footer.height >= 3,
            "two wrapped hint rows plus the spacer, got {}",
            regions.footer.height,
        );
    }

    #[test]
    fn detail_max_scroll_counts_wrapped_rows_not_logical_lines() {
        let inner = Rect::new(0, 0, 10, 3);
        // One 25-cell line wraps to 3 rows at width 10; 3 rows, 3 tall -> 0.
        let short = vec![Line::from("x".repeat(25))];
        assert_eq!(detail_max_scroll(inner, &short), 0);
        // Two such lines wrap to 6 rows; 6 - 3 = 3.
        let long = vec![Line::from("x".repeat(25)), Line::from("y".repeat(25))];
        assert_eq!(detail_max_scroll(inner, &long), 3);
    }

    #[test]
    fn key_hints_prioritize_the_action_and_wrap_only_between_bindings() {
        let line = footer_hint_line(&[
            ("Esc", "close"),
            ("Type", "filter"),
            ("Up/Down", "move"),
            ("Enter", "open"),
        ]);
        assert_eq!(
            line.to_string(),
            "Enter open  Up/Down move  Type filter  Esc close"
        );
        for width in [34, 40, 49] {
            let rows = action_rows(&line, width);
            assert!(rows.iter().all(|row| row.width() <= width));
            for hint in ["Enter open", "Up/Down move", "Type filter", "Esc close"] {
                assert!(
                    rows.iter().any(|row| row.to_string().contains(hint)),
                    "{hint}: {rows:?}"
                );
            }
        }
    }

    #[test]
    fn footer_hint_line_emphasizes_keys_and_dims_labels() {
        let line = footer_hint_line(&[("Enter", "select"), ("Esc", "close")]);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "Enter select  Esc close");
        // Keys and labels alternate: key span, then " label" (with a trailing
        // two-space gap on every pair but the last).
        assert_eq!(line.spans[0].content.as_ref(), "Enter");
        assert_eq!(line.spans[1].content.as_ref(), " select  ");
        assert_eq!(line.spans[2].content.as_ref(), "Esc");
        assert_eq!(line.spans[3].content.as_ref(), " close");
    }

    #[test]
    fn capped_modal_shrinks_to_content_on_a_tall_terminal() {
        // On a tall terminal the old percentage height (36% of 100 = 36 rows)
        // left a short confirm swimming in padding. Content sizing pins it to
        // the content height instead.
        let area = Rect::new(0, 0, 120, 100);
        let modal = centered_rect_capped_in(area, 74, 36, 8, MIN_MODAL_WIDTH);
        assert_eq!(modal.height, 8, "height should track content, not the cap");
        // Still vertically centered.
        assert_eq!(modal.y, (100 - 8) / 2);
    }

    #[test]
    fn capped_modal_never_exceeds_the_percentage_cap() {
        // A picker with many rows must not grow past the cap; it scrolls
        // internally instead.
        let area = Rect::new(0, 0, 120, 40);
        let cap = 40 * 44 / 100; // percent_y = 44
        let modal = centered_rect_capped_in(area, 74, 44, 200, MIN_MODAL_WIDTH);
        assert_eq!(modal.height, cap);
    }

    #[test]
    fn capped_modal_keeps_a_readable_floor_on_a_tiny_terminal() {
        let area = Rect::new(0, 0, 80, 8);
        let modal = centered_rect_capped_in(area, 74, 36, 2, MIN_MODAL_WIDTH);
        assert!(modal.height >= MIN_MODAL_HEIGHT.min(area.height));
    }

    #[test]
    fn mode_modal_fits_all_rows_at_normal_terminal_height() {
        let area = Rect::new(0, 0, 100, 30);
        let rows = (0..7).map(|_| ModeRow::Header("axis")).collect();
        let kind =
            ModalKind::Picker(crate::tui::event::PickerModal::ModePicker { rows, cursor: 0 });

        assert_eq!(modal_area(area, &kind).height, 13);
    }

    #[test]
    fn settings_modal_uses_full_terminal_area() {
        let area = Rect::new(3, 4, 120, 30);
        let kind = ModalKind::Manager(crate::tui::event::ManagerModal::Settings {
            rows: Vec::new(),
            cursor: 0,
        });

        assert_eq!(modal_area(area, &kind), area);
    }

    #[test]
    fn provider_manager_measures_its_rows_instead_of_taking_the_whole_tier() {
        let area = Rect::new(0, 0, 120, 50);
        let kind = ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
            offset: Default::default(),
            rows: Vec::new(),
            filter: String::new(),
            searching: false,
            cursor: 0,
        });

        // No search header, one empty-list row, a three-line footer: frame 2 +
        // header 0 + body 1 + footer 3 + spacer 1. A short catalog no longer takes
        // the wide tier's 46 rows.
        assert_eq!(modal_area(area, &kind), Rect::new(5, 21, 110, 7));
    }

    #[test]
    fn an_empty_list_popup_is_only_as_tall_as_its_message() {
        use crate::tui::event::ManagerModal;
        let area = Rect::new(0, 0, 120, 50);
        let empty = [
            ManagerModal::MemoryManager {
                rows: Vec::new(),
                cursor: 0,
            },
            ManagerModal::TaskList {
                tasks: Vec::new(),
                cursor: 0,
            },
        ];
        for kind in empty.map(ModalKind::Manager) {
            let popup = modal_area(area, &kind);
            assert!(popup.height <= 8, "{popup:?}");
            // The message wraps on a narrow terminal and still fits.
            assert!(modal_area(Rect::new(0, 0, 40, 50), &kind).height > popup.height);
        }
    }

    // ── Modal text selection tests ────────────────────────────────────────

    #[test]
    fn modal_body_plain_text_joins_lines_with_newline() {
        let lines = vec![Line::from("hello"), Line::from("world")];
        assert_eq!(modal_body_plain_text(&lines), "hello\nworld");
    }

    #[test]
    fn modal_body_plain_text_empty_for_no_lines() {
        assert_eq!(modal_body_plain_text(&[]), "");
    }

    #[test]
    fn modal_body_plain_text_concatenates_spans() {
        let line = Line::from(vec![Span::raw("foo"), Span::raw("bar")]);
        assert_eq!(modal_body_plain_text(&[line]), "foobar");
    }

    #[test]
    fn modal_text_range_extracts_grapheme_slice() {
        let text = "hello world";
        assert_eq!(modal_text_range(text, 0, 5), "hello");
        assert_eq!(modal_text_range(text, 6, 11), "world");
        assert_eq!(modal_text_range(text, 0, 0), "");
    }

    #[test]
    fn modal_resolve_position_returns_none_outside_body() {
        let lines = vec![Line::from("hello")];
        let body = Rect::new(10, 10, 20, 5);
        // Above body
        assert_eq!(modal_resolve_position(15, 9, &lines, 0, body), None);
        // Below body
        assert_eq!(modal_resolve_position(15, 15, &lines, 0, body), None);
        // Left of body
        assert_eq!(modal_resolve_position(9, 12, &lines, 0, body), None);
    }

    #[test]
    fn modal_resolve_position_maps_first_line() {
        let lines = vec![Line::from("abcde")];
        let body = Rect::new(0, 0, 20, 5);
        // Click at column 2 of the first row → grapheme offset 2.
        assert_eq!(modal_resolve_position(2, 0, &lines, 0, body), Some(2));
        // Click at column 0 → offset 0.
        assert_eq!(modal_resolve_position(0, 0, &lines, 0, body), Some(0));
    }

    #[test]
    fn modal_resolve_position_maps_second_line_with_newline() {
        let lines = vec![Line::from("abc"), Line::from("de")];
        let body = Rect::new(0, 0, 20, 5);
        // First line has 3 graphemes + 1 newline = offset 4 is 'd'.
        // Click at row 1, col 0 → flat offset 4.
        assert_eq!(modal_resolve_position(0, 1, &lines, 0, body), Some(4));
        // Click at row 1, col 1 → flat offset 5.
        assert_eq!(modal_resolve_position(1, 1, &lines, 0, body), Some(5));
    }

    #[test]
    fn modal_resolve_position_accounts_for_scroll() {
        let lines = vec![Line::from("first"), Line::from("second")];
        let body = Rect::new(0, 0, 20, 1);
        // With scroll=1, viewport row 0 shows the second line.
        // "first" = 5 graphemes + 1 newline = offset 6 is 's'.
        assert_eq!(modal_resolve_position(0, 0, &lines, 1, body), Some(6));
    }

    #[test]
    fn modal_resolve_position_handles_wrapping() {
        // A 10-char line in a width-5 body wraps to 2 rows.
        let lines = vec![Line::from("0123456789")];
        let body = Rect::new(0, 0, 5, 10);
        // Row 0, col 3 → offset 3.
        assert_eq!(modal_resolve_position(3, 0, &lines, 0, body), Some(3));
        // Row 1, col 0 → offset 5 (start of second wrapped row).
        assert_eq!(modal_resolve_position(0, 1, &lines, 0, body), Some(5));
        // Row 1, col 4 → offset 9.
        assert_eq!(modal_resolve_position(4, 1, &lines, 0, body), Some(9));
    }

    #[test]
    fn modal_resolve_position_counts_blank_lines_as_rows() {
        // Regression: a blank line occupies one visual row, so text below it
        // must not resolve one row early.
        let lines = vec![Line::from("ab"), Line::from(""), Line::from("cd")];
        let body = Rect::new(0, 0, 20, 5);
        // Row 1 is the blank line: resolves to its flat offset (the position
        // right after "ab\n" = 3).
        assert_eq!(modal_resolve_position(0, 1, &lines, 0, body), Some(3));
        // Row 2 col 0 is 'c': "ab" (2) + '\n' + "" (0) + '\n' = offset 4.
        assert_eq!(modal_resolve_position(0, 2, &lines, 0, body), Some(4));
        // Row 2 col 1 is 'd' = offset 5.
        assert_eq!(modal_resolve_position(1, 2, &lines, 0, body), Some(5));
    }

    #[test]
    fn modal_selection_highlight_applies_bg_to_selected_range() {
        let lines = vec![Line::from("hello world")];
        let highlighted = modal_selection_highlight(&lines, 0, 5);
        // The highlighted line should have spans; the first 5 graphemes
        // should carry the selection background.
        assert_eq!(highlighted.len(), 1);
        assert!(!highlighted[0].spans.is_empty());
        // The selection bg should be applied to the first span.
        let sel_bg = crate::tui::theme::palette().selection_bg;
        assert_eq!(highlighted[0].spans[0].style.bg, Some(sel_bg));
    }

    #[test]
    fn modal_selection_highlight_noop_when_range_empty() {
        let lines = vec![Line::from("hello")];
        let highlighted = modal_selection_highlight(&lines, 3, 3);
        // Empty range → no highlighting, spans carry base style.
        let sel_bg = crate::tui::theme::palette().selection_bg;
        for span in &highlighted[0].spans {
            assert_ne!(span.style.bg, Some(sel_bg));
        }
    }

    #[test]
    fn modal_selection_range_orders_anchor_and_caret() {
        let sel = crate::tui::app::ModalSelection {
            anchor: 10,
            caret: 5,
        };
        assert_eq!(sel.range(), (5, 10));
        let sel2 = crate::tui::app::ModalSelection {
            anchor: 3,
            caret: 7,
        };
        assert_eq!(sel2.range(), (3, 7));
    }

    #[test]
    fn model_picker_measures_its_rows_instead_of_taking_the_wide_tier() {
        let area = Rect::new(0, 0, 120, 20);
        // 92% of a 20-row terminal is 18 rows; a short catalog must not claim it.
        let entries = (0..4)
            .map(|index| {
                crate::tui::test_utils::model_option("codex", "Codex", &format!("model-{index}"))
            })
            .collect::<Vec<_>>();
        let kind = ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
            entries,
            state: Default::default(),
        });
        let modal = modal_area(area, &kind);
        assert!(
            modal.height < 18,
            "a short catalog gets a short popup, not the wide tier: {modal:?}"
        );
        // The measurement must budget each pane's own border rows, or the pane
        // windows out a model the popup was sized to show.
        let [_, model_capacity, _, _] =
            crate::tui::widgets::modal::model_picker_capacities(modal, &Default::default());
        assert!(
            model_capacity >= 4,
            "all four models fit: capacity {model_capacity}, modal {modal:?}"
        );
    }
}
