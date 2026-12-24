use super::picker_common::*;
use super::*;
use crate::tui::agent_composer::AgentBrowserRow;

pub(super) fn render_agent_browser(
    f: &mut Frame,
    area: Rect,
    rows: &[AgentBrowserRow],
    cursor: usize,
) {
    let description = rows
        .get(cursor)
        .map(|row| row.description.clone())
        .unwrap_or_default();
    let footer = vec![
        Line::from(Span::styled(description, theme::dim())),
        footer_hint_line(AGENT_BROWSER_HINTS),
    ];
    render_list_picker(f, area, "Agents & Subagents", &[], &footer, |body_area| {
        if rows.is_empty() {
            return modal_empty_body("No agent or subagent definitions are installed.");
        }
        let name_width = column_width(rows, "", body_area.width.saturating_sub(23) as usize, |r| {
            r.name.clone()
        });
        let lines = rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                if body_area.width < 80 {
                    let tag = if row.enabled {
                        format!("{} · {}", row.origin.label(), row.definition_kind.label())
                    } else {
                        "disabled".to_owned()
                    };
                    return row_line(
                        idx == cursor,
                        pad_ascii(&row.name, name_width),
                        Some(tag),
                        row.enabled,
                    );
                }
                let mut tag = format!("{} · {}", row.origin.label(), row.definition_kind.label());
                if let Some(model) = &row.model {
                    tag.push_str(" · ");
                    tag.push_str(crate::tui::pickers::short_model_label(model));
                }
                if !row.enabled {
                    tag.push_str(" · disabled");
                }
                row_line(
                    idx == cursor,
                    pad_ascii(&row.name, name_width),
                    Some(tag),
                    row.enabled,
                )
            })
            .collect::<Vec<_>>();
        let heights = lines
            .iter()
            .map(|line| row_line_height(line, body_area.width, 0))
            .collect::<Vec<_>>();
        visible_rows(body_area, &heights, cursor)
            .map(|idx| lines[idx].clone())
            .collect()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn browser_renders_selected_agent_and_actions() {
        let area = Rect::new(0, 0, 80, 12);
        let rows = vec![AgentBrowserRow {
            name: "reviewer".to_string(),
            description: "Reviews the current diff".to_string(),
            origin: crate::tui::agent_composer::AgentOrigin::Project,
            definition_kind: crate::tui::agent_composer::AgentDefinitionKind::Subagent,
            builtin_id: None,
            enabled: true,
            model: None,
            source_path: None,
        }];
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        terminal
            .draw(|frame| render_agent_browser(frame, area, &rows, 0))
            .expect("agent browser should render");
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("> reviewer"));
        assert!(text.contains("project · subagent"));
        assert!(text.contains("Reviews the current diff"));
        assert!(text.contains("Space/t enable/disable"));
    }
}
