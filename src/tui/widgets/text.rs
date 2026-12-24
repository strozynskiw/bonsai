use crate::tui::transcript::FileRead;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Shorten display paths without changing the recorded identity of an edit.
pub(crate) fn project_path<'a>(path: &'a str, root: &std::path::Path) -> &'a str {
    std::path::Path::new(path)
        .strip_prefix(root)
        .ok()
        .and_then(std::path::Path::to_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

/// Retain the query even when several searches use the same directory.
/// Only display known search fields, never the entire argument payload.
pub(crate) struct SearchTarget {
    pub query: String,
    pub scope: String,
}

impl SearchTarget {
    pub(crate) fn from_tool(tool: &crate::tui::app::ToolActivity) -> Option<Self> {
        if !matches!(tool.name.as_str(), "grep" | "glob") {
            return None;
        }
        let args: serde_json::Value = serde_json::from_str(&tool.arguments).ok()?;
        let clean = |s: &str| crate::redact::redact(s).replace(char::is_control, " ");
        let query = serde_json::Value::String(clean(args["pattern"].as_str()?)).to_string();
        let mut scope = String::new();
        if let Some(path) = args["path"].as_str().filter(|s| !s.is_empty() && *s != ".") {
            scope.push_str(" in ");
            scope.push_str(&clean(path));
        }
        if tool.name == "grep" {
            let glob = args.get("glob").or_else(|| args.get("include"));
            for value in [glob, args.get("type")].into_iter().flatten() {
                if let Some(filter) = value.as_str().filter(|s| !s.is_empty()) {
                    scope.push_str(" · ");
                    scope.push_str(&clean(filter));
                }
            }
        }
        Some(Self { query, scope })
    }
}

/// Requested source, independent of how much output the tool actually returned.
pub(crate) struct ReadTarget {
    pub tool: FileRead,
    pub path: String,
    pub scope: String,
}

impl ReadTarget {
    pub(crate) fn from_tool(
        tool: &crate::tui::app::ToolActivity,
        root: &std::path::Path,
    ) -> Option<Self> {
        let kind = tool.file_read()?;
        let args: serde_json::Value = serde_json::from_str(&tool.arguments).ok()?;
        let path = args
            .get("path")
            .or_else(|| args.get("file_path"))?
            .as_str()?;
        let clean = |s: &str| crate::redact::redact(s).replace(char::is_control, " ");
        let path = clean(project_path(path, root));
        if path.trim().is_empty() {
            return None;
        }
        let scope = if kind == FileRead::Symbol {
            args["query"].as_str().map(clean)
        } else {
            requested_lines(kind, &args)
        }
        .unwrap_or_default();
        Some(Self {
            tool: kind,
            path,
            scope,
        })
    }

    pub(crate) fn label(&self, labels: Option<&FileLabels>, width: usize) -> String {
        let scope = excerpt(&self.scope, 0, width / 2);
        let room = width.saturating_sub(scope.width() + usize::from(!scope.is_empty()));
        let mut text = match labels {
            Some(labels) => labels.label(&self.path, room),
            None => path_heading(&self.path, room),
        };
        if !scope.is_empty() {
            text.push(' ');
            text.push_str(&scope);
        }
        text
    }
}

fn requested_lines(kind: FileRead, args: &serde_json::Value) -> Option<String> {
    let (start, end) = if kind == FileRead::Region {
        (args["start_line"].as_u64()?, args["end_line"].as_u64()?)
    } else {
        let start = args
            .get("offset")
            .map_or(Some(1), serde_json::Value::as_u64)?;
        let Some(limit) = args.get("limit") else {
            return (start > 1).then(|| format!("L{start}+"));
        };
        (start, start.checked_add(limit.as_u64()?.checked_sub(1)?)?)
    };
    if start == 0 || end < start {
        None
    } else if start == end {
        Some(format!("L{start}"))
    } else {
        Some(format!("L{start}–{end}"))
    }
}

/// Keep the filename visible when different edits share a long prefix.
pub(crate) fn path_suffix(path: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if path.width() <= width {
        return path.to_owned();
    }
    format!("…{}", tail(path, width - 1))
}

fn tail(path: &str, mut budget: usize) -> &str {
    let mut start = path.len();
    for (i, g) in path.grapheme_indices(true).rev() {
        let Some(left) = budget.checked_sub(g.width()) else {
            break;
        };
        start = i;
        budget = left;
    }
    &path[start..]
}

/// Index matching path tails once per group. Neighbours in reverse-component
/// order have the longest common suffix, even when a file has several edits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileLabels(std::collections::BTreeMap<String, usize>);

impl FileLabels {
    pub(crate) fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let mut paths = paths.collect::<Vec<_>>();
        paths.sort_unstable_by(|a, b| a.rsplit('/').cmp(b.rsplit('/')));
        paths.dedup();
        let mut labels = Self::default();
        for pair in paths.windows(2) {
            let shared = pair[0]
                .rsplit('/')
                .zip(pair[1].rsplit('/'))
                .take_while(|(a, b)| a == b)
                .count();
            if shared > 0 {
                for &path in pair {
                    let depth = labels.0.entry(path.to_owned()).or_default();
                    *depth = (*depth).max(shared);
                }
            }
        }
        labels
    }

    /// Prefer whole leading folders in a heading, unless folding them would
    /// hide the directory that distinguishes this file from another result.
    pub(crate) fn heading(&self, path: &str, width: usize) -> String {
        if let Some(depth) = self.0.get(path)
            && let Some((end, _)) = path.rmatch_indices('/').nth(depth - 1)
            && path[..end].width() + 3 + path.rsplit('/').next().unwrap_or_default().width() > width
        {
            return self.label(path, width);
        }
        path_heading(path, width)
    }

    pub(crate) fn label(&self, path: &str, width: usize) -> String {
        if path.width() <= width {
            return path.to_owned();
        }
        let Some((parent, file)) = path.rsplit_once('/') else {
            return middle_clip(path, width);
        };
        let Some(&shared) = self.0.get(path) else {
            return if file.width() >= width {
                middle_clip(file, width)
            } else {
                path_suffix(path, width)
            };
        };
        // Keep the first distinguishing directory, folding the repeated part
        // between it and the filename only when the whole tail cannot fit.
        let Some((end, _)) = path.rmatch_indices('/').nth(shared - 1) else {
            return path_suffix(path, width);
        };
        let prefix = &path[..end];
        let start = prefix.rfind('/').map_or(0, |i| i + 1);
        if path[start..].width() + 2 <= width {
            return path_suffix(path, width);
        }
        let join = if prefix == parent { "/" } else { "/…/" };
        let room = width.saturating_sub(join.width());
        if room < 9 {
            return middle_clip(file, width);
        }
        let folder = &prefix[start..];
        let file = middle_clip(file, room.saturating_sub(folder.width().min(5)));
        let available = room - file.width();
        let left = if prefix.width() <= available {
            prefix.to_owned()
        } else if folder.width() + 2 <= available {
            format!("…/{folder}")
        } else {
            middle_clip(folder, available)
        };
        format!("{left}{join}{file}")
    }
}

/// Keep complete leading directories and the filename in a standalone heading.
pub(crate) fn path_heading(path: &str, width: usize) -> String {
    if path.width() <= width {
        return path.to_owned();
    }
    let Some((parent, file)) = path.rsplit_once('/') else {
        return middle_clip(path, width);
    };
    let room = width.saturating_sub(file.width() + 3);
    let mut prefix = 0;
    let mut used = 0;
    for (i, glyph) in parent.grapheme_indices(true) {
        if used > room {
            break;
        }
        if glyph == "/" {
            prefix = i;
        }
        used += glyph.width();
    }
    if prefix > 0 {
        format!("{}/…/{file}", &parent[..prefix])
    } else {
        FileLabels::default().label(path, width)
    }
}

fn middle_clip(name: &str, width: usize) -> String {
    if name.width() <= width {
        return name.to_owned();
    }
    let right = width.saturating_sub(1) / 2;
    let left = excerpt(name, 0, width - right);
    left + tail(name, right)
}

pub(crate) fn glyph_width(g: &str, column: usize) -> usize {
    if g == "\t" { 4 - column % 4 } else { g.width() }
}

/// Cut at a grapheme boundary without ever splitting a wide glyph.
pub(crate) fn excerpt(s: &str, skip: usize, room: usize) -> String {
    let mut out = String::new();
    let mut column = 0;
    for g in s.graphemes(true) {
        let w = glyph_width(g, column);
        column += w;
        if column <= skip {
            continue;
        }
        if column > skip.saturating_add(room) {
            if room > 0 {
                while out.width() >= room {
                    let Some((pos, _)) = out.grapheme_indices(true).next_back() else {
                        break;
                    };
                    out.truncate(pos);
                }
                out.push('…');
            }
            break;
        }
        if g == "\t" || column - w < skip {
            out.push_str(&" ".repeat(w.min(column - skip)))
        } else {
            out.push_str(g)
        }
    }
    out
}

/// Reserve the caret first, then let each side use the space the other leaves.
pub(crate) fn filter_field((left, right): (&str, &str), width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let room = width - 1;
    let left = path_suffix(left, room - right.width().min(room / 2));
    let right = excerpt(right, 0, room.saturating_sub(left.width()));
    format!("{left}▏{right}")
}

pub(crate) fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let words = text.split_whitespace().collect::<Vec<_>>();
    if words.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    for word in words {
        let word_width = display_width(word);
        let separator_width = usize::from(!current.is_empty());
        if !current.is_empty() && display_width(&current) + separator_width + word_width > width {
            lines.push(current);
            current = String::new();
        }
        if word_width > width {
            if !current.is_empty() {
                lines.push(current);
                current = String::new();
            }
            lines.extend(split_long_word(word, width));
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn split_long_word(word: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let width = width.max(1);

    for grapheme in word.graphemes(true) {
        let grapheme_width = display_width(grapheme);
        if current_width > 0 && current_width + grapheme_width > width {
            lines.push(current);
            current = String::new();
            current_width = 0;
        }
        current.push_str(grapheme);
        current_width += grapheme_width;
        if current_width >= width {
            lines.push(current);
            current = String::new();
            current_width = 0;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Keep style boundaries only between complete graphemes. A grapheme spanning
/// several original spans takes its leading span's style so Ratatui renders it
/// as one indivisible symbol.
pub(super) fn normalize_styled_line(line: &Line<'static>) -> Line<'static> {
    let styled = StyledText::from_line(line);
    if styled.needs_normalization {
        styled.line_for_range(line, 0..styled.graphemes.len())
    } else {
        line.clone()
    }
}

/// Wrap styled text at grapheme boundaries, retaining whitespace and styles at
/// valid grapheme boundaries. A grapheme wider than the target gets its own row.
pub(super) fn wrap_styled_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_styled(line, width, true)
}

/// Selectable tool output fills the row without moving whole words to the
/// next line. Its click mapping uses the same grapheme widths.
pub(super) fn wrap_styled_cells(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_styled(line, width, false)
}

fn wrap_styled(line: &Line<'static>, width: usize, prefer_words: bool) -> Vec<Line<'static>> {
    let styled = StyledText::from_line(line);
    if display_width(&styled.text) <= width {
        return if styled.needs_normalization {
            vec![styled.line_for_range(line, 0..styled.graphemes.len())]
        } else {
            vec![line.clone()]
        };
    }

    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < styled.graphemes.len() {
        let mut line_end = cursor;
        let mut line_width = 0;
        let mut last_break = None;
        while line_end < styled.graphemes.len() {
            let grapheme = &styled.graphemes[line_end];
            if line_width + grapheme.width > width {
                break;
            }
            line_width += grapheme.width;
            if prefer_words && matches!(&styled.text[grapheme.bytes.clone()], " " | "\t") {
                last_break = Some(line_end + 1);
            }
            line_end += 1;
        }
        if line_end == cursor {
            line_end += 1;
            last_break = None;
        }
        let slice_end = match last_break {
            Some(break_at) if line_end < styled.graphemes.len() && break_at < line_end => break_at,
            _ => line_end,
        };
        out.push(styled.line_for_range(line, cursor..slice_end));
        cursor = slice_end;
    }
    out
}

/// Patch the selected grapheme range, using the same leading-style policy as
/// wrapping for graphemes whose original style boundary splits a symbol.
pub(super) fn style_grapheme_range(
    line: &Line<'static>,
    range: Range<usize>,
    selected_style: Style,
) -> Line<'static> {
    let styled = StyledText::from_line(line);
    if range.is_empty() && !styled.needs_normalization {
        return line.clone();
    }
    let mut spans = Vec::new();
    for (index, grapheme) in styled.graphemes.iter().enumerate() {
        let style = if range.contains(&index) {
            grapheme.style.patch(selected_style)
        } else {
            grapheme.style
        };
        push_span_segment(&mut spans, &styled.text[grapheme.bytes.clone()], style);
    }
    styled_line(line, spans)
}

#[derive(Debug)]
struct StyledText {
    text: String,
    graphemes: Vec<StyledGrapheme>,
    needs_normalization: bool,
}

impl StyledText {
    fn from_line(line: &Line<'static>) -> Self {
        let text = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        let mut runs = Vec::new();
        let mut offset = 0;
        for span in &line.spans {
            let start = offset;
            offset += span.content.len();
            if start < offset {
                runs.push((start..offset, span.style));
            }
        }
        let mut graphemes = Vec::new();
        let mut run_index = 0;
        for (start, grapheme) in text.grapheme_indices(true) {
            while runs[run_index].0.end <= start {
                run_index += 1;
            }
            graphemes.push(StyledGrapheme {
                bytes: start..start + grapheme.len(),
                width: display_width(grapheme),
                style: runs[run_index].1,
            });
        }
        let needs_normalization = runs.iter().any(|(bytes, _)| {
            bytes.end < text.len()
                && graphemes
                    .binary_search_by_key(&bytes.end, |grapheme| grapheme.bytes.start)
                    .is_err()
        });
        Self {
            text,
            graphemes,
            needs_normalization,
        }
    }

    fn line_for_range(&self, template: &Line<'static>, range: Range<usize>) -> Line<'static> {
        let mut spans = Vec::new();
        for grapheme in &self.graphemes[range] {
            push_span_segment(
                &mut spans,
                &self.text[grapheme.bytes.clone()],
                grapheme.style,
            );
        }
        styled_line(template, spans)
    }
}

#[derive(Debug)]
struct StyledGrapheme {
    bytes: Range<usize>,
    width: usize,
    style: Style,
}

fn styled_line(template: &Line<'static>, spans: Vec<Span<'static>>) -> Line<'static> {
    let mut line = Line::from(spans).style(template.style);
    line.alignment = template.alignment;
    line
}

fn push_span_segment(out: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
    } else {
        out.push(Span::styled(text.to_string(), style));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Alignment;
    use ratatui::style::{Color, Modifier};

    #[test]
    fn read_scopes_use_inclusive_requests_and_fit_the_label() {
        use serde_json::json;
        for (args, expected) in [
            (json!({}), None),
            (json!({"offset":7}), Some("L7+")),
            (json!({"limit":3}), Some("L1–3")),
            (json!({"offset":7,"limit":1}), Some("L7")),
            (json!({"offset":7,"limit":3}), Some("L7–9")),
            (json!({"offset":0,"limit":2}), None),
            (json!({"limit":0}), None),
            (json!({"offset":u64::MAX,"limit":3}), None),
        ] {
            assert_eq!(requested_lines(FileRead::Read, &args).as_deref(), expected);
        }
        let target = ReadTarget {
            tool: FileRead::Symbol,
            path: "src/文件.rs".into(),
            scope: "检查权限".into(),
        };
        for width in 0..30 {
            let shown = target.label(None, width);
            assert!(shown.width() <= width, "{width}: {shown}");
        }
    }

    #[test]
    fn read_headings_fold_at_directory_boundaries_and_fit_terminal_cells() {
        let path = "crates/client/src/settings/authorization/permissions.rs";
        assert_eq!(path_heading(path, 37), "crates/client/src/…/permissions.rs");
        for name in [
            path,
            "目录/子目录/示例/文件.rs",
            "cafe\u{301}/long_directory/🧑‍💻.rs",
            "no_parent",
        ] {
            for width in 0..name.width() + 1 {
                let shown = path_heading(name, width);
                assert!(shown.width() <= width, "{width}: {shown}");
                assert!(!shown.ends_with('\u{200d}'));
            }
        }
    }

    #[test]
    fn file_labels_skip_revisions_and_keep_complete_graphemes() {
        let a = "crates/client/src/settings/authorization/permissions.rs";
        let b = "crates/server/src/settings/authorization/permissions.rs";
        let c = "docs/settings/authorization/permissions.rs";
        let labels = FileLabels::new([a, b, a, c].into_iter());
        assert_eq!(labels.label(a, 28), "…/client/…/permissions.rs");
        assert_eq!(labels.label(b, 34), "crates/server/…/permissions.rs");
        assert_eq!(labels.label(c, 28), "docs/…/permissions.rs");
        assert_eq!(labels.label(a, a.width()), a);
        assert_eq!(labels.heading(a, 28), "…/client/…/permissions.rs");
        assert_eq!(labels.heading(b, 37), "crates/server/src/…/permissions.rs");
        let x = "crates/解析/src/settings/e\u{301}界界界界界界界.rs";
        let y = "crates/検索/src/settings/e\u{301}界界界界界界界.rs";
        let labels = FileLabels::new([x, y].into_iter());
        for width in 0..=x.width() {
            let shown = labels.label(x, width);
            assert!(shown.width() <= width, "{width}: {shown}");
            assert!(
                !shown.contains("e…") && !shown.contains("…\u{301}"),
                "{shown}"
            );
        }
    }

    fn texts(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn styled_wrap_keeps_joined_emoji_and_variation_selectors_whole() {
        for grapheme in ["👨‍👩‍👧‍👦", "☀️", "e\u{301}"] {
            let input = format!("{grapheme}X");
            let wrapped = wrap_styled_line(&Line::from(input.clone()), display_width(grapheme));
            assert_eq!(texts(&wrapped), vec![grapheme.to_string(), "X".to_string()]);
            assert_eq!(texts(&wrapped).concat(), input);
        }
    }

    #[test]
    fn styled_wrap_keeps_a_grapheme_crossing_style_boundaries_on_one_row() {
        let first = Style::default().fg(Color::Red);
        let rest = Style::default().fg(Color::Blue);
        let suffix = Style::default().fg(Color::Green);
        let mut line = Line::from(vec![
            Span::styled("👨‍", first),
            Span::styled("👩‍👧‍👦", rest),
            Span::styled("X", suffix),
        ])
        .style(Style::default().add_modifier(Modifier::BOLD));
        line.alignment = Some(Alignment::Right);
        let wrapped = wrap_styled_line(&line, 2);
        assert_eq!(texts(&wrapped), vec!["👨‍👩‍👧‍👦", "X"]);
        assert_eq!(wrapped[0].spans, vec![Span::styled("👨‍👩‍👧‍👦", first)]);
        assert_eq!(wrapped[1].spans, vec![Span::styled("X", suffix)]);
        for row in &wrapped {
            assert_eq!(row.style, line.style);
            assert_eq!(row.alignment, line.alignment);
        }
    }

    #[test]
    fn styled_graphemes_render_as_single_symbols_across_original_span_boundaries() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::widgets::{Paragraph, Widget};

        let line = Line::from(vec![
            Span::styled("👨‍", Style::default().fg(Color::Red)),
            Span::styled("👩‍👧‍👦", Style::default().fg(Color::Blue)),
            Span::styled("X", Style::default().fg(Color::Green)),
        ]);
        for width in [2, 8] {
            let wrapped = wrap_styled_line(&line, width);
            for row in &wrapped {
                let text = texts(std::slice::from_ref(row)).concat();
                assert_eq!(row.width(), display_width(&text));
            }
            let area = Rect::new(0, 0, width as u16, wrapped.len() as u16);
            let mut buffer = Buffer::empty(area);
            Paragraph::new(wrapped).render(area, &mut buffer);
            assert_eq!(buffer[(0, 0)].symbol(), "👨‍👩‍👧‍👦");
            assert_eq!(buffer[(0, 0)].fg, Color::Red);
            let suffix_position = if width == 2 { (0, 1) } else { (2, 0) };
            assert_eq!(buffer[suffix_position].symbol(), "X");
            assert_eq!(buffer[suffix_position].fg, Color::Green);
        }
        let normalized = normalize_styled_line(&line);
        assert_eq!(normalized.width(), 3);
        assert_eq!(
            normalized.spans[0],
            Span::styled("👨‍👩‍👧‍👦", Style::default().fg(Color::Red))
        );
    }

    #[test]
    fn styled_wrap_retains_whitespace_and_a_fitting_remainder() {
        let style = Style::default().fg(Color::Red);
        let line = Line::from(vec![
            Span::styled("aaaa ", style),
            Span::raw("bbbb cccc dddd"),
        ]);
        let wrapped = wrap_styled_line(&line, 10);
        assert_eq!(texts(&wrapped), vec!["aaaa bbbb ", "cccc dddd"]);
        assert_eq!(wrapped[0].spans[0], Span::styled("aaaa ", style));
        assert_eq!(texts(&wrapped).concat(), "aaaa bbbb cccc dddd");
    }

    #[test]
    fn styled_wrap_emits_indivisible_wide_graphemes_at_zero_and_narrow_widths() {
        for width in [0, 1] {
            let wrapped = wrap_styled_line(&Line::from("👨‍👩‍👧‍👦X"), width);
            assert_eq!(texts(&wrapped), vec!["👨‍👩‍👧‍👦", "X"]);
        }
        let empty = Line::from("");
        assert_eq!(wrap_styled_line(&empty, 0), vec![empty]);
    }
}
