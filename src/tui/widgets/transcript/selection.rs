use super::message::*;
use super::*;

/// `[start, end)` rows of `item_index`, read from the shared layout cache —
/// the same rows the renderer paints. (The pre-cache version re-rendered every
/// item with neutral options — no selection/focus/permission — whose row
/// counts could drift from the real render when e.g. an `· awaiting
/// permission` suffix pushed a tool line across a wrap boundary; reading the
/// cache makes focus-into-view land exactly.)
pub(crate) fn item_line_span(
    app: &AppState,
    area_width: u16,
    item_index: usize,
) -> Option<(usize, usize)> {
    if item_index >= app.transcript.len() {
        return None;
    }
    let content_width = area_width.saturating_sub(4).max(20) as usize;
    app.transcript_layout
        .item_row_span(app, content_width, item_index)
}

/// Per-item selection state for the renderer. Resolves the new
/// `(anchor, caret)` position pair into the three-way enum the
/// renderer cares about. Tool cards (B1) collapse partial ranges to
/// `Whole` so the one-liner stays item-granular.
pub(super) fn item_selection_state(
    app: &AppState,
    index: usize,
    content_width: usize,
) -> ItemSelection {
    use crate::tui::app::ItemSelection;
    let Some(selection) = app.transcript_selection else {
        return ItemSelection::None;
    };
    if !selection.contains_item(index) {
        return ItemSelection::None;
    }
    let (start, end) = selection.range();
    let item = match app.transcript.get(index) {
        Some(item) => item,
        None => return ItemSelection::None,
    };
    let selection_width = if app.modes.screen_reader_mode {
        content_width
    } else {
        content_width.saturating_sub(4).max(8)
    };
    let total = selection_graphemes(item, selection_width);

    if !crate::copy::is_text_item(item) {
        return ItemSelection::Whole;
    }
    if start == end {
        return ItemSelection::None;
    }
    if start.item == end.item {
        if start.grapheme == 0 && end.grapheme >= total {
            ItemSelection::Whole
        } else {
            ItemSelection::Range {
                start: start.grapheme.min(total),
                end: end.grapheme.min(total),
            }
        }
    } else if start.item == index {
        // First item of a multi-item selection: from start.grapheme to
        // the end of the body.
        let s = start.grapheme.min(total);
        if s == 0 {
            ItemSelection::Whole
        } else {
            ItemSelection::Range {
                start: s,
                end: total,
            }
        }
    } else if end.item == index {
        // Last item: from 0 to end.grapheme.
        let e = end.grapheme.min(total);
        if e >= total {
            ItemSelection::Whole
        } else {
            ItemSelection::Range { start: 0, end: e }
        }
    } else {
        // Bracketed middle item: paint whole.
        ItemSelection::Whole
    }
}

/// Cells between `area.x` and the first body glyph of a card: 1 frame border +
/// 1 frame padding (see [`crate::tui::theme::view_frame`]) + 2 for the `┃ ` card
/// rail (see [`card_line`](super::message::card_line)). Used to turn a click
/// column into a body-relative column.
const BODY_COL_OFFSET: u16 = 4;

pub(super) fn resolve_position_in_item(
    item: &TranscriptItem,
    item_index: usize,
    row_in_item: usize,
    column: u16,
    area: Rect,
    reasoning_preview: bool,
    linear_output: bool,
) -> TranscriptPosition {
    let content_width = area.width.saturating_sub(4).max(20) as usize;
    let inner_width = if linear_output {
        content_width
    } else {
        content_width.saturating_sub(4).max(8)
    };
    let body_col_offset = if linear_output { 2 } else { BODY_COL_OFFSET };
    if matches!(
        item,
        TranscriptItem::ToolActivity(_) | TranscriptItem::ExecutionGroup(_)
    ) {
        return TranscriptPosition {
            item: item_index,
            grapheme: usize::MAX,
            width: inner_width,
        };
    }
    if row_in_item <= 1 {
        // Spacer row (0) or title row (1): map to start of body.
        return TranscriptPosition {
            item: item_index,
            grapheme: 0,
            width: inner_width,
        };
    }
    let body = crate::copy::body_text_for(item);
    let body = if matches!(item, TranscriptItem::ReasoningSummary { .. }) {
        std::borrow::Cow::Owned(strip_html_comments(&body))
    } else {
        body
    };
    if reasoning_preview && matches!(item, TranscriptItem::ReasoningSummary { .. }) {
        let rows = folded_reasoning_preview(&body, inner_width).rows;
        if let Some((line, offset)) = rows.get(row_in_item.saturating_sub(2)) {
            let local_col =
                (column as i32 - area.x as i32 - body_col_offset as i32).max(0) as usize;
            return TranscriptPosition {
                item: item_index,
                grapheme: offset + cells_to_grapheme_index(line, local_col),
                width: inner_width,
            };
        }
        return TranscriptPosition {
            item: item_index,
            grapheme: selection_graphemes(item, inner_width),
            width: inner_width,
        };
    }
    // Walk lines (post-wrap). Each line is at most `inner_width` cells.
    // Item rows: 0=spacer, 1=title, 2+=body lines.
    let body_lines = render_markdown(&body, inner_width);
    let mut grapheme_offset = 0usize;
    let mut rendered_line_idx = 2usize; // spacer=0, title=1, body starts at 2
    for (line_index, md_line) in body_lines.iter().enumerate() {
        if line_index > 0 {
            // Rendered block lines are distinct visible lines. Count their
            // newline in the selection stream even though it occupies no
            // cell inside either line.
            grapheme_offset += 1;
        }
        let wrapped = wrap_card_line(md_line, inner_width);
        for sub in &wrapped {
            if rendered_line_idx == row_in_item {
                // Column offset of the click within the body text. The body
                // starts `BODY_COL_OFFSET` cells right of `area.x`: the frame
                // eats 1 border + 1 padding cell (see `view_frame`) and every
                // `card_line` prefixes a 2-cell `┃ ` rail. Subtract all four so
                // a click lands on the grapheme actually drawn under it.
                let local_col =
                    (column as i32 - area.x as i32 - body_col_offset as i32).max(0) as usize;
                let grapheme_in_sub = cells_to_grapheme_index(sub, local_col);
                return TranscriptPosition {
                    item: item_index,
                    grapheme: grapheme_offset + grapheme_in_sub,
                    width: inner_width,
                };
            }
            grapheme_offset += line_grapheme_count(sub);
            rendered_line_idx += 1;
        }
    }
    // Past the end of the body — clamp to the last grapheme.
    let total = selection_graphemes(item, inner_width);
    TranscriptPosition {
        item: item_index,
        grapheme: total,
        width: inner_width,
    }
}

/// Plain text represented by a transcript card's rendered Markdown. This is
/// the shared selection/copy coordinate space: formatting markers are absent,
/// while visible block boundaries remain newlines.
pub(crate) fn selection_text_for(item: &TranscriptItem, width: usize) -> String {
    let body = crate::copy::body_text_for(item);
    let body = if matches!(item, TranscriptItem::ReasoningSummary { .. }) {
        std::borrow::Cow::Owned(strip_html_comments(&body))
    } else {
        body
    };
    render_markdown(&body, width.max(8))
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn selection_graphemes(item: &TranscriptItem, width: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    selection_text_for(item, width).graphemes(true).count()
}

fn line_text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// Total grapheme count of the complete styled line.
pub(super) fn line_grapheme_count(line: &Line<'static>) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    line_text(line).graphemes(true).count()
}

/// Count complete graphemes through a terminal column, including clusters
/// crossing styled spans and emoji variation selectors.
pub(super) fn cells_to_grapheme_index(line: &Line<'static>, column: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let text = line_text(line);
    let mut cells = 0usize;
    let mut graphemes = 0usize;
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if cells + width > column {
            return graphemes;
        }
        cells += width;
        graphemes += 1;
        if cells >= column {
            return graphemes;
        }
    }
    graphemes
}

#[cfg(test)]
mod reasoning_preview_tests {
    use super::*;
    use unicode_segmentation::UnicodeSegmentation;

    #[test]
    fn cross_span_graphemes_share_counts_and_terminal_column_offsets() {
        let line = Line::from(vec![
            Span::raw("👨‍"),
            Span::styled("👩‍👧‍👦", Style::default().fg(Color::Red)),
            Span::raw("☀"),
            Span::styled("️X", Style::default().fg(Color::Blue)),
        ]);
        assert_eq!(line_grapheme_count(&line), 3);
        for (column, expected) in [(0, 0), (1, 0), (2, 1), (3, 1), (4, 2), (5, 3)] {
            assert_eq!(
                cells_to_grapheme_index(&line, column),
                expected,
                "column {column}"
            );
        }
    }

    #[test]
    fn reasoning_selection_ignores_provider_comment_placeholders() {
        let item = TranscriptItem::ReasoningSummary {
            text: "first <!-- hidden --> second".into(),
        };
        let area = Rect::new(0, 0, 80, 20);
        let position = resolve_position_in_item(&item, 0, 2, 11, area, false, false);
        let body = selection_text_for(&item, position.width);
        assert_eq!(
            body.graphemes(true)
                .skip(position.grapheme)
                .collect::<String>(),
            "second"
        );
    }

    #[test]
    fn visible_reasoning_click_maps_to_full_body_after_folding_and_wrapping() {
        let item = TranscriptItem::ReasoningSummary {
            text: "hidden beginning\n\nmore hidden context\n\nabcdefghijklmnopqrstuvwx\n\nvisible ending".into(),
        };
        let area = Rect::new(0, 0, 28, 20);
        let width = 20;
        let body = selection_text_for(&item, width);
        let rows = folded_reasoning_preview(&crate::copy::body_text_for(&item), width).rows;
        assert_eq!(rows.len(), 6);
        for (row, (line, expected_offset)) in rows.iter().enumerate() {
            let position = resolve_position_in_item(&item, 0, row + 2, 4, area, true, false);
            assert_eq!(position.grapheme, *expected_offset);
            let expected: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            let actual: String = body
                .graphemes(true)
                .skip(position.grapheme)
                .take(expected.graphemes(true).count())
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn linear_selection_uses_full_width_and_no_card_rail() {
        let item = TranscriptItem::ReasoningSummary {
            text: "abcdefghijklmnopqrstuvwx".into(),
        };
        let area = Rect::new(0, 0, 28, 20);
        let position = resolve_position_in_item(&item, 0, 2, 23, area, false, true);
        assert_eq!(position.width, 24);
        let body = selection_text_for(&item, position.width);
        assert_eq!(
            body.graphemes(true)
                .skip(position.grapheme)
                .collect::<String>(),
            "vwx"
        );
    }
}
