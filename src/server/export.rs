//! `GET /sessions/{id}/export`: a whole transcript as one file to share or
//! keep outside bonsai. The rendering is shared with `bonsai export` and
//! `/export session` in [`crate::session_export`]; this module owns only the
//! HTTP side (query parsing, content type, file name).

use crate::protocol::TranscriptItem;
use crate::storage::SessionSummary;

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

impl From<Format> for crate::session_export::ExportFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Markdown => Self::Markdown,
            Format::Json => Self::Json,
        }
    }
}

/// Render the download. Browser clients get reasoning (as before) but never
/// internal error diagnostics, and every export is redacted.
pub(crate) fn render(
    format: Format,
    summary: &SessionSummary,
    transcript: &[TranscriptItem],
) -> String {
    crate::session_export::render(
        summary,
        transcript,
        crate::session_export::ExportOptions {
            format: format.into(),
            reasoning: crate::session_export::ReasoningInclusion::Include,
            diagnostics: crate::session_export::DiagnosticsInclusion::Omit,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        CommandOutputKind, ExecutionGroup, ToolActivity, ToolCallTiming, ToolStatus,
        TranscriptError,
    };
    use serde_json::{Value, json};

    fn markdown(summary: &SessionSummary, transcript: &[TranscriptItem]) -> String {
        render(Format::Markdown, summary, transcript)
    }

    fn json(summary: &SessionSummary, transcript: &[TranscriptItem]) -> Value {
        serde_json::from_str(&render(Format::Json, summary, transcript)).unwrap()
    }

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
            archived_at_ms: None,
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
            forked_from: None,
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
            assert_eq!(
                exported
                    .matches(crate::protocol::diagnostics::EXECUTION_FAILED_CODE)
                    .count(),
                1
            );
            assert!(exported.contains("A terminal command could not run."));
        }
    }
}
