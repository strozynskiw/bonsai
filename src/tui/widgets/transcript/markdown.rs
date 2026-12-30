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
        if self.table.is_none() {
            push_block_prefix(&mut self.spans, self.quote_depth, &mut self.marker);
        }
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
                } else {
                    self.styled(text.to_string(), self.style);
                }
            }
            Event::Code(code) => {
                // Regular weight: bold body text is cream and close in
                // hue, so a bold code span read as just more emphasis.
                self.styled(code.to_string(), md(theme::palette().command));
            }
            Event::SoftBreak | Event::HardBreak => self.spans.push(Span::raw(" ")),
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
            Tag::TableHead => self.push_style(md_bold(theme::palette().user)),
            Tag::Emphasis => self.push_style(self.style.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(self.style.add_modifier(Modifier::BOLD)),
            Tag::Link { dest_url, .. } => {
                self.push_style(md(theme::palette().user).add_modifier(Modifier::UNDERLINED));
                self.link = Some(dest_url.to_string());
            }
            _ => {}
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
            TagEnd::TableHead => {
                self.pop_style();
                if let Some(table) = &mut self.table {
                    table.header = std::mem::take(&mut table.current_row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(std::mem::take(&mut table.current_row));
                }
            }
            TagEnd::TableCell => {
                // Keep the same inline spans as a paragraph, including code,
                // emphasis and links. Only the table decides where to wrap.
                if let Some(table) = &mut self.table {
                    table
                        .current_row
                        .push(Line::from(std::mem::take(&mut self.spans)));
                }
            }
            _ => {}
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

type TableRow = Vec<Line<'static>>;

#[derive(Default)]
pub(super) struct MarkdownTable {
    header: TableRow,
    rows: Vec<TableRow>,
    current_row: TableRow,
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

fn render_table(table: &MarkdownTable, width: usize) -> Vec<Line<'static>> {
    let rows = std::iter::once(&table.header).chain(&table.rows);
    let columns = rows.clone().map(Vec::len).max().unwrap_or(0);
    if width < 4 {
        // Even a single framed wide glyph needs four cells.
        return rows
            .flatten()
            .flat_map(|cell| super::message::wrap_card_line(cell, width))
            .collect();
    }
    let mut widths = vec![3; columns];
    for row in rows {
        for (size, cell) in widths.iter_mut().zip(row) {
            *size = (*size).max(rendered_line_width(cell));
        }
    }

    // Reserve room for a double-width glyph and one divider per column.
    // If even unpadded cells won't fit, show successive groups of columns,
    // keeping each value directly underneath its own heading.
    let mut lines = Vec::new();
    let mut start = 0;
    for panel in widths.chunks_mut((width - 1) / 3) {
        let padding = usize::from(width > 5 * panel.len());
        let available = width - 1 - (1 + 2 * padding) * panel.len();
        fit_table_columns(panel, available);
        let border = |left, mid, right| render_table_border(panel, padding, left, mid, right);
        lines.push(border('┌', '┬', '┐'));
        if !table.header.is_empty() {
            render_table_row(&mut lines, &table.header, start, panel, padding);
            lines.push(border('├', '┼', '┤'));
        }
        for row in &table.rows {
            render_table_row(&mut lines, row, start, panel, padding);
        }
        lines.push(border('└', '┴', '┘'));
        start += panel.len();
    }
    lines
}

/// Satisfy the shortest columns first, leaving the rest to share the
/// remaining width. Sorting references keeps the original column order.
fn fit_table_columns(widths: &mut [usize], mut available: usize) {
    let count = widths.len();
    let mut ordered: Vec<_> = widths.iter_mut().collect();
    ordered.sort_by_key(|size| **size);
    for (index, size) in ordered.into_iter().enumerate() {
        *size = (*size).min(available / (count - index));
        available -= *size;
    }
}

fn render_table_border(
    widths: &[usize],
    padding: usize,
    left: char,
    mid: char,
    right: char,
) -> Line<'static> {
    let mut border = String::from(left);
    for (index, width) in widths.iter().enumerate() {
        border.extend(std::iter::repeat_n('─', width + 2 * padding));
        border.push(if index + 1 == widths.len() {
            right
        } else {
            mid
        });
    }
    Line::styled(border, md(theme::palette().muted))
}

fn render_table_row(
    lines: &mut Vec<Line<'static>>,
    row: &[Line<'static>],
    start: usize,
    widths: &[usize],
    padding: usize,
) {
    let mut cells: Vec<_> = widths
        .iter()
        .enumerate()
        .map(|(i, width)| {
            row.get(start + i)
                .map(|cell| super::message::wrap_card_line(cell, *width))
                .unwrap_or_default()
                .into_iter()
        })
        .collect();
    let height = cells
        .iter()
        .map(ExactSizeIterator::len)
        .max()
        .unwrap_or(0)
        .max(1);
    let border = md(theme::palette().muted);
    for _ in 0..height {
        let mut spans = Vec::new();
        for (cell, width) in cells.iter_mut().zip(widths) {
            spans.push(Span::styled(if padding == 0 { "│" } else { "│ " }, border));
            let part = cell.next().unwrap_or_default();
            let space = width.saturating_sub(part.width()) + padding;
            spans.extend(part.spans);
            if space > 0 {
                spans.push(Span::raw(" ".repeat(space)));
            }
        }
        spans.push(Span::styled("│", border));
        lines.push(Line::from(spans));
    }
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

pub(super) fn rendered_line_width(line: &Line<'static>) -> usize {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>()
        .width()
}
