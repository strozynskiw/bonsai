//! `GET /sessions/{id}/export`: a whole transcript as one file to share or
//! keep outside bonsai. Markdown is for reading; JSON carries the transcript
//! entries with retained inspection evidence (ordinary API pages omit sections).

use serde_json::{Value, json};

use crate::protocol::{CommandOutputKind, ToolActivity, ToolStatus, TranscriptItem};
use crate::storage::SessionSummary;

/// Lines of a tool's result kept in the Markdown export; the JSON export
/// keeps everything.
const RESULT_LINES: usize = 40;

/// The file formats `?format=` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Markdown,
    Json,
}

impl Format {
    /// Read the `format` query parameter; absent means Markdown. `None` for
    /// an unknown format or any other parameter.
    pub(crate) fn from_query(query: Option<&str>) -> Option<Self> {
        let mut format = Self::Markdown;
        for pair in query
            .unwrap_or_default()
            .split('&')
            .filter(|p| !p.is_empty())
        {
            format = match pair.split_once('=')? {
                ("format", "markdown" | "md") => Self::Markdown,
                ("format", "json") => Self::Json,
                _ => return None,
            };
        }
        Some(format)
    }

    pub(crate) const fn content_type(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown; charset=utf-8",
            Self::Json => "application/json",
        }
    }

    /// The download's file name.
    pub(crate) fn file_name(self, session: i64) -> String {
        let extension = match self {
            Self::Markdown => "md",
            Self::Json => "json",
        };
        format!("bonsai-session-{session}.{extension}")
    }
}

fn title(summary: &SessionSummary) -> Option<&str> {
    Some(summary.summary.trim()).filter(|t| !t.is_empty())
}

/// The JSON export: the session's header fields and every transcript entry.
pub(crate) fn json(summary: &SessionSummary, transcript: &[TranscriptItem]) -> Value {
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
        "transcript": transcript.iter().map(super::contract::without_error_diagnostics).collect::<Vec<_>>(),
    })
}

/// The Markdown export: one `##` heading per turn, tool calls as list items
/// with their results trimmed, and the run's completion report.
pub(crate) fn markdown(summary: &SessionSummary, transcript: &[TranscriptItem]) -> String {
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
    for item in transcript {
        let projected = super::contract::without_error_diagnostics(item);
        let item = projected.as_ref();
        let tools = matches!(
            item,
            TranscriptItem::ToolActivity(_) | TranscriptItem::ExecutionGroup(_)
        );
        if tools && !in_tools {
            out.push_str("\n### Tools\n\n");
        }
        in_tools = tools;
        match item {
            TranscriptItem::UserMessage { text } => section(&mut out, "You", text),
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
fn fenced(out: &mut String, info: &str, text: &str) {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    out.push_str(&format!("{fence}{info}\n{}\n{fence}\n", text.trim_end()));
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tool_item(out: &mut String, tool: &ToolActivity) {
    let status = match tool.status {
        ToolStatus::Succeeded => "",
        ToolStatus::Running => " — running",
        ToolStatus::Failed => " — failed",
        ToolStatus::Interrupted => " — interrupted",
    };
    let arguments = one_line(&tool.arguments);
    let arguments = if arguments.chars().count() > 120 {
        format!("{}…", arguments.chars().take(120).collect::<String>())
    } else {
        arguments
    };
    out.push_str(&format!("- **{}**{status}", tool.name));
    if !arguments.is_empty() && arguments != "{}" {
        out.push_str(&format!(" `{}`", arguments.replace('`', "'")));
    }
    out.push('\n');
    let Some(result) = tool.result.as_deref().filter(|r| !r.trim().is_empty()) else {
        return;
    };
    let lines: Vec<&str> = result.trim_end().lines().collect();
    let mut kept = lines
        .iter()
        .take(RESULT_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > RESULT_LINES {
        kept.push_str(&format!("\n… {} more lines", lines.len() - RESULT_LINES));
    }
    let mut block = String::new();
    fenced(&mut block, "", &kept);
    for line in block.lines() {
        out.push_str(&format!("  {line}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ExecutionGroup, ToolCallTiming, TranscriptError};

    fn summary(title: &str) -> SessionSummary {
        SessionSummary {
            id: crate::storage::SessionId::from_raw(7),
            project_path: "/tmp/project".to_owned(),
            name: "/tmp/project".to_owned(),
            summary: title.to_owned(),
            provider_id: "mock".to_owned(),
            model: "m1".to_owned(),
            reasoning: Default::default(),
            status: crate::storage::SessionStatus::from_db_str("closed"),
            kind: crate::storage::SessionKind::Task,
            lifecycle_diagnostic: None,
            terminal_reason: None,
            latest_task: None,
            updated_at_ms: 1,
            message_count: 2,
            prompt_token_count: 10,
            completion_token_count: 5,
            cache_read_input_token_count: 0,
            cache_creation_input_token_count: 0,
            cache_measured_input_token_count: 0,
            cost_micros: 12_500,
            no_cache_cost_micros: 0,
            source_plan_id: None,
        }
    }

    fn tool(name: &str, arguments: &str, result: &str, status: ToolStatus) -> ToolActivity {
        ToolActivity {
            id: name.to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
            delegated_model: None,
            status,
            result: Some(result.to_owned()),
            diff: None,
            tool_result: None,
            timing: ToolCallTiming::default(),
        }
    }

    #[test]
    fn format_reads_the_query() {
        assert_eq!(Format::from_query(None), Some(Format::Markdown));
        assert_eq!(Format::from_query(Some("format=json")), Some(Format::Json));
        assert_eq!(
            Format::from_query(Some("format=md")),
            Some(Format::Markdown)
        );
        assert_eq!(Format::from_query(Some("format=pdf")), None);
        assert_eq!(Format::from_query(Some("limit=3")), None);
        assert_eq!(Format::from_query(Some("format")), None);
        assert_eq!(Format::Json.file_name(7), "bonsai-session-7.json");
    }

    #[test]
    fn markdown_has_a_heading_per_turn_and_trims_tool_results() {
        let long = (1..=50)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let transcript = vec![
            TranscriptItem::UserMessage {
                text: "Fix the parser".into(),
            },
            TranscriptItem::QueuedUserMessage {
                id: 1,
                text: "never sent".into(),
                delivery: crate::protocol::FollowUpDelivery::Queue,
            },
            TranscriptItem::ReasoningSummary {
                text: "Read it first".into(),
            },
            TranscriptItem::ExecutionGroup(ExecutionGroup {
                id: 1,
                finished: true,
                tools: vec![
                    tool(
                        "read",
                        r#"{"path":"src/a.rs"}"#,
                        &long,
                        ToolStatus::Succeeded,
                    ),
                    tool(
                        "bash",
                        r#"{"command":"cargo test"}"#,
                        "has ``` fence",
                        ToolStatus::Failed,
                    ),
                ],
            }),
            TranscriptItem::AssistantMessage {
                text: "Done.".into(),
            },
            TranscriptItem::Error {
                error: TranscriptError {
                    title: "Provider".into(),
                    detail: "rate limited".into(),
                },
            },
        ];
        let md = markdown(&summary("Parser fix"), &transcript);
        assert!(
            md.starts_with("# Parser fix\n\n- Session: 7\n- Model: mock/m1\n- Cost: $0.0125\n"),
            "{md}"
        );
        let headings: Vec<_> = md.lines().filter(|l| l.starts_with('#')).collect();
        assert_eq!(
            headings,
            ["# Parser fix", "## You", "### Tools", "## Assistant"]
        );
        assert!(!md.contains("never sent"));
        assert!(md.contains("> Reasoning: Read it first"));
        assert!(md.contains("- **read** `{\"path\":\"src/a.rs\"}`"));
        assert!(md.contains("line 40\n") && !md.contains("line 41\n"));
        assert!(md.contains("… 10 more lines"));
        assert!(md.contains("- **bash** — failed"));
        // A result holding a fence gets a longer one.
        assert!(md.contains("  ````\n  has ``` fence\n  ````"));
        assert!(md.contains(
            "> Error: execution_failed\n>\n> Execution failed; inspect local diagnostics"
        ));
        assert!(!md.contains("rate limited"));
        assert!(markdown(&summary(" "), &[]).starts_with("# Session 7\n"));
    }

    #[test]
    fn json_matches_the_documented_fixture() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../docs/server-contract.json")).unwrap();
        let sample = &fixture["export"]["json"];
        let exported = json(
            &summary("Parser fix"),
            &[TranscriptItem::UserMessage {
                text: "Hello".into(),
            }],
        );
        let keys = |v: &Value| {
            let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(keys(&exported), keys(sample));
        assert_eq!(keys(&exported["usage"]), keys(&sample["usage"]));
        assert_eq!(exported["transcript"], sample["transcript"]);
        assert_eq!(fixture["export"]["formats"], json!(["markdown", "json"]));
    }

    #[test]
    fn downloads_omit_internal_error_diagnostics_in_both_formats() {
        let transcript = [
            TranscriptItem::Error {
                error: crate::protocol::TranscriptError {
                    title: "private-title".into(),
                    detail: "private-diagnostic-marker".into(),
                },
            },
            TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Error,
                text: "private-diagnostic-marker".into(),
            },
        ];
        let summary = summary("Failure");
        for exported in [
            json(&summary, &transcript).to_string(),
            markdown(&summary, &transcript),
        ] {
            assert!(!exported.contains("private-diagnostic-marker"));
            assert!(!exported.contains("private-title"));
            assert!(exported.contains(super::super::contract::EXECUTION_FAILED_CODE));
        }
    }
}
