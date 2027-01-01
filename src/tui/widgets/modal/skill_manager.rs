use super::common::*;
use super::picker_common::*;
use super::*;
use crate::tui::skill_manager::{SkillRow, SkillRowKind};

const PANEL_TITLE: &str = "Skills";
const DETAIL_TITLE: &str = "Instructions";

pub(super) fn render_skill_manager(
    f: &mut Frame,
    area: Rect,
    app: &AppState,
    rows: &[SkillRow],
    cursor: usize,
) {
    if rows.is_empty() {
        render_modal_notice(f, area, PANEL_TITLE, "No skills available.");
        return;
    }
    let hint = rows.get(cursor).map(action_hint).unwrap_or_default();
    let footer_lines = vec![
        Line::from(Span::styled(hint, theme::dim())),
        footer_hint_line(SKILL_HINTS),
    ];
    render_list_detail_modal(
        f,
        area,
        app,
        ListDetailModal {
            title: PANEL_TITLE,
            detail_title: DETAIL_TITLE,
            split: list_split(area),
            detail_focused: true,
            footer_lines,
            modal_scroll: app.modal_ui.modal_scroll,
        },
        |frame, list_area, _detail_area| {
            let list = if rows.is_empty() {
                vec![Line::from(Span::styled("No skills", theme::dim()))].into()
            } else {
                let width = column_width(
                    rows,
                    "",
                    list_area.width.saturating_sub(20) as usize,
                    |row| row.name.clone(),
                );
                let lines = rows
                    .iter()
                    .enumerate()
                    .map(|(index, row)| {
                        row_line(
                            index == cursor,
                            pad_ascii(&row.name, width),
                            Some(list_row_tag(row)),
                            row.kind.is_advertised() && !row.disabled,
                        )
                    })
                    .collect::<Vec<_>>();
                let heights = lines
                    .iter()
                    .map(|line| row_line_height(line, list_area.width))
                    .collect::<Vec<_>>();
                let shown = visible_rows(list_area, &heights, cursor);
                ListView::new(lines[shown.clone()].to_vec(), shown, lines.len())
            };
            render_list(frame, list_area, list);
            rows.get(cursor).map(skill_detail_lines).unwrap_or_default()
        },
    );
}

/// The instructions always have the focus, which would hide the list when both
/// do not fit side by side. Stack them instead.
fn list_split(area: Rect) -> ListDetailSplit {
    if list_detail_shell_regions(area).body.width < 88 {
        ListDetailSplit::Vertical
    } else {
        ListDetailSplit::Horizontal
    }
}

/// The compact tag shown after a skill's name in the list: its status word, plus
/// a `●` when its body is loaded into the conversation. A `.disabled` user skill
/// keeps its provenance but is marked disabled, matching a disabled built-in.
fn list_row_tag(row: &SkillRow) -> String {
    let mut tag = row.kind.label().to_string();
    if row.disabled && !matches!(row.kind, SkillRowKind::Builtin(_)) {
        tag.push_str(" · disabled");
    }
    if row.loaded {
        tag.push_str(" ●");
    }
    tag
}

/// The per-row footer hint: what actions apply to the selected skill.
fn action_hint(row: &SkillRow) -> String {
    if !row.disablable {
        return "Shadowed by a user skill. Select its project or global row to manage it."
            .to_string();
    }
    if row.disabled {
        "Disabled for good. Space to re-enable.".to_string()
    } else if matches!(row.kind, SkillRowKind::Builtin(state) if !state.is_active()) {
        "Inactive here. Space to disable it entirely.".to_string()
    } else {
        "Active. Space to disable it for good.".to_string()
    }
}

fn status_color(kind: SkillRowKind) -> ratatui::style::Color {
    let palette = theme::palette();
    match kind {
        SkillRowKind::Project | SkillRowKind::Global => palette.tool,
        SkillRowKind::Builtin(state) if state.is_active() => palette.success,
        SkillRowKind::Builtin(_) => palette.dim,
    }
}

/// The detail-pane content for a skill: metadata header, then the full body.
fn skill_detail_lines(row: &SkillRow) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        row.name.clone(),
        theme::label(theme::palette().text),
    )));
    lines.push(Line::from(vec![
        Span::styled("status: ", theme::dim()),
        Span::styled(
            row.kind.label().to_string(),
            status_style(status_color(row.kind)),
        ),
        Span::styled("   source: ", theme::dim()),
        Span::styled(row.source.clone(), theme::dim()),
    ]));
    lines.push(Line::from(Span::styled(
        if row.loaded {
            "● loaded into this session"
        } else {
            "not loaded this session"
        }
        .to_string(),
        if row.loaded {
            theme::body(theme::palette().success)
        } else {
            theme::dim()
        },
    )));
    if !row.activation_hint.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("activate with: {}", row.activation_hint),
            theme::dim(),
        )));
    }
    lines.push(Line::from(""));
    if row.body.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "(no instructions body)",
            theme::dim(),
        )));
    } else {
        // Logical lines only — the Paragraph wraps at `width` on render, and
        // `wrapped_line_count` accounts for that in the scroll-max math below.
        for body_line in join_wrapped_lines(&row.body) {
            lines.push(Line::from(Span::styled(
                body_line,
                theme::body(theme::palette().text),
            )));
        }
    }
    lines
}

/// Joins Markdown prose that its author wrapped by hand, so the panel can wrap
/// it once at its own width. Code, tables, headings and list items keep their lines.
fn join_wrapped_lines(body: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut fenced = false;
    let mut in_prose = false;
    for line in body.lines() {
        let text = line.trim_start();
        let fence = text.starts_with("```") || text.starts_with("~~~");
        let listed = is_list_item(text);
        let heading_or_table = text.starts_with(['#', '|']);
        let continues = in_prose
            && !(text.is_empty() || fence || listed || heading_or_table || text.starts_with('>'));
        match lines.last_mut() {
            Some(previous) if continues => {
                previous.push(' ');
                previous.push_str(text);
            }
            _ => lines.push(line.to_string()),
        }
        fenced ^= fence;
        let code = !continues && !listed && line.starts_with("    ");
        // Two trailing spaces or a backslash ask for a line break.
        let hard_break = line.ends_with("  ") || line.ends_with('\\');
        in_prose = !(fenced || fence || code || hard_break || heading_or_table || text.is_empty());
    }
    lines
}

fn is_list_item(text: &str) -> bool {
    if ["- ", "* ", "+ "]
        .iter()
        .any(|marker| text.starts_with(marker))
    {
        return true;
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && (text[digits..].starts_with(". ") || text[digits..].starts_with(") "))
}

/// Max detail scroll for the selected skill — total wrapped body height minus
/// the visible detail height. Shared with `common::max_modal_scroll`.
pub(super) fn skill_detail_max_scroll(area: Rect, rows: &[SkillRow], cursor: usize) -> u16 {
    let Some(row) = rows.get(cursor.min(rows.len().saturating_sub(1))) else {
        return 0;
    };
    let (_, detail_area, _) = list_detail_regions(area, list_split(area));
    detail_max_scroll(detail_pane_inner(detail_area), &skill_detail_lines(row))
}

#[cfg(test)]
mod tests {
    use super::join_wrapped_lines;

    #[test]
    fn hand_wrapped_prose_joins_and_everything_else_keeps_its_lines() {
        let body = "# Title\nFirst line\ngoes on.\n\n1. Identify the\n   surface.\n2. Next\n\n\
                    ```sh\none\ntwo\n```\nAfter\ncode.\n\n| a |\n| b |\n\n    indented\n    code\n\
                    \nBreak  \nhere";
        assert_eq!(
            join_wrapped_lines(body),
            [
                "# Title",
                "First line goes on.",
                "",
                "1. Identify the surface.",
                "2. Next",
                "",
                "```sh",
                "one",
                "two",
                "```",
                "After code.",
                "",
                "| a |",
                "| b |",
                "",
                "    indented",
                "    code",
                "",
                "Break  ",
                "here",
            ]
        );
    }
}
