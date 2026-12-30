use super::common::{ModalCaches, ModalLines, ModalScrollView};
use super::picker_common::*;
use super::*;
use crate::commands::CommandMenu;
use crate::tui::keymap::bindings::{KeyAction, KeyBindings};

/// One row of the `/help` board: the label column and its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelpRow {
    pub(crate) label: String,
    pub(super) description: String,
}

/// The project's custom commands and any command files that were skipped
/// (with the reason), followed by the built-ins. Custom rows lead because they
/// are the rows a user opening `/help` after adding a file is looking for, and a
/// clash with a built-in is visible right there without scrolling.
pub(super) fn command_help_rows(
    custom: &crate::resource::command::CommandRegistry,
) -> Vec<HelpRow> {
    let mut rows: Vec<HelpRow> = custom
        .iter()
        .map(|def| HelpRow {
            label: match &def.argument_hint {
                Some(hint) => format!("{} {hint}", def.slash_name()),
                None => def.slash_name(),
            },
            description: format!("{} (custom)", def.description),
        })
        .collect();
    rows.extend(custom.diagnostics().iter().map(|diagnostic| HelpRow {
        label: format!(
            "! {}",
            diagnostic
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        ),
        description: format!("skipped: {}", diagnostic.message),
    }));
    let second_names = |name: &'static str| {
        crate::commands::COMMANDS
            .iter()
            .filter(|other| other.menu == CommandMenu::SameAs(name))
            .map(|other| other.name)
            .collect::<Vec<_>>()
    };
    rows.extend(
        crate::commands::COMMANDS
            .iter()
            .filter(|command| !matches!(command.menu, CommandMenu::SameAs(_)))
            .map(|command| {
                let names = [command.aliases, &second_names(command.name)].concat();
                HelpRow {
                    label: command_help_label(command),
                    description: if names.is_empty() {
                        command.description.to_string()
                    } else {
                        format!("{} · {}", command.description, names.join(", "))
                    },
                }
            }),
    );
    rows
}

/// Keep the same matching rules as the command popover, including aliases.
pub(crate) fn filtered_help_rows(app: &AppState) -> Vec<HelpRow> {
    let mut rows = command_help_rows(&app.resources.custom_commands.snapshot());
    if let Some(hub) = &app.resources.mcp_hub {
        rows.extend(
            hub.prompt_candidates()
                .into_iter()
                .map(|(label, description)| HelpRow { label, description }),
        );
    }
    let query = app.modal_ui.help_filter.text.trim_start_matches('/');
    if query.is_empty() {
        return rows;
    }
    let prefix = format!("/{query}");
    let mut ranked = rows
        .into_iter()
        .filter_map(|row| {
            let name = row.label.split_whitespace().next()?;
            let rank = crate::tui::completion::command_match_rank(name, &row.description, &prefix)?;
            Some((rank, row))
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, row)| row).collect()
}

fn display_rows(app: &AppState) -> Vec<HelpRow> {
    filtered_help_rows(app)
        .into_iter()
        .enumerate()
        .map(|(idx, mut row)| {
            let selected = app.modal_ui.help_cursor.unwrap_or(0) == idx;
            row.label.insert_str(0, if selected { "> " } else { "  " });
            row
        })
        .collect()
}

/// Two command columns need room for a legible description beside each label;
/// below this width the board reads better as one wider column.
const TWO_COLUMN_MIN_WIDTH: u16 = 110;
/// Blank columns between the two halves of the command board.
const COLUMN_GUTTER: u16 = 3;

/// The board's title row, scrollable body and footer inside the modal frame.
fn command_help_regions(area: Rect) -> (Rect, Rect, Rect) {
    let inner = theme::frame("Commands", true).inner(area);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(inner);
    (chunks[0], chunks[1], chunks[2])
}

/// Each column's area and its fully laid-out lines. The columns scroll together
/// under one offset, so the taller column decides how far the board scrolls.
fn command_help_columns(rows: &[HelpRow], body: Rect) -> Vec<(Rect, Vec<Line<'static>>)> {
    if rows.len() < 2 || body.width < TWO_COLUMN_MIN_WIDTH {
        return vec![(body, command_help_lines(rows, body.width as usize))];
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        // The gutter keeps the left column's last word from running straight
        // into the right column's command name.
        .constraints([
            Constraint::Fill(1),
            Constraint::Length(COLUMN_GUTTER),
            Constraint::Fill(1),
        ])
        .split(body);
    let split = rows.len().div_ceil(2);
    [(columns[0], &rows[..split]), (columns[2], &rows[split..])]
        .into_iter()
        .map(|(area, commands)| (area, command_help_lines(commands, area.width as usize)))
        .collect()
}

/// How far the command board scrolls before its last row reaches the bottom.
pub(super) fn command_help_max_scroll(app: &AppState, area: Rect) -> u16 {
    let rows = display_rows(app);
    let (_, body, _) = command_help_regions(area);
    let tallest = command_help_columns(&rows, body)
        .iter()
        .map(|(_, lines)| lines.len())
        .max()
        .unwrap_or(0);
    u16::try_from(tallest.saturating_sub(usize::from(body.height))).unwrap_or(u16::MAX)
}

pub(super) fn render_saved_search(f: &mut Frame, area: Rect, query: &crate::tui::filter::Filter) {
    f.render_widget(
        theme::frame("Search saved messages", true).style(theme::panel()),
        area,
    );
    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    let field = crate::tui::widgets::text::filter_field(query.parts(), usize::from(inner.width));
    let lines = vec![
        Line::styled(field, theme::body(theme::palette().text)),
        Line::raw(""),
        footer_hint_line(hints::SAVED_SEARCH),
    ];
    f.render_widget(Paragraph::new(lines), inner);
}

pub(super) fn render_command_help(f: &mut Frame, area: Rect, app: &AppState) {
    let rows = display_rows(app);
    f.render_widget(theme::frame("Commands", true).style(theme::panel()), area);
    let (title, body, footer) = command_help_regions(area);
    let query = &app.modal_ui.help_filter;
    let count = if rows.len() == 1 {
        "1 result".to_owned()
    } else {
        format!("{} results", rows.len())
    };
    let label = if query.text.is_empty() {
        "Slash commands"
    } else {
        "Filter"
    };
    let mut heading = Line::from(Span::styled(label, theme::label(theme::palette().tool)));
    if !query.text.is_empty() {
        let room = usize::from(title.width)
            .saturating_sub(label.len() + count.len() + "   · ".chars().count());
        let field = crate::tui::widgets::text::filter_field(query.parts(), room);
        heading.push_span(Span::styled(
            format!("  {field}"),
            theme::body(theme::palette().text),
        ));
    }
    heading.push_span(Span::styled(format!(" · {count}"), theme::dim()));
    f.render_widget(Paragraph::new(heading), title);

    let columns = command_help_columns(&rows, body);
    let mut scroll = app.modal_ui.modal_scroll;
    if app.modal_ui.help_cursor.is_some() {
        for (_, lines) in &columns {
            if let Some(position) = lines.iter().position(|line| {
                line.spans
                    .first()
                    .is_some_and(|s| s.content.starts_with("> "))
            }) {
                scroll = u16::try_from(position.saturating_sub(usize::from(body.height / 2)))
                    .unwrap_or(u16::MAX);
                break;
            }
        }
    }
    for (column, lines) in columns {
        // The taller column sets the shared scroll range; a shorter one stops
        // at its own last row instead of scrolling it out of view.
        let own_max = u16::try_from(lines.len().saturating_sub(usize::from(column.height)))
            .unwrap_or(u16::MAX);
        f.render_widget(
            Paragraph::new(lines)
                .style(theme::panel())
                .scroll((scroll.min(own_max), 0)),
            column,
        );
    }

    let mut keys = footer_hint_line(COMMAND_HELP_HINTS);
    if keys.width() > usize::from(footer.width) {
        keys = footer_hint_line(&[("↑↓", "move"), ("Enter", "insert"), ("Esc", "close")]);
    }
    let mut tip = "Type to filter · Enter inserts into composer · /keys for shortcuts";
    if tip.chars().count() > usize::from(footer.width) {
        tip = "Type to filter · /keys shortcuts";
    }
    if !query.text.is_empty() {
        tip = "←→ edit · Ctrl+U clear";
    }
    f.render_widget(Paragraph::new(vec![keys, modal_subtitle(tip)]), footer);
}

pub(super) fn command_help_lines(commands: &[HelpRow], width: usize) -> Vec<Line<'static>> {
    if commands.is_empty() {
        return vec![modal_subtitle("No matches. Backspace to edit.")];
    }
    // Fit the label column to the longest command usage so hints are not cut
    // while the description column has room to spare; cap it so descriptions
    // keep at least ~45% of the pane.
    let longest = commands
        .iter()
        .map(|command| command.label.chars().count())
        .max()
        .unwrap_or(10);
    let label_cap = width.saturating_mul(55).saturating_div(100).max(10);
    let label_width = (longest + 1).clamp(10, label_cap.min(40));
    let gap_width = usize::from(width > label_width);
    let detail_width = width.saturating_sub(label_width + gap_width);
    let mut lines = Vec::with_capacity(commands.len() + 1);
    lines.push(Line::from(vec![
        Span::styled(pad_ascii("Command", label_width), theme::muted()),
        Span::raw(" ".repeat(gap_width)),
        // Header label (metadata): clipping it is intentional — the column's own
        // cells carry the detail.
        Span::styled(truncate_ascii("Action", detail_width), theme::muted()),
    ]));
    for command in commands {
        let label = Span::styled(
            pad_ascii(&command.label, label_width),
            theme::body(theme::palette().text),
        );
        // A zero-width detail column (very narrow pane) keeps the single-line row:
        // wrapping into zero columns would emit one grapheme per row and bleed into
        // the neighbouring command column.
        if detail_width == 0 {
            lines.push(Line::from(label));
            continue;
        }
        let mut wrapped = wrapped_cell(
            &command.description,
            detail_width,
            label_width + gap_width,
            theme::dim(),
        )
        .into_iter();
        let mut first = vec![label, Span::raw(" ".repeat(gap_width))];
        if let Some(row) = wrapped.next() {
            first.extend(row.spans);
        }
        lines.push(Line::from(first));
        lines.extend(wrapped);
    }
    lines
}

pub(super) fn command_help_label(command: &crate::commands::CommandMetadata) -> String {
    match command.usage_hint {
        Some(hint) => format!("{} {}", command.name, hint),
        None => command.name.to_string(),
    }
}

/// The key column of one row in the reference.
#[derive(Debug, Clone, Copy)]
enum Keys {
    /// Not in `[keys]`, or not a key at all.
    Fixed(&'static str),
    /// Every shortcut of one action.
    All(KeyAction),
    /// The main shortcuts of two actions that belong together.
    Pair(KeyAction, KeyAction),
}

impl Keys {
    fn label(self, bindings: &KeyBindings) -> String {
        match self {
            Self::Fixed(label) => label.to_owned(),
            Self::All(action) => bindings.labels(action),
            Self::Pair(first, second) => {
                format!("{} / {}", bindings.label(first), bindings.label(second))
            }
        }
    }
}

use KeyAction as A;
use Keys::{All, Fixed, Pair};

/// Keyboard reference, grouped and aligned as one key/action table.
const KEY_GROUPS: &[(&str, &[(Keys, &str)])] = &[
    (
        "Run",
        &[
            (Fixed("Enter"), "send; queue while a run is active"),
            (
                Fixed("! at the start"),
                "run the draft as a shell command; Esc stops it",
            ),
            (Fixed("Esc"), "return from sidebar or plan"),
            (
                Fixed("Esc in chat"),
                "steer queued messages, or show Ctrl+C on an empty draft",
            ),
            (All(A::SwitchAgent), "switch agent"),
            (Fixed("Tab"), "complete / cycle focus"),
        ],
    ),
    (
        "Editing",
        &[
            (All(A::Newline), "newline"),
            (Pair(A::PreviousPrompt, A::NextPrompt), "input history"),
            (All(A::PromptHistory), "search project prompts"),
            (
                All(A::PreviewPaste),
                "preview pasted text and attachment sizes",
            ),
            (All(A::Find), "find messages, edits and tool output"),
            (All(A::Work), "inspect session work and recorded changes"),
            (
                Fixed("F5 in Work or Find"),
                "refresh the list and keep the selection",
            ),
            (
                All(A::RestoreMessage),
                "restore the last undelivered follow-up",
            ),
            (
                All(A::NextStep),
                "draft the next task or preview it over existing input",
            ),
            (
                Pair(A::EditRejected, A::ChooseModel),
                "edit rejected prompt / choose model",
            ),
            (All(A::EditDraft), "edit the draft in $VISUAL or $EDITOR"),
            (Fixed("F6"), "use Coding model in Planning /model"),
            (Pair(A::CursorLeft, A::CursorRight), "move cursor"),
            (All(A::LineEnd), "end of line"),
            (All(A::DeleteChar), "delete character"),
            (All(A::SelectAll), "select all"),
            (All(A::Paste), "paste text or an image"),
            (Pair(A::Undo, A::Redo), "undo / redo"),
            (All(A::DeleteWord), "delete the word before the cursor"),
            (
                Pair(A::DeleteToStart, A::DeleteToEnd),
                "delete to the start / end of the line",
            ),
            (Fixed("Shift+←/→"), "extend selection"),
        ],
    ),
    (
        "Navigation",
        &[
            (Fixed("↑ / ↓"), "move or scroll where available"),
            (
                Fixed("Enter in sidebar"),
                "open a link or return to an offscreen task",
            ),
            (
                Fixed("PgUp / PgDn"),
                "page the chat, a long draft, or a view",
            ),
            (Fixed("Type anywhere"), "text goes to the composer"),
            (
                Fixed("Click outside"),
                "dismiss with that modal's Esc action",
            ),
            (Fixed("Click / Drag"), "select; double-click copies a word"),
        ],
    ),
    (
        "Commands",
        &[
            (Fixed("/help"), "command board"),
            (Fixed("/keys"), "this reference"),
            (Fixed("/model"), "model picker"),
            (Fixed("/mode"), "runtime posture (autonomy, sandbox)"),
            (Fixed("/copy"), "copy the selected row"),
            (Fixed("/save  /export"), "save or export the plan"),
            (Fixed("/start"), "implement the plan"),
            (Fixed("/batch"), "split a goal between agents"),
        ],
    ),
];

/// `KEY_GROUPS` with a "Global" group read straight from the keymap's chord
/// table, so every global shortcut `/keys` lists is one the keymap binds.
fn key_groups(bindings: &KeyBindings) -> Vec<(&'static str, Vec<(String, &'static str)>)> {
    let mut groups: Vec<_> = KEY_GROUPS
        .iter()
        .map(|(group, rows)| {
            let rows = rows
                .iter()
                .map(|(keys, help)| (keys.label(bindings), *help))
                .collect();
            (*group, rows)
        })
        .collect();
    let global = crate::tui::keymap::GLOBAL_CHORDS
        .iter()
        .map(|chord| {
            let keys = chord.action.map_or(Fixed(chord.label), All);
            (keys.label(bindings), chord.help)
        })
        .collect();
    groups.push(("Global", global));
    groups
}

/// The `/keys` reference as plain text, for `bonsai -p /keys`.
pub(crate) fn shortcuts_text(bindings: &KeyBindings) -> String {
    shortcut_lines(bindings)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn shortcut_lines(bindings: &KeyBindings) -> Vec<Line<'static>> {
    let groups = key_groups(bindings);
    let key_width = groups
        .iter()
        .flat_map(|(_, rows)| rows.iter())
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(10)
        + 2;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, (group, rows)) in groups.into_iter().enumerate() {
        if index > 0 {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(
            group,
            theme::label(theme::palette().tool),
        )));
        for (key, action) in rows {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {}", pad_ascii(&key, key_width)),
                    theme::body(theme::palette().text),
                ),
                Span::styled(action, theme::dim()),
            ]));
        }
    }

    lines
}

pub(super) fn shortcut_max_scroll(area: Rect, bindings: &KeyBindings) -> u16 {
    scrollable_modal_max_scroll(
        area,
        &[],
        &[footer_hint_line(HELP_KEYS_HINTS)],
        &shortcut_lines(bindings),
    )
}

pub(super) fn render_help(f: &mut Frame, area: Rect, app: &AppState) {
    let lines = shortcut_lines(&app.resources.keys);
    // Render through the shared scrollable-modal path so the shortcut text is
    // mouse-selectable like every other reading surface (and the scroll is
    // clamped to the content).
    render_scrollable_modal(
        f,
        area,
        "Shortcuts",
        ModalLines {
            header: &[],
            body: &lines,
            footer: &[footer_hint_line(HELP_KEYS_HINTS)],
        },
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
