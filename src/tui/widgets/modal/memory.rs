use super::common::{ModalCaches, ModalScrollView};
use super::picker_common::{ListView, render_list};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::memory::entry::MemoryEntry;
use crate::tui::app::AppState;
use crate::tui::memory_manager::{MemoryAddWizardState, MemoryWizardField, MemoryWizardStep};
use crate::tui::theme;

use super::common::{footer_hint_line, render_modal_chrome, render_wizard_chrome};
use super::hints::{memory_hints, memory_wizard_hints};
use super::list_detail::render_detail_pane;
use super::list_detail::{ListDetailSplit, list_detail_panes, list_detail_shell_regions};
use super::picker_common::{FieldCaret, FormField, form_field_lines};
use super::table::{
    CellRender, CellStyle, TableColumn, TableWidth, table_body_lines, table_header, table_widths,
};

const MANAGER_TITLE: &str = "Memory";

fn wizard_title(state: &MemoryAddWizardState) -> &'static str {
    if state.editing.is_some() {
        "Edit Memory"
    } else {
        "Add Memory"
    }
}

/// Review/preview label for the file name: in edit mode the name is the fixed
/// original identity, not a slug derived from the (editable) description.
fn name_label(state: &MemoryAddWizardState) -> &'static str {
    if state.editing.is_some() {
        "name: "
    } else {
        "slug: "
    }
}

/// The table needs this many columns to show an entry on one line.
const TABLE_WIDTH: u16 = 76;

/// Entry details go beside the table only when it keeps [`TABLE_WIDTH`].
pub(super) fn memory_panes(body: Rect) -> (Rect, Rect) {
    let beside = list_detail_panes(body, ListDetailSplit::Horizontal);
    if beside.0.width >= TABLE_WIDTH {
        beside
    } else {
        list_detail_panes(body, ListDetailSplit::Vertical)
    }
}

pub(super) fn render_memory_manager(
    f: &mut Frame,
    area: Rect,
    app: &AppState,
    rows: &[MemoryEntry],
    cursor: usize,
) {
    let footer_lines = vec![footer_hint_line(memory_hints(rows.is_empty()))];
    let shell = list_detail_shell_regions(area);
    render_modal_chrome(f, area, MANAGER_TITLE, &shell, &[], &footer_lines);
    if rows.is_empty() {
        f.render_widget(
            Paragraph::new(super::common::NO_MEMORY)
                .style(theme::dim())
                .wrap(Wrap { trim: true }),
            shell.body,
        );
        return;
    }
    let (list_area, detail_area) = memory_panes(shell.body);
    if list_area.height == 0 || detail_area.height == 0 {
        return;
    }

    let cursor = cursor.min(rows.len().saturating_sub(1));
    let header_lines = if list_area.height < 7 {
        Vec::new()
    } else {
        manager_header_lines(rows)
    };
    // The table gets the lines the header does not use. The header is drawn inside
    // the same wrapping paragraph, so a header that wraps costs more than one row.
    let header_rows = super::common::wrapped_lines_height(&header_lines, list_area.width as usize);
    let list_height = (list_area.height as usize).saturating_sub(header_rows);
    let list = manager_list_lines(rows, cursor, list_area.width, list_height);
    render_list(f, list_area, list.under(header_lines));

    if let Some(row) = rows.get(cursor) {
        let detail_lines = memory_detail_lines(row);
        render_detail_pane(
            f,
            detail_area,
            "Entry",
            true,
            detail_lines,
            ModalScrollView {
                scroll: app.modal_ui.modal_scroll,
                selection: app.modal_ui.modal_selection.map(|s| s.range()),
            },
            ModalCaches {
                body: &app.modal_ui.modal_body_lines,
                body_rect: &app.modal_ui.modal_body_rect,
            },
        );
    } else {
        super::common::render_modal_notice(f, detail_area, "Entry", "No memory entries saved.");
    }
}

pub(super) fn render_memory_wizard(
    f: &mut Frame,
    area: Rect,
    app: &AppState,
    state: &MemoryAddWizardState,
) {
    let footer = vec![footer_hint_line(memory_wizard_hints(state.step))];
    let step = match state.step {
        MemoryWizardStep::Details => "1/3 · Details",
        MemoryWizardStep::Body => "2/3 · Body",
        MemoryWizardStep::Review => "3/3 · Review",
    };
    let title = format!("{} · {step}", wizard_title(state));
    let body = render_wizard_chrome(f, area, &title, &footer);
    if body.width == 0 || body.height == 0 {
        return;
    }

    if state.step == MemoryWizardStep::Review {
        let lines = wizard_review_lines(state);
        super::common::render_scroll_body(
            f,
            body,
            &lines,
            app.modal_ui.modal_selection.map(|s| s.range()),
            app.modal_ui.modal_scroll,
        );
        *app.modal_ui.modal_body_lines.borrow_mut() = lines;
        app.modal_ui.modal_body_rect.set(Some(body));
        return;
    }
    if body.width < 86 {
        match state.step {
            MemoryWizardStep::Details => render_memory_wizard_details(f, body, state),
            MemoryWizardStep::Body => render_memory_wizard_body(f, body, state),
            MemoryWizardStep::Review => {}
        }
        return;
    }

    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(body);
    let left = columns[0];
    let right = columns[1];

    match state.step {
        MemoryWizardStep::Details => render_memory_wizard_details(f, left, state),
        MemoryWizardStep::Body => render_memory_wizard_body(f, left, state),
        MemoryWizardStep::Review => {}
    }

    render_detail_pane(
        f,
        right,
        "Preview",
        true,
        wizard_preview_lines(state),
        ModalScrollView {
            scroll: app.modal_ui.modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

fn manager_header_lines(rows: &[MemoryEntry]) -> Vec<Line<'static>> {
    let enabled = rows.iter().filter(|row| row.enabled).count();
    let disabled = rows.len().saturating_sub(enabled);
    vec![
        Line::from(vec![
            Span::styled(
                entry_count_label(rows.len()),
                theme::body(theme::palette().text),
            ),
            Span::styled("  ", theme::dim()),
            Span::styled(
                format!("{enabled} enabled"),
                theme::body(theme::palette().success),
            ),
            Span::styled("  ", theme::dim()),
            Span::styled(format!("{disabled} disabled"), theme::dim()),
        ]),
        Line::from(""),
    ]
}

fn manager_list_lines(
    rows: &[MemoryEntry],
    cursor: usize,
    width: u16,
    visible_height: usize,
) -> ListView {
    if rows.is_empty() {
        return vec![Line::from(Span::styled(
            "No memory entries saved.",
            theme::dim(),
        ))]
        .into();
    }

    let columns = memory_columns();
    let widths = table_widths(width as usize, rows, &columns);
    table_body_lines(
        &rows.iter().collect::<Vec<_>>(),
        &columns,
        &widths,
        cursor,
        visible_height.max(1),
    )
    .under(vec![table_header(&columns, &widths)])
}

fn memory_columns() -> Vec<TableColumn<MemoryEntry>> {
    vec![
        TableColumn {
            header: "Name",
            width: TableWidth::Flex { min: 12 },
            render: CellRender::Value(|entry| entry.name.clone()),
            style: CellStyle::Custom(memory_name_style),
        },
        TableColumn {
            header: "Tier",
            width: TableWidth::Exact(8),
            render: CellRender::Value(|entry| entry.tier.label().to_string()),
            style: CellStyle::Meta,
        },
        TableColumn {
            header: "Type",
            width: TableWidth::Exact(12),
            render: CellRender::Value(|entry| entry.entry_type.label().to_string()),
            style: CellStyle::Meta,
        },
        TableColumn {
            header: "State",
            width: TableWidth::Exact(10),
            render: CellRender::Value(|entry| memory_state_label(entry.enabled).to_string()),
            style: CellStyle::Custom(memory_state_style),
        },
        TableColumn {
            header: "Updated",
            width: TableWidth::Exact(10),
            render: CellRender::Value(|entry| entry.updated.clone()),
            style: CellStyle::Meta,
        },
    ]
}

fn memory_name_style(entry: &MemoryEntry) -> Style {
    if entry.enabled {
        theme::body(theme::palette().text)
    } else {
        theme::dim()
    }
}

fn memory_state_style(entry: &MemoryEntry) -> Style {
    if entry.enabled {
        theme::body(theme::palette().success).add_modifier(Modifier::BOLD)
    } else {
        theme::dim()
    }
}

fn memory_state_label(enabled: bool) -> &'static str {
    if enabled { "enabled" } else { "disabled" }
}

pub(super) fn memory_detail_lines(entry: &MemoryEntry) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(
            entry.name.clone(),
            theme::label(theme::palette().text),
        )),
        Line::from(vec![
            Span::styled("tier: ", theme::dim()),
            Span::styled(
                entry.tier.label().to_string(),
                theme::body(theme::palette().text),
            ),
            Span::styled("   type: ", theme::dim()),
            Span::styled(
                entry.entry_type.label().to_string(),
                theme::body(theme::palette().text),
            ),
            Span::styled("   state: ", theme::dim()),
            Span::styled(
                memory_state_label(entry.enabled).to_string(),
                if entry.enabled {
                    theme::body(theme::palette().success)
                } else {
                    theme::dim()
                },
            ),
        ]),
        Line::from(vec![
            Span::styled("path: ", theme::dim()),
            Span::styled(entry.path.display().to_string(), theme::dim()),
        ]),
        Line::from(vec![
            Span::styled("created: ", theme::dim()),
            Span::styled(entry.created.clone(), theme::dim()),
            Span::styled("   updated: ", theme::dim()),
            Span::styled(entry.updated.clone(), theme::dim()),
        ]),
        Line::from(""),
        Line::from(Span::styled("description", theme::muted())),
        Line::from(Span::styled(
            entry.description.clone(),
            theme::body(theme::palette().text),
        )),
        Line::from(""),
        Line::from(Span::styled("body", theme::muted())),
    ];
    if entry.body.trim().is_empty() {
        lines.push(Line::from(Span::styled("(empty body)", theme::dim())));
    } else {
        for line in entry.body.lines() {
            lines.push(Line::from(Span::styled(
                line.to_string(),
                theme::body(theme::palette().text),
            )));
        }
    }
    lines
}

fn render_memory_wizard_details(f: &mut Frame, area: Rect, state: &MemoryAddWizardState) {
    let fields = [
        FormField {
            label: "Tier",
            value: state.tier.label(),
            active: matches!(state.field, MemoryWizardField::Tier),
            caret: FieldCaret::None,
            value_style: theme::body(theme::palette().text),
        },
        FormField {
            label: "Type",
            value: state.entry_type.label(),
            active: matches!(state.field, MemoryWizardField::Type),
            caret: FieldCaret::None,
            value_style: theme::body(theme::palette().text),
        },
        FormField {
            label: "Enabled",
            value: if state.enabled { "true" } else { "false" },
            active: matches!(state.field, MemoryWizardField::Enabled),
            caret: FieldCaret::None,
            value_style: if state.enabled {
                theme::body(theme::palette().success)
            } else {
                theme::dim()
            },
        },
        FormField {
            label: "Description",
            value: &state.description,
            active: matches!(state.field, MemoryWizardField::Description),
            caret: FieldCaret::End,
            value_style: theme::body(theme::palette().text),
        },
    ];
    let (lines, cursor) = form_field_lines(&fields, 12, area.width);
    let offset = cursor.map_or(0, |(r, _)| r.saturating_add(1).saturating_sub(area.height));
    f.render_widget(
        Paragraph::new(lines)
            .style(theme::panel())
            .scroll((offset, 0)),
        area,
    );
    if let Some((row, col)) = cursor {
        f.set_cursor_position(super::picker_common::clamp_cursor(
            area,
            area.x + col,
            area.y + row.saturating_sub(offset),
        ));
    }
}

fn render_memory_wizard_body(f: &mut Frame, area: Rect, state: &MemoryAddWizardState) {
    super::agent_composer::render_text_editor(f, area, &state.body.text, state.body.cursor, true);
}

pub(super) fn wizard_review_lines(state: &MemoryAddWizardState) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled("Review", theme::label(theme::palette().text))),
        Line::from(vec![
            Span::styled("tier: ", theme::dim()),
            Span::styled(
                state.tier.label().to_string(),
                theme::body(theme::palette().text),
            ),
            Span::styled("   type: ", theme::dim()),
            Span::styled(
                state.entry_type.label().to_string(),
                theme::body(theme::palette().text),
            ),
            Span::styled("   state: ", theme::dim()),
            Span::styled(
                if state.enabled { "enabled" } else { "disabled" }.to_string(),
                if state.enabled {
                    theme::body(theme::palette().success)
                } else {
                    theme::dim()
                },
            ),
        ]),
        Line::from(vec![
            Span::styled(name_label(state), theme::dim()),
            Span::styled(
                state.effective_name(),
                theme::body(theme::palette().border_active),
            ),
        ]),
        Line::from(vec![
            Span::styled("path: ", theme::dim()),
            Span::styled(format!("{}.md", state.effective_name()), theme::dim()),
        ]),
        Line::from(""),
        Line::from(Span::styled("Description", theme::muted())),
        Line::from(Span::styled(
            normalize_blank(&state.description),
            theme::body(theme::palette().text),
        )),
        Line::from(""),
        Line::from(Span::styled("Body preview", theme::muted())),
    ];
    if state.body.text.trim().is_empty() {
        lines.push(Line::from(Span::styled("(empty body)", theme::dim())));
    } else {
        for line in state.body.text.lines() {
            lines.push(Line::from(Span::styled(
                line.to_string(),
                theme::body(theme::palette().text),
            )));
        }
    }
    lines
}

pub(super) fn wizard_preview_lines(state: &MemoryAddWizardState) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled("Preview", theme::label(theme::palette().text))),
        Line::from(vec![
            Span::styled(name_label(state), theme::dim()),
            Span::styled(
                state.effective_name(),
                theme::body(theme::palette().border_active),
            ),
        ]),
        Line::from(vec![
            Span::styled("state: ", theme::dim()),
            Span::styled(
                if state.enabled { "enabled" } else { "disabled" }.to_string(),
                if state.enabled {
                    theme::body(theme::palette().success)
                } else {
                    theme::dim()
                },
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled("body", theme::muted())),
    ];
    if state.body.text.trim().is_empty() {
        lines.push(Line::from(Span::styled("(empty body)", theme::dim())));
    } else {
        for line in state.body.text.lines() {
            lines.push(Line::from(Span::styled(
                line.to_string(),
                theme::body(theme::palette().text),
            )));
        }
    }
    lines
}

fn entry_count_label(count: usize) -> String {
    format!("{count} {}", if count == 1 { "entry" } else { "entries" })
}

fn normalize_blank(text: &str) -> String {
    text.trim().to_string()
}
