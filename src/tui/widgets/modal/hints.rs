//! The one place a modal footer's key hints are written.
//!
//! Every pair lives here as a per-kind constant or selector, and the renderers draw
//! `footer_hint_line(<that constant>)` instead of listing pairs of their own. The
//! [`footer_hints`] index maps the modal on screen to its constant, so the two
//! consistency tests can compare what a popup advertises against the keymap that
//! actually binds those keys.

use super::*;
use crate::tui::event::{DetailModal, ManagerModal, PickerModal};

pub(super) const SAVED_SEARCH: &[(&str, &str)] = &[("Enter", "search"), ("Esc", "cancel")];

/// Yes/no popups: the confirm pair every one of them draws.
pub(super) const YES_NO: &[(&str, &str)] = &[("Enter/Y", "confirm"), ("Esc/N", "cancel")];

pub(super) const CONFIRM_SCROLL: &[(&str, &str)] = &[("Up/Down", "scroll"), ("PgUp/PgDn", "page")];

/// The MCP manager's keys, shared by the renderer and the height it measures.
pub(super) const MCP_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "servers"),
    ("Space", "toggle"),
    ("r", "reload"),
    ("a", "authorize"),
    ("PgUp/PgDn", "methods"),
    ("Esc", "close"),
];
pub(super) fn mcp_hints(empty: bool) -> &'static [(&'static str, &'static str)] {
    if empty {
        &[("r", "reload"), ("Esc", "close")]
    } else {
        MCP_HINTS
    }
}

pub(super) fn task_hints(empty: bool) -> &'static [(&'static str, &'static str)] {
    if empty {
        &[("Esc", "close")]
    } else {
        TASK_HINTS
    }
}

pub(super) fn memory_hints(empty: bool) -> &'static [(&'static str, &'static str)] {
    if empty {
        &[("a", "add"), ("Esc", "close")]
    } else {
        MEMORY_MANAGER_HINTS
    }
}

/// The onboarding wizard's keys.
const ONBOARDING_HINTS: &[(&str, &str)] =
    &[("Up/Down", "move"), ("Enter", "continue"), ("Esc", "later")];
const ONBOARDING_START_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Enter", "continue"),
    ("S", "skip setup"),
    ("Esc", "later"),
];
pub(super) const REWIND_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("c", "code"),
    ("v", "conversation"),
    ("Enter", "both"),
    ("Esc", "cancel"),
];
pub(super) const FORK_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Enter", "create fork"),
    ("Esc", "cancel"),
];

pub(super) fn onboarding_hints(
    step: crate::onboarding::FirstRunStep,
) -> &'static [(&'static str, &'static str)] {
    if step == crate::onboarding::FirstRunStep::Provider {
        ONBOARDING_START_HINTS
    } else {
        ONBOARDING_HINTS
    }
}
/// The `/keys` reading surface: mouse-selectable text.
pub(super) const HELP_KEYS_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "scroll"),
    ("d-click", "copy word"),
    ("Esc", "close"),
];
/// The authorize picker's keys.
pub(super) const AUTHORIZE_PICKER_HINTS: &[(&str, &str)] = &[
    ("Type", "search"),
    ("Up/Down", "move"),
    ("Enter", "authorize"),
    ("Esc", "cancel"),
];
pub(super) const UNAUTHORIZE_PICKER_HINTS: &[(&str, &str)] = &[
    ("Type", "search"),
    ("Up/Down", "move"),
    ("Enter", "unauthorize"),
    ("Esc", "cancel"),
];

/// The memory wizard's keys for the step on screen.
pub(super) fn memory_wizard_hints(
    step: crate::tui::memory_manager::MemoryWizardStep,
) -> &'static [(&'static str, &'static str)] {
    use crate::tui::memory_manager::MemoryWizardStep;
    match step {
        MemoryWizardStep::Details => MEMORY_WIZARD_DETAILS,
        MemoryWizardStep::Body => MEMORY_WIZARD_BODY,
        MemoryWizardStep::Review => MEMORY_WIZARD_REVIEW,
    }
}

/// The command board's keys. `Tab` is deliberately absent: the board is a reading
/// surface and its mapper ignores it, which the two-way hint test enforces.
pub(super) const COMMAND_HELP_HINTS: &[(&str, &str)] =
    &[("Up/Down", "move"), ("Enter", "insert"), ("Esc", "close")];
/// The review-scope choice's keys.
pub(super) const REVIEW_SCOPE_HINTS: &[(&str, &str)] =
    &[("Up/Down", "move"), ("Enter", "review"), ("Esc", "cancel")];

pub(super) const DENIAL_HINTS: &[(&str, &str)] = &[("Enter", "deny and send"), ("Esc", "back")];
pub(super) const APPROVAL_ONCE: &[(&str, &str)] =
    &[("A/Enter", "once"), ("D/Esc", "deny"), ("E", "say why")];
/// What each choice that outlasts this one request does.
const ALLOW_SESSION: &str = "allow for this session";
const ALLOW_EXACT: &str = "allow exactly this for this session";
const ALLOW_EXACT_ESCAPE: &str = "allow exactly this escape for this session";
const ALLOW_SIMILAR: &str = "allow similar commands for this session";
const ALLOW_PROJECT: &str = "always allow in this project";
const DENY_PROJECT: &str = "always deny in this project";

/// The short form of a lasting choice, for a terminal too small to spell it
/// out. `None` for an answer that covers this request only.
pub(super) fn short_lasting_choice(label: &str) -> Option<&'static str> {
    Some(match label {
        ALLOW_SESSION => "session",
        ALLOW_EXACT => "exact",
        ALLOW_EXACT_ESCAPE => "exact escape",
        ALLOW_SIMILAR => "similar",
        ALLOW_PROJECT => "project allow",
        DENY_PROJECT => "never · project deny",
        _ => return None,
    })
}

pub(super) const APPROVAL_FAMILY: &[(&str, &str)] = &[
    ("A/Enter", "once"),
    ("S", ALLOW_EXACT),
    ("F", ALLOW_SIMILAR),
    ("P", ALLOW_PROJECT),
    ("D/Esc", "deny"),
    ("E", "say why"),
    ("N", DENY_PROJECT),
];
pub(super) fn permission_hints(
    scope: crate::interaction::ApprovalScope,
) -> &'static [(&'static str, &'static str)] {
    use crate::interaction::ApprovalScope;
    match scope {
        ApprovalScope::SuggestedFamily(_) => &[
            ("Enter/F", "similar"),
            ("A", "once"),
            ("S", ALLOW_EXACT),
            ("P", ALLOW_PROJECT),
            ("D/Esc", "deny"),
            ("E", "say why"),
            ("N", DENY_PROJECT),
        ],
        ApprovalScope::SuggestedHttpsRead => &[
            ("Enter/S", "resource this session"),
            ("A", "once"),
            ("D/Esc", "deny"),
            ("E", "say why"),
        ],
        ApprovalScope::CommandFamily(_) => APPROVAL_FAMILY,
        ApprovalScope::Once => APPROVAL_ONCE,
        ApprovalScope::Group(_) => &[
            ("A/Enter", "all once"),
            ("O", "one by one"),
            ("D/Esc", "deny all"),
            ("E", "say why"),
        ],
        _ => approval_hints(scope.project()),
    }
}

pub(super) fn sandbox_hints(
    kind: crate::interaction::SandboxEscalationKind,
) -> &'static [(&'static str, &'static str)] {
    use crate::interaction::{SandboxAccess, SandboxEscalationKind};
    match kind {
        SandboxEscalationKind::Family {
            access: SandboxAccess::Network,
            ..
        } => &[
            ("Enter", "network for similar"),
            ("A", "escape once"),
            ("S", ALLOW_EXACT_ESCAPE),
            ("D/Esc", "deny"),
            ("E", "say why"),
        ],
        SandboxEscalationKind::Family {
            access: SandboxAccess::Outside,
            ..
        } => &[
            ("Enter", "escape similar"),
            ("A", "once"),
            ("S", ALLOW_EXACT),
            ("D/Esc", "deny"),
            ("E", "say why"),
        ],
        _ if kind.session() => approval_hints(false),
        _ => APPROVAL_ONCE,
    }
}

const APPROVAL_PROJECT: &[(&str, &str)] = &[
    ("A/Enter", "once"),
    ("S", ALLOW_SESSION),
    ("P", ALLOW_PROJECT),
    ("D/Esc", "deny"),
    ("E", "say why"),
    ("N", DENY_PROJECT),
];
pub(super) const HOOK_TRUST: &[(&str, &str)] = &[
    ("A/Enter", "once"),
    ("S", ALLOW_SESSION),
    ("P", ALLOW_PROJECT),
    ("D/Esc", "deny"),
    ("N", DENY_PROJECT),
];
/// Approvals that cannot be scoped to the project (sandbox escalation).
const APPROVAL_SESSION: &[(&str, &str)] = &[
    ("A/Enter", "once"),
    ("S", ALLOW_SESSION),
    ("D/Esc", "deny"),
    ("E", "say why"),
];

/// The approval prompt's keys, with the project/never tiers only where the popup can
/// actually grant them.
pub(super) fn approval_hints(project: bool) -> &'static [(&'static str, &'static str)] {
    if project {
        APPROVAL_PROJECT
    } else {
        APPROVAL_SESSION
    }
}

const QUESTION_SINGLE: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Enter", "select"),
    ("Tab", "hide · /questions to reopen"),
    ("Esc", "cancel"),
];
const QUESTION_MULTI: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Space", "toggle"),
    ("Enter", "answer"),
    ("Tab", "hide · /questions to reopen"),
    ("Esc", "cancel"),
];

/// After typing at a question: the text is safe, and Enter does not answer.
const QUESTION_TYPED: &[(&str, &str)] = &[
    ("Up/Down", "choose first, your text is kept in the input"),
    ("Esc", "cancel"),
];

const QUESTION_TEXT: &[(&str, &str)] = &[
    ("Enter", "answer"),
    ("Tab", "hide · /questions to reopen"),
    ("Esc", "cancel"),
];

pub(super) fn custom_question_hints(
    mode: &crate::tui::event::QuestionMode,
    multiple: bool,
    typed: bool,
) -> Option<&'static [(&'static str, &'static str)]> {
    use crate::tui::event::QuestionMode;
    match mode {
        QuestionMode::Fixed => None,
        QuestionMode::Other | QuestionMode::Note(_) => {
            Some(&[("Enter", "answer"), ("Esc", "back"), ("Tab", "hide")])
        }
        QuestionMode::Choose if typed => None,
        QuestionMode::Choose if multiple => Some(&[
            ("Space", "toggle"),
            ("F2", "Other…"),
            ("F3", "note on checked"),
            ("Enter", "answer"),
            ("Tab", "hide"),
            ("Esc", "cancel"),
        ]),
        QuestionMode::Choose => Some(&[
            ("Up/Down", "move"),
            ("F2", "Other…"),
            ("F3", "note"),
            ("Enter", "answer"),
            ("Tab", "hide"),
            ("Esc", "cancel"),
        ]),
    }
}

/// What a question accepts, which decides its keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuestionInput {
    OneChoice,
    AnyChoices,
    Text,
}

impl QuestionInput {
    pub(super) fn of(options: &[crate::interaction::QuestionOption], multiple: bool) -> Self {
        if options.is_empty() {
            Self::Text
        } else if multiple {
            Self::AnyChoices
        } else {
            Self::OneChoice
        }
    }
}

/// The question prompt's keys. `typed` means text went to the message box, so
/// Enter waits for a deliberate choice.
pub(super) fn question_hints(
    input: QuestionInput,
    typed: bool,
) -> &'static [(&'static str, &'static str)] {
    match input {
        QuestionInput::Text => QUESTION_TEXT,
        _ if typed => QUESTION_TYPED,
        QuestionInput::AnyChoices => QUESTION_MULTI,
        QuestionInput::OneChoice => QUESTION_SINGLE,
    }
}

pub(super) const API_KEY_PLAIN: &[(&str, &str)] = &[
    ("Ctrl+P", "storage"),
    ("Enter", "submit"),
    ("Esc", "cancel"),
];
pub(super) const API_KEY_ORIGIN: &[(&str, &str)] = &[
    ("Tab", "field"),
    ("Left/Right", "origin"),
    ("Ctrl+P", "storage"),
    ("Enter", "submit"),
    ("Esc", "cancel"),
];
pub(super) const API_KEY_ENDPOINT: &[(&str, &str)] = &[
    ("Tab/Shift+Tab", "field"),
    ("Ctrl+P", "storage"),
    ("Enter", "submit"),
    ("Esc", "cancel"),
];

/// Reading surfaces: scroll and dismiss.
pub(super) const SCROLL_CLOSE: &[(&str, &str)] = &[("Up/Down", "scroll"), ("Esc", "close")];
/// The usage dashboard: tabs, scroll, dismiss.
pub(super) const USAGE_HINTS: &[(&str, &str)] = &[
    ("Tab/1-6", "switch tab"),
    ("Up/Down", "scroll"),
    ("Esc", "close"),
];
/// `/sessions`, `/plans` and the pickers whose renderer draws without an
/// `AppState`; the table below shares these so the pairs still live in one file.
pub(super) fn history_hints(
    state: &crate::tui::event::HistoryPicker,
) -> &'static [(&'static str, &'static str)] {
    if state.confirming {
        &[("y", "delete permanently"), ("Esc", "cancel")]
    } else if state.project.is_some() {
        &[
            ("Up/Down", "move"),
            ("Del/d", "delete"),
            ("Esc", "projects"),
        ]
    } else if state.projects.is_empty() {
        &[("Esc", "back"), ("q", "close")]
    } else {
        &[
            ("Up/Down", "move"),
            ("Enter", "sessions"),
            ("Del/d", "delete"),
            ("Esc", "back"),
            ("q", "close"),
        ]
    }
}
pub(super) fn session_picker_hints(
    picker: &crate::tui::session_picker::SessionPicker,
) -> &'static [(&'static str, &'static str)] {
    if picker.editing() {
        &[
            ("Type", "title, model or #ID"),
            ("Left/Right", "edit"),
            ("Ctrl+U", "clear"),
            ("Enter", "apply"),
            ("Esc", "cancel"),
        ]
    } else if picker.view == crate::tui::session_picker::SessionView::Archived {
        &[
            ("/", "filter"),
            ("Tab", "recent"),
            ("a", "restore"),
            ("Enter", "Restore & resume"),
            ("Up/Down", "move"),
            ("PgUp/PgDn", "page"),
            ("p", "projects"),
            ("d", "delete"),
            ("Esc", "close"),
        ]
    } else {
        &[
            ("/", "filter"),
            ("Tab", "archived"),
            ("a", "archive"),
            ("Enter", "resume"),
            ("Up/Down", "move"),
            ("PgUp/PgDn", "page"),
            ("p", "projects"),
            ("d", "delete"),
            ("Esc", "close"),
        ]
    }
}
pub(super) const PROMPT_HISTORY_HINTS: &[(&str, &str)] =
    &[("Up/Down", "move"), ("Enter", "insert"), ("Esc", "close")];

pub(super) const PLAN_PICKER_HINTS: &[(&str, &str)] = &[
    ("Type", "search"),
    ("Up/Down", "move"),
    ("Enter", "open"),
    ("Del", "delete"),
    ("Esc", "close"),
];
pub(super) const PLAN_OPEN_CHOICE_HINTS: &[(&str, &str)] = &[("Enter", "open"), ("Esc", "cancel")];
pub(super) const START_PLAN_CHOICE_HINTS: &[(&str, &str)] =
    &[("Enter", "start"), ("Esc", "cancel")];
pub(super) const BUDGET_WARNING_HINTS: &[(&str, &str)] = &[("Enter", "choose"), ("Esc", "go back")];
pub(super) const THEME_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Enter", "save"),
    ("L/D", "use when light/dark"),
    ("Esc", "cancel"),
];
pub(super) const MODE_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Left/Right", "cycle"),
    ("Enter/Esc", "close"),
];
pub(super) const BUSY_HINTS: &[(&str, &str)] =
    &[("Up/Down", "move"), ("Enter", "select"), ("Esc", "close")];
pub(super) const DOCTOR_HINTS: &[(&str, &str)] = &[("Up/Down", "move"), ("Enter/Esc", "close")];
pub(super) const REFRESH_HINTS: &[(&str, &str)] = &[("Up/Down", "move"), ("Esc/Enter", "close")];
pub(super) const PEERS_HINTS: &[(&str, &str)] = &[("Up/Down", "move"), ("Esc", "close")];
pub(super) const TASK_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("PgUp/PgDn", "page"),
    ("Del", "remove"),
    ("Esc", "close"),
];
pub(super) const EPISODE_HINTS: &[(&str, &str)] =
    &[("Up/Down", "move"), ("PgUp/PgDn", "page"), ("Esc", "close")];
pub(super) const ARCHIVED_EPISODE_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("PgUp/PgDn", "page"),
    ("r", "draft recall"),
    ("Esc", "close"),
];

pub(super) fn episode_hints(
    rows: &[crate::context_view::EpisodeReport],
    cursor: usize,
) -> &'static [(&'static str, &'static str)] {
    if rows
        .get(cursor)
        .is_some_and(|row| row.archived_messages > 0)
    {
        ARCHIVED_EPISODE_HINTS
    } else {
        EPISODE_HINTS
    }
}

pub(super) const SKILL_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("PgUp/PgDn", "page"),
    ("Space", "enable/disable"),
    ("Enter", "load/unload"),
    ("Esc", "close"),
];
pub(super) const PERMISSIONS_SEARCHING_HINTS: &[(&str, &str)] =
    &[("Esc/Enter", "done"), ("Type", "filter")];
pub(super) const PERMISSIONS_HINTS: &[(&str, &str)] =
    &[("/", "search"), ("d", "delete"), ("Esc", "close")];
pub(super) const MEMORY_MANAGER_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("PgUp/PgDn", "page detail"),
    ("Space", "enable/disable"),
    ("a", "add"),
    ("e/Enter", "edit"),
    ("d/Delete", "delete"),
    ("Esc", "close"),
];
pub(super) const PROVIDER_SEARCHING_HINTS: &[(&str, &str)] =
    &[("Enter", "detail"), ("Esc", "done"), ("Type", "filter")];
/// The provider list's management shortcuts. `d` is contextual (remove a custom
/// provider, disable or re-enable a built-in), so its label stays a verb.
pub(super) const PROVIDER_MANAGER_HINTS: &[(&str, &str)] = &[
    ("/", "search"),
    ("a", "add"),
    ("e", "edit"),
    ("d", "manage"),
    ("Esc", "close"),
];
pub(super) const PROVIDER_FILTERED_HINTS: &[(&str, &str)] = &[
    ("/", "search"),
    ("a", "add"),
    ("e", "edit"),
    ("d", "manage"),
    ("Esc", "clear"),
];
pub(super) const PROVIDER_DETAIL_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "scroll"),
    ("PgUp/PgDn", "page"),
    ("d-click", "copy word"),
    ("Esc", "back"),
];
pub(super) const SUBTASK_LIST_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("PgUp/PgDn", "page"),
    ("Tab/Right", "detail"),
    ("m", "model"),
    ("d", "default"),
    ("Esc", "close"),
];
pub(super) const SUBTASK_DETAIL_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "scroll"),
    ("PgUp/PgDn", "page"),
    ("Tab/Left", "list"),
    ("Esc", "close"),
];
pub(super) const SANDBOX_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Left/Right", "toggle"),
    ("Esc", "close"),
];
pub(super) const AGENT_BROWSER_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Enter/e", "edit"),
    ("Space/t", "enable/disable"),
    ("a", "add"),
    ("d/Delete", "delete"),
    ("Esc", "close"),
];
pub(super) const SETTINGS_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Left/Right", "cycle"),
    ("Space/Enter", "change"),
    ("Esc", "close"),
];
pub(super) const PERMISSIONS_FILTERED_HINTS: &[(&str, &str)] =
    &[("/", "search"), ("d", "delete"), ("Esc", "clear")];
/// Reading surfaces whose text is mouse-selectable.
pub(super) const SCROLL_COPY: &[(&str, &str)] = &[
    ("Up/Down", "scroll"),
    ("d-click", "copy word"),
    ("Esc", "close"),
];
pub(super) fn tool_hints(
    activity: Option<&ToolActivity>,
) -> &'static [(&'static str, &'static str)] {
    if activity.is_some_and(|tool| tool.shown_diff().is_some()) {
        SCROLL_DIFF_COPY
    } else {
        TOOL_HINTS
    }
}

const TOOL_HINTS: &[(&str, &str)] = &[
    ("Up/Down", "scroll"),
    ("F7", "find"),
    ("d-click", "copy word"),
    ("Esc", "close"),
];
/// The same, plus the diff shortcut a tool card offers when it has a diff.
pub(super) const SCROLL_DIFF_COPY: &[(&str, &str)] = &[
    ("Up/Down", "scroll"),
    ("F7", "find"),
    ("d", "diff"),
    ("d-click", "copy word"),
    ("Esc", "close"),
];

pub(super) const MODEL_PICKER_CHOOSE: &[(&str, &str)] = &[
    ("Left/Right/Tab", "pane"),
    ("Up/Down", "move"),
    ("Enter", "select"),
    // A letter types into the filter here, so say so; the assignment cue takes its
    // place in the Reasoning pane, where a letter really does bind a shortcut.
    ("letter", "filter"),
    ("Esc", "cancel"),
];
/// The same, while the Reasoning pane owns the bare-letter assignment.
const MODEL_PICKER_ASSIGN: &[(&str, &str)] = &[
    ("Left/Right/Tab", "pane"),
    ("Up/Down", "move"),
    ("Enter", "select"),
    ("letter", "assign shortcut"),
    ("Esc", "cancel"),
];
/// The Size pane takes typed digits.
const MODEL_PICKER_SIZE: &[(&str, &str)] = &[
    ("Left/Right/Tab", "pane"),
    ("Up/Down", "move"),
    ("Enter", "select"),
    ("digits", "your own size"),
    ("Esc", "cancel"),
];

const MEMORY_WIZARD_DETAILS: &[(&str, &str)] = &[
    ("Tab", "body"),
    ("Up/Down", "field"),
    ("Space", "cycle"),
    ("Enter", "body"),
    ("Esc", "cancel"),
];
const MEMORY_WIZARD_BODY: &[(&str, &str)] = &[
    ("Tab", "review"),
    ("Enter", "newline"),
    ("Shift+Tab", "details"),
    ("Esc", "cancel"),
];
const MEMORY_WIZARD_REVIEW: &[(&str, &str)] = &[
    ("PgUp/PgDn", "scroll"),
    ("Enter", "save"),
    ("Shift+Tab", "body"),
    ("Esc", "cancel"),
];

const AGENT_COMPOSER_REVIEW: &[(&str, &str)] = &[
    ("PgUp/PgDn", "scroll"),
    ("Enter", "save"),
    ("Shift+Tab", "back"),
    ("Esc", "cancel"),
];

/// The hint rows every modal footer ends with, keyed by the modal on screen.
///
/// The match is exhaustive over `ModalKind`'s payload, so a new popup cannot ship
/// without deciding what its footer says.
pub(super) fn footer_hints(app: &AppState) -> &'static [(&'static str, &'static str)] {
    let Some(kind) = app.modal.as_ref() else {
        return &[];
    };
    match kind {
        ModalKind::Wizard(crate::tui::event::WizardModal::Onboarding { step, .. }) => {
            onboarding_hints(*step)
        }
        ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { state }) => {
            local_model_step_hints(state.step)
        }
        ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state }) => {
            memory_wizard_hints(state.step)
        }
        ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state }) => {
            agent_composer_hints(state)
        }
        ModalKind::Detail(detail) => detail_hints(app, detail),
        ModalKind::Picker(PickerModal::ModelPicker { state, .. }) => {
            model_picker_hints(state.active_pane)
        }
        ModalKind::Picker(PickerModal::History(state)) => history_hints(state),
        ModalKind::Picker(PickerModal::PromptHistory { .. }) => PROMPT_HISTORY_HINTS,
        ModalKind::Picker(PickerModal::SessionPicker(picker)) => session_picker_hints(picker),
        ModalKind::Picker(PickerModal::PlanPicker { .. }) => PLAN_PICKER_HINTS,
        ModalKind::Picker(PickerModal::PlanOpenChoice { .. }) => PLAN_OPEN_CHOICE_HINTS,
        ModalKind::Picker(PickerModal::StartPlanChoice { .. }) => START_PLAN_CHOICE_HINTS,
        ModalKind::Picker(PickerModal::BudgetWarning { .. }) => BUDGET_WARNING_HINTS,
        ModalKind::Picker(PickerModal::ReviewScopePicker { .. }) => REVIEW_SCOPE_HINTS,
        ModalKind::Picker(PickerModal::Finish(form)) => super::finish::finish_hints(form),
        ModalKind::Picker(PickerModal::RewindPicker { .. }) => REWIND_HINTS,
        ModalKind::Picker(PickerModal::ForkPicker { .. }) => FORK_HINTS,
        ModalKind::Picker(PickerModal::AuthorizeProviderPicker { .. }) => AUTHORIZE_PICKER_HINTS,
        ModalKind::Picker(PickerModal::UnauthorizeProviderPicker { .. }) => {
            UNAUTHORIZE_PICKER_HINTS
        }
        ModalKind::Picker(PickerModal::ThemePicker { .. }) => THEME_HINTS,
        ModalKind::Picker(PickerModal::ModePicker { .. }) => MODE_HINTS,
        ModalKind::Manager(ManagerModal::AgentBrowser { .. }) => AGENT_BROWSER_HINTS,
        ModalKind::Manager(ManagerModal::ProviderManager {
            filter, searching, ..
        }) => provider_manager_hints(*searching, filter),
        ModalKind::Manager(ManagerModal::PermissionsManager {
            filter, searching, ..
        }) => permissions_hints(*searching, filter),
        ModalKind::Manager(ManagerModal::ProviderDetail { .. }) => PROVIDER_DETAIL_HINTS,
        ModalKind::Manager(ManagerModal::SkillManager { .. }) => SKILL_HINTS,
        ModalKind::Manager(ManagerModal::MemoryManager { rows, .. }) => {
            memory_hints(rows.is_empty())
        }
        ModalKind::Manager(ManagerModal::Settings { .. }) => SETTINGS_HINTS,
        ModalKind::Manager(ManagerModal::McpServers { rows, .. }) => mcp_hints(rows.is_empty()),
        ModalKind::Manager(ManagerModal::SandboxStatus { .. }) => SANDBOX_HINTS,
        ModalKind::Manager(ManagerModal::Doctor { .. }) => DOCTOR_HINTS,
        ModalKind::Manager(ManagerModal::TaskList { tasks, .. }) => task_hints(tasks.is_empty()),
        ModalKind::Manager(ManagerModal::PeerList { .. }) => PEERS_HINTS,
        ModalKind::Manager(ManagerModal::SubtaskList { pane, .. }) => subtask_hints(*pane),
        ModalKind::Confirm(crate::tui::event::ConfirmModal::Unauthorize { .. })
        | ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDelete { .. })
        | ModalKind::Confirm(crate::tui::event::ConfirmModal::SessionDelete { .. })
        | ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDiscard { .. })
        | ModalKind::Confirm(crate::tui::event::ConfirmModal::ProviderRemove { .. })
        | ModalKind::Confirm(crate::tui::event::ConfirmModal::AgentDelete { .. }) => YES_NO,
    }
}
fn detail_hints(app: &AppState, detail: &DetailModal) -> &'static [(&'static str, &'static str)] {
    if matches!(
        app.modal_ui.confirmation,
        Some(crate::tui::event::PendingConfirmation::Denial { .. })
    ) {
        return DENIAL_HINTS;
    }
    match detail {
        DetailModal::PermissionPrompt { scope, .. } => permission_hints(*scope),
        DetailModal::WebDomainPrompt { .. } | DetailModal::ExtensionToolPrompt { .. } => {
            approval_hints(true)
        }
        DetailModal::HookTrustPrompt { .. } => HOOK_TRUST,
        DetailModal::SandboxEscalationPrompt { kind, .. } => sandbox_hints(*kind),
        DetailModal::QuestionPrompt {
            options, multiple, ..
        } => custom_question_hints(
            &app.modal_ui.question_mode,
            *multiple,
            app.modal_ui.typed_at_question,
        )
        .unwrap_or_else(|| {
            question_hints(
                QuestionInput::of(options, *multiple),
                app.modal_ui.typed_at_question,
            )
        }),
        DetailModal::ApiKeyPrompt { provider_id, .. } => api_key_hints(app, provider_id),
        DetailModal::Help => HELP_KEYS_HINTS,
        DetailModal::CommandHelp => COMMAND_HELP_HINTS,
        DetailModal::PlainText { .. }
        | DetailModal::PerfReport { .. }
        | DetailModal::WhatsNew { .. } => SCROLL_CLOSE,
        DetailModal::SideQuestion(text) => super::side_question::hints(text),
        DetailModal::ToolDetail { tool_id } => tool_hints(app.tool_activity(tool_id)),
        DetailModal::SavedSearch(_) => SAVED_SEARCH,
        DetailModal::Inspect(_) => &[("Esc", "back")],
        DetailModal::BlockDetail { .. } | DetailModal::DiffPreview { .. } => SCROLL_COPY,
        DetailModal::PlanFindingDetail { .. } => &[
            ("Left/Right", "finding"),
            ("Up/Down", "scroll"),
            ("Esc", "close"),
        ],
        DetailModal::Context(_) => context_hints(app),
        DetailModal::Refresh { .. } => REFRESH_HINTS,
        DetailModal::Episodes { rows, cursor } => episode_hints(rows, *cursor),
        DetailModal::UsageDashboard { .. } => USAGE_HINTS,
        DetailModal::BusyCommand { .. } => BUSY_HINTS,
    }
}

/// The local-model wizard keeps its submit verb step-specific on the first hint row.
const LOCAL_MODEL_BASE_TEST: &[(&str, &str)] = &[
    ("Enter", "test connection / load models"),
    ("Esc", "cancel"),
    ("Left", "back"),
];
const LOCAL_MODEL_BASE_METADATA: &[(&str, &str)] =
    &[("Enter", "metadata"), ("Esc", "cancel"), ("Left", "back")];
const LOCAL_MODEL_BASE_REVIEW: &[(&str, &str)] = &[
    ("PgUp/PgDn", "scroll"),
    ("Enter", "write"),
    ("Esc", "cancel"),
    ("Left", "back"),
];

const LOCAL_MODEL_SETUP: &[(&str, &str)] = &[
    ("Tab/Up/Down", "field"),
    ("Left/Right", "cursor / option"),
    ("Home/End", "text start/end"),
];
const LOCAL_MODEL_SELECT: &[(&str, &str)] = &[
    ("Up/Down", "move"),
    ("Space", "select"),
    ("Type", "add manual model"),
];
const LOCAL_MODEL_METADATA: &[(&str, &str)] = &[
    ("Up/Down", "model"),
    ("Tab", "field"),
    ("Space", "toggle tools"),
];
const LOCAL_MODEL_REVIEW: &[(&str, &str)] = &[("Review", "only")];

/// The first (step-independent) hint row of the local-model wizard.
pub(super) fn local_model_base_hints(
    step: crate::tui::local_model_wizard::LocalModelWizardStep,
) -> &'static [(&'static str, &'static str)] {
    use crate::tui::local_model_wizard::LocalModelWizardStep;
    match step {
        LocalModelWizardStep::Setup => LOCAL_MODEL_BASE_TEST,
        LocalModelWizardStep::SelectModels => LOCAL_MODEL_BASE_METADATA,
        LocalModelWizardStep::Metadata => {
            &[("Enter", "review"), ("Esc", "cancel"), ("Left", "back")]
        }
        LocalModelWizardStep::Review => LOCAL_MODEL_BASE_REVIEW,
    }
}

pub(super) fn local_model_step_hints(
    step: crate::tui::local_model_wizard::LocalModelWizardStep,
) -> &'static [(&'static str, &'static str)] {
    use crate::tui::local_model_wizard::LocalModelWizardStep;
    match step {
        LocalModelWizardStep::Setup => LOCAL_MODEL_SETUP,
        LocalModelWizardStep::SelectModels => LOCAL_MODEL_SELECT,
        LocalModelWizardStep::Metadata => LOCAL_MODEL_METADATA,
        LocalModelWizardStep::Review => LOCAL_MODEL_REVIEW,
    }
}

/// The provider list's keys: while typing, only the search-exit hint is relevant;
/// otherwise the management shortcuts plus how to start or clear a search. One
/// chooser, called by the renderer and by [`footer_hints`], so the branch exists
/// once.
pub(super) fn provider_manager_hints(
    searching: bool,
    filter: &str,
) -> &'static [(&'static str, &'static str)] {
    if searching {
        PROVIDER_SEARCHING_HINTS
    } else if filter.is_empty() {
        PROVIDER_MANAGER_HINTS
    } else {
        PROVIDER_FILTERED_HINTS
    }
}

/// The permissions list's keys, chosen the same way as the provider list's.
pub(super) fn permissions_hints(
    searching: bool,
    filter: &str,
) -> &'static [(&'static str, &'static str)] {
    if searching {
        PERMISSIONS_SEARCHING_HINTS
    } else if filter.is_empty() {
        PERMISSIONS_HINTS
    } else {
        PERMISSIONS_FILTERED_HINTS
    }
}

/// The subagent list's keys, which follow the focused pane.
pub(super) fn subtask_hints(
    pane: crate::tui::event::SubtaskListPane,
) -> &'static [(&'static str, &'static str)] {
    if pane == crate::tui::event::SubtaskListPane::Detail {
        SUBTASK_DETAIL_HINTS
    } else {
        SUBTASK_LIST_HINTS
    }
}

/// The model picker's keys: the Reasoning pane is the one that assigns shortcuts
/// from a bare letter.
pub(super) fn model_picker_hints(
    pane: crate::tui::app::ModelPickerPane,
) -> &'static [(&'static str, &'static str)] {
    use crate::tui::app::ModelPickerPane::{Model, Provider, Reasoning, Size};
    match pane {
        Reasoning => MODEL_PICKER_ASSIGN,
        Size => MODEL_PICKER_SIZE,
        Provider | Model => MODEL_PICKER_CHOOSE,
    }
}

/// The authorize prompt's keys: the form shape decides which fields exist.
pub(super) fn api_key_hints(
    app: &AppState,
    provider_id: &str,
) -> &'static [(&'static str, &'static str)] {
    if app.provider_uses_endpoint_auth_form(provider_id) {
        API_KEY_ENDPOINT
    } else if app.auth_form().is_none_or(|form| form.origins.is_empty()) {
        API_KEY_PLAIN
    } else {
        API_KEY_ORIGIN
    }
}

const CONTEXT_OVERVIEW: &[(&str, &str)] = &[
    ("Enter", "open"),
    ("c", "compact now"),
    ("Tab", "details"),
    ("Esc", "close"),
];
const CONTEXT_OVERVIEW_UNDO: &[(&str, &str)] = &[
    ("Enter", "open"),
    ("u", "undo"),
    ("c", "compact now"),
    ("Tab", "details"),
    ("Esc", "close"),
];
const CONTEXT_ITEM: &[(&str, &str)] = &[
    ("Space", "tick"),
    ("s", "shorten"),
    ("d", "leave out"),
    ("p", "keep"),
    ("c", "compact"),
    ("Esc", "close"),
];
const CONTEXT_ITEM_UNDO: &[(&str, &str)] = &[
    ("Space", "tick"),
    ("s", "shorten"),
    ("d", "leave out"),
    ("p", "keep"),
    ("u", "undo"),
    ("Esc", "close"),
];
const CONTEXT_MESSAGE: &[(&str, &str)] = &[
    ("Space", "tick"),
    ("d", "leave out"),
    ("p", "keep"),
    ("c", "compact"),
    ("Esc", "close"),
];
const CONTEXT_MESSAGE_UNDO: &[(&str, &str)] = &[
    ("Space", "tick"),
    ("d", "leave out"),
    ("p", "keep"),
    ("u", "undo"),
    ("Esc", "close"),
];
const CONTEXT_SUMMARY: &[(&str, &str)] = &[
    ("Space", "tick"),
    ("r", "restore"),
    ("d", "leave out"),
    ("p", "keep"),
    ("Esc", "close"),
];

pub(super) fn context_hints(app: &AppState) -> &'static [(&'static str, &'static str)] {
    let state = app.context_state();
    match state.view_mode {
        crate::tui::app::ContextViewMode::Overview => {
            let targets = app
                .inspector()
                .map(|view| view.overview_targets())
                .unwrap_or_default();
            let undo = !state.overview.undo.is_empty();
            if targets.iter().any(|item| item.controls.restore) {
                CONTEXT_SUMMARY
            } else if targets.iter().any(|item| item.controls.leave_out)
                && !targets.iter().any(|item| item.controls.shorten)
            {
                if undo {
                    CONTEXT_MESSAGE_UNDO
                } else {
                    CONTEXT_MESSAGE
                }
            } else if targets.iter().any(|item| item.controls.any()) {
                if undo {
                    CONTEXT_ITEM_UNDO
                } else {
                    CONTEXT_ITEM
                }
            } else if undo {
                CONTEXT_OVERVIEW_UNDO
            } else {
                CONTEXT_OVERVIEW
            }
        }
        crate::tui::app::ContextViewMode::Wire => &[
            ("Up/Down", "move"),
            ("Enter", "expand/collapse"),
            ("Tab", "turns"),
            ("Esc", "close"),
        ],
        crate::tui::app::ContextViewMode::Turns => &[
            ("Up/Down", "move"),
            ("Enter", "expand/collapse"),
            ("Tab", "overview"),
            ("Esc", "close"),
        ],
        crate::tui::app::ContextViewMode::Ledger => &[
            ("Up/Down", "move"),
            ("Enter", "expand/collapse"),
            ("p/d/s/r", "edit"),
            ("Tab", "request"),
            ("Esc", "close"),
        ],
    }
}

pub(super) fn agent_composer_hints(
    state: &crate::tui::agent_composer::AgentComposerState,
) -> &'static [(&'static str, &'static str)] {
    use crate::tui::agent_composer::{AgentComposerField, AgentComposerStep};
    if state.is_builtin_subagent() {
        return match state.step {
            AgentComposerStep::Details => {
                &[("Enter", "choose"), ("d", "delete"), ("Tab", "review")]
            }
            AgentComposerStep::Review => AGENT_COMPOSER_REVIEW,
            AgentComposerStep::Tools | AgentComposerStep::Prompt => &[],
        };
    }
    match state.step {
        AgentComposerStep::Details => match state.field {
            AgentComposerField::Name | AgentComposerField::Description => {
                &[("Left/Right", "edit"), ("Tab", "tools")]
            }
            AgentComposerField::DefinitionKind
            | AgentComposerField::Location
            | AgentComposerField::Color
            | AgentComposerField::View => &[("Left/Right", "cycle"), ("Tab", "tools")],
            AgentComposerField::Model | AgentComposerField::BackupModel => {
                &[("Enter", "choose"), ("d", "delete"), ("Tab", "tools")]
            }
        },
        AgentComposerStep::Tools => &[("Up/Down", "move"), ("Space", "toggle"), ("Tab", "prompt")],
        AgentComposerStep::Prompt => &[
            ("Enter", "newline"),
            ("Ctrl+G", "extend description"),
            ("Tab", "review"),
        ],
        AgentComposerStep::Review => AGENT_COMPOSER_REVIEW,
    }
}
