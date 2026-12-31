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
            return modal_empty_body("No agent definitions installed. See /subagents for runs.")
                .into();
        }
        let columns = body_area.width.saturating_sub(2) as usize;
        let name_width = column_width(rows, "", columns / 3, |row| row.name.clone());
        let model_width = column_width(rows, "", columns / 3, |row| model_label(row).to_owned());
        let lines = rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let state = if row.enabled { "on " } else { "off" };
                let details = format!(
                    "{state}  {}  {} {}",
                    pad_ascii(model_label(row), model_width),
                    row.origin.label(),
                    row.definition_kind.label()
                );
                row_line(
                    idx == cursor,
                    pad_ascii(&row.name, name_width),
                    Some(details),
                    row.enabled,
                )
            })
            .collect::<Vec<_>>();
        let heights = lines
            .iter()
            .map(|line| row_line_height(line, body_area.width, 0))
            .collect::<Vec<_>>();
        let shown = visible_rows(body_area, &heights, cursor);
        ListView::new(lines[shown.clone()].to_vec(), shown, lines.len())
    });
}

fn model_label(row: &AgentBrowserRow) -> &str {
    row.model
        .as_deref()
        .map_or("same as chat", crate::tui::pickers::short_model_label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn browser_renders_selected_agent_and_actions() {
        let area = Rect::new(0, 0, 80, 12);
        let row = AgentBrowserRow {
            name: "reviewer".to_string(),
            description: "Reviews the current diff".to_string(),
            origin: crate::tui::agent_composer::AgentOrigin::Project,
            definition_kind: crate::tui::agent_composer::AgentDefinitionKind::Subagent,
            builtin_id: None,
            enabled: true,
            model: None,
            source_path: None,
        };
        let rows = vec![
            row.clone(),
            AgentBrowserRow {
                name: "scout".to_string(),
                enabled: false,
                model: Some("openai/fast-model".to_string()),
                ..row
            },
        ];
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
        assert!(text.contains("> reviewer  on   same as chat  project subagent"));
        assert!(text.contains("  scout     off  fast-model    project subagent"));
        assert!(text.contains("Reviews the current diff"));
        assert!(text.contains("Space/t enable/disable"));
    }
}
