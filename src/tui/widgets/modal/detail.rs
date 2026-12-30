use super::common::*;
use super::common::{ModalCaches, ModalLines, ModalScrollView};
use super::context::*;
use super::*;
use crate::tui::{event::ToolTab, tool_find::Matches, widgets::command};

pub(super) fn render_tool_detail(f: &mut Frame, area: Rect, app: &AppState, tool_id: &str) {
    let Some(activity) = app.tool_activity(tool_id) else {
        render_modal_notice(
            f,
            area,
            "Tool Detail",
            "Tool activity is no longer available.",
        );
        return;
    };

    let mut title = tool_title(activity);
    if let Some(target) =
        crate::tui::widgets::text::ReadTarget::from_tool(activity, &app.workspace.project_root)
    {
        let room = usize::from(area.width).saturating_sub(title.len() + 5);
        if room >= 10 {
            title.push_str(" · ");
            title.push_str(&target.label(None, room));
        }
    }
    let body_width = area.width.saturating_sub(6) as usize;
    let (header, mut body_lines) = tool_page(app, activity, body_width);
    let ui = &app.modal_ui;
    let hits = ui
        .tool_find
        .as_ref()
        .map(|find| find.matches(&body_lines))
        .unwrap_or_default();
    let footer_lines = [tool_detail_footer(app, activity, body_width, &hits)];
    let regions = split_scrollable_modal_lines(area, &header, &footer_lines);
    ui.tool_tab_targets
        .set(tool_tab_targets(regions.header, &header));
    render_modal_chrome(f, area, &title, &regions, &header, &footer_lines);
    let mut body = regions.body;
    if let Some(frame) = terminal_frame(app, activity, body) {
        body = frame.inner(body);
        f.render_widget(frame, regions.body);
    }

    // Keep the original line in the mouse and resize cache. Otherwise
    // changing a highlight looks like a change to the command output.
    let original = hits.hit.map(|(i, bytes)| {
        use crate::tui::text_bounds::grapheme_index_after_byte;
        let text = body_lines[i].to_string();
        let start = grapheme_index_after_byte(&text, bytes.start + 1).saturating_sub(1);
        let end = grapheme_index_after_byte(&text, bytes.end);
        let style = Style::default()
            .bg(theme::palette().selection_bg)
            .add_modifier(Modifier::UNDERLINED);
        let marked =
            crate::tui::widgets::text::style_grapheme_range(&body_lines[i], start..end, style);
        (i, std::mem::replace(&mut body_lines[i], marked))
    });
    render_scroll_body(
        f,
        body,
        &body_lines,
        ui.modal_selection.map(|s| s.range()),
        ui.modal_scroll,
    );
    if let Some((i, line)) = original {
        body_lines[i] = line;
    }
    ui.modal_body_rect.set(Some(body));
    *ui.modal_body_lines.borrow_mut() = body_lines;
}

fn tool_detail_footer(
    app: &AppState,
    activity: &ToolActivity,
    width: usize,
    hits: &Matches,
) -> Line<'static> {
    let Some(find) = &app.modal_ui.tool_find else {
        return footer_hint_line(tool_hints(Some(activity)));
    };
    let count = if find.filter.text.is_empty() {
        String::new()
    } else if hits.count == 0 {
        "No matches".to_owned()
    } else {
        format!("{}/{}", hits.current, hits.count)
    };
    use unicode_width::UnicodeWidthStr;
    // Reserve room for the query, its caret and the hit count before adding keys.
    let hints = crate::tui::widgets::key_hints::text(
        &[
            ("Enter", "next"),
            ("Up/Down", "move"),
            ("Shift+Enter", "prev"),
            ("Esc", "done"),
        ],
        width.saturating_sub(
            9 + count.width() + (find.filter.text.width() + 1).max(8).min(width / 2),
        ),
    );
    let hints = format!("  {hints}");
    let field = crate::tui::widgets::text::filter_field(
        find.filter.parts(),
        width.saturating_sub(7 + count.len() + hints.width()),
    );
    let p = theme::palette();
    Line::from(vec![
        Span::styled("Find ", theme::label(p.tool)),
        Span::styled(field, theme::body(p.text)),
        Span::styled(format!("  {count}"), theme::label(p.todo)),
        Span::styled(hints, theme::muted()),
    ])
}

fn block_detail_lines(item: &TranscriptItem, area: Rect) -> Vec<Line<'static>> {
    let body = crate::copy::body_text_for(item);
    if let TranscriptItem::CompletionReport(report) = item {
        // These are literal rows, including paths and shell punctuation.
        let mut lines: Vec<_> = body
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect();
        if let Some(run) = &report.verification
            && !run.checks.is_empty()
        {
            lines.push(Line::default());
            lines.push(Line::styled(
                "Recorded checks",
                theme::label(theme::palette().tool),
            ));
            for check in &run.checks {
                append_check(&mut lines, check);
            }
        }
        return lines;
    }
    let mut lines = transcript::render_markdown(&body, area.width.saturating_sub(6) as usize);
    if lines.is_empty() {
        lines.push(Line::styled("(empty)", theme::dim()));
    }
    lines
}

fn append_check(
    lines: &mut Vec<Line<'static>>,
    check: &crate::verification::VerificationCheckRecord,
) {
    use crate::verification::VerificationCheckStatus as Status;
    let palette = theme::palette();
    let (label, color) = match check.status {
        Status::Pending
            if check.exit_code.is_some()
                || (check.attempt_count > 0 && check.terminal_reason_kind.is_none()) =>
        {
            ("unconfirmed", palette.progress)
        }
        Status::Pending => ("not run", palette.muted),
        Status::Passed if check.exit_code == Some(0) => ("passed", palette.success),
        Status::Passed => ("unconfirmed", palette.progress),
        Status::Failed => ("failed", palette.error),
        Status::TimedOut => ("timed out", palette.error),
    };
    let mut result = vec![Span::styled(label, theme::label(color))];
    // A shell fallback may exit successfully after the actual test failed.
    if let Some(code) = check.exit_code
        && (code != 0 || check.status != Status::Failed)
    {
        result.push(Span::raw(format!(" · exit {code}")));
    }
    if check.attempt_count > 1 {
        result.push(Span::raw(format!(" · {} attempts", check.attempt_count)));
    }
    lines.push(Line::from(result));
    let command = crate::util::ansi::strip_terminal_controls(&check.command);
    let command = crate::redact::redact(&command);
    for (i, line) in command.lines().enumerate() {
        let prompt = if i == 0 { "$ " } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(prompt, theme::dim()),
            Span::raw(line.to_owned()),
        ]));
    }
}

pub(super) fn max_block_detail_scroll(area: Rect, app: &AppState, index: usize) -> u16 {
    match app.transcript.get(index) {
        Some(TranscriptItem::ToolActivity(activity)) => max_tool_detail_scroll(area, activity, app),
        Some(item) => scrollable_modal_max_scroll(
            area,
            &[],
            &[footer_hint_line(footer_hints(app))],
            &block_detail_lines(item, area),
        ),
        None => 0,
    }
}

pub(super) fn render_block_detail(f: &mut Frame, area: Rect, app: &AppState, item_index: usize) {
    let Some(item) = app.transcript.get(item_index) else {
        render_modal_notice(
            f,
            area,
            "Block Detail",
            "Transcript block is no longer available.",
        );
        return;
    };

    if let TranscriptItem::ToolActivity(activity) = item {
        render_tool_detail(f, area, app, &activity.id);
        return;
    }

    let body_lines = block_detail_lines(item, area);
    let footer_lines = vec![footer_hint_line(footer_hints(app))];
    render_scrollable_modal(
        f,
        area,
        &block_detail_title(item),
        ModalLines {
            header: &[],
            body: &body_lines,
            footer: &footer_lines,
        },
        ModalScrollView {
            scroll: app.modal_ui.modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

struct FindingPage {
    title: String,
    body: Vec<Line<'static>>,
    footer: Line<'static>,
}

fn finding_page(area: Rect, app: &AppState, index: usize) -> Option<FindingPage> {
    let ordered = app.plan.findings_in_severity_order();
    // Clamp to the live count so a list that shrank while the modal was open
    // shows the last finding rather than an empty "no longer available" pane.
    let index = index.min(ordered.len().saturating_sub(1));
    let finding = ordered.get(index)?;

    let title = format!(
        "Finding {}/{} · {}",
        index + 1,
        ordered.len(),
        finding.severity.label()
    );
    let body = plan_finding_detail_lines(finding, area.width.saturating_sub(6) as usize);

    let has_evidence = finding
        .source_ids
        .iter()
        .any(|id| app.tool_activity(id).is_some());
    let mut hints: Vec<(&str, &str)> = vec![("Left/Right", "findings")];
    if has_evidence {
        hints.push(("Enter", "open evidence"));
    }
    hints.push(("d-click", "copy word"));
    hints.push(("Esc", "close"));
    Some(FindingPage {
        title,
        body,
        footer: footer_hint_line(&hints),
    })
}

pub(super) fn max_finding_scroll(area: Rect, app: &AppState, index: usize) -> u16 {
    finding_page(area, app, index).map_or(0, |page| {
        scrollable_modal_max_scroll(area, &[], &[page.footer], &page.body)
    })
}

pub(super) fn render_plan_finding_detail(f: &mut Frame, area: Rect, app: &AppState, index: usize) {
    let Some(FindingPage {
        title,
        body,
        footer,
    }) = finding_page(area, app, index)
    else {
        render_modal_notice(f, area, "Finding", "Finding is no longer available.");
        return;
    };
    render_scrollable_modal(
        f,
        area,
        &title,
        ModalLines {
            header: &[],
            body: &body,
            footer: &[footer],
        },
        ModalScrollView {
            scroll: app.modal_ui.modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

/// The scrollable body of the finding-detail modal: severity/location/status/
/// task header, then the issue, required-fix, acceptance, and evidence
/// sections. Pure data shaping so it can be asserted without a backend.
pub(super) fn plan_finding_detail_lines(
    finding: &crate::plan::Finding,
    body_width: usize,
) -> Vec<Line<'static>> {
    let severity_color = crate::tui::widgets::plan::severity_color(finding.severity);
    let mut body = vec![kv("severity", finding.severity.label(), severity_color)];
    if let Some(loc) = finding.location_label() {
        body.push(kv("location", &loc, theme::palette().text));
    }
    if finding.resolved {
        body.push(kv("status", "resolved", theme::palette().muted));
    }
    body.push(kv(
        "task",
        finding
            .task
            .as_deref()
            .unwrap_or(crate::plan::FINDING_UNASSIGNED),
        theme::palette().text,
    ));

    let section = |label: &str, text: &str, body: &mut Vec<Line<'static>>| {
        body.push(Line::from(""));
        body.push(Line::from(Span::styled(
            label.to_string(),
            theme::label(theme::palette().tool),
        )));
        body.extend(transcript::render_markdown(text, body_width));
    };
    section("issue", &finding.issue, &mut body);
    section("required fix", &finding.required_fix, &mut body);
    if !finding.acceptance_tests.is_empty() {
        body.push(Line::from(""));
        body.push(Line::from(Span::styled(
            "acceptance".to_string(),
            theme::label(theme::palette().tool),
        )));
        for test in &finding.acceptance_tests {
            body.push(Line::from(format!("• {test}")));
        }
    }
    if !finding.source_ids.is_empty() {
        body.push(Line::from(""));
        body.push(kv(
            "evidence",
            &finding.source_ids.join(", "),
            theme::palette().muted,
        ));
    }
    body
}

pub(super) fn block_detail_title(item: &TranscriptItem) -> String {
    match item {
        TranscriptItem::UserMessage { .. }
        | TranscriptItem::ReviewMessage { .. }
        | TranscriptItem::UserImageMessage { .. } => "User Message".to_string(),
        TranscriptItem::FollowUpMessage(message) => {
            format!("Follow-up · {}", message.state.label())
        }
        TranscriptItem::QueuedUserMessage { delivery, .. } => match delivery {
            crate::tui::app::FollowUpDelivery::Steer => "Steering Message".to_string(),
            crate::tui::app::FollowUpDelivery::Queue
            | crate::tui::app::FollowUpDelivery::NextTurn => "Queued Message".to_string(),
        },
        TranscriptItem::AssistantMessage { .. } => "Assistant Message".to_string(),
        TranscriptItem::ReasoningSummary { .. } => "Thinking".to_string(),
        TranscriptItem::ToolActivity(activity) => tool_title(activity),
        TranscriptItem::ExecutionGroup { .. } => "Execution Group".to_string(),
        TranscriptItem::CommandOutput { kind, .. } => match kind {
            crate::tui::event::CommandOutputKind::Status => "Status".to_string(),
            crate::tui::event::CommandOutputKind::CompactionStatus => {
                "Context Compacted".to_string()
            }
            crate::tui::event::CommandOutputKind::Error => "Command Error".to_string(),
        },
        TranscriptItem::CompletionReport(_) => "Completion Report".to_string(),
        TranscriptItem::Error { error } => format!("Error: {}", error.title),
        TranscriptItem::Edit { .. } => "Edit".to_string(),
        TranscriptItem::TodoUpdate { .. } => "Todo Update".to_string(),
        TranscriptItem::WorkLog { .. } => "Work Note".to_string(),
        TranscriptItem::PeerMessage {
            session_id,
            outgoing,
            ..
        } => {
            if *outgoing {
                format!("Peer Message → #{session_id}")
            } else {
                format!("Peer Message ← #{session_id}")
            }
        }
    }
}

pub(super) fn render_diff_preview(f: &mut Frame, area: Rect, app: &AppState, tool_id: &str) {
    let Some(activity) = app.tool_activity(tool_id) else {
        render_modal_notice(f, area, "Diff", "Tool activity is no longer available.");
        return;
    };
    let Some(diff) = activity.diff.as_ref() else {
        render_modal_notice(f, area, "Diff", "This tool has no associated diff.");
        return;
    };

    // render_scrollable_modal clamps the scroll on *wrapped* rows, so a diff
    // line wider than the modal stays reachable — the old logical-line clamp
    // here left the tail of any wrapped line below the fold.
    let title = if diff.file_count() == 1 {
        format!("Diff: {}", diff.path)
    } else {
        format!("Diff: {} files", diff.file_count())
    };
    let footer_lines = vec![footer_hint_line(SCROLL_COPY)];
    render_scrollable_modal(
        f,
        area,
        &title,
        ModalLines {
            header: &[],
            body: &diff_lines(diff),
            footer: &footer_lines,
        },
        ModalScrollView {
            scroll: app.modal_ui.modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

pub(super) fn max_diff_preview_scroll(area: Rect, diff: &FileDiff) -> u16 {
    let footer_lines = vec![footer_hint_line(SCROLL_COPY)];
    scrollable_modal_max_scroll(area, &[], &footer_lines, &diff_lines(diff))
}

pub(super) fn diff_lines(diff: &FileDiff) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, file) in diff.files().enumerate() {
        if index > 0 {
            lines.push(Line::from(""));
        }
        lines.extend(single_file_diff_lines(file));
    }
    lines
}

fn single_file_diff_lines(diff: &FileDiff) -> Vec<Line<'static>> {
    let mut lines = vec![transcript::diff_header_line(diff, &diff.path)];
    if let Some(old_size) = diff.old_size {
        lines.push(kv(
            "size",
            &format!("{} → {} bytes", old_size, diff.new_size),
            theme::palette().text,
        ));
    } else {
        lines.push(kv(
            "size",
            &format!("{} bytes", diff.new_size),
            theme::palette().text,
        ));
    }
    if diff.truncated {
        lines.push(Line::from(Span::styled(
            "diff preview truncated; open file or use git diff for full output.",
            theme::dim(),
        )));
    }
    lines.push(Line::from(""));
    lines.extend(transcript::diff_lines(diff, DIFF_PREVIEW_MAX_ROWS));
    lines
}

fn tool_title(activity: &ToolActivity) -> String {
    if activity.is_task_update() {
        format!("Tasks · {}", activity.name)
    } else {
        format!("Tool: {}", activity.name)
    }
}

/// Use the actual header geometry, including any wrapped status text.
/// A clipped or hidden strip must never intercept body clicks.
fn tool_tab_targets(area: Rect, header: &[Line<'static>]) -> [Rect; ToolTab::ALL.len()] {
    let mut targets = [Rect::default(); ToolTab::ALL.len()];
    let [status, tabs] = header else {
        return targets;
    };
    let y = area
        .y
        .saturating_add(wrapped_line_count(status, area.width as usize));
    if y >= area.bottom() || tabs.width() > usize::from(area.width) {
        return targets;
    }
    let mut x = area.x;
    for (index, span) in tabs.spans.iter().enumerate() {
        let width = span.width() as u16;
        // The labels alternate with unselectable separator spans.
        if index % 2 == 0 {
            targets[index / 2] = Rect::new(x, y, width, 1);
        }
        x += width;
    }
    targets
}

fn tool_page(
    app: &AppState,
    activity: &ToolActivity,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let tab = app.modal_ui.tool_tab;
    let labels = if width >= 40 {
        ["1 Results", "2 Command", "3 Access", "4 Raw"]
    } else if width >= 20 {
        ["1 Out", "2 Cmd", "3 Auth", "4 Raw"]
    } else {
        ["1", "2", "3", "4"]
    };
    let mut tabs = Vec::new();
    for (index, label) in labels.into_iter().enumerate() {
        let active = ToolTab::ALL[index] == tab;
        if index > 0 {
            tabs.push(Span::raw(if width >= 40 { "   " } else { " " }));
        }
        tabs.push(Span::styled(
            label,
            if active {
                theme::label(theme::palette().tool).add_modifier(Modifier::UNDERLINED)
            } else {
                theme::muted()
            },
        ));
    }
    let status = activity
        .failure_label()
        .unwrap_or_else(|| activity.status.label().into());
    let mut info = vec![Span::styled(
        status,
        theme::label(tool_status_color(activity.status)),
    )];
    if let Some(duration) = transcript::tool_duration(activity) {
        info.push(Span::styled(format!("  {duration}"), theme::muted()));
    }
    if activity.name == "bash"
        && (activity.status == ToolStatus::Running || app.modal_ui.paused_output.is_some())
        && tab == ToolTab::Results
    {
        info.push(Span::styled(
            if activity.status != ToolStatus::Running {
                "  paused · End latest"
            } else if app.modal_ui.tool_paused {
                "  paused · End follow"
            } else {
                "  live"
            },
            theme::label(theme::palette().todo),
        ));
    }
    if activity.name == "bash"
        && tab == ToolTab::Results
        && let Some(cmd) = command::command(activity)
    {
        let used: usize = info.iter().map(Span::width).sum();
        let room = width.saturating_sub(used + 4);
        if room >= 8 {
            let cmd = crate::tui::widgets::text::excerpt(&cmd.replace(['\n', '\t'], " "), 0, room);
            info.push(Span::styled(
                format!("  $ {cmd}"),
                theme::body(theme::palette().todo),
            ));
        }
    }
    let header = vec![Line::from(info), Line::from(tabs)];
    let body = match tab {
        ToolTab::Results if let Some(snapshot) = &app.modal_ui.paused_output => command::results(
            &command::command(activity).unwrap_or_default(),
            snapshot,
            usize::MAX,
        ),
        ToolTab::Results => tool_detail_lines(
            activity,
            app.subagent_model_for(&activity.id),
            width,
            &app.workspace.project_root,
        ),
        ToolTab::Command => command_lines(activity),
        ToolTab::Access => access_lines(activity),
        ToolTab::Raw => {
            let raw = command::retained_result(activity);
            if raw.is_empty() {
                vec![Line::from("(empty result)")]
            } else {
                raw.split('\n').map(|s| Line::from(s.to_owned())).collect()
            }
        }
    };
    (header, body)
}

fn command_lines(activity: &ToolActivity) -> Vec<Line<'static>> {
    if activity.name == "bash"
        && let Some(cmd) = command::command(activity)
    {
        let mut lines = vec![section_header("command")];
        lines.extend(
            cmd.split('\n')
                .map(|s| Line::styled(s.to_owned(), theme::body(theme::palette().text))),
        );
        if let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str(&activity.arguments) {
            map.remove("command");
            if !map.is_empty() {
                lines.extend(generic_tool_argument_lines(&command::clean(
                    &serde_json::Value::Object(map).to_string(),
                )));
            }
        }
        return lines;
    }
    let mut lines = vec![section_header("arguments")];
    if activity.name == "apply_patch" {
        lines.extend(apply_patch_argument_lines(&activity.arguments));
    } else {
        lines.extend(tool_argument_lines(activity));
    }
    lines
}

pub(super) fn access_lines(activity: &ToolActivity) -> Vec<Line<'static>> {
    let raw = command::clean(activity.result.as_deref().unwrap_or_default());
    let (authorization, _) = split_authorization_result(&raw);
    let mut lines = vec![section_header("authorization")];
    if authorization.is_empty() {
        lines.push(Line::styled("No decision recorded", theme::muted()));
    } else {
        lines.extend(authorization_section_lines(&authorization));
    }
    lines.push(Line::default());
    lines.push(kv("call", &activity.id, theme::palette().text));
    if let Some(crate::protocol::ToolResultContent::Command {
        exit_code,
        timed_out,
        stdout,
        stderr,
        ..
    }) = activity.tool_result.as_ref().map(|r| &r.content)
    {
        if let Some(code) = exit_code {
            lines.push(kv("exit", &code.to_string(), theme::palette().text));
        }
        if *timed_out {
            lines.push(Line::from("Timed out"));
        }
        lines.push(Line::styled(
            format!(
                "Retained   stdout {} B   stderr {} B",
                stdout.len(),
                stderr.len()
            ),
            theme::muted(),
        ));
    }
    lines
}

pub(super) fn tool_detail_lines(
    activity: &ToolActivity,
    subagent_model: Option<&str>,
    body_width: usize,
    root: &std::path::Path,
) -> Vec<Line<'static>> {
    if let Some(body) = command::grep_result(activity) {
        let mut lines = vec![section_header("Untrusted search results")];
        if let Some(search) = crate::tui::widgets::text::SearchTarget::from_tool(activity) {
            lines.push(Line::styled(
                format!("{}{}", search.query, search.scope),
                theme::muted(),
            ));
        }
        lines.extend(command::results(
            "grep",
            &command::clean_output(body),
            usize::MAX,
        ));
        return lines;
    }
    let result_body = activity
        .result
        .as_deref()
        .map(|_| split_authorization_result(&command::retained_result(activity)).1);
    let mut lines = Vec::new();
    if let Some(model) = subagent_model {
        lines.push(kv("model", model, theme::palette().text));
    }
    if activity.name != "bash" {
        append_tool_diff(&mut lines, activity, root);
    } else {
        let retained = result_body.as_deref().unwrap_or_default();
        let body = if activity.status == ToolStatus::Running {
            retained
        } else {
            command::output(retained, activity.status == ToolStatus::Failed)
        };
        let truncation = activity
            .tool_result
            .as_ref()
            .and_then(|report| match &report.content {
                crate::protocol::ToolResultContent::Command { truncation, .. } => {
                    truncation.as_ref()
                }
                _ => None,
            });
        if !body.trim().is_empty() || truncation.is_some() {
            let cmd = command::command(activity).unwrap_or_default();
            let legacy_notice = truncation
                .filter(|value| !value.path.is_empty())
                .map(|value| {
                    format!(
                        "\n\n[Output truncated: {} chars total]\nFull output saved to: {}\nUse Read tool to view full output.",
                        value.total_chars, value.path
                    )
                });
            let body = legacy_notice
                .as_deref()
                .and_then(|notice| body.trim_end().strip_suffix(notice))
                .unwrap_or(body);
            let mut rows = command::results(&cmd, body, usize::MAX);
            if let Some(truncation) = truncation {
                rows.push(Line::default());
                rows.push(section_header("Output shortened"));
                if !truncation.path.is_empty() {
                    rows.push(Line::styled(
                        format!("Full output file: {}", command::clean(&truncation.path)),
                        theme::muted(),
                    ));
                }
                // The retained head ends at the spool notice. Use the last
                // lines from the matching saved-output receipt when available.
                if let Some(start) = crate::tool::command_summary_footer_start(retained)
                    && let Some((header, tail)) = retained[start..].split_once("\nlast_output:\n")
                    && !truncation.path.is_empty()
                    && header.lines().any(|line| {
                        line.strip_prefix("saved_output: ") == Some(truncation.path.as_str())
                    })
                    && !tail.trim().is_empty()
                    && tail.trim() != "(no output)"
                {
                    rows.push(Line::default());
                    rows.push(section_header("Last output"));
                    rows.extend(command::results(&cmd, tail, usize::MAX));
                }
            }
            if activity.recorded_changes().is_some() {
                rows.push(Line::default());
                append_tool_diff(&mut rows, activity, root);
            }
            return rows;
        }
        return vec![Line::styled(
            if activity.status == ToolStatus::Running {
                "Waiting for output…"
            } else {
                "(empty result)"
            },
            theme::muted(),
        )];
    }
    if activity.is_task_update()
        && activity.status == ToolStatus::Succeeded
        && activity.diff.is_none()
        && activity
            .tool_result
            .as_ref()
            .is_none_or(|r| r.status.is_success() && r.denied_request_id.is_none())
        && let Some(tasks) = task_results(
            &activity.arguments,
            result_body.as_deref().unwrap_or_default(),
            body_width,
        )
    {
        lines.extend(tasks);
        return lines;
    }
    // The post-edit excerpt restates the diff above for the model's benefit;
    // the reader already has the diff.
    let result_body = result_body.map(|body| match activity.diff {
        Some(_) => body
            .split_once(crate::tool::POST_EDIT_EXCERPT_HEADING)
            .map_or(body.clone(), |(head, _)| head.trim_end().to_string()),
        None => body,
    });
    if activity.accepted_edit() {
        if let Some(note) = crate::tui::inspect::change_note(activity) {
            lines.push(Line::from(""));
            lines.push(kv("Why", &note, theme::palette().text));
        }
        // Raw retains the receipt. Only omit the exact two-line edit
        // confirmation when both the path and counts are already on screen.
        if activity.name == "edit"
            && let Some(diff) = activity.diff.as_deref()
            && let Some(body) = result_body.as_deref()
            && diff.file_count() == 1
            && ["edited", "created", "overwritten", "emptied"]
                .iter()
                .any(|action| {
                    body.trim()
                        == format!(
                            "File {action} successfully: {}\nLines added: {}, Lines removed: {}",
                            diff.path, diff.added_lines, diff.removed_lines
                        )
                })
        {
            return lines;
        }
    }
    lines.push(Line::from(""));
    lines.extend(tool_result_section_lines(
        activity,
        result_body.as_deref(),
        body_width,
    ));
    lines
}

/// Only reorganize a complete, matching receipt. Partial results, unchanged
/// lists and warnings about dropped tasks must remain visible as recorded.
fn task_results(arguments: &str, body: &str, width: usize) -> Option<Vec<Line<'static>>> {
    use crate::todo::{TodoItem, TodoStatus};
    #[derive(serde::Deserialize)]
    struct Update {
        todos: Vec<TodoItem>,
    }
    let mut tasks = serde_json::from_str::<Update>(arguments).ok()?.todos;
    let mut receipt = "Todo list updated:".to_string();
    for task in &mut tasks {
        task.content = command::clean(task.content.trim());
        receipt.push_str(&format!("\n- [{:?}] {}", task.status, task.content));
    }
    if tasks.is_empty() || receipt != body {
        return None;
    }
    let mut lines = Vec::new();
    for (status, title) in [
        (TodoStatus::InProgress, "Active"),
        (TodoStatus::Pending, "Pending"),
        (TodoStatus::Completed, "Completed"),
        (TodoStatus::Cancelled, "Cancelled"),
    ] {
        let group = tasks.iter().filter(|task| task.status == status);
        let count = group.clone().count();
        if count == 0 {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(section_header(&format!("{title} · {count}")));
        for task in group {
            lines.extend(crate::tui::widgets::sidebar::todo_item(task, width));
        }
    }
    Some(lines)
}

fn append_tool_diff(
    lines: &mut Vec<Line<'static>>,
    activity: &ToolActivity,
    root: &std::path::Path,
) {
    if let Some(diff) = activity.shown_diff() {
        if diff.file_count() > 1 {
            let stats = diff.stats();
            lines.push(Line::from(vec![
                Span::styled("▎ ", theme::body(theme::palette().tool)),
                Span::styled("changes", theme::label(theme::palette().tool)),
                Span::styled(
                    format!("  {}", plural_count(diff.file_count(), "file")),
                    theme::dim(),
                ),
                Span::styled(
                    format!("  +{}", stats.added),
                    theme::body(theme::palette().added),
                ),
                Span::styled(
                    format!(" -{}", stats.removed),
                    theme::body(theme::palette().removed),
                ),
            ]));
        }
        for (index, file) in diff.files().enumerate() {
            if index > 0 {
                lines.push(Line::from(""));
            }
            let path = crate::tui::widgets::text::project_path(&file.path, root);
            lines.push(transcript::diff_header_line(file, path));
            lines.extend(transcript::diff_lines(file, TOOL_DETAIL_DIFF_MAX_ROWS));
        }
    }
}

/// Splits `[authorization]` decision lines out of a tool result. Returns the
/// decision payloads (marker stripped) and the remaining result body.
pub(super) fn split_authorization_result(result: &str) -> (Vec<String>, String) {
    const MARKER: &str = "[authorization]";
    let mut authorization = Vec::new();
    let mut body = Vec::new();
    for line in result.lines() {
        if let Some(rest) = line.strip_prefix(MARKER) {
            authorization.push(rest.trim().to_string());
        } else {
            body.push(line);
        }
    }
    (
        authorization,
        body.join("\n").trim_matches('\n').to_string(),
    )
}

/// Renders each authorization decision as labeled rows. The wire format is
/// `decision · tier · effects · rule-source · autonomy=… · sandbox=… · reason`
/// (see ActionGovernor::record); unknown shapes fall back to a single row so
/// older or partial lines still render.
pub(super) fn authorization_section_lines(entries: &[String]) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            lines.push(Line::from(""));
        }
        lines.extend(authorization_entry_lines(entry));
    }
    lines
}

fn authorization_entry_lines(entry: &str) -> Vec<Line<'static>> {
    let palette = theme::palette();
    let mut segments = entry
        .split(" · ")
        .map(str::trim)
        .filter(|segment| !segment.is_empty());
    let Some(decision) = segments.next() else {
        return Vec::new();
    };

    let decision_color = if decision.starts_with("allow") || decision.starts_with("auto") {
        palette.success
    } else if decision.starts_with("deny") || decision.starts_with("block") {
        palette.error
    } else {
        palette.text
    };
    let mut autonomy = None;
    let mut sandbox = None;
    let mut positional = Vec::new();
    for segment in segments {
        if let Some(value) = segment.strip_prefix("autonomy=") {
            autonomy = Some(value);
        } else if let Some(value) = segment.strip_prefix("sandbox=") {
            sandbox = Some(value);
        } else {
            positional.push(segment);
        }
    }

    // Line 1: the verdict and why it matters (decision, risk, effects).
    // Line 2: where it came from (rule, autonomy, sandbox, notes) — dimmed.
    let mut verdict = vec![Span::styled(
        decision.to_string(),
        theme::body(decision_color).add_modifier(Modifier::BOLD),
    )];
    let mut origin: Vec<String> = Vec::new();
    if positional.len() >= 3 {
        verdict.push(Span::styled(
            format!("  {} risk", positional[0]),
            theme::body(palette.text),
        ));
        verdict.push(Span::styled(
            format!("  · {}", positional[1].replace(',', ", ")),
            theme::body(palette.text),
        ));
        origin.push(format!("rule {}", positional[2]));
        origin.extend(positional[3..].iter().map(|note| note.to_string()));
    } else if !positional.is_empty() {
        origin.push(positional.join(" · "));
    }
    if let Some(autonomy) = autonomy {
        origin.push(autonomy.to_string());
    }
    if let Some(sandbox) = sandbox {
        origin.push(format!("sandbox {sandbox}"));
    }
    let mut lines = vec![Line::from(verdict)];
    if !origin.is_empty() {
        lines.push(Line::from(Span::styled(origin.join(" · "), theme::dim())));
    }
    lines
}

// Keep the border outside the selectable buffer. On short screens give
// the rows back to output and retain just the enclosing tool frame.
fn terminal_frame(
    app: &AppState,
    activity: &ToolActivity,
    body: Rect,
) -> Option<ratatui::widgets::Block<'static>> {
    (app.modal_ui.tool_tab == ToolTab::Results
        && matches!(activity.name.as_str(), "bash" | "terminal")
        && !app.modes.screen_reader_mode
        && body.width >= 24
        && body.height >= 6)
        .then(|| theme::frame(" Terminal ", false))
}

fn tool_body(area: Rect, activity: &ToolActivity, app: &AppState) -> (Rect, Vec<Line<'static>>) {
    let width = area.width.saturating_sub(6) as usize;
    let (header, body_lines) = tool_page(app, activity, width);
    // The Find field occupies one row regardless of the total hit count.
    let footer_lines = [tool_detail_footer(
        app,
        activity,
        width,
        &Matches::default(),
    )];
    let body = split_scrollable_modal_lines(area, &header, &footer_lines).body;
    let inner = terminal_frame(app, activity, body).map_or(body, |frame| frame.inner(body));
    (inner, body_lines)
}

pub(super) fn max_tool_detail_scroll(area: Rect, activity: &ToolActivity, app: &AppState) -> u16 {
    let (inner, lines) = tool_body(area, activity, app);
    detail_max_scroll(inner, &lines)
}

pub(super) fn tool_detail_scroll(area: Rect, activity: &ToolActivity, app: &AppState) -> u16 {
    let (inner, lines) = tool_body(area, activity, app);
    let max = detail_max_scroll(inner, &lines);
    let ui = &app.modal_ui;
    if let Some(find) = &ui.tool_find
        && !find.manual_scroll
        && ui.modal_selection.is_none()
        && let Some((line, bytes)) = find.matches(&lines).hit
    {
        return match_scroll(inner, &lines, line, bytes.start, max);
    }
    if activity.name == "bash"
        && activity.status == ToolStatus::Running
        && ui.tool_tab == ToolTab::Results
        && !ui.tool_paused
        && ui.modal_selection.is_none()
    {
        return max;
    }
    // The last frame belongs to the current tab only after its first draw.
    // On return, rewrap at the previous tab width even if the terminal
    // changed size while another tab was visible.
    let drawn = ui.modal_body_rect.get();
    if let Some(previous) = drawn.or(ui.tool_positions[ui.tool_tab as usize].body)
        && previous != inner
        && (drawn.is_none() || *ui.modal_body_lines.borrow() == lines)
    {
        return reflow_scroll(&lines, previous, inner, ui.modal_scroll, max);
    }
    ui.modal_scroll.min(max)
}

pub(super) fn tool_argument_lines(activity: &ToolActivity) -> Vec<Line<'static>> {
    match activity.name.as_str() {
        "write" => write_argument_lines(&activity.arguments)
            .unwrap_or_else(|| generic_tool_argument_lines(&activity.arguments)),
        "edit" => edit_argument_lines(&activity.arguments)
            .unwrap_or_else(|| generic_tool_argument_lines(&activity.arguments)),
        _ => generic_tool_argument_lines(&activity.arguments),
    }
}

fn apply_patch_argument_lines(arguments: &str) -> Vec<Line<'static>> {
    let patch = serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| value.get("input")?.as_str().map(str::to_string));
    let Some(patch) = patch else {
        return generic_tool_argument_lines(arguments);
    };
    let files = transcript::patch_target_paths(&patch);
    let mut lines = vec![argument_value_line(
        "patch",
        &format!(
            "{}, {}",
            plural_count(files.len(), "file"),
            plural_count(text_line_count(&patch), "line")
        ),
        theme::palette().text,
    )];
    lines.extend(
        files
            .iter()
            .map(|path| argument_value_line("file", path, theme::palette().path)),
    );
    lines
}

pub(super) fn write_argument_lines(arguments: &str) -> Option<Vec<Line<'static>>> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let map = value.as_object()?;
    let path = map.get("path")?.as_str()?;
    let content = map.get("content")?.as_str()?;
    let line_count = text_line_count(content);

    Some(vec![
        argument_value_line("file", path, theme::palette().path),
        argument_value_line(
            "write",
            &format!(
                "{} bytes, {}",
                group_thousands(content.len()),
                plural_count(line_count, "line")
            ),
            theme::palette().text,
        ),
        argument_preview_line("new", theme::palette().added, content),
    ])
}

pub(super) fn edit_argument_lines(arguments: &str) -> Option<Vec<Line<'static>>> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let map = value.as_object()?;
    let path = map.get("path")?.as_str()?;
    if let Some(edits) = map.get("edits").and_then(serde_json::Value::as_array) {
        return edit_region_argument_lines(path, edits);
    }
    let old = map.get("old_string")?.as_str()?;
    let new = map.get("new_string")?.as_str()?;
    let replace_all = map
        .get("replace_all")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let action = if old.is_empty() {
        "create"
    } else if new.is_empty() {
        "delete"
    } else if replace_all {
        "replace all"
    } else {
        "replace"
    };

    let mut lines = vec![
        argument_value_line("file", path, theme::palette().path),
        argument_value_line("action", action, theme::palette().edit),
    ];

    if old.is_empty() {
        lines.push(argument_preview_line("new", theme::palette().added, new));
    } else if new.is_empty() {
        lines.push(argument_preview_line("old", theme::palette().removed, old));
    } else {
        lines.push(argument_preview_line("old", theme::palette().removed, old));
        lines.push(argument_preview_line("new", theme::palette().added, new));
    }

    Some(lines)
}

pub(super) fn edit_region_argument_lines(
    path: &str,
    edits: &[serde_json::Value],
) -> Option<Vec<Line<'static>>> {
    let mut lines = vec![
        argument_value_line("file", path, theme::palette().path),
        argument_value_line(
            "edits",
            &plural_count(edits.len(), "edit"),
            theme::palette().edit,
        ),
    ];

    for (index, edit) in edits.iter().enumerate() {
        let edit = edit.as_object()?;
        let old = edit.get("old_string")?.as_str()?;
        let new = edit.get("new_string")?.as_str()?;
        let replace_all = edit
            .get("replace_all")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let number = index + 1;
        let old_label = if replace_all {
            format!("old #{number} (all)")
        } else {
            format!("old #{number}")
        };
        lines.push(argument_preview_line(
            &old_label,
            theme::palette().removed,
            old,
        ));
        lines.push(argument_preview_line(
            &format!("new #{number}"),
            theme::palette().added,
            new,
        ));
    }

    Some(lines)
}

pub(super) fn argument_value_line(label: &str, value: &str, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(padded_label(label), theme::muted()),
        Span::styled(value.to_string(), theme::body(color)),
    ])
}

pub(super) fn argument_preview_line(label: &str, color: Color, text: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(padded_label(label), theme::body(color)),
        Span::styled(quoted_preview(text), theme::body(theme::palette().text)),
    ])
}

/// The shared label gutter for kv rows. Pads to a common column but always
/// keeps at least one space before the value — a 10-char label such as
/// "background" would otherwise fuse with its value ("backgroundtrue").
fn padded_label(label: &str) -> String {
    format!("{label:<10} ")
}

pub(super) fn generic_tool_argument_lines(arguments: &str) -> Vec<Line<'static>> {
    let trimmed = arguments.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Vec::new();
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return generic_json_argument_lines(&value);
    }

    vec![argument_value_line(
        "raw",
        &preview_text(trimmed),
        theme::palette().muted,
    )]
}

pub(super) fn generic_json_argument_lines(value: &serde_json::Value) -> Vec<Line<'static>> {
    match value {
        serde_json::Value::Object(map) => generic_object_argument_lines(map),
        serde_json::Value::Array(items) => {
            vec![argument_value_line(
                "items",
                &array_summary("items", items),
                theme::palette().text,
            )]
        }
        _ => vec![argument_value_line(
            "value",
            &argument_value_text("value", value),
            theme::palette().text,
        )],
    }
}

pub(super) fn generic_object_argument_lines(
    map: &serde_json::Map<String, serde_json::Value>,
) -> Vec<Line<'static>> {
    ordered_argument_keys(map)
        .into_iter()
        .filter_map(|key| {
            let value = map.get(key)?;
            let label = argument_label(key);
            let text = argument_value_text(key, value);
            (!text.is_empty())
                .then(|| argument_value_line(&label, &text, argument_value_color(key)))
        })
        .collect()
}

const MODAL_ARG_KEY_ORDER: [&str; 28] = [
    "command",
    "file_path",
    "path",
    "pattern",
    "query",
    "prompt",
    "question",
    "title",
    "heading",
    "action",
    "operation",
    "text",
    "target",
    "position",
    "task_id",
    "wait_seconds",
    "glob",
    "kind",
    "offset",
    "limit",
    "depth",
    "timeout_secs",
    "run_in_background",
    "parallel",
    "content",
    "body",
    "todos",
    "options",
];

pub(super) fn ordered_argument_keys(map: &serde_json::Map<String, serde_json::Value>) -> Vec<&str> {
    let mut keys = Vec::with_capacity(map.len());
    for key in MODAL_ARG_KEY_ORDER {
        if map.contains_key(key) {
            keys.push(key);
        }
    }
    for key in map.keys() {
        if !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    keys
}

pub(super) fn argument_label(key: &str) -> String {
    match key {
        "file_path" | "path" => "file".to_string(),
        "old_string" => "old".to_string(),
        "new_string" => "new".to_string(),
        "old_text" => "old text".to_string(),
        "new_text" => "new text".to_string(),
        "run_in_background" => "background".to_string(),
        "timeout_secs" => "timeout".to_string(),
        "wait_seconds" => "wait".to_string(),
        _ => key.replace('_', " "),
    }
}

pub(super) fn argument_value_color(key: &str) -> Color {
    match key {
        "command" => theme::palette().command,
        "file_path" | "path" => theme::palette().path,
        "pattern" | "query" | "prompt" | "question" => theme::palette().user,
        "todos" => theme::palette().todo,
        "old_string" | "old_text" => theme::palette().removed,
        "new_string" | "new_text" => theme::palette().added,
        "action" | "operation" => theme::palette().edit,
        _ => theme::palette().text,
    }
}

pub(super) fn argument_value_text(key: &str, value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) if argument_string_is_unquoted(key) => preview_text(text),
        serde_json::Value::String(text) => quoted_preview(text),
        serde_json::Value::Bool(value) => value.to_string(),
        serde_json::Value::Number(value) => value.to_string(),
        serde_json::Value::Array(items) => array_summary(key, items),
        serde_json::Value::Object(map) => object_summary(map),
        serde_json::Value::Null => "null".to_string(),
    }
}

pub(super) fn argument_string_is_unquoted(key: &str) -> bool {
    matches!(key, "command" | "file_path" | "path")
}

pub(super) fn array_summary(key: &str, items: &[serde_json::Value]) -> String {
    if items.is_empty() {
        return "0 items".to_string();
    }
    if key == "todos"
        && let Some(summary) = todo_array_summary(items)
    {
        return summary;
    }
    if key == "options"
        && let Some(summary) = option_array_summary(items)
    {
        return summary;
    }

    let count = plural_count(items.len(), "item");
    let Some(first) = items.first() else {
        return count;
    };
    let preview = match first {
        serde_json::Value::Object(map) => object_keys_summary(map),
        serde_json::Value::Array(values) => plural_count(values.len(), "nested item"),
        _ => argument_value_text(key, first),
    };
    if preview.is_empty() {
        count
    } else {
        format!("{count}: {preview}")
    }
}

pub(super) fn todo_array_summary(items: &[serde_json::Value]) -> Option<String> {
    let first = items.first()?.as_object()?;
    let content = first.get("content")?.as_str()?;
    let status = first.get("status").and_then(serde_json::Value::as_str);
    let mut summary = format!(
        "{}: {}",
        plural_count(items.len(), "todo"),
        preview_text(content)
    );
    if let Some(status) = status.filter(|status| !status.is_empty()) {
        summary.push_str(&format!(" ({status})"));
    }
    Some(summary)
}

pub(super) fn option_array_summary(items: &[serde_json::Value]) -> Option<String> {
    let labels = items
        .iter()
        .filter_map(|item| item.get("label").and_then(serde_json::Value::as_str))
        .take(3)
        .map(preview_text)
        .collect::<Vec<_>>();
    if labels.is_empty() {
        return None;
    }
    let mut summary = format!(
        "{}: {}",
        plural_count(items.len(), "option"),
        labels.join(", ")
    );
    if items.len() > labels.len() {
        summary.push_str(", ...");
    }
    Some(summary)
}

pub(super) fn object_summary(map: &serde_json::Map<String, serde_json::Value>) -> String {
    let field_count = plural_count(map.len(), "field");
    let keys = object_keys_summary(map);
    if keys.is_empty() {
        field_count
    } else {
        format!("{field_count}: {keys}")
    }
}

pub(super) fn object_keys_summary(map: &serde_json::Map<String, serde_json::Value>) -> String {
    let keys = map.keys().take(3).map(String::as_str).collect::<Vec<_>>();
    if keys.is_empty() {
        return String::new();
    }
    let mut summary = keys.join(", ");
    if map.len() > keys.len() {
        summary.push_str(", ...");
    }
    summary
}

pub(super) fn text_line_count(text: &str) -> usize {
    text.lines().count()
}

pub(super) fn plural_count(count: usize, singular: &str) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{} {singular}{suffix}", group_thousands(count))
}

pub(super) fn quoted_preview(text: &str) -> String {
    format!("\"{}\"", preview_text(text))
}

pub(super) fn preview_text(text: &str) -> String {
    let escaped = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('"', "\\\"");
    if escaped.chars().count() <= ARG_PREVIEW_MAX_CHARS {
        escaped
    } else {
        format!(
            "{}...",
            escaped
                .chars()
                .take(ARG_PREVIEW_MAX_CHARS)
                .collect::<String>()
        )
    }
}

pub(super) fn tool_result_lines(result: &str) -> Vec<Line<'static>> {
    let body = transcript::tool_result_body(result);
    if body.trim().is_empty() {
        return vec![Line::from(Span::styled("(empty result)", theme::dim()))];
    }

    body.lines()
        .map(|line| {
            if let Some((number, text)) = read_result_line(line) {
                Line::from(vec![
                    Span::styled(format!("{number:>4}"), theme::muted()),
                    Span::styled(": ", theme::dim()),
                    Span::styled(text.to_string(), theme::body(theme::palette().text)),
                ])
            } else if line.starts_with('[') && line.ends_with(']') {
                Line::from(Span::styled(line.to_string(), theme::dim()))
            } else {
                Line::from(Span::styled(
                    line.to_string(),
                    theme::body(theme::palette().text),
                ))
            }
        })
        .collect()
}

/// The result portion of the tool-detail modal, section header included. Agent
/// tools carry a structured subagent report that gets its own sections; every
/// other tool renders a plain `result` section.
fn tool_result_section_lines(
    activity: &ToolActivity,
    result_body: Option<&str>,
    body_width: usize,
) -> Vec<Line<'static>> {
    let is_agent = activity.name == "agent";
    let header = if is_agent {
        "subagent response"
    } else {
        "result"
    };
    let running = matches!(activity.status, ToolStatus::Running);

    let body = result_body.map(str::trim).unwrap_or("");
    if body.is_empty() {
        let placeholder = match (running, is_agent) {
            (true, true) => "subagent still running",
            (true, false) => "still running",
            (false, _) => "(empty result)",
        };
        return vec![
            section_header(header),
            Line::from(Span::styled(placeholder, theme::dim())),
        ];
    }

    if is_agent {
        if let Some(report) = parse_subagent_report(body) {
            return subagent_report_lines(&report, body_width);
        }
        let mut lines = vec![section_header(header)];
        let markdown = transcript::render_markdown(&transcript::tool_result_body(body), body_width);
        if markdown.is_empty() {
            lines.push(Line::from(Span::styled("(empty result)", theme::dim())));
        } else {
            lines.extend(markdown);
        }
        return lines;
    }

    let mut lines = vec![section_header(header)];
    lines.extend(tool_result_lines(body));
    lines
}

/// The structured completion report an agent tool result carries — see
/// SubagentSnapshot::detail for the writer. Parsed back into sections here so
/// the modal can render run metadata, prompt, activity trace, and the final
/// response as separate sections instead of one markdown blob (markdown
/// rendering soft-wraps consecutive `Key: value` lines into a single
/// unreadable paragraph).
struct SubagentReport {
    meta: Vec<(&'static str, String)>,
    prompt: Option<String>,
    activity: Vec<String>,
    response: Option<String>,
}

fn parse_subagent_report(body: &str) -> Option<SubagentReport> {
    // Label order mirrors SubagentSnapshot::detail. "Model" must be attempted
    // even though "Mode" is its prefix — matching requires the ": " separator,
    // so "Model: x" falls through "Mode" and lands on "Model".
    const META_KEYS: [(&str, &str); 7] = [
        ("ID", "id"),
        ("Agent", "agent"),
        ("Mode", "mode"),
        ("Model", "model"),
        ("Launch group", "group"),
        ("Status", "status"),
        ("Elapsed", "elapsed"),
    ];

    let lines = body.lines().collect::<Vec<_>>();
    let marker_after = |marker: &str, from: usize| {
        lines[from..]
            .iter()
            .position(|line| line.trim() == marker)
            .map(|offset| from + offset)
    };
    let prompt_start = marker_after("Prompt:", 0);
    let activity_start = marker_after("Activity:", prompt_start.map_or(0, |index| index + 1));
    let response_start = marker_after(
        "Result:",
        activity_start.or(prompt_start).map_or(0, |index| index + 1),
    );

    let meta_end = prompt_start
        .or(activity_start)
        .or(response_start)
        .unwrap_or(lines.len());
    let mut meta = Vec::new();
    for line in &lines[..meta_end] {
        for (key, label) in META_KEYS {
            if let Some(value) = line
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix(": "))
            {
                meta.push((label, value.trim().to_string()));
                break;
            }
        }
    }

    if meta.is_empty() && prompt_start.is_none() && activity_start.is_none() {
        return None;
    }

    let section_text = |start: Option<usize>, end: usize| {
        start.map(|index| lines[index + 1..end].join("\n").trim().to_string())
    };
    let prompt = section_text(
        prompt_start,
        activity_start.or(response_start).unwrap_or(lines.len()),
    );
    let activity = activity_start
        .map(|index| {
            lines[index + 1..response_start.unwrap_or(lines.len())]
                .iter()
                .map(|line| line.trim_end())
                .filter(|line| !line.is_empty() && *line != "(no activity yet)")
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let response = section_text(response_start, lines.len()).filter(|text| !text.is_empty());

    Some(SubagentReport {
        meta,
        prompt: prompt.filter(|text| !text.is_empty()),
        activity,
        response,
    })
}

/// A resumed task has only a recorded receipt. Keep the saved status and
/// avoid expanding arbitrary transcript output into unbounded reader rows.
pub(crate) fn recorded_agent_detail(call: &ToolActivity) -> String {
    const LIMIT: usize = 32 * 1024;
    let raw = call.result.as_deref().unwrap_or_default();
    let prefix = &raw[..raw.floor_char_boundary(LIMIT.min(raw.len()))];
    let (_, mut body) = split_authorization_result(&command::clean(prefix));
    if body.is_empty() {
        body.push_str("No result retained.");
    } else if let Some(report) = parse_subagent_report(&body)
        && report.meta.iter().any(|(label, _)| *label == "id")
        && let Some(result) = report.response
    {
        // Preserve the recorded header and trace verbatim. An agent's
        // answer can itself contain a line labelled Result.
        if let Some(before) = body.trim_end().strip_suffix(&result) {
            body = format!(
                "Result:\n{result}\n\n{}",
                before
                    .trim_end()
                    .strip_suffix("Result:")
                    .unwrap_or(before)
                    .trim_end()
            );
        }
    }
    if prefix.len() < raw.len() {
        body.push_str("\n[truncated]");
    }
    body
}

fn subagent_report_lines(report: &SubagentReport, body_width: usize) -> Vec<Line<'static>> {
    let palette = theme::palette();
    let mut lines = Vec::new();

    lines.push(section_header("subagent response"));
    match &report.response {
        Some(response) => lines.extend(transcript::render_markdown(response, body_width)),
        None => lines.push(Line::from(Span::styled(
            "No result retained.",
            theme::dim(),
        ))),
    }
    lines.push(Line::from(""));

    if !report.meta.is_empty() {
        lines.push(section_header("subagent run"));
        for (label, value) in &report.meta {
            let color = match *label {
                "status" => subagent_status_color(value),
                "id" | "group" => palette.muted,
                _ => palette.text,
            };
            lines.push(kv(label, value, color));
        }
        lines.push(Line::from(""));
    }

    if let Some(prompt) = &report.prompt {
        lines.push(section_header("prompt"));
        lines.extend(transcript::render_markdown(prompt, body_width));
        lines.push(Line::from(""));
    }

    if !report.activity.is_empty() {
        lines.push(section_header("activity"));
        for entry in &report.activity {
            lines.push(Line::from(Span::styled(
                entry.clone(),
                theme::body(palette.text),
            )));
        }
        lines.push(Line::from(""));
    }

    lines
}

fn subagent_status_color(status: &str) -> ratatui::style::Color {
    let palette = theme::palette();
    match status {
        "succeeded" => palette.success,
        "failed" | "timed out" => palette.error,
        "cancelled" => palette.muted,
        "running" => palette.todo,
        _ => palette.text,
    }
}

pub(super) fn read_result_line(line: &str) -> Option<(&str, &str)> {
    let (number, text) = line.split_once(':')?;
    if number.is_empty() || !number.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some((number, text.strip_prefix(' ').unwrap_or(text)))
}

pub(super) fn kv(label: &str, value: &str, color: ratatui::style::Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(padded_label(label), theme::muted()),
        Span::styled(value.to_string(), theme::body(color)),
    ])
}

pub(super) fn tool_status_color(status: ToolStatus) -> ratatui::style::Color {
    match status {
        ToolStatus::Running => theme::palette().todo,
        ToolStatus::Succeeded => theme::palette().success,
        ToolStatus::Failed | ToolStatus::Interrupted => theme::palette().error,
    }
}

#[cfg(test)]
mod footer_tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn tool_find_keeps_a_short_query_visible_before_optional_key_hints() {
        let now = std::time::Instant::now();
        let activity = ToolActivity {
            id: "find-footer".into(),
            name: "bash".into(),
            arguments: r#"{"command":"sh check.sh"}"#.into(),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("done".into()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        };
        let mut app = AppState::new("codex", "test".into(), ".".into(), None);
        let mut find = crate::tui::tool_find::ToolFind::default();
        find.filter.insert("check.sh");
        app.modal_ui.tool_find = Some(find);
        for width in [40, 70, 114] {
            let footer = tool_detail_footer(
                &app,
                &activity,
                width,
                &Matches {
                    count: 1,
                    current: 1,
                    hit: None,
                },
            )
            .to_string();
            assert!(footer.contains("Find check.sh"), "{width}: {footer}");
            assert!(footer.contains("1/1"), "{width}: {footer}");
            assert!(footer.contains("Esc done"), "{width}: {footer}");
            assert!(footer.width() <= width, "{width}: {footer}");
        }
    }
}
