//! Presentation only. Never run shell text or derive an approval from output.
use crate::tui::{app::ToolActivity, theme};
use ratatui::text::{Line, Span};

pub(crate) fn clean(text: &str) -> String {
    let plain = crate::util::ansi::strip_terminal_controls(text);
    crate::redact::redact(&plain).into_owned()
}

/// Preserve progress redraws as separate records and give tabs visible
/// columns before Ratatui drops control characters.
pub(crate) fn clean_output(text: &str) -> String {
    let text = if text.contains('\r') {
        clean(&text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        clean(text)
    };
    if !text.contains('\t') {
        return text;
    }
    const TAB: &str = "        ";
    let mut expanded = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        while let Some((field, remaining)) = rest.split_once('\t') {
            expanded.push_str(field);
            let spaces = TAB.len() - unicode_width::UnicodeWidthStr::width(field) % TAB.len();
            expanded.push_str(&TAB[..spaces]);
            rest = remaining;
        }
        expanded.push_str(rest);
    }
    expanded
}

pub(crate) fn command(activity: &ToolActivity) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(&activity.arguments).ok()?;
    Some(clean(args.get("command")?.as_str()?))
}

/// Only project native, successful searches. Do not infer provenance from
/// user-controlled output or discard a newer notice attached to the preview.
pub(crate) fn grep_result(activity: &ToolActivity) -> Option<&str> {
    use crate::protocol::{ContextProvenance, ToolResultContent};
    if activity.name != "grep" || activity.status != crate::tui::app::ToolStatus::Succeeded {
        return None;
    }
    let report = activity.tool_result.as_deref()?;
    let ToolResultContent::Context {
        provenance: ContextProvenance::Untrusted { source },
        content,
    } = &report.content
    else {
        return None;
    };
    if !report.status.is_success()
        || report.denied_request_id.is_some()
        || !source.starts_with("grep pattern=")
        || activity.result.as_deref()? != report.preview
    {
        return None;
    }
    crate::tool::untrusted_body_for_display(content)
}

/// Tool rows use a short preview. Readers and Find can use the retained
/// command body, including diagnostics and capture limits, without opening
/// spool files. Keep permission records attached to the original preview.
pub(crate) fn retained_result(activity: &ToolActivity) -> String {
    use crate::protocol::ToolResultContent;
    let displayed = activity.result.as_deref().unwrap_or_default();
    if activity.name == "bash"
        && let Some(result) = activity.tool_result.as_deref()
        && result.denied_request_id.is_none()
        && let ToolResultContent::Command { rendered, .. } = &result.content
        && !rendered.is_empty()
        && let Some(prefix) = displayed.strip_suffix(&result.preview)
        && prefix
            .lines()
            .all(|line| line.is_empty() || line.starts_with("[authorization]"))
    {
        if prefix.is_empty() {
            return clean_output(rendered);
        }
        return clean_output(&format!("{prefix}{rendered}"));
    }
    if activity.name == "bash" {
        clean_output(displayed)
    } else {
        clean(displayed)
    }
}

pub(crate) fn live_body(text: &str) -> &str {
    let mut body = text.trim_matches('\n');
    while body.starts_with("[authorization]") {
        body = body
            .split_once('\n')
            .map_or("", |(_, rest)| rest.trim_start_matches('\n'));
    }
    body
}

/// Remove the model's duplicate diagnostic excerpt only on failed runs.
/// Raw always keeps the original framing and the full retained transcript.
pub(crate) fn output(text: &str, failed: bool) -> &str {
    let end = crate::tool::command_summary_footer_start(text).unwrap_or(text.len());
    let body = live_body(&text[..end]);
    if failed && body.starts_with("[Command failure summary]\ncommand: ") {
        let (header, rest) = body.split_once("\n\n").unwrap_or((body, ""));
        if header.contains("\nexit_code: ") && header.contains("\ntimed_out: ") {
            return rest;
        }
    }
    body
}

pub(crate) fn action(command: &str) -> &'static str {
    let mut words = command.split_whitespace();
    match (words.next(), words.next()) {
        (Some("rg" | "grep" | "ag"), _) | (Some("git"), Some("grep")) => "Search",
        (Some("cat" | "head" | "tail" | "sed" | "less"), _) => "Read",
        (Some("ls" | "find" | "fd"), _) => "List",
        (Some("git"), Some("log" | "show" | "blame")) => "History",
        (Some("git"), _) => "Git",
        (Some("cargo" | "npm" | "go" | "yarn"), Some("test")) | (Some("pytest"), _) => "Test",
        (Some("cargo"), Some("clippy" | "check" | "fmt")) => "Check",
        (Some("cargo" | "go"), Some("build")) | (Some("make"), _) => "Build",
        _ => "Run",
    }
}

fn location(line: &str) -> Option<(&str, &str, &str)> {
    let (path, rest) = line.split_once(':')?;
    let (number, code) = rest.split_once(':')?;
    (!path.is_empty() && !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit()))
        .then_some((path, number, code))
}

// Only highlight an unambiguous literal. Never interpret shell input as a regex.
fn literal(command: &str) -> Option<&str> {
    let pattern = command
        .split_whitespace()
        .skip(1)
        .find(|s| !s.starts_with('-'))?
        .trim_matches(['\'', '"']);
    (!pattern.is_empty() && pattern.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then_some(pattern)
}

/// Preserve diagnostics and separators alongside consecutive grep/rg matches.
pub(crate) fn results(command: &str, body: &str, limit: usize) -> Vec<Line<'static>> {
    let p = theme::palette();
    let mut lines = Vec::new();
    let search = action(command) == "Search";
    let pattern = search.then(|| literal(command)).flatten();
    let mut previous = None;
    for line in body.lines().take(limit) {
        if search && let Some((path, number, code)) = location(line) {
            if previous != Some(path) {
                lines.push(Line::styled(path.to_owned(), theme::label(p.path)));
                previous = Some(path);
            }
            let mut spans = vec![Span::styled(format!("{number:>5}  "), theme::muted())];
            if let Some(word) = pattern
                && let Some((left, right)) = code.split_once(word)
            {
                spans.push(Span::raw(left.to_owned()));
                spans.push(Span::styled(word.to_owned(), theme::label(p.todo)));
                spans.push(Span::raw(right.to_owned()));
            } else {
                spans.push(Span::raw(code.to_owned()));
            }
            lines.push(Line::from(spans));
        } else {
            previous = None;
            lines.push(Line::from(line.to_string()));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_preserves_redraws_and_aligns_tabs_by_cell_width() {
        assert_eq!(
            clean_output("ok\t界\t2\r\n\u{1b}[32mabcd\u{1b}[0m\t\t3\n10%\r90%\rdone"),
            "ok      界      2\nabcd            3\n10%\n90%\ndone"
        );
    }

    #[test]
    fn search_projection_requires_matching_success_and_preserves_raw_output() {
        use crate::protocol::{ToolExecutionStatus, ToolResultContent};
        use crate::tui::app::ToolStatus;
        let mut tool = ToolActivity::new(
            "call".into(),
            "grep".into(),
            "{}".into(),
            std::time::Instant::now(),
        );
        let body = "file.rs:1:needle\n[authorization] file contents";
        let result = crate::tool::ToolOutput::untrusted_context("grep pattern=needle", body);
        let mut report = result.transcript_result("preview".into(), ToolExecutionStatus::Succeeded);
        tool.status = ToolStatus::Succeeded;
        tool.result = Some(report.preview.clone());
        tool.tool_result = Some(Box::new(report.clone()));
        assert_eq!(grep_result(&tool), Some(body));
        assert_eq!(retained_result(&tool), "preview");
        tool.status = ToolStatus::Failed;
        assert!(grep_result(&tool).is_none());
        tool.status = ToolStatus::Succeeded;
        tool.result = Some("new notice".into());
        assert!(grep_result(&tool).is_none());
        tool.result = Some(report.preview.clone());
        report.denied_request_id = Some(42);
        tool.tool_result = Some(Box::new(report.clone()));
        assert!(grep_result(&tool).is_none());
        report.denied_request_id = None;
        if let ToolResultContent::Context { content, .. } = &mut report.content {
            content.pop();
        }
        tool.tool_result = Some(Box::new(report));
        assert!(grep_result(&tool).is_none());
    }

    #[test]
    fn readers_expand_only_the_matching_preview_and_keep_access_records() {
        use crate::protocol::{ToolExecutionStatus, ToolResult, ToolResultContent};
        let mut tool = ToolActivity::new(
            "call".into(),
            "bash".into(),
            "{}".into(),
            std::time::Instant::now(),
        );
        let mut report = ToolResult::legacy("short".into(), ToolExecutionStatus::Failed);
        report.content = ToolResultContent::Command {
            rendered: "start\n\u{1b}[31merror\u{1b}[0m\nlast line".into(),
            stdout: "start".into(),
            stderr: "error\nlast line".into(),
            exit_code: Some(1),
            timed_out: false,
            truncation: None,
        };
        tool.result = Some("[authorization] allow\n\nshort".into());
        tool.status = crate::tui::app::ToolStatus::Failed;
        tool.tool_result = Some(Box::new(report));
        assert_eq!(
            retained_result(&tool),
            "[authorization] allow\n\nstart\nerror\nlast line"
        );
        tool.result = Some("newer notice: short".into());
        assert_eq!(retained_result(&tool), "newer notice: short");
        tool.result = Some("short".into());
        tool.tool_result.as_mut().unwrap().denied_request_id = Some(42);
        assert_eq!(retained_result(&tool), "short");
    }

    #[test]
    fn search_groups_consecutive_locations_without_losing_code_or_diagnostics() {
        let body =
            "a.rs:1:fn keymap() {}\na.rs:24:    mod x::y;\nwarning: file changed\nb.rs:2:keymap()";
        let lines = results("grep -n keymap src/*.rs", body, 10);
        let rows: Vec<_> = lines.iter().map(Line::to_string).collect();
        assert_eq!(
            rows,
            [
                "a.rs",
                "    1  fn keymap() {}",
                "   24      mod x::y;",
                "warning: file changed",
                "b.rs",
                "    2  keymap()"
            ]
        );
        assert!(
            lines[1]
                .spans
                .iter()
                .any(|s| s.content == "keymap" && s.style.fg.is_some())
        );
        assert_eq!(
            results("cat log", body, 1)[0].to_string(),
            "a.rs:1:fn keymap() {}"
        );
    }

    #[test]
    fn diagnostic_frame_is_removed_only_for_failed_commands() {
        let frame = "[Command failure summary]\ncommand: sh check.sh\nexit_code: 2\ntimed_out: false\ndiagnostic_excerpt:\nmissing config";
        let full = format!("{frame}\n\nmissing config");
        assert_eq!(output(&full, true), "missing config");
        assert_eq!(output(&full, false), full);
        assert!(output(frame, true).is_empty());
        assert_eq!(clean("\x1b[31mfailed\x1b[0m\nnext"), "failed\nnext");
    }
}
