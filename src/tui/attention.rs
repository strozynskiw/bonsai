//! Tells the user when the TUI needs them: a long run finished, or an approval
//! or question is waiting. The terminal bell and window title are the default;
//! `BONSAI_NOTIFY=desktop` adds a desktop notification and `off` disables all.
//! Notification text is fixed — it never carries prompt, path, or code text.

use std::time::{Duration, Instant};

use crate::tui::event::{DetailModal, ModalKind, PromptFamily, TaskState};

/// Runs shorter than this finish quietly; you were probably still watching.
const LONG_RUN: Duration = Duration::from_secs(10);
const ENV: &str = "BONSAI_NOTIFY";

/// How far a signal goes beyond the TUI itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotifyMode {
    Off,
    Bell,
    Desktop,
}

impl NotifyMode {
    pub(crate) fn from_env() -> Self {
        Self::parse(std::env::var(ENV).ok().as_deref())
    }

    fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("off" | "0" | "false" | "none") => Self::Off,
            Some("desktop") => Self::Desktop,
            _ => Self::Bell,
        }
    }
}

/// Something worth pulling the user back for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attention {
    NeedsInput,
    RunFinished,
}

impl Attention {
    fn message(self) -> &'static str {
        match self {
            Self::NeedsInput => "Waiting for your approval or answer",
            Self::RunFinished => "Run finished",
        }
    }
}

/// Edge detector over per-frame observations. Pure: no I/O, so the rules are
/// unit-testable; [`signal`] performs the effects.
#[derive(Debug, Default)]
pub(crate) struct AttentionTracker {
    run_started: Option<Instant>,
    prompt_open: bool,
}

impl AttentionTracker {
    /// Feed one frame's state. Returns the event to signal, if any.
    pub(crate) fn observe(
        &mut self,
        running: bool,
        needs_input: bool,
        now: Instant,
    ) -> Option<Attention> {
        let opened = needs_input && !self.prompt_open;
        self.prompt_open = needs_input;
        let finished = match (running, self.run_started) {
            (true, None) => {
                self.run_started = Some(now);
                false
            }
            (false, Some(started)) => {
                self.run_started = None;
                now.duration_since(started) >= LONG_RUN
            }
            _ => false,
        };
        if opened {
            Some(Attention::NeedsInput)
        } else if finished && !needs_input {
            Some(Attention::RunFinished)
        } else {
            None
        }
    }
}

/// Whether the TUI is blocked on the user: an approval prompt or a question.
pub(crate) fn needs_input(modal: Option<&ModalKind>) -> bool {
    modal.is_some_and(|modal| {
        PromptFamily::of_modal(modal).is_some()
            || matches!(modal, ModalKind::Detail(DetailModal::QuestionPrompt { .. }))
    })
}

pub(crate) fn is_running(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Running | TaskState::Cancelling | TaskState::Shell
    )
}

/// Ring the bell for `event`, and optionally send a desktop notification. The
/// window title belongs to [`crate::tui::view::terminal_title`]. Write failures
/// are ignored: a missed bell is not an error.
pub(crate) fn signal(mode: NotifyMode, event: Attention) {
    use std::io::Write;
    if mode == NotifyMode::Off {
        return;
    }
    let mut out = std::io::stdout();
    let _ = out.write_all(b"\x07").and_then(|()| out.flush());
    if mode == NotifyMode::Desktop {
        desktop(event.message());
    }
}

/// Fire-and-forget desktop notification with fixed text.
fn desktop(message: &'static str) {
    let command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("osascript");
        command.args([
            "-e",
            &format!("display notification \"{message}\" with title \"bonsai\""),
        ]);
        command
    } else {
        let mut command = std::process::Command::new("notify-send");
        command.args(["bonsai", message]);
        command
    };
    let mut command = command;
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    std::thread::spawn(move || {
        if let Err(error) = command.status() {
            tracing::debug!(%error, "desktop notification failed");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_defaults_to_bell_and_parses_overrides() {
        assert_eq!(NotifyMode::parse(None), NotifyMode::Bell);
        assert_eq!(NotifyMode::parse(Some("off")), NotifyMode::Off);
        assert_eq!(NotifyMode::parse(Some(" Desktop ")), NotifyMode::Desktop);
        assert_eq!(NotifyMode::parse(Some("whatever")), NotifyMode::Bell);
    }

    #[test]
    fn long_runs_signal_on_finish_short_runs_stay_quiet() {
        let t0 = Instant::now();
        let mut tracker = AttentionTracker::default();
        assert_eq!(tracker.observe(true, false, t0), None);
        assert_eq!(
            tracker.observe(false, false, t0 + Duration::from_secs(3)),
            None
        );
        tracker.observe(true, false, t0 + Duration::from_secs(5));
        assert_eq!(
            tracker.observe(false, false, t0 + Duration::from_secs(20)),
            Some(Attention::RunFinished)
        );
        // Idle frames repeat nothing.
        assert_eq!(
            tracker.observe(false, false, t0 + Duration::from_secs(21)),
            None
        );
    }

    #[test]
    fn a_prompt_signals_once() {
        let t0 = Instant::now();
        let mut tracker = AttentionTracker::default();
        tracker.observe(true, false, t0);
        assert_eq!(tracker.observe(true, true, t0), Some(Attention::NeedsInput));
        assert_eq!(tracker.observe(true, true, t0), None);
        assert_eq!(tracker.observe(true, false, t0), None);
        assert_eq!(tracker.observe(true, false, t0), None);
    }

    #[test]
    fn a_prompt_left_open_at_run_end_does_not_double_signal() {
        let t0 = Instant::now();
        let mut tracker = AttentionTracker::default();
        tracker.observe(true, false, t0);
        tracker.observe(true, true, t0 + Duration::from_secs(30));
        assert_eq!(
            tracker.observe(false, true, t0 + Duration::from_secs(31)),
            None
        );
    }
}
