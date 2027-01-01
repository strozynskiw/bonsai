//! Key mappers for modal/picker surfaces (permission & question prompts, the
//! API-key prompt, provider/model/session/plan pickers, the local-model wizard,
//! the task list, and the context/generic modals). Split out of `keymap` to keep
//! the dispatcher and primary-key handling readable; `map_key` in the parent
//! routes to these. Self-contained: they depend only on the event types and
//! `KeyIntent`, never on the parent's primary-key/completion helpers.

use crate::tui::event::{
    ContextAction, EffectAction, ModalAction, PickerAction, ScrollAction, TranscriptAction,
};
use crate::tui::theme::auto::Background;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::tui::app::{AppState, ModelPickerPane};
use crate::tui::event::{
    AppAction, BusyCommandModalAction, ConfirmModal, ManagerModal, McpServersAction,
    ModalControlAction, ModalKind, ModePickerAction, PromptDecision, PromptFamily, SandboxAction,
    SubtaskListPane, ThemePickerAction, UsageTab,
};
use crate::tui::memory_manager::{MemoryWizardField, MemoryWizardStep};

use super::KeyIntent;

fn modal_action(action: impl Into<ModalControlAction>) -> KeyIntent {
    KeyIntent::Action(AppAction::Modal(ModalAction::Controls(action.into())))
}

/// Accept Shift for printable shortcuts (including `/` on some layouts),
/// but not for Space, Enter, Delete or arrows that change settings.
fn action_press(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && (key.modifiers.is_empty()
            || (matches!(key.code, KeyCode::Char(ch) if !ch.is_whitespace())
                && key.modifiers == KeyModifiers::SHIFT))
}

/// Manager lists share shortcut keys with their filters. In particular, `d`
/// immediately revokes a permission in browse mode but is text while searching.
pub(super) fn manager_key_allowed(manager: &ManagerModal, key: KeyEvent) -> bool {
    let searching = matches!(
        manager,
        ManagerModal::ProviderManager {
            searching: true,
            ..
        } | ManagerModal::PermissionsManager {
            searching: true,
            ..
        }
    );
    match key.code {
        KeyCode::Char(ch) if searching => {
            !ch.is_control() && (key.modifiers - KeyModifiers::SHIFT).is_empty()
        }
        KeyCode::Char('j' | 'k') if matches!(manager, ManagerModal::ProviderDetail { .. }) => {
            key.modifiers.is_empty()
        }
        KeyCode::Left | KeyCode::Right => match manager {
            ManagerModal::Settings { .. } | ManagerModal::SandboxStatus { .. } => action_press(key),
            _ => true,
        },
        KeyCode::Char(_) | KeyCode::Enter | KeyCode::Delete | KeyCode::Esc => action_press(key),
        _ => true,
    }
}

/// Per-family key differences for the shared approval-prompt keymap. Only two
/// families deviate from the common shape, and only in these two ways.
struct PromptKeySpec {
    /// `m`/`M` as an extra alias for the session tier — the permission
    /// prompt's "allow matching" wording.
    session_matching_alias: bool,
    /// Whether the prompt offers a project tier. Sandbox escapes are never
    /// persisted, so that family deliberately has no project option.
    offers_project: bool,
}

const fn prompt_key_spec(family: PromptFamily) -> PromptKeySpec {
    match family {
        PromptFamily::Permission => PromptKeySpec {
            session_matching_alias: true,
            offers_project: true,
        },
        PromptFamily::SandboxEscalation => PromptKeySpec {
            session_matching_alias: false,
            offers_project: false,
        },
        PromptFamily::WebDomain | PromptFamily::ExtensionTool | PromptFamily::HookTrust => {
            PromptKeySpec {
                session_matching_alias: false,
                offers_project: true,
            }
        }
    }
}

/// Shared keymap for the five approval prompts (permission, sandbox
/// escalation, web domain, extension tool, hook trust): a/Enter allow once,
/// s allows for the session, p for the project (where offered), n denies for
/// the project ("Never", where offered), d denies once, e adds a reason
/// to the refusal for requests with a tool result.
///
/// q mirrors Esc — deny the pending request rather than close the modal
/// silently and leave the requesting tool call hung on the interaction.
pub(super) fn map_prompt_decision_key(family: PromptFamily, key: KeyEvent) -> KeyIntent {
    // Only a deliberate key press may answer a prompt. In particular, Ctrl+P
    // must not persist a rule, nor a held Enter approve the next request.
    if matches!(key.code, KeyCode::Char(_) | KeyCode::Enter | KeyCode::Esc) && !action_press(key) {
        return KeyIntent::Noop;
    }
    let spec = prompt_key_spec(family);
    let decide = |decision| {
        KeyIntent::Action(AppAction::Modal(ModalAction::PromptDecision {
            family,
            decision,
        }))
    };
    match key.code {
        KeyCode::Char('a') | KeyCode::Char('A') | KeyCode::Enter => {
            decide(PromptDecision::AllowOnce)
        }
        KeyCode::Char('m') | KeyCode::Char('M') if spec.session_matching_alias => {
            decide(PromptDecision::AllowSession)
        }
        KeyCode::Char('s') | KeyCode::Char('S') => decide(PromptDecision::AllowSession),
        KeyCode::Char('p') | KeyCode::Char('P') if spec.offers_project => {
            decide(PromptDecision::AllowProject)
        }
        // "Never": persist a per-project deny so this exact request stops
        // prompting. Only offered where a persistent project rule makes sense
        // (i.e. wherever `p` is), keeping the sandbox-escape floor un-stickable.
        KeyCode::Char('n') | KeyCode::Char('N') if spec.offers_project => {
            decide(PromptDecision::DenyProject)
        }
        KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Esc => decide(PromptDecision::Deny),
        KeyCode::Char('e' | 'E') if family != PromptFamily::HookTrust => {
            KeyIntent::Action(AppAction::Modal(ModalAction::ExplainDenial))
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => decide(PromptDecision::Deny),
        // Scroll the (possibly long) command/URL body when it wraps past the
        // viewport. The action hints stay pinned at the bottom.
        KeyCode::Up | KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(
            ScrollAction::ScrollModal(if matches!(key.code, KeyCode::Up) {
                -1
            } else {
                -8
            }),
        )),
        KeyCode::Down | KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(
            ScrollAction::ScrollModal(if matches!(key.code, KeyCode::Down) {
                1
            } else {
                8
            }),
        )),
        KeyCode::Home => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_denial_key(key: KeyEvent, request: u64, text: &str) -> KeyIntent {
    use crate::tui::filter::Edit;
    let action = match key.code {
        KeyCode::Esc if action_press(key) => {
            return KeyIntent::Action(AppAction::Effect(
                crate::tui::event::EffectAction::AnswerConfirmation(false),
            ));
        }
        KeyCode::Enter
            if action_press(key) && crate::interaction::valid_single_line_reply(text) =>
        {
            ModalAction::SubmitDenial(request)
        }
        KeyCode::Home => ModalAction::DenialEdit(Edit::Start),
        KeyCode::End => ModalAction::DenialEdit(Edit::End),
        KeyCode::Char('\u{2028}' | '\u{2029}') => return KeyIntent::Noop,
        _ => match Edit::from_key(key) {
            Some(edit) => ModalAction::DenialEdit(edit),
            None => return KeyIntent::Noop,
        },
    };
    KeyIntent::Action(AppAction::Modal(action))
}

pub(super) fn map_question_prompt_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::{DetailModal::QuestionPrompt, QuestionMode};
    let mode = |value| KeyIntent::Action(AppAction::Modal(ModalAction::QuestionReply(value)));
    if app.typed_question_open() {
        if app.modal_ui.question_mode.editing() {
            match key.code {
                KeyCode::Esc => return mode(QuestionMode::Choose),
                KeyCode::Enter
                    if !action_press(key)
                        || !crate::interaction::valid_single_line_reply(
                            &app.modal_ui.question_answer.1.text,
                        ) =>
                {
                    return KeyIntent::Noop;
                }
                KeyCode::Char('\u{2028}' | '\u{2029}') => return KeyIntent::Noop,
                _ => {}
            }
        }
        return map_typed_question_key(key);
    }
    if matches!(app.modal_ui.question_mode, QuestionMode::Choose)
        && action_press(key)
        && let Some(ModalKind::Detail(QuestionPrompt {
            multiple,
            selected,
            cursor,
            ..
        })) = &app.modal
    {
        match key.code {
            KeyCode::F(2) => return mode(QuestionMode::Other),
            KeyCode::F(3) => {
                let picks = if *multiple {
                    selected
                        .iter()
                        .enumerate()
                        .filter_map(|(i, on)| on.then_some(i))
                        .collect()
                } else {
                    vec![*cursor]
                };
                if !picks.is_empty() {
                    return mode(QuestionMode::Note(picks));
                }
                return KeyIntent::Noop;
            }
            _ => {}
        }
    }
    // Someone who starts bonsai and types at once must not answer a question
    // they have not read, least of all whether to trust the project.
    if app.modal_ui.typed_at_question {
        match key.code {
            KeyCode::Enter => return KeyIntent::Noop,
            KeyCode::Char(ch) if types_text(key) => return KeyIntent::Insert(ch),
            KeyCode::Backspace => {
                return KeyIntent::Action(AppAction::Input(
                    crate::tui::event::InputAction::Backspace,
                ));
            }
            _ => {}
        }
    }
    match key.code {
        KeyCode::Tab => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            KeyIntent::CancelOrQuit
        }
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::QuestionCancel)),
        // q mirrors Esc — cancel the multi-select question rather than
        // closing the modal silently and leaving the request unanswered.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::QuestionCancel))
        }
        KeyCode::Enter => KeyIntent::Action(AppAction::Modal(ModalAction::QuestionSubmit)),
        KeyCode::Char(' ') => KeyIntent::Action(AppAction::Modal(ModalAction::QuestionToggle)),
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::QuestionMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::QuestionMove(1))),
        // Scroll the question body when it overflows the viewport.
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX))),
        KeyCode::Char(ch) if types_text(key) => KeyIntent::Insert(ch),
        _ => KeyIntent::Noop,
    }
}

/// In the answer editor printable keys always write to the field.
fn map_typed_question_key(key: KeyEvent) -> KeyIntent {
    let action = match key.code {
        KeyCode::Tab => ModalAction::CloseModal,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return KeyIntent::CancelOrQuit;
        }
        KeyCode::Esc => ModalAction::QuestionCancel,
        KeyCode::Enter => ModalAction::QuestionSubmit,
        KeyCode::Home => ModalAction::QuestionEdit(crate::tui::filter::Edit::Start),
        KeyCode::End => ModalAction::QuestionEdit(crate::tui::filter::Edit::End),
        _ => match crate::tui::filter::Edit::from_key(key) {
            Some(edit) => ModalAction::QuestionEdit(edit),
            None => return KeyIntent::Noop,
        },
    };
    KeyIntent::Action(AppAction::Modal(action))
}

fn types_text(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char(ch) if !ch.is_control())
        && (key.modifiers - KeyModifiers::SHIFT).is_empty()
}

pub(super) fn map_api_key_prompt_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyPersistenceToggle))
        }
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputSubmit)),
        KeyCode::Left if app.origin_auth_field_active() => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyOriginCycle(-1)))
        }
        KeyCode::Right | KeyCode::Char(' ') if app.origin_auth_field_active() => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyOriginCycle(1)))
        }
        KeyCode::Down | KeyCode::Tab if app.uses_structured_auth_form() => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputMoveField(1)))
        }
        KeyCode::Up | KeyCode::BackTab if app.uses_structured_auth_form() => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputMoveField(-1)))
        }
        KeyCode::Backspace => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputBackspace))
        }
        KeyCode::Char(ch) => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ApiKeyInputChar(ch)))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_authorize_provider_picker_key(key: KeyEvent) -> KeyIntent {
    // Type-to-filter, like the plan picker: printable keys build the search
    // query, so Esc (not `q`) is the close key.
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerSubmit,
        )),
        KeyCode::Backspace => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerInputBackspace,
        )),
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerMove(-1),
        )),
        KeyCode::Down => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerMove(1),
        )),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerMove(-8),
        )),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerMove(8),
        )),
        KeyCode::Home => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerMove(i16::MIN),
        )),
        KeyCode::End => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerMove(i16::MAX),
        )),
        KeyCode::Char(ch) => KeyIntent::Action(AppAction::Picker(
            PickerAction::AuthorizeProviderPickerInputChar(ch),
        )),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_unauthorize_provider_picker_key(key: KeyEvent) -> KeyIntent {
    // Type-to-filter, mirroring the authorize picker: printable keys build the
    // search query, so Esc (not `q`) is the close key.
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerSubmit,
        )),
        KeyCode::Backspace => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerInputBackspace,
        )),
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerMove(-1),
        )),
        KeyCode::Down => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerMove(1),
        )),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerMove(-8),
        )),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerMove(8),
        )),
        KeyCode::Home => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerMove(i16::MIN),
        )),
        KeyCode::End => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerMove(i16::MAX),
        )),
        KeyCode::Char(ch) => KeyIntent::Action(AppAction::Picker(
            PickerAction::UnauthorizeProviderPickerInputChar(ch),
        )),
        _ => KeyIntent::Noop,
    }
}

/// All destructive confirmations use the same keys. Provider and agent
/// cancellations also need to restore the previous manager.
pub(super) fn map_confirm_key(key: KeyEvent, confirm: &ConfirmModal) -> KeyIntent {
    if !action_press(key) {
        return KeyIntent::Noop;
    }
    let action = match key.code {
        KeyCode::Enter | KeyCode::Char('y' | 'Y') => match confirm {
            ConfirmModal::Unauthorize { .. } => {
                AppAction::Picker(PickerAction::UnauthorizeConfirmSubmit)
            }
            ConfirmModal::ProviderRemove { .. } => {
                AppAction::Effect(EffectAction::ProviderRemoveConfirmSubmit)
            }
            ConfirmModal::AgentDelete { .. } => {
                AppAction::Effect(EffectAction::AgentDeleteConfirmSubmit)
            }
            ConfirmModal::PlanDelete { .. } => {
                AppAction::Picker(PickerAction::PlanDeleteConfirmSubmit)
            }
            ConfirmModal::SessionDelete { .. } => {
                AppAction::Picker(PickerAction::SessionDeleteConfirmSubmit)
            }
            ConfirmModal::PlanDiscard { .. } => {
                AppAction::Effect(EffectAction::PlanDiscardConfirmSubmit)
            }
        },
        KeyCode::Esc | KeyCode::Char('n' | 'N' | 'q' | 'Q') => match confirm {
            ConfirmModal::ProviderRemove { .. } => {
                AppAction::Effect(EffectAction::ProviderRemoveConfirmCancel)
            }
            ConfirmModal::AgentDelete { .. } => {
                AppAction::Effect(EffectAction::AgentDeleteConfirmCancel)
            }
            _ => AppAction::Modal(ModalAction::CloseModal),
        },
        _ => return KeyIntent::Noop,
    };
    KeyIntent::Action(action)
}

pub(super) fn map_review_scope_picker_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — close the picker without submitting a scope.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Enter => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerSubmit))
        }
        KeyCode::Up => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerMove(-1)))
        }
        KeyCode::Down => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerMove(1)))
        }
        KeyCode::PageUp => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerMove(-8)))
        }
        KeyCode::PageDown => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerMove(8)))
        }
        KeyCode::Home => KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerMove(
            i16::MIN,
        ))),
        KeyCode::End => KeyIntent::Action(AppAction::Picker(PickerAction::ReviewScopePickerMove(
            i16::MAX,
        ))),
        _ => KeyIntent::Noop,
    }
}

fn wizard_choice_field_active(app: &AppState) -> bool {
    matches!(
        app.modal,
        Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { ref state })) if state.setup_field_is_choice()
    )
}

pub(super) fn map_local_model_wizard_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::LocalModelWizardAction as Action;
    let dispatch =
        |action| KeyIntent::Action(AppAction::Picker(PickerAction::LocalModelWizard(action)));

    let setup_text = matches!(&app.modal,
        Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { state }))
        if state.step == crate::tui::local_model_wizard::LocalModelWizardStep::Setup && !state.setup_field_is_choice());
    if setup_text {
        let delta = match key.code {
            KeyCode::Left => Some(-1),
            KeyCode::Right => Some(1),
            KeyCode::Home => Some(i16::MIN),
            KeyCode::End => Some(i16::MAX),
            _ => None,
        };
        if let Some(delta) = delta {
            return dispatch(Action::MoveTextCursor(delta));
        }
        if key.code == KeyCode::Char(' ') {
            return dispatch(Action::InputChar(' '));
        }
    }
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Enter => dispatch(Action::Submit),
        KeyCode::Tab => dispatch(Action::MoveField(1)),
        KeyCode::BackTab => dispatch(Action::MoveField(-1)),
        // On a Setup choice field (Server preset, Store key) the horizontal
        // arrows cycle the options; elsewhere they keep their step semantics.
        KeyCode::Left => {
            if wizard_choice_field_active(app) {
                dispatch(Action::CycleChoice(-1))
            } else {
                dispatch(Action::Back)
            }
        }
        KeyCode::Right => {
            if wizard_choice_field_active(app) {
                dispatch(Action::CycleChoice(1))
            } else {
                dispatch(Action::MoveField(1))
            }
        }
        KeyCode::Up => {
            if matches!(
                app.modal,
                Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { ref state }))
                    if matches!(state.step, crate::tui::local_model_wizard::LocalModelWizardStep::Setup)
            ) {
                dispatch(Action::MoveField(-1))
            } else {
                dispatch(Action::MoveModel(-1))
            }
        }
        KeyCode::Down => {
            if matches!(
                app.modal,
                Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { ref state }))
                    if matches!(state.step, crate::tui::local_model_wizard::LocalModelWizardStep::Setup)
            ) {
                dispatch(Action::MoveField(1))
            } else {
                dispatch(Action::MoveModel(1))
            }
        }
        KeyCode::PageUp => dispatch(Action::MoveModel(-8)),
        KeyCode::PageDown => dispatch(Action::MoveModel(8)),
        KeyCode::Home => dispatch(Action::MoveModel(i16::MIN)),
        KeyCode::End => dispatch(Action::MoveModel(i16::MAX)),
        KeyCode::Backspace => dispatch(Action::Backspace),
        KeyCode::Char(' ') => dispatch(Action::Toggle),
        KeyCode::Char(ch) => dispatch(Action::InputChar(ch)),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_agent_browser_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(PickerAction::AgentBrowserMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Picker(PickerAction::AgentBrowserMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Picker(PickerAction::AgentBrowserMove(-8))),
        KeyCode::PageDown => {
            KeyIntent::Action(AppAction::Picker(PickerAction::AgentBrowserMove(8)))
        }
        KeyCode::Home => {
            KeyIntent::Action(AppAction::Picker(PickerAction::AgentBrowserMove(i16::MIN)))
        }
        KeyCode::End => {
            KeyIntent::Action(AppAction::Picker(PickerAction::AgentBrowserMove(i16::MAX)))
        }
        KeyCode::Char('a') => KeyIntent::Action(AppAction::Effect(EffectAction::AgentBrowserAdd)),
        KeyCode::Char('e') | KeyCode::Enter => {
            KeyIntent::Action(AppAction::Effect(EffectAction::AgentBrowserEdit))
        }
        KeyCode::Char('d') | KeyCode::Delete => {
            KeyIntent::Action(AppAction::Effect(EffectAction::AgentBrowserDelete))
        }
        KeyCode::Char(' ') | KeyCode::Char('t') => {
            KeyIntent::Action(AppAction::Effect(EffectAction::AgentBrowserToggleEnabled))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_provider_manager_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::ProviderManagerAction as Action;
    let dispatch =
        |action| KeyIntent::Action(AppAction::Picker(PickerAction::ProviderManager(action)));

    let (searching, filter_active) = match &app.modal {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
            searching,
            filter,
            ..
        })) => (*searching, !filter.is_empty()),
        _ => (false, false),
    };

    // While typing a filter, bare letters build the query, so the `a`/`e`/`d`
    // management shortcuts are suspended and Esc leaves search (keeping the
    // filter applied) rather than closing.
    if searching {
        return match key.code {
            KeyCode::Esc => dispatch(Action::SearchExit),
            KeyCode::Enter => dispatch(Action::ShowDetail),
            KeyCode::Backspace => dispatch(Action::SearchBackspace),
            KeyCode::Up => dispatch(Action::Move(-1)),
            KeyCode::Down => dispatch(Action::Move(1)),
            KeyCode::PageUp => dispatch(Action::Move(-8)),
            KeyCode::PageDown => dispatch(Action::Move(8)),
            KeyCode::Home => dispatch(Action::Move(i16::MIN)),
            KeyCode::End => dispatch(Action::Move(i16::MAX)),
            KeyCode::Char(ch) => dispatch(Action::SearchChar(ch)),
            _ => KeyIntent::Noop,
        };
    }

    match key.code {
        // Three-step Esc: clear an applied filter first, then close.
        KeyCode::Esc if filter_active => dispatch(Action::ClearFilter),
        KeyCode::Esc | KeyCode::Char('q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Char('/') => dispatch(Action::BeginSearch),
        KeyCode::Up => dispatch(Action::Move(-1)),
        KeyCode::Down => dispatch(Action::Move(1)),
        KeyCode::PageUp => dispatch(Action::Move(-8)),
        KeyCode::PageDown => dispatch(Action::Move(8)),
        KeyCode::Home => dispatch(Action::Move(i16::MIN)),
        KeyCode::End => dispatch(Action::Move(i16::MAX)),
        KeyCode::Char('a') => dispatch(Action::Add),
        KeyCode::Enter => dispatch(Action::ShowDetail),
        KeyCode::Char('e') => dispatch(Action::Edit),
        KeyCode::Char('d') | KeyCode::Delete => dispatch(Action::Remove),
        _ => KeyIntent::Noop,
    }
}

/// The `/permissions` manager keymap. Mirrors the provider manager: `/` starts
/// a type-to-filter search, and while searching bare letters build the query so
/// `d`/`q` are suspended and Esc leaves search (keeping the filter). Outside
/// search, `d`/Delete removes the selected rule and the three-step Esc clears an
/// applied filter before closing.
pub(super) fn map_permissions_manager_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::PermissionsManagerAction as Action;
    let dispatch =
        |action| KeyIntent::Action(AppAction::Picker(PickerAction::PermissionsManager(action)));

    let (searching, filter_active) = match &app.modal {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::PermissionsManager {
            searching,
            filter,
            ..
        })) => (*searching, !filter.is_empty()),
        _ => (false, false),
    };

    if searching {
        return match key.code {
            // Esc/Enter both commit the query and drop back to shortcut mode,
            // keeping the filter applied (there is no per-row detail to open).
            KeyCode::Esc | KeyCode::Enter => dispatch(Action::SearchExit),
            KeyCode::Backspace => dispatch(Action::SearchBackspace),
            KeyCode::Up => dispatch(Action::Move(-1)),
            KeyCode::Down => dispatch(Action::Move(1)),
            KeyCode::PageUp => dispatch(Action::Move(-8)),
            KeyCode::PageDown => dispatch(Action::Move(8)),
            KeyCode::Home => dispatch(Action::Move(i16::MIN)),
            KeyCode::End => dispatch(Action::Move(i16::MAX)),
            KeyCode::Char(ch) => dispatch(Action::SearchChar(ch)),
            _ => KeyIntent::Noop,
        };
    }

    match key.code {
        // Three-step Esc: clear an applied filter first, then close.
        KeyCode::Esc if filter_active => dispatch(Action::ClearFilter),
        KeyCode::Esc | KeyCode::Char('q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Char('/') => dispatch(Action::BeginSearch),
        KeyCode::Up => dispatch(Action::Move(-1)),
        KeyCode::Down => dispatch(Action::Move(1)),
        KeyCode::PageUp => dispatch(Action::Move(-8)),
        KeyCode::PageDown => dispatch(Action::Move(8)),
        KeyCode::Home => dispatch(Action::Move(i16::MIN)),
        KeyCode::End => dispatch(Action::Move(i16::MAX)),
        KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Delete => dispatch(Action::Delete),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_provider_detail_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            KeyIntent::Action(AppAction::Picker(PickerAction::ProviderDetailBack))
        }
        // The detail body scrolls; there is no list selection to move here.
        KeyCode::Up | KeyCode::Char('k') => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1)))
        }
        KeyCode::Down | KeyCode::Char('j') => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1)))
        }
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_skill_manager_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        // Up/Down move the list selection; the detail pane scrolls with PageUp/Down.
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(PickerAction::SkillManagerMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Picker(PickerAction::SkillManagerMove(1))),
        KeyCode::Home => {
            KeyIntent::Action(AppAction::Picker(PickerAction::SkillManagerMove(i16::MIN)))
        }
        KeyCode::End => {
            KeyIntent::Action(AppAction::Picker(PickerAction::SkillManagerMove(i16::MAX)))
        }
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Char(' ') => {
            KeyIntent::Action(AppAction::Effect(EffectAction::SkillManagerToggleDisabled))
        }
        KeyCode::Char('l') | KeyCode::Enter => {
            KeyIntent::Action(AppAction::Effect(EffectAction::SkillManagerToggleLoaded))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_memory_manager_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerMove(1))),
        KeyCode::Home => {
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerMove(i16::MIN)))
        }
        KeyCode::End => {
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerMove(i16::MAX)))
        }
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Char(' ') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerToggleEnabled))
        }
        KeyCode::Char('a') => KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerAdd)),
        KeyCode::Char('e') | KeyCode::Enter => {
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerEdit))
        }
        KeyCode::Char('d') | KeyCode::Delete => {
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerDelete))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_memory_add_wizard_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::MemoryAddWizardAction as Action;
    let dispatch =
        |action| KeyIntent::Action(AppAction::Modal(ModalAction::MemoryAddWizard(action)));

    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state })) =
        &app.modal
    else {
        return KeyIntent::Noop;
    };
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::BackTab => dispatch(Action::Back),
        KeyCode::Tab => dispatch(Action::Submit),
        KeyCode::Enter if matches!(state.step, MemoryWizardStep::Body) => {
            dispatch(Action::InputChar('\n'))
        }
        KeyCode::Enter => dispatch(Action::Submit),
        KeyCode::Up if matches!(state.step, MemoryWizardStep::Details) => {
            dispatch(Action::MoveField(-1))
        }
        KeyCode::Down if matches!(state.step, MemoryWizardStep::Details) => {
            dispatch(Action::MoveField(1))
        }
        KeyCode::Left if matches!(state.step, MemoryWizardStep::Details) => {
            dispatch(Action::CycleValue(-1))
        }
        KeyCode::Right if matches!(state.step, MemoryWizardStep::Details) => {
            dispatch(Action::CycleValue(1))
        }
        KeyCode::Char(' ') if matches!(state.step, MemoryWizardStep::Details) => {
            match state.field {
                MemoryWizardField::Enabled => dispatch(Action::ToggleValue),
                MemoryWizardField::Tier | MemoryWizardField::Type => {
                    dispatch(Action::CycleValue(1))
                }
                MemoryWizardField::Description => dispatch(Action::InputChar(' ')),
            }
        }
        KeyCode::Char(ch)
            if matches!(ch, 'q' | 'Q')
                && (matches!(state.step, MemoryWizardStep::Body)
                    || matches!(state.field, MemoryWizardField::Description)) =>
        {
            dispatch(Action::InputChar(ch))
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Backspace => dispatch(Action::Backspace),
        KeyCode::Char(ch) => dispatch(Action::InputChar(ch)),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_agent_composer_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::AgentComposerAction as Action;
    let dispatch =
        |action| KeyIntent::Action(AppAction::Picker(PickerAction::AgentComposer(action)));

    use crate::tui::agent_composer::{AgentComposerField, AgentComposerStep, CursorMotion};

    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        &app.modal
    else {
        return KeyIntent::Noop;
    };
    // Ctrl+G extends the description with the selected model (runtime guards the step).
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('g')) {
        return dispatch(Action::ExtendDescription);
    }

    // Which editing context the focused field is in.
    let is_prompt = matches!(state.step, AgentComposerStep::Prompt);
    let is_details = matches!(state.step, AgentComposerStep::Details);
    let is_tools = matches!(state.step, AgentComposerStep::Tools);
    // A focused text field (Name/Description on Details, or the Prompt body).
    let is_text = is_prompt || (is_details && state.field.is_text());
    let on_value = is_details && state.field.is_value();
    let on_model = is_details
        && matches!(
            state.field,
            AgentComposerField::Model | AgentComposerField::BackupModel
        );

    let cursor = |motion| dispatch(Action::Cursor(motion));

    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // The Prompt is a multi-line editor: Enter inserts a newline there.
        // Everywhere else Enter advances the stage, and on the Review preview it
        // saves the agent.
        KeyCode::Enter if is_prompt => dispatch(Action::InsertNewline),
        KeyCode::Enter if on_model => dispatch(Action::OpenModelPicker),
        KeyCode::Enter => dispatch(Action::Submit),
        // Tab / Shift+Tab move between stages; fields navigate with Up/Down. The
        // final stage (Review) has nowhere to advance — Enter saves it.
        KeyCode::Tab if matches!(state.step, AgentComposerStep::Review) => KeyIntent::Noop,
        KeyCode::Tab => dispatch(Action::NextPage),
        KeyCode::BackTab => dispatch(Action::Back),
        // Space mirrors Enter on a model row.
        KeyCode::Char(' ') if on_model => dispatch(Action::OpenModelPicker),
        // `d` clears the focused model-chain slot (primary -> inherit parent,
        // backup -> no backup / failover disabled).
        KeyCode::Char('d') if on_model => dispatch(Action::DeleteModel),
        // In a text field the caret moves; on a value field Left/Right cycle.
        KeyCode::Left if is_text => cursor(CursorMotion::Left),
        KeyCode::Right if is_text => cursor(CursorMotion::Right),
        KeyCode::Left if on_value => dispatch(Action::Toggle(-1)),
        KeyCode::Right if on_value => dispatch(Action::Toggle(1)),
        // Up/Down: caret rows in the Prompt; field / tool navigation elsewhere.
        KeyCode::Up if is_prompt => cursor(CursorMotion::Up),
        KeyCode::Down if is_prompt => cursor(CursorMotion::Down),
        KeyCode::Up if is_details || is_tools => dispatch(Action::Move(-1)),
        KeyCode::Down if is_details || is_tools => dispatch(Action::Move(1)),
        KeyCode::PageUp if is_tools => dispatch(Action::Move(-8)),
        KeyCode::PageDown if is_tools => dispatch(Action::Move(8)),
        KeyCode::Home if is_text => cursor(CursorMotion::Home),
        KeyCode::End if is_text => cursor(CursorMotion::End),
        KeyCode::Backspace => dispatch(Action::Backspace),
        KeyCode::Delete if is_text => dispatch(Action::DeleteForward),
        // Space toggles a tool row / cycles a value field, or types in text.
        KeyCode::Char(' ') if is_text => dispatch(Action::InputChar(' ')),
        KeyCode::Char(' ') if on_value || is_tools => dispatch(Action::Toggle(1)),
        KeyCode::Char(ch) if is_text => dispatch(Action::InputChar(ch)),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_model_picker_key(
    key: KeyEvent,
    picker: &crate::tui::app::ModelPickerState,
) -> KeyIntent {
    use crate::tui::event::ModelPickerAction as Action;
    if key.modifiers.intersects(
        KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::META | KeyModifiers::HYPER,
    ) {
        return KeyIntent::Noop;
    }
    let press = key.kind == KeyEventKind::Press;
    let dispatch = |action| KeyIntent::Action(AppAction::Picker(PickerAction::ModelPicker(action)));

    match key.code {
        KeyCode::Esc if press => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Enter if press => dispatch(Action::Submit),
        KeyCode::Backspace => dispatch(Action::InputBackspace),
        KeyCode::Up => dispatch(Action::Move(-1)),
        KeyCode::Down => dispatch(Action::Move(1)),
        KeyCode::Left => dispatch(Action::MovePane(-1)),
        KeyCode::Right | KeyCode::Tab => dispatch(Action::MovePane(1)),
        KeyCode::PageUp => dispatch(Action::Move(-8)),
        KeyCode::PageDown => dispatch(Action::Move(8)),
        KeyCode::Home => dispatch(Action::Move(i16::MIN)),
        KeyCode::End => dispatch(Action::Move(i16::MAX)),
        // With the Reasoning pane focused, bare letters assign model shortcuts
        // instead of typing into the filter. In every other pane they stay
        // filter input, so common letters keep working as search.
        KeyCode::Char(ch) if !ch.is_control() => {
            if picker.active_pane == ModelPickerPane::Reasoning
                && !key.modifiers.contains(KeyModifiers::ALT)
                && let Some(shortcut) = crate::model_role::ModelShortcutKey::new(ch)
            {
                return if press {
                    dispatch(Action::AssignShortcut(shortcut))
                } else {
                    KeyIntent::Noop
                };
            }
            dispatch(Action::InputChar(ch))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_session_picker_key(key: KeyEvent, editing: bool) -> KeyIntent {
    use crate::tui::session_picker::BrowserAction::*;
    let browse = |action| KeyIntent::Action(AppAction::Picker(PickerAction::SessionBrowse(action)));
    if editing && let Some(edit) = crate::tui::filter::Edit::from_key(key) {
        return browse(Change(edit));
    }
    if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
        return KeyIntent::Noop;
    }
    match key.code {
        KeyCode::Up => browse(Move(-1)),
        KeyCode::Down => browse(Move(1)),
        KeyCode::PageUp => browse(Move(-8)),
        KeyCode::PageDown => browse(Move(8)),
        KeyCode::Home => browse(Move(i16::MIN)),
        KeyCode::End => browse(Move(i16::MAX)),
        // Holding Enter after applying a filter must not resume a session.
        // Archive also moves the selection, so repeats could affect other rows.
        _ if key.kind != KeyEventKind::Press => KeyIntent::Noop,
        KeyCode::Esc if editing => browse(Cancel),
        KeyCode::Enter if editing => browse(Apply),
        _ if editing => KeyIntent::Noop,
        KeyCode::Char('/') => browse(Edit),
        KeyCode::Tab | KeyCode::BackTab => browse(SwitchView),
        KeyCode::Char('a' | 'A') => {
            KeyIntent::Action(AppAction::Picker(PickerAction::SessionToggleArchive))
        }
        KeyCode::Char('p' | 'P') => KeyIntent::Action(AppAction::Picker(PickerAction::History(
            crate::tui::event::HistoryAction::Open,
        ))),
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(PickerAction::SessionPickerSubmit)),
        // Laptops often have no Delete key.
        KeyCode::Delete | KeyCode::Backspace | KeyCode::Char('d' | 'D') => {
            KeyIntent::Action(AppAction::Picker(PickerAction::SessionPickerDeleteSelected))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_prompt_history_key(key: KeyEvent) -> KeyIntent {
    use crate::tui::event::PickerAction::{EditPromptFilter, MovePrompt, RecallPrompt};
    let action = if let Some(edit) = crate::tui::filter::Edit::from_key(key) {
        EditPromptFilter(edit)
    } else if key.modifiers.is_empty() {
        match key.code {
            KeyCode::Esc => return KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
            KeyCode::Up => MovePrompt(-1),
            KeyCode::Down => MovePrompt(1),
            KeyCode::PageUp => MovePrompt(-8),
            KeyCode::PageDown => MovePrompt(8),
            KeyCode::Enter if key.kind == KeyEventKind::Press => RecallPrompt,
            _ => return KeyIntent::Noop,
        }
    } else {
        return KeyIntent::Noop;
    };
    KeyIntent::Action(AppAction::Picker(action))
}

pub(super) fn map_plan_picker_key(key: KeyEvent) -> KeyIntent {
    use crate::tui::event::PlanPickerAction as Action;
    let dispatch = |action| KeyIntent::Action(AppAction::Picker(PickerAction::PlanPicker(action)));

    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Enter => dispatch(Action::Submit),
        KeyCode::Backspace => dispatch(Action::InputBackspace),
        KeyCode::Delete if action_press(key) => dispatch(Action::DeleteSelected),
        KeyCode::Up => dispatch(Action::Move(-1)),
        KeyCode::Down => dispatch(Action::Move(1)),
        KeyCode::PageUp => dispatch(Action::Move(-8)),
        KeyCode::PageDown => dispatch(Action::Move(8)),
        KeyCode::Home => dispatch(Action::Move(i16::MIN)),
        KeyCode::End => dispatch(Action::Move(i16::MAX)),
        KeyCode::Char(ch) => dispatch(Action::InputChar(ch)),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_plan_open_choice_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — close the choice prompt without opening a plan.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(PickerAction::PlanOpenChoiceSubmit)),
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(PickerAction::PlanOpenChoiceMove(-1))),
        KeyCode::Down | KeyCode::Tab => {
            KeyIntent::Action(AppAction::Picker(PickerAction::PlanOpenChoiceMove(1)))
        }
        KeyCode::Home => KeyIntent::Action(AppAction::Picker(PickerAction::PlanOpenChoiceMove(
            i16::MIN,
        ))),
        KeyCode::End => KeyIntent::Action(AppAction::Picker(PickerAction::PlanOpenChoiceMove(
            i16::MAX,
        ))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_start_plan_choice_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceSubmit)),
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceMove(-1))),
        KeyCode::Down | KeyCode::Tab => {
            KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceMove(1)))
        }
        KeyCode::Home => KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceMove(
            i16::MIN,
        ))),
        KeyCode::End => KeyIntent::Action(AppAction::Picker(PickerAction::StartPlanChoiceMove(
            i16::MAX,
        ))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_budget_warning_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Enter => KeyIntent::Action(AppAction::Picker(PickerAction::BudgetWarningSubmit)),
        KeyCode::Up => KeyIntent::Action(AppAction::Picker(PickerAction::BudgetWarningMove(-1))),
        KeyCode::Down | KeyCode::Tab => {
            KeyIntent::Action(AppAction::Picker(PickerAction::BudgetWarningMove(1)))
        }
        KeyCode::Home => {
            KeyIntent::Action(AppAction::Picker(PickerAction::BudgetWarningMove(i16::MIN)))
        }
        KeyCode::End => {
            KeyIntent::Action(AppAction::Picker(PickerAction::BudgetWarningMove(i16::MAX)))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_task_list_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — close the task list without taking action.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::TaskListMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::TaskListMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::TaskListMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::TaskListMove(i16::MAX))),
        KeyCode::Delete => KeyIntent::Action(AppAction::Modal(ModalAction::TaskListDeleteSelected)),
        _ => KeyIntent::Noop,
    }
}

/// The `/peers` view keymap: view-only, so only movement and the
/// shared close keys — no per-row action.
pub(super) fn map_peer_list_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — the /peers view is read-only.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::PeerListMove(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

/// The `/doctor` view keymap: read-only diagnostics, so only movement and the
/// shared close keys — Enter also closes since there is no per-row action.
pub(super) fn map_doctor_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Enter => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::DoctorMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::DoctorMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Modal(ModalAction::DoctorMove(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Modal(ModalAction::DoctorMove(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::DoctorMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::DoctorMove(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

/// `/refresh` modal keymap: view-only status report with arrow navigation.
/// Esc/Enter/q close; Up/Down move the selection.
pub(super) fn map_refresh_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Enter => {
            KeyIntent::Action(AppAction::Modal(ModalAction::RefreshClose))
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::RefreshClose))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::RefreshMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::RefreshMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Modal(ModalAction::RefreshMove(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Modal(ModalAction::RefreshMove(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::RefreshMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::RefreshMove(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

/// The `/episodes` view: arrows select an entry and page keys scroll the
/// selected entry's detail pane.
pub(super) fn map_episodes_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up | KeyCode::Char('k') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(-1)))
        }
        KeyCode::Down | KeyCode::Char('j') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(1)))
        }
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Char('r') => KeyIntent::Action(AppAction::Modal(ModalAction::DraftEpisodeRecall)),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::EpisodesMove(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

/// The `/usage` dashboard keymap: tab switching plus generic scroll/close.
pub(super) fn map_usage_dashboard_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — the dashboard is read-only.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardCycleTab(1)))
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardCycleTab(-1)))
        }
        KeyCode::Char(digit @ '1'..='6') => {
            let index = digit as usize - '1' as usize;
            KeyIntent::Action(AppAction::Modal(ModalAction::UsageDashboardSelectTab(
                UsageTab::ALL[index],
            )))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_subtask_list_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    let pane = match app.modal.as_ref() {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::SubtaskList { pane, .. })) => {
            *pane
        }
        _ => SubtaskListPane::List,
    };

    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — close the subtask list without taking action.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Tab | KeyCode::BackTab => {
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListTogglePane))
        }
        KeyCode::Enter | KeyCode::Right if pane == SubtaskListPane::List => KeyIntent::Action(
            AppAction::Modal(ModalAction::SubtaskListSetPane(SubtaskListPane::Detail)),
        ),
        KeyCode::Left if pane == SubtaskListPane::Detail => KeyIntent::Action(AppAction::Modal(
            ModalAction::SubtaskListSetPane(SubtaskListPane::List),
        )),
        KeyCode::Up if pane == SubtaskListPane::Detail => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1)))
        }
        KeyCode::Down if pane == SubtaskListPane::Detail => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1)))
        }
        KeyCode::PageUp if pane == SubtaskListPane::Detail => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8)))
        }
        KeyCode::PageDown if pane == SubtaskListPane::Detail => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)))
        }
        KeyCode::Home if pane == SubtaskListPane::Detail => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN)))
        }
        KeyCode::End if pane == SubtaskListPane::Detail => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX)))
        }
        // `m` overrides the selected agent's model/effort for future runs.
        KeyCode::Char('m') | KeyCode::Char('M') if pane == SubtaskListPane::List => {
            KeyIntent::Action(AppAction::Effect(EffectAction::SubtaskOverrideModel))
        }
        // `d` clears that override — back to the default (inherited) model.
        KeyCode::Char('d') | KeyCode::Char('D') if pane == SubtaskListPane::List => {
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskClearModelOverride))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(8))),
        KeyCode::Home => {
            KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(i16::MIN)))
        }
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::SubtaskListMove(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_context_modal_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    let mode = app.context_state().view_mode;
    let action = match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
            return KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal));
        }
        KeyCode::PageUp => {
            return KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8)));
        }
        KeyCode::PageDown => {
            return KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8)));
        }
        KeyCode::Tab => ContextAction::ContextToggleView,
        KeyCode::BackTab => ContextAction::ContextPreviousView,
        KeyCode::Enter => ContextAction::ContextToggleSelected,
        KeyCode::Right => ContextAction::ContextExpandSelected,
        KeyCode::Left => ContextAction::ContextCollapseSelected,
        KeyCode::Up => ContextAction::ContextMove(-1),
        KeyCode::Down => ContextAction::ContextMove(1),
        KeyCode::Home => ContextAction::ContextMove(i16::MIN),
        KeyCode::End => ContextAction::ContextMove(i16::MAX),
        // Only the overview and the entries it is built from can be changed.
        KeyCode::Char(letter) if mode.is_overview() || mode.is_ledger() => {
            match (letter.to_ascii_lowercase(), mode.is_overview()) {
                ('p', _) => ContextAction::ContextPinSelected,
                ('d', _) => ContextAction::ContextDropSelected,
                ('s', _) => ContextAction::ContextStubSelected,
                ('r', _) => ContextAction::ContextRestoreSelected,
                (' ', true) => ContextAction::ContextTickSelected,
                ('t', true) => ContextAction::ContextTickHinted,
                ('u', true) => ContextAction::ContextUndo,
                ('c', true) => ContextAction::ContextCompact,
                _ => return KeyIntent::Noop,
            }
        }
        _ => return KeyIntent::Noop,
    };
    KeyIntent::Action(AppAction::Context(action))
}

pub(super) fn map_sandbox_modal_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::End if key.modifiers == KeyModifiers::CONTROL => {
            KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollBottom))
        }
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => modal_action(SandboxAction::Move(-1)),
        KeyCode::Down => modal_action(SandboxAction::Move(1)),
        KeyCode::PageUp => modal_action(SandboxAction::Move(-8)),
        KeyCode::PageDown => modal_action(SandboxAction::Move(8)),
        KeyCode::Home => modal_action(SandboxAction::Move(i16::MIN)),
        KeyCode::End => modal_action(SandboxAction::Move(i16::MAX)),
        KeyCode::Left | KeyCode::Right => modal_action(SandboxAction::Toggle),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_mcp_servers_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Char(' ') => modal_action(McpServersAction::Toggle),
        KeyCode::Char('r') | KeyCode::Char('R') => modal_action(McpServersAction::Reload),
        KeyCode::Char('a') | KeyCode::Char('A') => modal_action(McpServersAction::Authorize),
        KeyCode::Up => modal_action(McpServersAction::Move(-1)),
        KeyCode::Down => modal_action(McpServersAction::Move(1)),
        KeyCode::Home => modal_action(McpServersAction::Move(i16::MIN)),
        KeyCode::End => modal_action(McpServersAction::Move(i16::MAX)),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_theme_picker_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => modal_action(ThemePickerAction::Cancel),
        KeyCode::Char('q') | KeyCode::Char('Q') => modal_action(ThemePickerAction::Cancel),
        KeyCode::Enter => modal_action(ThemePickerAction::Submit),
        KeyCode::Char('l') | KeyCode::Char('L') => {
            modal_action(ThemePickerAction::UseFor(Background::Light))
        }
        KeyCode::Char('d') | KeyCode::Char('D') => {
            modal_action(ThemePickerAction::UseFor(Background::Dark))
        }
        KeyCode::Up => modal_action(ThemePickerAction::Move(-1)),
        KeyCode::Down => modal_action(ThemePickerAction::Move(1)),
        KeyCode::PageUp => modal_action(ThemePickerAction::Move(-8)),
        KeyCode::PageDown => modal_action(ThemePickerAction::Move(8)),
        KeyCode::Home => modal_action(ThemePickerAction::Move(i16::MIN)),
        KeyCode::End => modal_action(ThemePickerAction::Move(i16::MAX)),
        _ => KeyIntent::Noop,
    }
}

/// Changes apply immediately. Holding an arrow may move the cursor, but
/// cycling a setting takes a fresh press. Enter closes the picker.
pub(super) fn map_mode_picker_key(key: KeyEvent) -> KeyIntent {
    if matches!(key.code, KeyCode::Left | KeyCode::Right) && !action_press(key) {
        return KeyIntent::Noop;
    }
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — close the picker without changing any axis.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => modal_action(ModePickerAction::Move(-1)),
        KeyCode::Down => modal_action(ModePickerAction::Move(1)),
        KeyCode::PageUp => modal_action(ModePickerAction::Move(-8)),
        KeyCode::PageDown => modal_action(ModePickerAction::Move(8)),
        KeyCode::Home => modal_action(ModePickerAction::Move(i16::MIN)),
        KeyCode::End => modal_action(ModePickerAction::Move(i16::MAX)),
        // Left cycles backward and Right advances the focused value.
        KeyCode::Left => modal_action(ModePickerAction::Cycle(-1)),
        KeyCode::Right => modal_action(ModePickerAction::Cycle(1)),
        KeyCode::Enter => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_settings_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::SettingsMove(i16::MAX))),
        // Left/Right cycle a Choice; Space and Enter activate the row (cycle a
        // Choice forward, or open the picker for a Model/Theme Action).
        KeyCode::Left => KeyIntent::Action(AppAction::Effect(EffectAction::SettingsCycle(-1))),
        KeyCode::Right => KeyIntent::Action(AppAction::Effect(EffectAction::SettingsCycle(1))),
        KeyCode::Char(' ') | KeyCode::Enter => {
            KeyIntent::Action(AppAction::Effect(EffectAction::SettingsActivate))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_onboarding_key(
    key: KeyEvent,
    step: crate::onboarding::FirstRunStep,
) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Up => KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingMove(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingMove(1))),
        KeyCode::Home => KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingMove(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingMove(i16::MAX))),
        KeyCode::Enter => KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingSubmit)),
        KeyCode::Char('s' | 'S')
            if step == crate::onboarding::FirstRunStep::Provider
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            KeyIntent::Action(AppAction::Effect(EffectAction::OnboardingSkip))
        }
        // Someone who starts typing a task has not seen this screen yet.
        KeyCode::Char(ch)
            if step == crate::onboarding::FirstRunStep::Safety
                && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
        {
            KeyIntent::Action(AppAction::Modal(ModalAction::OnboardingType(ch)))
        }
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_busy_command_key(key: KeyEvent) -> KeyIntent {
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Enter => modal_action(BusyCommandModalAction::Submit),
        KeyCode::Up => modal_action(BusyCommandModalAction::Move(-1)),
        KeyCode::Down => modal_action(BusyCommandModalAction::Move(1)),
        KeyCode::PageUp => modal_action(BusyCommandModalAction::Move(-8)),
        KeyCode::PageDown => modal_action(BusyCommandModalAction::Move(8)),
        KeyCode::Home => modal_action(BusyCommandModalAction::Move(i16::MIN)),
        KeyCode::End => modal_action(BusyCommandModalAction::Move(i16::MAX)),
        _ => KeyIntent::Noop,
    }
}

/// `/finish`. Fields take every printable key while they are edited, and only
/// `y` on the destination screen sends anything.
pub(super) fn map_finish_key(key: KeyEvent, form: &crate::tui::finish::FinishForm) -> KeyIntent {
    use crate::tui::finish::{FinishField, FinishInput, FinishStep, Side, TextInput};
    let input = if form.busy.is_some() {
        // A commit or push cannot be taken back halfway.
        return KeyIntent::Noop;
    } else if form.editing() {
        match key.code {
            KeyCode::Enter | KeyCode::Esc if key.kind == KeyEventKind::Press => {
                FinishInput::EndEdit
            }
            _ => match crate::tui::filter::Edit::from_key(key) {
                Some(edit) => FinishInput::Text(TextInput(edit)),
                None => return KeyIntent::Noop,
            },
        }
    } else {
        let publishing = matches!(form.step, FinishStep::Publish(_));
        let settling = matches!(form.step, FinishStep::Conflicts(_));
        match key.code {
            KeyCode::Esc => {
                return KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal));
            }
            KeyCode::Up => FinishInput::Move(-1),
            KeyCode::Down => FinishInput::Move(1),
            _ if !action_press(key) => return KeyIntent::Noop,
            KeyCode::Char('p') if settling => FinishInput::Keep(Side::Project),
            KeyCode::Char('a') if settling => FinishInput::Keep(Side::Agent),
            KeyCode::Char('b') if settling => FinishInput::Keep(Side::Both),
            KeyCode::Char('e') if settling => FinishInput::Keep(Side::Markers),
            KeyCode::Char('g') if settling => FinishInput::AskAgent,
            KeyCode::Enter if settling => FinishInput::Apply,
            _ if settling => return KeyIntent::Noop,
            KeyCode::Char('y' | 'Y') if publishing => FinishInput::Publish,
            KeyCode::Char('f') if publishing => FinishInput::Repair,
            KeyCode::Char('w') if publishing => FinishInput::Watch,
            KeyCode::Char('e') => FinishInput::Edit(FinishField::Message),
            _ if publishing => return KeyIntent::Noop,
            KeyCode::Enter => FinishInput::Commit(false),
            KeyCode::Char('p') => FinishInput::Commit(true),
            KeyCode::Char(' ') => FinishInput::Toggle,
            KeyCode::Char('b') => FinishInput::SwitchBranch,
            KeyCode::Char('n') => FinishInput::Edit(FinishField::Branch),
            KeyCode::Char('c') => FinishInput::Resolve,
            _ => return KeyIntent::Noop,
        }
    };
    KeyIntent::Action(AppAction::Effect(EffectAction::Finish(input)))
}

pub(super) fn map_rewind_picker_key(key: KeyEvent) -> KeyIntent {
    use crate::recovery::rewind::RewindMode;
    let action = match key.code {
        KeyCode::Up => AppAction::Effect(EffectAction::CheckpointMove(-1)),
        KeyCode::Down => AppAction::Effect(EffectAction::CheckpointMove(1)),
        KeyCode::Esc => AppAction::Modal(ModalAction::CloseModal),
        _ if !action_press(key) => return KeyIntent::Noop,
        KeyCode::Enter => AppAction::Effect(EffectAction::RewindSubmit(RewindMode::Both)),
        KeyCode::Char('c') if key.modifiers.is_empty() => {
            AppAction::Effect(EffectAction::RewindSubmit(RewindMode::Code))
        }
        KeyCode::Char('v') if key.modifiers.is_empty() => {
            AppAction::Effect(EffectAction::RewindSubmit(RewindMode::Conversation))
        }
        _ => return KeyIntent::Noop,
    };
    KeyIntent::Action(action)
}

pub(super) fn map_fork_picker_key(key: KeyEvent) -> KeyIntent {
    let action = match key.code {
        KeyCode::Up => AppAction::Effect(EffectAction::CheckpointMove(-1)),
        KeyCode::Down => AppAction::Effect(EffectAction::CheckpointMove(1)),
        KeyCode::Esc => AppAction::Modal(ModalAction::CloseModal),
        KeyCode::Enter if action_press(key) => AppAction::Effect(EffectAction::ForkSubmit),
        _ => return KeyIntent::Noop,
    };
    KeyIntent::Action(action)
}

/// Findings detail modal: ←/→ (or `[`/`]`) move between findings, Enter jumps
/// to the focused finding's source evidence when it still resolves in the
/// transcript (else closes), Up/Down scroll, Esc/q close.
pub(super) fn map_plan_finding_detail_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Left | KeyCode::Char('[') => KeyIntent::Action(AppAction::Transcript(
            TranscriptAction::CyclePlanFinding(-1),
        )),
        KeyCode::Right | KeyCode::Char(']') => {
            KeyIntent::Action(AppAction::Transcript(TranscriptAction::CyclePlanFinding(1)))
        }
        KeyCode::Enter => {
            if focused_finding_has_resolvable_evidence(app) {
                KeyIntent::Action(AppAction::Transcript(TranscriptAction::OpenFindingEvidence))
            } else {
                KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
            }
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

fn focused_finding_has_resolvable_evidence(app: &AppState) -> bool {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::PlanFindingDetail { index })) =
        app.modal
    else {
        return false;
    };
    app.plan
        .findings_in_severity_order()
        .get(index)
        .is_some_and(|finding| {
            finding
                .source_ids
                .iter()
                .any(|id| app.tool_activity(id).is_some())
        })
}

/// Fallback for the simple scrollable modals (Help, ToolDetail, BlockDetail,
/// DiffPreview, Confirm). Modals that handle their own keys intercept them in
/// `map_modal_key` before this is reached.
pub(super) fn map_generic_modal_key(key: KeyEvent, app: &AppState) -> KeyIntent {
    use crate::tui::event::ToolTab;
    if matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::ToolDetail { .. }
        ))
    ) && !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        let current = app.modal_ui.tool_tab as usize;
        let count = ToolTab::ALL.len();
        let index = match key.code {
            KeyCode::Char(n @ '1'..='4') => Some(n as usize - '1' as usize),
            KeyCode::Tab | KeyCode::Right => Some((current + 1) % count),
            KeyCode::BackTab | KeyCode::Left => Some((current + count - 1) % count),
            _ => None,
        };
        if let Some(i) = index {
            return KeyIntent::Action(AppAction::Transcript(TranscriptAction::SelectToolTab(
                ToolTab::ALL[i],
            )));
        }
    }
    if matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::ToolDetail { .. }
        ))
    ) && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D'))
        && let Some(ModalKind::Detail(crate::tui::event::DetailModal::ToolDetail { tool_id })) =
            app.modal.clone()
    {
        return KeyIntent::Action(AppAction::Transcript(TranscriptAction::OpenDiffPreview(
            tool_id,
        )));
    }
    if matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::SideQuestion(_)
        ))
    ) && key.code == KeyCode::Char('c')
        && key.modifiers.is_empty()
    {
        return KeyIntent::Action(AppAction::Modal(ModalAction::CopySideAnswer));
    }
    match key.code {
        KeyCode::Esc => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        KeyCode::Enter => KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal)),
        // q mirrors Esc — close the modal (Help, ToolDetail, BlockDetail,
        // DiffPreview, Confirm). Modals that handle `q` themselves
        // (PermissionPrompt, QuestionPrompt, text-input pickers) intercept
        // the key before this fallthrough fires.
        KeyCode::Char('q') | KeyCode::Char('Q') => {
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        }
        KeyCode::Up => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-1))),
        KeyCode::Down => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(1))),
        KeyCode::PageUp => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(-8))),
        KeyCode::PageDown => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(8))),
        KeyCode::Home => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN))),
        KeyCode::End => KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX))),
        _ => KeyIntent::Noop,
    }
}

pub(super) fn map_history_key(
    key: KeyEvent,
    state: &crate::tui::event::HistoryPicker,
) -> KeyIntent {
    use crate::tui::event::HistoryAction::*;
    let action = match key.code {
        KeyCode::Char('q' | 'Q') if !state.confirming && action_press(key) => {
            return KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal));
        }
        KeyCode::Esc | KeyCode::Left | KeyCode::Backspace if action_press(key) => {
            if state.confirming || state.project.is_some() {
                Back
            } else {
                Sessions
            }
        }
        KeyCode::Char('y') if state.confirming && action_press(key) => Confirm,
        _ if state.confirming => return KeyIntent::Noop,
        KeyCode::Delete | KeyCode::Char('d') if action_press(key) => Delete,
        KeyCode::Enter | KeyCode::Right if action_press(key) => Enter,
        KeyCode::Up => Move(-1),
        KeyCode::Down => Move(1),
        KeyCode::PageUp => Move(-8),
        KeyCode::PageDown => Move(8),
        KeyCode::Home => Move(i16::MIN),
        KeyCode::End => Move(i16::MAX),
        _ => return KeyIntent::Noop,
    };
    KeyIntent::Action(AppAction::Picker(PickerAction::History(action)))
}

#[cfg(test)]
mod tests {
    use crate::tui::event::ModalAction;

    use super::*;
    use crate::tui::memory_manager::{MemoryAddWizardState, MemoryWizardField, MemoryWizardStep};

    fn wizard_app(step: MemoryWizardStep, field: MemoryWizardField) -> AppState {
        let mut app = AppState::new("codex", "model".to_string(), "workspace".to_string(), None);
        app.modal = Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::MemoryAddWizard {
                state: Box::new(MemoryAddWizardState {
                    step,
                    field,
                    ..MemoryAddWizardState::default()
                }),
            },
        ));
        app
    }

    #[test]
    fn memory_wizard_accepts_q_while_editing_text() {
        let body_app = wizard_app(MemoryWizardStep::Body, MemoryWizardField::Description);
        assert!(matches!(
            map_memory_add_wizard_key(
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                &body_app
            ),
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryAddWizard(
                crate::tui::event::MemoryAddWizardAction::InputChar('q')
            )))
        ));

        let details_app = wizard_app(MemoryWizardStep::Details, MemoryWizardField::Description);
        assert!(matches!(
            map_memory_add_wizard_key(
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                &details_app
            ),
            KeyIntent::Action(AppAction::Modal(ModalAction::MemoryAddWizard(
                crate::tui::event::MemoryAddWizardAction::InputChar('q')
            )))
        ));
    }

    #[test]
    fn memory_wizard_still_closes_q_outside_text_editing() {
        let app = wizard_app(MemoryWizardStep::Details, MemoryWizardField::Tier);
        assert!(matches!(
            map_memory_add_wizard_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), &app),
            KeyIntent::Action(AppAction::Modal(ModalAction::CloseModal))
        ));
    }

    #[test]
    fn memory_manager_e_and_enter_open_edit() {
        for code in [KeyCode::Char('e'), KeyCode::Enter] {
            assert!(matches!(
                map_memory_manager_key(KeyEvent::new(code, KeyModifiers::NONE)),
                KeyIntent::Action(AppAction::Modal(ModalAction::MemoryManagerEdit))
            ));
        }
    }
}
