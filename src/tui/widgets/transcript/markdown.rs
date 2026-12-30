use super::*;

pub(crate) fn render_markdown(body: &str, width: usize) -> Vec<Line<'static>> {
    markdown_rows(body, width)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

/// One terminal row. A continuation adds no newline to copied text.
/// The indicated graphemes are layout only, such as a repeated quote bar.
pub(super) struct BodyRow {
    pub line: Line<'static>,
    pub continued: bool,
    pub decoration: std::ops::Range<usize>,
    /// Right padding and border, or an entire horizontal frame.
    pub trailing: usize,
}

impl BodyRow {
    fn prepend(&mut self, text: String, decoration: std::ops::Range<usize>) {
        self.line
            .spans
            .insert(0, Span::styled(text, md(theme::palette().muted)));
        // A quote or list indent on a code row abuts the left frame.
        self.decoration = decoration.start..decoration.end + self.decoration.len();
    }

    fn plain(line: Line<'static>) -> Self {
        Self {
            line,
            continued: false,
            decoration: 0..0,
            trailing: 0,
        }
    }
}

/// Prose needs a readable measure even when the terminal is much wider.
pub(super) const PROSE_WIDTH: usize = 110;

pub(super) fn plain_rows(
    line: &Line<'static>,
    width: usize,
) -> impl Iterator<Item = BodyRow> + use<> {
    super::message::wrap_card_line(line, width)
        .into_iter()
        .enumerate()
        .map(|(index, line)| BodyRow {
            continued: index > 0,
            ..BodyRow::plain(line)
        })
}

pub(super) fn markdown_rows(body: &str, width: usize) -> Vec<BodyRow> {
    let mut document = MarkdownDocument::new(0);
    document.parse(body);
    render_blocks(document.blocks, width)
}

#[derive(Default)]
struct MarkdownDocument {
    depth: usize,
    blocks: Vec<(Prefix, Block)>,
    spans: Vec<Span<'static>>,
    code: Option<CodeBuffer>,
    quote_depth: usize,
    quote_start: usize,
    lists: Vec<List>,
    indent: usize,
    marker: Option<String>,
    style: Style,
    styles: Vec<Style>,
    link: Option<String>,
    table: Option<MarkdownTable>,
}

struct List {
    next: Option<u64>,
    parent_indent: usize,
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

    fn parse(&mut self, body: &str) {
        // Plain-text CLI examples must survive rendering and copying verbatim.
        let options = Options::all() - Options::ENABLE_SMART_PUNCTUATION;
        for event in Parser::new_ext(body, options) {
            self.consume(event);
        }
        self.flush_paragraph();
    }

    fn push_block(&mut self, block: Block) {
        let marker = self.marker.take();
        let prefix = Prefix {
            quote_depth: self.quote_depth,
            continues_quote: self.blocks.len() > self.quote_start,
            indent: self.indent - marker.as_deref().map_or(0, UnicodeWidthStr::width),
            marker,
        };
        self.blocks.push((prefix, block));
    }

    fn flush_paragraph(&mut self) {
        if !self.spans.is_empty() {
            let spans = std::mem::take(&mut self.spans);
            self.push_block(Block::Paragraph(spans));
        }
    }

    fn styled(&mut self, text: impl Into<String>, style: Style) {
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
                self.push_block(Block::Rule);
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
                if self.quote_depth == 0 {
                    self.quote_start = self.blocks.len();
                }
                self.quote_depth += 1;
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.lists.push(List {
                    next: start,
                    parent_indent: self.indent,
                });
            }
            Tag::Item => {
                self.flush_paragraph();
                let marker = match self.lists.last().and_then(|list| list.next) {
                    Some(next) => format!("{next:>2}. "),
                    None => BULLET_MARKER.to_string(),
                };
                self.indent += marker.width();
                self.marker = Some(marker);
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
                    for span in &mut self.spans {
                        span.style = self.style.patch(span.style).add_modifier(Modifier::BOLD);
                    }
                    self.spans.insert(0, Span::styled("▎ ", self.style));
                    self.flush_paragraph();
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
                if let Some(list) = self.lists.last_mut() {
                    self.indent = list.parent_indent;
                    if let Some(next) = &mut list.next {
                        *next += 1;
                    }
                }
                self.marker = None;
            }
            TagEnd::CodeBlock => self.finish_code(),
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.push_block(Block::Table(table));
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
                let mut nested = Self::new(self.depth + 1);
                nested.indent = self.indent;
                nested.quote_depth = self.quote_depth;
                nested.marker = self.marker.take();
                nested.parse(&markdown);
                self.blocks.extend(nested.blocks);
                return;
            }
        }
        if lines.iter().any(|line| !line.is_empty()) {
            self.push_block(Block::Code { lang, body: lines });
        }
    }
}

fn render_blocks(blocks: Vec<(Prefix, Block)>, width: usize) -> Vec<BodyRow> {
    let mut lines = Vec::new();
    let mut previous_was_item = false;
    for (prefix, block) in blocks {
        let is_item = prefix.marker.is_some();
        let quote_gap = prefix.continues_quote && prefix.quote_depth > 0;
        let group = prefix.wrap(block, width);
        if group.is_empty() {
            continue;
        }
        // Continuations stay with their paragraph. Only adjacent list items
        // share a group without an intervening blank line.
        if !(lines.is_empty() || is_item && previous_was_item) {
            let mut gap = BodyRow::plain(Line::from(""));
            if quote_gap && width >= 2 {
                gap.prepend("│ ".into(), 0..2);
            }
            lines.push(gap);
        }
        previous_was_item = is_item;
        lines.extend(group);
    }
    let empty = |row: &BodyRow| row.line.spans.iter().all(|s| s.content.is_empty());
    let leading = lines.iter().take_while(|line| empty(line)).count();
    lines.drain(..leading);
    while lines.last().is_some_and(empty) {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push(BodyRow::plain(Line::from(Span::styled(
            "(empty)",
            md(theme::palette().dim),
        ))));
    }
    lines
}

enum Block {
    Paragraph(Vec<Span<'static>>),
    Rule,
    Code { lang: String, body: Vec<String> },
    Table(MarkdownTable),
}

impl Block {
    fn rows(self, width: usize) -> Vec<BodyRow> {
        match self {
            Self::Paragraph(spans) => plain_rows(&Line::from(spans), width).collect(),
            Self::Rule => vec![BodyRow::plain(Line::styled(
                "─".repeat(width.min(64)),
                md(theme::palette().dim),
            ))],
            Self::Code { lang, body } => render_code_block(&lang, &body, width),
            Self::Table(table) => render_table(&table, width)
                .into_iter()
                .map(BodyRow::plain)
                .collect(),
        }
    }
}

/// Unordered list item marker; task items swap it for their checkbox.
const BULLET_MARKER: &str = "•   ";

/// Keep parsed structure separate from literal text that resembles a bullet.
struct Prefix {
    quote_depth: usize,
    continues_quote: bool,
    indent: usize,
    marker: Option<String>,
}

impl Prefix {
    fn wrap(self, block: Block, width: usize) -> Vec<BodyRow> {
        let width = match block {
            Block::Paragraph(_) => width.min(PROSE_WIDTH),
            _ => width,
        };
        if self.indent == 0 && self.quote_depth == 0 && self.marker.is_none() {
            return block.rows(width);
        }
        let marker = self.marker.unwrap_or_default();
        let marker_width = marker.width();
        // Keep room for a double-width glyph. On very narrow screens,
        // reduce the indent before sacrificing a marker or a quote rail.
        let room = width.saturating_sub(2);
        let quote_width = (2 * self.quote_depth).min(room.saturating_sub(marker_width));
        let quote = if quote_width > 0 {
            format!("│{}", " ".repeat(quote_width - 1))
        } else {
            String::new()
        };
        let fixed = quote_width + marker_width;
        if fixed > room {
            let mut lines: Vec<_> =
                plain_rows(&Line::styled(marker, md(theme::palette().muted)), width).collect();
            let mut rows = block.rows(width);
            if let Some(first) = rows.first_mut() {
                first.continued = true;
            }
            lines.extend(rows);
            return lines;
        }
        let indent = self.indent.min(room - fixed);
        let mut rows = block.rows(width - fixed - indent);
        for (index, row) in rows.iter_mut().enumerate() {
            if index == 0 {
                row.prepend(
                    format!("{quote}{}{marker}", " ".repeat(indent)),
                    quote_width..quote_width + indent,
                );
            } else {
                row.prepend(
                    format!("{quote}{}", " ".repeat(indent + marker_width)),
                    0..fixed + indent,
                );
            }
        }
        rows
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

fn render_code_block(lang: &str, code_lines: &[String], width: usize) -> Vec<BodyRow> {
    use super::super::text::{excerpt, wrap_styled_cells};

    let frame = md(theme::palette().muted);
    let border = code_style(theme::palette().dim);
    // Very deep lists can leave only enough space for one wide character.
    let framed = width >= 6;
    let interior = if framed { width - 4 } else { width };
    let mut rows = Vec::new();
    if framed {
        let label = excerpt(&code_block_label(lang), 0, width - 5);
        let bar = "─".repeat(width - 5 - label.width());
        let top = Line::from(vec![
            Span::styled("┌─ ", frame),
            Span::styled(label, md_bold(theme::palette().tool)),
            Span::styled(format!(" {bar}┐"), frame),
        ]);
        rows.push(BodyRow {
            trailing: super::selection::line_grapheme_count(&top),
            ..BodyRow::plain(top)
        });
    }

    for (index, code) in code_lines.iter().enumerate() {
        let highlighted = Line::from(crate::tui::widgets::syntax::highlight_line(code, lang));
        for (part, line) in wrap_styled_cells(&highlighted, interior)
            .into_iter()
            .enumerate()
        {
            let mut row = BodyRow::plain(line);
            // The first code row follows a display-only title. Subsequent
            // source lines, including empty lines, retain their hard breaks.
            row.continued = part > 0 || (framed && index == 0);
            if framed {
                let left = if part == 0 { "│ " } else { "│↪ " };
                let pad = width.saturating_sub(left.width() + row.line.width() + 1);
                row.line.spans.insert(0, Span::styled(left, border));
                row.line.spans.push(Span::raw(" ".repeat(pad)));
                row.line.spans.push(Span::styled("│", border));
                row.decoration = 0..left.chars().count();
                row.trailing = pad + 1;
            }
            rows.push(row);
        }
    }
    if framed {
        rows.push(BodyRow {
            continued: true,
            trailing: width,
            ..BodyRow::plain(Line::styled(format!("└{}┘", "─".repeat(width - 2)), frame))
        });
    }
    rows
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
