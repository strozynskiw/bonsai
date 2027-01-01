//! Following the terminal's light or dark background.
//!
//! The user picks one theme for a dark terminal and one for a light one. What
//! the terminal shows is asked by `tui::run::terminal_background`; this module
//! only keeps the choice and turns it into a theme.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{current_theme_name, set_theme, theme_at, theme_count};

/// Starts the saved form of this choice. `@` is not allowed in a theme name,
/// so it can never be mistaken for a theme, and a version that does not know
/// it starts with the default theme.
const SAVED_PREFIX: &str = "@auto:";
const DEFAULT_DARK: &str = "forest";
const DEFAULT_LIGHT: &str = "paper";

/// What the terminal's own background looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Background {
    Dark,
    Light,
}

impl Background {
    /// Judges a color by how bright it looks, with channels from 0 to 1.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn of_color(red: f32, green: f32, blue: f32) -> Self {
        if 0.299 * red + 0.587 * green + 0.114 * blue > 0.5 {
            Self::Light
        } else {
            Self::Dark
        }
    }

    /// Reads `COLORFGBG`, which some terminals set to `text;background`.
    pub(crate) fn from_colorfgbg(value: &str) -> Option<Self> {
        match value.rsplit(';').next()?.trim().parse::<u8>().ok()? {
            7 | 9..=15 => Some(Self::Light),
            0..=6 | 8 => Some(Self::Dark),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

#[derive(Debug)]
struct Choice {
    following: bool,
    dark: String,
    light: String,
    background: Option<Background>,
}

impl Choice {
    fn theme(&self) -> &str {
        match self.background.unwrap_or(Background::Dark) {
            Background::Dark => &self.dark,
            Background::Light => &self.light,
        }
    }
}

static CHOICE: Mutex<Choice> = Mutex::new(Choice {
    following: false,
    dark: String::new(),
    light: String::new(),
    background: None,
});

fn choice() -> MutexGuard<'static, Choice> {
    let mut choice = CHOICE.lock().unwrap_or_else(PoisonError::into_inner);
    if choice.dark.is_empty() {
        choice.dark = DEFAULT_DARK.to_string();
    }
    if choice.light.is_empty() {
        choice.light = DEFAULT_LIGHT.to_string();
    }
    choice
}

/// Applies the theme for the current background, also when the chosen theme
/// file is gone.
fn apply(choice: &Choice) {
    if !set_theme(choice.theme()) {
        set_theme(match choice.background {
            Some(Background::Light) => DEFAULT_LIGHT,
            _ => DEFAULT_DARK,
        });
    }
}

/// Whether the theme follows the terminal.
pub(crate) fn following() -> bool {
    choice().following
}

/// The known background, if the terminal told it.
pub(crate) fn background() -> Option<Background> {
    choice().background
}

/// Follows the terminal from now on.
pub(crate) fn follow() {
    let mut choice = choice();
    choice.following = true;
    apply(&choice);
}

/// Keeps one theme, whatever the terminal shows. Returns false, and changes
/// nothing, when the name is unknown.
pub(crate) fn choose(name: &str) -> bool {
    let known = set_theme(name);
    if known {
        choice().following = false;
    }
    known
}

/// Uses `name` while the terminal has this background, and follows it.
/// Returns false, and changes nothing, when the name is unknown.
pub(crate) fn use_for(background: Background, name: &str) -> bool {
    let Some(name) = super::theme_index(name)
        .and_then(theme_at)
        .map(|theme| theme.name.to_string())
    else {
        return false;
    };
    let mut choice = choice();
    match background {
        Background::Dark => choice.dark = name,
        Background::Light => choice.light = name,
    }
    choice.following = true;
    apply(&choice);
    true
}

/// Notes what the terminal shows. Returns whether the theme changed.
pub(crate) fn set_background(background: Option<Background>) -> bool {
    let mut choice = choice();
    choice.background = background;
    if !choice.following {
        return false;
    }
    let before = current_theme_name();
    if before != choice.theme() {
        apply(&choice);
    }
    before != current_theme_name()
}

/// The text to save for the current choice.
pub(crate) fn saved() -> String {
    let choice = choice();
    if choice.following {
        format!("{SAVED_PREFIX}{}/{}", choice.dark, choice.light)
    } else {
        current_theme_name().to_string()
    }
}

/// Applies a saved choice. Empty or unknown text keeps the current theme.
pub(crate) fn restore(saved: &str) {
    let Some(pair) = saved.strip_prefix(SAVED_PREFIX) else {
        if !saved.is_empty() {
            choose(saved);
        }
        return;
    };
    let (dark, light) = pair.split_once('/').unwrap_or((pair, ""));
    {
        let mut choice = choice();
        choice.dark = dark.to_string();
        choice.light = light.to_string();
    }
    follow();
}

/// The choice in a few words, for the settings list.
pub(crate) fn label() -> String {
    if following() {
        format!("auto ({})", current_theme_name())
    } else {
        current_theme_name().to_string()
    }
}

/// What the automatic row of the picker does.
pub(crate) fn description() -> String {
    let choice = choice();
    format!(
        "match the terminal: {} when dark, {} when light",
        choice.dark, choice.light
    )
}

// The picker lists the automatic choice first and then every theme.

/// Number of rows in the picker.
pub(crate) fn picker_len() -> usize {
    theme_count().saturating_add(1)
}

/// The picker row of the current choice. `theme` is the one in use when the
/// picker opened; the active one may be a preview.
pub(crate) fn picker_cursor(theme: &str) -> usize {
    if following() {
        0
    } else {
        super::theme_index(theme).map_or(0, |index| index.saturating_add(1))
    }
}

/// The theme name in a picker row, or `None` for the automatic one.
pub(crate) fn picker_theme(row: usize) -> Option<&'static str> {
    theme_at(row.checked_sub(1)?).map(|theme| theme.name)
}

/// Shows a picker row without choosing it.
pub(crate) fn preview(row: usize) {
    match picker_theme(row) {
        Some(name) => {
            set_theme(name);
        }
        None => apply(&choice()),
    }
}

#[cfg(test)]
pub(super) fn reset_for_tests() {
    *CHOICE.lock().unwrap_or_else(PoisonError::into_inner) = Choice {
        following: false,
        dark: String::new(),
        light: String::new(),
        background: None,
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::{TEST_LOCK, reset_registry_for_tests};

    #[test]
    fn follows_the_background_and_keeps_a_theme_chosen_by_hand() {
        let _guard = TEST_LOCK.blocking_lock();
        reset_registry_for_tests();

        follow();
        assert_eq!(current_theme_name(), "forest", "unknown means the default");
        assert!(set_background(Some(Background::Light)));
        assert_eq!(current_theme_name(), "paper");
        assert!(!set_background(Some(Background::Light)), "nothing changed");

        assert!(choose("nord"));
        assert!(!set_background(Some(Background::Dark)));
        assert_eq!(current_theme_name(), "nord");
        assert_eq!(saved(), "nord");
        assert!(!choose("neon"));
        reset_registry_for_tests();
    }

    #[test]
    fn the_pair_is_chosen_saved_and_restored() {
        let _guard = TEST_LOCK.blocking_lock();
        reset_registry_for_tests();

        assert!(use_for(Background::Dark, "Dracula"));
        assert!(use_for(Background::Light, "dawn"));
        assert!(!use_for(Background::Light, "neon"));
        assert_eq!(current_theme_name(), "dracula");
        let text = saved();
        assert_eq!(text, "@auto:dracula/dawn");

        reset_registry_for_tests();
        set_background(Some(Background::Light));
        restore(&text);
        assert!(following());
        assert_eq!(current_theme_name(), "dawn");

        // A theme file that is gone falls back to the theme for that side.
        restore("@auto:gone/gone-too");
        assert_eq!(current_theme_name(), "paper");
        restore("ocean");
        assert!(!following());
        assert_eq!(current_theme_name(), "ocean");
        restore("");
        assert_eq!(current_theme_name(), "ocean");
        reset_registry_for_tests();
    }

    #[test]
    fn the_first_picker_row_is_the_automatic_one() {
        let _guard = TEST_LOCK.blocking_lock();
        reset_registry_for_tests();

        assert_eq!(picker_cursor("forest"), 1);
        assert_eq!(picker_theme(0), None);
        assert_eq!(picker_theme(1), Some("forest"));
        assert_eq!(picker_theme(picker_len()), None);
        set_background(Some(Background::Light));
        preview(0);
        assert_eq!(current_theme_name(), "paper");
        assert!(!following(), "a preview chooses nothing");
        follow();
        assert_eq!(picker_cursor("paper"), 0);
        reset_registry_for_tests();
    }

    #[test]
    fn reads_the_environment_hint() {
        for (value, expected) in [
            ("15;0", Some(Background::Dark)),
            ("0;15", Some(Background::Light)),
            ("0;default;7", Some(Background::Light)),
            ("12;8", Some(Background::Dark)),
            ("0;default", None),
            ("", None),
        ] {
            assert_eq!(Background::from_colorfgbg(value), expected, "{value}");
        }
    }
}
