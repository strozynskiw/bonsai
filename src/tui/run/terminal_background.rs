//! Asks the terminal for its background color, so the theme can follow it.
//!
//! Crossterm reads an answer to this question as typed letters, so it is read
//! here, before crossterm sees it. Every question ends with one that
//! practically all terminals answer (`ESC [ c`). Its answer says that no more
//! is coming, so a terminal that ignores the color question costs no wait.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use crate::tui::theme::auto::{self, Background};

/// As long as crossterm waits for the same terminals at startup.
const START_TIMEOUT: Duration = Duration::from_secs(2);
const LATER_TIMEOUT: Duration = Duration::from_millis(500);
/// How often a running app looks whether the terminal changed.
const ASK_EVERY: Duration = Duration::from_secs(60);
/// Keys pressed during a question would arrive late, so wait for a pause.
const QUIET: Duration = Duration::from_secs(3);

const ASK_COLOR: &str = "\x1b]11;?\x1b\\";
const ASK_KEYBOARD: &str = "\x1b[?u";
const ASK_END: &str = "\x1b[c";

/// Keys that arrived between the answers.
static TYPED: Mutex<Vec<Event>> = Mutex::new(Vec::new());
/// An answer did not come in time and may still arrive between keys.
static OVERDUE: AtomicBool = AtomicBool::new(false);
static LAST_ASKED: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Debug, Default, PartialEq)]
struct Answers {
    background: Option<Background>,
    keyboard: bool,
    complete: bool,
    typed: Vec<Event>,
}

/// Asks at startup, together with the keyboard question crossterm would ask.
/// Returns whether the terminal has the extended keyboard protocol, or `None`
/// when nothing was asked.
pub(super) fn ask_at_start() -> Option<bool> {
    let answers = ask(&[ASK_COLOR, ASK_KEYBOARD, ASK_END].concat(), START_TIMEOUT)?;
    Some(note(answers))
}

/// Asks when the user turns to the themes and the answer is not known yet.
pub(super) fn ask_if_unknown() {
    if auto::background().is_none()
        && let Some(answers) = ask(&[ASK_COLOR, ASK_END].concat(), LATER_TIMEOUT)
    {
        note(answers);
    }
}

/// Asks again while nobody types. Returns whether the theme changed.
pub(super) fn ask_again(last_typed: Option<Instant>) -> bool {
    let recent = |at: Option<Instant>, limit| at.is_some_and(|at| at.elapsed() < limit);
    // Without a first answer there is nothing to expect from this terminal.
    if !auto::following()
        || OVERDUE.load(Ordering::Relaxed)
        || auto::background().is_none()
        || recent(last_typed, QUIET)
        || recent(*last_asked(), ASK_EVERY)
    {
        return false;
    }
    let before = crate::tui::theme::current_theme_name();
    if let Some(answers) = ask(&[ASK_COLOR, ASK_END].concat(), LATER_TIMEOUT) {
        note(answers);
    }
    before != crate::tui::theme::current_theme_name()
}

/// Keys pressed while an answer was awaited, in order.
pub(super) fn take_typed() -> Vec<Event> {
    std::mem::take(&mut *TYPED.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Whether this key starts an answer that came too late.
pub(super) fn starts_late_answer(event: &Event) -> bool {
    OVERDUE.load(Ordering::Relaxed) && is_key(event, ']', KeyModifiers::ALT)
}

/// Whether this key ends an answer that came too late.
pub(super) fn ends_late_answer(event: &Event) -> bool {
    is_key(event, '\\', KeyModifiers::ALT) || is_key(event, 'g', KeyModifiers::CONTROL)
}

fn is_key(event: &Event, ch: char, modifiers: KeyModifiers) -> bool {
    matches!(event, Event::Key(key) if key.code == KeyCode::Char(ch) && key.modifiers == modifiers)
}

fn last_asked() -> std::sync::MutexGuard<'static, Option<Instant>> {
    LAST_ASKED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn note(answers: Answers) -> bool {
    if !answers.complete {
        OVERDUE.store(true, Ordering::Relaxed);
        tracing::debug!("the terminal did not answer in time");
    }
    TYPED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(answers.typed);
    let background = answers.background.or_else(auto::background).or_else(|| {
        std::env::var("COLORFGBG")
            .ok()
            .and_then(|value| Background::from_colorfgbg(&value))
    });
    auto::set_background(background);
    answers.keyboard
}

/// Reads what the terminal and the user sent so far.
fn read_answers(mut bytes: &[u8]) -> Answers {
    let mut answers = Answers::default();
    while let Some((&first, rest)) = bytes.split_first() {
        if first != 0x1b {
            let length = match first {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            let Some(text) = bytes.get(..length) else {
                break;
            };
            answers.typed.extend(typed_key(text));
            bytes = &bytes[length..];
            continue;
        }
        match rest.first() {
            Some(b']') => {
                let text = &rest[1..];
                let Some(end) = text.iter().position(|byte| matches!(byte, 0x07 | 0x1b)) else {
                    break;
                };
                if let Some(color) = text[..end].strip_prefix(b"11;") {
                    answers.background = std::str::from_utf8(color).ok().and_then(read_color);
                }
                // `ESC \` ends it, or a single bell.
                let length = if text[end] == 0x07 { 1 } else { 2 };
                bytes = text.get(end + length..).unwrap_or_default();
            }
            Some(b'[') => {
                let text = &rest[1..];
                let Some(end) = text.iter().position(|byte| matches!(byte, 0x40..=0x7e)) else {
                    break;
                };
                match (text.first(), text[end]) {
                    (Some(b'?'), b'c') => answers.complete = true,
                    (Some(b'?'), b'u') => answers.keyboard = true,
                    _ => {}
                }
                bytes = &text[end + 1..];
            }
            Some(_) => bytes = &rest[1..],
            None => break,
        }
    }
    answers
}

fn typed_key(text: &[u8]) -> Option<Event> {
    let code = match text {
        b"\r" => KeyCode::Enter,
        b"\t" => KeyCode::Tab,
        b"\x7f" => KeyCode::Backspace,
        b"\x03" => {
            return Some(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            )));
        }
        _ => KeyCode::Char(
            std::str::from_utf8(text)
                .ok()?
                .chars()
                .next()
                .filter(|ch| !ch.is_control())?,
        ),
    };
    Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

/// Reads `rgb:ffff/ffff/ffff`, with one to four digits for a channel.
fn read_color(text: &str) -> Option<Background> {
    let channels = text
        .strip_prefix("rgb:")
        .or_else(|| text.strip_prefix("rgba:"))?;
    let mut channels = channels.split('/').map(|digits| {
        let most = match digits.len() {
            1..=4 => (1_u32 << (4 * digits.len())) - 1,
            _ => return None,
        };
        let value = u32::from_str_radix(digits, 16).ok()?;
        Some(value as f32 / most as f32)
    });
    Some(Background::of_color(
        channels.next()??,
        channels.next()??,
        channels.next()??,
    ))
}

/// Writes the question and reads until the last answer or the time limit.
/// `None` when this is not a terminal that can be asked.
#[cfg(unix)]
fn ask(question: &str, timeout: Duration) -> Option<Answers> {
    use std::io::{IsTerminal as _, Write as _};
    use std::os::fd::AsFd as _;

    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    let stdin = std::io::stdin();
    // Without raw mode the answer would be shown and wait for Enter.
    if !stdin.is_terminal()
        || !crossterm::terminal::is_raw_mode_enabled().unwrap_or(false)
        || std::env::var("TERM").is_ok_and(|term| matches!(term.as_str(), "linux" | "dumb"))
    {
        return None;
    }
    *last_asked() = Some(Instant::now());
    let mut stdout = std::io::stdout();
    stdout.write_all(question.as_bytes()).ok()?;
    stdout.flush().ok()?;

    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 256];
    loop {
        let answers = read_answers(&bytes);
        let left = deadline.saturating_duration_since(Instant::now());
        if answers.complete || left.is_zero() {
            return Some(answers);
        }
        let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        let wait = PollTimeout::try_from(left).unwrap_or(PollTimeout::ZERO);
        match poll(&mut fds, wait) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Ok(_) => {}
            Err(_) => return Some(answers),
        }
        match nix::unistd::read(stdin.as_fd(), &mut chunk) {
            Ok(0) => return Some(answers),
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(nix::errno::Errno::EINTR | nix::errno::Errno::EAGAIN) => {}
            Err(_) => return Some(answers),
        }
    }
}

/// The Windows console hands out keys instead of bytes, so there is no way to
/// read an answer. `COLORFGBG` still counts.
#[cfg(not(unix))]
fn ask(_question: &str, _timeout: Duration) -> Option<Answers> {
    if auto::background().is_none() {
        auto::set_background(
            std::env::var("COLORFGBG")
                .ok()
                .and_then(|value| Background::from_colorfgbg(&value)),
        );
    }
    None
}

/// Runs `check` as if an answer were still on its way.
#[cfg(test)]
pub(super) fn with_overdue_answer(check: impl FnOnce()) {
    OVERDUE.store(true, Ordering::Relaxed);
    check();
    OVERDUE.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letters(text: &str) -> Vec<Event> {
        text.chars()
            .map(|ch| Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)))
            .collect()
    }

    #[test]
    fn reads_the_color_the_keyboard_and_the_end() {
        for (bytes, background, keyboard) in [
            (
                "\x1b]11;rgb:ffff/fafa/f0f0\x1b\\\x1b[?0u\x1b[?62;4c",
                Some(Background::Light),
                true,
            ),
            (
                "\x1b]11;rgb:1e/1e/2e\x07\x1b[?1;2c",
                Some(Background::Dark),
                false,
            ),
            (
                "\x1b]11;rgba:0000/0000/0000/ffff\x1b\\\x1b[?6c",
                Some(Background::Dark),
                false,
            ),
            ("\x1b[?1;2c", None, false),
            ("\x1b]11;nonsense\x07\x1b[?1;2c", None, false),
        ] {
            let answers = read_answers(bytes.as_bytes());
            assert_eq!(answers.background, background, "{bytes:?}");
            assert_eq!(answers.keyboard, keyboard, "{bytes:?}");
            assert!(answers.complete && answers.typed.is_empty(), "{bytes:?}");
        }
    }

    #[test]
    fn an_answer_cut_anywhere_is_incomplete_and_never_typed() {
        let whole = "\x1b]11;rgb:ffff/fafa/f0f0\x1b\\\x1b[?62;4c";
        for end in 0..whole.len() {
            let answers = read_answers(&whole.as_bytes()[..end]);
            assert!(!answers.complete, "{end}");
            assert!(answers.typed.is_empty(), "{end}: {:?}", answers.typed);
        }
    }

    #[test]
    fn keys_between_the_answers_are_kept() {
        let bytes = "hi\x1b]11;rgb:00/00/00\x1b\\ż\x1b[A\x1b[?1;2c!";
        let answers = read_answers(bytes.as_bytes());
        assert!(answers.complete);
        assert_eq!(answers.typed, letters("hiż!"));
        assert_eq!(
            read_answers(b"\r\x7f\x03").typed,
            [
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            ]
        );
    }
}
