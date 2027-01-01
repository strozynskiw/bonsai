use super::picker_common::*;
use super::*;
use crate::tui::theme::ThemeSource;

/// Provenance tag appended to a theme's picker subtitle. Built-ins carry none;
/// custom themes name the tier they were loaded from so shadowing is visible.
fn theme_source_suffix(source: ThemeSource) -> &'static str {
    match source {
        ThemeSource::Builtin => "",
        ThemeSource::Project => " · project theme",
        ThemeSource::Global => " · global theme",
    }
}

pub(super) fn render_theme_picker(f: &mut Frame, area: Rect, cursor: usize, original_theme: &str) {
    let footer = vec![
        Line::from(Span::styled("Preview updates while moving.", theme::dim())),
        footer_hint_line(THEME_HINTS),
    ];
    render_list_picker(f, area, "Themes", &[], &footer, |body_area| {
        let themes = theme::theme_overview();
        let cursor = cursor.min(themes.len());
        let current = theme::auto::picker_cursor(original_theme);
        let name_width = column_width(
            &themes,
            "",
            body_area.width.saturating_sub(23) as usize,
            |theme| theme.name.to_string(),
        );
        let automatic = ("auto", theme::auto::description());
        let themes = themes.iter().map(|option| {
            let source = theme_source_suffix(option.source);
            (option.name, format!("{}{source}", option.blurb))
        });
        let rows = std::iter::once(automatic)
            .chain(themes)
            .enumerate()
            .map(|(idx, (name, mut detail))| {
                if idx == current {
                    detail.push_str(" · current");
                }
                row_line(
                    idx == cursor,
                    pad_ascii(name, name_width),
                    Some(detail),
                    true,
                )
            })
            .collect::<Vec<_>>();
        let heights = rows
            .iter()
            .map(|line| row_line_height(line, body_area.width))
            .collect::<Vec<_>>();
        // Blurbs are prose and wrap: the window spends lines, not rows.
        let shown = visible_rows(body_area, &heights, cursor);
        ListView::new(rows[shown.clone()].to_vec(), shown, rows.len())
    });
}
