use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, ScrollbarOrientation, ScrollbarState, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::tui::app::{
    AppState, ExecutionGroup, InlineToolSelection, ItemSelection, ToolActivity, ToolStatus,
    TranscriptItem, TranscriptPosition,
};
use crate::tui::event::{CommandOutputKind, Focus, View};
use crate::tui::keymap::bindings::Shortcut;
use crate::tui::theme;

const QUEUED_CANCEL_LABEL: &str = "Del";

#[derive(Debug, Clone, Copy)]
pub(super) struct TranscriptRenderOptions<'a> {
    project_root: &'a std::path::Path,
    restore_key: Option<Shortcut>,
    selected: ItemSelection,
    focused: bool,
    active_group_tool_selection: Option<&'a InlineToolSelection>,
    serenity_mode: bool,
    linear_output: bool,
    execution_group_expanded: bool,
    reasoning_active: bool,
    reasoning_duration: Option<std::time::Duration>,
    permission_command: Option<&'a str>,
    tick: u64,
}

pub(super) fn execution_group_expanded_for_item(app: &AppState, item: &TranscriptItem) -> bool {
    if app.modes.screen_reader_mode {
        return matches!(item, TranscriptItem::ExecutionGroup(_));
    }
    match item {
        TranscriptItem::ExecutionGroup(group) => app.execution_group_is_expanded(group.id),
        _ => false,
    }
}

pub(super) fn reasoning_is_active(app: &AppState, index: usize, item: &TranscriptItem) -> bool {
    matches!(item, TranscriptItem::ReasoningSummary { .. })
        && app.task_state.is_busy()
        && app.transcript.stamps()[index]
            .reasoning_duration()
            .is_none()
        && app.transcript.first_trailing_queued_index().checked_sub(1) == Some(index)
}

mod common;
mod diff_card;
mod edit_card;
mod hit_test;
mod layout;
mod markdown;
mod message;
mod question_outcome;
mod selection;
mod tool_card;

pub(crate) use common::tool_result_body;
pub(crate) use diff_card::{diff_header_line, diff_lines};
pub(crate) use hit_test::{ExecutionGroupRowHit, TranscriptHit, hit_at, position_at};
pub(crate) use layout::TranscriptLayoutCache;
pub(crate) use markdown::{md, md_bold, render_markdown};
pub(crate) use selection::{item_line_span, selection_text_for};

use common::*;
use layout::resolved_scroll;
use message::*;
use question_outcome::QuestionOutcomes;
use selection::item_selection_state;
use tool_card::pending_permission_command;
pub(crate) use tool_card::{compact_call, patch_target_paths, tool_duration};

pub fn render(f: &mut Frame, area: Rect, app: &AppState) {
    let content_width = area.width.saturating_sub(4).max(20) as usize;
    let viewport_height = transcript_viewport_height(area);
    let window = app
        .transcript_layout
        .view_window(app, content_width, viewport_height);

    let title = transcript_title(app);
    let block = theme::view_frame(title, matches!(app.focus, Focus::Transcript), app.view);
    let style = if matches!(app.focus, Focus::Transcript) {
        theme::input()
    } else {
        theme::panel()
    };

    let (scroll, max_scroll) = if window.total_rows == 0 {
        // Nothing visible (empty transcript or all items suppressed): the
        // welcome screen. Its lines are not card-padded to the content width,
        // so keep the legacy wrap-and-scroll Paragraph for this branch only.
        let text = empty_state(app, content_width);
        let text_rows = wrapped_rows_for_lines(&text, content_width);
        let max_scroll = text_rows.saturating_sub(viewport_height);
        let scroll = welcome_scroll(app, max_scroll);
        debug_assert!(text_rows <= u16::MAX as usize);
        let paragraph = Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .block(block)
            .style(style)
            .scroll((scroll.min(u16::MAX as usize) as u16, 0));
        f.render_widget(paragraph, area);
        (scroll, max_scroll)
    } else {
        // Cached lines are pre-wrapped to exactly `content_width` cells and
        // already sliced to the viewport, so the Paragraph needs neither
        // `wrap` nor `scroll` — painting is O(viewport), not O(session).
        let paragraph = Paragraph::new(window.lines).block(block).style(style);
        f.render_widget(paragraph, area);
        (window.scroll, window.max_scroll)
    };

    if max_scroll > 0 {
        let scrollbar_area = area.inner(Margin {
            vertical: 1,
            horizontal: 1,
        });
        let mut state = ScrollbarState::new(max_scroll + 1)
            .position(scroll)
            .viewport_content_length(viewport_height);
        let scrollbar = theme::scrollbar(ScrollbarOrientation::VerticalRight);
        f.render_stateful_widget(scrollbar, scrollbar_area, &mut state);
    }
}

fn transcript_title(app: &AppState) -> String {
    match app.view {
        View::Plan => "Chat".to_string(),
        View::Agent => app
            .current_session_title()
            .map(|title| {
                // Titles default to the raw first prompt; keep the frame title short.
                const MAX_TITLE: usize = 48;
                let title = title.lines().next().unwrap_or_default().trim();
                if title.chars().count() > MAX_TITLE {
                    let cut: String = title.chars().take(MAX_TITLE - 1).collect();
                    format!("Chat · {}…", cut.trim_end())
                } else {
                    format!("Chat · {title}")
                }
            })
            .unwrap_or_else(|| "Chat".to_string()),
    }
}

/// The floating "jump to latest" pill, shown only while the transcript is
/// scrolled up with content still below the fold. Returns the overlay rect and
/// its label so the renderer and the mouse hit-test share one source of truth
/// (mirrors [`crate::tui::view::header_context_chip_rect`]). `None` whenever
/// the reader is caught up — auto-following already pins the view to the
/// bottom, where the affordance would be pointless.
pub(crate) fn jump_to_bottom_pill(app: &AppState, area: Rect) -> Option<(Rect, String)> {
    if app.transcript_autoscroll_enabled() {
        return None;
    }
    let max_scroll = transcript_scroll_limit(app, area)?;
    if max_scroll == 0 || app.current_scroll() >= max_scroll {
        return None;
    }

    let count = app.unseen_message_count();
    let key = app
        .resources
        .keys
        .label(crate::tui::keymap::bindings::KeyAction::LatestMessage);
    let full = match count {
        0 => format!("↓ Jump to latest ({key})"),
        1 => format!("↓ 1 new message ({key})"),
        n => format!("↓ {n} new messages ({key})"),
    };
    if let Some(rect) = pill_rect(area, &full) {
        return Some((rect, full));
    }
    // Narrow chat panes (e.g. the plan view's chat column) can't fit the
    // labelled pill; fall back to a compact badge before giving up entirely.
    let compact = match count {
        0 => "↓ latest".to_string(),
        n => format!("↓ {n} new"),
    };
    pill_rect(area, &compact).map(|rect| (rect, compact))
}

/// Centered single-row rect for `label`, set into the transcript's bottom
/// border so it never hides a row of chat. `None` when the frame is too small
/// to host the pill.
fn pill_rect(area: Rect, label: &str) -> Option<Rect> {
    let pill_width = UnicodeWidthStr::width(label) as u16 + 2;
    let inner_width = area.width.saturating_sub(2);
    if area.height < 3 || inner_width < pill_width {
        return None;
    }
    Some(Rect {
        x: area.x + 1 + (inner_width - pill_width) / 2,
        y: area.bottom().saturating_sub(1),
        width: pill_width,
        height: 1,
    })
}

/// Draw the jump-to-latest pill as an overlay over the bottom of the
/// transcript. A no-op while the reader is caught up.
pub fn render_jump_to_bottom(f: &mut Frame, area: Rect, app: &AppState) {
    let Some((rect, label)) = jump_to_bottom_pill(app, area) else {
        return;
    };
    let (accent, _) = theme::view_accent(app.view);
    let style = Style::default()
        .fg(theme::palette().bg)
        .bg(accent)
        .add_modifier(Modifier::BOLD);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(format!(" {label} "), style))),
        rect,
    );
}

pub(crate) fn max_transcript_scroll(app: &AppState, area: Rect) -> usize {
    transcript_scroll_limit(app, area).unwrap_or_else(|| welcome_scroll_limit(app, area))
}

/// Keep welcome instructions at the top by default while allowing manual
/// scrolling. Once there are transcript rows, follow the newest message.
pub(crate) fn clamp_transcript_scroll(app: &mut AppState, area: Rect) -> usize {
    let height = transcript_viewport_height(area);
    app.scroll.transcript_page_rows = height.saturating_sub(2).clamp(1, i16::MAX as usize) as i16;
    let width = area.width.saturating_sub(4).max(20) as usize;
    if let Some((max_scroll, anchored)) = app.transcript_layout.scroll_bounds(app, width, height) {
        if let Some(row) = anchored {
            app.scroll.transcript_scroll = row;
        } else {
            app.clamp_current_scroll(max_scroll);
        }
        max_scroll
    } else {
        let max_scroll = welcome_scroll_limit(app, area);
        app.scroll.transcript_scroll = welcome_scroll(app, max_scroll);
        max_scroll
    }
}

fn transcript_scroll_limit(app: &AppState, area: Rect) -> Option<usize> {
    let content_width = area.width.saturating_sub(4).max(20) as usize;
    let rows = app.transcript_layout.total_rows(app, content_width);
    (rows > 0).then(|| rows.saturating_sub(transcript_viewport_height(area)))
}

fn welcome_scroll_limit(app: &AppState, area: Rect) -> usize {
    let content_width = area.width.saturating_sub(4).max(20) as usize;
    wrapped_rows_for_lines(&empty_state(app, content_width), content_width)
        .saturating_sub(transcript_viewport_height(area))
}

fn welcome_scroll(app: &AppState, max_scroll: usize) -> usize {
    if app.transcript_autoscroll_enabled() {
        0
    } else {
        app.current_scroll().min(max_scroll)
    }
}

/// Post-`Paragraph::wrap` row estimate for a single line. Only the welcome
/// screen and tests need this — cached transcript
/// lines are pre-wrapped to exactly the content width, so their row count is
/// simply `lines.len()`.
pub(super) fn wrapped_rows_for_line(line: &Line<'static>, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    let line_width = line
        .spans
        .iter()
        .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
        .sum::<usize>();
    if line_width <= width {
        1
    } else {
        line_width.div_ceil(width)
    }
}

/// Post-wrap row count for a slice of pre-wrap `Line`s, matching the
/// `Paragraph::wrap` the renderer applies. Hit-testing must walk items in
/// this same wrapped-row space or clicks drift once any line wraps.
pub(super) fn wrapped_rows_for_lines(lines: &[Line<'static>], width: usize) -> usize {
    lines
        .iter()
        .map(|line| wrapped_rows_for_line(line, width))
        .sum()
}

pub(super) fn transcript_viewport_height(area: Rect) -> usize {
    area.height.saturating_sub(2) as usize
}

/// The full transcript as rendered lines, served from the layout cache.
/// Test/compat surface: the golden rendering tests call this, which makes
/// them exercise the cache path for free. Production paints go through
/// [`TranscriptLayoutCache::view_window`] and never materialize the whole
/// transcript.
#[cfg(test)]
pub(super) fn transcript_lines(app: &AppState, width: usize) -> Vec<Line<'static>> {
    let lines = app.transcript_layout.all_lines(app, width);
    if lines.is_empty() {
        empty_state(app, width)
    } else {
        lines
    }
}

#[cfg(test)]
mod tests;
