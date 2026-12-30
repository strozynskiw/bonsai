//! Keyboard legends share the same order and spelling across terminal sizes.
//! Callers supply actual bindings. Modal keys are local to the dialog, while
//! composer shortcuts come from the user's keymap.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

type Hint<'a> = (&'a str, &'a str);

fn escape(key: &str) -> bool {
    key == "Esc Esc" || key.split('/').any(|part| part == "Esc")
}

// Keep names readable in both display modes. An explicit action such as
// "i insert draft" also stays first when the page has no Enter binding.
fn primary(key: &str) -> bool {
    !escape(key) && (key == "Ctrl+C" || key.split('/').any(|part| part == "Enter"))
}

fn movement(key: &str) -> bool {
    key.split('/')
        .any(|part| matches!(part, "Up" | "Down" | "Left" | "Right" | "PgUp" | "Tab"))
}

fn pair_width((key, label): Hint<'_>) -> usize {
    key.width() + label.width() + usize::from(!label.is_empty())
}

/// Produce alternating key and label spans so multi-row footers can wrap at
/// pair boundaries. A one-row legend first reduces spacing, then drops whole
/// optional actions from the end, reserving room for Escape.
pub(crate) fn line(
    pairs: &[Hint<'_>],
    width: usize,
    key_style: Style,
    label_style: Style,
) -> Line<'static> {
    let mut hints = pairs.to_vec();
    let first = pairs
        .first()
        .map(|hint| hint.0)
        .filter(|_| !pairs.iter().any(|hint| primary(hint.0)));
    hints.sort_by_key(|&(key, _)| {
        if escape(key) {
            3
        } else if primary(key) || Some(key) == first {
            0
        } else if movement(key) {
            1
        } else {
            2
        }
    });
    let mut used = hints.iter().copied().map(pair_width).sum::<usize>();
    let mut gap = "  ";
    while used + 2 * hints.len().saturating_sub(1) > width {
        if used + hints.len().saturating_sub(1) <= width {
            gap = " ";
            break;
        }
        let Some(last) = hints.last() else { break };
        let index = hints.len() - 1 - usize::from(hints.len() > 1 && escape(last.0));
        used -= pair_width(hints.remove(index));
    }
    let mut spans = Vec::with_capacity(hints.len() * 2);
    for (index, &(key, label)) in hints.iter().enumerate() {
        spans.push(Span::styled(key.to_owned(), key_style));
        let separator = if index + 1 == hints.len() { "" } else { gap };
        let space = if label.is_empty() { "" } else { " " };
        spans.push(Span::styled(
            format!("{space}{label}{separator}"),
            label_style,
        ));
    }
    Line::from(spans)
}

/// A single line of plain text, for a frame title or a uniformly styled bar.
pub(crate) fn text(pairs: &[Hint<'_>], width: usize) -> String {
    line(pairs, width, Style::default(), Style::default()).to_string()
}
