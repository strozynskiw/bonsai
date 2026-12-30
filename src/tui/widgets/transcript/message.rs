use super::markdown::*;
use super::selection::{line_grapheme_count, positioned_rows};
use super::tool_card::*;
use super::*;

pub(super) fn render_transcript_item(
    item: &TranscriptItem,
    width: usize,
    options: TranscriptRenderOptions<'_>,
    tool_starts: &mut Vec<(usize, usize)>,
) -> Vec<Line<'static>> {
    if item.is_suppressed() {
        return Vec::new();
    }
    if options.linear_output {
        return render_linear_transcript_item(item, width, options, tool_starts);
    }

    let palette = theme::palette();
    let card = |title: &str, text: &str, accent: Color, bg: Color| {
        standard_card(title, text, accent, bg, width, options)
    };
    let report_card = |title: &str, text: &str, accent: Color, bg: Color| {
        render_block_lines(
            title,
            report_lines(text, width.saturating_sub(4).max(8)),
            BlockStyle {
                accent,
                body_style: theme::block(palette.text, bg),
                block_bg: bg,
            },
            width,
            options.selected,
            true,
            options.focused,
        )
    };
    let user = |title: &str, text: &str| {
        render_block_lines(
            title,
            user_text_lines(text, width.saturating_sub(4).max(8)),
            BlockStyle {
                accent: palette.user,
                body_style: theme::block(palette.user, palette.user_block),
                block_bg: palette.user_block,
            },
            width,
            options.selected,
            true,
            options.focused,
        )
    };
    match item {
        TranscriptItem::FollowUpMessage(message) => user(
            &follow_up_title(
                "❯ you",
                message,
                options.restore_key,
                width.saturating_sub(4),
            ),
            &crate::protocol::image_message_text(&message.text, &message.images),
        ),
        TranscriptItem::UserImageMessage { text, images } => {
            user("❯ you", &crate::protocol::image_message_text(text, images))
        }
        TranscriptItem::UserMessage { text } | TranscriptItem::ReviewMessage { text, .. } => {
            user("❯ you", text)
        }
        TranscriptItem::QueuedUserMessage { text, delivery, .. } => {
            render_queued_user_message(text, *delivery, width, options.selected, options.focused)
        }
        TranscriptItem::AssistantMessage { text } => assistant_card(text, width, options),
        TranscriptItem::ReasoningSummary { text } => reasoning_summary_card(text, width, options),
        TranscriptItem::ToolActivity(activity) => render_tool_activity(activity, width, options),
        TranscriptItem::ExecutionGroup(group) => {
            render_execution_group(group, width, options, tool_starts)
        }
        TranscriptItem::CommandOutput { kind, text } => {
            // Keep the full audit notice in the recorded block and linear view.
            if matches!(kind, CommandOutputKind::Status)
                && [
                    "⚠ Sandbox escape approved (",
                    "⚠ Command and sandbox escape approved (",
                    "⚠ Network only, filesystem confined approved (",
                ]
                .iter()
                .any(|prefix| text.starts_with(prefix))
                && let Some((notice, _)) = text.split_once("): ")
            {
                return vec![Line::styled(
                    format!("  {notice})"),
                    theme::body(palette.todo),
                )];
            }
            let (title, accent, bg) = command_card_style(kind);
            report_card(title, text, accent, bg)
        }
        TranscriptItem::CompletionReport(report) => {
            let (title, accent, bg) = if report.status
                == crate::completion_report::CompletionStatus::Completed
                && report.final_files_unconfirmed()
            {
                ("! completion", palette.progress, palette.assistant_block)
            } else {
                completion_card_style(report.status)
            };
            report_card(title, &report.render_compact(), accent, bg)
        }
        TranscriptItem::Error { error } => card(
            &format!("✗ {}", error.title),
            &error.detail,
            palette.error,
            palette.error_block,
        ),
        TranscriptItem::Edit { text } => card("± edit", text, palette.edit, palette.edit_block),
        TranscriptItem::TodoUpdate { text } => {
            card("≡ todo", text, palette.todo, palette.todo_block)
        }
        TranscriptItem::WorkLog { text } => {
            card("· note", text, palette.muted, palette.assistant_block)
        }
        TranscriptItem::PeerMessage {
            session_id,
            outgoing,
            text,
            ..
        } => card(
            &peer_message_title(*session_id, *outgoing),
            text,
            palette.peer,
            palette.peer_block,
        ),
    }
}
fn command_card_style(kind: &CommandOutputKind) -> (&'static str, Color, Color) {
    let p = theme::palette();
    match kind {
        CommandOutputKind::Status => ("· status", p.muted, p.assistant_block),
        CommandOutputKind::CompactionStatus => ("· context compacted", p.muted, p.assistant_block),
        CommandOutputKind::Error => ("✗ command error", p.error, p.error_block),
    }
}

fn standard_card(
    title: &str,
    text: &str,
    accent: Color,
    bg: Color,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    render_block(
        title,
        text,
        BlockStyle {
            accent,
            body_style: theme::block(accent, bg),
            block_bg: bg,
        },
        width,
        options.selected,
        options.focused,
    )
}

/// Reports already have a layout. Markdown joins decision rows and can
/// hide punctuation in commands and filenames.
pub(super) fn report_lines(text: &str, width: usize) -> Vec<BodyRow> {
    text.lines()
        .flat_map(|line| plain_rows(&Line::from(line.to_owned()), width))
        .collect()
}

/// What the user typed, line for line. Markdown would join the lines of a
/// pasted log or snippet and drop their indentation. Closed code fences still
/// render as code.
pub(super) fn user_text_lines(text: &str, width: usize) -> Vec<BodyRow> {
    let source: Vec<&str> = text.lines().collect();
    let mut lines = Vec::with_capacity(source.len());
    let mut index = 0;
    while index < source.len() {
        if let Some(length) = closed_fence_length(&source[index..]) {
            let block = source[index..index + length].join("\n");
            lines.extend(markdown_rows(&block, width));
            index += length;
        } else {
            let line = Line::from(Span::styled(
                source[index].to_owned(),
                super::markdown::md(theme::palette().text),
            ));
            lines.extend(plain_rows(&line, width.min(PROSE_WIDTH)));
            index += 1;
        }
    }
    lines
}

/// Lines in the fenced block that starts `lines`, when it is also closed.
fn closed_fence_length(lines: &[&str]) -> Option<usize> {
    let opening = lines.first()?.trim_start();
    let marker = opening.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = opening.chars().take_while(|c| *c == marker).count();
    // Backticks later on the line make it an inline code span.
    if length < 3 || (marker == '`' && opening[length..].contains('`')) {
        return None;
    }
    let closing = lines.iter().skip(1).position(|line| {
        let line = line.trim();
        line.len() >= length && line.chars().all(|c| c == marker)
    })?;
    Some(closing + 2)
}

fn follow_up_title(
    sender: &str,
    message: &crate::protocol::FollowUpMessage,
    restore_key: Option<Shortcut>,
    width: usize,
) -> String {
    if message.recovery == Some(crate::protocol::FollowUpRecovery::Resent) {
        return format!("{sender} · Not delivered in original run · resent");
    }
    let mut title = format!("{sender} · {}", message.state.label());
    if message.state == crate::protocol::FollowUpState::Interrupted {
        // The title has a single row. Keep the delivery status intact before
        // making room for the speaker and the complete recovery shortcut.
        if title.width() > width {
            return message.state.label().to_owned();
        }
        if let Some(key) = restore_key {
            let hint = format!(" · {key} restore latest");
            if title.width() + hint.width() <= width {
                title.push_str(&hint);
            }
        }
    }
    title
}

fn assistant_card(
    text: &str,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    render_block(
        "● bonsai",
        text,
        BlockStyle {
            accent: theme::palette().assistant,
            body_style: theme::block(theme::palette().text, theme::palette().assistant_block),
            block_bg: theme::palette().assistant_block,
        },
        width,
        options.selected,
        options.focused,
    )
}

fn reasoning_summary_card(
    text: &str,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    if !options.reasoning_active {
        let label = if options.serenity_mode {
            serenity_thought_label(text.chars().count())
        } else {
            "✦ thought"
        };
        return folded_thought(label, width, options);
    }
    if options.serenity_mode {
        render_serenity_reasoning_summary(width, options)
    } else {
        // OpenAI (gpt-5.x) reasoning summaries come as `**Heading**`
        // sections separated by empty `<!-- -->` HTML-comment
        // placeholders where the detailed reasoning is withheld.
        // Rendered through markdown verbatim those show up as literal
        // `<!-- -->` lines, so strip them and keep just the clean
        // section titles.
        let cleaned = strip_html_comments(text);
        render_reasoning_preview(&cleaned, width, options.selected, options.focused)
    }
}

fn folded_thought(
    label: &str,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    let inner_width = width.saturating_sub(4).max(8);
    let mut title = label.to_owned();
    if let Some(duration) = options.reasoning_duration {
        let duration = format_duration(duration);
        if title.width() + 3 + duration.width() > inner_width {
            title = "✦".into();
        }
        title.push_str(&format!(" · {duration}"));
    }
    if options.focused {
        for hint in [" · Enter to expand", " · Enter"] {
            if title.width() + hint.width() <= inner_width {
                title.push_str(hint);
                break;
            }
        }
    }
    let palette = theme::palette();
    render_block_lines(
        &title,
        Vec::new(),
        BlockStyle {
            accent: palette.dim,
            body_style: theme::block(palette.dim, palette.thinking_block),
            block_bg: palette.thinking_block,
        },
        width,
        options.selected,
        true,
        options.focused,
    )
}

fn completion_card_style(
    status: crate::completion_report::CompletionStatus,
) -> (&'static str, Color, Color) {
    match status {
        crate::completion_report::CompletionStatus::Completed => (
            "✓ completion",
            theme::palette().success,
            theme::palette().assistant_block,
        ),
        crate::completion_report::CompletionStatus::Failed => (
            "✗ completion",
            theme::palette().error,
            theme::palette().error_block,
        ),
        crate::completion_report::CompletionStatus::Unverified => (
            "! completion unverified",
            theme::palette().progress,
            theme::palette().assistant_block,
        ),
        crate::completion_report::CompletionStatus::Blocked => (
            "! completion blocked",
            theme::palette().progress,
            theme::palette().assistant_block,
        ),
        crate::completion_report::CompletionStatus::Interrupted
        | crate::completion_report::CompletionStatus::BudgetExhausted => (
            "! completion",
            theme::palette().progress,
            theme::palette().assistant_block,
        ),
    }
}

const REASONING_PREVIEW_ROWS: usize = 6;

/// Tail of the rendered reasoning, plus how much the card folded away.
pub(super) struct ReasoningPreview {
    /// Visible wrapped rows and their grapheme offsets in the full rendered body.
    pub(super) rows: Vec<(BodyRow, usize)>,
    /// Rows folded above `rows`; `0` when the whole reasoning fits.
    pub(super) folded_rows: usize,
}

pub(super) fn folded_reasoning_preview(text: &str, width: usize) -> ReasoningPreview {
    let mut rows: Vec<_> = positioned_rows(markdown_rows(text, width)).collect();
    let folded_rows = rows.len().saturating_sub(REASONING_PREVIEW_ROWS);
    rows.drain(..folded_rows);
    ReasoningPreview { rows, folded_rows }
}

/// Title for the reasoning card. A silently clipped stream reads as the whole
/// reasoning, so the title names how much is folded. The expand hint is
/// focus-gated: Enter opens the detail only once the card is selected, and
/// while the composer has focus Enter submits the draft instead. Forms are
/// tried longest-first because the title is never wrapped — an oversized one
/// would spill past the card rail.
fn reasoning_title(folded_rows: usize, width: usize, focused: bool) -> String {
    const BASE: &str = "✦ thinking";
    if folded_rows == 0 {
        return BASE.to_string();
    }
    let count = format!("{BASE} · +{folded_rows} more");
    let candidates = if focused {
        vec![
            format!("{count} · Enter to expand"),
            format!("{count} · Enter"),
            count.clone(),
        ]
    } else {
        vec![count]
    };
    candidates
        .into_iter()
        .find(|candidate| candidate.as_str().width() <= width)
        .unwrap_or_else(|| BASE.to_string())
}

fn render_reasoning_preview(
    text: &str,
    width: usize,
    selected: ItemSelection,
    focused: bool,
) -> Vec<Line<'static>> {
    let inner_width = width.saturating_sub(4).max(8);
    let accent = theme::palette().dim;
    let bg = theme::palette().thinking_block;
    let preview = folded_reasoning_preview(text, inner_width);
    let mut lines = render_block_lines(
        &reasoning_title(preview.folded_rows, inner_width, focused),
        Vec::new(),
        BlockStyle {
            accent,
            body_style: theme::block(theme::palette().dim, bg),
            block_bg: bg,
        },
        width,
        selected,
        true,
        focused,
    );
    let whole = matches!(selected, ItemSelection::Whole);
    let body_bg = if whole {
        theme::palette().selection_bg
    } else {
        bg
    };
    let style = if whole {
        theme::selection_block(theme::palette().text)
    } else {
        theme::block(theme::palette().dim, bg)
    };
    for (mut line, offset) in preview.rows {
        // Markdown spans override the card foreground. Keep their emphasis
        // and apply selection last so highlighted text stays readable.
        for span in &mut line.line.spans {
            span.style.fg = style.fg;
        }
        let line = line.selected(selected, offset);
        lines.push(card_line(
            &line,
            inner_width,
            style,
            body_bg,
            accent,
            focused,
        ));
    }
    lines
}

fn render_linear_transcript_item(
    item: &TranscriptItem,
    width: usize,
    options: TranscriptRenderOptions<'_>,
    tool_starts: &mut Vec<(usize, usize)>,
) -> Vec<Line<'static>> {
    match item {
        TranscriptItem::UserMessage { text } | TranscriptItem::ReviewMessage { text, .. } => {
            linear_user_block("You", text, width, options)
        }
        TranscriptItem::UserImageMessage { text, images } => linear_user_block(
            "You",
            &crate::protocol::image_message_text(text, images),
            width,
            options,
        ),
        TranscriptItem::FollowUpMessage(message) => linear_user_block(
            &follow_up_title("You", message, options.restore_key, width.saturating_sub(1)),
            &crate::protocol::image_message_text(&message.text, &message.images),
            width,
            options,
        ),
        TranscriptItem::QueuedUserMessage { text, delivery, .. } => linear_user_block(
            match delivery {
                crate::tui::app::FollowUpDelivery::Steer => "Steering message",
                crate::tui::app::FollowUpDelivery::Queue => "Queued message · next step",
                crate::tui::app::FollowUpDelivery::NextTurn => "Queued message · next turn",
            },
            text,
            width,
            options,
        ),
        TranscriptItem::AssistantMessage { text } => linear_block("Bonsai", text, width, options),
        TranscriptItem::ReasoningSummary { text } => linear_block(
            "Thinking summary",
            &strip_html_comments(text),
            width,
            options,
        ),
        TranscriptItem::ToolActivity(activity) => render_linear_tool(activity, width, options),
        TranscriptItem::ExecutionGroup(group) => {
            let mut lines = Vec::new();
            for (index, activity) in group.tools.iter().enumerate() {
                tool_starts.push((index, lines.len()));
                lines.extend(render_linear_tool(activity, width, options));
            }
            lines
        }
        TranscriptItem::CommandOutput { kind, text } => {
            let label = match kind {
                CommandOutputKind::Status => "Status",
                CommandOutputKind::CompactionStatus => "Context compacted",
                CommandOutputKind::Error => "Command error",
            };
            linear_block_lines(label, report_lines(text, width), width, options)
        }
        TranscriptItem::CompletionReport(report) => {
            let label = linear_completion_label(report.status);
            linear_block_lines(
                label,
                report_lines(&report.render_compact(), width),
                width,
                options,
            )
        }
        TranscriptItem::Error { error } => linear_block(
            &format!("Error: {}", error.title),
            &error.detail,
            width,
            options,
        ),
        TranscriptItem::Edit { text } => linear_block("Edit", text, width, options),
        TranscriptItem::TodoUpdate { text } => linear_block("Todo", text, width, options),
        TranscriptItem::WorkLog { text } => linear_block("Note", text, width, options),
        TranscriptItem::PeerMessage {
            session_id,
            outgoing,
            text,
            ..
        } => {
            let label = if *outgoing {
                format!("Message to agent {session_id}")
            } else {
                format!("Message from agent {session_id}")
            };
            linear_block(&label, text, width, options)
        }
    }
}
fn linear_completion_label(status: crate::completion_report::CompletionStatus) -> &'static str {
    match status {
        crate::completion_report::CompletionStatus::Completed => "Completion: completed",
        crate::completion_report::CompletionStatus::Unverified => "Completion: unverified",
        crate::completion_report::CompletionStatus::Blocked => "Completion: blocked",
        crate::completion_report::CompletionStatus::Failed => "Completion: failed",
        crate::completion_report::CompletionStatus::Interrupted => "Completion: interrupted",
        crate::completion_report::CompletionStatus::BudgetExhausted => {
            "Completion: budget exhausted"
        }
    }
}

fn render_linear_tool(
    activity: &ToolActivity,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    let status = if tool_waits_for_permission(activity, options.permission_command) {
        "awaiting permission"
    } else {
        activity.status.label()
    };
    let heading = ToolHeading::new(activity);
    let mut label = format!("Tool {}", heading.label());
    if activity.name == "agent"
        && let Some(model) = activity.delegated_model_name()
    {
        label.push_str(&format!("  {model}"));
    }
    label.push_str(&format!(" ({status})"));
    if let Some((key, value)) = heading.argument() {
        label.push_str(&format!(": {key}={}", compact_text(&value, 96)));
    }

    let mut body = match activity.result.as_deref() {
        Some(text)
            if activity.name == "read" && text.starts_with(crate::agent::REUSED_READ_MARKER) =>
        {
            "Reused read · unchanged".to_string()
        }
        Some(text) if activity.name == "read" && text.lines().count() > 1 => {
            let output = tool_result_body(text);
            label.push_str(&format!(" ({} lines)", output.lines().count()));
            output
        }
        Some(text) => tool_result_body(text),
        None => String::new(),
    };
    if let Some(diff) = activity.shown_diff() {
        let stats = diff.stats();
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&format!(
            "File changes: {} added lines, {} removed lines",
            stats.added, stats.removed
        ));
    }
    // Source and command output are literal. A Markdown paragraph would
    // collapse newlines and a code fence would introduce decorative borders.
    linear_block_lines(&label, report_lines(&body, width), width, options)
}

fn linear_block(
    label: &str,
    body: &str,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    linear_block_lines(label, markdown_rows(body, width), width, options)
}

fn linear_user_block(
    label: &str,
    text: &str,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    linear_block_lines(label, user_text_lines(text, width), width, options)
}

fn linear_block_lines(
    label: &str,
    body: Vec<BodyRow>,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    let palette = theme::palette();
    let label_style = if options.focused {
        theme::body(palette.border_active).add_modifier(Modifier::BOLD)
    } else {
        theme::body(palette.text).add_modifier(Modifier::BOLD)
    };
    let whole_style = matches!(options.selected, ItemSelection::Whole)
        .then(|| theme::selection_block(palette.text));
    let mut lines = vec![Line::from("")];
    let label_line = Line::from(Span::styled(format!("{label}:"), label_style));
    lines.extend(wrap_card_line(&label_line, width).into_iter().map(|line| {
        if let Some(style) = whole_style {
            line.style(style)
        } else {
            line
        }
    }));

    for (row, offset) in positioned_rows(body) {
        let line = row.selected(options.selected, offset);
        lines.push(if let Some(style) = whole_style {
            line.style(style)
        } else {
            line
        });
    }
    lines
}

/// Reasoning volume below this reads as "Quick thought".
const SERENITY_THOUGHT_SOME_MIN_CHARS: usize = 250;
/// Reasoning volume where this reads as "Chewed on it".
const SERENITY_THOUGHT_QUITE_A_BIT_MIN_CHARS: usize = 900;
/// Reasoning volume where this reads as "Went deep".
const SERENITY_THOUGHT_HEAVY_LIFTING_MIN_CHARS: usize = 1800;
/// Reasoning volume at or above this reads as "Took the scenic route".
const SERENITY_THOUGHT_A_LOT_MIN_CHARS: usize = 3200;

/// Serenity's finished-thinking label, bucketed by how much reasoning the
/// model actually produced:
///
/// - below 250 chars: "Quick thought"
/// - 250-899 chars: "Chewed on it"
/// - 900-1799 chars: "Went deep"
/// - 1800-3199 chars: "Ran the numbers"
/// - 3200+ chars: "Took the scenic route"
///
/// Counted on the raw cell text (provider comment placeholders included) — the
/// bucket reflects volume, not readability.
fn serenity_thought_label(reasoning_chars: usize) -> &'static str {
    if reasoning_chars >= SERENITY_THOUGHT_A_LOT_MIN_CHARS {
        "Took the scenic route"
    } else if reasoning_chars >= SERENITY_THOUGHT_HEAVY_LIFTING_MIN_CHARS {
        "Ran the numbers"
    } else if reasoning_chars >= SERENITY_THOUGHT_QUITE_A_BIT_MIN_CHARS {
        "Went deep"
    } else if reasoning_chars >= SERENITY_THOUGHT_SOME_MIN_CHARS {
        "Chewed on it"
    } else {
        "Quick thought"
    }
}

fn render_serenity_reasoning_summary(
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    // Leading blank line so the streaming "Thinking" indicator is separated
    // from the preceding card, matching the gap every titled block gets.
    // `render_title: true` would add an empty title row too, so the spacer
    // is prepended here and the block itself stays title-less.
    let mut lines = vec![Line::from("")];
    lines.extend(render_block_lines(
        "",
        plain_rows(
            &serenity_thinking_line(options.tick),
            width.saturating_sub(4).max(8),
        )
        .collect(),
        BlockStyle {
            accent: theme::palette().progress,
            body_style: theme::block(theme::palette().muted, theme::palette().thinking_block),
            block_bg: theme::palette().thinking_block,
        },
        width,
        options.selected,
        false,
        options.focused,
    ));
    lines
}

const SERENITY_THINKING_LABEL: &str = "Thinking";

/// Produces a moving highlight that sweeps over the thinking label. The
/// sparkle has its own gentle pulse so the animation still feels alive while
/// the highlight is just outside either edge of the word.
fn serenity_thinking_line(tick: u64) -> Line<'static> {
    let label_len = SERENITY_THINKING_LABEL.chars().count();
    let shimmer_center = (tick / 2 % (label_len as u64 + 4)) as isize - 2;

    let spans: Vec<Span<'static>> = SERENITY_THINKING_LABEL
        .chars()
        .enumerate()
        .map(|(index, letter)| {
            let distance = (index as isize - shimmer_center).unsigned_abs();
            Span::styled(letter.to_string(), serenity_shimmer_style(distance))
        })
        .collect();
    Line::from(spans)
}

fn serenity_shimmer_style(distance: usize) -> Style {
    let palette = theme::palette();
    match distance {
        0 => theme::body(palette.text).add_modifier(Modifier::BOLD),
        1 => theme::body(palette.progress).add_modifier(Modifier::BOLD),
        2 => theme::body(palette.progress),
        _ => theme::body(palette.muted).add_modifier(Modifier::DIM),
    }
}

/// Remove `<!-- ... -->` HTML comments from reasoning-summary text and collapse
/// the blank lines they leave behind, so a provider's comment placeholders don't
/// render as literal `<!-- -->` lines in the thinking block. An unterminated
/// `<!--` (never closed before end of text) drops the remainder — a truncated
/// comment tail is noise, not content.
pub(super) fn strip_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start + 4..].find("-->") {
            Some(end) => rest = &rest[start + 4 + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    collapse_blank_runs(out.trim())
}

/// Collapse runs of 3+ newlines (left behind after removing a comment on its own
/// line) down to a single blank line.
fn collapse_blank_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines <= 2 {
                out.push(ch);
            }
        } else {
            newlines = 0;
            out.push(ch);
        }
    }
    out
}

/// The title line of a blue inter-agent chat message: `⇄ agent #45 → you` for
/// an incoming message, `⇄ you → agent #45` for one this session sent.
pub(crate) fn peer_message_title(session_id: i64, outgoing: bool) -> String {
    if outgoing {
        format!("⇄ you → agent #{session_id}")
    } else {
        format!("⇄ agent #{session_id} → you")
    }
}

/// Colors shared by every framed transcript block.
#[derive(Clone, Copy)]
pub(super) struct BlockStyle {
    pub(super) accent: Color,
    pub(super) body_style: Style,
    pub(super) block_bg: Color,
}

pub(super) fn render_block(
    title: &str,
    body: &str,
    style: BlockStyle,
    width: usize,
    selected: ItemSelection,
    focused: bool,
) -> Vec<Line<'static>> {
    let BlockStyle {
        accent,
        body_style,
        block_bg,
    } = style;
    let inner_width = width.saturating_sub(4).max(8);
    let body_lines = markdown_rows(body, inner_width);
    render_block_lines(
        title,
        body_lines,
        BlockStyle {
            accent,
            body_style,
            block_bg,
        },
        width,
        selected,
        true,
        focused,
    )
}

pub(super) fn render_queued_user_message(
    body: &str,
    delivery: crate::tui::app::FollowUpDelivery,
    width: usize,
    selected: ItemSelection,
    focused: bool,
) -> Vec<Line<'static>> {
    let inner_width = width.saturating_sub(4).max(8);
    let accent = theme::palette().dim;
    let block_bg = theme::palette().user_block;
    let is_selected = !matches!(selected, ItemSelection::None);
    let (title_style, body_bg) = if is_selected {
        (
            theme::selection_block(accent).add_modifier(Modifier::BOLD),
            theme::palette().selection_bg,
        )
    } else if focused {
        (
            theme::block(theme::palette().border_active, block_bg).add_modifier(Modifier::BOLD),
            block_bg,
        )
    } else {
        (
            theme::block(accent, block_bg)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::DIM),
            block_bg,
        )
    };
    let body_style = if is_selected {
        theme::selection_block(theme::palette().text)
    } else {
        theme::block(accent, block_bg).add_modifier(Modifier::DIM)
    };

    let title = queued_title_line(delivery, inner_width);
    let mut lines = vec![
        Line::from(""),
        card_line(&title, inner_width, title_style, body_bg, accent, focused),
    ];

    let body_lines = user_text_lines(body, inner_width);
    lines.extend(render_block_lines(
        "",
        body_lines,
        BlockStyle {
            accent,
            body_style,
            block_bg,
        },
        width,
        selected,
        false,
        focused,
    ));

    lines
}

pub(super) fn queued_title_line(
    delivery: crate::tui::app::FollowUpDelivery,
    width: usize,
) -> Line<'static> {
    let cancel_width = QUEUED_CANCEL_LABEL.width();
    let mut label = format!("❯ {}", delivery.pending_label());
    // On a very narrow terminal, when it goes out gives way to the status.
    if label.width() + cancel_width >= width
        && let Some((status, _)) = label.split_once(" · ")
    {
        label = status.to_string();
    }
    let label_width = label.width();
    let gap = width.saturating_sub(label_width + cancel_width);
    Line::from(vec![
        Span::styled(label, Style::default()),
        Span::styled(" ".repeat(gap), Style::default()),
        Span::styled(
            QUEUED_CANCEL_LABEL.to_string(),
            Style::default().fg(theme::palette().error),
        ),
    ])
}

/// Renders a card from pre-styled body lines. Spans that carry their own
/// background (diff rows) keep it; everything else gets the card background.
pub(super) fn render_block_lines(
    title: &str,
    body_lines: Vec<BodyRow>,
    style: BlockStyle,
    width: usize,
    selected: ItemSelection,
    render_title: bool,
    focused: bool,
) -> Vec<Line<'static>> {
    let BlockStyle {
        accent,
        body_style,
        block_bg,
    } = style;
    let inner_width = width.saturating_sub(4).max(8);
    let mut lines = if render_title {
        vec![Line::from("")]
    } else {
        Vec::new()
    };
    let card_width = inner_width;

    let is_whole_selected = matches!(selected, ItemSelection::Whole);
    let (title_style, body_bg) = if is_whole_selected {
        (
            theme::selection_block(accent).add_modifier(Modifier::BOLD),
            theme::palette().selection_bg,
        )
    } else if focused {
        (
            theme::block(theme::palette().border_active, block_bg).add_modifier(Modifier::BOLD),
            block_bg,
        )
    } else {
        (
            theme::block(accent, block_bg).add_modifier(Modifier::BOLD),
            block_bg,
        )
    };

    if render_title {
        lines.push(card_line(
            // One row, always: click and selection offsets count on it.
            &Line::from(super::super::text::excerpt(title, 0, card_width)),
            card_width,
            title_style,
            body_bg,
            accent,
            focused,
        ));
    }

    let effective_body_style = if is_whole_selected {
        theme::selection_block(theme::palette().text)
    } else {
        body_style
    };

    for (row, offset) in positioned_rows(body_lines) {
        lines.push(card_line(
            &row.selected(selected, offset),
            card_width,
            effective_body_style,
            body_bg,
            accent,
            focused,
        ));
    }
    lines
}

pub(super) fn apply_range_selection(
    line: &Line<'static>,
    selected: ItemSelection,
    line_start: usize,
) -> Line<'static> {
    let ItemSelection::Range { start, end } = selected else {
        return line.clone();
    };
    let line_len = line_grapheme_count(line);
    let line_end = line_start + line_len;
    if line_len == 0 || end <= line_start || start >= line_end {
        return line.clone();
    }

    let local_start = start.saturating_sub(line_start).min(line_len);
    let local_end = end.saturating_sub(line_start).min(line_len);
    if local_start >= local_end {
        return line.clone();
    }

    super::super::text::style_grapheme_range(
        line,
        local_start..local_end,
        theme::selection_block(theme::palette().text),
    )
}

/// Wrap a card line without splitting graphemes or dropping its span styles.
pub(super) fn wrap_card_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    super::super::text::wrap_styled_line(line, width)
}

pub(super) fn card_line(
    line: &Line<'static>,
    width: usize,
    style: Style,
    block_bg: Color,
    accent: Color,
    focused: bool,
) -> Line<'static> {
    let rail = if focused { "▌ " } else { "┃ " };
    let rail_color = if focused {
        theme::palette().border_active
    } else {
        accent
    };
    let mut spans = vec![Span::styled(rail, Style::default().fg(rail_color))];
    let mut content_width = 0;

    for span in &line.spans {
        let content = span.content.to_string();
        let cell_width = content.as_str().width();
        content_width += cell_width;
        let merged = style.patch(span.style);
        let merged = if span.style.bg.is_some() {
            merged
        } else {
            merged.bg(block_bg)
        };
        spans.push(Span::styled(content, merged));
    }

    if content_width < width {
        spans.push(Span::styled(
            " ".repeat(width - content_width),
            style.bg(block_bg),
        ));
    }
    spans.push(Span::styled("  ", Style::default().bg(block_bg)));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_preview_offsets_count_joined_emoji_once() {
        use unicode_segmentation::UnicodeSegmentation;
        let text = "👨‍👩‍👧‍👦X";
        let preview = folded_reasoning_preview(text, 2);
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0].1, 0);
        assert_eq!(preview.rows[1].1, 1);
        let item = TranscriptItem::ReasoningSummary { text: text.into() };
        let full = super::super::selection::selection_text_for(&item, 2);
        for (row, offset) in preview.rows {
            let visible = row
                .line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            assert_eq!(
                full.graphemes(true)
                    .skip(offset)
                    .take(line_grapheme_count(&row.line))
                    .collect::<String>(),
                visible
            );
        }
    }

    #[test]
    fn range_selection_applies_to_an_entire_cross_span_grapheme() {
        let line = Line::from(vec![
            Span::styled(
                "👨‍",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "👩‍👧‍👦",
                Style::default()
                    .fg(Color::Blue)
                    .add_modifier(Modifier::ITALIC),
            ),
            Span::styled("X", Style::default().fg(Color::Green)),
        ]);
        assert_eq!(rendered_line_width(&line), 3);
        let selected = apply_range_selection(&line, ItemSelection::Range { start: 5, end: 6 }, 5);
        assert_eq!(rendered_line_width(&selected), 3);
        let selection = theme::selection_block(theme::palette().text);
        assert_eq!(selected.width(), 3);
        assert_eq!(selected.spans[0].content, "👨‍👩‍👧‍👦");
        assert_eq!(
            selected.spans[0].style,
            line.spans[0].style.patch(selection)
        );
        assert_eq!(selected.spans[1], line.spans[2]);
    }

    #[test]
    fn reasoning_preview_keeps_last_wrapped_rows_and_full_text_offsets() {
        let text = "first\n\nsecond\n\nthird\n\nfourth";
        let preview = folded_reasoning_preview(text, 40);
        assert_eq!(preview.rows.len(), REASONING_PREVIEW_ROWS);
        // Markdown keeps a blank row between paragraphs, so four paragraphs
        // render seven rows and fold the first one away.
        assert_eq!(preview.folded_rows, 1);
        let item = TranscriptItem::ReasoningSummary { text: text.into() };
        let full = super::super::selection::selection_text_for(&item, 40);
        let (last, offset) = preview.rows.last().unwrap();
        let visible: String = last
            .line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(visible, "fourth");
        use unicode_segmentation::UnicodeSegmentation;
        assert_eq!(
            full.graphemes(true).skip(*offset).collect::<String>(),
            "fourth"
        );
        let wrapped = folded_reasoning_preview("abcdefghijklmnopqrst", 8);
        assert!(wrapped.rows.len() <= 3);
    }

    #[test]
    fn reasoning_preview_reports_nothing_folded_when_everything_fits() {
        let preview = folded_reasoning_preview("one\n\ntwo", 40);
        assert_eq!(preview.folded_rows, 0);
        assert_eq!(preview.rows.len(), 3);
        assert_eq!(reasoning_title(preview.folded_rows, 80, true), "✦ thinking");
    }

    #[test]
    fn reasoning_title_names_the_fold_and_gates_the_hint_on_focus() {
        assert_eq!(reasoning_title(8, 80, false), "✦ thinking · +8 more");
        assert_eq!(
            reasoning_title(8, 80, true),
            "✦ thinking · +8 more · Enter to expand"
        );
        assert_eq!(
            reasoning_title(1, 80, true),
            "✦ thinking · +1 more · Enter to expand"
        );
    }

    #[test]
    fn reasoning_title_shortens_before_it_spills_past_the_card() {
        assert_eq!(reasoning_title(8, 38, true).width(), 38);
        assert_eq!(reasoning_title(8, 37, true), "✦ thinking · +8 more · Enter");
        assert_eq!(reasoning_title(8, 27, true), "✦ thinking · +8 more");
        assert_eq!(reasoning_title(8, 19, true), "✦ thinking");
        assert_eq!(reasoning_title(8, 19, false), "✦ thinking");
        assert_eq!(reasoning_title(8, 20, false), "✦ thinking · +8 more");
    }

    #[test]
    fn reasoning_card_header_announces_folded_rows() {
        let text = "first\n\nsecond\n\nthird\n\nfourth\n\nfifth";
        let folded = folded_reasoning_preview(text, 56).folded_rows;
        assert!(folded > 0);

        let idle = header_text(&render_reasoning_preview(
            text,
            60,
            ItemSelection::None,
            false,
        ));
        assert!(idle.contains(&format!("+{folded} more")), "{idle}");
        // Enter submits the composer draft while the card is unfocused, so the
        // hint only appears once the card is selected.
        assert!(!idle.contains("Enter"), "{idle}");

        let focused = header_text(&render_reasoning_preview(
            text,
            60,
            ItemSelection::None,
            true,
        ));
        assert!(focused.contains("Enter to expand"), "{focused}");
        // The header must stay inside the card rail rather than overflow it.
        assert!(focused.trim_end().width() <= 60, "{focused}");
    }

    fn header_text(lines: &[Line<'static>]) -> String {
        lines[1]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn strip_html_comments_removes_reasoning_placeholders() {
        // gpt-5.x reasoning summary shape: headings separated by empty comments.
        let raw = "**A**\n\n<!-- -->\n\n**B**\n\n<!-- -->\n\n**C**\n\n<!-- -->";
        assert_eq!(strip_html_comments(raw), "**A**\n\n**B**\n\n**C**");
    }

    #[test]
    fn strip_html_comments_handles_inline_no_comment_and_unterminated() {
        assert_eq!(strip_html_comments("a <!-- x --> b"), "a  b");
        assert_eq!(strip_html_comments("plain text"), "plain text");
        // Unterminated comment drops the truncated tail.
        assert_eq!(strip_html_comments("keep <!-- dangling"), "keep");
    }

    #[test]
    fn serenity_thinking_line_keeps_the_label_readable() {
        let line = serenity_thinking_line(4);
        let text = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();

        assert_eq!(text, "Thinking");
    }

    #[test]
    fn serenity_thinking_line_moves_the_brightest_letter_between_ticks() {
        let palette = theme::palette();
        let bright_letter = |line: &Line<'static>| {
            line.spans
                .iter()
                .position(|span| span.style.fg == Some(palette.text))
        };

        let first = bright_letter(&serenity_thinking_line(4));
        let later = bright_letter(&serenity_thinking_line(12));

        assert_eq!((first, later), (Some(0), Some(4)));
    }
}
