use super::records::Row;
use super::{Document, Inspection, Kind, MatchCells, View, match_cells};
use crate::diff::DiffLineKind;
use crate::tui::{
    app::AppState,
    theme, view,
    widgets::{
        command, input, key_hints,
        text::{path_suffix, wrap_text},
    },
};
use ratatui::style::{Modifier, Style};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy)]
struct Geometry {
    body: Rect,
    side: Option<Rect>,
    draft: Option<Rect>,
    reason: Option<Rect>,
    split: bool,
}

fn geometry(state: &Inspection, area: Rect, app: &AppState) -> Geometry {
    let patch = state.patch();
    let has_note = patch && state.current().is_some_and(|doc| doc.note.is_some());
    let preview = patch && area.height >= 20 && !app.input().is_empty();
    let side = area.width >= 104
        && !app.modes.screen_reader_mode
        && state.current().is_some()
        && match state.page.view {
            View::Read(id) => {
                (patch && state.split)
                    || has_note
                    || state.data.workspace == Some(id)
                    || state.data.check_outputs.contains_key(&id)
            }
            View::Why(_) | View::Ask(_) => false,
            _ => true,
        };
    let split = patch && side && state.split;
    let width = if split {
        area.width / 2
    } else if side && state.page.view == View::Work {
        area.width - (area.width.saturating_mul(2) / 5).clamp(40, 76)
    } else if side {
        area.width - 40
    } else {
        area.width
    };
    let reason = has_note && (80..104).contains(&area.width) && area.height >= 18;
    let body = Rect::new(
        area.x,
        area.y + 1,
        width,
        area.height
            .saturating_sub(if preview { 6 } else { 3 })
            .saturating_sub(u16::from(reason)),
    );
    Geometry {
        body,
        side: side.then(|| Rect::new(body.right(), body.y, area.width - width, body.height)),
        reason: reason.then(|| Rect::new(area.x, body.bottom(), area.width, 1)),
        draft: preview.then(|| Rect::new(area.x, body.bottom() + u16::from(reason), area.width, 3)),
        split,
    }
}

fn viewport(state: &Inspection, body: Rect, split: bool) -> std::ops::Range<usize> {
    let capacity = body.height.saturating_sub(4) as usize;
    let (cursor, len) = if split && let Some(doc) = state.current() {
        (doc.pair_for_line[state.page.cursor], doc.pairs.len())
    } else {
        (state.page.cursor, state.len())
    };
    let start = cursor
        .saturating_sub(capacity / 2)
        .min(len.saturating_sub(capacity));
    start..len.min(start + capacity)
}

pub(super) fn hit(
    state: &Inspection,
    area: Rect,
    app: &AppState,
    x: u16,
    y: u16,
) -> Option<(usize, bool)> {
    let geo = geometry(state, area, app);
    let b = geo.body;
    if y < b.y + 3
        || y >= b.bottom().saturating_sub(1)
        || !(b.contains((x, y).into())
            || geo.split && geo.side.is_some_and(|s| s.contains((x, y).into())))
    {
        return None;
    }
    let index = viewport(state, b, geo.split).nth((y - b.y - 3) as usize)?;
    if geo.split {
        let after = x >= b.right();
        return Some((state.current()?.pairs[index][usize::from(after)]?, after));
    }
    Some((index, false))
}

pub(super) use crate::tui::widgets::text::{excerpt, glyph_width};

fn marker(active: bool) -> Span<'static> {
    Span::styled(
        if active { "> " } else { "  " },
        theme::label(theme::palette().todo),
    )
}

/// Split an already expanded, clipped line at cell boundaries. Underlining
/// preserves the diff background and remains visible without color.
fn marked(text: String, style: Style, skip: usize, cells: MatchCells) -> Vec<Span<'static>> {
    let mut col = skip;
    let mut first = None;
    let mut end = 0;
    for (i, glyph) in text.grapheme_indices(true) {
        if col >= cells.end {
            break;
        }
        col += glyph.width();
        if col > cells.start {
            first.get_or_insert(i);
            end = i + glyph.len();
        }
    }
    let Some(start) = first else {
        return vec![Span::styled(text, style)];
    };
    let emphasis = style
        .fg(theme::palette().todo)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    vec![
        Span::styled(text[..start].to_owned(), style),
        Span::styled(text[start..end].to_owned(), emphasis),
        Span::styled(text[end..].to_owned(), style),
    ]
}

// Keep the prefix when the match already fits. Otherwise spend the
// available cells on the match before adding leading context.
fn match_offset(cells: MatchCells, room: usize) -> usize {
    if cells.end < room {
        return 0;
    }
    let spare = room.saturating_sub(cells.end - cells.start + 2);
    cells.start.saturating_sub(spare.min(room / 3).min(12))
}

pub(super) fn reader_column(state: &Inspection, width: usize, line: usize) -> usize {
    let Some(cells) = state.page.auto_pan else {
        return state.page.column;
    };
    // Only the matching line needs automatic panning. A diff shares its
    // horizontal position across both halves, so follow its selected row.
    let patch = state.patch();
    let focus = if patch { state.page.cursor } else { line };
    if let Some(list) = state.search_parent()
        && list.matches[list.cursor].line != focus
    {
        return 0;
    }
    let gutter = if patch {
        14
    } else if state
        .current()
        .is_some_and(|doc| doc.kind.file_label().is_some())
    {
        4
    } else {
        9
    };
    match_offset(cells, width.saturating_sub(gutter))
}

fn snippet(text: &str, cells: MatchCells, room: usize, style: Style) -> Vec<Span<'static>> {
    let skip = match_offset(cells, room);
    let mut spans = Vec::new();
    if skip > 0 && room > 0 {
        spans.push(Span::styled("…", style));
    }
    let visible = excerpt(text, skip, room.saturating_sub(spans.len()));
    spans.extend(marked(visible, style, skip, cells));
    spans
}

/// Highlight the folded label when possible. A search for a folder hidden
/// by the fold still needs a snippet from the full recorded path.
fn title_spans(
    title: &str,
    name: String,
    needle: &str,
    width: usize,
    style: Style,
) -> Vec<Span<'static>> {
    if let Some(visible) = match_cells(&name, needle) {
        marked(name, style, 0, visible)
    } else if let Some(cells) = match_cells(title, needle) {
        snippet(title, cells, width, style)
    } else {
        vec![Span::styled(name, style)]
    }
}

/// Tool output rows are not source coordinates. Keep the requested scope
/// and reserve the end of the row for any failure, including in monochrome.
fn file_summary(doc: &Document, width: usize, needle: &str) -> String {
    let outcome = if doc.kind.failed() {
        doc.summary.as_str()
    } else {
        ""
    };
    let room = (width / 3).min(width.saturating_sub(22 + outcome.width() + 2));
    let request = doc.compact.as_deref().unwrap_or_default();
    let skip = match_cells(request, needle).map_or(0, |cells| match_offset(cells, room));
    let scope = if skip > 0 && room > 0 {
        format!("…{}", excerpt(request, skip, room - 1))
    } else {
        excerpt(request, 0, room)
    };
    if scope.is_empty() {
        outcome.to_owned()
    } else if outcome.is_empty() {
        scope
    } else {
        format!("{scope}  {outcome}")
    }
}

fn list_row(
    state: &Inspection,
    index: usize,
    width: usize,
    drafts: Option<&super::ReviewDrafts>,
) -> Line<'static> {
    let Some(hit) = state.target(index) else {
        return Line::default();
    };
    let doc = &state.data.docs[hit.doc];
    let p = theme::palette();
    let shell = if state.page.view == View::Work && matches!(doc.kind, Kind::Result | Kind::Failure)
    {
        doc.title.strip_prefix("$ ")
    } else {
        None
    };
    let (label, color) = match doc.kind {
        Kind::Task => ("Task", p.todo),
        Kind::Job => ("Job", p.tool),
        Kind::Agent => ("Agent", p.tool),
        Kind::Queue => ("Queued", p.user),
        Kind::Check => ("Check", p.todo),
        Kind::Workspace => ("Git", p.path),
        Kind::Patch
            if state.page.view == View::Files
                && drafts.and_then(|d| d.lines(&state.data, hit.doc)).is_some() =>
        {
            ("Draft", p.todo)
        }
        Kind::Patch => ("Edit", p.path),
        Kind::Read { failed, tool } => (tool.label(), if failed { p.error } else { p.path }),
        Kind::FailedEdit => ("Edit", p.error),
        Kind::FailedWrite => ("Write", p.error),
        Kind::Report => ("Report", p.assistant),
        Kind::Failure => (shell.map_or("Tool", command::action), p.error),
        Kind::Result => (shell.map_or("Tool", command::action), p.tool),
        Kind::Message => ("Chat", p.user),
    };
    let find = state.page.view == View::Find;
    let needle = if state.page.filtering() && hit.content.is_none() {
        state.page.filter.text.to_lowercase()
    } else {
        String::new()
    };
    let summary = if doc.kind.file_label().is_some() {
        file_summary(doc, width, &needle)
    } else if find && doc.kind.failed() && hit.content.is_none() {
        doc.summary.clone()
    } else if find {
        format!("L{}", hit.line + 1)
    } else if state.page.view == View::Work && doc.kind == Kind::Check {
        format!("Recorded · {}", doc.summary)
    } else if state.page.view == View::Work {
        state
            .data
            .totals
            .get(&hit.doc)
            .unwrap_or(&doc.summary)
            .clone()
    } else if doc.summary.width() + doc.title.width() + 10 > width {
        doc.compact.as_ref().unwrap_or(&doc.summary).clone()
    } else {
        doc.summary.clone()
    };
    let summary = if width < 50 && doc.kind == Kind::Check && !find {
        excerpt(&doc.summary, 0, width.saturating_sub(22))
    } else {
        excerpt(&summary, 0, width.saturating_sub(22))
    };
    let budget = width.saturating_sub(10 + summary.width());
    let style = theme::body(if doc.kind == Kind::Patch {
        p.path
    } else {
        p.text
    });
    let mut spans = vec![
        marker(index == state.page.cursor),
        Span::styled(format!("{label:<7}"), theme::label(color)),
    ];
    if let Some(cells) = hit.content {
        // Several reads can return the very same line. Reserve room for
        // the source while keeping the matching part of the output visible.
        let room = if doc.kind.file_label().is_some() && budget >= 26 {
            let needed = (cells.end - cells.start + 2).max(10);
            let reserved = (budget / 2 + 3).min(doc.title.width());
            budget.saturating_sub(reserved + 3).max(needed).min(budget)
        } else {
            budget
        };
        spans.extend(snippet(&doc.rows[hit.line].text, cells, room, style));
        let mut used = spans[2..].iter().map(Span::width).sum::<usize>();
        if room < budget && used < room {
            spans.push(Span::raw(" ".repeat(room - used)));
            used = room;
        }
        if budget > used + 5 {
            let room = budget - used - 3;
            let name = if doc.kind.has_path() {
                state.data.labels.label(&doc.title, room)
            } else {
                excerpt(&doc.title, 0, room)
            };
            spans.push(Span::styled(format!(" · {name}"), theme::muted()));
        }
    } else {
        let name = if doc.kind.file_label().is_some() {
            state.data.labels.heading(&doc.title, budget)
        } else if doc.kind.has_path() {
            state.data.labels.label(&doc.title, budget)
        } else {
            excerpt(shell.unwrap_or(&doc.title), 0, budget)
        };
        spans.extend(title_spans(&doc.title, name, &needle, budget, style));
    }
    let used = spans.iter().map(Span::width).sum::<usize>();
    spans.push(Span::raw(
        " ".repeat(width.saturating_sub(used + summary.width())),
    ));
    if find
        && (doc.kind.file_label().is_some() || doc.kind.failed())
        && let Some(cells) = match_cells(&summary, &needle)
    {
        spans.extend(marked(summary, theme::body(color), 0, cells));
    } else {
        spans.push(Span::styled(summary, theme::body(color)));
    }
    Line::from(spans)
}

fn code_row(
    row: &Row,
    index: Option<usize>,
    active: bool,
    width: usize,
    skip: usize,
    side: Option<bool>,
    cells: Option<MatchCells>,
) -> Line<'static> {
    use DiffLineKind::{Added, Context, Removed};
    let p = theme::palette();
    let (sign, style) = match row.kind {
        Some(Added) => ("+", theme::block(p.added, p.added_bg)),
        Some(Removed) => ("-", theme::block(p.removed, p.removed_bg)),
        Some(Context) => (" ", theme::body(p.text)),
        None if row.text.starts_with("@@") => (" ", theme::label(p.path)),
        None => (" ", theme::body(p.text)),
    };
    let mut spans = vec![marker(active)];
    if row.kind.is_some() {
        let number = |n: Option<u32>| n.map_or_else(|| "·".to_owned(), |v| v.to_string());
        if side != Some(true) {
            spans.push(Span::styled(
                format!("{:>4} ", number(row.old)),
                theme::muted(),
            ));
        }
        if side != Some(false) {
            spans.push(Span::styled(
                format!("{:>4} ", number(row.new)),
                theme::muted(),
            ));
        }
    } else if let Some(index) = index
        && !row.text.starts_with("@@")
    {
        spans.push(Span::styled(format!("{:>4} ", index + 1), theme::muted()));
    }
    let used = spans.iter().map(Span::width).sum::<usize>();
    let text = excerpt(&row.text, skip, width.saturating_sub(used + 2));
    let lead = if skip > 0 && !row.text.is_empty() {
        "…"
    } else {
        " "
    };
    if let Some(cells) = cells {
        spans.push(Span::styled(format!("{sign}{lead}"), style));
        spans.extend(marked(text, style, skip, cells));
    } else {
        spans.push(Span::styled(format!("{sign}{lead}{text}"), style));
    }
    Line::from(spans)
}

pub(super) fn explanation(state: &Inspection) -> Vec<Line<'static>> {
    let Some(doc) = state.current() else {
        return Vec::new();
    };
    let p = theme::palette();
    let mut lines = vec![Line::styled(
        if doc.note.is_some() {
            "Saved with this edit"
        } else {
            "No saved explanation"
        },
        theme::label(if doc.note.is_some() {
            p.success
        } else {
            p.todo
        }),
    )];
    let note = doc.note.as_deref().unwrap_or(
        "This edit has no recorded reason. Inspect the patch and the request separately.",
    );
    lines.extend(wrap_text(note, 32).into_iter().map(Line::from));
    if doc.note.is_some() {
        lines.push(Line::styled("Scope · whole operation", theme::muted()));
    }
    if let Some(request) = doc.request {
        lines.push(Line::default());
        lines.push(Line::styled("Earlier request", theme::label(p.user)));
        let source = &state.data.docs[request];
        lines.extend(
            wrap_text(&excerpt(&source.rows[0].text, 0, 96), 32)
                .into_iter()
                .map(Line::from),
        );
        lines.push(Line::styled("s  Read request", theme::body(p.path)));
    }
    lines.push(Line::default());
    lines.push(Line::styled("Evidence", theme::label(p.assistant)));
    lines.push(Line::from("Recorded patch only."));
    lines.push(Line::from("Current files unverified."));
    lines
}

fn title(state: &Inspection, width: usize) -> String {
    match state.page.view {
        View::Work => "Work · This session".to_owned(),
        View::Find => "Find · This session".to_owned(),
        View::Files => "Code first · Recorded edits".to_owned(),
        View::Ask(_) if let Some(intent) = state.page.intent => match intent {
            super::ReviewIntent::Ask => "Ask Bonsai · Nothing sent".to_owned(),
            super::ReviewIntent::Fix => "Request a fix · Nothing sent".to_owned(),
        },
        View::Ask(_) => "Question preview · Nothing sent".to_owned(),
        View::Why(_) => "Code first · Why this change?".to_owned(),
        View::Read(i) => {
            let doc = &state.data.docs[i];
            match doc.kind {
                Kind::Patch => format!(
                    "Code first · {}",
                    state
                        .data
                        .labels
                        .label(&doc.title, width.saturating_sub(13))
                ),
                kind if let Some(label) = kind.file_label() => {
                    let room = width.saturating_sub(label.len() + 3);
                    format!("{label} · {}", state.data.labels.label(&doc.title, room))
                }
                Kind::Workspace => format!("Git · {}", doc.title),
                Kind::Task => "Task".to_string(),
                Kind::Check => format!("Check · {}", doc.title),
                Kind::Job => format!("Job snapshot · {}", doc.title),
                Kind::Agent => format!("Agent snapshot · {}", doc.title),
                Kind::Queue => format!("Queue snapshot · {}", doc.title),
                _ => format!("Source · {}", doc.title),
            }
        }
    }
}

fn metadata(state: &Inspection, width: usize, split: bool) -> String {
    let page = &state.page;
    let len = state.len();
    let pos = if len == 0 { 0 } else { page.cursor + 1 };
    match page.view {
        View::Work => {
            let mut labels = Vec::new();
            for (i, (section, start)) in state.data.sections.iter().enumerate() {
                let end = state
                    .data
                    .sections
                    .get(i + 1)
                    .map_or(len, |(_, start)| *start);
                let label = format!("{} {}", section.label(), end - start);
                if (*start..end).contains(&page.cursor) {
                    labels.push(format!("[{label}]"));
                } else {
                    labels.push(label);
                }
            }
            let all = labels.join("  ");
            if all.width() <= width {
                all
            } else {
                let section = state.current().map_or("", |doc| doc.kind.section().label());
                format!("{section}   {pos}/{len}   Tab sections")
            }
        }
        View::Files | View::Find => {
            let n = format!("{pos}/{len}{}", if page.more { "+" } else { "" });
            let prefix = format!("{n}   Filter  ");
            let field = crate::tui::widgets::text::filter_field(
                page.filter.parts(),
                width.saturating_sub(prefix.width()),
            );
            format!("{prefix}{field}")
        }
        View::Read(id) => {
            let doc = &state.data.docs[id];
            if state.pending.is_some_and(|(_, target)| target == id) && doc.kind == Kind::Check {
                return "Comparing recorded inputs…".into();
            }
            if doc.kind == Kind::Check {
                return format!("Recorded {}   Line {pos}/{len}", doc.summary);
            }
            if doc.kind.file_label().is_some() {
                let scope = doc.compact.as_deref().unwrap_or_default();
                return format!("{}   Output {pos}/{len}   {scope}", doc.summary);
            }
            if doc.kind == Kind::Patch {
                let hunk = doc.hunks.partition_point(|start| *start <= page.cursor);
                let location = if doc.hunks.is_empty() {
                    "No text hunk".to_string()
                } else {
                    format!("Hunk {hunk}/{}", doc.hunks.len())
                };
                let (unit, pos, len) = if split {
                    ("Row", doc.pair_for_line[page.cursor] + 1, doc.pairs.len())
                } else {
                    ("Line", pos, len)
                };
                let meta = format!("{location}   {}   {unit} {pos}/{len}", doc.summary);
                if meta.width() <= width {
                    meta
                } else {
                    let stats = doc.compact.as_ref().unwrap_or(&doc.summary);
                    format!("{location}  {pos}/{len}  {stats}")
                }
            } else {
                format!("Line {pos}/{len}   {}", doc.summary)
            }
        }
        View::Ask(_) if let Some(intent) = page.intent => {
            let prefix = match intent {
                super::ReviewIntent::Ask => "Ask  ",
                super::ReviewIntent::Fix => "Fix  ",
            };
            let field = crate::tui::widgets::text::filter_field(
                page.filter.parts(),
                width.saturating_sub(prefix.len()),
            );
            format!("{prefix}{field}")
        }
        View::Ask(_) => "A new turn may cost money.".into(),
        View::Why(id) => state.data.docs[id].title.clone(),
    }
}

fn selected_side(state: &Inspection, doc: &Document, after: bool) -> bool {
    let cursor = state.page.cursor;
    let pair = doc.pairs[doc.pair_for_line[cursor]];
    pair[usize::from(after)] == Some(cursor) && (pair[0] != pair[1] || after == state.page.after)
}

fn source_line(
    state: &Inspection,
    comments: Option<&super::LineComments>,
    doc: &Document,
    i: usize,
    width: usize,
    side: Option<bool>,
) -> Line<'static> {
    let (line, active) = if let Some(after) = side {
        let pair = doc.pairs[i];
        let Some(line) = pair[usize::from(after)] else {
            return Line::default();
        };
        (
            line,
            state.page.cursor == line && selected_side(state, doc, after),
        )
    } else {
        (i, state.page.cursor == i)
    };
    let mut rendered = code_row(
        &doc.rows[line],
        doc.kind.file_label().is_none().then_some(line),
        active,
        width,
        reader_column(state, width, line),
        side,
        state.search_parent().and_then(|list| {
            let hit = list.matches[list.cursor];
            hit.content.filter(|_| hit.line == line)
        }),
    );
    if comments.is_some_and(|lines| lines.contains_key(&line)) {
        rendered.spans[0] = Span::styled(
            if active { ">*" } else { " *" },
            theme::label(theme::palette().todo),
        );
    }
    if doc.kind == Kind::Check
        && line == super::checks::CURRENT_INPUTS
        && let Some(message) = rendered.spans.last_mut()
    {
        let p = theme::palette();
        message.style = theme::label(if doc.rows[line].text.starts_with("Inputs matched at ") {
            p.success
        } else {
            p.todo
        });
    }
    rendered
}

fn main_panel(
    f: &mut Frame,
    state: &Inspection,
    area: Rect,
    side: Option<bool>,
    updated: bool,
    drafts: Option<&super::ReviewDrafts>,
) {
    let comments = state.patch_edit().and_then(|edit| drafts?.0.get(edit));
    let room = area.width.saturating_sub(4) as usize;
    let name = match side {
        Some(false) => format!("Before · {}", title(state, room.saturating_sub(9))),
        Some(true) => "After".to_owned(),
        None => title(state, room),
    };
    let frame = theme::frame(name, true);
    let inner = frame.inner(area);
    f.render_widget(frame, area);
    let width = inner.width as usize;
    let visible = viewport(state, area, side.is_some());
    let meta = metadata(state, width, side.is_some());
    let saved = comments.and_then(|lines| lines.get(&state.page.cursor));
    let notice = if !updated
        && let Some((intent, field)) = saved
        && side.is_none_or(|after| {
            state
                .current()
                .is_some_and(|doc| selected_side(state, doc, after))
        }) {
        let label = match intent {
            super::ReviewIntent::Ask => "Enter resume Ask",
            super::ReviewIntent::Fix => "Enter resume Fix",
        };
        Line::from(vec![
            Span::styled(format!("{label}  "), theme::label(theme::palette().todo)),
            Span::styled(
                excerpt(&field.text, 0, width.saturating_sub(label.width() + 2)),
                theme::muted(),
            ),
        ])
    } else if side == Some(true) {
        Line::default()
    } else if let Some(list) = state.search_parent() {
        let label = if list.matches[list.cursor].content.is_some() {
            "Hit"
        } else {
            "Title"
        };
        let suffix = if updated { " · updated" } else { "" };
        Line::styled(
            format!(
                "{label} {}/{}{}  n next  N prev{suffix}",
                list.cursor + 1,
                list.matches.len(),
                if list.more { "+" } else { "" }
            ),
            theme::label(theme::palette().todo),
        )
    } else if updated {
        let message = if state.refreshable() {
            "Session updated · F5 refresh"
        } else if state
            .parents
            .iter()
            .any(|page| matches!(page.view, View::Work | View::Find))
        {
            "Session updated · Esc back to list"
        } else {
            "Session updated · Reopen to refresh"
        };
        Line::styled(message, theme::label(theme::palette().todo))
    } else if state.patch()
        && saved.is_none()
        && drafts.is_some_and(|d| state.data.edits.values().any(|edit| d.0.contains_key(edit)))
    {
        Line::styled(
            "d next draft  D previous",
            theme::label(theme::palette().todo),
        )
    } else if let Some(id) = state.patch_edit()
        && state.current().is_some_and(|doc| doc.alternate.is_some())
    {
        Line::styled(
            if id.overall {
                "e individual edits"
            } else {
                "e overall change"
            },
            theme::muted(),
        )
    } else {
        Line::default()
    };
    let notice = if !updated && let Some(intent) = state.page.intent {
        let prompt = match intent {
            super::ReviewIntent::Ask => "Type a question about this change",
            super::ReviewIntent::Fix => "Describe the fix you want",
        };
        Line::styled(
            if state.page.filter.text.is_empty() {
                prompt
            } else {
                "Esc keeps draft · Ctrl+U clears"
            },
            theme::muted(),
        )
    } else {
        notice
    };
    let palette = theme::palette();
    let accent = if matches!(state.page.view, View::Read(_))
        && state.current().is_some_and(|doc| doc.kind.failed())
    {
        palette.error
    } else {
        palette.path
    };
    let mut lines = vec![
        Line::styled(excerpt(&meta, 0, width), theme::label(accent)),
        notice,
    ];
    if state.len() == 0 {
        let hint = match state.page.view {
            View::Work => {
                "No work recorded yet. /subagents shows runs, /tasks shows commands, /peers lists sessions and /agents lists definitions."
            }
            View::Find if state.page.filter.text.is_empty() => {
                "Type to search messages, patches and tool output."
            }
            View::Files if state.data.files.is_empty() => "No recorded edits in this session.",
            _ if state.page.column > 0 => "Use Left to return to the start.",
            _ => "No matches. Ctrl+U to clear.",
        };
        lines.extend(wrap_text(hint, width).into_iter().map(Line::from));
    } else if matches!(state.page.view, View::Why(_)) {
        lines.extend(explanation(state).into_iter().skip(visible.start));
    } else {
        for i in visible {
            lines.push(match state.page.view {
                View::Ask(_) if state.page.intent.is_some() => {
                    let text = state.page.question.lines().nth(i).unwrap_or_default();
                    let p = theme::palette();
                    let style = if text.starts_with("> ") {
                        theme::label(p.todo)
                    } else if i == 0 {
                        theme::label(p.path)
                    } else if text.starts_with("  + ") {
                        theme::body(p.added)
                    } else if text.starts_with("  - ") {
                        theme::body(p.removed)
                    } else {
                        theme::body(p.text)
                    };
                    Line::styled(excerpt(text, 0, width), style)
                }
                View::Ask(_) => Line::from(vec![
                    marker(i == state.page.cursor),
                    Span::raw(excerpt(
                        state.page.question.lines().nth(i).unwrap_or_default(),
                        state.page.column,
                        width.saturating_sub(2),
                    )),
                ]),
                View::Read(id) => {
                    source_line(state, comments, &state.data.docs[id], i, width, side)
                }
                _ => list_row(state, i, width, drafts),
            });
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn details(f: &mut Frame, state: &Inspection, area: Rect) {
    let Some(doc) = state.current() else { return };
    let p = theme::palette();
    let (label, mut lines) = if doc.kind == Kind::Workspace {
        (
            "Git snapshot",
            vec![
                Line::styled("Index and worktree", theme::label(p.path)),
                Line::from("Two columns show Git status."),
                Line::from("First  · staged in the index"),
                Line::from("Second · unstaged on disk"),
                Line::default(),
                Line::from("Git does not identify the author."),
                Line::from("Esc returns to recorded work."),
            ],
        )
    } else if state.page.view == View::Work && matches!(doc.kind, Kind::Agent | Kind::Job) {
        let (heading, live) = if doc.kind == Kind::Agent {
            ("Agent snapshot", "/subagents for live activity.")
        } else {
            ("Job snapshot", "/tasks for live output.")
        };
        (
            heading,
            vec![
                Line::styled(doc.title.clone(), theme::label(p.tool)),
                Line::from(doc.summary.clone()),
                Line::default(),
                Line::from("Enter to inspect this run."),
                Line::from(live),
            ],
        )
    } else if state.page.view == View::Work && doc.kind == Kind::Task {
        let color = match doc.summary.as_str() {
            "active" => p.todo,
            "done" => p.success,
            _ => p.muted,
        };
        let mut lines = vec![
            Line::styled(
                format!("Task {} · {}", state.page.cursor + 1, doc.summary),
                theme::label(color),
            ),
            Line::default(),
        ];
        lines.extend(doc.rows.iter().map(|row| Line::from(row.text.clone())));
        ("Selected task", lines)
    } else if state.page.view == View::Work
        && matches!(doc.kind, Kind::Result | Kind::Failure)
        && let Some(cmd) = doc.title.strip_prefix("$ ")
        && let Some(hit) = state.target(state.page.cursor)
    {
        let width = area.width.saturating_sub(4) as usize;
        let info = state.data.totals.get(&hit.doc).unwrap_or(&doc.summary);
        let mut lines = vec![
            Line::styled(
                info.clone(),
                theme::label(if doc.kind == Kind::Failure {
                    p.error
                } else {
                    p.tool
                }),
            ),
            Line::styled(excerpt(&doc.title, 0, width * 3), theme::body(p.todo)),
            Line::default(),
        ];
        let retained = doc
            .rows
            .iter()
            .take(usize::from(area.height) + 8)
            .map(|r| r.text.as_str())
            .filter(|s| !s.starts_with("[authorization]"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = command::output(&retained, doc.kind == Kind::Failure);
        if body.is_empty() {
            lines.push(Line::styled("No output retained.", theme::muted()));
        } else {
            lines.extend(command::results(cmd, body, area.height as usize));
        }
        ("Selected call", lines)
    } else if state.patch() {
        ("Why this change?", explanation(state))
    } else {
        let (label, doc, at) = if let View::Read(id) = state.page.view
            && let Some(&output) = state.data.check_outputs.get(&id)
        {
            ("Recorded output", &state.data.docs[output], 0)
        } else {
            let at = state.target(state.page.cursor).map_or(0, |h| h.line);
            ("Selected source", doc, at)
        };
        // Keep the selected match in the preview even when preceding lines wrap.
        let find = state.page.view == View::Find;
        let width = area.width.saturating_sub(4) as usize;
        let mut lines = if find || doc.kind.file_label().is_some() {
            let style = theme::label(p.path);
            let name = if doc.kind.file_label().is_some() {
                state.data.labels.heading(&doc.title, width)
            } else if doc.kind.has_path() {
                state.data.labels.label(&doc.title, width)
            } else {
                path_suffix(&doc.title, width)
            };
            let title = if find {
                Line::from(title_spans(
                    &doc.title,
                    name,
                    &state.page.filter.text.to_lowercase(),
                    width,
                    style,
                ))
            } else {
                Line::styled(name, style)
            };
            let summary = if doc.kind.failed() {
                theme::label(p.error)
            } else {
                theme::muted()
            };
            vec![
                title,
                Line::styled(excerpt(&doc.summary, 0, width), summary),
                Line::default(),
            ]
        } else {
            vec![
                Line::styled(doc.title.clone(), theme::label(p.path)),
                Line::styled(doc.summary.clone(), theme::muted()),
                Line::default(),
            ]
        };
        let row_width = if find { width.saturating_sub(2) } else { 128 };
        let before = if find {
            area.height.saturating_sub(6).min(2) as usize
        } else {
            2
        };
        for (i, row) in doc
            .rows
            .iter()
            .enumerate()
            .skip(at.saturating_sub(before))
            .take(area.height as usize)
        {
            let style = match row.kind {
                Some(DiffLineKind::Added) => theme::body(p.added),
                Some(DiffLineKind::Removed) => theme::body(p.removed),
                _ if i == at => theme::label(p.text),
                _ => theme::muted(),
            };
            let sign = match row.kind {
                Some(DiffLineKind::Added) => "+ ",
                Some(DiffLineKind::Removed) => "- ",
                _ => "  ",
            };
            if find
                && i == at
                && let Some(cells) = state.target(state.page.cursor).and_then(|hit| hit.content)
            {
                let mut spans = vec![Span::styled(sign, style)];
                spans.extend(snippet(&row.text, cells, row_width, style));
                lines.push(Line::from(spans));
            } else {
                lines.push(Line::styled(
                    format!("{sign}{}", excerpt(&row.text, 0, row_width)),
                    style,
                ));
            }
        }
        (label, lines)
    };
    let frame = theme::frame(label, false);
    let inner = frame.inner(area);
    f.render_widget(frame, area);
    if state.patch() && lines.len() > inner.height as usize {
        lines.truncate(inner.height.saturating_sub(1) as usize);
        lines.push(Line::styled("w  Read full note", theme::body(p.path)));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

pub(super) fn task_hint(state: &Inspection, app: &AppState) -> Option<&'static str> {
    state.open_task(app)?;
    Some(if app.input().is_empty() && app.composer.chips.is_empty() {
        "F8 draft"
    } else {
        "F8 preview"
    })
}

fn hints(state: &Inspection, width: u16, app: &AppState) -> String {
    // Match the fixed hit targets for task drafts and patch comments in mouse().
    let task = task_hint(state, app);
    let mut prefix = match task {
        Some(label) => format!(" {label}  "),
        None if state.patch() && state.can_comment() && state.page.intent.is_none() => {
            " a Ask  r Fix  ".into()
        }
        None => " ".into(),
    };
    let room = usize::from(width).saturating_sub(prefix.len());
    let pairs: &[(&str, &str)] = if state.page.intent.is_some() {
        if !super::can_insert(app) {
            &[("Ctrl+Y", "copy"), ("Draft", "protected"), ("Esc", "back")]
        } else if width < 68 {
            &[("Enter", "draft"), ("Tab", "Ask/Fix"), ("Esc", "back")]
        } else {
            &[
                ("Enter", "draft in chat"),
                ("Tab", "switch Ask/Fix"),
                ("Ctrl+Y", "copy"),
                ("Esc", "back"),
            ]
        }
    } else {
        match state.page.view {
            View::Find => &[
                ("Enter", "open"),
                ("Up/Down", "move"),
                ("Left/Right", "edit"),
                ("Ctrl+U", "clear"),
                ("F5", "refresh"),
                ("Esc", "back"),
            ],
            View::Files => &[
                ("Enter", "open"),
                ("Up/Down", "move"),
                ("Left/Right", "edit"),
                ("Ctrl+U", "clear"),
                ("Esc", "back"),
            ],
            View::Work => &[
                ("Enter", "open"),
                ("Tab", "section"),
                ("f", "files"),
                ("g", "Git"),
                ("F5", "refresh"),
                ("Esc", "chat"),
            ],
            View::Ask(_) if super::can_insert(app) => &[
                ("i", "insert draft"),
                ("c", "copy"),
                ("Left/Right", "pan"),
                ("Esc", "back"),
            ],
            View::Ask(_) if width >= 56 => &[
                ("c", "copy"),
                ("Left/Right", "pan"),
                ("Draft", "protected"),
                ("Esc", "back"),
            ],
            View::Ask(_) => &[("c", "copy"), ("Draft", "protected"), ("Esc", "back")],
            View::Why(_) if state.current().is_some_and(|doc| doc.hunks.is_empty()) => {
                &[("Up/Down", "scroll"), ("Esc", "patch")]
            }
            View::Why(_) => &[
                ("q", "question"),
                ("s", "request"),
                ("Up/Down", "scroll"),
                ("Esc", "patch"),
            ],
            View::Read(_) if task.is_some() => {
                &[("c", "copy"), ("Left/Right", "pan"), ("Esc", "back")]
            }
            View::Read(doc) if state.data.docs[doc].kind == Kind::Job => {
                &[("Home", "details"), ("End", "latest"), ("Esc", "back")]
            }
            View::Read(doc) if state.data.workspace == Some(doc) => &[
                ("g", "refresh"),
                ("Up/Down", "move"),
                ("Left/Right", "pan"),
                ("Esc", "work"),
            ],
            View::Read(doc) if state.data.comparisons.contains_key(&doc) => {
                if state.data.check_outputs.contains_key(&doc) {
                    &[("b", "compare inputs"), ("o", "output"), ("Esc", "back")]
                } else {
                    &[
                        ("b", "compare inputs"),
                        ("Left/Right", "pan"),
                        ("Esc", "back"),
                    ]
                }
            }
            View::Read(doc) if state.data.check_outputs.contains_key(&doc) => &[
                ("o", "output"),
                ("Up/Down", "move"),
                ("Left/Right", "pan"),
                ("Esc", "back"),
            ],
            View::Read(_) if state.patch() && !state.can_comment() => {
                &[("f", "files"), ("Left/Right", "pan"), ("Esc", "back")]
            }
            View::Read(_) if state.patch() && width >= 104 && !app.modes.screen_reader_mode => &[
                ("Enter", "comment"),
                if state.split {
                    ("Tab", "side")
                } else {
                    ("Up/Down", "move")
                },
                ("Left/Right", "pan"),
                ("v", if state.split { "unified" } else { "split" }),
                ("w", "why"),
                ("[]", "change"),
                ("f", "files"),
                ("c", "copy"),
                ("Esc", "back"),
            ],
            View::Read(_) if state.patch() => &[
                ("Left/Right", "pan"),
                ("[]", "change"),
                ("f", "files"),
                ("w", "why"),
                ("c", "copy"),
                ("Esc", "back"),
            ],
            View::Read(_) => &[
                ("Up/Down", "move"),
                ("Left/Right", "pan"),
                ("c", "copy"),
                ("Esc", "back"),
            ],
        }
    };
    prefix.push_str(&key_hints::text(pairs, room));
    prefix
}

pub(crate) fn render(f: &mut Frame, area: Rect, app: &AppState, state: &Inspection) {
    f.render_widget(Paragraph::new("").style(theme::base()), area);
    let geo = geometry(state, area, app);
    let body = geo.body;
    app.modal_ui.split_patch_visible.set(geo.split);
    app.modal_ui.modal_body_rect.set(Some(Rect::new(
        body.x + 2,
        body.y + 3,
        body.width.saturating_sub(4),
        body.height.saturating_sub(4),
    )));
    let row = |y| Rect::new(area.x, y, area.width, 1);
    view::draw_header(f, row(area.y), app, true);
    let drafts = &app.modal_ui.review_drafts;
    let drafts = (!drafts.0.is_empty() && state.same_session(app)).then_some(drafts);
    main_panel(
        f,
        state,
        geo.body,
        geo.split.then_some(false),
        state.revision != app.transcript.revision()
            || state.work_revision != app.activity.work_revision,
        drafts,
    );
    if let Some(side) = geo.side {
        if geo.split {
            main_panel(f, state, side, Some(true), false, drafts)
        } else {
            details(f, state, side)
        }
    }
    if let Some(reason) = geo.reason
        && let Some(note) = state.current().and_then(|doc| doc.note.as_deref())
    {
        let p = theme::palette();
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" w  Why   ", theme::label(p.assistant)),
                Span::styled(
                    excerpt(note, 0, reason.width.saturating_sub(10) as usize),
                    theme::body(p.text),
                ),
            ])),
            reason,
        );
    }
    if let Some(draft) = geo.draft {
        let frame = theme::frame("Draft · preserved", false);
        let inner = frame.inner(draft);
        f.render_widget(frame, draft);
        let display = app.composer.display();
        let text = display.text.lines().next().unwrap_or_default();
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("> ", theme::label(theme::palette().success)),
                Span::raw(text),
            ])),
            inner,
        );
    }
    let hints = Line::styled(
        hints(state, area.width, app),
        theme::body(theme::palette().path),
    );
    f.render_widget(Paragraph::new(hints), row(area.bottom() - 2));
    let status = input::meta_line(app, area.width as usize);
    f.render_widget(Paragraph::new(status), row(area.bottom() - 1));
}
