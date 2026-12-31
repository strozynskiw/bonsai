use super::common::*;
use super::*;
use crate::tui::widgets::{
    command,
    text::{FileLabels, ReadTarget, SearchTarget, excerpt},
};

#[path = "group_semantics.rs"]
mod group_semantics;

use group_semantics::summarize_group;

pub(super) fn render_execution_group(
    group: &ExecutionGroup,
    width: usize,
    options: TranscriptRenderOptions<'_>,
    tool_starts: &mut Vec<(usize, usize)>,
) -> Vec<Line<'static>> {
    let selected_tool = options
        .active_group_tool_selection
        .filter(|selection| selection.group_id == group.id)
        .map(|selection| selection.selected_tool);
    let selected_tool = if options.serenity_mode && !options.execution_group_expanded {
        None
    } else {
        selected_tool
    };
    let mut lines = vec![Line::from("")];
    lines.extend(render_execution_group_summary_row(
        group,
        width,
        ExecutionGroupSummaryRenderOptions {
            selected: options.selected,
            focused: options.focused && selected_tool.is_none(),
            serenity_mode: options.serenity_mode,
            execution_group_expanded: options.execution_group_expanded,
            permission_command: options.permission_command,
            tick: options.tick,
        },
    ));

    let visible = visible_tool_indices(
        group,
        options.serenity_mode,
        options.execution_group_expanded,
    );
    if visible.is_empty() {
        return lines;
    }
    let paths = edit_card::Paths::new(&group.tools, options.project_root);
    for index in visible {
        // A folded group can show only its questions. Preserve the index
        // in the original group so a click opens the call it actually hit.
        tool_starts.push((index, lines.len()));
        let row_selected = selected_tool == Some(index);
        let row_selection = if row_selected {
            ItemSelection::Whole
        } else {
            options.selected
        };
        let row_focused = if selected_tool.is_some() {
            row_selected
        } else {
            options.focused
        };
        lines.extend(render_nested_tool_activity(
            (&group.tools, index),
            &paths,
            width,
            row_selection,
            row_focused,
            options.permission_command,
            options.tick,
        ));
    }
    lines
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ExecutionGroupSummaryRenderOptions<'a> {
    pub(super) selected: ItemSelection,
    pub(super) focused: bool,
    pub(super) serenity_mode: bool,
    pub(super) execution_group_expanded: bool,
    pub(super) permission_command: Option<&'a str>,
    pub(super) tick: u64,
}

pub(super) fn render_execution_group_summary_row(
    group: &ExecutionGroup,
    width: usize,
    options: ExecutionGroupSummaryRenderOptions<'_>,
) -> Vec<Line<'static>> {
    if !options.serenity_mode
        && (group.tools.iter().all(ToolActivity::accepted_edit) || single_agent(group).is_some())
    {
        // The visible card carries the details. One agent call can represent
        // a whole batch, so its tool count says nothing about task progress.
        return Vec::new();
    }
    let compact = !options.serenity_mode && group.tools.iter().all(compact_call);
    if compact && group.tools.len() == 1 {
        return Vec::new();
    }
    let hidden_tools = group.tools.len().saturating_sub(
        visible_tool_indices(
            group,
            options.serenity_mode,
            options.execution_group_expanded,
        )
        .len(),
    );
    if compact {
        let accent = theme::palette().tool;
        let marker = if options.focused {
            "> "
        } else if hidden_tools > 0 {
            "▸ "
        } else {
            "  "
        };
        let (_, failed, _, _) = group.tool_counts();
        let label = if hidden_tools > 0 || failed > 0 {
            summarize_group(group).summary(hidden_tools)
        } else {
            format!("{} calls", group.tools.len())
        };
        let line = Line::from(vec![
            Span::styled(marker, theme::label(accent)),
            execution_group_marker(group, &options, accent),
            Span::styled(
                excerpt(&label, 0, width.saturating_sub(4)),
                theme::body(theme::palette().text),
            ),
        ]);
        return tool_block(vec![line], width, options.selected, options.focused);
    }
    let (summary, accent, bg) =
        execution_group_render_summary(group, options.permission_command, hidden_tools);
    let mut spans = vec![execution_group_marker(group, &options, accent)];
    let text = Span::styled(summary, Style::default().fg(theme::palette().text));
    spans.push(text);
    if options.serenity_mode && !options.execution_group_expanded {
        for activity in &group.tools {
            let Some(model) = delegated_agent_model(activity) else {
                continue;
            };
            let label = if group.tools.len() == 1 {
                format!("  · {model}")
            } else {
                format!("  · {}  {model}", tool_activity_display_name(activity))
            };
            spans.push(Span::styled(
                label,
                Style::default().fg(theme::palette().muted),
            ));
        }
    }

    let inner_width = width.saturating_sub(4).max(8);
    let is_selected = !matches!(options.selected, ItemSelection::None);
    let (line_style, bg) = if is_selected {
        (
            theme::selection_block(accent),
            theme::palette().selection_bg,
        )
    } else {
        (theme::block(accent, bg), bg)
    };

    let content_line = Line::from(spans);
    let mut lines = Vec::new();
    for wrapped in wrap_card_line(&content_line, inner_width) {
        lines.push(card_line(
            &wrapped,
            inner_width,
            line_style,
            bg,
            accent,
            options.focused,
        ));
    }
    lines
}
fn execution_group_marker(
    group: &ExecutionGroup,
    options: &ExecutionGroupSummaryRenderOptions<'_>,
    accent: Color,
) -> Span<'static> {
    let style = Style::default().fg(accent);
    let glyph = if options.serenity_mode {
        if options.execution_group_expanded {
            "v "
        } else {
            "> "
        }
    } else if group
        .tools
        .iter()
        .any(|activity| activity.status == ToolStatus::Running)
    {
        let waiting = group
            .tools
            .iter()
            .any(|activity| tool_waits_for_permission(activity, options.permission_command));
        let frame = if waiting {
            "? "
        } else if options.tick.is_multiple_of(2) {
            "◌ "
        } else {
            "◉ "
        };
        return Span::styled(frame, style);
    } else if group.tools.iter().any(|activity| {
        matches!(
            activity.status,
            ToolStatus::Failed | ToolStatus::Interrupted
        )
    }) {
        "✗ "
    } else {
        "✓ "
    };
    Span::styled(glyph, style.add_modifier(Modifier::BOLD))
}

pub(super) fn execution_group_render_summary(
    group: &ExecutionGroup,
    permission_command: Option<&str>,
    hidden_tools: usize,
) -> (String, Color, Color) {
    let waiting_names = group
        .tools
        .iter()
        .filter(|activity| tool_waits_for_permission(activity, permission_command))
        .map(|activity| builtin_label(&activity.name))
        .collect::<Vec<_>>();
    if waiting_names.is_empty() {
        return execution_group_summary_with_hidden(group, hidden_tools);
    }

    let mut parts = vec![format!(
        "Awaiting permission for {} tool{}",
        waiting_names.len(),
        if waiting_names.len() == 1 { "" } else { "s" }
    )];
    let mut names: Vec<&str> = Vec::new();
    for name in waiting_names {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if !names.is_empty() {
        parts.push(names.join(", "));
    }
    (
        parts.join(" · "),
        execution_group_summary_style().0,
        execution_group_summary_style().1,
    )
}

#[cfg(test)]
pub(super) fn execution_group_summary(group: &ExecutionGroup) -> (String, Color, Color) {
    execution_group_summary_with_hidden(group, 0)
}

fn single_agent(group: &ExecutionGroup) -> Option<&ToolActivity> {
    match group.tools.as_slice() {
        [agent] if agent.name == "agent" => Some(agent),
        _ => None,
    }
}

fn execution_group_summary_with_hidden(
    group: &ExecutionGroup,
    hidden_tools: usize,
) -> (String, Color, Color) {
    let (accent, bg) = execution_group_summary_style();
    if let Some(agent) = single_agent(group) {
        if hidden_tools == 0 {
            return ("Delegation".into(), accent, bg);
        }
        let mut parts = vec![tool_activity_display_name(agent)];
        match agent.status {
            ToolStatus::Running => parts.push("running".into()),
            ToolStatus::Failed | ToolStatus::Interrupted => {
                parts.push(agent.failure_label().unwrap_or_else(|| "failed".into()));
            }
            ToolStatus::Succeeded => {}
        }
        if let Some(duration) = meaningful_duration(agent) {
            parts.push(duration);
        }
        return (parts.join(" · "), accent, bg);
    }
    let semantics = summarize_group(group);
    (semantics.summary(hidden_tools), accent, bg)
}

pub(super) fn visible_tool_indices(
    group: &ExecutionGroup,
    serenity_mode: bool,
    execution_group_expanded: bool,
) -> Vec<usize> {
    let fold = !execution_group_expanded
        && !serenity_mode
        && group.tools.len() > 1
        && group.tools.iter().all(|a| {
            if a.status != ToolStatus::Succeeded || a.diff.is_some() {
                return false;
            }
            match a.name.as_str() {
                "glob" | "grep" => true,
                _ if a.file_read().is_some() => true,
                "bash" => bash_command_from_args(&a.arguments).is_some_and(|cmd| {
                    let analysis = crate::tool::analyze_bash_command(&cmd);
                    crate::tool::classify_bash(&analysis) == crate::tool::RiskTier::ReadOnly
                        && !crate::tool::bash_writes_files(&analysis)
                        && !a.result.as_deref().is_some_and(|r| {
                            first_warning_line(r).is_some()
                                || r.contains("\nshell_error_before_success: ")
                        })
                }),
                _ => false,
            }
        });
    if !execution_group_expanded && (serenity_mode || fold) {
        group
            .tool_indices()
            .filter(|&index| group.tools[index].name == "question")
            .collect()
    } else {
        group.tool_indices().collect()
    }
}

fn execution_group_summary_style() -> (Color, Color) {
    (theme::palette().tool, theme::palette().tool_block)
}

/// Short in-place preview. Retain the original ordering and show how to open
/// the recorded patch if there are additional files or lines.
pub(crate) fn compact_call(activity: &ToolActivity) -> bool {
    (activity.is_task_update()
        || activity.file_read().is_some()
        || matches!(activity.name.as_str(), "bash" | "grep" | "glob" | "git"))
        && activity.diff.is_none()
}

pub(super) fn render_tool_activity(
    activity: &ToolActivity,
    width: usize,
    options: TranscriptRenderOptions<'_>,
) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    lines.extend(render_nested_tool_activity(
        (std::slice::from_ref(activity), 0),
        &edit_card::Paths::new(std::slice::from_ref(activity), options.project_root),
        width,
        options.selected,
        options.focused,
        options.permission_command,
        options.tick,
    ));
    lines
}

/// Compact previews already reserve a two-cell focus gutter. Reuse its
/// first cell so adding the rail never changes clipping or click offsets.
fn tool_block(
    mut rows: Vec<Line<'static>>,
    width: usize,
    selected: ItemSelection,
    focused: bool,
) -> Vec<Line<'static>> {
    let p = theme::palette();
    let bg = if matches!(selected, ItemSelection::None) {
        p.tool_block
    } else {
        p.selection_bg
    };
    for row in &mut rows {
        let padding = width.saturating_sub(row.width());
        if let Some(first) = row.spans.first_mut()
            && first.content.starts_with(' ')
        {
            first.content.to_mut().remove(0);
            row.spans.insert(
                0,
                Span::styled(
                    if focused { "▌" } else { "┃" },
                    Style::default().fg(if focused { p.border_active } else { p.tool }),
                ),
            );
        }
        row.style = row.style.bg(bg);
        if !matches!(selected, ItemSelection::None) {
            for span in &mut row.spans {
                span.style = span.style.bg(bg);
            }
        }
        if padding > 0 {
            row.spans.push(Span::raw(" ".repeat(padding)));
        }
    }
    rows
}

pub(super) fn render_nested_tool_activity(
    (tools, index): (&[ToolActivity], usize),
    paths: &edit_card::Paths<'_>,
    width: usize,
    selected: ItemSelection,
    focused: bool,
    permission_command: Option<&str>,
    tick: u64,
) -> Vec<Line<'static>> {
    let Some(activity) = tools.get(index) else {
        return Vec::new();
    };
    if activity.accepted_edit() {
        return tool_block(
            edit_card::rows(tools, index, paths, width, focused),
            width,
            selected,
            focused,
        );
    }
    let (_, block_bg) = tool_status_style(activity.status);
    let card_accent = theme::palette().tool;
    if activity.name == "bash" {
        return tool_block(
            shell_rows(activity, width, focused, permission_command, tick),
            width,
            selected,
            focused,
        );
    }
    if compact_call(activity) {
        let mut spans = vec![Span::styled(
            if focused { "> " } else { "  " },
            theme::label(card_accent),
        )];
        spans.extend(tool_activity_summary_spans(
            activity,
            permission_command,
            tick,
            width.saturating_sub(2),
            paths.read(index),
        ));
        // A compact call is one row. What still doesn't fit is its duration.
        let mut row = Line::from(spans);
        if row.width() > width {
            row = wrap_card_line(&row, width).swap_remove(0);
        }
        return tool_block(vec![row], width, selected, focused);
    }
    let spans = tool_activity_summary_spans(
        activity,
        permission_command,
        tick,
        width.saturating_sub(4),
        None,
    );
    let inner_width = width.saturating_sub(4).max(8);
    let is_selected = !matches!(selected, ItemSelection::None);
    let (line_style, bg) = if is_selected {
        (
            theme::selection_block(card_accent),
            theme::palette().selection_bg,
        )
    } else {
        (theme::block(card_accent, block_bg), block_bg)
    };

    let content_line = Line::from(spans);
    let mut lines = Vec::new();
    for wrapped in wrap_card_line(&content_line, inner_width) {
        lines.push(card_line(
            &wrapped,
            inner_width,
            line_style,
            bg,
            card_accent,
            focused,
        ));
    }
    lines
}

fn tool_activity_summary_spans(
    activity: &ToolActivity,
    permission_command: Option<&str>,
    tick: u64,
    max_width: usize,
    read: Option<(&FileLabels, &ReadTarget)>,
) -> Vec<Span<'static>> {
    let (accent, _) = tool_status_style(activity.status);
    let waiting_for_permission = tool_waits_for_permission(activity, permission_command);
    let glyph = match activity.status {
        ToolStatus::Running if waiting_for_permission => "?",
        ToolStatus::Running => theme::spinner_frame(tick),
        ToolStatus::Succeeded => "✓",
        ToolStatus::Failed => "✗",
        ToolStatus::Interrupted => "■",
    };

    let heading = ToolHeading::new(activity);
    let display_name = heading.label();
    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(
            glyph.to_string(),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {display_name}"),
            Style::default()
                .fg(theme::palette().text)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if let Some(model) = delegated_agent_model(activity) {
        spans.push(Span::styled(
            format!("  {model}"),
            Style::default().fg(theme::palette().muted),
        ));
    }

    let head_width = spans_width(&spans);
    let arg_index = spans.len();
    append_tool_evidence(&mut spans, activity);
    append_tool_timing(&mut spans, activity, waiting_for_permission);
    // The primary argument takes whatever width the fixed head and tail leave,
    // so a long command is cut with `…` instead of wrapping the duration and
    // result summary onto a second row.
    let tail_width = spans_width(&spans[arg_index..]);
    let available = max_width.saturating_sub(head_width + tail_width + 1);
    let budget = if compact_call(activity) {
        available.min(96)
    } else {
        available.clamp(16, 96)
    };
    let mut arg_spans: Vec<Span<'static>> = Vec::new();
    if let Some(target) = edit_target_spans(activity, budget) {
        arg_spans.push(Span::raw(" ".to_string()));
        arg_spans.extend(target);
    } else if let Some(notice) = task_notice(activity) {
        arg_spans.push(Span::styled(
            format!(" {}", excerpt(notice, 0, budget)),
            Style::default().fg(if activity.status == ToolStatus::Failed {
                theme::palette().error
            } else if notice.starts_with("Removed ") {
                theme::palette().todo
            } else {
                theme::palette().muted
            }),
        ));
    } else if activity.name == "question" {
        arg_spans.extend(question_summary_spans(&activity.arguments));
        if let Some(answer) = question_answer(activity) {
            arg_spans.push(Span::styled(
                "  → ".to_string(),
                Style::default().fg(theme::palette().dim),
            ));
            arg_spans.push(Span::styled(
                compact_text(&answer, budget),
                Style::default().fg(theme::palette().success),
            ));
        }
    } else if let Some((labels, target)) = read {
        arg_spans.push(Span::raw(" "));
        arg_spans.push(Span::styled(
            target.label(Some(labels), budget),
            theme::body(theme::palette().path),
        ));
    } else if let Some(search) = SearchTarget::from_tool(activity) {
        let room = budget - search.scope.width().min(budget / 2);
        let query = excerpt(&search.query, 0, room);
        let scope = excerpt(&search.scope, 0, budget.saturating_sub(query.width()));
        arg_spans.push(Span::raw(" "));
        arg_spans.push(Span::styled(query, theme::body(theme::palette().user)));
        arg_spans.push(Span::styled(scope, theme::body(theme::palette().path)));
    } else if let Some((key, text)) = heading.argument() {
        arg_spans.push(Span::raw(" ".to_string()));
        let text = if matches!(key.as_str(), "file_path" | "path") {
            crate::tui::widgets::text::path_suffix(&text.replace(['\n', '\t'], " "), budget)
        } else {
            excerpt(&compact_text(&text, budget.max(2)), 0, budget)
        };
        arg_spans.extend(primary_arg_spans(&key, &serde_json::Value::String(text)));
    }
    spans.splice(arg_index..arg_index, arg_spans);
    spans
}

// Live results can have authorization records ahead of the receipt.
// Only the first body line is a heading. Tasks may quote earlier results.
fn task_notice(activity: &ToolActivity) -> Option<&str> {
    if !activity.is_task_update() {
        return None;
    }
    let heading = activity
        .result
        .as_deref()
        .unwrap_or_default()
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with("[authorization]"))
        .unwrap_or_default();
    match activity.status {
        ToolStatus::Failed if heading == "Error: only one todo may be in_progress at a time" => {
            Some("Only one task can be active")
        }
        ToolStatus::Failed | ToolStatus::Interrupted => Some("Update not applied"),
        ToolStatus::Succeeded if heading.starts_with("Todo list unchanged") => Some("Unchanged"),
        ToolStatus::Succeeded if heading == "Todo list cleared." => Some("Cleared"),
        ToolStatus::Succeeded
            if heading
                .strip_prefix("Removed ")
                .and_then(|s| {
                    s.strip_suffix(" open tasks")
                        .or_else(|| s.strip_suffix(" open task"))
                })
                .is_some_and(|s| s.parse::<usize>().is_ok()) =>
        {
            Some(heading)
        }
        _ => None,
    }
}

fn append_tool_evidence(spans: &mut Vec<Span<'static>>, activity: &ToolActivity) {
    // Compact reuse is model-visible work avoided, whether the retained result
    // came from a file read or an exact repository inspection.
    if activity.result.as_deref().is_some_and(|result| {
        result.starts_with(crate::agent::REUSED_READ_MARKER)
            || result.starts_with(crate::agent::REUSED_INSPECTION_MARKER)
    }) {
        spans.push(Span::styled(
            "  · reused previous inspection".to_string(),
            Style::default().fg(theme::palette().dim),
        ));
    }

    if activity.status == ToolStatus::Succeeded
        && let Some(diff) = &activity.diff
    {
        let stats = diff.stats();
        spans.push(Span::styled(
            format!("  +{}", stats.added),
            Style::default()
                .fg(theme::palette().added)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" -{}", stats.removed),
            Style::default()
                .fg(theme::palette().removed)
                .add_modifier(Modifier::BOLD),
        ));
    }
}
fn append_tool_timing(
    spans: &mut Vec<Span<'static>>,
    activity: &ToolActivity,
    waiting_for_permission: bool,
) {
    if let Some(label) = activity.failure_label() {
        spans.push(Span::styled(
            format!("  · {label}"),
            theme::label(theme::palette().error),
        ));
        // A standalone delegation has no separate heading with its elapsed time.
        if activity.name != "agent" {
            return;
        }
    }
    if waiting_for_permission {
        spans.push(Span::styled(
            "  · awaiting permission".to_string(),
            Style::default().fg(theme::palette().dim),
        ));
        return;
    }
    if let Some(progress) = server_progress(activity) {
        spans.push(Span::styled(
            format!("  · {progress}"),
            Style::default().fg(theme::palette().muted),
        ));
    }
    if let Some(duration) = meaningful_duration(activity) {
        // Sub-100ms local tools (plan edits, todowrite) finish faster than a
        // human notices; their `<1ms` stamp is pure noise, so only slow calls
        // earn a duration. The signal becomes "this one took a moment".
        spans.push(Span::styled(
            format!("  · {duration}"),
            Style::default().fg(theme::palette().dim),
        ));
    }
}

/// What an MCP server last said about a task it is still working on.
fn server_progress(activity: &ToolActivity) -> Option<String> {
    if activity.status != ToolStatus::Running || !activity.name.starts_with("mcp__") {
        return None;
    }
    let (mut last, _) = console_tail(activity.result.as_deref()?, 1);
    Some(excerpt(&last.pop()?, 0, 60))
}

fn shell_rows(
    activity: &ToolActivity,
    width: usize,
    focused: bool,
    permission: Option<&str>,
    tick: u64,
) -> Vec<Line<'static>> {
    let p = theme::palette();
    let pending = tool_waits_for_permission(activity, permission);
    let user_command = activity
        .id
        .starts_with(crate::agent::USER_COMMAND_ID_PREFIX);
    let status = activity.status;
    let (accent, _) = tool_status_style(status);
    let glyph = match status {
        ToolStatus::Running if pending => "?",
        ToolStatus::Running => theme::spinner_frame(tick),
        ToolStatus::Succeeded => "✓",
        ToolStatus::Failed => "✗",
        ToolStatus::Interrupted => "■",
    };
    let name = tool_activity_display_name(activity);
    let cmd = command::command(activity)
        .unwrap_or_else(|| command::clean(&activity.arguments))
        .replace(['\n', '\t'], " ");
    let raw = activity.result.as_deref().unwrap_or_default();
    let footer = (status == ToolStatus::Succeeded)
        .then(|| command_summary_footer(raw))
        .flatten();
    let mut detail = if pending {
        "awaiting permission".to_owned()
    } else if let Some(reason) = activity.failure_label() {
        reason
    } else if status == ToolStatus::Running {
        "live".into()
    } else {
        String::new()
    };
    if !pending && let Some(duration) = tool_duration(activity) {
        if !detail.is_empty() {
            detail.push_str("  ");
        }
        detail.push_str(&duration);
    }
    let prefix = format!("{}{} {name}  ", if focused { "> " } else { "  " }, glyph);
    let label = if prefix.width() + detail.width() + 6 <= width {
        prefix
    } else {
        format!("{glyph} ")
    };
    let budget = width.saturating_sub(label.width() + 4 + detail.width());
    let mut spans = vec![Span::styled(label, theme::label(accent))];
    if budget > 0 {
        spans.push(Span::styled("$ ", theme::label(p.todo)));
        spans.push(Span::styled(excerpt(&cmd, 0, budget), theme::body(p.text)));
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled(
        excerpt(&detail, 0, width.saturating_sub(spans_width(&spans))),
        if status == ToolStatus::Succeeded {
            theme::muted()
        } else {
            theme::label(accent)
        },
    ));
    let mut rows = vec![Line::from(spans)];
    if pending {
        return rows;
    }
    if let Some(diff) = activity.recorded_changes() {
        rows.push(command_changes_row(diff, width));
    }
    if status == ToolStatus::Succeeded {
        let warning = footer.and_then(|s| {
            s.lines()
                .take_while(|line| *line != "last_output:")
                .find_map(|line| line.strip_prefix("shell_error_before_success: "))
        });
        if let Some(warning) = warning.or_else(|| {
            // A `!` card shows the output itself, warnings included.
            (!user_command)
                .then(|| first_warning_line(command::output(raw, false)))
                .flatten()
        }) {
            rows.push(Line::styled(
                excerpt(&format!("    {}", command::clean(warning)), 0, width),
                theme::body(p.todo),
            ));
        }
        // The user ran this to read the answer. An agent's command only
        // needs its outcome.
        if user_command {
            let (tail, cut) = console_tail(command::output(raw, false), USER_OUTPUT_ROWS);
            if cut {
                rows.push(Line::styled(
                    excerpt("    … earlier output hidden, click to open", 0, width),
                    theme::muted(),
                ));
            }
            rows.extend(tail.iter().map(|line| {
                let text = excerpt(&format!("    {line}"), 0, width);
                Line::styled(fill(&text, width), theme::body(p.text).bg(p.result_block))
            }));
        }
        return rows;
    }
    let output = if status == ToolStatus::Running {
        raw
    } else {
        command::output(raw, status == ToolStatus::Failed)
    };
    let limit = if user_command {
        USER_OUTPUT_ROWS
    } else {
        OUTPUT_ROWS
    };
    let (tail, _) = console_tail(output, limit);
    if tail.is_empty() && status == ToolStatus::Running {
        rows.push(Line::styled(
            excerpt("    Waiting for output…", 0, width),
            theme::muted(),
        ));
    }
    for line in tail {
        if status == ToolStatus::Failed && is_warning_line(&line) {
            continue;
        }
        let line = if status == ToolStatus::Failed
            && line.starts_with("Error: Permission denied by user for command: ")
        {
            "Permission denied by user"
        } else {
            &line
        };
        let text = excerpt(&format!("    {line}"), 0, width);
        let style = if status == ToolStatus::Running {
            theme::body(p.text).bg(p.result_block)
        } else {
            theme::body(p.error)
        };
        rows.push(Line::styled(fill(&text, width), style));
    }
    rows
}

/// `Changed 3 files  +12 -4` under a command that wrote to the project.
fn command_changes_row(diff: &crate::diff::FileDiff, width: usize) -> Line<'static> {
    let p = theme::palette();
    let stats = diff.stats();
    let counts = format!("  +{} -{}", stats.added, stats.removed);
    let what = match diff.file_count() {
        1 => command::clean(&diff.path),
        count => format!("{count} files"),
    };
    let label = excerpt(
        &format!("    Changed {what}"),
        0,
        width.saturating_sub(counts.width()),
    );
    let mut spans = vec![Span::styled(label, theme::muted())];
    if spans_width(&spans) + counts.width() <= width {
        spans.push(Span::styled(
            format!("  +{}", stats.added),
            theme::body(p.added),
        ));
        spans.push(Span::styled(
            format!(" -{}", stats.removed),
            theme::body(p.removed),
        ));
    }
    Line::from(spans)
}

/// Output rows under a command the agent ran.
const OUTPUT_ROWS: usize = 5;
/// Output rows under a `!` command.
const USER_OUTPUT_ROWS: usize = 20;

/// The last `limit` lines with text, and whether earlier ones were cut.
fn console_tail(output: &str, limit: usize) -> (Vec<String>, bool) {
    let mut recent = output
        .lines()
        .rev()
        .filter(|s| {
            !s.trim().is_empty()
                && !s.starts_with("[authorization]")
                && !s.starts_with("[Live output truncated:")
        })
        .map(|s| command::clean_output(s.rsplit('\r').find(|s| !s.is_empty()).unwrap_or_default()));
    let mut lines: Vec<_> = recent.by_ref().take(limit).collect();
    let cut = recent.next().is_some();
    lines.reverse();
    (lines, cut)
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    use unicode_width::UnicodeWidthStr;
    spans.iter().map(|span| span.content.width()).sum()
}

/// Files a `*** Begin Patch` body touches, in order of appearance.
pub(crate) fn patch_target_paths(patch: &str) -> Vec<String> {
    const MARKERS: [&str; 3] = ["*** Update File:", "*** Add File:", "*** Delete File:"];
    patch
        .lines()
        .filter_map(|line| {
            MARKERS
                .iter()
                .find_map(|marker| line.trim().strip_prefix(marker))
                .map(|path| path.trim().to_string())
        })
        .collect()
}

/// Left-truncates a path so the file name always stays visible.
fn shorten_path_left(path: &str, max_chars: usize) -> String {
    let count = path.chars().count();
    if count <= max_chars || max_chars < 2 {
        return path.to_string();
    }
    let tail: String = path.chars().skip(count - (max_chars - 1)).collect();
    format!("…{tail}")
}

/// The target of a file-mutating call: its path (or `first +N more` for a
/// multi-file patch) instead of the raw patch/edit payload.
fn edit_target_spans(activity: &ToolActivity, budget: usize) -> Option<Vec<Span<'static>>> {
    let mut paths: Vec<String> = match &activity.diff {
        Some(diff) => diff.files().map(|file| file.path.clone()).collect(),
        None => Vec::new(),
    };
    if paths.is_empty() && activity.name == "apply_patch" {
        let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(&activity.arguments)
        else {
            return None;
        };
        paths = patch_target_paths(map.get("input")?.as_str()?);
    }
    let first = paths.first()?;
    let extra = paths.len() - 1;
    let suffix = if extra > 0 {
        format!("  · {} files", extra + 1)
    } else {
        String::new()
    };
    let room = budget.saturating_sub(suffix.chars().count());
    let mut spans = vec![Span::styled(
        shorten_path_left(first, room),
        Style::default().fg(theme::palette().path),
    )];
    if !suffix.is_empty() {
        spans.push(Span::styled(
            suffix,
            Style::default().fg(theme::palette().muted),
        ));
    }
    Some(spans)
}

/// What the user answered, so the transcript records the decision instead of
/// only the question. Reads the question tool's own result wording.
fn question_answer(activity: &ToolActivity) -> Option<String> {
    if activity.status != ToolStatus::Succeeded {
        return None;
    }
    let result = activity.result.as_deref()?;
    result.lines().map(str::trim).find_map(|line| {
        if let Some(labels) = line.strip_prefix("Selected: ") {
            Some(labels.to_string())
        } else if let Some(text) = line.strip_prefix("Custom answer: ") {
            Some(format!("\"{text}\""))
        } else if let Some(rest) =
            line.strip_prefix("Question timed out. Automatically assumed recommended option: ")
        {
            let label = rest
                .split_once(". This was not")
                .map_or(rest, |(label, _)| label);
            Some(format!("{label} (timed out)"))
        } else if let Some(outcome) = line.strip_prefix(question_outcome::ENDED) {
            Some(outcome.to_string())
        } else if question_outcome::is_asked_line(line) {
            Some("asked separately".to_string())
        } else {
            None
        }
    })
}

pub(super) fn question_summary_spans(arguments: &str) -> Vec<Span<'static>> {
    const MAX_SHORT_QUESTION_CHARS: usize = 80;

    let Ok(serde_json::Value::Object(map)) = serde_json::from_str(arguments) else {
        return Vec::new();
    };
    let option_count = map
        .get("options")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len);
    let question = map
        .get("question")
        .or_else(|| map.get("prompt"))
        .and_then(serde_json::Value::as_str)
        .map(|text| compact_text(text, MAX_SHORT_QUESTION_CHARS))
        .filter(|text| !text.is_empty());

    let mut spans = Vec::new();
    if let Some(count) = option_count {
        spans.push(Span::styled(
            format!(" ({count} option{})", if count == 1 { "" } else { "s" }),
            Style::default().fg(theme::palette().dim),
        ));
    }
    if let Some(question) = question {
        spans.push(Span::styled(
            "  · ".to_string(),
            Style::default().fg(theme::palette().dim),
        ));
        spans.push(Span::styled(
            question,
            Style::default().fg(theme::palette().text),
        ));
    }
    spans
}

pub(super) fn pending_permission_command(app: &AppState) -> Option<&str> {
    match app.modal.as_ref() {
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::Once,
                command,
                ..
            },
        )) => Some(
            command
                .rsplit_once("\nAlways ask · ")
                .map_or(command.as_str(), |(cmd, _)| cmd),
        ),
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt { command, .. },
        )) => Some(
            command
                .rsplit_once("\nNeeds approval · ")
                .map_or(command.as_str(), |(cmd, _)| cmd),
        ),
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::SandboxEscalationPrompt { command, .. },
        )) => Some(command.as_str()),
        // Built-in web-tool domain prompts mark pending cards the same way, keyed
        // on the URL (the tool's `url` argument).
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::WebDomainPrompt { url, .. },
        )) => Some(url.as_str()),
        // An extension tool prompt is keyed on its args preview,
        // matching the primary-arg text a generic tool card shows.
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::ExtensionToolPrompt { args_preview, .. },
        )) => Some(args_preview.as_str()),
        _ => None,
    }
}

pub(super) fn tool_waits_for_permission(
    activity: &ToolActivity,
    permission_command: Option<&str>,
) -> bool {
    permission_command.is_some_and(|command| {
        crate::tui::app::tool_waits_for_permission_command(activity, command)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandWorkflow {
    Format,
    Lint,
    Test,
    Build,
    Check,
    Git,
}

impl CommandWorkflow {
    fn label(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Lint => "lint",
            Self::Test => "test",
            Self::Build => "build",
            Self::Check => "check",
            Self::Git => "git",
        }
    }
}

// These are display labels only. Permission matching and the detail view
// continue to use the exact registered name, including for external tools.
fn builtin_label(name: &str) -> &str {
    match name {
        "apply_patch" => "Apply patch",
        "bash" => "Terminal",
        "discover_tools" => "Find tools",
        "edit" => "Edit",
        "glob" => "Find files",
        "grep" => "Search",
        "goal_complete" => "Goal completion",
        "memory_write" => "Write memory",
        "peers" => "Other agents",
        "project_info" => "Project info",
        "question" => "Question",
        "read" => "Read",
        "read_docs" => "Read docs",
        "read_files" => "Read files",
        "read_region" => "Read region",
        "read_symbol" => "Read symbol",
        "recall" => "Recall",
        "set_session_title" => "Chat title",
        "skill" => "Skill",
        "symbol_search" => "Find symbol",
        "tasks" => "Background tasks",
        "terminal" => "Interactive terminal",
        "webfetch" => "Web page",
        "websearch" => "Web search",
        "write" => "Write",
        _ => name,
    }
}

// Both the regular and linear transcript need the operation and its subject.
// Parsing the first argument of a draft can show episode_action or an entire
// checklist. Decode just once here, leaving other tools' arguments lazy.
#[derive(Debug)]
pub(super) enum ToolHeading<'a> {
    Plan {
        label: &'static str,
        subject: Option<(&'static str, String)>,
    },
    Other(&'a ToolActivity),
}

impl<'a> ToolHeading<'a> {
    pub(super) fn new(activity: &'a ToolActivity) -> Self {
        let name = activity.name.as_str();
        if !name.starts_with("plan_") && name != "start_new_plan" {
            return Self::Other(activity);
        }
        let args =
            serde_json::from_str::<serde_json::Value>(&activity.arguments).unwrap_or_default();
        let operation = args["operation"].as_str().unwrap_or_default();
        let Some((action, completed, key)) = plan_action(name, operation) else {
            return Self::Other(activity);
        };
        let label = if activity.status == ToolStatus::Succeeded {
            completed
        } else {
            action
        };
        let subject = args[key].as_str().map(|text| (key, text.to_owned()));
        Self::Plan { label, subject }
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Plan { label, .. } => (*label).to_owned(),
            Self::Other(tool) => tool_activity_display_name(tool),
        }
    }

    pub(super) fn argument(self) -> Option<(String, String)> {
        match self {
            Self::Plan { subject, .. } => subject.map(|(key, text)| (key.to_owned(), text)),
            Self::Other(tool) if tool.name == "set_session_title" => {
                let args = serde_json::from_str::<serde_json::Value>(&tool.arguments).ok()?;
                Some(("title".into(), args["title"].as_str()?.into()))
            }
            Self::Other(tool) => primary_arg_value(&tool.arguments),
        }
    }
}

/// The requested action, its successful receipt, and the identifying operand.
fn plan_action(name: &str, operation: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match (name, operation) {
        ("plan_replace_draft", _) => ("Draft plan", "Drafted plan", "title"),
        ("plan_patch_section", "remove") => ("Remove section", "Removed section", "heading"),
        ("plan_patch_section", "move") => ("Move section", "Moved section", "heading"),
        ("plan_patch_section" | "plan_set_section", _) => {
            ("Update section", "Updated section", "heading")
        }
        ("plan_tasks", "inspect") => ("Inspect tasks", "Inspected tasks", ""),
        ("plan_tasks", "insert") | ("plan_add_task", _) => ("Add task", "Added task", "text"),
        ("plan_tasks", "update" | "configure") => ("Update task", "Updated task", "target"),
        ("plan_tasks", "remove") => ("Remove task", "Removed task", "target"),
        ("plan_tasks", "check") => ("Check off task", "Checked off task", "target"),
        ("plan_tasks", "uncheck") => ("Reopen task", "Reopened task", "target"),
        ("plan_tasks", "remove_phase") => ("Remove phase", "Removed phase", "phase"),
        ("plan_tasks", "move_phase") => ("Move phase", "Moved phase", "phase"),
        ("plan_tasks", _) => ("Plan tasks", "Plan tasks", "target"),
        ("plan_findings", "add") => ("Record finding", "Recorded finding", "issue"),
        ("plan_findings", "associate") => ("Link finding", "Linked finding", "finding"),
        ("plan_findings", "resolve") => ("Resolve finding", "Resolved finding", "finding"),
        ("plan_findings", _) => ("Plan findings", "Plan findings", "finding"),
        ("plan_set_title", _) => ("Rename plan", "Renamed plan", "title"),
        ("plan_add_phase", _) => ("Add phase", "Added phase", "name"),
        // A successful offer may have been declined.
        ("start_new_plan", _) => ("Offer new plan", "Offered new plan", "summary"),
        _ => return None,
    })
}

pub(super) fn tool_activity_display_name(activity: &ToolActivity) -> String {
    if activity.is_task_update() {
        return "Tasks".to_string();
    }
    if activity.name == "bash"
        && let Some(command) = bash_command_from_args(&activity.arguments)
        && let Some(workflow) = classify_command_workflow(&command)
    {
        return workflow.label().to_string();
    }
    // Surface which subagent a delegation runs, so `agent` rows read
    // `agent:explore` rather than a bare `agent`.
    if activity.name == "agent"
        && let Ok(args) = serde_json::from_str::<serde_json::Value>(&activity.arguments)
    {
        if let Some(count) = crate::tool::delegation_batch_len(&args) {
            return format!("agent:{count} task{}", if count == 1 { "" } else { "s" });
        }
        if let Some(subagent) = args.get("agent").and_then(serde_json::Value::as_str) {
            return format!("agent:{subagent}");
        }
    }
    builtin_label(&activity.name).to_owned()
}

fn delegated_agent_model(activity: &ToolActivity) -> Option<&str> {
    (activity.name == "agent")
        .then(|| activity.delegated_model_name())
        .flatten()
}

fn bash_command_from_args(arguments: &str) -> Option<String> {
    let serde_json::Value::Object(map) = serde_json::from_str(arguments).ok()? else {
        return None;
    };
    map.get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(ToString::to_string)
}

fn classify_command_workflow(command: &str) -> Option<CommandWorkflow> {
    let words = display_shell_words(command)?;
    if words.iter().any(|word| display_word_may_execute(word)) {
        return None;
    }
    if words.iter().any(|word| is_shell_control_word(word)) {
        return None;
    }

    let mut index = skip_env_prefix(&words);
    let program = words.get(index)?.as_str();
    match program {
        "cargo" => {
            index += 1;
            if words
                .get(index)
                .is_some_and(|word| word.starts_with('+') && word.len() > 1)
            {
                index += 1;
            }
            match words.get(index).map(String::as_str) {
                Some("fmt") => Some(CommandWorkflow::Format),
                Some("clippy") => Some(CommandWorkflow::Lint),
                Some("test") => Some(CommandWorkflow::Test),
                Some("build") => Some(CommandWorkflow::Build),
                Some("check") => Some(CommandWorkflow::Check),
                _ => None,
            }
        }
        "git" => {
            index += 1;
            index = skip_git_global_options(&words, index);
            match words.get(index).map(String::as_str) {
                Some("status" | "diff") => Some(CommandWorkflow::Git),
                _ => None,
            }
        }
        _ => None,
    }
}

fn display_shell_words(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let mut in_single_quote = false;
    let mut in_double_quote = false;

    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double_quote => in_single_quote = !in_single_quote,
            '"' if !in_single_quote => in_double_quote = !in_double_quote,
            '\\' if !in_single_quote => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '\n' | '\r' if !in_single_quote && !in_double_quote => {
                push_display_word(&mut words, &mut current);
                words.push(ch.to_string());
            }
            ch if ch.is_whitespace() && !in_single_quote && !in_double_quote => {
                push_display_word(&mut words, &mut current);
            }
            ch if display_control_char(ch) && !in_single_quote && !in_double_quote => {
                push_display_word(&mut words, &mut current);
                if matches!(ch, '&' | '|' | '>') && chars.peek().is_some_and(|next| *next == ch) {
                    let next = chars.next().unwrap_or(ch);
                    words.push(format!("{ch}{next}"));
                } else {
                    words.push(ch.to_string());
                }
            }
            _ => current.push(ch),
        }
    }

    if in_single_quote || in_double_quote {
        return None;
    }
    push_display_word(&mut words, &mut current);
    Some(words)
}

fn push_display_word(words: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        words.push(std::mem::take(current));
    }
}

fn display_control_char(ch: char) -> bool {
    matches!(ch, '|' | '&' | ';' | '<' | '>')
}

fn is_shell_control_word(word: &str) -> bool {
    matches!(
        word,
        "|" | "|&" | "||" | "&" | "&&" | ";" | "\n" | "\r" | "<" | ">" | ">>"
    )
}

fn display_word_may_execute(word: &str) -> bool {
    word.contains("$(") || word.contains('`') || word.contains("<(") || word.contains(">(")
}

fn skip_env_prefix(words: &[String]) -> usize {
    let mut index = 0;
    while words
        .get(index)
        .is_some_and(|word| is_display_env_assignment(word))
    {
        index += 1;
    }
    if words.get(index).is_some_and(|word| word == "env") {
        index += 1;
        while let Some(word) = words.get(index) {
            if is_display_env_assignment(word) {
                index += 1;
            } else if matches!(word.as_str(), "-u" | "--unset") {
                index = index.saturating_add(2);
            } else if word.starts_with("-u") && word.len() > 2 {
                index += 1;
            } else {
                break;
            }
        }
    }
    index
}

fn is_display_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn skip_git_global_options(words: &[String], mut index: usize) -> usize {
    while let Some(word) = words.get(index) {
        match word.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                index = index.saturating_add(2);
            }
            _ if word.starts_with("--git-dir=")
                || word.starts_with("--work-tree=")
                || word.starts_with("--namespace=") =>
            {
                index += 1;
            }
            _ => break,
        }
    }
    index
}

fn command_summary_footer(text: &str) -> Option<&str> {
    let index = crate::tool::command_summary_footer_start(text)?;
    Some(text[index + crate::tool::COMMAND_SUMMARY_MARKER.len()..].trim_start_matches(['\r', '\n']))
}

fn first_warning_line(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|line| is_warning_line(line))
}

fn is_warning_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("warning") else {
        return false;
    };
    rest.is_empty() || matches!(rest.chars().next(), Some(':') | Some('[') | Some(' '))
}

/// The (key, value) pair promoted to the tool one-liner: the first
/// `PRIMARY_ARG_KEYS` hit, falling back to the first argument present.
pub(super) fn primary_arg_value(arguments: &str) -> Option<(String, String)> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str(arguments) else {
        let compact = compact_text(arguments, 64);
        if compact.is_empty() || compact == "{}" {
            return None;
        }
        return Some(("raw".to_string(), compact));
    };
    if let Some(names) = batch_task_names(&map) {
        return Some(("tasks".to_string(), names));
    }
    let key = PRIMARY_ARG_KEYS
        .iter()
        .find(|key| map.contains_key(**key))
        .map(|key| key.to_string())
        .or_else(|| map.keys().next().cloned())?;
    let value = map.get(&key)?;
    if key == "todos" {
        return Some((key, todo_summary_text(value)));
    }
    let text = json_value_text(value);
    if text.is_empty() {
        return None;
    }
    Some((key, text))
}

/// The tasks one `agent` call declares together, by name.
fn batch_task_names(arguments: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let names: Vec<&str> = arguments
        .get("tasks")?
        .as_array()?
        .iter()
        .filter(|task| task.get("agent").is_some())
        .filter_map(|task| task.get("id")?.as_str())
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Keys promoted to the prominent first position of a tool card, in order.
const PRIMARY_ARG_KEYS: [&str; 7] = [
    "command",
    "op",
    "file_path",
    "path",
    "pattern",
    "query",
    "prompt",
];

/// Renders tool arguments as a styled summary line instead of raw JSON:
/// the primary value (command, path, pattern) gets a semantic color and the
/// remaining keys trail behind it dimmed.
#[cfg(test)]
pub(crate) fn arg_summary_lines(arguments: &str) -> Vec<Line<'static>> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str(arguments) else {
        let compact = compact_text(arguments, 160);
        if compact.is_empty() || compact == "{}" {
            return Vec::new();
        }
        return vec![Line::from(Span::styled(
            compact,
            Style::default().fg(theme::palette().muted),
        ))];
    };
    if map.is_empty() {
        return Vec::new();
    }

    let primary_key = PRIMARY_ARG_KEYS
        .iter()
        .find(|key| map.contains_key(**key))
        .map(|key| key.to_string())
        .or_else(|| map.keys().next().cloned());

    let mut spans: Vec<Span<'static>> = Vec::new();
    if let Some(key) = &primary_key
        && let Some(value) = map.get(key)
    {
        spans.extend(primary_arg_spans(key, value));
    }

    let rest: Vec<String> = map
        .iter()
        .filter(|(key, _)| Some(*key) != primary_key.as_ref())
        .map(|(key, value)| format!("{key} {}", json_value_text(value)))
        .collect();
    if !rest.is_empty() {
        if !spans.is_empty() {
            spans.push(Span::styled(
                "  ·  ".to_string(),
                Style::default().fg(theme::palette().dim),
            ));
        }
        spans.push(Span::styled(
            rest.join(" · "),
            Style::default().fg(theme::palette().dim),
        ));
    }
    if spans.is_empty() {
        Vec::new()
    } else {
        vec![Line::from(spans)]
    }
}

pub(super) fn primary_arg_spans(key: &str, value: &serde_json::Value) -> Vec<Span<'static>> {
    let text = json_value_text(value);
    match key {
        "command" => vec![
            Span::styled(
                "$ ".to_string(),
                Style::default()
                    .fg(theme::palette().command)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(text, Style::default().fg(theme::palette().command)),
        ],
        "file_path" | "path" => vec![Span::styled(
            text,
            Style::default().fg(theme::palette().path),
        )],
        "pattern" | "query" => vec![Span::styled(
            text,
            Style::default().fg(theme::palette().user),
        )],
        "todos" => vec![Span::styled(
            text,
            Style::default().fg(theme::palette().todo),
        )],
        _ => vec![Span::styled(
            text,
            Style::default().fg(theme::palette().text),
        )],
    }
}

/// One-line summary for the todowrite tool's `todos` array: the in-progress
/// item's content (the most informative single line), or a count when none is
/// in progress. Falls back to a count for malformed arrays.
pub(super) fn todo_summary_text(value: &serde_json::Value) -> String {
    let Some(items) = value.as_array() else {
        return "updating".to_string();
    };
    if let Some(content) = items.iter().find_map(|item| {
        let content = item.get("content")?.as_str()?.trim();
        (item.get("status")? == "in_progress" && !content.is_empty()).then_some(content)
    }) {
        return content.to_string();
    }
    let done = items
        .iter()
        .filter(|item| item["status"] == "completed")
        .count();
    if items.is_empty() {
        "empty list".to_string()
    } else {
        format!("{done}/{} complete", items.len())
    }
}

pub(super) fn json_value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub(super) fn tool_status_style(status: ToolStatus) -> (Color, Color) {
    let accent = match status {
        ToolStatus::Running => theme::palette().todo,
        ToolStatus::Succeeded => theme::palette().success,
        ToolStatus::Failed | ToolStatus::Interrupted => theme::palette().error,
    };
    (accent, theme::palette().tool_block)
}

/// Match the web command card, including a real zero and half-up tenths.
fn format_command_duration(millis: u64) -> String {
    if millis < 1_000 {
        return format!("{millis} ms");
    }
    if millis < 60_000 {
        let tenths = (millis + 50) / 100;
        return format!("{}.{} s", tenths / 10, tenths % 10);
    }
    let seconds = millis / 1_000;
    let minutes = seconds / 60;
    let tail = format!("{}m {}s", minutes % 60, seconds % 60);
    if minutes >= 60 {
        format!("{}h {tail}", minutes / 60)
    } else {
        tail
    }
}

pub(crate) fn tool_duration(activity: &ToolActivity) -> Option<String> {
    let duration = activity.display_duration()?;
    if activity.is_command() {
        return Some(format_command_duration(duration.as_millis() as u64));
    }
    Some(format_duration(duration))
}

pub(super) fn format_duration(duration: std::time::Duration) -> String {
    let millis = duration.as_millis();
    if duration > std::time::Duration::ZERO && millis == 0 {
        "<1ms".to_string()
    } else if millis < 1_000 {
        format!("{millis}ms")
    } else if millis >= 60_000 {
        AppState::format_elapsed_label(duration)
    } else {
        format!("{:.1}s", millis as f64 / 1_000.0)
    }
}

/// Duration worth showing on a tool row: `None` below 100ms (instant local
/// tools whose `<1ms`/`12ms` stamps only add noise), the formatted string
/// otherwise. Slow calls keep their duration so a long-running tool still reads.
fn meaningful_duration(activity: &ToolActivity) -> Option<String> {
    if activity.is_command() {
        return tool_duration(activity);
    }
    let duration = activity.display_duration()?;
    (duration >= std::time::Duration::from_millis(100)).then(|| format_duration(duration))
}

pub(super) fn compact_text(text: &str, max_chars: usize) -> String {
    let flattened = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= max_chars {
        flattened
    } else {
        format!(
            "{}...",
            flattened.chars().take(max_chars).collect::<String>()
        )
    }
}

#[cfg(test)]
mod reused_read_label_tests {
    use super::*;
    use std::time::Instant;

    fn read_activity(result: Option<&str>) -> ToolActivity {
        let mut activity = ToolActivity::new(
            "call-1".to_string(),
            "read".to_string(),
            r#"{"path":"src/main.rs"}"#.to_string(),
            Instant::now(),
        );
        activity.status = ToolStatus::Succeeded;
        activity.result = result.map(str::to_string);
        activity
    }

    fn summary_text(activity: &ToolActivity) -> String {
        tool_activity_summary_spans(activity, None, 0, 200, None)
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn reuse_pointer_result_shows_reused_label() {
        let result = format!(
            "{} src/main.rs lines 1-10 — unchanged since tool call-0",
            crate::agent::REUSED_READ_MARKER
        );
        assert!(summary_text(&read_activity(Some(&result))).contains("reused previous inspection"));
    }

    #[test]
    fn normal_read_result_has_no_reused_label() {
        assert!(
            !summary_text(&read_activity(Some("1: fn main() {}")))
                .contains("reused previous inspection")
        );
    }
}

#[cfg(test)]
mod command_workflow_tests {
    use super::*;

    #[test]
    fn classifies_cargo_workflows() {
        assert_eq!(
            classify_command_workflow("cargo fmt --all -- --check"),
            Some(CommandWorkflow::Format)
        );
        assert_eq!(
            classify_command_workflow("cargo clippy --all-targets -- -D warnings"),
            Some(CommandWorkflow::Lint)
        );
        assert_eq!(
            classify_command_workflow("cargo test --locked"),
            Some(CommandWorkflow::Test)
        );
        assert_eq!(
            classify_command_workflow("cargo build --release --locked"),
            Some(CommandWorkflow::Build)
        );
        assert_eq!(
            classify_command_workflow("cargo check"),
            Some(CommandWorkflow::Check)
        );
    }

    #[test]
    fn classifies_env_prefixed_and_toolchain_cargo_commands() {
        assert_eq!(
            classify_command_workflow("RUSTFLAGS='-D warnings' cargo test --locked"),
            Some(CommandWorkflow::Test)
        );
        assert_eq!(
            classify_command_workflow("env CARGO_TERM_COLOR=never cargo +nightly clippy"),
            Some(CommandWorkflow::Lint)
        );
    }

    #[test]
    fn leaves_unknown_or_complex_shell_commands_generic() {
        assert_eq!(classify_command_workflow("cargo metadata"), None);
        assert_eq!(classify_command_workflow("cargo test && cargo fmt"), None);
        assert_eq!(classify_command_workflow("cargo test\ncargo fmt"), None);
        assert_eq!(classify_command_workflow("cargo test\rcargo fmt"), None);
        assert_eq!(
            classify_command_workflow("FOO=$(touch pwned) cargo test"),
            None
        );
    }

    #[test]
    fn classifies_read_only_git_shell_fallbacks() {
        assert_eq!(
            classify_command_workflow("git status --short"),
            Some(CommandWorkflow::Git)
        );
        assert_eq!(
            classify_command_workflow("git -C crate diff --stat"),
            Some(CommandWorkflow::Git)
        );
        assert_eq!(classify_command_workflow("git push origin main"), None);
    }
}

#[cfg(test)]
mod edit_row_tests {
    use super::*;

    #[test]
    fn patch_target_paths_lists_every_touched_file() {
        let patch = "*** Begin Patch\n*** Update File: a/b.rs\n@@\n-x\n+y\n*** Add File: c.txt\n+hi\n*** End Patch";
        assert_eq!(patch_target_paths(patch), vec!["a/b.rs", "c.txt"]);
    }

    #[test]
    fn long_paths_keep_their_file_name() {
        assert_eq!(shorten_path_left("src/very/deep/file.rs", 10), "…p/file.rs");
    }

    #[test]
    fn a_running_server_task_shows_its_latest_step() {
        let row = |name: &str, status, output: &str| {
            let started = std::time::Instant::now();
            let mut activity = ToolActivity::new("1".into(), name.into(), "{}".into(), started);
            activity.status = status;
            activity.result = Some(output.into());
            tool_activity_summary_spans(&activity, None, 0, 100, None)
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        let running = ToolStatus::Running;
        assert!(row("mcp__ci__build", running, "Compiling 60%").contains("  · Compiling 60%"));
        let allowed = "[authorization] allow · high · x";
        assert!(!row("mcp__ci__build", running, allowed).contains("allow"));
        assert!(!row("mcp__ci__build", ToolStatus::Succeeded, "passed").contains("passed"));
        assert!(!row("agent", running, "reading").contains("reading"));
    }

    #[test]
    fn live_output_ignores_authorization_markers() {
        let text = "partial output\n[authorization] allow · high · x";
        assert_eq!(console_tail(text, OUTPUT_ROWS).0, ["partial output"]);
    }
}
