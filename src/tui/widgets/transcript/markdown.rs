use super::*;

pub(crate) fn render_markdown(body: &str, width: usize) -> Vec<Line<'static>> {
    render_markdown_with_depth(body, width, 0)
}

pub(super) fn render_markdown_with_depth(
    body: &str,
    width: usize,
    depth: usize,
) -> Vec<Line<'static>> {
    let mut document = MarkdownDocument::new(depth);
    // Plain-text CLI examples must survive rendering and copying verbatim.
    let options = Options::all() - Options::ENABLE_SMART_PUNCTUATION;
    for event in Parser::new_ext(body, options) {
        document.consume(event);
    }
    document.flush_paragraph();
    render_blocks(document.blocks, width, depth)
}

#[derive(Default)]
struct MarkdownDocument {
    depth: usize,
    blocks: Vec<Block>,
    spans: Vec<Span<'static>>,
    code: Option<CodeBuffer>,
    quote_depth: usize,
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    style: Style,
    styles: Vec<Style>,
    link: Option<String>,
    table: Option<MarkdownTable>,
}

struct CodeBuffer {
    lang: String,
    lines: Vec<String>,
}

impl MarkdownDocument {
    fn new(depth: usize) -> Self {
        Self {
            depth,
            style: md(theme::palette().text),
            ..Self::default()
        }
    }

    fn flush_paragraph(&mut self) {
        if !self.spans.is_empty() {
            self.blocks
                .push(Block::Paragraph(std::mem::take(&mut self.spans)));
        }
    }

    fn styled(&mut self, text: impl Into<String>, style: Style) {
        push_block_prefix(&mut self.spans, self.quote_depth, &mut self.marker);
        self.spans.push(Span::styled(text.into(), style));
    }

    fn consume(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if let Some(code) = &mut self.code {
                    code.lines.extend(
                        text.lines()
                            .map(|line| line.trim_end_matches('\r').to_string()),
                    );
                } else if let Some(table) = &mut self.table {
                    table.push_text(&text);
                } else {
                    self.styled(text.to_string(), self.style);
                }
            }
            Event::Code(code) => {
                if let Some(table) = &mut self.table {
                    table.push_text(&code);
                } else {
                    // Regular weight: bold body text is cream and close in
                    // hue, so a bold code span read as just more emphasis.
                    self.styled(code.to_string(), md(theme::palette().command));
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(table) = &mut self.table {
                    table.push_text(" ");
                } else {
                    self.spans.push(Span::raw(" "));
                }
            }
            Event::Rule => {
                self.flush_paragraph();
                self.blocks.push(Block::Rule);
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.spans.push(Span::styled(html.to_string(), self.style));
            }
            Event::TaskListMarker(checked) => {
                let checkbox = if checked { "[x] " } else { "[ ] " };
                // A task item's checkbox replaces the bullet (same width)
                // instead of following it: `[x] done`, not `•   [x] done`.
                if self.marker.as_deref() == Some(BULLET_MARKER) {
                    self.marker = Some(checkbox.to_string());
                    push_block_prefix(&mut self.spans, self.quote_depth, &mut self.marker);
                } else {
                    self.styled(checkbox, md(theme::palette().muted));
                }
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.styled(math.to_string(), md_bold(theme::palette().muted));
            }
            _ => {}
        }
    }

    fn push_style(&mut self, style: Style) {
        self.styles.push(std::mem::replace(&mut self.style, style));
    }

    fn pop_style(&mut self) {
        self.style = self
            .styles
            .pop()
            .unwrap_or_else(|| md(theme::palette().text));
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush_paragraph();
                self.push_style(match level {
                    HeadingLevel::H1 => md_bold(theme::palette().border_active),
                    HeadingLevel::H2 => md_bold(theme::palette().user),
                    _ => md_bold(theme::palette().progress),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush_paragraph();
                self.quote_depth += 1;
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush_paragraph();
                self.marker = Some(match self.lists.last().copied().flatten() {
                    Some(next) => format!("{next:>2}. "),
                    None => BULLET_MARKER.to_string(),
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush_paragraph();
                let lang = match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some(CodeBuffer {
                    lang,
                    lines: Vec::new(),
                });
            }
            Tag::Table(_) => {
                self.flush_paragraph();
                self.table = Some(MarkdownTable::default());
            }
            Tag::Emphasis => self.push_style(self.style.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(self.style.add_modifier(Modifier::BOLD)),
            Tag::Link { dest_url, .. } => {
                self.push_style(md(theme::palette().user).add_modifier(Modifier::UNDERLINED));
                self.link = Some(dest_url.to_string());
            }
            other => {
                if let Some(table) = &mut self.table {
                    match other {
                        Tag::TableHead => table.in_header = true,
                        Tag::TableRow => table.start_row(),
                        Tag::TableCell => table.start_cell(),
                        _ => {}
                    }
                }
            }
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush_paragraph(),
            TagEnd::Heading(_) => {
                if !self.spans.is_empty() {
                    self.blocks
                        .push(Block::Heading(self.style, std::mem::take(&mut self.spans)));
                }
                self.pop_style();
            }
            TagEnd::BlockQuote(_) => {
                self.flush_paragraph();
                self.quote_depth = self.quote_depth.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.flush_paragraph();
                self.lists.pop();
                self.marker = None;
            }
            TagEnd::Item => {
                self.flush_paragraph();
                if let Some(Some(next)) = self.lists.last_mut() {
                    *next += 1;
                }
                self.marker = None;
            }
            TagEnd::CodeBlock => self.finish_code(),
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.blocks.push(Block::Table(table));
                }
            }
            TagEnd::Emphasis | TagEnd::Strong => self.pop_style(),
            TagEnd::Link => {
                self.pop_style();
                if let Some(url) = self.link.take() {
                    self.spans.push(Span::styled(
                        format!(" ({url})"),
                        md(theme::palette().muted),
                    ));
                }
            }
            other => {
                if let Some(table) = &mut self.table {
                    match other {
                        TagEnd::TableHead => {
                            table.finish_header();
                            table.in_header = false;
                        }
                        TagEnd::TableRow => table.finish_row(),
                        TagEnd::TableCell => table.finish_cell(),
                        _ => {}
                    }
                }
            }
        }
    }

    fn finish_code(&mut self) {
        let Some(CodeBuffer { lang, lines }) = self.code.take() else {
            return;
        };
        if self.depth < 2 {
            let code = lines.join("\n");
            let nested = if is_markdown_language(&lang) {
                Some(strip_outer_fences(&code))
            } else {
                nested_markdown_fence_body(&code)
            };
            if let Some(markdown) = nested {
                self.blocks.push(Block::NestedMarkdown(markdown));
                return;
            }
        }
        if lines.iter().any(|line| !line.is_empty()) {
            self.blocks.push(Block::CodeBlock { lang, body: lines });
        }
    }
}

fn render_blocks(blocks: Vec<Block>, width: usize, depth: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut previous_was_item = false;
    for block in blocks {
        let is_item = matches!(&block, Block::Paragraph(spans) if starts_with_list_marker(spans));
        let group = render_block(block, width, depth);
        if group.is_empty() {
            continue;
        }
        // Continuations stay with their paragraph. Only adjacent list items
        // share a group without an intervening blank line.
        if !(lines.is_empty() || is_item && previous_was_item) {
            lines.push(Line::from(""));
        }
        previous_was_item = is_item;
        lines.extend(group);
    }
    let empty = |line: &Line<'static>| line.spans.iter().all(|s| s.content.is_empty());
    let leading = lines.iter().take_while(|line| empty(line)).count();
    lines.drain(..leading);
    while lines.last().is_some_and(empty) {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "(empty)",
            md(theme::palette().dim),
        )));
    }
    lines
}

fn render_block(block: Block, width: usize, depth: usize) -> Vec<Line<'static>> {
    match block {
        Block::Paragraph(spans) => vec![Line::from(spans)],
        Block::Heading(style, spans) => {
            let mut heading = Vec::with_capacity(spans.len() + 1);
            heading.push(Span::styled("▎ ", style));
            for mut span in spans {
                span.style = style.patch(span.style).add_modifier(Modifier::BOLD);
                heading.push(span);
            }
            vec![Line::from(heading)]
        }
        Block::Rule => vec![Line::from(Span::styled(
            "─".repeat(width.min(64)),
            md(theme::palette().dim),
        ))],
        Block::CodeBlock { lang, body } => render_code_block(&lang, &body, width),
        Block::NestedMarkdown(md) => render_markdown_with_depth(&md, width, depth + 1),
        Block::Table(table) => render_table(&table, width),
    }
}

#[expect(
    clippy::enum_variant_names,
    reason = "variant names like CodeBlock mirror the Markdown block vocabulary they model; renaming to satisfy the lint would obscure the domain terms"
)]
pub(super) enum Block {
    Paragraph(Vec<Span<'static>>),
    Heading(Style, Vec<Span<'static>>),
    Rule,
    CodeBlock { lang: String, body: Vec<String> },
    NestedMarkdown(String),
    Table(MarkdownTable),
}

/// Unordered list item marker; task items swap it for their checkbox.
const BULLET_MARKER: &str = "•   ";

/// True when a paragraph's leading span (after an optional quote bar) is a
/// bullet or ordered-list marker emitted by [`push_block_prefix`].
fn starts_with_list_marker(spans: &[Span<'static>]) -> bool {
    let is_marker = |text: &str| {
        matches!(text, BULLET_MARKER | "[x] " | "[ ] ")
            || (text.ends_with(". ")
                && text[..text.len() - 2]
                    .trim_start()
                    .chars()
                    .all(|c| c.is_ascii_digit())
                && text.trim_start().len() > 2)
    };
    spans
        .iter()
        .take(2)
        .any(|span| is_marker(span.content.as_ref()))
}

pub(super) fn push_block_prefix(
    spans: &mut Vec<Span<'static>>,
    quote_depth: usize,
    marker: &mut Option<String>,
) {
    if !spans.is_empty() {
        return;
    }
    if quote_depth > 0 {
        spans.push(Span::styled(
            format!("│ {}", "  ".repeat(quote_depth - 1)),
            md(theme::palette().muted),
        ));
    }
    if let Some(marker) = marker.take() {
        spans.push(Span::styled(marker, md(theme::palette().muted)));
    }
}

#[derive(Default)]
pub(super) struct MarkdownTable {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell: String,
    in_header: bool,
}

impl MarkdownTable {
    fn start_row(&mut self) {
        self.current_row.clear();
    }

    fn finish_row(&mut self) {
        if self.in_header && self.header.is_empty() {
            self.header = std::mem::take(&mut self.current_row);
        } else if !self.current_row.is_empty() {
            self.rows.push(std::mem::take(&mut self.current_row));
        }
    }

    fn finish_header(&mut self) {
        if self.header.is_empty() && !self.current_row.is_empty() {
            self.header = std::mem::take(&mut self.current_row);
        }
    }

    fn start_cell(&mut self) {
        self.current_cell.clear();
    }

    fn finish_cell(&mut self) {
        self.current_row
            .push(self.current_cell.trim().replace('\n', " "));
        self.current_cell.clear();
    }

    fn push_text(&mut self, text: &str) {
        self.current_cell.push_str(text);
    }
}

pub(super) fn is_markdown_language(lang: &str) -> bool {
    matches!(lang.trim().to_ascii_lowercase().as_str(), "md" | "markdown")
}

pub(super) fn strip_outer_fences(code: &str) -> String {
    let trimmed = code.trim();
    let mut lines: Vec<&str> = trimmed.split('\n').collect();
    if lines
        .first()
        .is_some_and(|line| line.trim().starts_with("```"))
    {
        lines.remove(0);
    }
    if lines
        .last()
        .is_some_and(|line| line.trim().starts_with("```"))
    {
        lines.pop();
    }
    lines.join("\n")
}

pub(super) fn nested_markdown_fence_body(code: &str) -> Option<String> {
    let trimmed = code.trim_start_matches('\n').trim_start();
    let lines: Vec<&str> = trimmed.split('\n').collect();
    if lines.is_empty() {
        return None;
    }

    let first = lines[0].trim();
    let inner_lang = first.strip_prefix("```")?.trim();
    if !is_markdown_language(inner_lang) {
        return None;
    }

    let mut end = lines.len();
    if end > 1 && lines[end - 1].trim().starts_with("```") {
        end -= 1;
    }

    Some(lines[1..end].join("\n").trim_end_matches('\n').to_string())
}

pub(super) fn render_code_block(
    lang: &str,
    code_lines: &[String],
    width: usize,
) -> Vec<Line<'static>> {
    let width = width.max(8);
    let label = code_block_label(lang);
    let total_bar = width.min(80);
    let prefix_len = 3 + label.chars().count() + 1; // "┌─ " + label + " "
    let remaining = total_bar.saturating_sub(prefix_len + 1);
    let bottom = format!("└{}┘", "─".repeat(total_bar.saturating_sub(2)));

    let mut lines = vec![Line::from(vec![
        Span::styled("┌─ ".to_string(), md(theme::palette().muted)),
        Span::styled(
            label.clone(),
            Style::default()
                .fg(theme::palette().tool)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}┐", "─".repeat(remaining)),
            md(theme::palette().muted),
        ),
    ])];

    // The frame is narrower than the transcript (capped at 80 cols), so code
    // must wrap at the frame's interior width — the outer layout only wraps
    // at pane width, which would let long lines poke out past the border.
    let interior = total_bar.saturating_sub(4).max(1);
    for code_line in code_lines {
        let highlighted = Line::from(crate::tui::widgets::syntax::highlight_line(code_line, lang));
        for wrapped in super::message::wrap_card_line(&highlighted, interior) {
            let mut spans = vec![Span::styled("│ ", code_style(theme::palette().dim))];
            spans.extend(wrapped.spans);
            let used: usize = spans
                .iter()
                .map(|span| unicode_width::UnicodeWidthStr::width(span.content.as_ref()))
                .sum();
            // Pad to the frame width and close the right edge.
            let pad = total_bar.saturating_sub(used + 1);
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled("│", code_style(theme::palette().dim)));
            lines.push(Line::from(spans));
        }
    }

    lines.push(Line::from(vec![Span::styled(
        bottom,
        md(theme::palette().muted),
    )]));

    lines
}

pub(super) fn render_table(table: &MarkdownTable, width: usize) -> Vec<Line<'static>> {
    let columns = table
        .header
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    if columns == 0 {
        return Vec::new();
    }

    let widths = table_column_widths(table, columns, width);
    let mut lines = Vec::new();
    let top = render_table_border(&widths, TableBorder::Top);
    let middle = render_table_border(&widths, TableBorder::Middle);
    let bottom = render_table_border(&widths, TableBorder::Bottom);

    if !table.header.is_empty() {
        lines.push(top);
        lines.push(render_table_row(&table.header, &widths, true));
        lines.push(middle);
    } else {
        lines.push(top);
    }
    for row in &table.rows {
        lines.push(render_table_row(row, &widths, false));
    }
    lines.push(bottom);
    lines
}

pub(super) enum TableBorder {
    Top,
    Middle,
    Bottom,
}

pub(super) fn render_table_border(widths: &[usize], border: TableBorder) -> Line<'static> {
    let (left, mid, right) = match border {
        TableBorder::Top => ('┌', '┬', '┐'),
        TableBorder::Middle => ('├', '┼', '┤'),
        TableBorder::Bottom => ('└', '┴', '┘'),
    };
    let mut spans = vec![Span::styled(left.to_string(), md(theme::palette().muted))];
    for (index, width) in widths.iter().enumerate() {
        spans.push(Span::styled(
            "─".repeat(*width + 2),
            md(theme::palette().muted),
        ));
        let join = if index + 1 == widths.len() {
            right
        } else {
            mid
        };
        spans.push(Span::styled(join.to_string(), md(theme::palette().muted)));
    }
    Line::from(spans)
}

pub(super) fn table_column_widths(
    table: &MarkdownTable,
    columns: usize,
    width: usize,
) -> Vec<usize> {
    let overhead = columns * 4 + 1;
    let available = width.saturating_sub(overhead).max(columns);
    let max_column_width = (available / columns).max(3);
    (0..columns)
        .map(|column| {
            std::iter::once(table.header.get(column))
                .chain(table.rows.iter().map(|row| row.get(column)))
                .flatten()
                .map(|cell| unicode_width::UnicodeWidthStr::width(cell.as_str()))
                .max()
                .unwrap_or(3)
                .min(max_column_width)
                .max(3)
        })
        .collect()
}

pub(super) fn render_table_row(row: &[String], widths: &[usize], header: bool) -> Line<'static> {
    let cell_style = if header {
        table_style(theme::palette().user).add_modifier(Modifier::BOLD)
    } else {
        table_style(theme::palette().text)
    };
    let mut spans = Vec::new();

    for (index, width) in widths.iter().enumerate() {
        let separator = if index == 0 { "│ " } else { " │ " };
        spans.push(Span::styled(
            separator.to_string(),
            md(theme::palette().muted),
        ));
        let cell = row.get(index).map(String::as_str).unwrap_or("");
        spans.push(Span::styled(fill(cell, *width), cell_style));
    }
    spans.push(Span::styled(" │".to_string(), md(theme::palette().muted)));

    Line::from(spans)
}

pub(super) fn code_block_label(lang: &str) -> String {
    let lang = lang.trim();
    if lang.is_empty() { "code" } else { lang }.to_string()
}

/// Markdown spans must not carry a background: the enclosing card paints it
/// via `card_line`, which honors span backgrounds only when set explicitly
/// (diff rows). A span-level `bg` here would punch a hole in the card.
pub(crate) fn md(fg: Color) -> Style {
    Style::default().fg(fg)
}

pub(crate) fn md_bold(fg: Color) -> Style {
    Style::default().fg(fg).add_modifier(Modifier::BOLD)
}

pub(super) fn code_style(fg: Color) -> Style {
    Style::default().fg(fg)
}

pub(super) fn table_style(fg: Color) -> Style {
    Style::default().fg(fg)
}

pub(super) fn rendered_line_width(line: &Line<'static>) -> usize {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>()
        .width()
}
