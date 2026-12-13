//! The one transcript renderer behind `bonsai export`, `/export session` and
//! `GET /sessions/{id}/export`.
//!
//! Markdown is for reading: a `##` heading per turn, tool calls as list items
//! with trimmed results and diffs, and the run's completion report with its
//! check commands. JSON carries every transcript entry in the session-read
//! shape (the `export` sample in `docs/server-contract.json`). Both are
//! redacted as the final step, so no surface can skip it.

use std::borrow::Cow;

use serde_json::{Value, json};

use super::{DiagnosticsInclusion, ExportFormat, ExportOptions, ReasoningInclusion};
use crate::protocol::{CommandOutputKind, ToolActivity, ToolStatus, TranscriptItem};
use crate::storage::SessionSummary;

/// Lines of a tool's result kept in the Markdown export; JSON keeps all.
pub(super) const RESULT_LINES: usize = 40;
/// Lines of a tool's diff kept in the Markdown export.
pub(super) const DIFF_LINES: usize = 80;
/// Characters of a tool call's arguments shown inline.
const ARGUMENT_CHARS: usize = 120;

/// Render `transcript` for `summary` as `options` asks.
pub(crate) fn render(
    summary: &SessionSummary,
    transcript: &[TranscriptItem],
    options: ExportOptions,
) -> String {
    let items = prepare(transcript, options);
    match options.format {
        ExportFormat::Markdown => sanitize(&markdown(summary, &items)),

        ExportFormat::Json => {
            let mut value = json_value(summary, &items);
            redact_value(&mut value);
            value.to_string()
        }
    }
}

/// Apply the reasoning and diagnostics choices once, for both formats.
fn prepare(transcript: &[TranscriptItem], options: ExportOptions) -> Vec<Cow<'_, TranscriptItem>> {
    transcript
        .iter()
        .filter(|item| {
            options.reasoning == ReasoningInclusion::Include
                || !matches!(item, TranscriptItem::ReasoningSummary { .. })
        })
        .map(|item| match item {
            // Keep exports portable. The displayed review text already
            // contains the question, location and selected code.
            TranscriptItem::ReviewMessage { text, .. } => {
                Cow::Owned(TranscriptItem::UserMessage { text: text.clone() })
            }
            _ => match options.diagnostics {
                DiagnosticsInclusion::Include => Cow::Borrowed(item),
                DiagnosticsInclusion::Omit => {
                    crate::server::contract::without_error_diagnostics(item)
                }
            },
        })
        .collect()
}

fn title(summary: &SessionSummary) -> Option<&str> {
    Some(summary.summary.trim()).filter(|t| !t.is_empty())
}

fn json_value(summary: &SessionSummary, items: &[Cow<'_, TranscriptItem>]) -> Value {
    json!({
        "session_id": summary.id.as_i64(),
        "title": title(summary),
        "provider_id": summary.provider_id,
        "model": summary.model,
        "updated_at_ms": summary.updated_at_ms,
        "usage": {
            "prompt_tokens": summary.prompt_token_count,
            "completion_tokens": summary.completion_token_count,
            "cost_micros": crate::storage::decode_cost_micros(summary.cost_micros),
        },
        "transcript": items.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
    })
}

/// Drop terminal escapes and stray control bytes (binary tool output), then
/// mask credentials. Stripping first matters: an escape inside a token would
/// otherwise hide it from the redactor and re-join it afterwards.
fn sanitize(text: &str) -> String {
    let stripped = crate::util::ansi::strip_terminal_controls(text);
    crate::redact::redact(&stripped).into_owned()
}

fn redact_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = sanitize(text),
        Value::Array(values) => values.iter_mut().for_each(redact_value),
        Value::Object(map) => map.values_mut().for_each(redact_value),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn markdown(summary: &SessionSummary, items: &[Cow<'_, TranscriptItem>]) -> String {
    let session = summary.id.as_i64();
    let mut out = String::new();
    match title(summary) {
        Some(title) => out.push_str(&format!("# {}\n\n", one_line(title))),
        None => out.push_str(&format!("# Session {session}\n\n")),
    }
    out.push_str(&format!("- Session: {session}\n"));
    out.push_str(&format!(
        "- Model: {}/{}\n",
        summary.provider_id, summary.model
    ));
    if let Some(cost) = crate::storage::decode_cost_micros(summary.cost_micros) {
        out.push_str(&format!("- Cost: ${:.4}\n", cost as f64 / 1_000_000.0));
    }
    out.push_str(&format!(
        "- Tokens: {} in, {} out\n",
        summary.prompt_token_count, summary.completion_token_count
    ));

    // Consecutive tool calls share one heading.
    let mut in_tools = false;
    for item in items {
        let item = item.as_ref();
        let tools = matches!(
            item,
            TranscriptItem::ToolActivity(_) | TranscriptItem::ExecutionGroup(_)
        );
        if tools && !in_tools {
            out.push_str("\n### Tools\n\n");
        }
        in_tools = tools;
        match item {
            TranscriptItem::UserMessage { text } | TranscriptItem::ReviewMessage { text, .. } => {
                section(&mut out, "You", text)
            }
            TranscriptItem::UserImageMessage { text, images } => section(
                &mut out,
                "You",
                &crate::protocol::image_message_text(text, images),
            ),
            TranscriptItem::FollowUpMessage(message) => section(
                &mut out,
                &format!("You · {}", message.state.label()),
                &crate::protocol::image_message_text(&message.text, &message.images),
            ),
            TranscriptItem::AssistantMessage { text } => section(&mut out, "Assistant", text),
            TranscriptItem::ReasoningSummary { text } => {
                out.push('\n');
                quote(&mut out, &format!("Reasoning: {text}"));
            }
            TranscriptItem::ToolActivity(tool) => tool_item(&mut out, tool),
            TranscriptItem::ExecutionGroup(group) => {
                group
                    .tools
                    .iter()
                    .for_each(|tool| tool_item(&mut out, tool));
            }
            TranscriptItem::CommandOutput { kind, text } => {
                let label = match kind {
                    CommandOutputKind::Error => "Error",
                    CommandOutputKind::Status | CommandOutputKind::CompactionStatus => "Note",
                };
                out.push('\n');
                quote(&mut out, &format!("{label}: {text}"));
            }
            TranscriptItem::CompletionReport(report) => {
                out.push_str("\n### Result\n\n");
                fenced(&mut out, "", &report.render_compact());
                if let Some(run) = report
                    .verification
                    .as_ref()
                    .filter(|run| !run.checks.is_empty())
                {
                    out.push_str("\nChecks:\n\n");
                    for check in &run.checks {
                        let exit = check
                            .exit_code
                            .map(|code| format!(", exit {code}"))
                            .unwrap_or_default();
                        out.push_str(&format!(
                            "- {} ({}{exit})\n",
                            one_line(&check.name),
                            check.status.label()
                        ));
                    }
                    // `text`, never a shell tag: viewers must not offer to run these.
                    let commands = run
                        .checks
                        .iter()
                        .map(|check| check.command.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    out.push('\n');
                    fenced(&mut out, "text", &commands);
                }
            }
            TranscriptItem::Error { error } => {
                out.push('\n');
                quote(
                    &mut out,
                    &format!("Error: {}\n\n{}", error.title, error.detail),
                );
            }
            TranscriptItem::Edit { text } => {
                out.push('\n');
                fenced(&mut out, "", text);
            }
            TranscriptItem::TodoUpdate { text } => section(&mut out, "Todos", text),
            TranscriptItem::WorkLog { text } => {
                out.push('\n');
                quote(&mut out, text);
            }
            TranscriptItem::PeerMessage {
                session_id,
                outgoing,
                text,
                ..
            } => {
                let heading = if *outgoing {
                    format!("To session {session_id}")
                } else {
                    format!("From session {session_id}")
                };
                section(&mut out, &heading, text);
            }
            // Never delivered, so not part of the conversation.
            TranscriptItem::QueuedUserMessage { .. } => {}
        }
    }
    out
}

fn section(out: &mut String, heading: &str, text: &str) {
    out.push_str(&format!("\n## {heading}\n\n{}\n", text.trim_end()));
}

fn quote(out: &mut String, text: &str) {
    for line in text.trim_end().lines() {
        if line.is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str(&format!("> {line}\n"));
        }
    }
}

/// A fenced block whose fence is longer than any backtick run inside it.
pub(super) fn fenced(out: &mut String, info: &str, text: &str) {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    out.push_str(&format!("{fence}{info}\n{}\n{fence}\n", text.trim_end()));
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first `limit` lines of `text`, with a count of what was cut.
pub(super) fn head_lines(text: &str, limit: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let mut kept = lines
        .iter()
        .take(limit)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > limit {
        kept.push_str(&format!("\n… {} more lines", lines.len() - limit));
    }
    kept
}

/// A fenced block indented under a list item.
fn indented_block(out: &mut String, info: &str, text: &str) {
    let mut block = String::new();
    fenced(&mut block, info, text);
    for line in block.lines() {
        out.push_str(&format!("  {line}\n"));
    }
}

fn tool_item(out: &mut String, tool: &ToolActivity) {
    let status = match tool.status {
        ToolStatus::Succeeded => "",
        ToolStatus::Running => " — running",
        ToolStatus::Failed => " — failed",
        ToolStatus::Interrupted => " — interrupted",
    };
    let arguments = one_line(&tool.arguments);
    let arguments = if arguments.chars().count() > ARGUMENT_CHARS {
        format!(
            "{}…",
            arguments.chars().take(ARGUMENT_CHARS).collect::<String>()
        )
    } else {
        arguments
    };
    out.push_str(&format!("- **{}**{status}", tool.name));
    if !arguments.is_empty() && arguments != "{}" {
        out.push_str(&format!(" `{}`", arguments.replace('`', "'")));
    }
    out.push('\n');
    if let Some(result) = tool.result.as_deref().filter(|r| !r.trim().is_empty()) {
        indented_block(out, "", &head_lines(result, RESULT_LINES));
    }
    if let Some(diff) = tool.diff.as_deref() {
        let rendered = diff
            .files()
            .map(crate::diff::FileDiff::render_for_hook)
            .collect::<String>();
        indented_block(out, "diff", &head_lines(&rendered, DIFF_LINES));
    }
}
