use super::picker_common::*;
use super::*;

/// Render the `/mode` posture picker. Each axis has a non-selectable header
/// row followed by one or more value rows; navigation only ever rests on a
/// value row, which carries the `>` marker. Every value row shows its full
/// option set with the current choice highlighted; when a row is too wide for
/// the panel it collapses to just the selected option. The bottom-pinned
/// footer carries the navigation hints.
pub(super) fn render_mode_picker(f: &mut Frame, area: Rect, rows: &[ModeRow], cursor: usize) {
    let footer = mode_picker_footer(rows, area.width.saturating_sub(MODAL_FRAME_COLUMNS));
    render_list_picker(f, area, "Mode", &[], &footer, |body_area| {
        if rows.is_empty() {
            return modal_empty_body("No posture axes are defined yet.").into();
        }
        let cursor = cursor.min(rows.len().saturating_sub(1));
        // Align every value column under a common key width so options line up.
        let key_width = rows
            .iter()
            .filter_map(|row| match row {
                ModeRow::Value { key, .. } => Some(key.len()),
                ModeRow::Header(_) => None,
            })
            .max()
            .unwrap_or(0);
        // A note can wrap even after the options collapse. Count those rows
        // before windowing, or the next focused setting can disappear.
        let lines = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                mode_picker_row_line(row, index == cursor, key_width, body_area.width as usize)
            })
            .collect::<Vec<_>>();
        let heights = lines
            .iter()
            .map(|line| row_line_height(line, body_area.width, 0))
            .collect::<Vec<_>>();
        let visible = sticky_rows(&heights, cursor, 0, body_area.height as usize);
        ListView::new(lines[visible.clone()].to_vec(), visible, lines.len())
    });
}

fn mode_picker_row_line(
    row: &ModeRow,
    focused: bool,
    key_width: usize,
    body_width: usize,
) -> Line<'static> {
    let marker = if focused { "> " } else { "  " };
    match row {
        ModeRow::Header(label) => Line::from(vec![
            Span::styled(marker, theme::muted()),
            Span::styled(*label, theme::title()),
        ]),
        ModeRow::Value {
            key,
            values,
            current,
            note,
            axis,
        } => {
            // The live network summary stays visible in the footer.
            let note = if *axis == crate::tui::event::ModeAxisId::SandboxNetwork {
                None
            } else {
                *note
            };
            let mut spans = row_key_prefix(focused, key, key_width);

            // Show every option when the whole row fits; otherwise fall back to
            // just the selected one so a narrow panel never wraps mid-row.
            let prefix_width = ROW_AXIS_PREFIX_WIDTH + key_width;
            let note_width = note.map_or(0, |note| note.len() + 4);
            if prefix_width + axis_options_width(values) + note_width <= body_width {
                push_axis_options(&mut spans, values, *current);
            } else {
                let value = values.get(*current).copied().unwrap_or("?");
                spans.push(Span::styled(value.to_string(), axis_selected_style()));
            }

            if let Some(note) = note {
                spans.push(Span::styled(format!("  ({note})"), theme::dim()));
            }
            Line::from(spans)
        }
    }
}

fn mode_picker_footer(rows: &[ModeRow], width: u16) -> Vec<Line<'static>> {
    let network = rows.iter().find_map(|row| match row {
        ModeRow::Value {
            axis: crate::tui::event::ModeAxisId::SandboxNetwork,
            note,
            ..
        } => *note,
        _ => None,
    });
    let network = network.unwrap_or("Network rules require confinement.");
    let mut footer = if network.chars().count() > usize::from(width) {
        network.split(" · ").map(modal_subtitle).collect()
    } else {
        vec![modal_subtitle(network)]
    };
    footer.push(super::common::footer_hint_line(MODE_HINTS));
    footer
}

#[cfg(test)]
mod tests {
    use super::super::tests::support::rendered_lines_text;
    use super::*;

    #[test]
    fn mode_picker_footer_describes_live_cycle_and_close_keys() {
        let footer = rendered_lines_text(&mode_picker_footer(&[], 80));
        assert!(footer.contains("Left/Right cycle"));
        assert!(footer.contains("Enter/Esc close"));
    }
}
