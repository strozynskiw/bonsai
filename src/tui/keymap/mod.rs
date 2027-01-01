use crate::tui::event::{
    CoreAction, ExecutionGroupAction, InputAction, ModalAction, ScrollAction, TranscriptAction,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::tui::app::{AppState, VimKey, VimMode};
use crate::tui::event::{
    AppAction, DetailModal, Focus, ManagerModal, ModalKind, PickerModal, TaskState, View,
    WizardModal,
};

pub(crate) mod bindings;
/// Modal/picker key mappers, routed to by `map_key`. Glob-re-exported so the
/// dispatcher and tests call them by bare name exactly as before the split.
mod completion;
mod modal;
use bindings::KeyAction;
use completion::*;
use modal::*;

const COMPLETION_PAGE_SIZE: i16 = 5;

#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "the large variant is Action(AppAction); KeyIntent is a short-lived per-keypress value, so boxing would add a hot-path allocation for no real footprint win"
)]
pub enum KeyIntent {
    Action(AppAction),
    Submit,
    SubmitReplacement(String),
    Steer,
    /// Briefly show the stop shortcut without interrupting the run.
    StopHint,
    /// Stop the running `!` command; the draft stays.
    StopShell,
    EditDraft,
    CancelOrQuit,
    Quit,
    Insert(char),
    Noop,
}

pub fn map_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return KeyIntent::Noop;
    }

    // A Command/Meta/Hyper chord belongs to the OS and the terminal, never to
    // this app: ⌘+Tab switches macOS apps, ⌘+C copies the selection. Terminals
    // using the kitty keyboard protocol do forward them, with the modifier bit
    // set on an otherwise ordinary key — and the arms below match `Tab`,
    // `BackTab` and most keys with `..`, so a forwarded ⌘+Tab was swallowed as
    // `ToggleView` (next persona) instead of reaching the OS. Drop the chord
    // here, once, so no modal or focus arm can claim it.
    if key
        .modifiers
        .intersects(KeyModifiers::SUPER | KeyModifiers::META | KeyModifiers::HYPER)
    {
        return KeyIntent::Noop;
    }

    if app.modal_ui.decision_obscured
        && app.modal.is_some()
        && !matches!(
            key.code,
            KeyCode::Esc | KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
        )
    {
        return KeyIntent::Noop;
    }

    // Approvals (including the project rule review) dispatch before other
    // modals. Page through the body that was actually shown in each case.
    if let Some(modal) = app.modal.as_ref()
        && let Some(body) = app.modal_ui.modal_body_rect.get()
        && (modal.is_confirmation()
            || crate::tui::event::PromptFamily::of_modal(modal).is_some()
            || matches!(modal, ModalKind::Picker(PickerModal::Finish(form)) if form.reviewing_push()))
    {
        // Keep one line of context when paging through a decision.
        let page = i16::try_from(body.height.saturating_sub(1).max(1)).unwrap_or(i16::MAX);
        let delta = match key.code {
            KeyCode::Up => Some(-1),
            KeyCode::Down => Some(1),
            KeyCode::PageUp => Some(-page),
            KeyCode::PageDown => Some(page),
            KeyCode::Home if app.modal_ui.confirmation.is_none() => Some(i16::MIN),
            KeyCode::End if app.modal_ui.confirmation.is_none() => Some(i16::MAX),
            _ => None,
        };
        if let Some(delta) = delta {
            return KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(delta)));
        }
    }

    if app.modal_ui.confirmation.is_some() && app.modal.is_some() {
        use crate::tui::event::EffectAction::AnswerConfirmation;
        if let Some(crate::tui::event::PendingConfirmation::Denial {
            request,
            explanation,
        }) = &app.modal_ui.confirmation
        {
            return map_denial_key(key, *request, &explanation.text);
        }
        return match key.code {
            KeyCode::Char('y' | 'Y')
                if key.kind == KeyEventKind::Press
                    && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                KeyIntent::Action(AppAction::Effect(AnswerConfirmation(true)))
            }
            KeyCode::Esc if key.modifiers.is_empty() && key.kind == KeyEventKind::Press => {
                KeyIntent::Action(AppAction::Effect(AnswerConfirmation(false)))
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                map_generic_modal_key(key, app)
            }
            _ => KeyIntent::Noop,
        };
    }

    // The mode picker applies each change at once, so every key that closes it
    // returns to the screen that opened it.
    let leaves_picker = key.code == KeyCode::Esc
        || matches!(
            &app.modal,
            Some(ModalKind::Picker(PickerModal::ModePicker { .. }))
        ) && matches!(key.code, KeyCode::Enter | KeyCode::Char('q' | 'Q'));
    if leaves_picker && app.modal_ui.picker_parent.is_some() {
        return KeyIntent::Action(AppAction::Effect(
            crate::tui::event::EffectAction::ReturnToPickerParent,
        ));
    }
    if key.code == KeyCode::F(6)
        && key.modifiers.is_empty()
        && key.kind == KeyEventKind::Press
        && app.active_mode() == crate::agent::AgentMode::Planning
        && matches!(app.modal.as_ref(), Some(ModalKind::Picker(PickerModal::ModelPicker { state, .. }))
            if matches!(state.target, crate::tui::app::ModelPickerTarget::Session))
    {
        return KeyIntent::Action(AppAction::Effect(
            crate::tui::event::EffectAction::UseCodingModel,
        ));
    }
    if let Some(ModalKind::Wizard(WizardModal::Onboarding { step, .. })) = &app.modal {
        return map_onboarding_key(key, *step);
    }

    if let Some(modal) = app.modal.as_ref()
        && let Some(family) = crate::tui::event::PromptFamily::of_modal(modal)
    {
        use crate::tui::event::PromptDecision;
        let enter = key.code == KeyCode::Enter && key.modifiers.is_empty();
        let explicit = matches!(key.code, KeyCode::Char('f' | 'F'))
            && (key.modifiers - KeyModifiers::SHIFT).is_empty();
        let suggested = match modal {
            ModalKind::Detail(DetailModal::PermissionPrompt { scope, .. })
                if scope.family().is_some()
                    && (explicit || (enter && scope.recommends_reuse())) =>
            {
                Some(PromptDecision::AllowSimilar)
            }
            ModalKind::Detail(DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::SuggestedHttpsRead,
                ..
            }) if enter => Some(PromptDecision::AllowSession),
            ModalKind::Detail(DetailModal::SandboxEscalationPrompt {
                kind: crate::interaction::SandboxEscalationKind::Family { .. },
                ..
            }) if enter => Some(PromptDecision::AllowSimilar),
            ModalKind::Detail(DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::Group(_),
                ..
            }) if matches!(key.code, KeyCode::Char('o' | 'O'))
                && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                Some(PromptDecision::AskSeparately)
            }
            _ => None,
        };
        if let Some(decision) = suggested
            && key.kind == KeyEventKind::Press
        {
            return KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family,
                decision,
            }));
        }
        if let ModalKind::Detail(crate::tui::event::DetailModal::PermissionPrompt { scope, .. }) =
            modal
            && let KeyCode::Char(key) = key.code
            && ((!scope.session() && "sSmM".contains(key))
                || (!scope.project() && "pPnN".contains(key)))
        {
            return KeyIntent::Noop;
        }
        if let ModalKind::Detail(crate::tui::event::DetailModal::SandboxEscalationPrompt {
            kind,
            ..
        }) = modal
            && !kind.session()
            && matches!(key.code, KeyCode::Char('s' | 'S'))
        {
            return KeyIntent::Noop;
        }
        return map_prompt_decision_key(family, key);
    }

    match app.modal.as_ref() {
        Some(modal) => map_modal_key(modal, key, app),
        // Vim owns physical Ctrl+R in normal/visual mode even if the
        // composer search binding moved or another action now uses Ctrl+R.
        None if key.code == KeyCode::Char('r')
            && key.modifiers == KeyModifiers::CONTROL
            && app.focus == Focus::Input
            && !app.scroll.composer_hidden
            && matches!(
                app.composer.vim_mode(),
                Some(VimMode::Normal | VimMode::Visual)
            ) =>
        {
            KeyIntent::Action(AppAction::Input(InputAction::ComposerRedo))
        }
        None => match app.resources.keys.translate(key, app) {
            Some(key) => map_primary_key(key, app),
            None => KeyIntent::Noop,
        },
    }
}

/// Routes a key to the open modal's mapper. Pickers, confirms and managers are
/// matched exhaustively so a new variant must choose its bindings; detail and
/// wizard modals without dedicated keys use [`map_generic_modal_key`].
fn map_modal_key(modal: &ModalKind, key: KeyEvent, app: &AppState) -> KeyIntent {
    if let ModalKind::Wizard(wizard) = modal
        && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
    {
        let reviewing = match wizard {
            WizardModal::AgentComposer { state } => {
                state.step == crate::tui::agent_composer::AgentComposerStep::Review
            }
            WizardModal::MemoryAddWizard { state } => {
                state.step == crate::tui::memory_manager::MemoryWizardStep::Review
            }
            WizardModal::LocalModelWizard { state } => {
                state.step == crate::tui::local_model_wizard::LocalModelWizardStep::Review
            }
            WizardModal::Onboarding { .. } => false,
        };
        if reviewing {
            let delta = if key.code == KeyCode::PageUp { -6 } else { 6 };
            return KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(delta)));
        }
    }
    match modal {
        ModalKind::Detail(detail) => match detail {
            DetailModal::ToolDetail { .. } => crate::tui::tool_find::key(key, app)
                .unwrap_or_else(|| map_generic_modal_key(key, app)),
            DetailModal::Inspect(state) => state.key(key, app.modal_ui.modal_body_rect.get()),
            DetailModal::SavedSearch(query) => {
                let action = match key.code {
                    KeyCode::Esc => AppAction::Modal(ModalAction::CloseModal),
                    KeyCode::Enter
                        if key.kind == KeyEventKind::Press
                            && key.modifiers.is_empty()
                            && !query.text.trim().is_empty() =>
                    {
                        AppAction::Effect(crate::tui::event::EffectAction::SubmitSavedSearch)
                    }
                    _ => match crate::tui::filter::Edit::from_key(key) {
                        Some(edit) => AppAction::Modal(ModalAction::EditSavedSearch(edit)),
                        None => return KeyIntent::Noop,
                    },
                };
                KeyIntent::Action(action)
            }
            DetailModal::CommandHelp => {
                let action = match key.code {
                    KeyCode::Esc => ModalAction::CloseModal,
                    KeyCode::Char('q' | 'Q')
                        if app.modal_ui.help_filter.text.is_empty()
                            && key.kind == KeyEventKind::Press
                            && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
                    {
                        ModalAction::CloseModal
                    }
                    KeyCode::Up => ModalAction::MoveHelp(-1),
                    KeyCode::Down => ModalAction::MoveHelp(1),
                    KeyCode::PageUp => ModalAction::MoveHelp(-8),
                    KeyCode::PageDown => ModalAction::MoveHelp(8),
                    KeyCode::Home => ModalAction::MoveHelp(i16::MIN),
                    KeyCode::End => ModalAction::MoveHelp(i16::MAX),
                    KeyCode::Enter
                        if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
                    {
                        ModalAction::InsertHelpCommand
                    }
                    _ => match crate::tui::filter::Edit::from_key(key) {
                        Some(edit) => ModalAction::FilterHelp(edit),
                        None => return KeyIntent::Noop,
                    },
                };
                KeyIntent::Action(AppAction::Modal(action))
            }
            DetailModal::QuestionPrompt { .. } => map_question_prompt_key(key, app),
            DetailModal::ApiKeyPrompt { .. } => map_api_key_prompt_key(key, app),
            DetailModal::Refresh { .. } => map_refresh_key(key),
            DetailModal::UsageDashboard { .. } => map_usage_dashboard_key(key),
            DetailModal::Context(_) => map_context_modal_key(key, app),
            DetailModal::Episodes { .. } => map_episodes_key(key),
            DetailModal::BusyCommand { .. } => map_busy_command_key(key),
            DetailModal::PlanFindingDetail { .. } => map_plan_finding_detail_key(key, app),
            _ => map_generic_modal_key(key, app),
        },
        ModalKind::Picker(picker) => match picker {
            PickerModal::UnauthorizeProviderPicker { .. } => {
                map_unauthorize_provider_picker_key(key)
            }
            PickerModal::AuthorizeProviderPicker { .. } => map_authorize_provider_picker_key(key),
            PickerModal::BudgetWarning { .. } => map_budget_warning_key(key),
            PickerModal::ReviewScopePicker { .. } => map_review_scope_picker_key(key),
            PickerModal::Finish(form) => map_finish_key(key, form),
            PickerModal::RewindPicker { .. } => map_rewind_picker_key(key),
            PickerModal::ForkPicker { .. } => map_fork_picker_key(key),
            PickerModal::ModelPicker { state, .. } => map_model_picker_key(key, state),
            PickerModal::History(state) => map_history_key(key, state),
            PickerModal::PromptHistory { .. } => map_prompt_history_key(key),
            PickerModal::SessionPicker(picker) => map_session_picker_key(key, picker.editing()),
            PickerModal::PlanPicker { .. } => map_plan_picker_key(key),
            PickerModal::PlanOpenChoice { .. } => map_plan_open_choice_key(key),
            PickerModal::StartPlanChoice { .. } => map_start_plan_choice_key(key),
            PickerModal::ThemePicker { .. } => map_theme_picker_key(key),
            PickerModal::ModePicker { .. } => map_mode_picker_key(key),
        },
        ModalKind::Confirm(confirm) => map_confirm_key(key, confirm),
        ModalKind::Wizard(wizard) => match wizard {
            WizardModal::LocalModelWizard { .. } => map_local_model_wizard_key(key, app),
            WizardModal::MemoryAddWizard { .. } => map_memory_add_wizard_key(key, app),
            WizardModal::AgentComposer { .. } => map_agent_composer_key(key, app),
            _ => map_generic_modal_key(key, app),
        },
        ModalKind::Manager(manager) if !manager_key_allowed(manager, key) => KeyIntent::Noop,
        ModalKind::Manager(manager) => match manager {
            ManagerModal::AgentBrowser { .. } => map_agent_browser_key(key),
            ManagerModal::ProviderManager { .. } => map_provider_manager_key(key, app),
            ManagerModal::ProviderDetail { .. } => map_provider_detail_key(key),
            ManagerModal::SkillManager { .. } => map_skill_manager_key(key),
            ManagerModal::MemoryManager { .. } => map_memory_manager_key(key),
            ManagerModal::PermissionsManager { .. } => map_permissions_manager_key(key, app),
            ManagerModal::TaskList { .. } => map_task_list_key(key),
            ManagerModal::PeerList { .. } => map_peer_list_key(key),
            ManagerModal::Doctor { .. } => map_doctor_key(key),
            ManagerModal::SubtaskList { .. } => map_subtask_list_key(key, app),
            ManagerModal::McpServers { .. } => map_mcp_servers_key(key),
            ManagerModal::SandboxStatus { .. } => map_sandbox_modal_key(key),
            ManagerModal::Settings { .. } => map_settings_key(key),
        },
    }
}

/// A focus-independent chord, matched before any focus or completion binding.
/// The same table renders the `/keys` reference, so the two cannot drift.
#[derive(Debug)]
pub(crate) struct GlobalChord {
    codes: &'static [KeyCode],
    modifiers: KeyModifiers,
    /// Default key label.
    pub(crate) label: &'static str,
    /// Its entry in `[keys]`. `None` for the one chord that cannot change.
    pub(crate) action: Option<KeyAction>,
    /// Action description shown in `/keys`.
    pub(crate) help: &'static str,
    intent: fn(&AppState) -> KeyIntent,
}

impl GlobalChord {
    fn matches(&self, key: &KeyEvent) -> bool {
        key.modifiers == self.modifiers && self.codes.contains(&key.code)
    }
}

/// IDE-safe bindings come first: F1/Ctrl+Shift+P/Alt+Tab are captured by VS
/// Code, JetBrains, or the OS, so every chord has a plain-terminal alternative
/// that embedded terminals pass through. Commands live in the `/` composer
/// popover; `/keys` shows shortcuts.
pub(crate) const GLOBAL_CHORDS: &[GlobalChord] = &[
    GlobalChord {
        codes: &[KeyCode::Char('c'), KeyCode::Char('C')],
        modifiers: KeyModifiers::CONTROL,
        label: "Ctrl+C",
        action: None,
        help: "stop work, then press twice to exit",
        intent: |_| KeyIntent::CancelOrQuit,
    },
    GlobalChord {
        codes: &[KeyCode::Char('q')],
        modifiers: KeyModifiers::CONTROL,
        label: "Ctrl+Q",
        action: Some(KeyAction::Quit),
        help: "quit",
        intent: |_| KeyIntent::Quit,
    },
    GlobalChord {
        codes: &[KeyCode::Char('i')],
        modifiers: KeyModifiers::ALT,
        label: "Alt+I",
        action: Some(KeyAction::ImplementPlan),
        help: "implement the plan",
        intent: |_| KeyIntent::Action(AppAction::Core(CoreAction::ImplementPlan)),
    },
    GlobalChord {
        codes: &[KeyCode::Char('t'), KeyCode::Char('T')],
        modifiers: KeyModifiers::ALT,
        label: "Alt+T",
        action: Some(KeyAction::Tasks),
        help: "background tasks",
        intent: |_| KeyIntent::Action(AppAction::Modal(ModalAction::OpenTaskList)),
    },
    GlobalChord {
        codes: &[KeyCode::Char('s'), KeyCode::Char('S')],
        modifiers: KeyModifiers::ALT,
        label: "Alt+S",
        action: Some(KeyAction::Subagents),
        help: "subagent tasks",
        intent: |_| KeyIntent::Action(AppAction::Modal(ModalAction::OpenSubtaskList)),
    },
    GlobalChord {
        codes: &[KeyCode::Char('m'), KeyCode::Char('M')],
        modifiers: KeyModifiers::ALT,
        label: "Alt+M",
        action: Some(KeyAction::ApprovalLevel),
        help: "cycle approval level",
        intent: |_| KeyIntent::Action(AppAction::Core(CoreAction::CycleApprovalLevel)),
    },
    // Copy mode: release mouse capture so the terminal does native text
    // selection (and re-enable it). Ctrl (not Alt) so it sends a clean control
    // byte on every terminal — Alt+letter inserts a diacritic on macOS when
    // Option isn't Meta. VS Code's Ctrl+G (go-to-line) is editor-scoped, so it
    // reaches the terminal here. Also on `/select`.
    GlobalChord {
        codes: &[KeyCode::Char('g'), KeyCode::Char('G')],
        modifiers: KeyModifiers::CONTROL,
        label: "Ctrl+G",
        action: Some(KeyAction::CopyMode),
        help: "copy mode: select with the terminal (/select)",
        intent: |_| KeyIntent::Action(AppAction::Core(CoreAction::ToggleMouseCapture)),
    },
    GlobalChord {
        codes: &[KeyCode::Char('t')],
        modifiers: KeyModifiers::CONTROL,
        label: "Ctrl+T",
        action: Some(KeyAction::CycleFocus),
        help: "cycle focus",
        intent: |app| KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(next_focus(app)))),
    },
    // Jump the transcript back to the latest message from anywhere — most
    // importantly while typing in the composer, where plain End/G edit the
    // draft instead. Pairs with the floating jump-to-latest pill.
    GlobalChord {
        codes: &[KeyCode::End],
        modifiers: KeyModifiers::CONTROL,
        label: "Ctrl+End",
        action: Some(KeyAction::LatestMessage),
        help: "jump to the latest message",
        intent: |_| KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollBottom)),
    },
];

/// Primary (non-modal) keymap. Reached only when no modal is open. Layers are
/// tried in priority order: global chords, the open completion popover, Esc
/// clearing a selection or steering a queue, the focused pane, then scrolling.
fn map_primary_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    if let Some(chord) = GLOBAL_CHORDS.iter().find(|chord| chord.matches(&key)) {
        return (chord.intent)(app);
    }
    // A sidebar shortcut can move focus to the composer. Sending or
    // discarding the draft always requires another press.
    if app.focus == Focus::Input
        && matches!(key.code, KeyCode::Enter | KeyCode::Esc)
        && key.kind == KeyEventKind::Repeat
        && key.modifiers.is_empty()
    {
        return KeyIntent::Noop;
    }
    if app.scroll.composer_hidden && app.focus == Focus::Input {
        // Route paging to the transcript without changing a hidden selection,
        // cursor or completion. Global cancel and quit still work above.
        return map_unfocused_key(key, app);
    }
    if key.code == KeyCode::Char('r')
        && key.modifiers == KeyModifiers::CONTROL
        && key.kind == KeyEventKind::Press
        && app.focus == Focus::Input
    {
        return KeyIntent::Action(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            PickerModal::PromptHistory {
                query: Default::default(),
                cursor: 0,
            },
        ))));
    }
    if let Some(intent) = map_vim_key(key, app) {
        return intent;
    }
    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() && app.focus == Focus::Input {
        match key.code {
            KeyCode::F(6) => return KeyIntent::EditDraft,
            KeyCode::F(2) if !app.composer.chips.is_empty() => {
                return KeyIntent::Action(AppAction::Input(InputAction::PreviewPaste));
            }
            KeyCode::F(3) if !app.task_state.is_busy() => {
                return KeyIntent::Action(AppAction::Input(InputAction::RestoreUnsent));
            }
            KeyCode::F(4) if !app.task_state.is_busy() && app.activity.rejected.is_some() => {
                return KeyIntent::Action(AppAction::Input(InputAction::EditRejected));
            }
            KeyCode::F(5) if !app.task_state.is_busy() && app.activity.rejected.is_some() => {
                return KeyIntent::Action(AppAction::Effect(
                    crate::tui::event::EffectAction::ChooseModel,
                ));
            }
            _ => {}
        }
    }
    if let Some(intent) = map_active_completion(key, app) {
        return intent;
    }
    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() {
        use crate::tui::inspect::{Action, Start};
        let start = match key.code {
            KeyCode::F(7) => Some(Start::Find),
            KeyCode::F(9) => Some(Start::Work),
            _ => None,
        };
        if let Some(start) = start {
            return KeyIntent::Action(Action::Open(start).into());
        }
    }
    if key.code == KeyCode::Esc && app.has_copyable_selection() {
        if app.focus == Focus::Transcript {
            if let Some(intent) = map_group_key(key, app) {
                return intent;
            }
            if app.selection.transcript.is_none() && app.selection.transcript_focus.is_some() {
                return KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)));
            }
        }
        return KeyIntent::Action(AppAction::Transcript(TranscriptAction::ClearSelection));
    }
    if key.code == KeyCode::Esc
        && key.kind == KeyEventKind::Press
        && matches!(app.focus, Focus::Input | Focus::Transcript)
        && matches!(app.task_state, TaskState::Shell)
    {
        return KeyIntent::StopShell;
    }
    // In the task sidebar and plan canvas Esc returns to the composer.
    // It must never interrupt a run just because a message is waiting.
    if key.code == KeyCode::Esc
        && key.kind == KeyEventKind::Press
        && matches!(app.focus, Focus::Input | Focus::Transcript)
        && matches!(app.task_state, TaskState::Running)
        && app.last_queued_input().is_some()
    {
        return KeyIntent::Steer;
    }
    if key.code == KeyCode::F(8)
        && key.kind == KeyEventKind::Press
        && key.modifiers.is_empty()
        && !app.task_state.is_busy()
        && !app.scroll.composer_hidden
        && app.modal.is_none()
    {
        return KeyIntent::Action(AppAction::Input(InputAction::DraftNextStep));
    }
    let focused = match app.focus {
        Focus::Input => map_input_key(key, app),
        Focus::Transcript => map_transcript_key(key, app),
        Focus::Todo => map_todo_key(key, app),
        Focus::Plan => map_plan_key(key, app),
        Focus::Modal => None,
    };
    if let Some(intent) = focused {
        return intent;
    }
    match map_unfocused_key(key, app) {
        // Typing while a pane other than the composer has focus would
        // otherwise be silently dropped: the user starts a message after
        // Tab-ing away, presses Enter, and the text is gone. Characters no
        // pane binding claims go to the composer, which takes focus.
        KeyIntent::Noop if !matches!(app.focus, Focus::Input | Focus::Modal) => {
            typed_char(key).map_or(KeyIntent::Noop, KeyIntent::Insert)
        }
        intent => intent,
    }
}

/// Keys Vim editing takes from the composer. Everything else, such as `Enter`,
/// the arrows and the function keys, works as it does without it.
fn map_vim_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let mode = app
        .composer
        .vim_mode()
        .filter(|_| app.focus == Focus::Input)?;
    let command = |key| KeyIntent::Action(AppAction::Input(InputAction::Vim(key)));
    let escape = (key.code == KeyCode::Esc && key.modifiers.is_empty())
        || (key.code == KeyCode::Char('[') && key.modifiers == KeyModifiers::CONTROL);
    if escape {
        // A second Esc, in normal mode, does what Esc does in the composer.
        return (mode != VimMode::Normal || app.composer.vim_command_started())
            .then(|| command(VimKey::Escape));
    }
    if mode == VimMode::Insert {
        return None;
    }
    if key.code == KeyCode::Backspace && key.modifiers.is_empty() {
        return Some(command(VimKey::Char('h')));
    }
    let Some(KeyIntent::Insert(ch)) = map_typing_key(key) else {
        return None;
    };
    let arrow = match ch {
        'j' => Some(KeyCode::Down),
        'k' => Some(KeyCode::Up),
        _ => None,
    };
    // Alone, `j` and `k` also reach the message history like the arrows.
    if let Some(arrow) =
        arrow.filter(|_| mode == VimMode::Normal && !app.composer.vim_command_started())
    {
        return map_cursor_key(KeyEvent::new(arrow, KeyModifiers::NONE), app);
    }
    Some(command(VimKey::Char(ch)))
}

/// The printable character an unmodified or shifted key types, if any.
fn typed_char(key: KeyEvent) -> Option<char> {
    match key {
        KeyEvent {
            code: KeyCode::Char(ch),
            modifiers,
            ..
        } if !ch.is_control() && (modifiers - KeyModifiers::SHIFT).is_empty() => Some(ch),
        _ => None,
    }
}

fn map_active_completion(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    if app.focus != Focus::Input || !completion_open(app) {
        return None;
    }
    map_completion_popover_key(key, app)
}

/// Navigation and acceptance while the composer's completion popover is open.
fn map_completion_popover_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let intent = match key {
        KeyEvent {
            code: KeyCode::Up,
            modifiers: KeyModifiers::NONE,
            ..
        } => KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(-1))),
        KeyEvent {
            code: KeyCode::Down,
            modifiers: KeyModifiers::NONE,
            ..
        } => KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(1))),
        KeyEvent {
            code: KeyCode::PageUp,
            modifiers: KeyModifiers::NONE,
            ..
        } => KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(
            -COMPLETION_PAGE_SIZE,
        ))),
        KeyEvent {
            code: KeyCode::PageDown,
            modifiers: KeyModifiers::NONE,
            ..
        } => KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(
            COMPLETION_PAGE_SIZE,
        ))),
        KeyEvent {
            code: KeyCode::Esc, ..
        } => KeyIntent::Action(AppAction::Input(InputAction::CompletionDismiss)),
        KeyEvent {
            code: KeyCode::Tab, ..
        } => completion_tab(app),
        // Enter accepts the highlighted completion when it would change the
        // input (IDE-style picking); once the input matches, Enter submits.
        KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::NONE,
            ..
        } => completion_enter(app),
        _ => return None,
    };
    Some(intent)
}

fn completion_tab(app: &AppState) -> KeyIntent {
    if app.completion.active
        && let Some(action) = current_completion_action(app.input(), app)
    {
        if current_completion_is_command(app)
            && let AppAction::Input(InputAction::CompleteInputTo(replacement)) = action
        {
            return KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(
                command_tab_replacement(&replacement),
            )));
        }
        return KeyIntent::Action(action);
    }
    if app.input().starts_with('/') {
        return complete_slash_command(app);
    }
    KeyIntent::Noop
}
fn completion_enter(app: &AppState) -> KeyIntent {
    if input_is_model_shortcut_command(app.input()) {
        return KeyIntent::Submit;
    }
    // A fully-typed command name submits as typed, even when the
    // completion highlight drifted onto a description match while
    // refining (easy to hit with /bonsai — the app name appears in
    // many command descriptions). Same "once the input matches,
    // Enter submits" rule the arms below apply.
    if crate::commands::command_description(app.input().trim()).is_some() {
        return KeyIntent::Submit;
    }
    match current_completion_action(app.input(), app) {
        Some(replacement) if current_completion_is_command(app) => {
            if let AppAction::Input(InputAction::CompleteInputTo(replacement)) = replacement {
                KeyIntent::SubmitReplacement(replacement)
            } else {
                KeyIntent::Noop
            }
        }
        Some(AppAction::Input(InputAction::CompleteInputTo(replacement)))
            if replacement != app.input() =>
        {
            KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement)))
        }
        Some(AppAction::Input(InputAction::CompleteInputRange {
            start,
            end,
            replacement,
        })) => {
            if input_range_matches(app.input(), start, end, &replacement) {
                KeyIntent::Submit
            } else {
                KeyIntent::Action(AppAction::Input(InputAction::CompleteInputRange {
                    start,
                    end,
                    replacement,
                }))
            }
        }
        _ => KeyIntent::Submit,
    }
}
/// Tab on a `/…` draft: complete the argument, else the command name.
fn complete_slash_command(app: &AppState) -> KeyIntent {
    if let Some(replacement) = complete_command_arg_from_state(app.input(), app) {
        return KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement)));
    }
    if let Some(replacement) = crate::commands::complete_command(app.input())
        && replacement != app.input()
    {
        return KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement)));
    }
    KeyIntent::Noop
}

/// Composer editing. Arm order matters: modified arrows and word-wise edits
/// precede the plain movement arms, which match any modifier combination.
fn map_input_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    match key {
        // Esc progressively clears: selection first, then the draft.
        KeyEvent {
            code: KeyCode::Esc, ..
        } => {
            return Some(if app.composer.has_selection() {
                KeyIntent::Action(AppAction::Transcript(TranscriptAction::ClearSelection))
            } else if !app.input().is_empty() && app.composer.vim_mode().is_none() {
                KeyIntent::Action(AppAction::Input(InputAction::ClearInput))
            } else if key.modifiers.is_empty() && app.task_state == TaskState::Running {
                KeyIntent::StopHint
            } else {
                KeyIntent::Noop
            });
        }
        KeyEvent {
            code: KeyCode::Tab, ..
        } if app.input().starts_with('/') => return Some(complete_slash_command(app)),
        _ => {}
    }
    map_modified_edit(key)
        .or_else(|| map_selection_key(key))
        .or_else(|| map_cursor_key(key, app))
        .or_else(|| map_composer_page(key))
        .or_else(|| map_typing_key(key))
}
fn map_modified_edit(key: KeyEvent) -> Option<KeyIntent> {
    let action = match key {
        // Word-wise editing.
        KeyEvent {
            code: KeyCode::Char('w'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Input(InputAction::DeleteWordBack),
        KeyEvent {
            code: KeyCode::Char('u'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Input(InputAction::DeleteToLineStart),
        KeyEvent {
            code: KeyCode::Char('k'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Input(InputAction::DeleteToLineEnd),
        // Ctrl+V pastes an image from the clipboard (falling back to text) —
        // bracketed paste only carries text, so image paste needs an explicit
        // key. Terminals that swallow Ctrl+V into a bracketed paste still reach
        // the text path via Event::Paste.
        KeyEvent {
            code: KeyCode::Char('v'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Input(InputAction::PasteFromClipboard),
        KeyEvent {
            code: KeyCode::Backspace,
            modifiers,
            ..
        } if word_modifier(modifiers) => AppAction::Input(InputAction::DeleteWordBack),
        KeyEvent {
            code: KeyCode::Left,
            modifiers,
            ..
        } if word_modifier(modifiers) => AppAction::Input(InputAction::CursorWordLeft),
        KeyEvent {
            code: KeyCode::Right,
            modifiers,
            ..
        } if word_modifier(modifiers) => AppAction::Input(InputAction::CursorWordRight),
        // History navigation. Alt+Up/Down are the IDE-safe primary (VS Code
        // captures Ctrl+P for quick-open); Ctrl+P/N remain below for plain
        // terminals.
        KeyEvent {
            code: KeyCode::Up,
            modifiers: KeyModifiers::ALT,
            ..
        } => AppAction::Input(InputAction::HistoryPrev),
        KeyEvent {
            code: KeyCode::Down,
            modifiers: KeyModifiers::ALT,
            ..
        } => AppAction::Input(InputAction::HistoryNext),
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}
fn map_selection_key(key: KeyEvent) -> Option<KeyIntent> {
    let action = match key {
        // Shift-extended selection.
        KeyEvent {
            code,
            modifiers: KeyModifiers::SHIFT,
            ..
        } if matches!(
            code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
        ) =>
        {
            match code {
                KeyCode::Left => AppAction::Input(InputAction::ExtendCursorLeft),
                KeyCode::Right => AppAction::Input(InputAction::ExtendCursorRight),
                KeyCode::Up => AppAction::Input(InputAction::ExtendCursorUp),
                KeyCode::Down => AppAction::Input(InputAction::ExtendCursorDown),
                KeyCode::Home => AppAction::Input(InputAction::ExtendCursorStart),
                _ => AppAction::Input(InputAction::ExtendCursorEnd),
            }
        }
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}
fn map_cursor_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let action = match key {
        KeyEvent {
            code: KeyCode::Backspace,
            ..
        } => AppAction::Input(InputAction::Backspace),
        KeyEvent {
            code: KeyCode::Delete,
            ..
        } => AppAction::Input(InputAction::DeleteForward),
        KeyEvent {
            code: KeyCode::Left,
            ..
        } => AppAction::Input(InputAction::CursorLeft),
        KeyEvent {
            code: KeyCode::Right,
            ..
        } => AppAction::Input(InputAction::CursorRight),
        KeyEvent {
            code: KeyCode::Up, ..
        } => {
            if app.input().is_empty() && app.first_queued_input().is_some() {
                AppAction::Input(InputAction::Queue(
                    crate::tui::event::QueueAction::WithdrawQueuedInput,
                ))
            } else if app.composer.history_cursor.is_some() || app.input().is_empty() {
                AppAction::Input(InputAction::HistoryPrev)
            } else {
                AppAction::Input(InputAction::CursorUp)
            }
        }
        KeyEvent {
            code: KeyCode::Down,
            ..
        } => {
            if app.composer.history_cursor.is_some() || app.input().is_empty() {
                AppAction::Input(InputAction::HistoryNext)
            } else {
                AppAction::Input(InputAction::CursorDown)
            }
        }
        KeyEvent {
            code: KeyCode::Home,
            modifiers: KeyModifiers::NONE,
            ..
        } => AppAction::Input(InputAction::CursorStart),
        KeyEvent {
            code: KeyCode::End,
            modifiers: KeyModifiers::NONE,
            ..
        } => AppAction::Input(InputAction::CursorEnd),
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}
fn map_composer_page(key: KeyEvent) -> Option<KeyIntent> {
    let action = match key {
        // PageUp/PageDown in the composer scroll the body when it overflows.
        // The run loop's clamp path resolves the page delta using the live
        // body height, so the keymap can stay layout-agnostic.
        KeyEvent {
            code: KeyCode::PageUp,
            modifiers: KeyModifiers::NONE,
            ..
        } => AppAction::Scroll(ScrollAction::ComposerPage(-1)),
        KeyEvent {
            code: KeyCode::PageDown,
            modifiers: KeyModifiers::NONE,
            ..
        } => AppAction::Scroll(ScrollAction::ComposerPage(1)),
        // Shift+PageUp/PageDown: scroll AND extend the text selection by one
        // page worth of chars (VS Code/JetBrains convention).
        KeyEvent {
            code: KeyCode::PageUp,
            modifiers: KeyModifiers::SHIFT,
            ..
        } => AppAction::Scroll(ScrollAction::ExtendComposerByPage(-1)),
        KeyEvent {
            code: KeyCode::PageDown,
            modifiers: KeyModifiers::SHIFT,
            ..
        } => AppAction::Scroll(ScrollAction::ExtendComposerByPage(1)),
        // Ctrl+Home: explicit scroll-to-top of the composer overflow. Plain
        // Home/End keep moving the caret. The clamp path pins the offset to
        // the valid range. (Ctrl+End is the global jump-to-latest.)
        KeyEvent {
            code: KeyCode::Home,
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Scroll(ScrollAction::SetComposerScroll(0)),
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}
fn map_typing_key(key: KeyEvent) -> Option<KeyIntent> {
    let action = match key {
        KeyEvent {
            code: KeyCode::Char(ch),
            modifiers: KeyModifiers::CONTROL,
            ..
        } if matches!(ch, 'p' | 'n' | 'b' | 'f' | 'e' | 'd' | 'a') => match ch {
            'p' => AppAction::Input(InputAction::HistoryPrev),
            'n' => AppAction::Input(InputAction::HistoryNext),
            'b' => AppAction::Input(InputAction::CursorLeft),
            'f' => AppAction::Input(InputAction::CursorRight),
            'e' => AppAction::Input(InputAction::CursorEnd),
            'd' => AppAction::Input(InputAction::DeleteForward),
            _ => AppAction::Input(InputAction::ComposerSelectAll),
        },
        KeyEvent {
            code: KeyCode::Char('z' | 'Z'),
            modifiers,
            ..
        } if modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT) => {
            AppAction::Input(InputAction::ComposerRedo)
        }
        KeyEvent {
            code: KeyCode::Char('z'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Input(InputAction::ComposerUndo),
        KeyEvent {
            code: KeyCode::Char('y'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Input(InputAction::ComposerRedo),
        KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::ALT | KeyModifiers::SHIFT,
            ..
        } => AppAction::Input(InputAction::InsertNewline),
        KeyEvent {
            code: KeyCode::Enter,
            ..
        } => return Some(KeyIntent::Submit),
        KeyEvent {
            code: KeyCode::Char(ch),
            modifiers,
            ..
        } if !ch.is_control()
            && !modifiers.contains(KeyModifiers::SUPER)
            // Ctrl+Alt is how crossterm reports AltGr on some layouts, so it
            // must remain text input. Ctrl-only combinations are shortcuts.
            && (modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                == modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT)) =>
        {
            return Some(KeyIntent::Insert(ch));
        }
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}

/// Ctrl or Alt held: the word-wise variant of an edit or movement key.
fn word_modifier(modifiers: KeyModifiers) -> bool {
    modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// Transcript pane. In the Agent view the arrows move a block focus (or the
/// selection inside an expanded execution group); in the Plan view the
/// transcript is plain chat scrolling, left to [`map_unfocused_key`].
fn map_transcript_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    map_group_key(key, app)
        .or_else(|| map_transcript_selection(key, app))
        .or_else(|| map_transcript_navigation(key, app))
}
fn map_group_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let agent_view = matches!(app.view, View::Agent);
    let group_selection = agent_view && app.selection.group_tool.is_some();
    let action = match key {
        KeyEvent {
            code: KeyCode::Esc, ..
        } if group_selection => {
            AppAction::ExecutionGroup(ExecutionGroupAction::ClearExecutionGroupSelection)
        }
        KeyEvent {
            code: KeyCode::Char('d') | KeyCode::Char('D'),
            modifiers: KeyModifiers::NONE,
            ..
        } if agent_view
            && app
                .selected_execution_group_tool()
                .and_then(|activity| activity.shown_diff())
                .is_some() =>
        {
            AppAction::ExecutionGroup(ExecutionGroupAction::OpenSelectedExecutionGroupDiff)
        }
        KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::NONE,
            ..
        } if group_selection => {
            AppAction::ExecutionGroup(ExecutionGroupAction::OpenSelectedExecutionGroupTool)
        }
        KeyEvent {
            code: KeyCode::Up,
            modifiers: KeyModifiers::NONE,
            ..
        } if group_selection => {
            AppAction::ExecutionGroup(ExecutionGroupAction::ExecutionGroupMoveSelection {
                delta: -1,
            })
        }
        KeyEvent {
            code: KeyCode::Down,
            modifiers: KeyModifiers::NONE,
            ..
        } if group_selection => {
            AppAction::ExecutionGroup(ExecutionGroupAction::ExecutionGroupMoveSelection {
                delta: 1,
            })
        }
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}
fn map_transcript_selection(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let action = match key {
        KeyEvent {
            code: KeyCode::Esc, ..
        } if app.selection.transcript.is_some() => {
            AppAction::Transcript(TranscriptAction::ClearSelection)
        }
        KeyEvent {
            code: KeyCode::Esc, ..
        } => AppAction::Core(CoreAction::SetFocus(Focus::Input)),
        KeyEvent {
            code: KeyCode::Delete,
            ..
        } => AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelFocusedQueuedInput,
        )),
        // Selection extension (must precede the plain scroll arms).
        KeyEvent {
            code: KeyCode::Up,
            modifiers: KeyModifiers::SHIFT,
            ..
        } => AppAction::Transcript(TranscriptAction::ExtendTranscriptCursor(-1)),
        KeyEvent {
            code: KeyCode::Down,
            modifiers: KeyModifiers::SHIFT,
            ..
        } => AppAction::Transcript(TranscriptAction::ExtendTranscriptCursor(1)),
        KeyEvent {
            code: KeyCode::Home,
            modifiers: KeyModifiers::SHIFT,
            ..
        } => AppAction::Transcript(TranscriptAction::ExtendTranscriptCursor(i16::MIN)),
        KeyEvent {
            code: KeyCode::End,
            modifiers: KeyModifiers::SHIFT,
            ..
        } => AppAction::Transcript(TranscriptAction::ExtendTranscriptCursor(i16::MAX)),
        KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::CONTROL,
            ..
        } => AppAction::Transcript(TranscriptAction::TranscriptSelectAll),
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}
fn map_transcript_navigation(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let agent_view = matches!(app.view, View::Agent);
    let action = match key {
        KeyEvent {
            code: KeyCode::Up,
            modifiers: KeyModifiers::NONE,
            ..
        } if agent_view => AppAction::Transcript(TranscriptAction::MoveTranscriptFocus(-1)),
        KeyEvent {
            code: KeyCode::Down,
            modifiers: KeyModifiers::NONE,
            ..
        } if agent_view => AppAction::Transcript(TranscriptAction::MoveTranscriptFocus(1)),
        KeyEvent {
            code: KeyCode::Home,
            modifiers: KeyModifiers::NONE,
            ..
        } if agent_view => AppAction::Transcript(TranscriptAction::FocusTranscriptFirst),
        KeyEvent {
            code: KeyCode::End,
            modifiers: KeyModifiers::NONE,
            ..
        } if agent_view => AppAction::Transcript(TranscriptAction::FocusTranscriptLast),
        KeyEvent {
            code: KeyCode::Enter,
            ..
        } if agent_view => {
            return Some(if app.selection.transcript_focus.is_some() {
                KeyIntent::Action(AppAction::Transcript(TranscriptAction::OpenFocusedDetail))
            } else {
                KeyIntent::Noop
            });
        }
        KeyEvent {
            code: KeyCode::Enter,
            ..
        } => {
            return Some(
                app.latest_tool_id()
                    .map(|value| AppAction::Transcript(TranscriptAction::OpenToolDetail(value)))
                    .map(KeyIntent::Action)
                    .unwrap_or(KeyIntent::Noop),
            );
        }
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}

/// The todo card in the agent-view sidebar.
fn map_todo_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    let action = match key {
        KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            ..
        } => {
            return Some(
                crate::tui::widgets::sidebar::enter_action(app)
                    .map_or(KeyIntent::Noop, KeyIntent::Action),
            );
        }
        KeyEvent {
            code: code @ (KeyCode::Up | KeyCode::Down),
            modifiers: KeyModifiers::NONE,
            ..
        } if app
            .scroll
            .sidebar_nav
            .handles_arrow(app.scroll.sidebar_scroll, code == KeyCode::Down) =>
        {
            AppAction::Scroll(ScrollAction::MoveSidebarLink {
                down: code == KeyCode::Down,
            })
        }
        KeyEvent {
            code: KeyCode::Esc, ..
        } => AppAction::Core(CoreAction::SetFocus(Focus::Input)),
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            ..
        } if matches!(
            code,
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
        ) =>
        {
            AppAction::Scroll(ScrollAction::ScrollSidebar(match code {
                KeyCode::Up => -1,
                KeyCode::Down => 1,
                KeyCode::PageUp => -8,
                _ => 8,
            }))
        }
        KeyEvent {
            code: KeyCode::Home,
            modifiers: KeyModifiers::NONE,
            ..
        } => AppAction::Scroll(ScrollAction::SetSidebarScroll(0)),
        KeyEvent {
            code: KeyCode::End,
            modifiers: KeyModifiers::NONE,
            ..
        } => AppAction::Scroll(ScrollAction::SetSidebarScroll(u16::MAX)),
        // Left/Right browse plan phases in the todo card. Only bound for a
        // multi-phase plan, so flat/single-phase/no-plan cases fall through.
        KeyEvent {
            code: KeyCode::Left,
            modifiers: KeyModifiers::NONE,
            ..
        } if app.plan.phases.len() >= 2 => AppAction::Scroll(ScrollAction::MoveTodoPhase(-1)),
        KeyEvent {
            code: KeyCode::Right,
            modifiers: KeyModifiers::NONE,
            ..
        } if app.plan.phases.len() >= 2 => AppAction::Scroll(ScrollAction::MoveTodoPhase(1)),
        KeyEvent {
            code: KeyCode::Enter,
            ..
        } => return Some(KeyIntent::Noop),
        _ => return None,
    };
    Some(KeyIntent::Action(action))
}

/// The plan canvas.
fn map_plan_key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    match key.code {
        KeyCode::Esc => Some(KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(
            Focus::Input,
        )))),
        // Enter opens the findings detail modal (which then navigates findings
        // and jumps to evidence in-modal). No-op with none.
        KeyCode::Enter if app.plan.findings.is_empty() => Some(KeyIntent::Noop),
        KeyCode::Enter => Some(KeyIntent::Action(AppAction::Transcript(
            TranscriptAction::OpenPlanFindings,
        ))),
        _ => None,
    }
}

/// Bindings shared by every pane, reached when the focused pane did not claim
/// the key: focus/persona cycling, scrolling and view switching.
fn map_unfocused_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    let outside_input = !matches!(app.focus, Focus::Input);
    let plan_canvas = matches!(app.view, View::Plan) && matches!(app.focus, Focus::Plan);
    let action = match key {
        KeyEvent {
            code: KeyCode::Tab, ..
        } => AppAction::Core(CoreAction::SetFocus(next_focus(app))),
        KeyEvent {
            code: KeyCode::BackTab,
            ..
        } => AppAction::Core(CoreAction::ToggleView),
        // Outside the input, scrolling drives the plan canvas in the plan
        // view (the main reading surface there) and the transcript otherwise.
        KeyEvent {
            code: KeyCode::Up, ..
        } => scroll_action(app, -1),
        KeyEvent {
            code: KeyCode::Down,
            ..
        } => scroll_action(app, 1),
        KeyEvent {
            code: KeyCode::PageUp,
            ..
        } => page_action(app, -1),
        KeyEvent {
            code: KeyCode::PageDown,
            ..
        } => page_action(app, 1),
        KeyEvent {
            code: KeyCode::Home,
            ..
        }
        | KeyEvent {
            code: KeyCode::Char('g'),
            modifiers: KeyModifiers::NONE,
            ..
        } if outside_input => {
            if plan_canvas {
                AppAction::Scroll(ScrollAction::SetPlanScroll(0))
            } else {
                AppAction::Scroll(ScrollAction::ScrollTop)
            }
        }
        KeyEvent {
            code: KeyCode::End, ..
        }
        | KeyEvent {
            code: KeyCode::Char('G'),
            ..
        } if outside_input => {
            if plan_canvas {
                // Clamped against the canvas height at draw time.
                AppAction::Scroll(ScrollAction::SetPlanScroll(u16::MAX))
            } else {
                AppAction::Scroll(ScrollAction::ScrollBottom)
            }
        }
        KeyEvent {
            code: KeyCode::Char(ch @ '1'..='2'),
            modifiers: KeyModifiers::NONE,
            ..
        } if outside_input => AppAction::Core(CoreAction::SetView(view_for_digit(ch))),
        _ => return KeyIntent::Noop,
    };
    KeyIntent::Action(action)
}

fn input_is_model_shortcut_command(input: &str) -> bool {
    crate::model_role::ModelShortcutKey::from_command(input.trim()).is_some()
}

fn page_action(app: &AppState, direction: i16) -> AppAction {
    let rows = match app.focus {
        Focus::Todo | Focus::Plan => 8,
        _ => app.scroll.transcript_page_rows,
    };
    scroll_action(app, direction * rows)
}

fn scroll_action(app: &AppState, delta: i16) -> AppAction {
    if matches!(app.focus, Focus::Todo) {
        AppAction::Scroll(ScrollAction::ScrollSidebar(delta))
    } else if matches!(app.focus, Focus::Plan) {
        AppAction::Scroll(ScrollAction::ScrollPlan(delta))
    } else {
        AppAction::Scroll(ScrollAction::ScrollCurrent(delta))
    }
}

fn view_for_digit(ch: char) -> View {
    match ch {
        '1' => View::Agent,
        _ => View::Plan,
    }
}

fn next_focus(app: &AppState) -> Focus {
    match (app.focus, app.view) {
        (Focus::Input, _) => Focus::Transcript,
        (Focus::Transcript, View::Plan) => Focus::Plan,
        (Focus::Transcript, View::Agent) if app.todo_focus_available => Focus::Todo,
        (Focus::Transcript, View::Agent) => Focus::Input,
        (Focus::Todo, _) | (Focus::Plan, _) => Focus::Input,
        (other, _) => other,
    }
}

#[cfg(test)]
mod tests {
    use crate::tui::event::{ContextAction, EffectAction, ModalControlAction, PickerAction};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::commands::inventory::ProviderOption;
    use crate::diff::{DiffStatus, FileDiff};
    use crate::interaction::QuestionOption;
    use crate::provider::ReasoningSelection;
    use crate::tui::app::{
        CompletionCandidate, ContextViewMode, ExecutionGroup, InlineToolSelection, ModelPickerPane,
        ToolActivity, ToolStatus, TranscriptItem, TranscriptPosition, TranscriptSelection,
    };
    use crate::tui::event::{ModalKind, PromptDecision, PromptFamily, SubtaskListPane};
    use crate::tui::pickers::ModelOption;
    use crate::tui::test_utils::{app, input_app_with_provider_choices, input_app_with_text};

    #[test]
    fn web_domain_prompt_keys_map_to_decisions() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::WebDomainPrompt {
                request_id: 1,
                url: "https://example.com/p".to_string(),
                host: "example.com".to_string(),
                redirected_from: None,
                origin: None,
            },
        ));
        let press =
            |app: &AppState, code: KeyCode| map_key(KeyEvent::new(code, KeyModifiers::NONE), app);
        assert!(matches!(
            press(&app, KeyCode::Char('a')),
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family: PromptFamily::WebDomain,
                decision: PromptDecision::AllowOnce,
            }))
        ));
        assert!(matches!(
            press(&app, KeyCode::Enter),
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family: PromptFamily::WebDomain,
                decision: PromptDecision::AllowOnce,
            }))
        ));
        assert!(matches!(
            press(&app, KeyCode::Char('s')),
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family: PromptFamily::WebDomain,
                decision: PromptDecision::AllowSession,
            }))
        ));
        assert!(matches!(
            press(&app, KeyCode::Char('p')),
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family: PromptFamily::WebDomain,
                decision: PromptDecision::AllowProject,
            }))
        ));
        // "Never": the persistent per-project deny, offered wherever `p` is.
        for code in [KeyCode::Char('n'), KeyCode::Char('N')] {
            assert!(
                matches!(
                    press(&app, code),
                    KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                        family: PromptFamily::WebDomain,
                        decision: PromptDecision::DenyProject,
                    }))
                ),
                "{code:?} should map to a per-project never"
            );
        }
        for code in [KeyCode::Char('d'), KeyCode::Esc, KeyCode::Char('q')] {
            assert!(
                matches!(
                    press(&app, code),
                    KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                        family: PromptFamily::WebDomain,
                        decision: PromptDecision::Deny,
                    }))
                ),
                "{code:?} should deny"
            );
        }
        // Scroll keys still drive the modal viewport.
        assert!(matches!(
            press(&app, KeyCode::Down),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1)))
        ));
    }

    #[test]
    fn saving_a_project_rule_requires_one_explicit_confirmation_key() {
        use crate::tui::event::{EffectAction::AnswerConfirmation, PendingConfirmation};
        let mut app = app();
        app.modal = Some(ModalKind::Detail(DetailModal::WebDomainPrompt {
            request_id: 1,
            url: "https://example.com/p".into(),
            host: "example.com".into(),
            redirected_from: None,
            origin: None,
        }));
        for decision in [PromptDecision::AllowProject, PromptDecision::DenyProject] {
            app.modal_ui.confirmation = Some(PendingConfirmation::Project {
                family: PromptFamily::WebDomain,
                decision,
                request: 1,
            });
            for key in [
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT),
                KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat,
                ),
                KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
            ] {
                assert!(matches!(map_key(key, &app), KeyIntent::Noop));
            }
            for (code, confirmed) in [(KeyCode::Char('y'), true), (KeyCode::Esc, false)] {
                assert!(matches!(
                    map_key(KeyEvent::new(code, KeyModifiers::NONE), &app),
                    KeyIntent::Action(AppAction::Effect(AnswerConfirmation(value))) if value == confirmed
                ));
            }
        }
    }

    #[test]
    fn deny_and_explain_is_only_available_for_tool_requests() {
        use PromptFamily::*;
        let key = KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT);
        for family in [Permission, SandboxEscalation, WebDomain, ExtensionTool] {
            assert!(matches!(
                map_prompt_decision_key(family, key),
                KeyIntent::Action(AppAction::Modal(_))
            ));
        }
        assert!(matches!(
            map_prompt_decision_key(HookTrust, key),
            KeyIntent::Noop
        ));
    }

    #[test]
    fn approval_prompts_ignore_chords_and_auto_repeat() {
        use crate::tui::event::PromptFamily::*;
        for family in [
            Permission,
            SandboxEscalation,
            WebDomain,
            ExtensionTool,
            HookTrust,
        ] {
            for code in "asmpndqe"
                .chars()
                .map(KeyCode::Char)
                .chain([KeyCode::Enter, KeyCode::Esc])
            {
                for modifier in [
                    KeyModifiers::CONTROL,
                    KeyModifiers::ALT,
                    KeyModifiers::SUPER,
                ] {
                    assert!(matches!(
                        map_prompt_decision_key(family, KeyEvent::new(code, modifier)),
                        KeyIntent::Noop
                    ));
                }
                let repeat =
                    KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
                assert!(matches!(
                    map_prompt_decision_key(family, repeat),
                    KeyIntent::Noop
                ));
            }
            assert!(matches!(
                map_prompt_decision_key(
                    family,
                    KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT)
                ),
                KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision { .. }))
            ));
        }
    }

    #[test]
    fn a_group_of_commands_has_no_lasting_answer() {
        use crate::interaction::ApprovalScope;
        let mut state = app();
        let show = |scope| {
            Some(ModalKind::Detail(DetailModal::PermissionPrompt {
                scope,
                request_id: 1,
                command: "1. rm a\n2. rm b".into(),
                origin: None,
            }))
        };
        let press =
            |state: &AppState, code| map_key(KeyEvent::new(code, KeyModifiers::NONE), state);
        state.modal = show(ApprovalScope::Group(2));
        for (code, expected) in [
            (KeyCode::Char('a'), PromptDecision::AllowOnce),
            (KeyCode::Enter, PromptDecision::AllowOnce),
            (KeyCode::Char('o'), PromptDecision::AskSeparately),
            (KeyCode::Char('d'), PromptDecision::Deny),
            (KeyCode::Esc, PromptDecision::Deny),
        ] {
            assert!(
                matches!(
                    press(&state, code),
                    KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision { decision, .. }))
                        if decision == expected
                ),
                "{code:?}"
            );
        }
        for key in "sSpPnN".chars() {
            assert!(matches!(press(&state, KeyCode::Char(key)), KeyIntent::Noop));
        }
        state.modal = show(ApprovalScope::ExactCommand);
        assert!(!matches!(
            press(&state, KeyCode::Char('o')),
            KeyIntent::Action(_)
        ));
    }

    #[test]
    fn similar_commands_require_an_offered_family_and_deliberate_keypress() {
        use crate::interaction::ApprovalScope;
        let mut state = app();
        let show = |scope| {
            Some(ModalKind::Detail(DetailModal::PermissionPrompt {
                scope,
                request_id: 1,
                command: "git log".into(),
                origin: None,
            }))
        };
        let f = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE);
        for scope in [
            ApprovalScope::ExactCommand,
            ApprovalScope::HttpsRead,
            ApprovalScope::Files,
            ApprovalScope::FileRead,
            ApprovalScope::Once,
            ApprovalScope::Group(2),
        ] {
            state.modal = show(scope);
            assert!(matches!(map_key(f, &state), KeyIntent::Noop));
        }
        state.modal = show(ApprovalScope::CommandFamily("Git log limits"));
        assert!(matches!(
            map_key(f, &state),
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                decision: PromptDecision::AllowSimilar,
                ..
            }))
        ));
        assert!(matches!(
            map_key(
                KeyEvent {
                    kind: KeyEventKind::Repeat,
                    ..f
                },
                &state
            ),
            KeyIntent::Noop
        ));
        assert!(matches!(
            map_key(
                KeyEvent {
                    modifiers: KeyModifiers::CONTROL,
                    ..f
                },
                &state
            ),
            KeyIntent::Noop
        ));
    }

    #[test]
    fn enter_reuses_only_an_explicitly_suggested_scope() {
        use crate::interaction::{ApprovalScope, SandboxAccess, SandboxEscalationKind};
        let mut state = app();
        let press = |state: &AppState, code| match map_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            state,
        ) {
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                decision, ..
            })) => decision,
            other => panic!("missing approval: {other:?}"),
        };
        for (scope, decision) in [
            (
                ApprovalScope::CommandFamily("Git"),
                PromptDecision::AllowOnce,
            ),
            (
                ApprovalScope::SuggestedFamily("Git"),
                PromptDecision::AllowSimilar,
            ),
            (ApprovalScope::HttpsRead, PromptDecision::AllowOnce),
            (
                ApprovalScope::SuggestedHttpsRead,
                PromptDecision::AllowSession,
            ),
        ] {
            state.modal = Some(ModalKind::Detail(DetailModal::PermissionPrompt {
                scope,
                request_id: 1,
                command: "cmd".into(),
                origin: None,
            }));
            assert_eq!(press(&state, KeyCode::Enter), decision);
            assert_eq!(press(&state, KeyCode::Char('a')), PromptDecision::AllowOnce);
            assert_eq!(
                press(&state, KeyCode::Char('s')),
                PromptDecision::AllowSession
            );
        }
        for access in [SandboxAccess::Network, SandboxAccess::Outside] {
            state.modal = Some(ModalKind::Detail(DetailModal::SandboxEscalationPrompt {
                kind: SandboxEscalationKind::Family {
                    access,
                    detail: "Same target",
                },
                request_id: 2,
                command: "cmd".into(),
                origin: None,
            }));
            assert_eq!(press(&state, KeyCode::Enter), PromptDecision::AllowSimilar);
            assert_eq!(press(&state, KeyCode::Char('a')), PromptDecision::AllowOnce);
            assert_eq!(
                press(&state, KeyCode::Char('s')),
                PromptDecision::AllowSession
            );
            for (modifier, kind) in [
                (KeyModifiers::CONTROL, KeyEventKind::Press),
                (KeyModifiers::SHIFT, KeyEventKind::Press),
                (KeyModifiers::NONE, KeyEventKind::Repeat),
            ] {
                assert!(matches!(
                    map_key(
                        KeyEvent::new_with_kind(KeyCode::Enter, modifier, kind),
                        &state
                    ),
                    KeyIntent::Noop
                ));
            }
        }
    }

    #[test]
    fn permission_prompt_never_key_persists_but_sandbox_escape_ignores_it() {
        let press =
            |app: &AppState, code: KeyCode| map_key(KeyEvent::new(code, KeyModifiers::NONE), app);

        // The permission prompt offers a project scope, so `n` denies-for-project.
        let mut perm = app();
        perm.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 1,
                command: "rm secrets".to_string(),
                origin: None,
            },
        ));
        assert!(matches!(
            press(&perm, KeyCode::Char('n')),
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family: PromptFamily::Permission,
                decision: PromptDecision::DenyProject,
            }))
        ));

        // Sandbox escapes are never persisted: `n` has no per-project deny to
        // map to, so it stays a no-op rather than silently denying.
        let mut escape = app();
        escape.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::SandboxEscalationPrompt {
                request_id: 2,
                command: "curl https://example.com".to_string(),
                origin: None,
                kind: crate::interaction::SandboxEscalationKind::SandboxOnly,
            },
        ));
        assert!(matches!(
            press(&escape, KeyCode::Char('n')),
            KeyIntent::Noop
        ));
    }

    #[test]
    fn usage_dashboard_keys_switch_tabs_and_scroll() {
        use crate::tui::event::UsageTab;
        let mut app = app();
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::UsageDashboard {
                dashboard: Box::new(crate::storage::UsageDashboard {
                    today: crate::storage::LocalToday {
                        day: "2026-07-10".to_string(),
                        julian_day: 2_461_231,
                        weekday: 5,
                    },
                    days: Vec::new(),
                    models: Vec::new(),
                    top_sessions: Vec::new(),
                    session_stats: Default::default(),
                    projects: Vec::new(),
                    status_counts: Vec::new(),
                    task_outcome_counts: Vec::new(),
                    tools: Vec::new(),
                    self_review: Default::default(),
                    quality_evidence: Default::default(),
                    inspection: Default::default(),
                    runtime: Default::default(),
                    lifetime: Default::default(),
                }),
                tab: UsageTab::Activity,
            },
        ));
        let press =
            |app: &AppState, code: KeyCode| map_key(KeyEvent::new(code, KeyModifiers::NONE), app);
        assert!(matches!(
            press(&app, KeyCode::Tab),
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardCycleTab(1)))
        ));
        assert!(matches!(
            press(&app, KeyCode::BackTab),
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardCycleTab(-1)))
        ));
        assert!(matches!(
            press(&app, KeyCode::Char('l')),
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardCycleTab(1)))
        ));
        assert!(matches!(
            press(&app, KeyCode::Char('h')),
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardCycleTab(-1)))
        ));
        assert!(matches!(
            press(&app, KeyCode::Char('4')),
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardSelectTab(
                UsageTab::Sessions
            )))
        ));
        assert!(matches!(
            press(&app, KeyCode::Down),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1)))
        ));
        for code in [KeyCode::Esc, KeyCode::Char('q')] {
            assert!(
                matches!(
                    press(&app, code),
                    KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
                ),
                "{code:?} should close"
            );
        }
    }

    fn saved_plan(id: i64, title: &str) -> crate::storage::SavedPlanSummary {
        crate::storage::SavedPlanSummary {
            id: crate::storage::SavedPlanId::from_raw(id),
            project_path: "/tmp/project".to_string(),
            title: title.to_string(),
            source_session_id: Some(crate::storage::SessionId::from_raw(id)),
            branch: Some("main".to_string()),
            status: crate::storage::SavedPlanStatus::Draft,
            execution_session_id: None,
            saved_at_ms: 1_000,
            updated_at_ms: 1_000,
            section_count: 1,
            task_count: 1,
        }
    }

    fn session_summary(id: i64, name: &str) -> crate::storage::SessionSummary {
        crate::storage::SessionSummary {
            id: crate::storage::SessionId::from_raw(id),
            project_path: "/tmp/project".to_string(),
            name: name.to_string(),
            summary: String::new(),
            provider_id: "codex".to_string(),
            model: "test-model".to_string(),
            reasoning: crate::provider::ReasoningSelection::default(),
            status: crate::storage::SessionStatus::Active,
            kind: crate::storage::SessionKind::Task,
            lifecycle_diagnostic: None,
            terminal_reason: None,
            archived_at_ms: None,
            latest_task: None,
            updated_at_ms: 1_000,
            message_count: 1,
            prompt_token_count: 0,
            completion_token_count: 0,
            cache_read_input_token_count: 0,
            cache_creation_input_token_count: 0,
            cache_measured_input_token_count: 0,
            cost_micros: 0,
            no_cache_cost_micros: 0,
            source_plan_id: None,
            forked_from: None,
        }
    }

    fn context_report() -> crate::agent::ContextReport {
        crate::agent::ContextReport {
            budget_tokens: 120_000,
            entries: Vec::new(),
            ledger: vec![crate::agent::ContextNode {
                id: "system".into(),
                kind: crate::agent::ContextNodeKind::Persona,
                inclusion: crate::agent::ContextInclusion::Included,
                role: Some(crate::agent::ContextRole::System),
                label: "System prompt".to_string(),
                tokens: 12,
                chars: 6,
                bytes: 6,
                source: crate::provider::TokenCounterKind::Heuristic,
                confidence: crate::provider::EstimateConfidence::Low,
                preview: "system".to_string(),
                sources: Vec::new(),
                children: vec![crate::agent::ContextNode {
                    id: "persona".into(),
                    kind: crate::agent::ContextNodeKind::Persona,
                    inclusion: crate::agent::ContextInclusion::Included,
                    role: Some(crate::agent::ContextRole::System),
                    label: "Persona".to_string(),
                    tokens: 6,
                    chars: 7,
                    bytes: 7,
                    source: crate::provider::TokenCounterKind::Heuristic,
                    confidence: crate::provider::EstimateConfidence::Low,
                    preview: "persona".to_string(),
                    sources: Vec::new(),
                    children: Vec::new(),
                }],
            }],
            estimate_source: crate::provider::TokenCounterKind::Heuristic,
            estimate_confidence: crate::provider::EstimateConfidence::Low,
            prompt_estimate_tokens: 12,
            tool_schema_tokens: 0,
            auto_compaction_tokens: 0,
            last_prompt_tokens: None,
            last_completion_tokens: None,
            last_input_cache: None,
            last_turn_cost_micros: None,
            session_prompt_tokens: 0,
            session_completion_tokens: 0,
            session_input_cache: None,
            session_cost_micros: None,
            ..Default::default()
        }
    }

    fn select_command_completion(app: &mut AppState, label: &str) {
        let Some(index) = app.completion.candidates.iter().position(|candidate| {
            matches!(
                candidate,
                CompletionCandidate::Command { label: candidate_label, .. }
                    if candidate_label == label
            )
        }) else {
            panic!("expected {label} in completion candidates");
        };
        app.completion.cursor = index;
    }

    fn select_provider_completion(app: &mut AppState, id: &str) {
        let Some(index) = app.completion.candidates.iter().position(|candidate| {
            matches!(
                candidate,
                CompletionCandidate::Provider {
                    id: candidate_id,
                    ..
                } if candidate_id == id
            )
        }) else {
            panic!("expected {id} in provider completion candidates");
        };
        app.completion.cursor = index;
    }

    fn set_path_completion(app: &mut AppState, path: &str, start: usize, end: usize) {
        app.completion.active = true;
        app.completion.cursor = 0;
        app.completion.replacement_range = Some((start, end));
        app.completion.candidates = vec![CompletionCandidate::Path {
            path: path.to_string(),
            kind: crate::tui::path_search::PathKind::File,
        }];
    }

    #[test]
    fn shift_left_extends_selection_in_input() {
        let app = input_app_with_text("hello");

        let intent = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Input(InputAction::ExtendCursorLeft))
        ));
    }

    #[test]
    fn ctrl_left_jumps_by_word_in_input() {
        let app = input_app_with_text("hello world");

        let intent = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Input(InputAction::CursorWordLeft))
        ));
    }

    #[test]
    fn ctrl_w_deletes_previous_word() {
        let app = input_app_with_text("hello world");

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
            &app,
        );

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Input(InputAction::DeleteWordBack))
        ));
    }

    #[test]
    fn ctrl_modified_chars_are_not_inserted() {
        let app = input_app_with_text("hi");

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            &app,
        );

        assert!(matches!(intent, KeyIntent::Noop));
    }

    #[test]
    fn multiline_input_maps_plain_vertical_arrows_to_cursor_actions() {
        let app = input_app_with_text("first\nsecond");

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);

        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Input(InputAction::CursorUp))
        ));
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Input(InputAction::CursorDown))
        ));
    }

    #[test]
    fn up_with_empty_input_withdraws_first_queued_message() {
        let mut app = input_app_with_text("");
        app.queue.queued_inputs.push(crate::tui::app::QueuedInput {
            id: 1,
            text: "queued edit".to_string(),
            content: crate::tui::app::ComposerContent::default(),
            mode: crate::agent::AgentMode::Coding,
            delivery: crate::tui::app::FollowUpDelivery::Queue,
        });

        let intent = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::WithdrawQueuedInput
            )))
        ));
    }

    #[test]
    fn digits_switch_views_outside_input_but_type_inside() {
        let mut app = app();
        app.focus = Focus::Transcript;

        let intent = map_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetView(View::Plan)))
        ));

        app.focus = Focus::Input;
        let intent = map_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE), &app);
        assert!(matches!(intent, KeyIntent::Insert('2')));
    }

    #[test]
    fn hidden_input_keys_cannot_edit_or_submit_but_can_page_the_transcript() {
        let mut app = input_app_with_text("/help");
        app.scroll.composer_hidden = true;
        for code in [
            KeyCode::Char('x'),
            KeyCode::Enter,
            KeyCode::Backspace,
            KeyCode::Esc,
        ] {
            assert!(matches!(
                map_key(KeyEvent::new(code, KeyModifiers::NONE), &app),
                KeyIntent::Noop
            ));
        }
        let page = KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE);
        assert!(matches!(
            map_key(page, &app),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(-8)))
        ));
        let cancel = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(map_key(cancel, &app), KeyIntent::CancelOrQuit));
    }

    #[test]
    fn modified_and_control_chars_do_not_enter_composer() {
        let mut app = app();
        app.focus = Focus::Input;

        for key in [
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::SUPER),
            KeyEvent::new(KeyCode::Char('\u{1b}'), KeyModifiers::NONE),
        ] {
            assert!(matches!(map_key(key, &app), KeyIntent::Noop));
        }

        let alt_gr = KeyEvent::new(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert!(matches!(map_key(alt_gr, &app), KeyIntent::Insert('@')));
    }

    #[test]
    fn os_modified_chords_never_reach_a_binding() {
        let mut app = app();
        app.focus = Focus::Input;

        // ⌘+Tab is the macOS app switcher. Terminals with the kitty keyboard
        // protocol forward it as a SUPER-modified Tab/BackTab; the `..` arms
        // must not claim it (BackTab used to cycle the agent persona).
        for code in [KeyCode::Tab, KeyCode::BackTab] {
            for modifiers in [
                KeyModifiers::SUPER,
                KeyModifiers::SUPER | KeyModifiers::SHIFT,
                KeyModifiers::META,
                KeyModifiers::HYPER,
            ] {
                let intent = map_key(KeyEvent::new(code, modifiers), &app);
                assert!(
                    matches!(intent, KeyIntent::Noop),
                    "{code:?} + {modifiers:?} must stay with the OS, got {intent:?}"
                );
            }
        }

        // Same chord inside a modal: the question prompt closes on a plain Tab,
        // so a forwarded ⌘+Tab must not dismiss the decision either.
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id: 1,
                prompt: "Pick one".to_string(),
                header: None,
                origin: None,
                options: vec![QuestionOption {
                    label: "A".to_string(),
                    description: String::new(),
                    preselected: false,
                }],
                selected: Vec::new(),
                cursor: 0,
                multiple: false,
            },
        ));
        let intent = map_key(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::SUPER | KeyModifiers::SHIFT),
            &app,
        );
        assert!(matches!(intent, KeyIntent::Noop));
    }

    #[test]
    fn shift_tab_switches_agents_and_plan_focus_scrolls_canvas() {
        let mut app = app();
        app.focus = Focus::Transcript;

        let intent = map_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::ToggleView))
        ));

        app.view = View::Plan;
        app.focus = Focus::Plan;
        let intent = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollPlan(1)))
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::ImplementPlan))
        ));
    }

    #[test]
    fn alt_m_cycles_approval_level() {
        let app = app();

        let intent = map_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::CycleApprovalLevel))
        ));
    }

    #[test]
    fn ctrl_g_toggles_mouse_capture() {
        let app = app();
        for code in [KeyCode::Char('g'), KeyCode::Char('G')] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::CONTROL), &app);
            assert!(
                matches!(
                    intent,
                    KeyIntent::Action(AppAction::Core(CoreAction::ToggleMouseCapture))
                ),
                "{code:?} with Ctrl should toggle mouse capture"
            );
        }
    }

    #[test]
    fn tab_cycles_window_focus() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Input;

        let intent = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Transcript)))
        ));
    }

    #[test]
    fn agent_focus_cycle_includes_todo_when_sidebar_is_visible() {
        let mut app = app();
        app.view = View::Agent;
        app.todo_focus_available = true;
        app.focus = Focus::Input;

        let input = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            input,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Transcript)))
        ));

        app.focus = Focus::Transcript;
        let transcript = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            transcript,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Todo)))
        ));

        app.focus = Focus::Todo;
        let todo = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            todo,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn agent_focus_cycle_skips_todo_when_sidebar_is_hidden() {
        let mut app = app();
        app.view = View::Agent;
        app.todo_focus_available = false;
        app.focus = Focus::Transcript;

        let intent = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn ctrl_t_in_agent_view_cycles_to_todo_when_sidebar_is_visible() {
        let mut app = app();
        app.view = View::Agent;
        app.todo_focus_available = true;
        app.focus = Focus::Transcript;

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            &app,
        );

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Todo)))
        ));
    }

    #[test]
    fn agent_transcript_keys_drive_block_focus() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;
        app.selection.transcript_focus = Some(1);

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Transcript(
                TranscriptAction::MoveTranscriptFocus(-1)
            ))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Transcript(
                TranscriptAction::MoveTranscriptFocus(1)
            ))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Transcript(
                TranscriptAction::FocusTranscriptFirst
            ))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Transcript(TranscriptAction::FocusTranscriptLast))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Transcript(TranscriptAction::OpenFocusedDetail))
        ));

        let delete = map_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE), &app);
        assert!(matches!(
            delete,
            KeyIntent::Action(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::CancelFocusedQueuedInput
            )))
        ));
    }

    #[test]
    fn agent_transcript_enter_without_focus_is_noop() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(enter, KeyIntent::Noop));
    }

    #[test]
    fn inline_execution_group_navigation_and_open_detail() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;
        app.selection.group_tool = Some(InlineToolSelection {
            group_id: 1,
            selected_tool: 0,
        });
        app.transcript
            .push(TranscriptItem::ExecutionGroup(ExecutionGroup {
                id: 1,
                finished_at: None,
                tools: vec![
                    ToolActivity {
                        id: "call-1".to_string(),
                        name: "bash".to_string(),
                        arguments: "{\"command\":\"echo hi\"}".to_string(),
                        delegated_model: None,
                        tool_result: None,
                        status: ToolStatus::Failed,
                        result: Some("ok".to_string()),
                        diff: None,
                        started_at: std::time::Instant::now(),
                        finished_at: Some(std::time::Instant::now()),
                        timing: Default::default(),
                    },
                    ToolActivity {
                        id: "call-2".to_string(),
                        name: "read".to_string(),
                        arguments: "{\"file_path\":\"a\"}".to_string(),
                        delegated_model: None,
                        tool_result: None,
                        status: ToolStatus::Succeeded,
                        result: Some("ok".to_string()),
                        diff: None,
                        started_at: std::time::Instant::now(),
                        finished_at: Some(std::time::Instant::now()),
                        timing: Default::default(),
                    },
                ],
            }));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::ExecutionGroup(
                ExecutionGroupAction::ExecutionGroupMoveSelection { delta: 1 }
            ))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::ExecutionGroup(
                ExecutionGroupAction::OpenSelectedExecutionGroupTool
            ))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::ExecutionGroup(
                ExecutionGroupAction::ClearExecutionGroupSelection
            ))
        ));
    }

    #[test]
    fn inline_execution_group_opens_diff_preview() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;
        app.selection.group_tool = Some(InlineToolSelection {
            group_id: 1,
            selected_tool: 0,
        });
        app.transcript
            .push(TranscriptItem::ExecutionGroup(ExecutionGroup {
                id: 1,
                finished_at: None,
                tools: vec![ToolActivity {
                    id: "call-1".to_string(),
                    name: "write".to_string(),
                    arguments: "{\"file_path\":\"a\"}".to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Running,
                    result: None,
                    diff: Some(Box::new(FileDiff {
                        path: "a".to_string(),
                        status: DiffStatus::Modified,
                        hunks: vec![],
                        truncated: false,
                        old_size: Some(0),
                        new_size: 1,
                        added_lines: 0,
                        removed_lines: 0,
                        additional_files: Box::default(),
                        net: None,
                    })),
                    started_at: std::time::Instant::now(),
                    finished_at: None,
                    timing: Default::default(),
                }],
            }));

        let preview = map_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &app);
        assert!(matches!(
            preview,
            KeyIntent::Action(AppAction::ExecutionGroup(
                ExecutionGroupAction::OpenSelectedExecutionGroupDiff
            ))
        ));
    }

    #[test]
    fn transcript_scroll_keys_still_scroll_when_not_in_inline_group_selection() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;

        let page_up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(-8)))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(8)))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Transcript(
                TranscriptAction::FocusTranscriptFirst
            ))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Transcript(TranscriptAction::FocusTranscriptLast))
        ));
    }

    #[test]
    fn shift_up_down_keep_transcript_text_selection() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Transcript(
                TranscriptAction::ExtendTranscriptCursor(-1)
            ))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Transcript(
                TranscriptAction::ExtendTranscriptCursor(1)
            ))
        ));
    }

    #[test]
    fn emacs_composer_shortcuts_are_scoped_to_input() {
        let mut app = input_app_with_text("hello");
        for (key, expected) in [('b', "left"), ('f', "right"), ('e', "end"), ('d', "delete")] {
            let event = KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
            let intent = map_key(event, &app);
            assert!(matches!(
                (expected, intent),
                (
                    "left",
                    KeyIntent::Action(AppAction::Input(InputAction::CursorLeft))
                ) | (
                    "right",
                    KeyIntent::Action(AppAction::Input(InputAction::CursorRight))
                ) | (
                    "end",
                    KeyIntent::Action(AppAction::Input(InputAction::CursorEnd))
                ) | (
                    "delete",
                    KeyIntent::Action(AppAction::Input(InputAction::DeleteForward))
                )
            ));
            app.focus = Focus::Transcript;
            assert!(!matches!(
                map_key(event, &app),
                KeyIntent::Action(
                    AppAction::Input(InputAction::CursorLeft)
                        | AppAction::Input(InputAction::CursorRight)
                        | AppAction::Input(InputAction::CursorEnd)
                        | AppAction::Input(InputAction::DeleteForward)
                )
            ));
            app.focus = Focus::Input;
        }
        assert!(matches!(
            map_key(
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                &app
            ),
            KeyIntent::Action(AppAction::Input(InputAction::ComposerSelectAll))
        ));
    }

    #[test]
    fn composer_undo_and_redo_shortcuts_map_in_input_focus() {
        let app = input_app_with_text("hello");

        let undo = map_key(
            KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
            &app,
        );
        let ctrl_y = map_key(
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
            &app,
        );
        let ctrl_shift_z = map_key(
            KeyEvent::new(
                KeyCode::Char('Z'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
            &app,
        );

        assert!(matches!(
            undo,
            KeyIntent::Action(AppAction::Input(InputAction::ComposerUndo))
        ));
        assert!(matches!(
            ctrl_y,
            KeyIntent::Action(AppAction::Input(InputAction::ComposerRedo))
        ));
        assert!(matches!(
            ctrl_shift_z,
            KeyIntent::Action(AppAction::Input(InputAction::ComposerRedo))
        ));
    }

    #[test]
    fn ctrl_c_cancels_when_selection_exists() {
        let mut app = input_app_with_text("hello");
        app.composer.set_selection(0, 5);

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &app,
        );

        assert!(matches!(intent, KeyIntent::CancelOrQuit));
    }

    #[test]
    fn ctrl_c_cancels_without_selection() {
        let app = input_app_with_text("hello");

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &app,
        );

        assert!(matches!(intent, KeyIntent::CancelOrQuit));
    }

    #[test]
    fn super_c_is_ignored_when_selection_exists() {
        let mut app = input_app_with_text("hello");
        app.composer.set_selection(0, 5);

        let intent = map_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER), &app);

        assert!(matches!(intent, KeyIntent::Noop));
    }

    #[test]
    fn ctrl_shift_c_is_ignored_for_copy() {
        let mut app = app();
        app.focus = Focus::Transcript;
        app.selection.transcript = Some(TranscriptSelection {
            anchor: TranscriptPosition {
                item: 0,
                grapheme: 0,
                width: 80,
            },
            caret: TranscriptPosition {
                item: 0,
                grapheme: 5,
                width: 80,
            },
        });

        let intent = map_key(
            KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
            &app,
        );

        assert!(matches!(intent, KeyIntent::Noop));
    }

    #[test]
    fn plan_view_transcript_focus_scrolls_chat() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Transcript;

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(1)))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(8)))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollTop))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollBottom))
        ));
    }

    #[test]
    fn ctrl_t_in_plan_view_cycles_focus_through_plan() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Input;

        // Input → Transcript
        let intent = map_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            &app,
        );
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Transcript)))
        ));
        app.focus = Focus::Transcript;

        // Transcript → Plan (only in plan view)
        let intent = map_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            &app,
        );
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Plan)))
        ));
        app.focus = Focus::Plan;

        // Plan → Input
        let intent = map_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            &app,
        );
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn ctrl_t_in_agent_view_skips_plan() {
        // In agent view the plan canvas doesn't exist, so the cycle
        // stays Input ↔ Transcript (regression guard).
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            &app,
        );
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn up_down_scroll_plan_when_plan_focused() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Plan;

        let intent = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollPlan(1)))
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollPlan(-1)))
        ));
    }

    #[test]
    fn alt_i_emits_implement_plan() {
        // Regression guard: with the keyboard enhancement flags pushed,
        // terminals deliver Alt+I as a single KeyEvent with the ALT
        // modifier. The keymap must map it to ImplementPlan.
        let app = app();
        let intent = map_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::ImplementPlan))
        ));
    }

    #[test]
    fn alt_t_emits_open_task_list() {
        let app = app();

        let intent = map_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(ModalAction::OpenTaskList))
        ));
    }

    #[test]
    fn task_list_modal_keys_drive_selection_detail_and_delete() {
        let mut app = app();
        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::TaskList {
                tasks: Vec::new(),
                cursor: 0,
            },
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::TaskListMove(1)))
        ));

        let page = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        ));

        let delete = map_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE), &app);
        assert!(matches!(
            delete,
            KeyIntent::Action(AppAction::Modal(ModalAction::TaskListDeleteSelected))
        ));
    }

    #[test]
    fn subtask_list_modal_keys_switch_panes_and_scroll_detail() {
        let mut app = app();
        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::SubtaskList {
                subtasks: Vec::new(),
                cursor: 0,
                pane: SubtaskListPane::List,
            },
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(1)))
        ));

        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(
            right,
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListSetPane(
                SubtaskListPane::Detail
            )))
        ));

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListTogglePane))
        ));

        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::SubtaskList {
                subtasks: Vec::new(),
                cursor: 0,
                pane: SubtaskListPane::Detail,
            },
        ));

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1)))
        ));

        let page = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        ));

        for code in [KeyCode::Char('m'), KeyCode::Char('d')] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(matches!(intent, KeyIntent::Noop));
        }

        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        assert!(matches!(
            left,
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListSetPane(
                SubtaskListPane::List
            )))
        ));
    }

    #[test]
    fn plan_picker_keys_search_open_and_delete() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanPicker {
                plans: vec![saved_plan(1, "Plan library")],
                query: String::new(),
                cursor: 0,
            },
        ));

        let input = map_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), &app);
        assert!(matches!(
            input,
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanPicker(
                crate::tui::event::PlanPickerAction::InputChar('p')
            )))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanPicker(
                crate::tui::event::PlanPickerAction::Submit
            )))
        ));

        let delete = map_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE), &app);
        assert!(matches!(
            delete,
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanPicker(
                crate::tui::event::PlanPickerAction::DeleteSelected
            )))
        ));
    }

    #[test]
    fn plan_open_choice_and_delete_confirm_keys_submit_typed_actions() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanOpenChoice {
                plan: saved_plan(1, "Plan library"),
                cursor: 0,
            },
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanOpenChoiceSubmit))
        ));

        app.modal = Some(ModalKind::Confirm(
            crate::tui::event::ConfirmModal::PlanDelete {
                plan: saved_plan(1, "Plan library"),
            },
        ));
        let confirm = map_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE), &app);
        assert!(matches!(
            confirm,
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanDeleteConfirmSubmit))
        ));
    }

    #[test]
    fn start_plan_choice_keys_submit_typed_actions() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::StartPlanChoice {
                modes: crate::tui::event::StartPlanMode::ALL,
                cursor: 0,
            },
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceSubmit))
        ));
        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceMove(1)))
        ));
    }

    #[test]
    fn picker_shortcuts_ignore_control_chords_and_repeated_actions() {
        let repeat = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        for key in [
            ctrl_a,
            repeat(KeyCode::Char('a')),
            repeat(KeyCode::Enter),
            repeat(KeyCode::Delete),
        ] {
            assert!(matches!(
                map_session_picker_key(key, false),
                KeyIntent::Noop
            ));
        }
        assert!(matches!(
            map_session_picker_key(ctrl_a, true),
            KeyIntent::Action(AppAction::Picker(PickerAction::SessionBrowse(
                crate::tui::session_picker::BrowserAction::Change(crate::tui::filter::Edit::Start)
            )))
        ));
        assert!(matches!(
            map_session_picker_key(repeat(KeyCode::Char('a')), true),
            KeyIntent::Action(_)
        ));
        assert!(matches!(
            map_session_picker_key(repeat(KeyCode::Down), false),
            KeyIntent::Action(_)
        ));

        let mut picker = crate::tui::app::ModelPickerState::default();
        assert!(matches!(
            map_model_picker_key(ctrl_a, &picker),
            KeyIntent::Noop
        ));
        assert!(matches!(
            map_model_picker_key(repeat(KeyCode::Char('a')), &picker),
            KeyIntent::Action(_)
        ));
        picker.active_pane = ModelPickerPane::Reasoning;
        for key in [ctrl_a, repeat(KeyCode::Char('a')), repeat(KeyCode::Enter)] {
            assert!(matches!(
                map_model_picker_key(key, &picker),
                KeyIntent::Noop
            ));
        }
    }

    #[test]
    fn session_picker_keys_resume_and_delete() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::SessionPicker(
                crate::tui::session_picker::SessionPicker::new(vec![session_summary(
                    1,
                    "Test session",
                )]),
            ),
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(PickerAction::SessionPickerSubmit))
        ));

        for key in [KeyCode::Delete, KeyCode::Backspace, KeyCode::Char('d')] {
            assert!(matches!(
                map_key(KeyEvent::new(key, KeyModifiers::NONE), &app),
                KeyIntent::Action(AppAction::Picker(PickerAction::SessionPickerDeleteSelected))
            ));
        }
    }

    #[test]
    fn session_picker_filters_the_same_rows_for_navigation_and_actions() {
        use crate::tui::event::PickerModal;
        use crate::tui::session_picker::SessionPicker;
        fn press(app: &mut AppState, code: KeyCode) {
            let KeyIntent::Action(action) = map_key(KeyEvent::new(code, KeyModifiers::NONE), app)
            else {
                panic!("unexpected key {code:?}");
            };
            app.reduce(action);
        }
        fn picker(app: &AppState) -> &SessionPicker {
            let Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) = &app.modal else {
                panic!("expected session picker");
            };
            picker
        }
        let mut app = app();
        let mut rows = (1..=40)
            .map(|id| session_summary(id, if id % 2 == 0 { "APQ work" } else { "Other" }))
            .collect::<Vec<_>>();
        rows[1].archived_at_ms = Some(42);
        rows[9].model = "Unique-Model".into();
        app.modal = Some(ModalKind::Picker(PickerModal::SessionPicker(
            SessionPicker::new(rows),
        )));
        for ch in "/apq".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(picker(&app).query.text, "apq");
        assert_eq!(picker(&app).rows().len(), 19);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(picker(&app).selected().unwrap().id.as_i64(), 20);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('z'));
        assert!(picker(&app).selected().is_none());
        press(&mut app, KeyCode::Esc);
        assert_eq!(picker(&app).selected().unwrap().id.as_i64(), 20);
        press(&mut app, KeyCode::Tab);
        assert_eq!(picker(&app).query.text, "apq");
        assert_eq!(picker(&app).selected().unwrap().id.as_i64(), 2);
        press(&mut app, KeyCode::Tab);
        for (query, expected) in [("unique", 10), ("#10", 10), ("#1", 1)] {
            press(&mut app, KeyCode::Char('/'));
            while !picker(&app).query.text.is_empty() {
                press(&mut app, KeyCode::Backspace);
            }
            for ch in query.chars() {
                press(&mut app, KeyCode::Char(ch));
            }
            press(&mut app, KeyCode::Enter);
            assert_eq!(picker(&app).rows().len(), 1);
            assert_eq!(picker(&app).selected().unwrap().id.as_i64(), expected);
        }
    }

    #[test]
    fn session_filter_edits_keep_navigation_and_cancel_independent() {
        let mut app = app();
        let sessions = vec![
            session_summary(1, "Release"),
            session_summary(2, "Release notes"),
        ];
        app.modal = Some(ModalKind::Picker(PickerModal::SessionPicker(
            crate::tui::session_picker::SessionPicker::new(sessions),
        )));
        let mut press = |code| {
            let KeyIntent::Action(action) = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app)
            else {
                panic!("unexpected key {code:?}")
            };
            app.reduce(action);
        };
        for ch in "/relase".chars() {
            press(KeyCode::Char(ch));
        }
        for _ in 0..3 {
            press(KeyCode::Left);
        }
        press(KeyCode::Char('e'));
        press(KeyCode::Down);
        press(KeyCode::Right);
        press(KeyCode::Enter);
        press(KeyCode::Char('/'));
        press(KeyCode::Left);
        press(KeyCode::Delete);
        press(KeyCode::Esc);
        let Some(ModalKind::Picker(PickerModal::SessionPicker(picker))) = app.modal else {
            panic!("expected sessions")
        };
        assert!(!picker.editing());
        assert_eq!(picker.query.text, "release");
        assert_eq!(picker.selected().unwrap().id.as_i64(), 2);
    }

    #[test]
    fn command_notices_saved_search_treats_q_as_text_and_never_submits_a_pasted_command() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(DetailModal::SavedSearch(
            Default::default(),
        )));
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(
            map_key(key(KeyCode::Enter), &app),
            KeyIntent::Noop
        ));
        let KeyIntent::Action(action) = map_key(key(KeyCode::Char('q')), &app) else {
            panic!("expected query edit");
        };
        app.reduce(action);
        app.reduce(AppAction::Modal(ModalAction::EditSavedSearch(
            crate::tui::filter::Edit::Paste("uery\n/quit".into()),
        )));
        assert!(
            matches!(&app.modal, Some(ModalKind::Detail(DetailModal::SavedSearch(query))) if query.text == "query")
        );
        assert!(app.input().is_empty());
        assert!(matches!(
            map_key(key(KeyCode::Enter), &app),
            KeyIntent::Action(AppAction::Effect(
                crate::tui::event::EffectAction::SubmitSavedSearch
            ))
        ));
        assert!(matches!(
            map_key(key(KeyCode::Esc), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn command_filter_paste_stops_at_newline_and_caret_motion_keeps_selection() {
        use crate::tui::filter::Edit;
        let mut app = app();
        app.modal = Some(ModalKind::Detail(DetailModal::CommandHelp));
        let edit = |app: &mut AppState, change| {
            app.reduce(AppAction::Modal(ModalAction::FilterHelp(change)))
        };
        edit(&mut app, Edit::Paste("moels".into()));
        app.modal_ui.help_cursor = Some(1);
        for _ in 0..3 {
            edit(&mut app, Edit::Left);
        }
        assert_eq!(app.modal_ui.help_cursor, Some(1));
        edit(&mut app, Edit::Paste("d\n/quit".into()));
        assert_eq!(app.modal_ui.help_filter.parts(), ("mod", "els"));
        assert_eq!(app.modal_ui.help_cursor, Some(0));
        assert!(app.input().is_empty());
    }

    #[test]
    fn destructive_prompts_ignore_chords_and_repeats() {
        let mut app = app();
        for modal in [
            ModalKind::Confirm(crate::tui::event::ConfirmModal::SessionDelete {
                session: Box::new(session_summary(1, "Test session")),
            }),
            ModalKind::Picker(PickerModal::History(crate::tui::event::HistoryPicker {
                confirming: true,
                ..Default::default()
            })),
        ] {
            app.modal = Some(modal);
            for code in [KeyCode::Char('y'), KeyCode::Enter] {
                for key in [
                    KeyEvent::new(code, KeyModifiers::CONTROL),
                    KeyEvent::new(code, KeyModifiers::ALT),
                    KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat),
                ] {
                    assert!(matches!(map_key(key, &app), KeyIntent::Noop), "{key:?}");
                }
            }
        }
    }

    #[test]
    fn history_confirmation_requires_y_and_locks_navigation() {
        use crate::tui::event::{HistoryAction, HistoryPicker, PickerModal};
        let mut app = app();
        app.modal = Some(ModalKind::Picker(PickerModal::History(HistoryPicker {
            confirming: true,
            ..Default::default()
        })));
        let key = |code| map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
        for code in [KeyCode::Enter, KeyCode::Down, KeyCode::Delete] {
            assert!(matches!(key(code), KeyIntent::Noop));
        }
        assert!(matches!(
            key(KeyCode::Char('y')),
            KeyIntent::Action(AppAction::Picker(PickerAction::History(
                HistoryAction::Confirm
            )))
        ));
        assert!(matches!(
            key(KeyCode::Esc),
            KeyIntent::Action(AppAction::Picker(PickerAction::History(
                HistoryAction::Back
            )))
        ));
    }

    #[test]
    fn session_delete_confirm_keys_submit_or_cancel() {
        let mut app = app();
        app.modal = Some(ModalKind::Confirm(
            crate::tui::event::ConfirmModal::SessionDelete {
                session: Box::new(session_summary(1, "Test session")),
            },
        ));

        for code in [KeyCode::Char('y'), KeyCode::Char('Y'), KeyCode::Enter] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(
                matches!(
                    intent,
                    KeyIntent::Action(AppAction::Picker(PickerAction::SessionDeleteConfirmSubmit))
                ),
                "{code:?} should confirm"
            );
        }
        for code in [
            KeyCode::Char('n'),
            KeyCode::Char('N'),
            KeyCode::Char('q'),
            KeyCode::Char('Q'),
            KeyCode::Esc,
        ] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(
                matches!(
                    intent,
                    KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
                ),
                "{code:?} should cancel"
            );
        }
    }

    #[test]
    fn agent_delete_confirm_matches_plan_confirm_key_set() {
        // All confirm dialogs speak the same dialect: Enter/y/Y confirm,
        // Esc/n/N cancel, q/Q mirrors Esc.
        let mut app = app();
        app.modal = Some(ModalKind::Confirm(
            crate::tui::event::ConfirmModal::AgentDelete {
                name: "explorer".to_string(),
                path: std::path::PathBuf::from(".bonsai/agents/explorer.md"),
            },
        ));

        for code in [KeyCode::Char('y'), KeyCode::Char('Y'), KeyCode::Enter] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(
                matches!(
                    intent,
                    KeyIntent::Action(AppAction::Effect(EffectAction::AgentDeleteConfirmSubmit))
                ),
                "{code:?} should confirm"
            );
        }
        for code in [
            KeyCode::Char('n'),
            KeyCode::Char('N'),
            KeyCode::Char('q'),
            KeyCode::Char('Q'),
            KeyCode::Esc,
        ] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(
                matches!(
                    intent,
                    KeyIntent::Action(AppAction::Effect(EffectAction::AgentDeleteConfirmCancel))
                ),
                "{code:?} should cancel"
            );
        }
    }

    #[test]
    fn model_picker_page_keys_move_by_page() {
        // The largest list in the app pages like every other picker.
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: Vec::new(),
            },
        ));

        let up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::Move(-8)
            )))
        ));
        let down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::Move(8)
            )))
        ));
    }

    #[test]
    fn legacy_escape_i_does_not_emit_implement_plan() {
        // Documents the legacy VT100 path on terminals that don't speak
        // the keyboard protocol: crossterm surfaces `ESC i` as two
        // separate events with no ALT modifier. The first is a plain Esc
        // (Noop on empty input); the second is a plain `i` that the
        // input arm absorbs. The fix is at the terminal layer
        // (PushKeyboardEnhancementFlags in run.rs); this test pins the
        // legacy behaviour so a regression in the keymap that ate the
        // first ESC into ClearInput would surface.
        let app = input_app_with_text("");

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(esc, KeyIntent::Noop));

        let i = map_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE), &app);
        assert!(matches!(i, KeyIntent::Insert('i')));
    }

    #[test]
    fn home_end_in_plan_focus_set_plan_scroll() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Plan;

        let intent = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetPlanScroll(u16::MAX)))
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetPlanScroll(0)))
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetPlanScroll(0)))
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE), &app);
        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetPlanScroll(u16::MAX)))
        ));
    }

    #[test]
    fn completion_popover_cycles_and_dismisses() {
        let app = input_app_with_text("/he");
        assert!(app.completion.active, "typing /he should open completion");

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(1)))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Input(InputAction::CompletionDismiss))
        ));
    }

    #[test]
    fn completion_page_keys_move_by_popover_chunk() {
        let app = input_app_with_text("/");
        assert!(app.completion.active, "typing / should open completion");

        let page_up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_up,
            KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(-5)))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Input(InputAction::CompletionMove(5)))
        ));
    }

    #[test]
    fn enter_submits_exact_model_shortcut_command_with_completion_open() {
        let mut app = input_app_with_text("/c");
        app.completion.active = true;
        app.completion.cursor = 0;
        app.completion.candidates = vec![CompletionCandidate::Command {
            label: "/clear".to_string(),
            description: "Clear conversation".to_string(),
        }];

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(enter, KeyIntent::Submit));
    }

    #[test]
    fn tab_accepts_selected_command_completion_without_submitting() {
        let mut app = input_app_with_text("/per");
        select_command_completion(&mut app, "/perf");

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement))) if replacement == "/perf"
        ));
    }

    #[test]
    fn tab_accepts_authorize_command_with_space_and_keeps_provider_completion() {
        let mut app = input_app_with_provider_choices("/au");
        select_command_completion(&mut app, "/authorize");

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        let KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement))) = tab
        else {
            panic!("expected Tab to accept /authorize into the composer");
        };
        assert_eq!(replacement, "/authorize ");

        app.reduce(AppAction::Input(InputAction::CompleteInputTo(replacement)));

        assert!(
            app.completion.active,
            "provider argument completion should stay open"
        );
        assert!(app.completion.candidates.iter().any(|candidate| matches!(
            candidate,
            CompletionCandidate::Provider { id, display }
                if id == "opencode" && display == "OpenCode Go"
        )));
    }

    /// Regression: the trailing-space list used to be hardcoded and drifted —
    /// `/self-review` was missing, so accepting it and pressing Enter ran the
    /// bare status form instead of offering its modes.
    #[test]
    fn tab_accepts_self_review_with_space_and_offers_its_modes() {
        let mut app = input_app_with_text("/self");
        select_command_completion(&mut app, "/self-review");

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        let KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement))) = tab
        else {
            panic!("expected Tab to accept /self-review into the composer");
        };
        assert_eq!(replacement, "/self-review ");

        app.reduce(AppAction::Input(InputAction::CompleteInputTo(replacement)));

        assert!(
            app.completion.active,
            "self-review mode completion should open"
        );
        assert!(app.completion.candidates.iter().any(|candidate| matches!(
            candidate,
            CompletionCandidate::Argument { label, .. } if label == "on"
        )));
    }

    /// Every command whose argument popover exists must complete with the
    /// trailing space that lets it open — pinned to the registry usage hints
    /// so the two surfaces cannot drift apart again.
    #[test]
    fn every_command_with_a_usage_hint_completes_with_a_trailing_space() {
        for command in crate::commands::COMMANDS {
            let replacement = super::completion::command_tab_replacement(command.name);
            assert_eq!(
                replacement.ends_with(' '),
                command.usage_hint.is_some(),
                "{}: trailing space must track its usage hint",
                command.name
            );
        }
    }

    #[test]
    fn tab_accepts_sandbox_command_with_space_and_keeps_option_completion() {
        let mut app = input_app_with_text("/sand");
        select_command_completion(&mut app, "/sandbox");

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        let KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement))) = tab
        else {
            panic!("expected Tab to accept /sandbox into the composer");
        };
        assert_eq!(replacement, "/sandbox ");

        app.reduce(AppAction::Input(InputAction::CompleteInputTo(replacement)));

        assert!(
            app.completion.active,
            "sandbox option completion should stay open"
        );
        assert!(app.completion.candidates.iter().any(|candidate| matches!(
            candidate,
            CompletionCandidate::Argument { label, detail, replacement }
                if label == "status" && detail == "option" && replacement == "/sandbox status"
        )));
    }

    #[test]
    fn enter_submits_selected_command_completion() {
        let mut app = input_app_with_text("/au");
        select_command_completion(&mut app, "/autonomy");

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(
            enter,
            KeyIntent::SubmitReplacement(replacement) if replacement == "/autonomy"
        ));
    }

    #[test]
    fn enter_submits_fully_typed_command_over_drifted_highlight() {
        // Typing an exact command name must run that command even when the
        // completion cursor sits on another candidate — cursor-follow across
        // refinement can leave the highlight on a description match ("bonsai"
        // appears in several command descriptions, so /bonsai reliably shows
        // this drift).
        let mut app = input_app_with_text("/bonsai");
        assert!(app.completion.active, "typing /bonsai opens completion");
        if let Some(other) = app.completion.candidates.iter().position(|candidate| {
            !matches!(
                candidate,
                CompletionCandidate::Command { label, .. } if label == "/bonsai"
            )
        }) {
            app.completion.cursor = other;
        }

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(
            matches!(enter, KeyIntent::Submit),
            "exact command should submit as typed, got {enter:?}"
        );
    }

    #[test]
    fn enter_submits_selected_authorize_command_without_trailing_space() {
        let mut app = input_app_with_provider_choices("/au");
        select_command_completion(&mut app, "/authorize");

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(
            enter,
            KeyIntent::SubmitReplacement(replacement) if replacement == "/authorize"
        ));
    }

    #[test]
    fn enter_submits_authorize_provider_picker() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::AuthorizeProviderPicker {
                offset: Default::default(),
                providers: vec![ProviderOption {
                    provider_id: "opencode".to_string(),
                    provider_label: "OpenCode Go".to_string(),
                    authorized: false,
                    current: false,
                    uses_endpoint_auth_form: false,
                }],
                query: String::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(
                PickerAction::AuthorizeProviderPickerSubmit
            ))
        ));
    }

    #[test]
    fn authorize_provider_picker_letters_type_into_filter() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::AuthorizeProviderPicker {
                offset: Default::default(),
                providers: Vec::new(),
                query: String::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        // `q` no longer closes — it types, like the plan/model pickers.
        let typed = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);
        assert!(matches!(
            typed,
            KeyIntent::Action(AppAction::Picker(
                PickerAction::AuthorizeProviderPickerInputChar('q')
            ))
        ));
        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn enter_submits_unauthorize_provider_picker() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::UnauthorizeProviderPicker {
                offset: Default::default(),
                providers: vec![ProviderOption {
                    provider_id: "opencode".to_string(),
                    provider_label: "OpenCode Go".to_string(),
                    authorized: true,
                    current: true,
                    uses_endpoint_auth_form: false,
                }],
                query: String::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(
                PickerAction::UnauthorizeProviderPickerSubmit
            ))
        ));
    }

    #[test]
    fn unauthorize_provider_picker_letters_type_into_filter() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::UnauthorizeProviderPicker {
                offset: Default::default(),
                providers: Vec::new(),
                query: String::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        // `q` types into the filter, mirroring the authorize picker.
        let typed = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);
        assert!(matches!(
            typed,
            KeyIntent::Action(AppAction::Picker(
                PickerAction::UnauthorizeProviderPickerInputChar('q')
            ))
        ));
        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn unauthorize_confirm_keys_submit_or_close() {
        let mut app = app();
        app.modal = Some(ModalKind::Confirm(
            crate::tui::event::ConfirmModal::Unauthorize {
                provider_id: "opencode".to_string(),
                display_name: "OpenCode Go".to_string(),
            },
        ));
        app.focus = Focus::Modal;

        for code in [KeyCode::Enter, KeyCode::Char('y'), KeyCode::Char('Y')] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(matches!(
                intent,
                KeyIntent::Action(AppAction::Picker(PickerAction::UnauthorizeConfirmSubmit))
            ));
        }
        for code in [
            KeyCode::Esc,
            KeyCode::Char('n'),
            KeyCode::Char('N'),
            KeyCode::Char('q'),
        ] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(matches!(
                intent,
                KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
            ));
        }
    }

    #[test]
    fn provider_manager_slash_toggles_search_mode_routing() {
        use crate::commands::inventory::{ProviderEntry, ProviderOrigin};
        let manager = |filter: &str, searching: bool| {
            Some(ModalKind::Manager(
                crate::tui::event::ManagerModal::ProviderManager {
                    offset: Default::default(),
                    rows: vec![ProviderEntry {
                        connection_id: "qwencloud".to_string(),
                        display_name: "Qwen Cloud API".to_string(),
                        origin: ProviderOrigin::BuiltIn,
                        enabled: true,
                        authorized: false,
                        current: false,
                        model_count: 0,
                        discovery: crate::model_catalog::DiscoveryKind::Generic,
                        base_url: String::new(),
                        credential_label: None,
                        auth_hint: None,
                    }],
                    filter: filter.to_string(),
                    searching,
                    cursor: 0,
                },
            ))
        };
        let mut app = app();
        app.focus = Focus::Modal;

        // Idle: `d` is the delete shortcut, `/` begins search.
        app.modal = manager("", false);
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::ProviderManager(
                crate::tui::event::ProviderManagerAction::Remove
            )))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::ProviderManager(
                crate::tui::event::ProviderManagerAction::BeginSearch
            )))
        ));

        // Searching: the same `d` now types into the filter; Esc leaves search.
        app.modal = manager("", true);
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::ProviderManager(
                crate::tui::event::ProviderManagerAction::SearchChar('d')
            )))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::ProviderManager(
                crate::tui::event::ProviderManagerAction::SearchExit
            )))
        ));

        // Filter applied but not typing: Esc clears it before closing.
        app.modal = manager("qwen", false);
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::ProviderManager(
                crate::tui::event::ProviderManagerAction::ClearFilter
            )))
        ));
    }

    #[test]
    fn live_settings_require_fresh_presses_but_navigation_repeats() {
        let mut app = app();
        for modal in [
            ModalKind::Manager(ManagerModal::Settings {
                rows: vec![],
                cursor: 0,
            }),
            ModalKind::Manager(ManagerModal::SandboxStatus { cursor: 0 }),
            ModalKind::Picker(PickerModal::ModePicker {
                rows: vec![],
                cursor: 0,
            }),
        ] {
            app.modal = Some(modal);
            let held =
                |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
            assert!(matches!(
                map_key(held(KeyCode::Down), &app),
                KeyIntent::Action(_)
            ));
            for code in [KeyCode::Left, KeyCode::Right] {
                assert!(matches!(map_key(held(code), &app), KeyIntent::Noop));
                assert!(matches!(
                    map_key(KeyEvent::new(code, KeyModifiers::CONTROL), &app),
                    KeyIntent::Noop
                ));
                assert!(matches!(
                    map_key(KeyEvent::new(code, KeyModifiers::NONE), &app),
                    KeyIntent::Action(_)
                ));
            }
        }
    }

    #[test]
    fn permissions_manager_slash_toggles_search_mode_routing() {
        use crate::tui::permissions_manager::{PermissionRuleRow, RuleLane};
        let manager = |filter: &str, searching: bool| {
            Some(ModalKind::Manager(
                crate::tui::event::ManagerModal::PermissionsManager {
                    rows: vec![PermissionRuleRow {
                        lane: RuleLane::Bash,
                        source: crate::permissions::RuleSource::Project,
                        pattern: "make *".to_string(),
                        permission: crate::permissions::Permission::Allow,
                        id: Some(1),
                    }],
                    filter: filter.to_string(),
                    searching,
                    cursor: 0,
                },
            ))
        };
        let mut app = app();
        app.focus = Focus::Modal;

        let held_d =
            KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        app.modal = manager("make", false);
        for key in [
            held_d,
            ctrl_d,
            KeyEvent::new_with_kind(KeyCode::Delete, KeyModifiers::NONE, KeyEventKind::Repeat),
        ] {
            assert!(matches!(map_key(key, &app), KeyIntent::Noop));
        }
        app.modal = manager("make", true);
        assert!(matches!(map_key(ctrl_d, &app), KeyIntent::Noop));
        assert!(matches!(
            map_key(held_d, &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::SearchChar('d')
            )))
        ));

        // Idle: `d` deletes the selected rule, `/` begins search.
        app.modal = manager("", false);
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::SHIFT), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::BeginSearch
            )))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::Delete
            )))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::BeginSearch
            )))
        ));

        // Searching: the same `d` now types into the filter; Esc leaves search.
        app.modal = manager("", true);
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::SearchChar('d')
            )))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::SearchExit
            )))
        ));

        // Filter applied but not typing: Esc clears it before closing.
        app.modal = manager("make", false);
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(
                crate::tui::event::PermissionsManagerAction::ClearFilter
            )))
        ));
    }

    #[test]
    fn local_model_wizard_keys_route_to_wizard_actions() {
        let mut app = app();
        app.modal = Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::LocalModelWizard {
                state: Box::default(),
            },
        ));
        app.focus = Focus::Modal;

        let typed = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);
        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        let space = map_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), &app);

        assert!(matches!(
            typed,
            KeyIntent::Action(AppAction::Picker(PickerAction::LocalModelWizard(
                crate::tui::event::LocalModelWizardAction::InputChar('q')
            )))
        ));
        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Picker(PickerAction::LocalModelWizard(
                crate::tui::event::LocalModelWizardAction::MoveField(1)
            )))
        ));
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Picker(PickerAction::LocalModelWizard(
                crate::tui::event::LocalModelWizardAction::Submit
            )))
        ));
        assert!(matches!(
            space,
            KeyIntent::Action(AppAction::Picker(PickerAction::LocalModelWizard(
                crate::tui::event::LocalModelWizardAction::Toggle
            )))
        ));
    }

    #[test]
    fn tab_accepts_selected_provider_completion_with_id() {
        let mut app = input_app_with_provider_choices("/authorize ");
        select_provider_completion(&mut app, "opencode");

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement)))
                if replacement == "/authorize opencode"
        ));
    }

    #[test]
    fn tab_accepts_model_completion_with_id() {
        let mut app = input_app_with_text("/model ");
        app.choices.cached_model_choices = vec![ModelOption {
            provider_id: "opencode".to_string(),
            connection_id: "opencode".to_string(),
            provider_label: "OpenCode Go".to_string(),
            model_id: Some("opencode/qwen3.7-max".to_string()),
            model: "qwen3.7-max".to_string(),
            display_name: "qwen3.7-max".to_string(),
            reasoning: ReasoningSelection::default(),
            recommended_reasoning: None,
            discouraged_reasoning: Vec::new(),
            supported_reasoning: Vec::new(),
            shortcut_bindings: Vec::new(),
            parameter_preview: "default parameters".to_string(),
            pricing: None,
            context_window: None,
            sizes: Default::default(),
            features: Vec::new(),
            metadata_sources: crate::model_catalog::ResolvedModelMetadataSources::default(),
            catalog_drift: Vec::new(),
            unverified: false,
        }];
        app.reduce(AppAction::Input(InputAction::InputChar('q')));

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Input(InputAction::CompleteInputTo(replacement)))
                if replacement == "/model opencode:qwen3.7-max"
        ));
    }

    #[test]
    fn enter_submits_when_selected_completion_matches_input() {
        let app = input_app_with_text("/copy");
        assert!(
            app.completion.active,
            "exact command should keep completion open"
        );

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        // A fully-typed command submits as typed (KeyIntent::Submit), which
        // the Submit arm reads back from the composer — same outcome as the
        // old SubmitReplacement path, but immune to highlight drift.
        assert!(matches!(enter, KeyIntent::Submit), "got {enter:?}");
    }

    #[test]
    fn enter_accepts_selected_path_completion_when_it_changes_token() {
        let mut app = input_app_with_text("read @src/ma");
        let start = app.input().find('@').expect("test input has mention");
        let end = app.input().len();
        set_path_completion(&mut app, "src/main.rs", start, end);

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Input(InputAction::CompleteInputRange { start: actual_start, end: actual_end, replacement }))
                if actual_start == start && actual_end == end && replacement == "@src/main.rs"
        ));
    }

    #[test]
    fn enter_submits_when_selected_path_completion_matches_token() {
        let mut app = input_app_with_text("read @src/main.rs");
        let start = app.input().find('@').expect("test input has mention");
        let end = app.input().len();
        set_path_completion(&mut app, "src/main.rs", start, end);

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(enter, KeyIntent::Submit));
    }

    #[test]
    fn esc_clears_input_when_no_completion_is_open() {
        let app = input_app_with_text("plain text");

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Input(InputAction::ClearInput))
        ));
    }

    #[test]
    fn esc_hints_how_to_stop_only_while_running() {
        let mut app = input_app_with_text("");
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        for state in [TaskState::Idle, TaskState::Cancelling, TaskState::Command] {
            app.task_state = state;
            assert!(matches!(map_key(esc, &app), KeyIntent::Noop));
        }
        app.task_state = TaskState::Running;
        let repeat =
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert!(matches!(map_key(repeat, &app), KeyIntent::Noop));
        assert!(matches!(map_key(esc, &app), KeyIntent::StopHint));
    }

    #[test]
    fn esc_hints_only_after_popups_and_vim_insert_mode_are_done() {
        let mut app = input_app_with_text("/he");
        app.task_state = TaskState::Running;
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert!(matches!(
            map_key(esc, &app),
            KeyIntent::Action(AppAction::Input(InputAction::CompletionDismiss))
        ));
        app.modal = Some(ModalKind::Detail(DetailModal::CommandHelp));
        assert!(matches!(
            map_key(esc, &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));

        let mut app = input_app_with_text("private draft");
        app.task_state = TaskState::Running;
        app.composer.set_vim(true);
        let KeyIntent::Action(action) = map_key(esc, &app) else {
            panic!("Esc must leave Vim insert mode first")
        };
        app.reduce(action);
        assert_eq!(app.composer.vim_mode(), Some(VimMode::Normal));
        assert!(matches!(map_key(esc, &app), KeyIntent::StopHint));
        assert_eq!(app.input(), "private draft");
    }

    #[test]
    fn esc_clears_unsent_draft_while_agent_runs_without_queued_message() {
        let mut app = input_app_with_text("keep this draft");
        app.task_state = crate::tui::event::TaskState::Running;

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Input(InputAction::ClearInput))
        ));
    }

    #[test]
    fn esc_requests_steer_while_agent_runs_with_queued_message() {
        let mut app = input_app_with_text("queued correction");
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::QueueNextInput {
                id: 1,
                text: "queued correction".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: crate::agent::AgentMode::Coding,
            },
        )));
        app.task_state = crate::tui::event::TaskState::Running;

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(intent, KeyIntent::Steer));
        for pane in [Focus::Todo, Focus::Plan] {
            app.focus = pane;
            let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
            let KeyIntent::Action(action) = map_key(esc, &app) else {
                panic!("Esc must leave {pane:?} without steering");
            };
            app.reduce(action);
            assert_eq!(app.focus, Focus::Input);
            let repeat =
                KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat);
            assert!(matches!(map_key(repeat, &app), KeyIntent::Noop));
            assert!(app.last_queued_input().is_some());
        }
        app.focus = Focus::Transcript;
        app.selection.transcript_focus = Some(0);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let KeyIntent::Action(action) = map_key(esc, &app) else {
            panic!("Esc must clear the row first")
        };
        app.reduce(action);
        assert!(!app.has_copyable_selection());
        assert!(app.last_queued_input().is_some());
        assert!(matches!(map_key(esc, &app), KeyIntent::Steer));
    }

    #[test]
    fn esc_stops_a_shell_command_before_clearing_the_draft() {
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let mut app = input_app_with_text("next message");
        app.task_state = crate::tui::event::TaskState::Shell;
        assert!(matches!(map_key(esc, &app), KeyIntent::StopShell));
        app.focus = Focus::Transcript;
        assert!(matches!(map_key(esc, &app), KeyIntent::StopShell));
        // The sidebar keeps its own Esc.
        app.focus = Focus::Todo;
        assert!(!matches!(map_key(esc, &app), KeyIntent::StopShell));
    }

    #[test]
    fn enter_submits_draft_for_running_state_queue() {
        let mut app = input_app_with_text("follow up later");
        app.task_state = crate::tui::event::TaskState::Running;

        let intent = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(intent, KeyIntent::Submit));
    }

    #[test]
    fn tab_keeps_cycling_focus_while_agent_runs() {
        let mut app = input_app_with_text("follow up later");
        app.task_state = crate::tui::event::TaskState::Running;

        let intent = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Transcript)))
        ));
    }

    #[test]
    fn every_global_chord_is_bound_in_every_pane() {
        for focus in [Focus::Input, Focus::Transcript, Focus::Todo, Focus::Plan] {
            let mut app = app();
            app.focus = focus;
            for chord in GLOBAL_CHORDS {
                for code in chord.codes {
                    let intent = map_key(KeyEvent::new(*code, chord.modifiers), &app);
                    assert!(
                        !matches!(intent, KeyIntent::Noop | KeyIntent::Insert(_)),
                        "{} unbound with {focus:?} focus",
                        chord.label
                    );
                }
            }
        }
    }

    #[test]
    fn global_chord_labels_are_unique() {
        let mut labels: Vec<_> = GLOBAL_CHORDS.iter().map(|chord| chord.label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), GLOBAL_CHORDS.len());
    }

    #[test]
    fn esc_in_agent_view_transcript_focus_returns_to_input() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn esc_in_agent_view_transcript_focus_with_focused_item_returns_to_input() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Transcript;
        app.selection.transcript_focus = Some(0);

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn esc_in_agent_view_todo_focus_returns_to_input() {
        let mut app = app();
        app.view = View::Agent;
        app.focus = Focus::Todo;

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn esc_in_plan_view_transcript_focus_still_clears_transcript_focus() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Transcript;
        app.selection.transcript_focus = Some(0);

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn esc_in_plan_view_plan_focus_returns_to_input() {
        let mut app = app();
        app.view = View::Plan;
        app.focus = Focus::Plan;

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Core(CoreAction::SetFocus(Focus::Input)))
        ));
    }

    #[test]
    fn left_right_browse_phases_only_when_phased() {
        let mut app = app();
        app.focus = Focus::Todo;

        // No phases: Left/Right are inert on the todo card.
        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        assert!(matches!(left, KeyIntent::Noop), "{left:?}");
        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(right, KeyIntent::Noop), "{right:?}");

        // Two phases: Left/Right browse phases.
        app.plan = crate::plan::PlanDoc {
            phases: vec![
                crate::plan::PlanPhase {
                    name: "a".to_string(),
                    tasks: Vec::new(),
                },
                crate::plan::PlanPhase {
                    name: "b".to_string(),
                    tasks: Vec::new(),
                },
            ],
            ..Default::default()
        };
        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        assert!(
            matches!(
                left,
                KeyIntent::Action(AppAction::Scroll(ScrollAction::MoveTodoPhase(-1)))
            ),
            "{left:?}"
        );
        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(
            matches!(
                right,
                KeyIntent::Action(AppAction::Scroll(ScrollAction::MoveTodoPhase(1)))
            ),
            "{right:?}"
        );
    }

    #[test]
    fn typing_at_a_question_fills_the_draft_and_does_not_answer() {
        let mut app = app();
        let option = |label: &str| QuestionOption::new(label, "");
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id: 1,
                prompt: "Trust?".to_string(),
                header: None,
                origin: None,
                options: vec![option("Trust"), option("Restrict")],
                selected: vec![false; 2],
                cursor: 0,
                multiple: false,
            }),
            crate::tui::app::ModalReturn::Input,
        );
        let press = |app: &mut AppState, code: KeyCode| {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), app);
            match intent {
                KeyIntent::Insert(ch) => app.reduce(AppAction::Input(InputAction::InputChar(ch))),
                KeyIntent::Action(ref action @ AppAction::Input(_)) => app.reduce(action.clone()),
                _ => {}
            }
            intent
        };
        for ch in "fix a quick bugs".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Backspace);
        assert!(matches!(press(&mut app, KeyCode::Enter), KeyIntent::Noop));
        assert!(app.modal.is_some());
        assert_eq!(app.input(), "fix a quick bug");

        // Choosing with the arrows is deliberate, so Enter answers again.
        app.reduce(AppAction::Modal(ModalAction::QuestionMove(-1)));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            KeyIntent::Action(AppAction::Modal(ModalAction::QuestionSubmit))
        ));
        app.dismiss_modal();
        assert_eq!(app.input(), "fix a quick bug");
        assert!(!app.modal_ui.typed_at_question);
    }

    #[test]
    fn a_question_without_options_takes_typed_text() {
        let mut app = app();
        let open = |app: &mut AppState, request_id: u64| {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
                    reveal_cursor: false,
                    request_id,
                    prompt: "Which branch?".to_string(),
                    header: None,
                    origin: None,
                    options: Vec::new(),
                    selected: Vec::new(),
                    cursor: 0,
                    multiple: false,
                }),
                crate::tui::app::ModalReturn::Input,
            );
        };
        let press = |app: &mut AppState, code: KeyCode| {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), app);
            if let KeyIntent::Action(ref action) = intent {
                app.reduce(action.clone());
            }
            intent
        };
        open(&mut app, 1);
        // `q` and Space are text here, not cancel and toggle.
        for ch in "quick fix".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.modal_ui.question_answer.1.text, "quick fix");
        assert_eq!(app.input(), "", "the message box stays untouched");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            KeyIntent::Action(AppAction::Modal(ModalAction::QuestionSubmit))
        ));

        // Hiding keeps the text for the same question only.
        press(&mut app, KeyCode::Tab);
        assert!(app.modal.is_none());
        open(&mut app, 1);
        assert_eq!(app.modal_ui.question_answer.1.text, "quick fix");
        assert!(matches!(
            press(&mut app, KeyCode::Esc),
            KeyIntent::Action(AppAction::Modal(ModalAction::QuestionCancel))
        ));
        open(&mut app, 2);
        assert_eq!(app.modal_ui.question_answer.1.text, "");
    }

    #[test]
    fn esc_cancels_question_prompt() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id: 1,
                prompt: "pick".to_string(),
                header: None,
                options: vec![QuestionOption {
                    label: "Yes".to_string(),
                    description: String::new(),
                    preselected: false,
                }],
                multiple: false,
                origin: None,
                cursor: 0,
                selected: vec![false],
            },
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(ModalAction::QuestionCancel))
        ));
    }

    #[test]
    fn page_up_down_in_composer_scroll_instead_of_transcript() {
        let app = input_app_with_text("a multiline\ndraft message\nspanning a few\nrows");

        let up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ComposerPage(-1)))
        ));

        let down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ComposerPage(1)))
        ));
    }

    #[test]
    fn typing_outside_the_composer_goes_to_the_composer() {
        for focus in [Focus::Transcript, Focus::Todo, Focus::Plan] {
            let mut app = app();
            app.focus = focus;
            let typed = map_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), &app);
            assert!(
                matches!(typed, KeyIntent::Insert('n')),
                "{focus:?}: {typed:?}"
            );
            let shifted = map_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT), &app);
            assert!(matches!(shifted, KeyIntent::Insert('N')), "{focus:?}");
            // Ctrl chords and pane bindings are not text.
            let ctrl = map_key(
                KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
                &app,
            );
            assert!(matches!(ctrl, KeyIntent::Noop), "{focus:?}: {ctrl:?}");
            let top = map_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), &app);
            assert!(
                !matches!(top, KeyIntent::Insert(_)),
                "{focus:?}: g stays bound"
            );
        }
    }

    #[test]
    fn shift_page_in_composer_extends_selection() {
        let app = input_app_with_text("a multiline\ndraft message\nspanning a few\nrows");

        let up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ExtendComposerByPage(-1)))
        ));

        let down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::SHIFT), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ExtendComposerByPage(1)))
        ));
    }

    #[test]
    fn ctrl_home_scrolls_composer_ctrl_end_jumps_transcript() {
        let app = input_app_with_text("a multiline\ndraft message\nspanning a few\nrows");

        // Ctrl+Home still scrolls the composer's draft overflow to the top.
        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetComposerScroll(0)))
        ));

        // Ctrl+End is now a global jump-to-latest for the transcript, so it
        // fires even from the composer (where plain End edits the draft).
        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollBottom))
        ));
    }

    #[test]
    fn ctrl_end_jumps_transcript_from_any_focus() {
        for focus in [Focus::Input, Focus::Transcript, Focus::Todo, Focus::Plan] {
            let mut app = app();
            app.focus = focus;
            let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL), &app);
            assert!(
                matches!(
                    end,
                    KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollBottom))
                ),
                "Ctrl+End should jump the transcript to latest from {focus:?}"
            );
        }
    }

    #[test]
    fn page_keys_outside_composer_still_scroll_transcript() {
        let mut app = app();
        app.focus = Focus::Transcript;

        let up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &app);
        // Transcript scroll via scroll_action(-8).
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(-8)))
        ));

        let down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollCurrent(8)))
        ));
    }

    #[test]
    fn context_modal_keys_route_to_tree_navigation() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
            context_report(),
        )));
        app.focus = Focus::Modal;

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextMove(1)))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextToggleSelected))
        ));

        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(
            right,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextExpandSelected))
        ));
    }

    #[test]
    fn episodes_modal_keys_select_rows_and_scroll_details() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::Episodes {
                rows: Vec::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let recall = map_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), &app);
        assert!(matches!(
            recall,
            KeyIntent::Action(AppAction::Modal(ModalAction::DraftEpisodeRecall))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(1)))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        ));

        let close = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);
        assert!(matches!(
            close,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));

        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(1)))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(-1)))
        ));
    }

    #[test]
    fn provider_detail_uses_arrow_keys_for_scrolling() {
        assert!(matches!(
            map_provider_detail_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1)))
        ));
        assert!(matches!(
            map_provider_detail_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1)))
        ));
        assert!(matches!(
            map_provider_detail_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1)))
        ));
        assert!(matches!(
            map_provider_detail_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE)),
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1)))
        ));
    }

    #[test]
    fn context_wire_keys_route_to_modal_scrolling() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
            context_report(),
        )));
        app.focus = Focus::Modal;
        app.inspector_mut().unwrap().state.view_mode = ContextViewMode::Wire;

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextMove(-1)))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextMove(1)))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextMove(i16::MIN)))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextMove(i16::MAX)))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextToggleSelected))
        ));

        let pin = map_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), &app);
        assert!(matches!(pin, KeyIntent::Noop));
    }

    #[test]
    fn context_turns_keys_route_like_wire() {
        let mut app = app();
        app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
            context_report(),
        )));
        app.focus = Focus::Modal;
        app.inspector_mut().unwrap().state.view_mode = ContextViewMode::Turns;

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextMove(1)))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextToggleSelected))
        ));

        let cycle = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            cycle,
            KeyIntent::Action(AppAction::Context(ContextAction::ContextToggleView))
        ));

        let legacy = map_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE), &app);
        assert!(matches!(legacy, KeyIntent::Noop));

        // Context controls stay ledger-only.
        for control in ['p', 'd', 's', 'r'] {
            let key = map_key(
                KeyEvent::new(KeyCode::Char(control), KeyModifiers::NONE),
                &app,
            );
            assert!(matches!(key, KeyIntent::Noop), "{control} should be inert");
        }
    }

    #[test]
    fn sandbox_modal_keys_route_to_picker_and_global_jump() {
        let mut app = app();
        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::SandboxStatus { cursor: 0 },
        ));
        app.focus = Focus::Modal;

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::Sandbox(crate::tui::event::SandboxAction::Move(-1))
            )))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::Sandbox(crate::tui::event::SandboxAction::Move(8))
            )))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::Sandbox(crate::tui::event::SandboxAction::Move(i16::MIN))
            )))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::Sandbox(crate::tui::event::SandboxAction::Move(i16::MAX))
            )))
        ));

        let ctrl_end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL), &app);
        assert!(matches!(
            ctrl_end,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollBottom))
        ));
    }

    #[test]
    fn mcp_modal_keys_route_to_server_navigation_and_detail_scroll() {
        let mut app = app();
        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::McpServers {
                rows: Vec::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::McpServers(crate::tui::event::McpServersAction::Move(1))
            )))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        ));

        let space = map_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), &app);
        assert!(matches!(
            space,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::McpServers(crate::tui::event::McpServersAction::Toggle)
            )))
        ));

        let reload = map_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), &app);
        assert!(matches!(
            reload,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::McpServers(crate::tui::event::McpServersAction::Reload)
            )))
        ));

        let authorize = map_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), &app);
        assert!(matches!(
            authorize,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::McpServers(crate::tui::event::McpServersAction::Authorize)
            )))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::McpServers(crate::tui::event::McpServersAction::Move(i16::MIN))
            )))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn settings_keys_route_move_cycle_and_activate() {
        let mut app = app();
        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::Settings {
                rows: Vec::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(1)))
        ));

        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        assert!(matches!(
            left,
            KeyIntent::Action(AppAction::Effect(EffectAction::SettingsCycle(-1)))
        ));

        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(
            right,
            KeyIntent::Action(AppAction::Effect(EffectAction::SettingsCycle(1)))
        ));

        let space = map_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), &app);
        assert!(matches!(
            space,
            KeyIntent::Action(AppAction::Effect(EffectAction::SettingsActivate))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Effect(EffectAction::SettingsActivate))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn onboarding_keys_choose_submit_or_defer() {
        let mut app = app();
        app.modal = Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::Onboarding {
                step: crate::onboarding::FirstRunStep::Provider,
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingMove(1)))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingSubmit))
        ));
        assert!(matches!(
            map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
        let skip = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
        assert!(matches!(
            map_key(skip, &app),
            KeyIntent::Action(AppAction::Effect(EffectAction::OnboardingSkip))
        ));

        app.modal = Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::Onboarding {
                step: crate::onboarding::FirstRunStep::Safety,
                cursor: 0,
            },
        ));
        assert!(matches!(
            map_key(skip, &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingType('s')))
        ));
        let shortcut = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT);
        assert!(matches!(map_key(shortcut, &app), KeyIntent::Noop));
    }

    #[test]
    fn skill_manager_keys_route_move_scroll_toggle_and_load() {
        let mut app = app();
        app.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::SkillManager {
                rows: Vec::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Picker(PickerAction::SkillManagerMove(1)))
        ));

        // PageDown scrolls the detail pane, not the list selection.
        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        ));

        let space = map_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), &app);
        assert!(matches!(
            space,
            KeyIntent::Action(AppAction::Effect(EffectAction::SkillManagerToggleDisabled))
        ));

        let load = map_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE), &app);
        assert!(matches!(
            load,
            KeyIntent::Action(AppAction::Effect(EffectAction::SkillManagerToggleLoaded))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Effect(EffectAction::SkillManagerToggleLoaded))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn todo_focus_scroll_keys_route_to_todo() {
        let mut app = app();
        app.focus = Focus::Todo;

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollSidebar(-1)))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollSidebar(1)))
        ));

        let page_up = map_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_up,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollSidebar(-8)))
        ));

        let page_down = map_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), &app);
        assert!(matches!(
            page_down,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollSidebar(8)))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetSidebarScroll(0)))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Scroll(ScrollAction::SetSidebarScroll(u16::MAX)))
        ));
    }

    #[test]
    fn enter_with_todo_focus_is_noop() {
        let mut app = app();
        app.focus = Focus::Todo;

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);

        assert!(matches!(enter, KeyIntent::Noop));
    }

    /// `q` (and Shift+q) must close every modal that does not capture it for
    /// a different action (permission/question prompts and the three
    /// text-input pickers). This helper walks the matrix; the assertion is
    /// the same in every branch so the test reads as a single invariant.
    fn assert_q_closes_modal(modal: ModalKind) {
        let mut state = app();
        state.modal = Some(modal);

        let lower = map_key(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &state,
        );
        assert!(
            matches!(
                lower,
                KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
            ),
            "expected `q` to close the modal, got {lower:?}",
        );

        let upper = map_key(
            KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::NONE),
            &state,
        );
        assert!(
            matches!(
                upper,
                KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
            ),
            "expected `Q` to close the modal, got {upper:?}",
        );
    }

    #[test]
    fn q_closes_every_modal_via_fallthrough() {
        // Modal kinds that flow through the fallthrough arm because they
        // have no per-modal `if matches!` block in `map_key`. `Confirm` is
        // dead-coded (no constructor) so it is excluded.
        assert_q_closes_modal(ModalKind::Detail(crate::tui::event::DetailModal::Help));
        assert_q_closes_modal(ModalKind::Detail(
            crate::tui::event::DetailModal::CommandHelp,
        ));
        assert_q_closes_modal(ModalKind::Detail(
            crate::tui::event::DetailModal::ToolDetail {
                tool_id: "call-1".to_string(),
            },
        ));
        assert_q_closes_modal(ModalKind::Detail(
            crate::tui::event::DetailModal::BlockDetail { item_index: 0 },
        ));
        assert_q_closes_modal(ModalKind::Detail(
            crate::tui::event::DetailModal::DiffPreview {
                tool_id: "call-1".to_string(),
            },
        ));

        // Modal kinds that have their own per-modal arm but delegate `q` to
        // CloseModal so the binding works the same as Esc. PlanPicker and
        // AuthorizeProviderPicker are deliberately excluded: their per-modal
        // arms own a search box, so `q` must type into the query (mirrors
        // ModelPicker and ApiKeyPrompt).
        assert_q_closes_modal(ModalKind::Picker(
            crate::tui::event::PickerModal::SessionPicker(
                crate::tui::session_picker::SessionPicker::new(Vec::new()),
            ),
        ));
        assert_q_closes_modal(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanOpenChoice {
                plan: saved_plan(1, "Plan library"),
                cursor: 0,
            },
        ));
        assert_q_closes_modal(ModalKind::Confirm(
            crate::tui::event::ConfirmModal::PlanDelete {
                plan: saved_plan(1, "Plan library"),
            },
        ));
        assert_q_closes_modal(ModalKind::Picker(
            crate::tui::event::PickerModal::ReviewScopePicker { cursor: 0 },
        ));
        assert_q_closes_modal(ModalKind::Manager(
            crate::tui::event::ManagerModal::TaskList {
                tasks: Vec::new(),
                cursor: 0,
            },
        ));
        assert_q_closes_modal(ModalKind::Manager(
            crate::tui::event::ManagerModal::PeerList {
                peers: Vec::new(),
                cursor: 0,
            },
        ));
        assert_q_closes_modal(ModalKind::Detail(crate::tui::event::DetailModal::context(
            context_report(),
        )));
    }

    #[test]
    fn peer_list_arrows_move_and_page() {
        let mut state = app();
        state.modal = Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::PeerList {
                peers: Vec::new(),
                cursor: 0,
            },
        ));
        let intent = |code| map_key(KeyEvent::new(code, KeyModifiers::NONE), &state);
        assert!(matches!(
            intent(KeyCode::Down),
            KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(1)))
        ));
        assert!(matches!(
            intent(KeyCode::Up),
            KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(-1)))
        ));
        assert!(matches!(
            intent(KeyCode::PageDown),
            KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(8)))
        ));
        assert!(matches!(
            intent(KeyCode::PageUp),
            KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(-8)))
        ));
    }

    #[test]
    fn q_does_not_close_permission_prompt() {
        // `q` mirrors Esc on a permission prompt: deny the bash command
        // rather than close the modal and leave the invocation half-allowed.
        let mut app = app();
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 1,
                command: "rm -rf /".to_string(),
                origin: None,
            },
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
                family: PromptFamily::Permission,
                decision: PromptDecision::Deny,
            }))
        ));
    }

    #[test]
    fn q_does_not_close_question_prompt() {
        // `q` mirrors Esc on a question prompt: cancel the question rather
        // than close the modal and leave the request unanswered.
        let mut app = app();
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id: 1,
                prompt: "pick".to_string(),
                header: None,
                options: vec![QuestionOption {
                    label: "Yes".to_string(),
                    description: String::new(),
                    preselected: false,
                }],
                multiple: false,
                origin: None,
                cursor: 0,
                selected: vec![false],
            },
        ));

        let intent = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(ModalAction::QuestionCancel))
        ));
    }

    #[test]
    fn shift_q_also_closes_modal() {
        // Terminals deliver Shift+q as KeyCode::Char('Q') with the SHIFT
        // modifier. The fallthrough arm matches both cases so the binding
        // works the same regardless of which key the terminal surfaces.
        let mut app = app();
        app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
            context_report(),
        )));

        let intent = map_key(KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT), &app);

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn q_inside_input_still_types_q() {
        // Regression: the new modal-close binding must not leak into the
        // composer. When no modal is open and focus is Input, `q` is
        // absorbed by the per-char insert arm and turns into Insert('q').
        let app = input_app_with_text("");

        let intent = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);

        assert!(matches!(intent, KeyIntent::Insert('q')));
    }

    #[test]
    fn q_types_into_text_input_modals() {
        // The three pickers that own a text field must keep `q` typing
        // rather than closing the modal, otherwise users lose the ability
        // to filter the list.
        let mut api_state = app();
        api_state.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::ApiKeyPrompt {
                provider_id: "opencode".to_string(),
                form: Default::default(),
            },
        ));
        let api = map_key(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &api_state,
        );
        assert!(matches!(
            api,
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputChar('q')))
        ));

        let mut model_state = app();
        model_state.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: Vec::new(),
            },
        ));
        let model = map_key(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &model_state,
        );
        assert!(matches!(
            model,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::InputChar('q')
            )))
        ));

        let mut plan_state = app();
        plan_state.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanPicker {
                plans: Vec::new(),
                query: String::new(),
                cursor: 0,
            },
        ));
        let plan = map_key(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &plan_state,
        );
        assert!(matches!(
            plan,
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanPicker(
                crate::tui::event::PlanPickerAction::InputChar('q')
            )))
        ));
    }

    #[test]
    fn agent_composer_model_field_is_picker_only() {
        let mut state = crate::tui::agent_composer::AgentComposerState::new();
        state.field = crate::tui::agent_composer::AgentComposerField::Model;
        let mut app = app();
        app.modal = Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::AgentComposer {
                state: Box::new(state),
            },
        ));

        for code in [KeyCode::Enter, KeyCode::Char(' ')] {
            let intent = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app);
            assert!(matches!(
                intent,
                KeyIntent::Action(AppAction::Picker(PickerAction::AgentComposer(
                    crate::tui::event::AgentComposerAction::OpenModelPicker
                )))
            ));
        }

        let letter = map_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE), &app);
        assert!(matches!(letter, KeyIntent::Noop));

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Picker(PickerAction::AgentComposer(
                crate::tui::event::AgentComposerAction::NextPage
            )))
        ));
    }

    #[test]
    fn model_picker_shortcut_keys_assign_only_in_reasoning_pane() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: Vec::new(),
            },
        ));

        // Default (Model) pane: bare letters type into the filter so common
        // search input keeps working.
        app.picker_state_mut().unwrap().active_pane = ModelPickerPane::Model;
        for ch in ['c', 'f', 's', 'z'] {
            let intent = map_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &app);
            assert!(matches!(
                intent,
                KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(crate::tui::event::ModelPickerAction::InputChar(input)))) if input == ch
            ));
        }

        // Reasoning pane: bare letters assign the selected model (plus the
        // reasoning row under the cursor) to that shortcut.
        app.picker_state_mut().unwrap().active_pane = ModelPickerPane::Reasoning;
        for ch in ['c', 'f', 's', 'z'] {
            let key = crate::model_role::ModelShortcutKey::new(ch).unwrap();
            let intent = map_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &app);
            assert!(matches!(
                intent,
                KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(crate::tui::event::ModelPickerAction::AssignShortcut(assigned)))) if assigned == key
            ));
        }

        // Non-letter chars still type into the filter, even in the Reasoning pane.
        let other = map_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE), &app);
        assert!(matches!(
            other,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::InputChar('-')
            )))
        ));

        // Alt is not a shortcut modifier: Alt+c is plain filter input everywhere.
        let alt_c = map_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT), &app);
        assert!(matches!(
            alt_c,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::InputChar('c')
            )))
        ));
    }

    #[test]
    fn tab_and_arrows_move_between_endpoint_auth_fields() {
        let mut app = app();
        // Endpoint-form providers are catalog connections now; the form flag
        // rides on the provider choices seeded by `/authorize`.
        app.choices.provider_choices = vec![crate::commands::inventory::ProviderOption {
            provider_id: "local-endpoint".to_string(),
            provider_label: "Local Endpoint".to_string(),
            authorized: false,
            current: false,
            uses_endpoint_auth_form: true,
        }];
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::ApiKeyPrompt {
                provider_id: "local-endpoint".to_string(),
                form: Default::default(),
            },
        ));

        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputMoveField(1)))
        ));
        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputMoveField(1)))
        ));

        let back_tab = map_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), &app);
        assert!(matches!(
            back_tab,
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputMoveField(-1)))
        ));
        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputMoveField(-1)))
        ));
    }

    #[test]
    fn ctrl_q_does_not_quit_when_modal_open() {
        // Regression: Ctrl+q is the global Quit binding (line 289). When a
        // modal is open the keymap must short-circuit through the modal
        // arm so Ctrl+q reaches the modal's intent path (Noop for the
        // catch-all). Pin this so a future refactor that reorders the
        // bottom match before the modal checks does not silently let
        // Ctrl+q quit out of an open dialog.
        let mut app = app();
        app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
            context_report(),
        )));

        let intent = map_key(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
            &app,
        );

        assert!(matches!(
            intent,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn model_picker_left_right_move_panes_from_every_pane() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker {
                state: Default::default(),
                entries: Vec::new(),
            },
        ));

        // On the default Model pane, Left/Right move between panes.
        app.picker_state_mut().unwrap().active_pane = ModelPickerPane::Model;
        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(
            left,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::MovePane(-1)
            )))
        ));
        assert!(matches!(
            right,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::MovePane(1)
            )))
        ));

        // On the Reasoning pane, Left/Right also move panes (not cycle reasoning choices);
        // Up/Down handle variant cycling within the pane.
        app.picker_state_mut().unwrap().active_pane = ModelPickerPane::Reasoning;
        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(
            left,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::MovePane(-1)
            )))
        ));
        assert!(matches!(
            right,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::MovePane(1)
            )))
        ));
        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::Move(-1)
            )))
        ));
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::Move(1)
            )))
        ));

        // Tab still advances panes from the Reasoning pane (wraps to Provider).
        let tab = map_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &app);
        assert!(matches!(
            tab,
            KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(
                crate::tui::event::ModelPickerAction::MovePane(1)
            )))
        ));
    }

    #[test]
    fn mode_picker_keys_move_cycle_close() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModePicker {
                rows: Vec::new(),
                cursor: 0,
            },
        ));
        app.focus = Focus::Modal;

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ModePicker(crate::tui::event::ModePickerAction::Move(-1))
            )))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ModePicker(crate::tui::event::ModePickerAction::Move(1))
            )))
        ));

        let right = map_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &app);
        assert!(matches!(
            right,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ModePicker(crate::tui::event::ModePickerAction::Cycle(1))
            )))
        ));

        let left = map_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &app);
        assert!(matches!(
            left,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ModePicker(crate::tui::event::ModePickerAction::Cycle(-1))
            )))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));

        let q = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);
        assert!(matches!(
            q,
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));

        let home = map_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &app);
        assert!(matches!(
            home,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ModePicker(crate::tui::event::ModePickerAction::Move(i16::MIN))
            )))
        ));

        let end = map_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), &app);
        assert!(matches!(
            end,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ModePicker(crate::tui::event::ModePickerAction::Move(i16::MAX))
            )))
        ));
    }

    #[test]
    fn theme_tab_completion_reaches_export_subcommand() {
        // No built-in theme starts with "exp", so this only completes if the
        // Tab path includes the `export` subcommand (regression for the popover
        // and Tab paths diverging).
        let app = input_app_with_text("/theme exp");
        assert_eq!(
            complete_command_arg_from_state("/theme exp", &app).as_deref(),
            Some("/theme export")
        );
    }

    #[test]
    fn theme_picker_keys_move_submit_and_cancel() {
        let mut app = app();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ThemePicker {
                cursor: 0,
                original_theme: "forest".to_string(),
            },
        ));
        app.focus = Focus::Modal;

        let up = map_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &app);
        assert!(matches!(
            up,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ThemePicker(crate::tui::event::ThemePickerAction::Move(-1))
            )))
        ));

        let down = map_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &app);
        assert!(matches!(
            down,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ThemePicker(crate::tui::event::ThemePickerAction::Move(1))
            )))
        ));

        let enter = map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app);
        assert!(matches!(
            enter,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ThemePicker(crate::tui::event::ThemePickerAction::Submit)
            )))
        ));

        let esc = map_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &app);
        assert!(matches!(
            esc,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ThemePicker(crate::tui::event::ThemePickerAction::Cancel)
            )))
        ));

        for (ch, background) in [
            ('l', crate::tui::theme::auto::Background::Light),
            ('d', crate::tui::theme::auto::Background::Dark),
        ] {
            let side = map_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE), &app);
            assert!(matches!(
                side,
                KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                    ModalControlAction::ThemePicker(
                        crate::tui::event::ThemePickerAction::UseFor(chosen)
                    )
                ))) if chosen == background
            ));
        }

        let q = map_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app);
        assert!(matches!(
            q,
            KeyIntent::Action(AppAction::Modal(ModalAction::Controls(
                ModalControlAction::ThemePicker(crate::tui::event::ThemePickerAction::Cancel)
            )))
        ));
    }
}
