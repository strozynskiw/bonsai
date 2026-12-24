use serde_json::Value;

use super::render::{DIFF_LINES, RESULT_LINES, fenced, head_lines};
use super::*;
use crate::completion_report::{
    CompletionEvidenceSnapshot, CompletionReport, CompletionSessionEvidence, CompletionStatus,
};
use crate::protocol::{ExecutionGroup, ToolActivity, ToolStatus, TranscriptError, TranscriptItem};
use crate::storage::test_utils::TestStorage;
use crate::verification::{VerificationCheck, VerificationKind, VerificationRunRecord};

const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

fn github_token() -> String {
    format!("ghp_{}", "a1B2c3D4e5".repeat(4))
}

fn tool_activity(name: &str, arguments: &str, result: &str) -> ToolActivity {
    ToolActivity {
        id: format!("call-{name}"),
        name: name.to_string(),
        arguments: arguments.to_string(),
        delegated_model: None,
        status: ToolStatus::Succeeded,
        result: Some(result.to_string()),
        diff: None,
        tool_result: None,
        timing: Default::default(),
    }
}

fn completion_report() -> CompletionReport {
    let mut report = CompletionReport::from_evidence(
        CompletionStatus::Completed,
        CompletionEvidenceSnapshot::default(),
        CompletionSessionEvidence {
            completion_guard: None,
            verification: None,
            review: None,
            authorization_decisions: &[],
            usage: crate::agent::UsageTotals::default(),
            session_budget: crate::run_budget::SessionBudgetUsage::default(),
            budget_exhaustion: None,
        },
    );
    report.verification = Some(VerificationRunRecord::running(
        VerificationKind::Test,
        &[VerificationCheck {
            name: "unit".to_string(),
            command: format!("TOKEN={} cargo test", github_token()),
        }],
    ));
    report
}

fn transcript() -> Vec<TranscriptItem> {
    let mut edit = tool_activity("edit", r#"{"path":"src/a.rs"}"#, "edited");
    edit.diff = Some(Box::new(crate::diff::build_file_diff(
        "src/a.rs".to_string(),
        Some("let key = 1;\n"),
        &format!("let key = \"{AWS_KEY}\";\n"),
    )));
    vec![
        TranscriptItem::UserMessage {
            text: format!("use key {AWS_KEY} please"),
        },
        TranscriptItem::ReasoningSummary {
            text: "thinking about the key".to_string(),
        },
        TranscriptItem::AssistantMessage {
            text: "Done.".to_string(),
        },
        TranscriptItem::ExecutionGroup(ExecutionGroup {
            id: 1,
            finished: true,
            tools: vec![
                tool_activity(
                    "bash",
                    &format!(r#"{{"command":"curl -H 'x: {}'"}}"#, github_token()),
                    "ok",
                ),
                edit,
            ],
        }),
        TranscriptItem::Error {
            error: TranscriptError {
                title: "Provider error".to_string(),
                detail: "429".to_string(),
            },
        },
        TranscriptItem::QueuedUserMessage {
            id: 9,
            text: "never delivered".to_string(),
            delivery: crate::protocol::FollowUpDelivery::Queue,
        },
        TranscriptItem::CompletionReport(Box::new(completion_report())),
    ]
}

async fn seeded() -> (TestStorage, SessionId) {
    let fixture = TestStorage::new().await;
    let session_id = fixture.start_session().await;
    fixture
        .storage
        .replace_transcript_snapshot(session_id, &transcript())
        .await
        .unwrap();
    (fixture, session_id)
}

const MARKDOWN: ExportOptions =
    ExportOptions::local(ExportFormat::Markdown, ReasoningInclusion::Omit);
const JSON: ExportOptions = ExportOptions::local(ExportFormat::Json, ReasoningInclusion::Omit);

#[tokio::test]
async fn markdown_export_covers_the_transcript_and_redacts_secrets() {
    let (fixture, session_id) = seeded().await;
    let text = export_session(&fixture.storage, session_id, MARKDOWN)
        .await
        .unwrap();

    assert!(
        text.starts_with(&format!("# Session {session_id}\n")),
        "{text}"
    );
    assert!(text.contains("## You\n\nuse key [REDACTED:AWS access key] please"));
    assert!(text.contains("## Assistant\n\nDone."));
    assert!(text.contains("- **bash** `{\"command\":\"curl -H 'x: [REDACTED:"));
    assert!(text.contains("- **edit** `{\"path\":\"src/a.rs\"}`"));
    assert!(text.contains("  ```diff\n  diff --bonsai modified src/a.rs"));
    // Local exports keep the owner's own error detail.
    assert!(text.contains("> Error: Provider error\n>\n> 429"));
    assert!(text.contains("### Result"));
    assert!(text.contains("Checks:\n\n- unit (pending)\n"));
    assert!(text.contains("```text\nTOKEN=[REDACTED:"));
    assert!(!text.contains("never delivered"));
    assert!(!text.contains("thinking about the key"));
    assert_eq!(crate::redact::first_secret(&text), None, "{text}");
    // Commands are inert: no shell-tagged fence a viewer would offer to run.
    assert!(!text.contains("```bash") && !text.contains("```sh"));
}

#[tokio::test]
async fn json_export_keeps_the_server_shape_and_is_redacted() {
    let (fixture, session_id) = seeded().await;
    let text = export_session(&fixture.storage, session_id, JSON)
        .await
        .unwrap();
    assert_eq!(crate::redact::first_secret(&text), None, "{text}");

    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["session_id"], session_id.as_i64());
    let entries = value["transcript"].as_array().unwrap();
    let types = entries
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        types,
        [
            "user_message",
            "assistant_message",
            "execution_group",
            "error",
            "completion_report"
        ]
    );
    assert_eq!(entries[3]["data"]["error"]["detail"], "429");
    assert!(
        entries[4]["data"]["verification"]["checks"][0]["command"]
            .as_str()
            .unwrap()
            .starts_with("TOKEN=[REDACTED:")
    );
}

#[tokio::test]
async fn reasoning_is_opt_in() {
    let (fixture, session_id) = seeded().await;
    let options = ExportOptions::local(ExportFormat::Markdown, ReasoningInclusion::Include);
    let text = export_session(&fixture.storage, session_id, options)
        .await
        .unwrap();
    assert!(text.contains("> Reasoning: thinking about the key"));
}

#[tokio::test]
async fn missing_session_is_an_error() {
    let fixture = TestStorage::new().await;
    let err = export_session(&fixture.storage, SessionId::from_raw(4242), MARKDOWN)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "No session #4242.");
}

#[test]
fn long_output_is_cut_with_a_count() {
    let long = (1..=50)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let kept = head_lines(&long, RESULT_LINES);
    assert!(kept.contains("line 40\n") && !kept.contains("line 41"));
    assert!(kept.ends_with("… 10 more lines"));
    assert_eq!(head_lines("ok", DIFF_LINES), "ok");
}

#[test]
fn fences_outgrow_backticks_in_content() {
    let mut out = String::new();
    fenced(&mut out, "text", "before\n````\nafter");
    assert!(out.starts_with("`````text\n"));
    assert!(out.ends_with("\n`````\n"));

    let mut plain = String::new();
    fenced(&mut plain, "text", "no ticks");
    assert_eq!(plain, "```text\nno ticks\n```\n");
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
}

#[test]
fn cli_arguments_parse() {
    let command = ExportCommand::parse(&args(&["52"])).unwrap();
    assert_eq!(command.session_id, 52);
    assert_eq!(command.resolved_format(), ExportFormat::Markdown);
    assert_eq!(command.reasoning, ReasoningInclusion::Omit);
    assert_eq!(command.output, None);

    let command =
        ExportCommand::parse(&args(&["#7", "--reasoning", "-o", "out/session.json"])).unwrap();
    assert_eq!(command.session_id, 7);
    assert_eq!(command.reasoning, ReasoningInclusion::Include);
    assert_eq!(command.resolved_format(), ExportFormat::Json);

    let command =
        ExportCommand::parse(&args(&["7", "--format", "md", "--output", "x.json"])).unwrap();
    assert_eq!(command.resolved_format(), ExportFormat::Markdown);

    for bad in [
        &[][..],
        &["abc"],
        &["0"],
        &["7", "8"],
        &["7", "--format"],
        &["7", "--format", "html"],
        &["7", "--output"],
        &["7", "--reasoning", "--reasoning"],
        &["7", "--nope"],
    ] {
        assert!(ExportCommand::parse(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn tui_arguments_parse() {
    let request = TuiExportRequest::parse("").unwrap();
    assert_eq!(request.path, None);
    assert_eq!(request.resolved_format(), ExportFormat::Markdown);

    let request = TuiExportRequest::parse("notes/s.json --reasoning").unwrap();
    assert_eq!(request.path.as_deref(), Some("notes/s.json"));
    assert_eq!(request.resolved_format(), ExportFormat::Json);
    assert_eq!(request.reasoning, ReasoningInclusion::Include);

    let request = TuiExportRequest::parse("--json").unwrap();
    assert_eq!(request.resolved_format(), ExportFormat::Json);

    for bad in ["a.md b.md", "--json --json", "--html"] {
        assert!(TuiExportRequest::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn default_file_name_matches_format() {
    let id = SessionId::from_raw(12);
    assert_eq!(
        default_file_name(id, ExportFormat::Markdown),
        "bonsai-session-12.md"
    );
    assert_eq!(
        default_file_name(id, ExportFormat::Json),
        "bonsai-session-12.json"
    );
}

#[tokio::test]
async fn workdir_targets_stay_inside_and_never_overwrite() {
    let root = tempfile::TempDir::new().unwrap();
    let target = prepare_workdir_target(root.path(), "exports/s.md")
        .await
        .unwrap();
    assert_eq!(target, root.path().join("exports/s.md"));

    write_new_file(&target, "one").await.unwrap();
    assert!(write_new_file(&target, "two").await.is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "one");

    for bad in ["/tmp/s.md", "../s.md", "exports/s.md", "."] {
        assert!(
            prepare_workdir_target(root.path(), bad).await.is_err(),
            "{bad}"
        );
    }
}

#[test]
fn control_bytes_are_stripped_before_redaction() {
    let fixture_summary = |id| crate::storage::SessionSummary {
        id: SessionId::from_raw(id),
        project_path: String::new(),
        name: String::new(),
        summary: String::new(),
        provider_id: "p".into(),
        model: "m".into(),
        reasoning: Default::default(),
        status: crate::storage::SessionStatus::from_db_str("closed"),
        kind: crate::storage::SessionKind::Task,
        lifecycle_diagnostic: None,
        terminal_reason: None,
        archived_at_ms: None,
        latest_task: None,
        updated_at_ms: 0,
        message_count: 0,
        prompt_token_count: 0,
        completion_token_count: 0,
        cache_read_input_token_count: 0,
        cache_creation_input_token_count: 0,
        cache_measured_input_token_count: 0,
        cost_micros: 0,
        no_cache_cost_micros: 0,
        source_plan_id: None,
        forked_from: None,
    };
    let token = github_token();
    // A NUL run from binary output, and an escape splitting a token.
    let split = format!("{}\u{1b}[0m{}", &token[..8], &token[8..]);
    let transcript = [TranscriptItem::ToolActivity(tool_activity(
        "grep",
        "{}",
        &format!("a.o:1:\0\0\u{e}bin\n{split}"),
    ))];
    for format in [ExportFormat::Markdown, ExportFormat::Json] {
        let text = render(
            &fixture_summary(1),
            &transcript,
            ExportOptions::local(format, ReasoningInclusion::Omit),
        );
        assert!(
            !text
                .chars()
                .any(|ch| ch.is_control() && ch != '\n' && ch != '\t'),
            "{text:?}"
        );
        assert!(!text.contains("\\u0000"), "{text}");
        assert!(text.contains("[REDACTED:"), "{text}");
        assert!(!text.contains(&token[8..]), "{text}");
    }
}
