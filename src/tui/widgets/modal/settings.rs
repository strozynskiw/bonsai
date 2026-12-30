use super::picker_common::*;
use super::*;
use crate::tui::event::SettingsRow;
use unicode_width::UnicodeWidthStr;

const SETTINGS_COLUMN_GAP: u16 = 3;
const SETTINGS_DESCRIPTION_GAP: usize = 1;
const SETTINGS_HORIZONTAL_PADDING: u16 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ControlDisplay {
    Options,
    Selected,
}

#[derive(Clone, Copy, Debug)]
struct SettingsTableLayout {
    key_width: usize,
    control_width: usize,
    control_display: ControlDisplay,
    show_descriptions: bool,
}

/// Render `/settings` as a full-screen responsive surface. Wide terminals split
/// complete sections across two columns; narrow terminals use one windowed list.
/// Both layouts keep the focused row visible and hide folded section contents.
pub(super) fn render_settings(
    f: &mut Frame,
    area: Rect,
    rows: &[SettingsRow],
    cursor: usize,
    restart: bool,
) {
    let panel = theme::frame("Settings", true).style(theme::panel());
    let inner = panel.inner(area);
    f.render_widget(panel, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let content = inner.inner(Margin {
        vertical: 0,
        horizontal: SETTINGS_HORIZONTAL_PADDING,
    });
    if content.height == 0 || content.width == 0 {
        return;
    }
    let cursor = cursor.min(rows.len().saturating_sub(1));

    let footer = if content.width < 94 {
        let hint = if restart {
            "Restart to load trusted project features".to_owned()
        } else {
            match rows.get(cursor) {
                Some(SettingsRow::Action { key, .. }) => format!("Enter opens {key}"),
                Some(SettingsRow::Choice {
                    note: Some(note), ..
                }) => note.clone(),
                Some(SettingsRow::Section { expanded, .. }) => {
                    format!("Enter to {}", if *expanded { "collapse" } else { "expand" })
                }
                _ => "Left/Right cycles the selected value".into(),
            }
        };
        // Keep the selected setting's explanation intact on narrow screens.
        let full = format!("Choices apply live · {hint}");
        let mut lines = if full.width() <= usize::from(content.width) {
            vec![modal_subtitle(full)]
        } else if hint.width() > usize::from(content.width)
            && matches!(
                rows.get(cursor),
                Some(SettingsRow::Choice {
                    id: crate::tui::event::SettingId::SandboxNetwork,
                    ..
                })
            )
        {
            hint.split(" · ").map(modal_subtitle).collect()
        } else {
            vec![modal_subtitle(hint)]
        };
        lines.push(footer_hint_line(SETTINGS_HINTS));
        lines
    } else {
        settings_footer(restart)
    };
    let footer_height = (action_height(&footer, content.width as usize) as u16)
        .min(content.height.saturating_sub(1));
    let regions = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(footer_height)])
        .split(content);
    let body_area = regions[0];

    if (40..94).contains(&content.width) {
        let mut visible = crate::tui::settings::visible_rows(rows)
            .filter(|(_, r)| !matches!(r, SettingsRow::Header(label) if *label!="Sandbox" && *label!="Appearance"))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        let current = visible.iter().position(|i| *i == cursor).unwrap_or(0);
        let range = visible_picker_rows(visible.len(), current, body_area.height as usize);
        let mut table = settings_table_layout(rows, body_area.width as usize);
        table.control_display = ControlDisplay::Selected;
        table.show_descriptions = false;
        table.control_width = (body_area.width as usize).saturating_sub(table.key_width + 5);
        let lines = visible
            .drain(range)
            .map(|i| {
                let mut row = rows[i].clone();
                if let SettingsRow::Choice { key, .. } | SettingsRow::Action { key, .. } = &mut row
                    && matches!(*key, "level" | "mode" | "default store")
                    && let Some(SettingsRow::Header(name)) =
                        i.checked_sub(1).and_then(|i| rows.get(i))
                {
                    *key = name;
                }
                settings_row_line(&row, i == cursor, table)
            })
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(lines).style(theme::panel()), body_area);
    } else if settings_columns_fit(body_area, rows) {
        render_settings_columns(f, body_area, rows, cursor);
    } else {
        render_settings_column(f, body_area, rows, 0, cursor);
    }

    render_actions(f, regions[1], &footer);
}

fn settings_columns_fit(area: Rect, rows: &[SettingsRow]) -> bool {
    if settings_section_boundaries(rows).len() < 2 || area.width <= SETTINGS_COLUMN_GAP {
        return false;
    }
    let split = settings_column_split(rows);
    let available = area.width.saturating_sub(SETTINGS_COLUMN_GAP);
    let left_width = available / 2;
    let right_width = available.saturating_sub(left_width);
    usize::from(left_width) >= settings_full_table_width(&rows[..split])
        && usize::from(right_width) >= settings_full_table_width(&rows[split..])
}

fn render_settings_columns(f: &mut Frame, area: Rect, rows: &[SettingsRow], cursor: usize) {
    let split = settings_column_split(rows);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Fill(1),
            Constraint::Length(SETTINGS_COLUMN_GAP),
            Constraint::Fill(1),
        ])
        .split(area);
    render_settings_column(f, columns[0], &rows[..split], 0, cursor);
    render_settings_column(f, columns[2], &rows[split..], split, cursor);
}

/// Split at the section boundary that most closely balances rendered pane
/// heights, so a section header is never detached from its rows.
fn settings_column_split(rows: &[SettingsRow]) -> usize {
    let boundaries = settings_section_boundaries(rows);
    let total_height = settings_rendered_height(rows);
    boundaries
        .into_iter()
        .skip(1)
        .min_by_key(|boundary| {
            let left_height = settings_rendered_height(&rows[..*boundary]);
            left_height.abs_diff(total_height.saturating_sub(left_height))
        })
        .unwrap_or(rows.len())
}

fn settings_section_boundaries(rows: &[SettingsRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| row.is_header().then_some(index))
        .collect()
}

fn settings_rendered_height(rows: &[SettingsRow]) -> usize {
    rows.len()
}

fn settings_spacious_height(rows: &[SettingsRow], visible: &[usize]) -> usize {
    visible.len()
        + visible
            .iter()
            .skip(1)
            .filter(|&&index| rows[index].is_header())
            .count()
}

fn render_settings_column(
    f: &mut Frame,
    area: Rect,
    rows: &[SettingsRow],
    base_index: usize,
    cursor: usize,
) {
    if area.height == 0 || area.width == 0 || rows.is_empty() {
        return;
    }

    let table = settings_table_layout(rows, area.width as usize);
    let local_cursor = cursor
        .checked_sub(base_index)
        .filter(|index| *index < rows.len())
        .unwrap_or(0);
    let visible: Vec<_> = crate::tui::settings::visible_rows(rows)
        .map(|(index, _)| index)
        .collect();
    let spacious = settings_spacious_height(rows, &visible) <= area.height as usize;
    let lines = window_settings_rows(rows, &visible, local_cursor, area.height as usize)
        .into_iter()
        .flat_map(|index| {
            let gap = (spacious && index > 0 && rows[index].is_header()).then(Line::default);
            gap.into_iter().chain(std::iter::once(settings_row_line(
                &rows[index],
                base_index + index == cursor,
                table,
            )))
        })
        .collect::<Vec<_>>();
    f.render_widget(Paragraph::new(lines).style(theme::panel()), area);
}

fn window_settings_rows(
    rows: &[SettingsRow],
    visible: &[usize],
    cursor: usize,
    height: usize,
) -> Vec<usize> {
    if visible.is_empty() || height == 0 {
        return Vec::new();
    }
    let cursor = visible
        .partition_point(|&index| index < cursor)
        .min(visible.len() - 1);
    let range = visible_picker_rows(visible.len(), cursor, height);
    let mut window = visible[range].to_vec();
    let cursor = visible[cursor];
    let header = rows[..=cursor]
        .iter()
        .rposition(SettingsRow::is_header)
        .unwrap_or(cursor);
    if height >= 2 && !window.contains(&header) {
        window[0] = header;
    }
    window
}

fn settings_key_width(rows: &[SettingsRow]) -> usize {
    rows.iter()
        .filter_map(|row| match row {
            SettingsRow::Choice { key, .. } | SettingsRow::Action { key, .. } => {
                Some(UnicodeWidthStr::width(*key))
            }
            SettingsRow::Header(_) | SettingsRow::Section { .. } => None,
        })
        .max()
        .unwrap_or(0)
}

fn settings_table_layout(rows: &[SettingsRow], body_width: usize) -> SettingsTableLayout {
    let desired_key_width = settings_key_width(rows);
    let desired_selected_width = rows.iter().map(settings_selected_width).max().unwrap_or(0);
    let choice_selected_width = rows
        .iter()
        .filter(|row| matches!(row, SettingsRow::Choice { .. }))
        .map(settings_selected_width)
        .max()
        .unwrap_or(1);
    let table_width = body_width.saturating_sub(AXIS_MARKER_WIDTH + AXIS_KEY_GAP);
    let reserved_control_width = choice_selected_width.min(table_width.saturating_sub(1));
    let key_width = desired_key_width.min(table_width.saturating_sub(reserved_control_width));
    let selected_width = desired_selected_width.min(table_width.saturating_sub(key_width));
    let prefix_width = AXIS_MARKER_WIDTH + key_width + AXIS_KEY_GAP;
    let options_width = rows.iter().map(settings_options_width).max().unwrap_or(0);
    let description_width = rows
        .iter()
        .map(settings_description_width)
        .max()
        .unwrap_or(0);
    let options_with_descriptions =
        prefix_width + options_width + SETTINGS_DESCRIPTION_GAP + description_width;
    let (control_display, control_width) = if options_with_descriptions <= body_width {
        (ControlDisplay::Options, options_width)
    } else {
        (ControlDisplay::Selected, selected_width)
    };
    let show_descriptions = description_width > 0
        && prefix_width + control_width + SETTINGS_DESCRIPTION_GAP + description_width
            <= body_width;
    SettingsTableLayout {
        key_width,
        control_width,
        control_display,
        show_descriptions,
    }
}

fn settings_full_table_width(rows: &[SettingsRow]) -> usize {
    AXIS_MARKER_WIDTH
        + settings_key_width(rows)
        + AXIS_KEY_GAP
        + rows.iter().map(settings_options_width).max().unwrap_or(0)
        + SETTINGS_DESCRIPTION_GAP
        + rows
            .iter()
            .map(settings_description_width)
            .max()
            .unwrap_or(0)
}

fn settings_selected_width(row: &SettingsRow) -> usize {
    match row {
        SettingsRow::Choice {
            values, current, ..
        } => values
            .get(*current)
            .map_or(1, |value| UnicodeWidthStr::width(*value)),
        SettingsRow::Action { value, .. } => UnicodeWidthStr::width(value.as_str()),
        SettingsRow::Header(_) | SettingsRow::Section { .. } => 0,
    }
}

fn settings_options_width(row: &SettingsRow) -> usize {
    match row {
        SettingsRow::Choice { values, .. } => settings_axis_options_width(values) + 2,
        _ => settings_selected_width(row),
    }
}

fn settings_description_width(row: &SettingsRow) -> usize {
    match row {
        SettingsRow::Choice { note, .. } => note.as_deref().map_or(0, UnicodeWidthStr::width),
        SettingsRow::Action { .. } => "Enter to change".len(),
        SettingsRow::Header(_) | SettingsRow::Section { .. } => 0,
    }
}

fn settings_axis_options_width(values: &[&str]) -> usize {
    values
        .iter()
        .map(|value| UnicodeWidthStr::width(*value))
        .sum::<usize>()
        + values.len().saturating_sub(1) * AXIS_OPTION_GAP.len()
}

fn settings_row_line(
    row: &SettingsRow,
    focused: bool,
    table: SettingsTableLayout,
) -> Line<'static> {
    let marker = if focused { "> " } else { "  " };
    match row {
        SettingsRow::Header(label) => Line::from(vec![
            Span::styled(marker, theme::muted()),
            Span::styled(*label, theme::title()),
        ]),
        SettingsRow::Section { label, expanded } => Line::from(vec![
            Span::styled(marker, theme::muted()),
            Span::styled(if *expanded { "[-] " } else { "[+] " }, theme::muted()),
            Span::styled(*label, theme::title()),
        ]),
        SettingsRow::Choice {
            key,
            values,
            current,
            note,
            ..
        } => {
            let mut spans = settings_row_prefix(marker, key, table.key_width);
            if table.control_display == ControlDisplay::Options {
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        spans.push(Span::styled(AXIS_OPTION_GAP, theme::muted()));
                    }
                    spans.push(if index == *current {
                        Span::styled(format!("[{value}]"), axis_selected_style())
                    } else {
                        Span::styled(*value, theme::dim())
                    });
                }
            } else {
                let value = values.get(*current).copied().unwrap_or("?");
                // Control value (metadata): the control column has a fixed width,
                // and the full option set is listed when it fits.
                spans.push(Span::styled(
                    truncate_ascii(value, table.control_width),
                    axis_selected_style(),
                ));
            }
            pad_control(
                &mut spans,
                settings_control_width(row, table.control_display),
                table,
            );
            if table.show_descriptions
                && let Some(note) = note
            {
                spans.push(Span::styled(note.clone(), theme::dim()));
            }
            Line::from(spans)
        }
        SettingsRow::Action { key, value, .. } => {
            let mut spans = settings_row_prefix(marker, key, table.key_width);
            // Action value (metadata): the control column has a fixed width.
            let value = truncate_ascii(value, table.control_width);
            let value_width = UnicodeWidthStr::width(value.as_str());
            spans.push(Span::styled(value, axis_selected_style()));
            pad_control(&mut spans, value_width, table);
            if table.show_descriptions {
                spans.push(Span::styled("Enter to change", theme::dim()));
            }
            Line::from(spans)
        }
    }
}

fn settings_row_prefix(marker: &'static str, key: &str, key_width: usize) -> Vec<Span<'static>> {
    // Key label (metadata): the key column has a fixed width.
    let key = truncate_ascii(key, key_width);
    let key_padding = key_width.saturating_sub(UnicodeWidthStr::width(key.as_str()));
    vec![
        Span::styled(marker, theme::muted()),
        Span::styled(format!("{key}{}", " ".repeat(key_padding)), theme::dim()),
        Span::styled(" ".repeat(AXIS_KEY_GAP), theme::muted()),
    ]
}

fn settings_control_width(row: &SettingsRow, display: ControlDisplay) -> usize {
    match display {
        ControlDisplay::Options => settings_options_width(row),
        ControlDisplay::Selected => settings_selected_width(row),
    }
}

fn pad_control(spans: &mut Vec<Span<'static>>, width: usize, table: SettingsTableLayout) {
    if table.show_descriptions {
        spans.push(Span::styled(
            " ".repeat(table.control_width.saturating_sub(width) + SETTINGS_DESCRIPTION_GAP),
            theme::muted(),
        ));
    }
}

fn settings_footer(restart: bool) -> Vec<Line<'static>> {
    vec![
        Line::from(Span::styled(
            if restart {
                "Live settings · Restart to load trusted project features · Esc returns from a picker"
            } else {
                "Choices apply live · Esc returns from a picker · Credential storage applies to new sign-ins"
            },
            theme::dim(),
        )),
        super::common::footer_hint_line(SETTINGS_HINTS),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_split_balances_rendered_section_heights() {
        let rows = vec![
            SettingsRow::Header("One"),
            action("one"),
            SettingsRow::Header("Two"),
            action("two"),
            action("three"),
            SettingsRow::Header("Three"),
            action("four"),
            action("five"),
        ];

        assert_eq!(settings_column_split(&rows), 5);
    }

    #[test]
    fn spacious_height_includes_gaps_between_sections() {
        let rows = vec![
            SettingsRow::Header("One"),
            action("one"),
            SettingsRow::Header("Two"),
            action("two"),
            SettingsRow::Header("Three"),
        ];

        assert_eq!(settings_rendered_height(&rows), 5);
        assert_eq!(settings_spacious_height(&rows, &[0, 1, 2, 3, 4]), 7);
    }

    #[test]
    fn constrained_window_keeps_cursor_and_section_header() {
        let rows = vec![
            SettingsRow::Header("One"),
            action("one"),
            SettingsRow::Header("Two"),
            action("two"),
            action("three"),
            action("four"),
        ];

        assert_eq!(
            window_settings_rows(&rows, &[0, 1, 2, 3, 4, 5], 5, 3),
            vec![2, 4, 5]
        );
    }

    #[test]
    fn table_layout_measures_terminal_cell_widths() {
        let rows = vec![SettingsRow::Action {
            id: crate::tui::event::SettingId::Model,
            key: "テーマ",
            value: "模型".to_string(),
        }];

        let table = settings_table_layout(&rows, 40);
        assert_eq!(table.key_width, 6);
        assert_eq!(table.control_width, 4);
    }

    fn action(key: &'static str) -> SettingsRow {
        SettingsRow::Action {
            id: crate::tui::event::SettingId::Model,
            key,
            value: "value".to_string(),
        }
    }
}
