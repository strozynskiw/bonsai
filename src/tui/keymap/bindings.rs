//! Shortcuts people can change in `[keys]` of the global `config.toml`.
//!
//! A changed shortcut is translated to the default one before the keymap sees
//! it, so every binding rule stays in one place. Only the main view translates:
//! approvals and other dialogs keep their own keys.

use std::collections::BTreeMap;
use std::fmt;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::AppState;
use crate::tui::event::Focus;

/// Something a shortcut does in the main view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum KeyAction {
    Quit,
    Find,
    Work,
    NextStep,
    Tasks,
    Subagents,
    ApprovalLevel,
    SwitchAgent,
    ImplementPlan,
    CycleFocus,
    LatestMessage,
    CopyMode,
    SelectAll,
    Newline,
    PreviousPrompt,
    NextPrompt,
    PromptHistory,
    Paste,
    PreviewPaste,
    RestoreMessage,
    EditRejected,
    ChooseModel,
    EditDraft,
    Undo,
    Redo,
    CursorLeft,
    CursorRight,
    LineEnd,
    DeleteChar,
    DeleteWord,
    DeleteToStart,
    DeleteToEnd,
}

/// Where a shortcut is looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Everywhere,
    /// Only while the composer has focus. Other panes may use the key.
    Composer,
}

/// One key press, as written in the config and shown in hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shortcut {
    code: KeyCode,
    modifiers: KeyModifiers,
}

/// An action with its config name and default shortcuts. The defaults of one
/// action all mean the same to the keymap.
#[derive(Debug)]
pub(crate) struct KeyActionSpec {
    pub(crate) action: KeyAction,
    /// Name in `[keys]`.
    pub(crate) name: &'static str,
    scope: Scope,
    defaults: &'static [Shortcut],
}

impl KeyActionSpec {
    /// The default shortcuts as shown in hints.
    #[cfg(test)]
    pub(crate) fn default_labels(&self) -> Vec<String> {
        self.defaults.iter().map(ToString::to_string).collect()
    }
}

const fn key(code: KeyCode, modifiers: KeyModifiers) -> Shortcut {
    Shortcut { code, modifiers }
}
const fn plain(code: KeyCode) -> Shortcut {
    key(code, KeyModifiers::NONE)
}
const fn ctrl(letter: char) -> Shortcut {
    key(KeyCode::Char(letter), KeyModifiers::CONTROL)
}
const fn alt(letter: char) -> Shortcut {
    key(KeyCode::Char(letter), KeyModifiers::ALT)
}
const fn spec(
    action: KeyAction,
    name: &'static str,
    scope: Scope,
    defaults: &'static [Shortcut],
) -> KeyActionSpec {
    KeyActionSpec {
        action,
        name,
        scope,
        defaults,
    }
}

/// Every action in `[keys]`, in the order of [`KeyAction`].
pub(crate) const KEY_ACTIONS: &[KeyActionSpec] = {
    use KeyAction as A;
    use Scope::{Composer, Everywhere};
    &[
        spec(A::Quit, "quit", Everywhere, &[ctrl('q')]),
        spec(A::Find, "find", Everywhere, &[plain(KeyCode::F(7))]),
        spec(A::Work, "work", Everywhere, &[plain(KeyCode::F(9))]),
        spec(
            A::NextStep,
            "next_step",
            Everywhere,
            &[plain(KeyCode::F(8))],
        ),
        spec(A::Tasks, "tasks", Everywhere, &[alt('t')]),
        spec(A::Subagents, "subagents", Everywhere, &[alt('s')]),
        spec(A::ApprovalLevel, "approval_level", Everywhere, &[alt('m')]),
        spec(
            A::SwitchAgent,
            "switch_agent",
            Everywhere,
            &[key(KeyCode::BackTab, KeyModifiers::SHIFT)],
        ),
        spec(A::ImplementPlan, "implement_plan", Everywhere, &[alt('i')]),
        spec(A::CycleFocus, "cycle_focus", Everywhere, &[ctrl('t')]),
        spec(
            A::LatestMessage,
            "latest_message",
            Everywhere,
            &[key(KeyCode::End, KeyModifiers::CONTROL)],
        ),
        spec(A::CopyMode, "copy_mode", Everywhere, &[ctrl('g')]),
        spec(A::SelectAll, "select_all", Everywhere, &[ctrl('a')]),
        spec(
            A::Newline,
            "newline",
            Composer,
            &[
                key(KeyCode::Enter, KeyModifiers::ALT),
                key(KeyCode::Enter, KeyModifiers::SHIFT),
            ],
        ),
        spec(
            A::PreviousPrompt,
            "previous_prompt",
            Composer,
            &[ctrl('p'), key(KeyCode::Up, KeyModifiers::ALT)],
        ),
        spec(
            A::NextPrompt,
            "next_prompt",
            Composer,
            &[ctrl('n'), key(KeyCode::Down, KeyModifiers::ALT)],
        ),
        spec(A::PromptHistory, "prompt_history", Composer, &[ctrl('r')]),
        spec(A::Paste, "paste", Composer, &[ctrl('v')]),
        spec(
            A::PreviewPaste,
            "preview_paste",
            Composer,
            &[plain(KeyCode::F(2))],
        ),
        spec(
            A::RestoreMessage,
            "restore_message",
            Composer,
            &[plain(KeyCode::F(3))],
        ),
        spec(
            A::EditRejected,
            "edit_rejected",
            Composer,
            &[plain(KeyCode::F(4))],
        ),
        spec(
            A::ChooseModel,
            "choose_model",
            Composer,
            &[plain(KeyCode::F(5))],
        ),
        spec(
            A::EditDraft,
            "edit_draft",
            Composer,
            &[plain(KeyCode::F(6))],
        ),
        spec(A::Undo, "undo", Composer, &[ctrl('z')]),
        spec(A::Redo, "redo", Composer, &[ctrl('y')]),
        spec(A::CursorLeft, "cursor_left", Composer, &[ctrl('b')]),
        spec(A::CursorRight, "cursor_right", Composer, &[ctrl('f')]),
        spec(A::LineEnd, "line_end", Composer, &[ctrl('e')]),
        spec(A::DeleteChar, "delete_char", Composer, &[ctrl('d')]),
        spec(A::DeleteWord, "delete_word", Composer, &[ctrl('w')]),
        spec(A::DeleteToStart, "delete_to_start", Composer, &[ctrl('u')]),
        spec(A::DeleteToEnd, "delete_to_end", Composer, &[ctrl('k')]),
    ]
};

impl Shortcut {
    /// Read `ctrl+r`, `f7` or `alt+enter`.
    ///
    /// # Errors
    ///
    /// Says why the text is not a shortcut that can be used in the main view.
    fn parse(text: &str) -> Result<Self, String> {
        let lower = text.trim().to_ascii_lowercase();
        let (prefix, name) = match lower.rsplit_once('+') {
            // `ctrl++` is the plus key.
            Some((prefix, "")) => (prefix.strip_suffix('+').unwrap_or(prefix), "+"),
            Some((prefix, name)) => (prefix, name),
            None => ("", lower.as_str()),
        };
        let mut modifiers = KeyModifiers::NONE;
        for part in prefix.split('+').filter(|part| !part.is_empty()) {
            modifiers |= match part.trim() {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" | "option" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                _ => return Err(format!("`{text}`: unknown modifier `{part}`")),
            };
        }
        let name = name.trim();
        let mut letters = name.chars();
        let code = match (letters.next(), letters.next()) {
            (Some(letter), None) if letter.is_ascii_graphic() => KeyCode::Char(letter),
            _ => match name {
                "space" => KeyCode::Char(' '),
                "enter" => KeyCode::Enter,
                "tab" => KeyCode::Tab,
                "esc" | "escape" => KeyCode::Esc,
                "backspace" => KeyCode::Backspace,
                "delete" => KeyCode::Delete,
                "insert" => KeyCode::Insert,
                "up" => KeyCode::Up,
                "down" => KeyCode::Down,
                "left" => KeyCode::Left,
                "right" => KeyCode::Right,
                "home" => KeyCode::Home,
                "end" => KeyCode::End,
                "pageup" => KeyCode::PageUp,
                "pagedown" => KeyCode::PageDown,
                _ => match name.strip_prefix('f').map(str::parse) {
                    Some(Ok(number @ 1..=24)) => KeyCode::F(number),
                    _ => return Err(format!("`{text}`: unknown key `{name}`")),
                },
            },
        };
        let shortcut = if code == KeyCode::Tab && modifiers == KeyModifiers::SHIFT {
            key(KeyCode::BackTab, modifiers)
        } else {
            key(code, modifiers)
        };
        match shortcut.unusable() {
            Some(reason) => Err(format!("{shortcut} {reason}")),
            None => Ok(shortcut),
        }
    }

    /// Why the main view cannot give this key to an action.
    fn unusable(self) -> Option<&'static str> {
        use KeyCode as K;
        let (control, alt, shift) = (
            self.modifiers.contains(KeyModifiers::CONTROL),
            self.modifiers.contains(KeyModifiers::ALT),
            self.modifiers.contains(KeyModifiers::SHIFT),
        );
        let bare = self.modifiers.is_empty();
        match self.code {
            K::Char('c') if self.modifiers == KeyModifiers::CONTROL => {
                Some("always cancels the run, and quits when pressed twice")
            }
            K::Char('i' | 'm' | 'h' | 'j' | '[') if self.modifiers == KeyModifiers::CONTROL => {
                Some("reaches programs as Tab, Enter, Backspace or Esc in most terminals")
            }
            K::Char(_) if shift => Some("is not sent reliably; leave out Shift"),
            K::Char(_) if control && alt => Some("types a character on some keyboards"),
            K::Char(_) if bare => Some("is needed for typing; add Ctrl or Alt"),
            K::Esc => Some("always goes back"),
            K::Enter if bare => Some("always sends the message"),
            K::Tab => Some("always completes or moves the focus"),
            K::Backspace | K::Delete => Some("always deletes text"),
            K::Left | K::Right | K::PageUp | K::PageDown => Some("always moves or selects"),
            K::Up | K::Down | K::Home | K::End if bare || shift => Some("always moves or selects"),
            K::Home if control => Some("always moves or selects"),
            _ => None,
        }
    }

    fn matches(self, event: &KeyEvent) -> bool {
        let code = match event.code {
            // Caps Lock reports the capital letter without Shift.
            KeyCode::Char(letter) => KeyCode::Char(letter.to_ascii_lowercase()),
            code => code,
        };
        let modifiers = if code == KeyCode::BackTab {
            event.modifiers | KeyModifiers::SHIFT
        } else {
            event.modifiers
        };
        self.code == code && self.modifiers == modifiers
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "Ctrl+"),
            (KeyModifiers::ALT, "Alt+"),
            (KeyModifiers::SHIFT, "Shift+"),
        ] {
            if self.modifiers.contains(modifier) {
                f.write_str(name)?;
            }
        }
        match self.code {
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(letter) => write!(f, "{}", letter.to_ascii_uppercase()),
            KeyCode::F(number) => write!(f, "F{number}"),
            KeyCode::BackTab => f.write_str("Tab"),
            KeyCode::PageUp => f.write_str("PgUp"),
            KeyCode::PageDown => f.write_str("PgDn"),
            code => write!(f, "{code:?}"),
        }
    }
}

/// The shortcuts in use: the defaults, except where the config says otherwise.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KeyBindings {
    changed: BTreeMap<KeyAction, Vec<Shortcut>>,
}

impl KeyBindings {
    /// Read a `[keys]` table. Every problem is returned as the entry's name and
    /// a message, and that entry keeps its default.
    pub(crate) fn from_config(table: &toml::Table) -> (Self, Vec<(String, String)>) {
        let mut problems = Vec::new();
        let mut bindings = Self::default();
        for (name, value) in table {
            let Some(spec) = KEY_ACTIONS.iter().find(|spec| spec.name == name) else {
                problems.push((name.clone(), unknown_action(name)));
                continue;
            };
            match read_shortcuts(value) {
                Ok(shortcuts) => {
                    bindings.changed.insert(spec.action, shortcuts);
                }
                Err(message) => problems.push((name.clone(), message)),
            }
        }
        // Dropping one entry brings its default back, which can clash as well.
        while let Some((shortcut, kept, dropped)) = bindings.conflict() {
            // Older versions documented `find = "ctrl+r"`. Keep a deliberate
            // assignment of this formerly free key ahead of the new default.
            if kept.action == KeyAction::PromptHistory
                && let std::collections::btree_map::Entry::Vacant(slot) =
                    bindings.changed.entry(kept.action)
            {
                slot.insert(Vec::new());
                continue;
            }
            bindings.changed.remove(&dropped.action);
            problems.push((
                dropped.name.to_string(),
                format!(
                    "{shortcut} is already used by `{}`; `{}` keeps {}",
                    kept.name,
                    dropped.name,
                    bindings.labels(dropped.action)
                ),
            ));
        }
        (bindings, problems)
    }

    /// Two actions on one shortcut, and which of them must give way: a changed
    /// one, and the later of two changed ones.
    fn conflict(&self) -> Option<(Shortcut, &'static KeyActionSpec, &'static KeyActionSpec)> {
        KEY_ACTIONS.iter().enumerate().find_map(|(index, first)| {
            KEY_ACTIONS[index + 1..].iter().find_map(|second| {
                let shared = self
                    .shortcuts(first)
                    .iter()
                    .find(|shortcut| self.shortcuts(second).contains(shortcut))?;
                Some(if self.changed.contains_key(&second.action) {
                    (*shared, first, second)
                } else {
                    (*shared, second, first)
                })
            })
        })
    }

    fn shortcuts(&self, spec: &KeyActionSpec) -> &[Shortcut] {
        self.changed
            .get(&spec.action)
            .map_or(spec.defaults, Vec::as_slice)
    }

    fn of(&self, action: KeyAction) -> &[Shortcut] {
        KEY_ACTIONS
            .iter()
            .find(|spec| spec.action == action)
            .map_or(&[], |spec| self.shortcuts(spec))
    }

    /// The main shortcut without allocating its display text.
    pub(crate) fn primary(&self, action: KeyAction) -> Option<Shortcut> {
        self.of(action).first().copied()
    }

    /// The main shortcut of `action`, for a hint.
    pub(crate) fn label(&self, action: KeyAction) -> String {
        self.primary(action)
            .map(|key| key.to_string())
            .unwrap_or_default()
    }

    /// Every shortcut of `action`, for a reference.
    pub(crate) fn labels(&self, action: KeyAction) -> String {
        if self.of(action).is_empty() {
            return "unbound".into();
        }
        self.of(action)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// The key the default keymap knows for what was pressed in the main view.
    /// `None` when the key was a default that now belongs to nothing.
    pub(super) fn translate(&self, event: KeyEvent, app: &AppState) -> Option<KeyEvent> {
        if self.changed.is_empty() {
            return Some(event);
        }
        let composing = app.focus == Focus::Input && !app.scroll.composer_hidden;
        let changed = KEY_ACTIONS
            .iter()
            .filter(|spec| composing || spec.scope == Scope::Everywhere)
            .filter_map(|spec| Some((spec, self.changed.get(&spec.action)?)));
        let mut freed = false;
        for (spec, shortcuts) in changed {
            if shortcuts.iter().any(|shortcut| shortcut.matches(&event)) {
                let default = spec.defaults.first()?;
                return Some(KeyEvent {
                    code: default.code,
                    modifiers: default.modifiers,
                    ..event
                });
            }
            freed |= spec.defaults.iter().any(|default| default.matches(&event));
        }
        (!freed).then_some(event)
    }
}

fn read_shortcuts(value: &toml::Value) -> Result<Vec<Shortcut>, String> {
    let texts: Option<Vec<&str>> = match value {
        toml::Value::String(text) => Some(vec![text]),
        toml::Value::Array(items) => items.iter().map(toml::Value::as_str).collect(),
        _ => None,
    };
    let texts = texts
        .filter(|texts| !texts.is_empty())
        .ok_or("expected a shortcut such as \"ctrl+r\", or a list of them")?;
    texts.into_iter().map(Shortcut::parse).collect()
}

fn unknown_action(name: &str) -> String {
    let closest = KEY_ACTIONS
        .iter()
        .map(|spec| (strsim::levenshtein(name, spec.name), spec.name))
        .min()
        .filter(|(distance, _)| *distance <= 3);
    match closest {
        Some((_, closest)) => format!("unknown action; did you mean `{closest}`?"),
        None => "unknown action; docs/configuration.md lists them all".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::event::{AppAction, DetailModal, ModalKind};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crate::tui::test_utils::app;

    fn bindings(toml: &str) -> (KeyBindings, Vec<(String, String)>) {
        KeyBindings::from_config(&toml.parse().expect("valid TOML"))
    }

    fn pressed(shortcut: Shortcut) -> KeyEvent {
        KeyEvent::new(shortcut.code, shortcut.modifiers)
    }

    fn intent(app: &AppState, shortcut: Shortcut) -> String {
        format!("{:?}", map_key(pressed(shortcut), app))
    }

    #[test]
    fn prompt_history_filters_without_sending_or_losing_the_draft() {
        let mut app = crate::tui::test_utils::input_app_with_text("draft");
        for prompt in ["first sapphire", "other", "new sapphire\nαβ"] {
            app.composer.push_history(prompt.into());
        }
        let press = |app: &mut AppState, key| {
            let KeyIntent::Action(action) = map_key(pressed(key), app) else {
                panic!("expected an editor action for {key}");
            };
            app.reduce(action);
        };
        press(&mut app, ctrl('r'));
        assert!(app.modal.is_some());
        press(&mut app, plain(KeyCode::Esc));
        assert_eq!(app.input(), "draft");
        press(&mut app, ctrl('r'));
        for c in "SAPPX".chars() {
            press(&mut app, plain(KeyCode::Char(c)));
        }
        press(&mut app, plain(KeyCode::Enter));
        assert!(app.modal.is_some(), "no match leaves the filter open");
        press(&mut app, plain(KeyCode::Backspace));
        press(&mut app, plain(KeyCode::Down));
        press(&mut app, plain(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.input(), "first sapphire");
        press(&mut app, ctrl('n'));
        assert_eq!(app.input(), "other");
        press(&mut app, ctrl('n'));
        assert_eq!(app.input(), "new sapphire\nαβ");
        press(&mut app, ctrl('n'));
        assert_eq!(app.input(), "draft");
    }

    #[test]
    fn prompt_history_can_move_without_stealing_vim_redo() {
        let mut app = crate::tui::test_utils::input_app_with_text("draft");
        let (keys, problems) = bindings(r#"prompt_history = "alt+r""#);
        assert!(problems.is_empty(), "{problems:?}");
        app.resources.keys = keys;
        assert_eq!(intent(&app, ctrl('r')), "Noop");
        let search = intent(&app, alt('r'));
        assert_ne!(search, "Noop");
        app.composer.set_vim(true);
        assert_eq!(intent(&app, alt('r')), search);
        app.composer.vim_key(crate::tui::app::VimKey::Escape);
        assert!(intent(&app, ctrl('r')).contains("ComposerRedo"));
        assert_eq!(intent(&app, alt('r')), search);
    }

    #[test]
    fn defaults_are_valid_distinct_and_in_order() {
        assert!(KEY_ACTIONS.is_sorted_by_key(|spec| spec.action));
        assert_eq!(KeyBindings::default().conflict().map(|c| c.0), None);
        for spec in KEY_ACTIONS {
            for shortcut in spec.defaults {
                assert_eq!(
                    Shortcut::parse(&shortcut.to_string()),
                    Ok(*shortcut),
                    "{}",
                    spec.name
                );
            }
        }
    }

    /// Moves each action to a free key and presses both keys in every pane.
    #[test]
    fn a_changed_shortcut_replaces_the_default_everywhere_it_applied() {
        let free = Shortcut::parse("f12").unwrap();
        for spec in KEY_ACTIONS {
            for focus in [Focus::Input, Focus::Transcript, Focus::Todo, Focus::Plan] {
                let mut app = crate::tui::test_utils::input_app_with_text("draft");
                app.focus = focus;
                let normal = intent(&app, spec.defaults[0]);
                let applies = spec.scope == Scope::Everywhere || focus == Focus::Input;
                let before: Vec<_> = spec
                    .defaults
                    .iter()
                    .map(|default| intent(&app, *default))
                    .collect();
                if applies {
                    assert!(before.iter().all(|one| *one == normal), "{}", spec.name);
                }
                let (keys, problems) = bindings(&format!("{} = \"F12\"", spec.name));
                assert_eq!(problems, []);
                app.resources.keys = keys;
                for (default, before) in spec.defaults.iter().zip(&before) {
                    let now = intent(&app, *default);
                    if applies {
                        assert_eq!(now, "Noop", "{} in {focus:?}", spec.name);
                    } else {
                        assert_eq!(now, *before, "{} in {focus:?}", spec.name);
                    }
                }
                if applies {
                    assert_eq!(intent(&app, free), normal, "{} in {focus:?}", spec.name);
                }
            }
        }
    }

    #[test]
    fn edit_draft_uses_a_rebindable_composer_key_on_press_only() {
        let mut app = crate::tui::test_utils::input_app_with_text("draft");
        let f6 = plain(KeyCode::F(6));
        assert_eq!(intent(&app, f6), "EditDraft");
        let mut repeat = pressed(f6);
        repeat.kind = crossterm::event::KeyEventKind::Repeat;
        assert!(matches!(map_key(repeat, &app), KeyIntent::Noop));
        app.scroll.composer_hidden = true;
        assert_eq!(intent(&app, f6), "Noop");
        app.scroll.composer_hidden = false;
        let (keys, problems) = bindings("edit_draft = \"ctrl+r\"");
        assert_eq!(problems, []);
        app.resources.keys = keys;
        assert_eq!(intent(&app, f6), "Noop");
        assert_eq!(intent(&app, ctrl('r')), "EditDraft");
        app.focus = Focus::Transcript;
        assert_ne!(intent(&app, ctrl('r')), "EditDraft");
    }

    #[test]
    fn actions_can_have_several_shortcuts_and_swap_them() {
        let (keys, problems) =
            bindings("find = [\"ctrl+r\", \"F7\"]\nwork = \"f8\"\nnext_step = \"f9\"");
        assert_eq!(problems, []);
        assert_eq!(keys.labels(KeyAction::Find), "Ctrl+R / F7");
        let plain_app = app();
        let mut app = app();
        app.resources.keys = keys;
        let f = |number| plain(KeyCode::F(number));
        for (changed, default) in [(ctrl('r'), f(7)), (f(7), f(7)), (f(8), f(9)), (f(9), f(8))] {
            assert_eq!(intent(&app, changed), intent(&plain_app, default));
        }
    }

    #[test]
    fn a_shortcut_used_twice_names_both_actions_and_keeps_defaults() {
        let (keys, problems) = bindings("find = \"ctrl+p\"");
        assert_eq!(keys, KeyBindings::default());
        assert_eq!(
            problems,
            [(
                "find".to_string(),
                "Ctrl+P is already used by `previous_prompt`; `find` keeps F7".to_string()
            )]
        );

        // `work` cannot take F7 back from `find` once `find` keeps it.
        let (keys, problems) = bindings("find = \"ctrl+p\"\nwork = \"f7\"");
        assert_eq!(keys, KeyBindings::default());
        assert_eq!(problems.len(), 2, "{problems:?}");

        let (keys, problems) = bindings("find = \"f12\"\nwork = \"f12\"");
        assert_eq!(keys.label(KeyAction::Find), "F12");
        assert_eq!(keys.label(KeyAction::Work), "F9");
        assert!(problems[0].1.contains("`find`") && problems[0].1.contains("`work`"));
    }

    #[test]
    fn unusable_entries_say_why_and_keep_defaults() {
        for (entry, reason) in [
            ("find = \"ctrl+c\"", "always cancels the run"),
            ("find = \"r\"", "needed for typing"),
            ("find = \"esc\"", "always goes back"),
            ("find = \"enter\"", "always sends"),
            ("find = \"ctrl+i\"", "as Tab, Enter"),
            ("find = \"ctrl+shift+r\"", "leave out Shift"),
            ("find = \"ctrl+alt+r\"", "some keyboards"),
            ("find = \"cmd+r\"", "unknown modifier `cmd`"),
            ("find = \"ctrl+banana\"", "unknown key `banana`"),
            ("find = []", "expected a shortcut"),
            ("find = 7", "expected a shortcut"),
            ("fnid = \"f12\"", "did you mean `find`"),
            ("something_else = \"f12\"", "unknown action"),
        ] {
            let (keys, problems) = bindings(entry);
            assert_eq!(keys, KeyBindings::default(), "{entry}");
            assert_eq!(problems.len(), 1, "{entry}");
            assert!(problems[0].1.contains(reason), "{entry}: {problems:?}");
        }
    }

    #[test]
    fn stopping_and_approvals_ignore_changed_shortcuts() {
        let all: String = KEY_ACTIONS
            .iter()
            .zip(('a'..='z').filter(|letter| *letter != 'c').chain('0'..='9'))
            .map(|(spec, letter)| format!("{} = \"alt+{letter}\"\n", spec.name))
            .collect();
        let (keys, problems) = bindings(&all);
        assert_eq!(problems, []);
        let mut app = app();
        app.resources.keys = keys;
        assert!(matches!(
            map_key(pressed(ctrl('c')), &app),
            KeyIntent::CancelOrQuit
        ));

        app.modal = Some(ModalKind::Detail(DetailModal::WebDomainPrompt {
            request_id: 1,
            url: "https://example.com/p".to_string(),
            host: "example.com".to_string(),
            redirected_from: None,
            origin: None,
        }));
        for shortcut in app.resources.keys.changed.values().flatten() {
            assert!(
                !matches!(
                    map_key(pressed(*shortcut), &app),
                    KeyIntent::Action(AppAction::Modal(_) | AppAction::Effect(_))
                ),
                "{shortcut} answered an approval"
            );
        }
    }
}
