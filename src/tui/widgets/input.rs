use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::tui::app::{AppState, CompletionCandidate, CopyNoticeKind};
use crate::tui::event::Focus;
use crate::tui::text_bounds;
use crate::tui::theme;
use crate::tui::view;
use crate::tui::widgets::key_hints;

pub(crate) const PROMPT_WIDTH: u16 = 3;
const PROMPT: &str = " > ";
/// Replaces [`PROMPT`] while the draft is a `!` shell command.
const SHELL_PROMPT: &str = " $ ";
const CONTINUATION_PROMPT: &str = "   ";
const COMPLETION_VISIBLE_ROWS: u16 = 5;
/// The menu behind a lone `/` shows more, since people read it to choose. All
/// everyday commands fit, and a terminal of 24 rows has room for them.
const MENU_VISIBLE_ROWS: u16 = 16;
#[cfg(test)]
pub(crate) const COMPLETION_HEIGHT: u16 = COMPLETION_VISIBLE_ROWS + 2;

pub fn render(f: &mut Frame, area: Rect, footer_area: Rect, app: &AppState) {
    if area.height < 2 {
        return;
    }

    let shell = crate::tui::shell_draft::command(app.input()).is_some();
    let mut title = if shell { "Shell command" } else { "Input" }.to_string();
    let vim = app.composer.vim_mode();
    if let Some(mode) = vim.filter(|_| app.modal.is_none()) {
        title = format!("{title} · {}", mode.label());
    }
    let block = theme::frame(title.clone(), matches!(app.focus, Focus::Input));
    let inner = block.inner(area);

    let body_width = inner.width as usize;

    // Render against the chip-expanded display text (sentinels → `[Text N]`
    // labels) so wrapping and cursor math see pure ASCII where one grapheme is
    // one column; convert the buffer-space cursor/selection into display space.
    let display = app.composer.display();
    let display_cursor = display.to_display(app.composer.cursor);
    let selection = app
        .composer
        .selection_range()
        .map(|(s, e)| (display.to_display(s), display.to_display(e)));
    let content = if display.text.is_empty() {
        vec![placeholder_line(body_width, app)]
    } else {
        composer_lines(
            &display.text,
            body_width,
            selection,
            display_cursor,
            &display.chip_ranges,
        )
    };

    let total = content.len();
    let keep = total.min(body_visible_rows(area).max(1) as usize);
    let content_width = body_width.saturating_sub(PROMPT_WIDTH as usize).max(1);
    let start = compute_visible_start(
        &display.text,
        display_cursor,
        app.scroll.composer_scroll,
        app.scroll.composer_follow,
        total,
        keep,
        content_width,
    );
    let block = if total > keep {
        let end = start + keep;
        let hint = if area.width >= 42 && vim.is_none() {
            " · Esc clear draft"
        } else {
            ""
        };
        theme::frame(
            format!("{title} · {}–{end}/{total}{hint}", start + 1),
            matches!(app.focus, Focus::Input),
        )
    } else {
        block
    };
    f.render_widget(block, area);
    let mut visible: Vec<Line<'static>> = content.into_iter().skip(start).take(keep).collect();
    if let Some(line) = visible.first_mut()
        && let Some(prompt) = line.spans.first_mut()
    {
        prompt.content = if shell { SHELL_PROMPT } else { PROMPT }.into();
    }

    let input = Paragraph::new(visible).style(theme::input());
    f.render_widget(input, inner);

    if footer_area.height > 0 {
        let helper = Paragraph::new(meta_line(app, footer_area.width as usize));
        f.render_widget(helper, footer_area);
    }

    if let Some(popover_area) = active_completion_area(area, app) {
        let popover =
            render_completion_popover(app, popover_area.width as usize, popover_area.height);
        f.render_widget(Clear, popover_area);
        let hints = key_hints::text(
            if crate::tui::completion::is_command_menu(app.input()) {
                &[
                    ("Enter", "run"),
                    ("Up/Down", "move"),
                    ("Type", "to search all commands"),
                    ("Esc", "close"),
                ]
            } else {
                &[("Up/Down", "move"), ("Esc", "close")]
            },
            usize::from(popover_area.width.saturating_sub(4)),
        );
        let widget = Paragraph::new(popover)
            .block(
                theme::frame(completion_popover_title(app, popover_area), false)
                    .title_bottom(Line::styled(format!(" {hints} "), theme::dim())),
            )
            .style(theme::panel())
            .wrap(Wrap { trim: false });
        f.render_widget(widget, popover_area);
    }
}

/// How many completions show at once.
fn completion_rows(app: &AppState) -> u16 {
    if crate::tui::completion::is_command_menu(app.input()) {
        let total = u16::try_from(app.completion.candidates.len()).unwrap_or(u16::MAX);
        total.min(MENU_VISIBLE_ROWS)
    } else {
        COMPLETION_VISIBLE_ROWS
    }
}

fn completion_overlay_area(area: Rect, rows: u16) -> Rect {
    let height = (rows + 2).min(area.y);
    if height < 3 {
        return Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 0,
        };
    }

    Rect {
        x: area.x,
        y: area.y - height,
        width: area.width,
        height,
    }
}

pub(crate) fn active_completion_area(area: Rect, app: &AppState) -> Option<Rect> {
    if !app.completion.active || app.completion.candidates.is_empty() {
        return None;
    }
    let area = completion_overlay_area(area, completion_rows(app));
    (!area.is_empty()).then_some(area)
}

pub fn set_cursor(f: &mut Frame, area: Rect, app: &AppState) {
    if let Some(position) = composer_cursor_position(area, app) {
        f.set_cursor_position(position);
    }
}

fn composer_cursor_position(area: Rect, app: &AppState) -> Option<Position> {
    if !matches!(app.focus, Focus::Input) || area.width < 6 || area.height < 2 {
        return None;
    }

    let block = theme::frame("Input", true);
    let inner = block.inner(area);
    if inner.is_empty() {
        return None;
    }

    let prompt_width = PROMPT_WIDTH;
    let inner_x = inner.x;
    let inner_y = inner.y;

    if app.input().is_empty() {
        return Some(Position {
            x: inner_x + prompt_width,
            y: inner_y,
        });
    }

    let content_width = body_content_width(area) as usize;
    let display = app.composer.display();
    let cursor = display.to_display(app.composer.cursor);
    let total_visual_rows = composer_visual_row_count(&display.text, cursor, content_width);
    let body_visible = body_visible_rows(area) as usize;
    let visible_lines = total_visual_rows.min(body_visible.max(1));

    let (row, col) = composer_cursor_row_col(&display.text, cursor, content_width);
    let start = compute_visible_start(
        &display.text,
        cursor,
        app.scroll.composer_scroll,
        app.scroll.composer_follow,
        total_visual_rows,
        visible_lines.max(1),
        content_width,
    );
    if row < start || row >= start + visible_lines {
        return None;
    }
    let display_row = row.saturating_sub(start);
    let col = col.min(content_width) as u16;
    Some(Position {
        x: inner_x + prompt_width + col,
        y: inner_y + display_row as u16,
    })
}

fn placeholder_line(width: usize, app: &AppState) -> Line<'static> {
    let hint = match app.view {
        crate::tui::event::View::Agent => "Ask the agent to inspect, edit, test, or explain...",
        // Only a finished draft can be started, and only then `go` does it.
        crate::tui::event::View::Plan
            if app.plan_run.split_goal
                && app.plan_run.pending_safe_plan_start_confirmation
                && !app.plan.is_empty() =>
        {
            if app.plan.validate_parallel_tasks().is_ok() {
                "Type go to start the tasks in parallel, or say what to change..."
            } else {
                "Type /start for one agent, or say how to split the work..."
            }
        }
        crate::tui::event::View::Plan => {
            "Describe the task — the planner drafts it on the canvas..."
        }
    };
    Line::from(vec![
        Span::styled(
            PROMPT,
            theme::block(theme::palette().border_active, theme::palette().panel_dark),
        ),
        Span::styled(
            fill(
                &fit_placeholder(hint, width.saturating_sub(PROMPT_WIDTH as usize)),
                width,
            ),
            theme::composer_placeholder(),
        ),
    ])
}

/// The placeholder cut at a word boundary with `…` when the composer is too
/// narrow, instead of clipped mid-word by the frame.
fn fit_placeholder(hint: &str, width: usize) -> String {
    if hint.chars().count() <= width {
        return hint.to_string();
    }
    let budget = width.saturating_sub(1);
    let mut out = String::new();
    for word in hint.split(' ') {
        let candidate = if out.is_empty() {
            word.to_string()
        } else {
            format!("{out} {word}")
        };
        if candidate.chars().count() > budget {
            break;
        }
        out = candidate;
    }
    let out = out.trim_end_matches([',', '—', ' ']).to_string();
    if out.is_empty() {
        return hint.chars().take(budget).collect::<String>() + "…";
    }
    out + "…"
}

fn composer_lines(
    text: &str,
    width: usize,
    selection: Option<(usize, usize)>,
    cursor: usize,
    chip_ranges: &[(usize, usize)],
) -> Vec<Line<'static>> {
    let content_width = width.saturating_sub(PROMPT_WIDTH as usize).max(1);
    let text_graphemes: Vec<&str> = text.graphemes(true).collect();
    composer_visual_rows(text, cursor, content_width)
        .into_iter()
        .map(|row| {
            let chunk = &text_graphemes[row.start..row.painted_end(content_width)];
            let prompt = if row.line_index == 0 && row.first_in_logical {
                PROMPT
            } else {
                CONTINUATION_PROMPT
            };
            let span_style = theme::block(theme::palette().text, theme::palette().panel_dark);
            // Row-relative selection and chip ranges, so span painting can work
            // in local (0-based) coordinates.
            let row_selection = selection.map(|(s, e)| {
                (
                    s.max(row.start).saturating_sub(row.start),
                    e.min(row.end).saturating_sub(row.start),
                )
            });
            let row_chips: Vec<(usize, usize)> = chip_ranges
                .iter()
                .filter_map(|&(s, e)| {
                    let start = s.max(row.start);
                    let end = e.min(row.end);
                    (start < end).then(|| (start - row.start, end - row.start))
                })
                .collect();
            let text_spans =
                build_composer_line_spans(chunk, row_selection, &row_chips, span_style);
            let mut spans = vec![Span::styled(
                prompt.to_string(),
                theme::block(theme::palette().border_active, theme::palette().panel_dark),
            )];
            spans.extend(text_spans);
            Line::from(spans)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ComposerVisualRow {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) line_index: usize,
    pub(crate) first_in_logical: bool,
}

impl ComposerVisualRow {
    /// Where painting stops. A space that did not fit stays on the row it
    /// ends, past the last column, so the next row starts with its word.
    pub(crate) fn painted_end(self, content_width: usize) -> usize {
        self.end.min(self.start + content_width.max(1))
    }
}

/// End of the visual row that starts at `start`: after the last space that
/// fits, or mid-word when the word alone is wider than the row.
fn wrapped_row_end(line: &[&str], start: usize, content_width: usize) -> usize {
    let is_space = |grapheme: &&str| grapheme.chars().all(char::is_whitespace);
    let limit = start + content_width;
    let Some(overflow) = line.get(limit) else {
        return line.len();
    };
    if is_space(overflow) {
        return limit + 1;
    }
    let row = &line[start..limit];
    match row.iter().rposition(is_space) {
        // Breaking after nothing but indentation would leave a blank row.
        Some(space) if !row[..space].iter().all(is_space) => start + space + 1,
        _ => limit,
    }
}

pub(crate) fn composer_visual_rows(
    text: &str,
    cursor: usize,
    content_width: usize,
) -> Vec<ComposerVisualRow> {
    let content_width = content_width.max(1);
    let text_len = text_bounds::grapheme_count(text);
    let cursor = cursor.min(text_len);
    let mut rows = Vec::new();
    let mut line_start = 0usize;

    for (line_index, raw) in text.split('\n').enumerate() {
        let line: Vec<&str> = raw.graphemes(true).collect();
        let mut start = 0;
        loop {
            let end = wrapped_row_end(&line, start, content_width);
            rows.push(ComposerVisualRow {
                start: line_start + start,
                end: line_start + end,
                line_index,
                first_in_logical: start == 0,
            });
            if end == line.len() {
                break;
            }
            start = end;
        }
        line_start += line.len() + 1;
    }

    // A full last row leaves no cell for the cursor, so it gets a row below.
    if let Some(last) = rows.last().copied()
        && cursor == text_len
        && last.end - last.start >= content_width
    {
        rows.push(ComposerVisualRow {
            start: last.end,
            end: last.end,
            line_index: last.line_index,
            first_in_logical: false,
        });
    }

    rows
}

pub(crate) fn composer_visual_row_count(text: &str, cursor: usize, content_width: usize) -> usize {
    composer_visual_rows(text, cursor, content_width).len()
}

pub(crate) fn composer_cursor_row_col(
    text: &str,
    cursor: usize,
    content_width: usize,
) -> (usize, usize) {
    let content_width = content_width.max(1);
    let text_len = text_bounds::grapheme_count(text);
    let cursor = cursor.min(text_len);
    let rows = composer_visual_rows(text, cursor, content_width);

    if let Some((idx, _)) = rows.iter().enumerate().find(|(_, row)| row.start == cursor) {
        return (idx, 0);
    }

    for (idx, row) in rows.iter().enumerate() {
        if row.start < cursor && cursor < row.end {
            return (idx, cursor - row.start);
        }
        if cursor == row.end {
            let col = row.end.saturating_sub(row.start);
            if col >= content_width && idx + 1 < rows.len() {
                return (idx + 1, 0);
            }
            return (idx, col);
        }
    }

    (0, 0)
}

/// Paint a visual row, grouping consecutive graphemes that share a style.
/// Each grapheme is classified as selected, part of a chip label, or plain
/// text; selection wins where it overlaps a chip.
fn build_composer_line_spans(
    chunk: &[&str],
    selection: Option<(usize, usize)>,
    chip_ranges: &[(usize, usize)],
    base_style: Style,
) -> Vec<Span<'static>> {
    let style_at = |i: usize| -> Style {
        if selection.is_some_and(|(s, e)| i >= s && i < e) {
            theme::selection_block(theme::palette().text)
        } else if chip_ranges.iter().any(|&(s, e)| i >= s && i < e) {
            theme::composer_chip()
        } else {
            base_style
        }
    };

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buffer = String::new();
    let mut current: Option<Style> = None;

    for (i, ch) in chunk.iter().enumerate() {
        let style = style_at(i);
        if let Some(previous) = current.filter(|c| *c != style)
            && !buffer.is_empty()
        {
            spans.push(Span::styled(std::mem::take(&mut buffer), previous));
        }
        current = Some(style);
        buffer.push_str(ch);
    }
    if !buffer.is_empty() {
        spans.push(Span::styled(buffer, current.unwrap_or(base_style)));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base_style));
    }
    spans
}

fn composer_visual_row(text: &str, cursor: usize, content_width: usize) -> usize {
    composer_cursor_row_col(text, cursor, content_width).0
}

/// Pick the top visual row of the composer viewport. When the user hasn't
/// scrolled away from the cursor (`follow`) the cursor row is forced into
/// the visible window; otherwise the manual `scroll` offset is used,
/// clamped to the valid range.
pub(crate) fn compute_visible_start(
    text: &str,
    cursor: usize,
    scroll: u16,
    follow: bool,
    total: usize,
    keep: usize,
    content_width: usize,
) -> usize {
    if total <= keep {
        return 0;
    }
    let max = total - keep;
    if follow {
        let cursor_row = composer_visual_row(text, cursor, content_width);
        cursor_row.saturating_sub(keep - 1).min(max)
    } else {
        (scroll as usize).min(max)
    }
}

/// How many visual rows the framed composer can show.
pub(crate) fn body_visible_rows(area: Rect) -> u16 {
    theme::frame("Input", true).inner(area).height
}

/// Text content width inside the body, derived from the outer input
/// region. Uses the same framed inner width as `render`, then subtracts
/// the prompt prefix so cursor/scroll math matches rendered wrapping.
pub(crate) fn body_content_width(area: Rect) -> u16 {
    theme::frame("Input", true)
        .inner(area)
        .width
        .saturating_sub(PROMPT_WIDTH)
        .max(1)
}

/// Whether the draft overflows the composer body in `area`, so wheel and
/// page keys over it page the draft rather than the transcript. Counts rows
/// against the chip-expanded display text, like the renderer.
pub(crate) fn composer_overflows(app: &AppState, area: Rect) -> bool {
    draft_rows(app, area) > body_visible_rows(area) as usize
}

/// Visual rows the whole draft takes at the width of `area`.
pub(crate) fn draft_rows(app: &AppState, area: Rect) -> usize {
    let display = app.composer.display();
    composer_visual_row_count(
        &display.text,
        display.to_display(app.composer.cursor),
        body_content_width(area) as usize,
    )
}

fn push_sep(spans: &mut Vec<Span<'static>>, sep: &'static str) {
    spans.push(Span::styled(sep.to_string(), theme::composer_meta()));
}

/// Compact meta-line summary of the composer's paste chips, e.g.
/// `· [Text 1: 52 lines] [Image 1] 24KB`, capped so a burst of pastes can't
/// flood the line. Empty when there are no chips. Text labels already carry
/// their line count, so only images append a size detail.
fn composer_chip_meta_spans(app: &AppState) -> Vec<Span<'static>> {
    use crate::tui::app::ChipPayload;
    const SHOWN: usize = 3;

    let chips = &app.composer.chips;
    if chips.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    push_sep(&mut spans, " · ");
    for (i, chip) in chips.iter().take(SHOWN).enumerate() {
        if i > 0 {
            spans.push(Span::styled(" ".to_string(), theme::composer_meta()));
        }
        let detail = match &chip.payload {
            ChipPayload::Text(_) | ChipPayload::Reference { .. } => chip.label.clone(),
            ChipPayload::Image { byte_len, .. } => {
                format!("{} {}KB", chip.label, byte_len.div_ceil(1024).max(1))
            }
        };
        spans.push(Span::styled(detail, theme::composer_chip()));
    }
    let extra = chips.len().saturating_sub(SHOWN);
    if extra > 0 {
        spans.push(Span::styled(format!(" +{extra}"), theme::composer_meta()));
    }
    spans
}

pub(crate) fn meta_line(app: &AppState, width: usize) -> Line<'static> {
    if let Some((text, style)) = composer_notice(app) {
        let mut spans = vec![Span::styled("  ".to_string(), theme::composer_meta())];
        spans.extend(view::status_dot_spans(app));
        spans.push(Span::styled("  ".to_string(), theme::composer_meta()));
        spans.push(Span::styled(text, style));
        // A short notice must not take away the way back to a question.
        const REOPEN: &str = " · /questions";
        if app.modal_ui.hidden_questions.is_empty() || app.modal.is_some() {
            truncate_spans(&mut spans, width);
        } else {
            truncate_spans(&mut spans, width.saturating_sub(REOPEN.width()));
            spans.push(Span::styled(REOPEN, theme::body(theme::palette().todo)));
        }
        return Line::from(spans);
    }

    let mut left = persona_spans(app);
    append_model_meta(&mut left, app);
    let mut right = meta_hints(app, width);
    let idle = app.modal.is_none()
        && !app.task_state.is_busy()
        && app.modal_ui.hidden_questions.is_empty()
        && right.is_empty();
    let policy_width = (app.modal.is_some() || (idle && app.sandbox.is_some())).then_some(width);
    append_mode_meta(&mut left, app, policy_width);
    if idle {
        use crate::tui::keymap::bindings::KeyAction;
        const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
        let used = spans_width(&left) + VERSION.width();
        if app.sandbox.is_none() || used + 2 <= width {
            let keys = &app.resources.keys;
            let shortcuts = format!(
                "{} find   {} work   ",
                keys.label(KeyAction::Find),
                keys.label(KeyAction::Work)
            );
            if used + shortcuts.width() + 6 <= width {
                right.push(Span::styled(shortcuts, theme::body(theme::palette().path)));
            }
            right.push(Span::styled(VERSION, theme::composer_meta()));
        }
    }
    let right_used = spans_width(&right);
    if right_used >= width {
        truncate_spans(&mut right, width);
        return Line::from(right);
    }

    let left_budget = if right_used == 0 {
        width
    } else {
        width.saturating_sub(right_used + 2)
    };
    truncate_spans(&mut left, left_budget);
    let left_used = spans_width(&left);
    left.push(Span::styled(
        " ".repeat(width.saturating_sub(left_used + right_used)),
        theme::composer_meta(),
    ));
    left.extend(right);
    Line::from(left)
}
fn composer_notice(app: &AppState) -> Option<(String, Style)> {
    // A transient notice (the Ctrl+C exit prompt or a clipboard confirmation)
    // takes over the whole meta line: the standing context and the keybind
    // hints are momentarily irrelevant, and collapsing to just the status dot
    // plus the message keeps the line from overflowing instead of stacking the
    // notice on top of a full line. The shutdown prompt wins over a copy
    // notice — it is the more time-sensitive of the two.
    // Precedence: the time-sensitive shutdown prompt wins, then the actionable
    // session hint, then a copy notice, then the low-key resume toast. All are
    // ephemeral — none of these are transcript rows.
    app.notices
        .shutdown
        .as_ref()
        .map(|text| {
            (
                text.clone(),
                theme::body(theme::palette().edit).add_modifier(Modifier::BOLD),
            )
        })
        .or_else(|| {
            app.notices
                .session_hint
                .as_ref()
                .map(|hint| (hint.text.clone(), theme::body(theme::palette().todo)))
        })
        .or_else(|| {
            app.notices.copy.as_ref().map(|n| {
                let style = match n.kind {
                    CopyNoticeKind::Status => theme::body(theme::palette().success),
                    CopyNoticeKind::Error => theme::body(theme::palette().error),
                };
                (n.text.clone(), style)
            })
        })
        .or_else(|| {
            app.notices
                .session_toast
                .as_ref()
                .map(|toast| (toast.text.clone(), theme::body(theme::palette().muted)))
        })
}
fn persona_spans(app: &AppState) -> Vec<Span<'static>> {
    let view = app.view;
    // Left: status dot (spinner when busy, ● when idle), then the agent that
    // receives the prompt and the model it runs on. The dot is a bare glyph
    // colored from the palette so it reads as the status without a pill
    // background.
    // Per-persona accent + label: the active persona's declared color/name
    // (built-in or custom), falling back to the view accent when unset.
    let accent = app
        .persona_color_spec()
        .and_then(|spec| theme::persona_color(&spec))
        .unwrap_or_else(|| theme::view_accent(view).0);
    let agent = app.persona_label();
    let mut left = vec![Span::styled("  ".to_string(), theme::composer_meta())];
    left.extend(view::status_dot_spans(app));
    left.push(Span::styled(" ".to_string(), theme::composer_meta()));
    // A run keeps its dispatch-time persona even when the user switches
    // mid-flight (peeking at the plan never cancels work), so surface the
    // pending switch as `Running → Selected`: the run still executes as
    // `Running`; `Selected` applies when it finishes or is interrupted.
    let pending_switch = app
        .persona
        .running_persona
        .as_ref()
        .filter(|running| **running != app.persona.active_persona);
    if let Some(running) = pending_switch {
        let running_accent = app
            .persona_color_spec_for(running)
            .and_then(|spec| theme::persona_color(&spec))
            .unwrap_or_else(|| theme::view_accent(view).0);
        left.push(Span::styled(
            AppState::persona_label_for(running),
            theme::composer_meta()
                .fg(running_accent)
                .add_modifier(Modifier::BOLD),
        ));
        left.push(Span::styled(" → ".to_string(), theme::dim()));
    }
    left.push(Span::styled(
        agent,
        theme::composer_meta()
            .fg(accent)
            .add_modifier(Modifier::BOLD),
    ));
    push_sep(&mut left, " · ");
    left
}
fn append_model_meta(left: &mut Vec<Span<'static>>, app: &AppState) {
    if app.active_provider_needs_authorization() {
        // Keep the warning ahead of the model name so it survives truncation.
        left.push(Span::styled(
            view::UNAUTHORIZED_MODEL_LABEL,
            theme::body(theme::palette().todo),
        ));
    }
    if !app.model.is_empty() {
        if app.active_provider_needs_authorization() {
            push_sep(left, " · ");
        }
        left.push(Span::styled(
            crate::tui::pickers::short_model_label(&app.model).to_string(),
            theme::composer_meta().add_modifier(Modifier::BOLD),
        ));
    }
    if app.resources.mcp_loading > 0 {
        left.push(view::mcp_loading_span(app));
    }
    // What the run is doing right now ("Calling model", "Running bash"):
    // the spinner alone can't tell a slow model from a stuck tool, and the
    // answer text only appears once the response is complete.
    if !app.modal_ui.hidden_questions.is_empty() && app.modal.is_none() {
        push_sep(left, " · ");
        left.push(Span::styled(
            "Waiting for you · /questions",
            theme::body(theme::palette().todo),
        ));
    } else if app.task_state.is_busy()
        && app.notices.shutdown.is_none()
        && let Some(phase) = view::run_phase(app).map(str::trim)
        && !phase.is_empty()
    {
        push_sep(left, " · ");
        left.push(Span::styled(view::truncate_phase(phase, 32), theme::dim()));
    }
    // Reasoning is only worth a token when it deviates from the model default —
    // attach it to the model so a terse value like `thinking` has context.
    if app.reasoning != crate::provider::ReasoningSelection::Default {
        left.push(Span::styled(
            format!(" ({})", reasoning_meta_label(app.reasoning)),
            theme::dim(),
        ));
    }
}
fn append_mode_meta(left: &mut Vec<Span<'static>>, app: &AppState, policy_width: Option<usize>) {
    if app.modes.smol_mode {
        push_sep(left, " · ");
        left.push(view::smol_marker_span());
    }
    if app.modes.pure_mode {
        push_sep(left, " · ");
        left.push(view::pure_marker_span());
    }
    if app.modes.serenity_mode {
        push_sep(left, " · ");
        left.push(view::serenity_marker_span());
    }
    // Copy mode: capture is released, so flag that in-app mouse is off.
    if !app.modes.mouse_capture {
        push_sep(left, " · ");
        left.push(view::select_mode_marker_span());
    }
    let mut approval = view::approval_marker_span(app);
    let mut sandbox = app.sandbox.as_ref().map(view::sandbox_marker_span);
    let mut separator = " · ";
    if let Some(width) = policy_width {
        // Keep the effective policy ahead of the model name in an idle
        // session or a review. A contextual action still owns the right edge.
        if let Some(status) = &mut sandbox {
            let mut required = approval.width() + separator.width() + status.width();
            if required > width {
                approval.content.to_mut().retain(|ch| ch != ' ');
                required = approval.width() + separator.width() + status.width();
            }
            if required > width {
                separator = " ";
                // With partial confinement, the Bash fallback and network
                // limit can fill all 40 columns even without the backend name.
                if approval.width() + separator.width() + status.width() > width
                    && let Some((_, limit)) = status.content.split_once(' ')
                {
                    status.content = limit.to_owned().into();
                }
            }
        }
        let policy = approval.width()
            + sandbox
                .as_ref()
                .map_or(0, |span| span.width() + separator.width());
        truncate_spans(left, width.saturating_sub(policy + 3));
    }
    if !left.is_empty() {
        push_sep(left, " · ");
    }
    left.push(approval);
    if let Some(sandbox) = sandbox {
        push_sep(left, separator);
        left.push(sandbox);
    }
    left.extend(composer_chip_meta_spans(app));

    if app.queue.pending_peer_inbox > 0 {
        // Parked peer messages waiting for the next turn (peers). Blue to match
        // the peer conversation lane; self-heals to 0 once a turn drains them.
        push_sep(left, "  |  ");
        left.push(Span::styled(
            format!("⇄ peers waiting: {}", app.queue.pending_peer_inbox),
            Style::default().fg(theme::palette().peer),
        ));
    }
}
fn meta_hints(app: &AppState, width: usize) -> Vec<Span<'static>> {
    use crate::tui::keymap::bindings::KeyAction;
    // The modal owns Enter and Esc while it is open.
    if app.modal.is_some() {
        return Vec::new();
    }
    // Right: contextual key hints. Kept terse — the full list is `/keys`. The
    // Tab/Shift+Tab hints live on the main screen, so the default state here just
    // shows the running build; only the transient copy/completion states add keys.
    let keys = &app.resources.keys;
    let (preview, edit, model, steer);
    // In Vim's insert mode the first Esc only leaves that mode.
    let esc = if app.focus == Focus::Input
        && app.composer.vim_mode() == Some(crate::tui::app::VimMode::Insert)
    {
        "Esc Esc"
    } else {
        "Esc"
    };
    let shell_draft = crate::tui::shell_draft::command(app.input()).is_some();
    // A `!` draft waits for the current work; it is never queued.
    let queues = app.focus == Focus::Input && !shell_draft;
    let hints: Vec<(&str, &str)> = if app.has_copyable_selection() {
        vec![("/copy", "row"), ("Esc", "clear")]
    } else if matches!(app.task_state, crate::tui::event::TaskState::Running) {
        // Ctrl+C was the one way to stop a run with no on-screen hint.
        let mut hints = vec![("Ctrl+C", "stop")];
        if queues {
            hints.push(("Enter", "queue"));
        }
        if app.focus == Focus::Input && !app.composer.chips.is_empty() {
            preview = keys.label(KeyAction::PreviewPaste);
            hints.push((&preview, "preview"));
        }
        if app.focus == Focus::Plan {
            hints.push(("Esc", "input"));
        }
        if matches!(app.focus, Focus::Input | Focus::Transcript)
            && app.last_queued_input().is_some()
        {
            let count = app.queue.queued_inputs.len();
            steer = if width >= 68 {
                format!("steer {count} · interrupt & send")
            } else {
                format!("steer {count}")
            };
            hints.push((esc, &steer));
        }
        hints
    } else if matches!(app.task_state, crate::tui::event::TaskState::Shell) {
        let mut hints = Vec::new();
        if matches!(app.focus, Focus::Input | Focus::Transcript) {
            hints.push((esc, "stop command"));
        } else {
            hints.push(("Ctrl+C", "stop command"));
        }
        if queues {
            hints.push(("Enter", "queue"));
        }
        hints
    } else if shell_draft {
        vec![("Enter", "run in shell")]
    } else if !app.composer.chips.is_empty() {
        preview = keys.label(KeyAction::PreviewPaste);
        vec![(&preview, "preview")]
    } else if app.activity.rejected.is_some() {
        edit = keys.label(KeyAction::EditRejected);
        model = keys.label(KeyAction::ChooseModel);
        vec![(&edit, "edit & retry"), (&model, "model")]
    } else if app.active_provider_needs_authorization() {
        // Leave the warning readable on short lines. Prefer an already
        // connected provider when one can be selected immediately.
        if app
            .choices
            .provider_choices
            .iter()
            .any(|entry| entry.authorized)
        {
            vec![("/model", "")]
        } else {
            vec![("/authorize", "")]
        }
    } else {
        // A self-update notice is actionable. The ordinary build tag
        // gets only the space left after the policy labels.
        let Some(update) = app.notices.update.as_deref() else {
            return Vec::new();
        };
        return vec![Span::styled(update.to_owned(), theme::composer_meta())];
    };
    key_hints::line(
        &hints,
        width,
        theme::composer_meta().add_modifier(Modifier::BOLD),
        theme::composer_meta(),
    )
    .spans
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

const MIN_TRUNCATED_CELLS: usize = 3;

fn truncate_spans(spans: &mut Vec<Span<'static>>, width: usize) {
    let mut remaining = width;
    spans.retain_mut(|span| {
        if remaining == 0 {
            return false;
        }
        let span_width = UnicodeWidthStr::width(span.content.as_ref());
        if span_width > remaining {
            // Keep a cell for `…` so a cut word reads as cut, not as a typo.
            let budget = remaining - 1;
            let mut used = 0;
            let mut truncated = span
                .content
                .graphemes(true)
                .take_while(|grapheme| {
                    let next = used + UnicodeWidthStr::width(*grapheme);
                    if next > budget {
                        return false;
                    }
                    used = next;
                    true
                })
                .collect::<String>();
            remaining = 0;
            // A one- or two-cell stub ("b…") says nothing; drop the item.
            if used < MIN_TRUNCATED_CELLS {
                return false;
            }
            truncated.push('…');
            span.content = truncated.into();
        } else {
            remaining = remaining.saturating_sub(span_width);
        }
        true
    });
    // Never end on a bare separator once the item after it was cut.
    while spans
        .last()
        .is_some_and(|span| matches!(span.content.trim(), "" | "·" | "→"))
    {
        spans.pop();
    }
}

fn reasoning_meta_label(reasoning: crate::provider::ReasoningSelection) -> &'static str {
    match reasoning {
        crate::provider::ReasoningSelection::On => "thinking",
        other => other.as_str(),
    }
}

fn fill(text: &str, width: usize) -> String {
    let mut value: String = text.chars().take(width).collect();
    let len = value.chars().count();
    if len < width {
        value.push_str(&" ".repeat(width - len));
    }
    value
}

/// The popover frame title, extended with a `cursor/total` position when the
/// candidate list is longer than the visible window so scrolling is evident.
/// A capped list keeps a trailing `+` so the counter never reads as the whole
/// match set.
fn completion_popover_title(app: &AppState, area: Rect) -> String {
    let total = app.completion.candidates.len();
    let visible = area.height.saturating_sub(2).min(completion_rows(app)) as usize;
    if total > visible {
        let more = if app.completion.hidden > 0 { "+" } else { "" };
        format!(
            "Tab to accept · {}/{total}{more}",
            app.completion.cursor + 1
        )
    } else {
        "Tab to accept".to_string()
    }
}

fn render_completion_popover(app: &AppState, width: usize, height: u16) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_lines = height.saturating_sub(2).min(completion_rows(app)) as usize;
    let candidates = &app.completion.candidates;
    let cursor = app.completion.cursor;
    let total = candidates.len();
    if total == 0 {
        return vec![Line::from(Span::styled(
            "No completions".to_string(),
            theme::dim(),
        ))];
    }
    let start = cursor.saturating_sub(max_lines.saturating_sub(1));
    let end = (start + max_lines).min(total);
    let rows: Vec<(usize, String, String)> = candidates
        .iter()
        .enumerate()
        .take(end)
        .skip(start)
        .map(|(idx, candidate)| {
            let (label, detail) = match candidate {
                CompletionCandidate::Command { label, description } => {
                    (label.clone(), description.clone())
                }
                CompletionCandidate::Provider { display, id } => {
                    (display.clone(), format!("provider · {id}"))
                }
                CompletionCandidate::Model {
                    provider_id,
                    model,
                    replacement: _,
                    pricing,
                } => (model.clone(), format!("{provider_id} · {pricing}")),
                CompletionCandidate::Argument { label, detail, .. } => {
                    (label.clone(), detail.clone())
                }
                CompletionCandidate::Path { path, kind } => {
                    let label = if matches!(kind, crate::tui::path_search::PathKind::Directory)
                        && !path.ends_with('/')
                    {
                        format!("{path}/")
                    } else {
                        path.clone()
                    };
                    let detail = match kind {
                        crate::tui::path_search::PathKind::File => "file",
                        crate::tui::path_search::PathKind::Directory => "directory",
                    };
                    (label, detail.to_string())
                }
            };
            (idx, label, detail)
        })
        .collect();
    let inner_width = theme::frame("", false)
        .inner(Rect::new(0, 0, width as u16, 3))
        .width as usize;
    let marker_width = 2usize;
    let gap_width = 2usize;
    let max_label_width = inner_width.saturating_sub(marker_width + gap_width + 8);
    let label_width = rows
        .iter()
        .map(|(_, label, _)| label.chars().count())
        .max()
        .unwrap_or(0)
        .min(max_label_width);

    for (idx, label, detail) in rows {
        let marker = if idx == cursor { "> " } else { "  " };
        let label_text = fill(&label, label_width);
        let mut row = vec![
            Span::styled(marker, theme::muted()),
            Span::styled(label_text, theme::body(theme::palette().text)),
            Span::styled("  ", theme::dim()),
            Span::styled(detail, theme::dim()),
        ];
        // One row per candidate: a wrapped description would push the last
        // candidates out of the list.
        truncate_spans(&mut row, inner_width);
        lines.push(Line::from(row));
    }
    lines
}

pub fn composer_position_at(
    area: Rect,
    text: &str,
    cursor: usize,
    scroll: u16,
    follow: bool,
    mouse_col: u16,
    mouse_row: u16,
) -> Option<usize> {
    if area.width < 6 || area.height < 2 {
        return None;
    }
    let block = theme::frame("Input", true);
    let inner = block.inner(area);
    if inner.is_empty() {
        return None;
    }

    let body_height = inner.height;
    if body_height == 0 {
        return None;
    }

    let row_in_body = (mouse_row as i32 - inner.y as i32).max(0) as usize;
    if row_in_body >= body_height as usize {
        return None;
    }

    let col_in_text = (mouse_col as i32 - inner.x as i32 - PROMPT_WIDTH as i32).max(0) as usize;

    let content_width = body_content_width(area) as usize;
    let rows = composer_visual_rows(text, cursor, content_width);
    let total_lines = rows.len();
    let body_visible = body_visible_rows(area) as usize;
    let visible_lines = total_lines.min(body_visible.max(1));

    let start = compute_visible_start(
        text,
        cursor,
        scroll,
        follow,
        total_lines,
        visible_lines.max(1),
        content_width,
    );
    let row_index = start + row_in_body;
    let row = rows.get(row_index)?;
    let mut line_length = row.end.saturating_sub(row.start);
    // Past a wrapped row's last word is before its closing space. After it is
    // already the start of the next row.
    let wraps = rows
        .get(row_index + 1)
        .is_some_and(|next| next.start == row.end && next.end > next.start);
    if wraps
        && text
            .graphemes(true)
            .nth(row.end.saturating_sub(1))
            .is_some_and(|grapheme| grapheme.chars().all(char::is_whitespace))
    {
        line_length -= 1;
    }
    let clamped_col = col_in_text.min(line_length);
    Some(row.start + clamped_col)
}

#[cfg(test)]
mod tests {
    use crate::tui::event::InputAction;

    use super::*;
    use crate::tui::app::{AppState, CopyNotice, CopyNoticeKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    fn area(width: u16, height: u16) -> Rect {
        Rect::new(0, 0, width, height)
    }

    fn line_text(line: &Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn key_hints_keep_the_slash_menu_actions_whole_and_show_the_bound_preview_key() {
        let mut app = crate::tui::test_utils::input_app_with_text("/");
        app.recompute_completion();
        for width in [40, 49, 140] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal
                .draw(|frame| render(frame, Rect::new(0, 20, width, 4), Rect::default(), &app))
                .unwrap();
            let popup = (0..width)
                .map(|x| terminal.backend().buffer()[(x, 19)].symbol())
                .collect::<String>();
            for hint in ["Enter run", "Up/Down move", "Esc close"] {
                assert!(popup.contains(hint), "missing {hint} in {popup}");
            }
        }
        app.composer.clear_content();
        assert!(app.composer.insert_text_chip("large block"));
        let (bindings, errors) = crate::tui::keymap::bindings::KeyBindings::from_config(
            &"preview_paste = 'f11'".parse().unwrap(),
        );
        assert!(errors.is_empty());
        app.resources.keys = bindings;
        let text = line_text(&meta_line(&app, 40));
        assert!(
            text.contains("F11 preview") && !text.contains("F2 preview"),
            "{text}"
        );
    }

    #[test]
    fn completion_popover_scrolls_window_to_cursor_and_shows_position() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.completion.active = true;
        app.completion.candidates = (0..12)
            .map(|i| crate::tui::app::CompletionCandidate::Path {
                path: format!("src/file_{i:02}.rs"),
                kind: crate::tui::path_search::PathKind::File,
            })
            .collect();
        app.completion.cursor = 7;

        let popover_area = Rect::new(0, 10, 40, COMPLETION_HEIGHT);
        assert_eq!(
            completion_popover_title(&app, popover_area),
            "Tab to accept · 8/12",
            "an overflowing list surfaces the cursor position in the title"
        );

        let lines = render_completion_popover(&app, 40, COMPLETION_HEIGHT);
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(texts.len(), 5, "window stays at the visible row count");
        assert!(
            texts[4].starts_with("> ") && texts[4].contains("file_07"),
            "cursor row is the window's last row: {texts:?}"
        );
        assert!(
            texts[0].contains("file_03"),
            "window slides down to keep the cursor visible: {texts:?}"
        );

        // A long description is cut inside the frame, never wrapped.
        app.completion.candidates[7] = crate::tui::app::CompletionCandidate::Command {
            label: "/autonomy".into(),
            description: "Set how much runs without asking [ask|yolo]".into(),
        };
        let inner = theme::frame("", false).inner(popover_area).width as usize;
        let text = line_text(&render_completion_popover(&app, 40, COMPLETION_HEIGHT)[4]);
        assert!(text.ends_with('…'), "{text}");
        assert!(UnicodeWidthStr::width(text.as_str()) <= inner, "{text}");

        app.completion.candidates.truncate(3);
        app.completion.cursor = 0;
        assert_eq!(
            completion_popover_title(&app, popover_area),
            "Tab to accept",
            "a fully visible list keeps the plain title"
        );
    }

    #[test]
    fn completion_popover_marks_a_capped_candidate_list() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.completion.active = true;
        app.completion.candidates = (0..12)
            .map(|i| crate::tui::app::CompletionCandidate::Path {
                path: format!("src/file_{i:02}.rs"),
                kind: crate::tui::path_search::PathKind::File,
            })
            .collect();
        let popover_area = Rect::new(0, 10, 40, COMPLETION_HEIGHT);
        assert_eq!(
            completion_popover_title(&app, popover_area),
            "Tab to accept · 1/12",
            "an uncapped overflowing list keeps the plain position"
        );

        app.completion.hidden = 40;
        assert_eq!(
            completion_popover_title(&app, popover_area),
            "Tab to accept · 1/12+",
            "a capped list admits that more matches exist"
        );
    }

    #[test]
    fn meta_line_shows_pending_persona_selection_mid_run() {
        // A mid-run persona selection never cancels the run; the meta line
        // shows `Running → Selected` so the user sees the switch is pending
        // for the next run, not applied to (or killing) the current one.
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.persona.running_persona = Some(crate::agent::ActivePersona::Builtin(
            crate::agent::AgentMode::Review,
        ));
        app.persona.active_persona =
            crate::agent::ActivePersona::Builtin(crate::agent::AgentMode::Planning);

        let text = line_text(&meta_line(&app, 120));
        assert!(
            text.contains("Review → Planning"),
            "pending switch should render running → selected: {text}"
        );

        // Same persona running and selected: plain label, no arrow.
        app.persona.active_persona =
            crate::agent::ActivePersona::Builtin(crate::agent::AgentMode::Review);
        let text = line_text(&meta_line(&app, 120));
        assert!(
            !text.contains('→'),
            "no pending switch should render no arrow: {text}"
        );

        // Idle: plain label as before.
        app.persona.running_persona = None;
        app.persona.active_persona =
            crate::agent::ActivePersona::Builtin(crate::agent::AgentMode::Planning);
        let text = line_text(&meta_line(&app, 120));
        assert!(
            !text.contains('→') && text.contains("Planning"),
            "idle should render the selected persona alone: {text}"
        );
    }

    #[test]
    fn position_at_first_line_clicks_within_text() {
        let a = area(60, 6);
        let text = "hello world";
        let pos = composer_position_at(a, text, text.chars().count(), 0, true, 7, 1);
        assert_eq!(
            pos,
            Some(2),
            "click at column 7 inside 'hello world' -> char 2"
        );
    }

    #[test]
    fn position_at_clamps_to_line_end() {
        let a = area(20, 6);
        let text = "hi";
        let pos = composer_position_at(a, text, 0, 0, true, 100, 1);
        assert_eq!(pos, Some(2), "far click clamps to end of line");
    }

    #[test]
    fn position_at_cursor_row_picks_correct_logical_line_offset() {
        let a = area(60, 3);
        let text = "abc\ndef";
        let pos = composer_position_at(a, text, 7, 0, true, 6, 1);
        assert_eq!(
            pos,
            Some(5),
            "the single viewport row maps through to the cursor's logical line"
        );
    }

    #[test]
    fn position_at_returns_none_outside_single_body_row() {
        let a = area(60, 3);
        let text = "hi";
        let pos = composer_position_at(a, text, 0, 0, true, 4, 2);
        assert!(pos.is_none(), "the lower border is not composer text");
    }

    #[test]
    fn composer_lines_highlight_selection() {
        let lines = composer_lines("hello world", 60, Some((6, 11)), 11, &[]);
        let combined: String = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(combined, " > hello world");

        let has_selection_bg = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|span| span.style.bg == Some(theme::palette().selection_bg));
        assert!(
            has_selection_bg,
            "selection range should produce at least one span with the selection background"
        );
    }

    #[test]
    fn composer_selection_does_not_bleed_onto_the_row_below() {
        // Regression for "text selection extends one line below the cursor":
        // selecting exactly the first logical line must not paint any
        // selection background on the following visual row.
        let lines = composer_lines("first line\nsecond line", 60, Some((0, 10)), 10, &[]);
        assert!(lines.len() >= 2, "expected at least two visual rows");

        let row_has_selection = |line: &Line<'static>| {
            line.spans
                .iter()
                .any(|span| span.style.bg == Some(theme::palette().selection_bg))
        };

        assert!(
            row_has_selection(&lines[0]),
            "the first line should be highlighted"
        );
        assert!(
            !row_has_selection(&lines[1]),
            "the row below the selection end must not be highlighted"
        );
    }

    #[test]
    fn meta_line_shows_copy_command_hint_when_selection_exists() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.composer.set_text("hello".to_string());
        app.composer.set_selection(0, 5);

        let text = line_text(&meta_line(&app, 100));

        assert!(text.contains("/copy row"));
        assert!(text.contains("Esc clear"));
        assert!(!text.contains("Enter queue"));
    }

    #[test]
    fn meta_line_advertises_send_before_message_is_queued() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.task_state = crate::tui::event::TaskState::Running;

        let text = line_text(&meta_line(&app, 120));

        assert!(text.contains("Ctrl+C stop  Enter queue"), "{text}");
        assert!(!text.contains("Esc steer"), "{text}");
        assert!(!text.contains("Tab queue"), "{text}");
    }

    #[test]
    fn meta_line_advertises_steer_after_message_is_queued() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.reduce(crate::tui::event::AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::QueueNextInput {
                id: 1,
                text: "queued correction".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: crate::agent::AgentMode::Coding,
            },
        )));
        app.task_state = crate::tui::event::TaskState::Running;

        let text = line_text(&meta_line(&app, 120));

        assert!(text.contains("Enter queue  Esc steer"), "{text}");
        for pane in [Focus::Todo, Focus::Plan, Focus::Transcript] {
            app.focus = pane;
            let text = line_text(&meta_line(&app, 120));
            assert!(text.contains("Ctrl+C stop"), "{text}");
            assert!(!text.contains("Enter queue"), "{text}");
            assert_eq!(
                text.contains("Esc steer"),
                pane == Focus::Transcript,
                "{text}"
            );
        }
    }

    #[test]
    fn meta_line_shows_copy_notice() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.notices.copy = Some(CopyNotice {
            text: "Copied selected text.".to_string(),
            kind: CopyNoticeKind::Status,
            expires_at_tick: 99,
        });

        let text = line_text(&meta_line(&app, 120));

        assert!(text.starts_with(' '));
        assert!(text.contains("Copied selected text."));
    }

    #[test]
    fn meta_line_shows_parked_peer_inbox_badge() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        // No parked messages → no badge.
        let text = line_text(&meta_line(&app, 130));
        assert!(!text.contains("peers waiting"));

        // Parked messages → badge with the count.
        app.queue.pending_peer_inbox = 2;
        let text = line_text(&meta_line(&app, 130));
        assert!(text.contains("peers waiting: 2"));

        // Drained on the next turn → badge clears.
        app.queue.pending_peer_inbox = 0;
        let text = line_text(&meta_line(&app, 130));
        assert!(!text.contains("peers waiting"));
    }

    #[test]
    fn normal_meta_line_points_to_command_popup_not_named_commands() {
        let app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        let text = line_text(&meta_line(&app, 130));

        assert!(text.starts_with(' '));
        assert!(!text.contains("/ popup"));
        assert!(!text.contains("/sessions"));
        assert!(!text.contains("/resume"));
    }

    #[test]
    fn mcp_attachment_progress_is_visible_only_while_busy() {
        let mut app = AppState::new(
            "deepseek",
            "deepseek-flash".into(),
            "workspace".into(),
            None,
        );
        app.task_state = crate::tui::event::TaskState::Running;
        app.activity.phase = Some("Loading MCP resources…".into());
        assert!(line_text(&meta_line(&app, 130)).contains("Loading MCP resources"));
        app.task_state = crate::tui::event::TaskState::Idle;
        assert!(!line_text(&meta_line(&app, 130)).contains("Loading MCP resources"));
    }

    #[test]
    fn go_is_offered_only_while_it_starts_the_tasks() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.view = crate::tui::event::View::Plan;
        app.plan_run.split_goal = true;
        app.plan.title = "Split".into();
        let offers_go = |app: &AppState| line_text(&placeholder_line(100, app)).contains("Type go");
        // The draft is still being written, or its run did not finish.
        assert!(!offers_go(&app));
        app.plan_run.pending_safe_plan_start_confirmation = true;
        let task = |name: &str| crate::plan::PlanTask {
            id: Some(crate::plan::PlanTaskId::try_from(name.to_owned()).unwrap()),
            ..crate::plan::PlanTask::new(name.to_owned())
        };
        app.plan.tasks.push(task("parser"));
        assert!(!offers_go(&app));
        assert!(line_text(&placeholder_line(100, &app)).contains("/start"));
        app.plan.tasks.push(task("writer"));
        assert!(offers_go(&app));
        app.plan.tasks[0].set_done(true);
        assert!(!offers_go(&app));
        app.plan.tasks[0].set_done(false);
        app.plan.tasks[1].id = None;
        assert!(!offers_go(&app));
    }

    #[test]
    fn narrow_placeholder_ends_at_a_word() {
        assert_eq!(
            fit_placeholder("Ask the agent to inspect, edit, test, or explain...", 45),
            "Ask the agent to inspect, edit, test, or…"
        );
        assert_eq!(fit_placeholder("short", 45), "short");
        assert_eq!(fit_placeholder("Unbreakable", 5), "Unbr…");
    }

    #[test]
    fn running_meta_line_names_the_current_phase() {
        let mut app = AppState::new(
            "deepseek",
            "deepseek-flash".into(),
            "workspace".into(),
            None,
        );
        app.task_state = crate::tui::event::TaskState::Running;
        app.activity.phase = Some("Running bash".into());
        let text = line_text(&meta_line(&app, 130));
        assert!(text.contains("deepseek-flash · Running bash"), "{text}");
        app.activity.phase = Some(String::new());
        assert!(!line_text(&meta_line(&app, 130)).contains("· ·"));
        app.task_state = crate::tui::event::TaskState::Idle;
        app.activity.phase = Some("Running bash".into());
        assert!(!line_text(&meta_line(&app, 130)).contains("Running bash"));
    }

    #[test]
    fn mcp_loading_is_visible_while_composer_remains_ready() {
        let mut app = AppState::new(
            "deepseek",
            "deepseek-flash".into(),
            "workspace".into(),
            None,
        );
        app.resources.mcp_loading = 2;
        assert!(!app.task_state.is_busy());
        assert!(line_text(&meta_line(&app, 130)).contains("loading MCP (2)"));
        app.resources.mcp_loading = 0;
        assert!(!line_text(&meta_line(&app, 130)).contains("loading MCP"));
    }

    #[test]
    fn meta_line_renders_auto_accept_policy_in_caution_color() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.modes.approval_level = crate::tool::ApprovalLevel::AutoAccept;

        let line = meta_line(&app, 130);
        let text = line_text(&line);
        let marker = line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "auto-accept")
            .expect("auto-accept policy marker should render");

        assert!(text.contains("auto-accept"));
        assert_eq!(marker.style.fg, Some(theme::palette().todo));
        assert!(marker.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn meta_line_renders_yolo_policy_in_error_color() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.modes.approval_level = crate::tool::ApprovalLevel::Yolo;

        let line = meta_line(&app, 130);
        let text = line_text(&line);
        let marker = line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "yolo")
            .expect("yolo policy marker should render");

        assert!(text.contains("yolo"));
        assert_eq!(marker.style.fg, Some(theme::palette().error));
        assert!(marker.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn meta_line_attaches_reasoning_to_model() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.reasoning = crate::provider::ReasoningSelection::On;

        let text = line_text(&meta_line(&app, 130));

        assert!(text.contains("test-model (thinking)"));
        assert!(!text.contains(" · on · "));
    }

    #[test]
    fn meta_line_renders_active_sandbox_marker() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        let sandbox = crate::sandbox::CommandSandbox::new(
            crate::sandbox::SandboxBackend::test_seatbelt(),
            std::path::Path::new("."),
        );
        sandbox.set_enabled(true);
        app.sandbox = Some(sandbox);

        let line = meta_line(&app, 130);
        let text = line_text(&line);
        let marker = line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "commands offline")
            .expect("sandbox marker should render when active");

        assert!(text.contains("commands offline"));
        assert_eq!(marker.style.fg, Some(theme::palette().success));
        assert!(marker.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn meta_line_names_the_landlock_fallback() {
        for (tcp, deny, expected) in [
            (true, true, "landlock TCP blocked"),
            (false, true, "landlock net unenforced"),
            (true, false, "landlock network allowed"),
        ] {
            let mut app = AppState::new(
                "codex",
                "test-model".to_string(),
                "workspace".to_string(),
                None,
            );
            let sandbox = crate::sandbox::CommandSandbox::new(
                crate::sandbox::SandboxBackend::test_landlock(tcp),
                std::path::Path::new("."),
            );
            sandbox.set_enabled(true);
            sandbox.set_deny_network(deny);
            app.sandbox = Some(sandbox);

            assert!(line_text(&meta_line(&app, 130)).contains(expected));
        }
    }

    #[test]
    fn meta_line_renders_inactive_sandbox_marker() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.sandbox = Some(crate::sandbox::CommandSandbox::disabled());

        let line = meta_line(&app, 130);
        let text = line_text(&line);
        let marker = line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "no sandbox")
            .expect("sandbox marker should render when unavailable");

        assert!(text.contains("no sandbox"));
        assert_eq!(marker.style.fg, Some(theme::palette().dim));
    }

    #[test]
    fn meta_line_hides_policy_marker_on_default() {
        let app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        // Default is the quiet common case — no policy marker in the meta line.
        let line = meta_line(&app, 130);
        assert!(!line_text(&line).contains("auto-accept"));
    }

    #[test]
    fn idle_footer_keeps_approval_and_sandbox_ahead_of_the_version() {
        use crate::tool::ApprovalLevel;
        let mut app = AppState::new("codex", "模型-terra".repeat(12), "workspace".into(), None);
        let sandbox = crate::sandbox::CommandSandbox::new(
            crate::sandbox::SandboxBackend::test_seatbelt(),
            std::path::Path::new("."),
        );
        sandbox.set_enabled(true);
        app.sandbox = Some(sandbox);
        app.modes.approval_level = ApprovalLevel::Balanced;
        for width in [40, 49, 64, 75, 80, 100, 120, 160] {
            let line = meta_line(&app, width);
            let text = line_text(&line);
            assert_eq!(spans_width(&line.spans), width);
            assert!(text.contains("balanced · commands offline"), "{text}");
            assert!(text.contains("Coding"), "{text}");
            assert!(!text.contains("·  ·"), "{text}");
        }
        app.model = "mock-model".into();
        let short = line_text(&meta_line(&app, 40));
        assert!(
            short.contains("Coding · balanced · commands offline"),
            "{short}"
        );
        let wide = line_text(&meta_line(&app, 120));
        assert!(
            wide.contains("mock-model · balanced · commands offline"),
            "{wide}"
        );
        assert!(
            wide.contains(concat!("v", env!("CARGO_PKG_VERSION"))),
            "{wide}"
        );
        assert!(
            wide.contains("F7 find") && wide.contains("F9 work"),
            "{wide}"
        );
        app.composer.set_text("!echo hello".to_string());
        assert!(line_text(&meta_line(&app, 40)).contains("Enter run in shell"));
    }

    #[test]
    fn idle_footer_keeps_the_effective_bash_policy_with_partial_confinement() {
        use crate::tool::ApprovalLevel;
        let mut app = AppState::new("codex", "model".repeat(15), "workspace".into(), None);
        app.modes.approval_level = ApprovalLevel::AutoAccept;
        app.sandbox = Some(crate::sandbox::CommandSandbox::disabled());
        let text = line_text(&meta_line(&app, 40));
        assert!(
            text.contains("auto-accept·Bash→balanced · no sandbox"),
            "{text}"
        );
        for (tcp, detail) in [(true, "TCP blocked"), (false, "net unenforced")] {
            let sandbox = crate::sandbox::CommandSandbox::new(
                crate::sandbox::SandboxBackend::test_landlock(tcp),
                std::path::Path::new("."),
            );
            sandbox.set_enabled(true);
            sandbox.set_deny_network(true);
            app.sandbox = Some(sandbox);
            for width in 40..=60 {
                let line = meta_line(&app, width);
                assert_eq!(spans_width(&line.spans), width);
                let text = line_text(&line);
                assert!(
                    text.replace(' ', "").contains("auto-accept·Bash→balanced"),
                    "{text}"
                );
                assert!(text.contains(detail), "{text}");
                if width >= 55 {
                    assert!(text.contains("landlock"), "{text}");
                }
            }
        }
    }

    #[test]
    fn narrow_meta_line_stays_within_width_and_keeps_contextual_hints() {
        let app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        let line = meta_line(&app, 24);
        let text = line_text(&line);

        assert_eq!(spans_width(&line.spans), 24);
        // The default right-hand hint is the running build tag (the Tab/Shift+Tab
        // hints live on the main screen). Derived from the same source as the
        // implementation so a version bump does not break this test.
        assert!(
            text.contains(concat!("v", env!("CARGO_PKG_VERSION"))),
            "right hints should stay visible: {text:?}"
        );
        assert!(
            !text.contains("test-model"),
            "left status should truncate first: {text:?}"
        );
    }

    #[test]
    fn span_truncation_uses_terminal_width_for_wide_graphemes() {
        let mut spans = vec![Span::styled(
            "模型🙂abc".to_string(),
            theme::composer_meta(),
        )];

        truncate_spans(&mut spans, 5);

        assert_eq!(spans_width(&spans), 5);
        assert_eq!(line_text(&Line::from(spans)), "模型…");

        // Too narrow for even one wide grapheme plus `…`: the item goes.
        let mut spans = vec![Span::styled("模型".to_string(), theme::composer_meta())];
        truncate_spans(&mut spans, 3);
        assert_eq!(line_text(&Line::from(spans)), "");
    }

    #[test]
    fn span_truncation_drops_stubs_and_dangling_separators() {
        let mut spans = vec![
            Span::raw("mock-model"),
            Span::raw(" · "),
            Span::raw("balanced"),
        ];
        truncate_spans(&mut spans, 15);
        assert_eq!(line_text(&Line::from(spans)), "mock-model");

        let mut spans = vec![
            Span::raw("mock-model"),
            Span::raw(" · "),
            Span::raw("balanced"),
        ];
        truncate_spans(&mut spans, 18);
        assert_eq!(line_text(&Line::from(spans)), "mock-model · bala…");
    }

    #[test]
    fn cursor_is_hidden_when_manual_scroll_shows_another_row() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.composer.set_text("first\nsecond".to_string());
        app.composer.cursor = 0;
        app.scroll.composer_scroll = 1;
        app.scroll.composer_follow = false;

        assert!(composer_cursor_position(area(40, 3), &app).is_none());
    }

    #[test]
    fn hidden_input_rows_are_counted_in_the_frame() {
        let mut terminal = Terminal::new(TestBackend::new(72, 5)).unwrap();
        let mut app = AppState::new("codex", "model".into(), "workspace".into(), None);
        app.composer.set_text("a\nb\nc\nd".into());
        app.scroll.composer_follow = true;
        terminal
            .draw(|frame| render(frame, Rect::new(0, 0, 72, 4), Rect::new(0, 4, 72, 1), &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let title: String = (0..72).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(
            title.contains("3–4/4") && title.contains("Esc clear draft"),
            "{title}"
        );
    }

    #[test]
    fn a_shell_draft_changes_the_title_prompt_and_hint() {
        use crate::tui::event::TaskState;
        let screen = |draft: &str, state: TaskState| {
            let mut terminal = Terminal::new(TestBackend::new(72, 5)).unwrap();
            let mut app = AppState::new("codex", "model".into(), "workspace".into(), None);
            app.composer.set_text(draft.into());
            app.task_state = state;
            terminal
                .draw(|frame| render(frame, area(72, 4), Rect::new(0, 4, 72, 1), &app))
                .unwrap();
            let buffer = terminal.backend().buffer();
            (0..5)
                .map(|y| (0..72).map(|x| buffer[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
        };

        for draft in ["!", "!ls"] {
            let rows = screen(draft, TaskState::Idle);
            assert!(rows[0].contains("Shell command"), "{}", rows[0]);
            assert!(rows[1].contains(&format!("$ {draft}")), "{}", rows[1]);
            assert!(rows[4].contains("run in shell"), "{}", rows[4]);
        }
        let rows = screen(" !ls", TaskState::Idle);
        assert!(rows[0].contains("Input"), "{}", rows[0]);
        assert!(rows[1].contains(">  !ls"), "{}", rows[1]);

        for state in [TaskState::Running, TaskState::Shell] {
            assert!(screen("next", state)[4].contains("queue"));
            let footer = &screen("!ls", state)[4];
            assert!(!footer.contains("queue"), "{footer}");
        }
        assert!(screen("", TaskState::Shell)[4].contains("Esc stop command"));
    }

    #[test]
    fn render_shows_two_content_rows_and_footer_below_border() {
        let backend = TestBackend::new(40, 5);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.composer.set_text("first row\nsecond row".to_string());

        terminal
            .draw(|frame| {
                render(frame, Rect::new(0, 0, 40, 4), Rect::new(0, 4, 40, 1), &app);
                set_cursor(frame, Rect::new(0, 0, 40, 4), &app);
            })
            .expect("composer should render");

        let buffer = terminal.backend().buffer();
        let row = |y| (0..40).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(1).contains("> first row"), "{}", row(1));
        assert!(row(2).contains("second row"), "{}", row(2));
        assert!(
            row(3).contains('╰'),
            "composer border should end before footer"
        );
        assert!(
            row(4).contains(concat!("v", env!("CARGO_PKG_VERSION"))),
            "footer hints should render below border: {}",
            row(4)
        );
        assert_eq!(
            terminal
                .get_cursor_position()
                .expect("cursor should render")
                .y,
            2
        );
    }

    #[test]
    fn composer_lines_wraps_long_lines() {
        // content_width = width - 3 = 20 - 3 = 17
        let lines = composer_lines(&"a".repeat(40), 20, None, 40, &[]);
        let combined: String = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect();
        let a_count = combined.chars().filter(|c| *c == 'a').count();
        assert_eq!(a_count, 40, "all 40 chars must be rendered, not truncated");
        assert_eq!(lines.len(), 3, "40 chars / 17 per row = 3 visual rows");
        assert!(combined.starts_with(" > "), "first row carries the prompt");
        assert!(
            combined.contains("   aaa"),
            "continuation rows carry the indent prompt"
        );
    }

    #[test]
    fn composer_wraps_between_words_without_losing_text() {
        let rows = |text: &str, width: usize| -> Vec<String> {
            let graphemes: Vec<&str> = text.graphemes(true).collect();
            let rows = composer_visual_rows(text, 0, width);
            for (row, next) in rows.iter().zip(rows.iter().skip(1)) {
                let gap = usize::from(next.first_in_logical);
                assert_eq!(next.start, row.end + gap, "every character has a row");
            }
            assert_eq!(rows.last().unwrap().end, graphemes.len());
            rows.iter()
                .map(|row| graphemes[row.start..row.painted_end(width)].concat())
                .collect()
        };
        assert_eq!(
            rows("add a tiny example", 9),
            ["add a ", "tiny ", "example"]
        );
        // The space after a word that fills the row does not open the next one.
        assert_eq!(rows("tiny example", 4), ["tiny", "exam", "ple"]);
        assert_eq!(
            rows("see https://a.example/x ok", 10),
            ["see ", "https://a.", "example/x ", "ok"]
        );
        assert_eq!(rows("  abcdefgh", 6), ["  abcd", "efgh"]);
        assert_eq!(rows("ab cd\n\nef", 4), ["ab ", "cd", "", "ef"]);
    }

    #[test]
    fn cursor_and_clicks_follow_word_wrapped_rows() {
        let text = "add a tiny example";
        assert_eq!(composer_cursor_row_col(text, 5, 9), (0, 5));
        assert_eq!(composer_cursor_row_col(text, 6, 9), (1, 0));
        assert_eq!(composer_cursor_row_col(text, 11, 9), (2, 0));
        assert_eq!(composer_cursor_row_col(text, 18, 9), (2, 7));
        // Before the space that hangs past a full row.
        assert_eq!(composer_cursor_row_col("tiny word", 4, 4), (0, 4));
        assert_eq!(composer_cursor_row_col("tiny ", 5, 4), (1, 0));

        let a = area(4 + PROMPT_WIDTH + 9, 5);
        assert_eq!(body_content_width(a), 9);
        let click = |col: u16, row: u16| {
            composer_position_at(a, text, 0, 0, false, 2 + PROMPT_WIDTH + col, 1 + row)
        };
        assert_eq!(click(1, 1), Some(7));
        assert_eq!(click(8, 0), Some(5), "stays on the clicked row");
        assert_eq!(click(8, 2), Some(18));
    }

    #[test]
    fn composer_lines_renders_cursor_row_at_exact_wrap_boundary() {
        let text = "a".repeat(34);
        let lines = composer_lines(&text, 20, None, text.chars().count(), &[]);
        let rendered: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();

        assert_eq!(
            rendered,
            vec![
                format!(" > {}", "a".repeat(17)),
                format!("   {}", "a".repeat(17)),
                "   ".to_string(),
            ],
            "exact-width input needs an empty continuation row for the cursor"
        );
    }

    #[test]
    fn cursor_after_last_char_sits_in_the_trailing_gap_not_on_it() {
        // Typing the last character of a word leaves the cursor in the empty
        // cell *after* the word, not overlapping the last glyph. `set_cursor`
        // renders at `inner_x + PROMPT_WIDTH + col`, so the column must equal
        // the grapheme cursor (5 for "hello"), giving cell index 5 — the gap.
        let content_width = 40;
        assert_eq!(
            composer_cursor_row_col("hello", 5, content_width),
            (0, 5),
            "cursor at end of word must land one cell past the last glyph"
        );
        // Mid-word the column tracks the grapheme index exactly (no off-by-one).
        assert_eq!(
            composer_cursor_row_col("hello world", 5, content_width),
            (0, 5)
        );
        assert_eq!(composer_cursor_row_col("a", 1, content_width), (0, 1));
    }

    #[test]
    fn composer_visual_row_tracks_wrapped_rows() {
        let width = 20;
        let content_width = width - 2;
        // 40 chars on a single logical line → 3 visual rows (18 + 18 + 4)
        let text = "a".repeat(40);
        assert_eq!(composer_visual_row(&text, 0, content_width), 0);
        assert_eq!(composer_visual_row(&text, 17, content_width), 0);
        assert_eq!(composer_visual_row(&text, 18, content_width), 1);
        assert_eq!(composer_visual_row(&text, 36, content_width), 2);
    }

    #[test]
    fn composer_visual_row_does_not_double_count_newline_after_full_row() {
        let content_width = 18;
        let text = format!("{}\nb", "a".repeat(content_width));
        assert_eq!(
            composer_cursor_row_col(&text, content_width, content_width),
            (1, 0),
            "cursor before a newline after a full wrapped row stays on the next visual row"
        );
        assert_eq!(
            composer_cursor_row_col(&text, content_width + 1, content_width),
            (1, 0),
            "cursor after that newline must not skip a visual row"
        );
    }

    #[test]
    fn compute_visible_start_follows_cursor_when_follow_is_set() {
        let text = "a".repeat(40);
        // 40 chars / 18 wide = 3 visual rows; keep = 2.
        // Cursor at char 36 (row 2) with follow must land the viewport
        // on row 1 so the cursor row is the last visible row.
        let start = compute_visible_start(&text, 36, 0, true, 3, 2, 18);
        assert_eq!(start, 1);
    }

    #[test]
    fn compute_visible_start_uses_manual_scroll_when_follow_is_off() {
        let text = "a".repeat(40);
        let start = compute_visible_start(&text, 36, 1, false, 3, 2, 18);
        assert_eq!(start, 1, "manual scroll offset wins over cursor pin");
    }

    #[test]
    fn compute_visible_start_clamps_manual_scroll_to_max() {
        let text = "a".repeat(40);
        // total=3, keep=2 → max=1; scroll=99 must clamp.
        let start = compute_visible_start(&text, 0, 99, false, 3, 2, 18);
        assert_eq!(start, 1);
    }

    #[test]
    fn compute_visible_start_zero_when_content_fits() {
        let start = compute_visible_start("hi", 2, 99, true, 1, 6, 18);
        assert_eq!(start, 0);
    }

    #[test]
    fn position_at_wrapped_cursor_row_picks_wrapped_offset() {
        let a = area(24, 3);
        let content_width = body_content_width(a) as usize;
        let text = "a".repeat(content_width + 5);
        let pos =
            composer_position_at(a, &text, text.chars().count(), 0, true, PROMPT_WIDTH + 3, 1);

        assert_eq!(
            pos,
            Some(content_width + 1),
            "the visible wrapped row maps to its source character offset"
        );
    }

    #[test]
    fn body_visible_rows_matches_framed_inner_height() {
        assert_eq!(body_visible_rows(area(20, 3)), 1);
        assert_eq!(body_visible_rows(area(20, 4)), 2);
        assert_eq!(body_visible_rows(area(20, 10)), 8);
        assert_eq!(body_visible_rows(area(20, 2)), 0);
    }

    #[test]
    fn body_content_width_subtracts_borders_and_prompt() {
        // Outer width 60 → 56 inside the padded block → 53 after the prompt.
        assert_eq!(body_content_width(area(60, 10)), 53);
        assert_eq!(body_content_width(area(0, 10)), 1, "saturates to 1");
    }

    #[test]
    fn unauthorized_status_without_a_model_has_no_empty_segment() {
        let mut app = crate::tui::test_utils::input_app_with_provider_choices("");
        app.model.clear();
        let line = meta_line(&app, 110).to_string();
        assert!(line.contains(view::UNAUTHORIZED_MODEL_LABEL), "{line}");
        assert!(!line.contains("·  ·"), "{line}");
    }
}
