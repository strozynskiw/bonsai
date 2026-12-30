use crate::tui::event::CoreAction;
use std::time::{Duration, Instant};

use crate::tui::app::AppState;
use crate::tui::event::{AppAction, TaskState};
use crate::tui::keymap::KeyIntent;

pub(super) const CTRL_C_EXIT_WINDOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CtrlCExitPrompt {
    pub(super) kind: CtrlCExitPromptKind,
    pub(super) expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CtrlCExitPromptKind {
    Exit,
    Cancelling,
    StopHint,
}

impl CtrlCExitPromptKind {
    pub(super) fn notice(self) -> &'static str {
        match self {
            Self::Exit => "Ctrl+C again to exit",
            Self::Cancelling => "Cancelling...",
            Self::StopHint => "Press Ctrl+C to stop the run.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CtrlCAction {
    ArmExit,
    CancelRun,
    CancelPending,
    CancelCommand,
    CancelShell,
    ConfirmExit,
}

pub(super) fn next_ctrl_c_action(
    task_state: TaskState,
    has_pending_work: bool,
    prompt: Option<CtrlCExitPrompt>,
    now: Instant,
) -> CtrlCAction {
    if let Some(prompt) = prompt.filter(|prompt| prompt.expires_at > now) {
        match prompt.kind {
            CtrlCExitPromptKind::Exit => return CtrlCAction::ConfirmExit,
            CtrlCExitPromptKind::Cancelling => return CtrlCAction::ArmExit,
            CtrlCExitPromptKind::StopHint => {}
        }
    }

    match task_state {
        TaskState::Running => CtrlCAction::CancelRun,
        TaskState::Command => CtrlCAction::CancelCommand,
        TaskState::Shell => CtrlCAction::CancelShell,
        TaskState::Idle | TaskState::Cancelling if has_pending_work => CtrlCAction::CancelPending,
        TaskState::Idle | TaskState::Cancelling => CtrlCAction::ArmExit,
        TaskState::Exiting => CtrlCAction::ConfirmExit,
    }
}

pub(super) fn set_ctrl_c_prompt(
    app: &mut AppState,
    prompt: &mut Option<CtrlCExitPrompt>,
    kind: CtrlCExitPromptKind,
    now: Instant,
) {
    *prompt = Some(CtrlCExitPrompt {
        kind,
        expires_at: now + CTRL_C_EXIT_WINDOW,
    });
    app.reduce(AppAction::Core(CoreAction::SetShutdownNotice(Some(
        kind.notice().to_string(),
    ))));
}

pub(super) fn clear_ctrl_c_prompt(app: &mut AppState, prompt: &mut Option<CtrlCExitPrompt>) {
    if prompt.take().is_some() || app.notices.shutdown.is_some() {
        app.reduce(AppAction::Core(CoreAction::SetShutdownNotice(None)));
    }
}

pub(super) fn clear_stale_ctrl_c_prompt(
    app: &mut AppState,
    prompt: &mut Option<CtrlCExitPrompt>,
    now: Instant,
) -> bool {
    let stale = prompt.is_some_and(|prompt| {
        prompt.expires_at <= now
            || match prompt.kind {
                CtrlCExitPromptKind::Exit => false,
                CtrlCExitPromptKind::Cancelling => {
                    !matches!(app.task_state, TaskState::Cancelling | TaskState::Shell)
                }
                CtrlCExitPromptKind::StopHint => app.task_state != TaskState::Running,
            }
    });
    if stale {
        clear_ctrl_c_prompt(app, prompt);
    }
    stale
}

/// A keystroke intent that should disarm the armed "Ctrl+C again to exit"
/// prompt. `CancelOrQuit` extends the window (it's the next Ctrl+C itself) and
/// `Noop` is an unmapped keypress, which we deliberately ignore so random keys
/// don't silently cancel a user's pending exit.
pub(super) fn clears_ctrl_c_prompt(intent: &KeyIntent) -> bool {
    !matches!(intent, KeyIntent::CancelOrQuit | KeyIntent::Noop)
}
