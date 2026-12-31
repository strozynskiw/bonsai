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

pub(super) fn render_theme_picker(f: &mut Frame, area: Rect, cursor: usize) {
    let footer = vec![
        Line::from(Span::styled("Preview updates while moving.", theme::dim())),
        footer_hint_line(THEME_HINTS),
    ];
    render_list_picker(f, area, "Themes", &[], &footer, |body_area| {
        let themes = theme::theme_overview();
        let cursor = cursor.min(themes.len().saturating_sub(1));
        let current = theme::current_theme_index();
        let name_width = column_width(
            &themes,
            "",
            body_area.width.saturating_sub(23) as usize,
            |theme| theme.name.to_string(),
        );
        let rows = themes
            .iter()
            .enumerate()
            .map(|(idx, option)| {
                let mut detail = option.blurb.to_string();
                detail.push_str(theme_source_suffix(option.source));
                if idx == current {
                    detail.push_str(" · current");
                }
                row_line(
                    idx == cursor,
                    pad_ascii(option.name, name_width),
                    Some(detail),
                    true,
                )
            })
            .collect::<Vec<_>>();
        let heights = rows
            .iter()
            .map(|line| row_line_height(line, body_area.width, 0))
            .collect::<Vec<_>>();
        // Blurbs are prose and wrap: the window spends lines, not rows.
        let shown = visible_rows(body_area, &heights, cursor);
        ListView::new(rows[shown.clone()].to_vec(), shown, rows.len())
    });
}
