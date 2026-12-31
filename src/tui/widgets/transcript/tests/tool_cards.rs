use super::*;
use crate::tui::widgets::transcript::tool_card::{
    execution_group_summary, tool_waits_for_permission,
};

#[test]
fn renders_headings_inline_code_and_lists() {
    let lines = render_markdown("# Title\n\n- item with `code`\n1. numbered\nplain text", 40);

    let rendered = rendered_text(lines);

    assert!(rendered.iter().any(|line| line.contains("Title")));
    assert!(rendered.iter().any(|line| line.contains("item with code")));
    assert!(rendered.iter().any(|line| line.contains("numbered")));
}

#[test]
fn queued_message_title_renders_cancel_label() {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript.push(TranscriptItem::QueuedUserMessage {
        id: 1,
        text: "queued text".to_string(),
        delivery: crate::tui::app::FollowUpDelivery::Queue,
    });

    let rendered = rendered_text(transcript_lines(&app, 80));

    assert!(
        rendered
            .iter()
            .any(|line| line.contains("queued") && line.trim_end().ends_with("Del")),
        "queued title should render a trailing cancel label: {rendered:?}"
    );
}

#[test]
fn diff_tool_activity_renders_comparison_view() {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ToolActivity(ToolActivity {
            id: "tool-1".to_string(),
            name: "write".to_string(),
            arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("Wrote src/main.rs".to_string()),
            diff: Some(Box::new(FileDiff {
                path: "src/main.rs".to_string(),
                status: DiffStatus::Modified,
                hunks: vec![DiffHunk {
                    old_start: 1,
                    new_start: 1,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Removed,
                            content: "old".to_string(),
                            old_line: Some(1),
                            new_line: None,
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            content: "new".to_string(),
                            old_line: None,
                            new_line: Some(1),
                        },
                    ],
                }],
                truncated: false,
                old_size: Some(3),
                new_size: 3,
                added_lines: 1,
                removed_lines: 1,
                additional_files: Box::default(),
                net: None,
            })),
            started_at: std::time::Instant::now(),
            finished_at: Some(std::time::Instant::now()),
            timing: Default::default(),
        }));

    let rows = transcript_lines(&app, 80);
    for row in rows.iter().filter(|row| row.width() > 0) {
        assert!(row.to_string().starts_with("┃ "));
        assert_eq!(row.style.bg, Some(theme::palette().tool_block));
    }
    let rendered = rendered_text(rows);

    // Keep the summary intact above the compact patch excerpt.
    assert!(
        rendered.iter().any(|line| line.contains("✓ edited")
            && line.contains("src/main.rs")
            && line.contains("+1 -1")),
        "edit heading should carry status, path, and diff counts: {rendered:?}"
    );
    assert!(
        rendered.iter().any(|line| line.contains("- old")),
        "accepted patch should include a short excerpt: {rendered:?}"
    );
    assert!(
        rendered.iter().any(|line| line.contains("+ new")),
        "accepted patch should include a short excerpt: {rendered:?}"
    );
}

#[test]
fn compact_search_shows_query_and_filters_without_leaking_other_arguments() {
    let now = std::time::Instant::now();
    for (name, pattern, expected) in [
        (
            "grep",
            "can_write",
            r#"Search "can_write" in src · !**/tests/** · rust"#,
        ),
        ("glob", "**/*.rs", r#"Find files "**/*.rs" in src"#),
    ] {
        let mut tool = ToolActivity::new(
            "search".into(),
            name.into(),
            serde_json::json!({"path":"src","pattern":pattern,"glob":"!**/tests/**",
                "type":"rust","extra":"unrelated"})
            .to_string(),
            now,
        );
        tool.status = ToolStatus::Succeeded;
        tool.finished_at = Some(now);
        let text = rendered_text(transcript_lines_for_activity(&tool, 84)).join("\n");
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("unrelated"));
        tool.arguments =
            serde_json::json!({"path":"src","pattern":"权限🌳".repeat(32)}).to_string();
        let lines = transcript_lines_for_activity(&tool, 36);
        assert!(lines.iter().all(|row| row.width() <= 36));
        assert!(lines.iter().any(|row| row.to_string().contains("in src")));
    }
}

#[test]
fn long_read_path_keeps_the_filename_on_one_card_row() {
    let activity = ToolActivity {
        id: "tool-1".to_string(),
        name: "read".to_string(),
        arguments: r#"{"file_path":"/Users/wojtek/code/bonsai/src/tui/widgets/transcript.rs"}"#
            .to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some("ok".to_string()),
        diff: None,
        started_at: std::time::Instant::now(),
        finished_at: Some(std::time::Instant::now()),
        timing: Default::default(),
    };
    let lines = transcript_lines_for_activity(&activity, 36);
    let rows: Vec<_> = lines.iter().filter(|l| l.width() > 0).collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].to_string().contains("transcript.rs"));
    assert!(rows[0].width() <= 36);
    assert_eq!(rows[0].style.bg, Some(theme::palette().tool_block));
    assert!(rows[0].to_string().starts_with("┃ "));
}

fn transcript_lines_for_activity(activity: &ToolActivity, width: usize) -> Vec<Line<'static>> {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ToolActivity(activity.clone()));
    transcript_lines(&app, width)
}

fn bash_result_with_summary(
    body: &str,
    exit_code: &str,
    timed_out: bool,
    duration: &str,
    stdout_bytes: usize,
    stderr_bytes: usize,
    saved_output: Option<&str>,
) -> String {
    bash_result_with_command_summary(
        "cargo test",
        body,
        exit_code,
        timed_out,
        duration,
        (stdout_bytes, stderr_bytes),
        saved_output,
    )
}

fn bash_result_with_command_summary(
    command: &str,
    body: &str,
    exit_code: &str,
    timed_out: bool,
    duration: &str,
    bytes: (usize, usize),
    saved_output: Option<&str>,
) -> String {
    let (stdout_bytes, stderr_bytes) = bytes;
    let mut result = String::new();
    if !body.is_empty() {
        result.push_str(body);
        result.push_str("\n\n");
    }
    result.push_str("[Command summary]\n");
    result.push_str(&format!("command: {command}\n"));
    result.push_str(&format!("exit_code: {exit_code}\n"));
    result.push_str(&format!("timed_out: {timed_out}\n"));
    if timed_out {
        result.push_str("timeout_seconds: 30\n");
    }
    result.push_str(&format!("duration: {duration}\n"));
    result.push_str(&format!("stdout_bytes: {stdout_bytes}\n"));
    result.push_str(&format!("stderr_bytes: {stderr_bytes}\n"));
    result.push_str(&format!(
        "combined_output_chars: {}\n",
        stdout_bytes + stderr_bytes
    ));
    if let Some(path) = saved_output {
        result.push_str(&format!("saved_output: {path}\n"));
    }
    result.push_str("last_output:\n");
    result.push_str(if body.is_empty() { "(no output)" } else { body });
    result
}

#[test]
fn lists_use_bullet_markers() {
    let lines = render_markdown("- one\n- two\n", 40);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(
        rendered
            .iter()
            .any(|line| line.contains("•") && line.contains("one"))
    );
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("•") && line.contains("two"))
    );
}

#[test]
fn blocks_are_separated_by_a_blank_line() {
    // Paragraphs and lists get one blank separator line so the transcript
    // breathes; consecutive items of one list stay together.
    let rendered = rendered_text(render_markdown("- one\n- two\n\npara", 40));
    let one = rendered.iter().position(|l| l.contains("one")).unwrap();
    let two = rendered.iter().position(|l| l.contains("two")).unwrap();
    let para = rendered.iter().position(|l| l.contains("para")).unwrap();

    assert_eq!(
        two,
        one + 1,
        "list items should not be separated by a blank"
    );
    assert_eq!(
        para,
        two + 2,
        "a blank line should sit between the list and the paragraph"
    );
    // The document neither starts nor ends on a blank separator.
    assert!(!rendered.first().unwrap().trim().is_empty());
    assert!(!rendered.last().unwrap().trim().is_empty());
}

#[test]
fn execution_group_summary_reports_running_count_only() {
    let group = execution_group(
        1,
        std::time::Instant::now(),
        vec![
            ToolActivity {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Running,
                result: None,
                diff: None,
                started_at: std::time::Instant::now(),
                finished_at: None,
                timing: Default::default(),
            },
            ToolActivity {
                id: "call-2".to_string(),
                name: "bash".to_string(),
                arguments: "{}".to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Running,
                result: None,
                diff: None,
                started_at: std::time::Instant::now(),
                finished_at: None,
                timing: Default::default(),
            },
        ],
        None,
    );
    let (summary, _, _) = execution_group_summary(&group);
    // The pending bash call has no command yet. It cannot be classified as read-only.
    assert_eq!(summary, "Run · 2 tools · 2 running");
}

#[test]
fn execution_group_summary_uses_tool_card_style() {
    let group = execution_group(
        1,
        std::time::Instant::now(),
        vec![
            ToolActivity {
                id: "call-1".to_string(),
                name: "write".to_string(),
                arguments: "{}".to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("ok".to_string()),
                diff: None,
                started_at: std::time::Instant::now(),
                finished_at: Some(std::time::Instant::now()),
                timing: Default::default(),
            },
            ToolActivity {
                id: "call-2".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Failed,
                result: Some("nope".to_string()),
                diff: None,
                started_at: std::time::Instant::now(),
                finished_at: Some(std::time::Instant::now()),
                timing: Default::default(),
            },
        ],
        None,
    );
    let (summary, accent, background) = execution_group_summary(&group);
    assert!(summary.contains("Edit"), "{summary}");
    assert!(summary.contains("2 tools"), "{summary}");
    assert!(summary.contains("1 ok / 1 failed"), "{summary}");
    assert!(!summary.contains("nope"), "{summary}");
    assert_eq!(accent, theme::palette().tool);
    assert_eq!(background, theme::palette().tool_block);
}

fn label_activity(name: &str, arguments: &str, status: ToolStatus) -> ToolActivity {
    let now = std::time::Instant::now();
    ToolActivity {
        id: format!("call-{name}"),
        name: name.into(),
        arguments: arguments.into(),
        delegated_model: None,
        tool_result: None,
        status,
        result: None,
        diff: None,
        started_at: now,
        finished_at: (status != ToolStatus::Running).then_some(now),
        timing: Default::default(),
    }
}

#[test]
fn plan_tool_chat_distinguishes_drafting_and_follow_up_actions() {
    let tools = [
        (
            "plan_replace_draft",
            r#"{"episode_action":"new_topic","title":"Support parentheses","tasks":[{"text":"Extend parser"}]}"#,
            "Drafted plan Support parentheses",
        ),
        (
            "plan_patch_section",
            r#"{"heading":"Implementation details","operation":"append","text":"Handle nesting"}"#,
            "Updated section Implementation details",
        ),
        (
            "plan_tasks",
            r#"{"operation":"inspect"}"#,
            "Inspected tasks",
        ),
        (
            "plan_findings",
            r#"{"operation":"add","issue":"Missing nesting limit"}"#,
            "Recorded finding Missing nesting limit",
        ),
        (
            "start_new_plan",
            r#"{"summary":"Group terms"}"#,
            "Offered new plan Group terms",
        ),
    ];
    let mut group = execution_group(1, std::time::Instant::now(), Vec::new(), None);
    for (name, args, expected) in tools {
        let tool = label_activity(name, args, ToolStatus::Succeeded);
        let row = rendered_text(transcript_lines_for_activity(&tool, 56)).join(" ");
        assert!(row.contains(expected), "{row}");
        assert!(!row.contains(name), "{row}");
        assert_eq!(tool.name, name);
        assert_eq!(tool.arguments, args);
        group.tools.push(tool);
        let (summary, _, _) = execution_group_summary(&group);
        assert!(summary.starts_with("Plan · "), "{summary}");
    }
}

#[test]
fn plan_tool_chat_keeps_incomplete_work_and_unknown_tools_distinct() {
    for status in [
        ToolStatus::Running,
        ToolStatus::Failed,
        ToolStatus::Interrupted,
    ] {
        let tool = label_activity(
            "plan_replace_draft",
            r#"{"title":"Support parentheses"}"#,
            status,
        );
        let row = rendered_text(transcript_lines_for_activity(&tool, 80)).join(" ");
        assert!(row.contains("Support parentheses"), "{row}");
        assert!(
            !row.contains("Drafted plan") && !row.contains("plan_replace_draft"),
            "{row}"
        );
    }
    for (name, args, expected) in [
        (
            "plan_patch_section",
            r#"{"operation":"remove","heading":"Approach"}"#,
            "Removed section Approach",
        ),
        (
            "plan_tasks",
            r#"{"operation":"move_phase","phase":"Check","target":"Build"}"#,
            "Moved phase Check",
        ),
        (
            "plan_findings",
            r#"{"operation":"resolve","finding":"Overflow"}"#,
            "Resolved finding Overflow",
        ),
        ("plan_extension", "{}", "plan_extension"),
        (
            "mcp__team__plan_replace_draft",
            "{}",
            "mcp__team__plan_replace_draft",
        ),
    ] {
        let tool = label_activity(name, args, ToolStatus::Succeeded);
        let row = rendered_text(transcript_lines_for_activity(&tool, 80)).join(" ");
        assert!(row.contains(expected), "{row}");
    }
}

#[test]
fn plan_tool_chat_shows_the_chat_title_instead_of_episode_metadata() {
    let tool = label_activity(
        "set_session_title",
        r#"{"episode_action":"new_topic","title":"Test permission"}"#,
        ToolStatus::Succeeded,
    );
    let row = rendered_text(transcript_lines_for_activity(&tool, 56)).join(" ");
    assert!(row.contains("Chat title Test permission"), "{row}");
    assert!(!row.contains("new_topic"), "{row}");
}

#[test]
fn plan_tool_chat_uses_the_same_subject_in_screen_reader_mode() {
    let tool = label_activity(
        "plan_patch_section",
        r#"{"heading":"Parser","operation":"append","text":"Avoid repeating the section"}"#,
        ToolStatus::Succeeded,
    );
    let mut app = AppState::new("opencode", "test-model".into(), ".".into(), None);
    app.modes.screen_reader_mode = true;
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    let text = rendered_text(transcript_lines(&app, 80)).join(" ");
    assert!(text.contains("Tool Updated section"), "{text}");
    assert!(text.contains("heading=Parser"), "{text}");
    assert!(!text.contains("plan_patch_section"), "{text}");
    assert!(!text.contains("Avoid repeating"), "{text}");
}

#[test]
fn plan_tool_chat_preserves_group_priority_for_checks_and_edits() {
    for (name, args, phase) in [
        ("diagnostics", "{}", "Verify"),
        ("write", r#"{"path":"parser.rs"}"#, "Edit"),
    ] {
        let group = execution_group(
            1,
            std::time::Instant::now(),
            vec![
                label_activity(
                    "plan_tasks",
                    r#"{"operation":"inspect"}"#,
                    ToolStatus::Succeeded,
                ),
                label_activity(name, args, ToolStatus::Succeeded),
            ],
            None,
        );
        let (summary, _, _) = execution_group_summary(&group);
        assert!(summary.starts_with(phase), "{summary}");
    }
}

#[test]
fn plan_tool_chat_keeps_permission_matching_on_the_original_identifier() {
    let tool = label_activity("apply_patch", "{}", ToolStatus::Running);
    let command = "apply_patch: src/parser.rs [workspace-write]";
    assert!(tool_waits_for_permission(&tool, Some(command)));
    let group = execution_group(1, std::time::Instant::now(), vec![tool], None);
    let (summary, _, _) =
        super::super::tool_card::execution_group_render_summary(&group, Some(command), 0);
    assert_eq!(summary, "Awaiting permission for 1 tool · Apply patch");
}

#[test]
fn execution_group_summary_reports_summarize_phase() {
    let now = std::time::Instant::now();
    let group = execution_group(
        1,
        now,
        vec![ToolActivity {
            id: "call-1".to_string(),
            name: "todo_write".to_string(),
            arguments: r#"{"todos":[]}"#.to_string(),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("updated".to_string()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        }],
        Some(now),
    );

    let (summary, _, _) = execution_group_summary(&group);

    assert!(summary.contains("Summarize · 1 tool"), "{summary}");
}

#[test]
fn execution_group_summary_reports_edit_evidence_without_approval_time() {
    let started_at = std::time::Instant::now();
    let mut group = execution_group(
        1,
        started_at,
        vec![
            ToolActivity {
                id: "call-1".to_string(),
                name: "bash".to_string(),
                arguments: "{}".to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("ok".to_string()),
                diff: Some(Box::new(FileDiff {
                    path: "src/main.rs".to_string(),
                    status: DiffStatus::Modified,
                    hunks: vec![DiffHunk {
                        old_start: 1,
                        new_start: 1,
                        lines: vec![
                            DiffLine {
                                kind: DiffLineKind::Added,
                                content: "added".to_string(),
                                old_line: None,
                                new_line: Some(1),
                            },
                            DiffLine {
                                kind: DiffLineKind::Removed,
                                content: "removed".to_string(),
                                old_line: Some(1),
                                new_line: None,
                            },
                        ],
                    }],
                    truncated: false,
                    old_size: Some(1),
                    new_size: 2,
                    added_lines: 1,
                    removed_lines: 1,
                    additional_files: Box::default(),
                    net: None,
                })),
                started_at,
                finished_at: Some(started_at + std::time::Duration::from_millis(750)),
                timing: Default::default(),
            },
            ToolActivity {
                id: "call-2".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("ok".to_string()),
                diff: None,
                started_at,
                finished_at: Some(started_at + std::time::Duration::from_millis(750)),
                timing: Default::default(),
            },
        ],
        Some(started_at + std::time::Duration::from_millis(750)),
    );
    group.finished_at = Some(started_at + std::time::Duration::from_millis(750));
    let (summary, _, _) = execution_group_summary(&group);
    assert!(summary.contains("Edit"), "{summary}");
    assert!(summary.contains("edited src/main.rs"), "{summary}");
    assert!(summary.contains("+1 -1"), "{summary}");
    assert!(!summary.contains("750"), "{summary}");
}

#[test]
fn execution_group_renders_summary_and_nested_tool_rows() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![
                ToolActivity {
                    id: "call-success".to_string(),
                    name: "read".to_string(),
                    arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Succeeded,
                    result: Some("ok".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
                ToolActivity {
                    id: "call-failed".to_string(),
                    name: "bash".to_string(),
                    arguments: r#"{"command":"cargo test"}"#.to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Failed,
                    result: Some("tests failed\nnext line".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
            ],
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 120));
    let bash_row = rendered
        .iter()
        .position(|line| line.contains("✗ test") && line.contains("$ cargo test"))
        .expect("failed bash tool row should render with command");
    let read_row = rendered
        .iter()
        .position(|line| line.contains("✓ Read") && line.contains("src/main.rs"))
        .expect("read tool row should render with path");

    assert!(
        rendered.iter().any(|line| line.contains("1 ok / 1 failed"))
            && rendered
                .iter()
                .filter(|line| line.contains("$ cargo test"))
                .count()
                == 1,
        "expanded groups should not repeat commands above the rows: {rendered:?}"
    );
    assert!(
        read_row < bash_row,
        "nested rows should preserve start order: {rendered:?}"
    );
    assert!(
        !rendered
            .iter()
            .any(|line| line.contains("call-success") || line.contains("call-failed")),
        "nested rows should prefer useful args over raw call ids: {rendered:?}"
    );
}

#[test]
fn serenity_execution_group_keeps_authorization_out_of_the_transcript() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![
                ToolActivity {
                    id: "call-read-1".to_string(),
                    name: "read".to_string(),
                    arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
                    status: ToolStatus::Succeeded,
                    result: Some("ok".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
                ToolActivity {
                    id: "call-bash".to_string(),
                    name: "bash".to_string(),
                    arguments: r#"{"command":"bash check_task_ray.sh"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
                    status: ToolStatus::Failed,
                    result: Some(
                        "[authorization] allow · read-only · code-execution · fallback\n\nprocess exited with status 1"
                            .to_string(),
                    ),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
                ToolActivity {
                    id: "call-read-2".to_string(),
                    name: "read".to_string(),
                    arguments: r#"{"file_path":"Cargo.toml"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
                    status: ToolStatus::Succeeded,
                    result: Some("ok".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
            ],
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 180));
    let summary_row = rendered
        .iter()
        .find(|line| line.contains("Recover · 3 tools"))
        .expect("summary row should render");

    assert!(!summary_row.contains("process exited"), "{rendered:?}");
    // Authorization decisions are audit context; they live in the tool detail
    // modal's authorization section, not in the transcript.
    assert!(
        !rendered.iter().any(|line| line.contains("authorization")),
        "authorization details must not render inline: {rendered:?}"
    );
}

#[test]
fn failed_bash_row_omits_warning_suffix() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Failed,
        result: Some(bash_result_with_summary(
            "warning: unused import: Foo\ntest failed",
            "101",
            false,
            "8.4s",
            64,
            32,
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 220)).join("\n");
    assert!(!rendered.contains("exit 101"), "{rendered}");
    assert!(!rendered.contains("out 64B err 32B"), "{rendered}");
    assert!(
        !rendered.contains("warning: unused import"),
        "a failed command's row must not stack a warning on the failure: {rendered}"
    );
}

#[test]
fn failed_tool_row_hides_reason_and_authorization() {
    let now = std::time::Instant::now();
    let long_reason = "Error: this failure explanation is deliberately far longer than the \
                       inline budget so the row must compact it";
    let activity = ToolActivity {
        id: "call-edit".to_string(),
        name: "edit".to_string(),
        arguments: r#"{"path":"src/lib.rs"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Failed,
        result: Some(format!(
            "[authorization] allow · medium · workspace-write · fallback\n\n{long_reason}"
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 220)).join("\n");
    assert!(
        !rendered.contains("[authorization]") && !rendered.contains("workspace-write"),
        "the inline reason must skip authorization lines: {rendered}"
    );
    assert!(!rendered.contains("failure explanation"), "{rendered}");
}

#[test]
fn similar_reads_show_distinct_sources_without_changing_their_targets() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".into(), ".".into(), None);
    let paths = ["client", "server"]
        .map(|folder| format!("crates/{folder}/src/settings/authorization/permissions.rs"));
    let tools = paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let key = if i == 0 { "path" } else { "file_path" };
            let mut tool = ToolActivity::new(
                format!("call-{i}"),
                "read".into(),
                serde_json::json!({(key):path}).to_string(),
                now,
            );
            tool.status = ToolStatus::Succeeded;
            tool.finished_at = Some(now);
            tool
        })
        .collect();
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            tools,
            Some(now),
        )));
    app.selection.transcript_focus = Some(0);
    app.selection.group_tool = Some(InlineToolSelection {
        group_id: 1,
        selected_tool: 1,
    });
    let lines = transcript_lines(&app, 48);
    let rows = lines
        .iter()
        .filter(|l| l.to_string().contains("✓ Read"))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].to_string().contains("client/…/permissions.rs"));
    assert!(rows[1].to_string().contains("server/…/permissions.rs"));
    assert!(rows.iter().all(|l| l.width() <= 48));
    let wide = rendered_text(transcript_lines(&app, 120)).join("\n");
    assert!(paths.iter().all(|path| wide.contains(path)));
}

#[test]
fn large_successful_inspection_folds_until_selected() {
    let now = std::time::Instant::now();
    let tools = (0..8)
        .map(|index| ToolActivity {
            id: format!("call-{index}"),
            name: "read".to_string(),
            arguments: format!(r#"{{"file_path":"src/file_{index}.rs"}}"#),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("ok".to_string()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            tools,
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 180)).join("\n");

    assert!(
        rendered.contains("Inspect · 8 tools") && rendered.contains("read 8 files"),
        "group summary should carry high-level semantics: {rendered}"
    );
    assert!(
        !rendered.contains("+8 more tools"),
        "group should not hide nested rows behind a more-tools footer: {rendered}"
    );
    assert!(
        !rendered.contains("✓ Read") && rendered.contains("▸"),
        "routine calls should fold by default: {rendered}"
    );
}

#[test]
fn serenity_execution_group_collapses_nested_rows_by_default() {
    let now = std::time::Instant::now();
    let tools = (0..3)
        .map(|index| ToolActivity {
            id: format!("call-{index}"),
            name: "read".to_string(),
            arguments: format!(r#"{{"file_path":"src/file_{index}.rs"}}"#),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("ok".to_string()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            tools,
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 180)).join("\n");

    assert!(rendered.contains("Inspect · 3 tools"), "{rendered}");
    assert!(!rendered.contains("+3 more tools"), "{rendered}");
    assert!(
        !rendered.contains("✓ Read"),
        "collapsed serenity group should hide nested rows: {rendered}"
    );
}

#[test]
fn serenity_expanded_execution_group_shows_nested_rows() {
    let now = std::time::Instant::now();
    let tools = (0..3)
        .map(|index| ToolActivity {
            id: format!("call-{index}"),
            name: "read".to_string(),
            arguments: format!(r#"{{"file_path":"src/file_{index}.rs"}}"#),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("ok".to_string()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.stream.expanded_execution_groups.insert(1);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            tools,
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 180)).join("\n");

    assert!(
        !rendered.contains("+3 more tools"),
        "expanded serenity group should not report hidden rows: {rendered}"
    );
    assert!(
        rendered.matches("✓ Read").count() >= 3,
        "expanded serenity group should render nested rows: {rendered}"
    );
}

#[test]
fn serenity_reasoning_summary_renders_thought_label_without_content() {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.transcript.push(TranscriptItem::ReasoningSummary {
        text: "private chain".to_string(),
    });
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "visible answer".to_string(),
    });

    let rendered = rendered_text(transcript_lines(&app, 80)).join("\n");

    assert!(!rendered.contains("private chain"), "{rendered}");
    assert!(rendered.contains("Quick thought"), "{rendered}");
    assert!(rendered.contains("visible answer"), "{rendered}");
}

#[test]
fn serenity_thought_label_buckets_by_reasoning_volume() {
    // Boundary pairs around the bucket thresholds (250 / 900 / 1800 / 3200 chars).
    for (chars, label) in [
        (249, "Quick thought"),
        (250, "Chewed on it"),
        (899, "Chewed on it"),
        (900, "Went deep"),
        (1799, "Went deep"),
        (1800, "Ran the numbers"),
        (3199, "Ran the numbers"),
        (3200, "Took the scenic route"),
    ] {
        let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
        app.modes.serenity_mode = true;
        app.transcript.push(TranscriptItem::ReasoningSummary {
            text: "x".repeat(chars),
        });
        app.transcript.push(TranscriptItem::AssistantMessage {
            text: "answer".to_string(),
        });

        let rendered = rendered_text(transcript_lines(&app, 80)).join("\n");

        assert!(
            rendered.contains(label),
            "{chars} chars should render '{label}': {rendered}"
        );
    }
}

#[test]
fn serenity_only_trailing_reasoning_cell_animates_while_busy() {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.task_state = crate::tui::event::TaskState::Running;
    app.tick = 12;
    // Two calls in one turn: the earlier cell's thinking is finished even
    // though the task is still busy; only the trailing cell streams.
    app.transcript.push(TranscriptItem::ReasoningSummary {
        text: "earlier finished thought".to_string(),
    });
    app.transcript.push(TranscriptItem::ReasoningSummary {
        text: "still streaming".to_string(),
    });

    let rendered = rendered_text(transcript_lines(&app, 80)).join("\n");

    assert!(!rendered.contains("earlier finished thought"), "{rendered}");
    assert!(!rendered.contains("still streaming"), "{rendered}");
    assert!(rendered.contains("Quick thought"), "{rendered}");
    assert!(rendered.contains("Thinking"), "{rendered}");
}

#[test]
fn serenity_active_reasoning_summary_renders_thinking_animation() {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.task_state = crate::tui::event::TaskState::Running;
    app.tick = 12;
    app.transcript.push(TranscriptItem::ReasoningSummary {
        text: "private chain".to_string(),
    });

    let rendered = rendered_text(transcript_lines(&app, 80)).join("\n");

    assert!(!rendered.contains("private chain"), "{rendered}");
    assert!(rendered.contains("Thinking"), "{rendered}");
    assert!(!rendered.contains("Thinking done"), "{rendered}");
}

#[test]
fn active_thinking_indicator_is_separated_from_the_previous_card() {
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modes.serenity_mode = true;
    app.task_state = crate::tui::event::TaskState::Running;
    app.tick = 12;
    // A preceding card, then the streaming reasoning indicator.
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "done writing history".to_string(),
    });
    app.transcript.push(TranscriptItem::ReasoningSummary {
        text: "private chain".to_string(),
    });

    let lines = rendered_text(transcript_lines(&app, 80));
    let thinking = lines
        .iter()
        .position(|line| line.contains("Thinking"))
        .expect("thinking indicator should render");
    // The line directly above the indicator is a blank spacer, not the tail of
    // the previous card — the two items must not sit flush.
    assert!(thinking > 0, "indicator should not be the first line");
    assert!(
        lines[thinking - 1].trim().is_empty(),
        "expected a blank line before the thinking indicator, got {:?}",
        lines[thinking - 1]
    );
}

#[test]
fn selected_large_execution_group_expands_nested_rows() {
    let now = std::time::Instant::now();
    let tools = (0..8)
        .map(|index| ToolActivity {
            id: format!("call-{index}"),
            name: "read".to_string(),
            arguments: format!(r#"{{"file_path":"src/file_{index}.rs"}}"#),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some("ok".to_string()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            tools,
            Some(now),
        )));
    app.selection.transcript_focus = Some(0);
    app.selection.group_tool = Some(InlineToolSelection {
        group_id: 1,
        selected_tool: 0,
    });

    let rendered = rendered_text(transcript_lines(&app, 180)).join("\n");

    assert!(
        !rendered.contains("+8 more tools"),
        "expanded group should not report hidden rows: {rendered}"
    );
    assert!(
        rendered.matches("✓ Read").count() >= 8,
        "expanded group should render every nested row: {rendered}"
    );
}

#[test]
fn large_failed_execution_group_keeps_failed_row_visible() {
    let now = std::time::Instant::now();
    let tools = (0..8)
        .map(|index| ToolActivity {
            id: format!("call-{index}"),
            name: "read".to_string(),
            arguments: format!(r#"{{"file_path":"src/file_{index}.rs"}}"#),
            delegated_model: None,
            tool_result: None,
            status: if index == 5 {
                ToolStatus::Failed
            } else {
                ToolStatus::Succeeded
            },
            result: Some(if index == 5 { "missing file" } else { "ok" }.to_string()),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            tools,
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 180)).join("\n");

    assert!(
        rendered.contains("Recover · 8 tools")
            && rendered.contains("7 ok / 1 failed")
            && !rendered.contains("missing file"),
        "failed group summary should keep details out of the transcript: {rendered}"
    );
    assert!(
        rendered.contains("✗ Read") && rendered.contains("src/file_5.rs"),
        "failed nested row should stay visible: {rendered}"
    );
    assert!(
        rendered.matches("✓ Read").count() >= 7,
        "successful nested rows should stay visible alongside the failure: {rendered}"
    );
}

#[test]
fn execution_group_running_tool_renders_after_existing_rows() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![
                ToolActivity {
                    id: "call-read".to_string(),
                    name: "read".to_string(),
                    arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Succeeded,
                    result: Some("ok".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
                ToolActivity {
                    id: "call-bash".to_string(),
                    name: "bash".to_string(),
                    arguments: r#"{"command":"sleep 5"}"#.to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Running,
                    result: None,
                    diff: None,
                    started_at: now + std::time::Duration::from_millis(1),
                    finished_at: None,
                    timing: Default::default(),
                },
            ],
            None,
        )));

    let rendered = rendered_text(transcript_lines(&app, 120));
    let read_row = rendered
        .iter()
        .position(|line| line.contains("✓ Read") && line.contains("src/main.rs"))
        .expect("completed read row should render");
    let bash_row = rendered
        .iter()
        .position(|line| line.contains("Terminal") && line.contains("$ sleep 5"))
        .expect("running bash row should render");

    assert!(
        read_row < bash_row,
        "new running tool rows should append below existing rows: {rendered:?}"
    );
}

#[test]
fn running_bash_row_surfaces_live_output_preview() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![ToolActivity {
                id: "call-bash".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"gh auth login"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Running,
                result: Some("warning: browser auth unavailable\ncopy this code".to_string()),
                diff: None,
                started_at: now,
                finished_at: None,
                timing: Default::default(),
            }],
            None,
        )));

    let lines = transcript_lines(&app, 120);
    for line in lines.iter().filter(|line| line.width() > 0) {
        assert_eq!(line.width(), 120);
        assert!(line.to_string().starts_with("┃ "));
        assert_eq!(line.style.bg, Some(theme::palette().tool_block));
    }
    let rendered = rendered_text(lines);
    assert!(
        rendered.iter().any(|line| line.contains("copy this code")),
        "running bash row should surface live output: {rendered:?}"
    );
}

#[test]
fn running_bash_row_skips_live_truncation_footer() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![ToolActivity {
                id: "call-bash".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"long-running"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
                status: ToolStatus::Running,
                result: Some(
                    "first line\n\n[Live output truncated: 12000 chars shown, 14000 chars total so far]"
                        .to_string(),
                ),
                diff: None,
                started_at: now,
                finished_at: None,
                timing: Default::default(),
            }],
            None,
        )));

    let rendered = rendered_text(transcript_lines(&app, 120));
    assert!(
        rendered.iter().any(|line| line.contains("first line")),
        "running bash row should fall back to real output: {rendered:?}"
    );
    assert!(
        !rendered
            .iter()
            .any(|line| line.contains("Live output truncated")),
        "running bash row should not summarize the truncation footer: {rendered:?}"
    );
}

#[test]
fn command_execution_time_ignores_waits_and_footer_text_even_after_reload() {
    use crate::tui::test_utils::timed_command;
    for (millis, expected) in [
        (0, "0 ms"),
        (207, "207 ms"),
        (1_250, "1.3 s"),
        (60_000, "1m 0s"),
        (3_600_000, "1h 0m 0s"),
    ] {
        let mut tool = timed_command(5_000, Some(millis));
        tool.result = Some(bash_result_with_summary(
            "ok", "0", false, "9.9s", 2, 0, None,
        ));
        let saved = crate::protocol::ToolActivity::from(&tool);
        assert_eq!(saved.timing.legacy_duration_ms, Some(11_800));
        for activity in [tool, ToolActivity::from(saved)] {
            let text = rendered_text(transcript_lines_for_activity(&activity, 100)).join(" ");
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains("9.9") && !text.contains("11.8"), "{text}");
        }
    }
}

#[test]
fn command_execution_time_preserves_failures_but_never_invents_a_duration() {
    use crate::tui::test_utils::timed_command;
    let mut tool = timed_command(50, Some(207));
    tool.status = ToolStatus::Failed;
    let report = tool.tool_result.as_mut().unwrap();
    report.status = crate::protocol::ToolExecutionStatus::Failed;
    if let crate::protocol::ToolResultContent::Command { exit_code, .. } = &mut report.content {
        *exit_code = Some(1);
    }
    let row =
        |tool: &ToolActivity| rendered_text(transcript_lines_for_activity(tool, 100)).join(" ");
    let text = row(&tool);
    assert!(text.contains("exit 1") && text.contains("207 ms"), "{text}");

    if let crate::protocol::ToolResultContent::Command { timed_out, .. } =
        &mut tool.tool_result.as_mut().unwrap().content
    {
        *timed_out = true;
    }
    let text = row(&tool);
    assert!(
        text.contains("timed out") && text.contains("207 ms"),
        "{text}"
    );

    tool.tool_result.as_mut().unwrap().denied_request_id = Some(1);
    let text = row(&tool);
    assert!(
        text.contains("denied") && !text.contains("207") && !text.contains("11.8"),
        "{text}"
    );

    let mut legacy = timed_command(0, None);
    legacy.timing.finished_at_ms = Some(500);
    assert_eq!(legacy.timing.signed_duration_ms(), Some(-500));
    legacy.result = Some(bash_result_with_summary(
        "ok", "0", false, "9.9s", 2, 0, None,
    ));
    for tool in [legacy, timed_command(u64::MAX, Some(207))] {
        let text = row(&tool);
        assert!(
            !text.contains("9.9") && !text.contains("11.8") && !text.contains("207"),
            "{text}"
        );
    }
}

#[test]
fn command_execution_time_merges_overlaps_but_excludes_gaps_and_other_tools() {
    use crate::tui::test_utils::timed_command;
    let now = std::time::Instant::now();
    // [100, 420), [1000, 1300). Include a fully nested interval and shuffle.
    let mut group = execution_group(
        1,
        now,
        vec![
            timed_command(1_000, Some(300)),
            timed_command(120, Some(300)),
            timed_command(250, Some(50)),
            timed_command(100, Some(200)),
        ],
        Some(now),
    );
    let (summary, _, _) = execution_group_summary(&group);
    assert!(summary.contains("620 ms"), "{summary}");

    let mut edit = timed_command(999, None);
    edit.name = "edit".into();
    edit.tool_result = None;
    group.tools.push(edit);
    let (summary, _, _) = execution_group_summary(&group);
    assert!(summary.contains("commands 620 ms"), "{summary}");

    group.tools.push(timed_command(900, None));
    let (summary, _, _) = execution_group_summary(&group);
    assert!(
        !summary.contains("620") && !summary.contains("11.8"),
        "{summary}"
    );
}

#[test]
fn finished_successful_bash_row_shows_command_summary() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: crate::tui::test_utils::timed_command(0, Some(1200)).tool_result,
        status: ToolStatus::Succeeded,
        result: Some(bash_result_with_summary(
            "ok",
            "0",
            false,
            "1.2s",
            12 * 1024,
            0,
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(
        rendered.contains("✓ test"),
        "finished bash row should use a typed workflow label: {rendered}"
    );
    assert!(
        rendered.contains("1.2 s") && !rendered.contains("err 0B") && !rendered.contains("exit 0"),
        "finished bash row should use recorded execution time: {rendered}"
    );
}

#[test]
fn a_user_command_keeps_its_output_after_success() {
    let now = std::time::Instant::now();
    let output = (1..=25)
        .map(|n| format!("line-{n:02}"))
        .chain(["warning: odd".to_string()])
        .collect::<Vec<_>>()
        .join("\n");
    let card = |id: &str| {
        let activity = ToolActivity {
            id: id.to_string(),
            name: "bash".to_string(),
            arguments: r#"{"command":"ls"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some(bash_result_with_summary(
                &output, "0", false, "1.2s", 200, 0, None,
            )),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        };
        rendered_text(transcript_lines_for_activity(&activity, 100)).join("\n")
    };

    let typed = card(&format!("{}1", crate::agent::USER_COMMAND_ID_PREFIX));
    assert!(
        typed.contains("line-25") && typed.contains("line-07"),
        "{typed}"
    );
    assert!(!typed.contains("line-06"), "{typed}");
    assert!(typed.contains("earlier output hidden"), "{typed}");
    assert_eq!(typed.matches("warning: odd").count(), 1, "{typed}");
    assert!(!typed.contains("bytes"), "no summary footer: {typed}");
    assert!(!card("call_1").contains("line-25"));
}

#[test]
fn cargo_fmt_bash_row_shows_format_workflow() {
    let now = std::time::Instant::now();
    let command = "cargo fmt --all -- --check";
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: format!(r#"{{"command":"{command}"}}"#),
        delegated_model: None,
        tool_result: crate::tui::test_utils::timed_command(0, Some(420)).tool_result,
        status: ToolStatus::Succeeded,
        result: Some(bash_result_with_command_summary(
            command,
            "",
            "0",
            false,
            "420ms",
            (0, 0),
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 220)).join("\n");
    assert!(
        rendered.contains("✓ format") && rendered.contains("$ cargo fmt --all -- --check"),
        "format row should carry a typed workflow label and command: {rendered}"
    );
    assert!(
        rendered.contains("420 ms") && !rendered.contains("err 0B") && !rendered.contains("exit 0"),
        "format row should carry a compact status summary: {rendered}"
    );
}

#[test]
fn cargo_clippy_bash_row_shows_lint_failure() {
    let now = std::time::Instant::now();
    let command = "cargo clippy --all-targets --all-features -- -D warnings";
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: format!(r#"{{"command":"{command}"}}"#),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Failed,
        result: Some(bash_result_with_command_summary(
            command,
            "error: lint failed",
            "101",
            false,
            "8.4s",
            (4 * 1024, 2 * 1024),
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 260)).join("\n");
    assert!(
        rendered.contains("✗ lint"),
        "lint row should use a typed workflow label: {rendered}"
    );
    assert!(!rendered.contains("exit 101"), "{rendered}");
    assert!(
        rendered.contains("error: lint failed"),
        "failed commands keep the diagnostic visible: {rendered}"
    );
}

#[test]
fn failed_bash_row_shows_diagnostic_without_inventing_exit_code() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Failed,
        result: Some(bash_result_with_summary(
            "compiler failed loudly",
            "42",
            false,
            "230ms",
            0,
            86,
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(
        rendered.contains("✗ test"),
        "failed bash row should use a typed workflow label: {rendered}"
    );
    assert!(!rendered.contains("exit 42"), "{rendered}");
    assert!(
        rendered.contains("compiler failed loudly"),
        "failed bash row should preserve the error: {rendered}"
    );
}

#[test]
fn running_cargo_test_row_keeps_live_output_with_typed_label() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: Some("running 14 tests\nlatest test still running".to_string()),
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(
        rendered.contains("$ cargo test --locked"),
        "running cargo test should keep the command: {rendered}"
    );
    // The row must use the typed 'test' workflow label, not the generic tool
    // name. Anchoring on "test" alone is vacuous (the echoed command contains
    // it); the discriminator is that a typed row never shows "bash".
    assert!(
        !rendered.contains("bash"),
        "running cargo test should use the typed label, not generic 'bash': {rendered}"
    );
    assert!(
        rendered.contains("latest test still running"),
        "running cargo test should still surface live output: {rendered}"
    );
}

#[test]
fn generic_bash_command_keeps_bash_label() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"printf ok"}"#.to_string(),
        delegated_model: None,
        tool_result: crate::tui::test_utils::timed_command(0, Some(120)).tool_result,
        status: ToolStatus::Succeeded,
        result: Some(bash_result_with_command_summary(
            "printf ok",
            "ok",
            "0",
            false,
            "120ms",
            (2, 0),
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(
        rendered.contains("✓ Terminal") && rendered.contains("$ printf ok"),
        "generic shell commands should keep the bash label: {rendered}"
    );
    assert!(
        rendered.contains("120 ms") && !rendered.contains("err 0B") && !rendered.contains("exit 0"),
        "generic shell commands should show elapsed time without byte counts: {rendered}"
    );
}

#[test]
fn compound_raw_bash_command_overrides_compact_footer_workflow() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test && cargo fmt"}"#.to_string(),
        delegated_model: None,
        tool_result: crate::tui::test_utils::timed_command(0, Some(1200)).tool_result,
        status: ToolStatus::Succeeded,
        result: Some(bash_result_with_command_summary(
            "cargo test",
            "ok",
            "0",
            false,
            "1.2s",
            (12, 0),
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 220)).join("\n");
    assert!(
        rendered.contains("✓ Terminal") && rendered.contains("$ cargo test && cargo fmt"),
        "compound raw bash commands should keep the generic bash label: {rendered}"
    );
    assert!(
        rendered.contains("1.2 s") && !rendered.contains("err 0B") && !rendered.contains("exit 0"),
        "compound raw bash commands should show elapsed time without byte counts: {rendered}"
    );
    assert!(
        !rendered.contains("passed · 1.2"),
        "compacted footer command must not force workflow pass/fail wording: {rendered}"
    );
}

#[test]
fn timed_out_saved_bash_row_shows_distinct_summary() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Failed,
        result: Some(bash_result_with_summary(
            "",
            "none",
            true,
            "30.0s",
            4 * 1024,
            0,
            Some(".bonsai/tool-output/bash_1.txt"),
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(!rendered.contains("timeout"), "{rendered}");
    assert!(!rendered.contains("saved"), "{rendered}");
}

#[test]
fn git_tool_row_promotes_operation_argument() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-git".to_string(),
        name: "git".to_string(),
        arguments: r#"{"op":"status","path":"src/main.rs"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some("## master".to_string()),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(
        rendered.contains("✓ git") && rendered.contains("status"),
        "git rows should promote the op argument: {rendered}"
    );
}

#[test]
fn signal_bash_row_shows_signal_summary() {
    let now = std::time::Instant::now();
    let mut result = bash_result_with_summary("", "none", false, "120ms", 0, 0, None);
    result = result.replacen("timed_out: false\n", "signal: 9\ntimed_out: false\n", 1);
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Failed,
        result: Some(result),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(!rendered.contains("signal 9"), "{rendered}");
}

#[test]
fn warning_bash_row_keeps_warning_suffix_with_command_summary() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: crate::tui::test_utils::timed_command(0, Some(1200)).tool_result,
        status: ToolStatus::Succeeded,
        result: Some(bash_result_with_summary(
            "warning: unused import: Foo\nfinished",
            "0",
            false,
            "1.2s",
            64,
            0,
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 220)).join("\n");
    assert!(
        rendered.contains("1.2 s") && rendered.contains("warning: unused import: Foo"),
        "warning should remain visible beside the footer summary: {rendered}"
    );
}

#[test]
fn bash_row_ignores_command_summary_marker_in_last_output() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-bash".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"printf marker"}"#.to_string(),
        delegated_model: None,
        tool_result: crate::tui::test_utils::timed_command(0, Some(120)).tool_result,
        status: ToolStatus::Succeeded,
        result: Some(bash_result_with_command_summary(
            "printf marker",
            "tail line\n[Command summary]",
            "0",
            false,
            "120ms",
            (128, 0),
            None,
        )),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let rendered = rendered_text(transcript_lines_for_activity(&activity, 180)).join("\n");
    assert!(
        rendered.contains("120 ms") && !rendered.contains("err 0B") && !rendered.contains("exit 0"),
        "literal footer markers in command output should not hide the real summary: {rendered}"
    );
}

#[test]
fn successful_bash_row_surfaces_warning_output() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![ToolActivity {
                id: "call-bash".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo check"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("warning: unused import: Foo\nfinished".to_string()),
                diff: None,
                started_at: now,
                finished_at: Some(now),
                timing: Default::default(),
            }],
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 120));
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("warning: unused import: Foo")),
        "successful bash row should surface warning output: {rendered:?}"
    );
}

#[test]
fn successful_bash_row_ignores_warning_substrings() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![ToolActivity {
                id: "call-bash".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"echo"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("completed without warning: all good\nfinished".to_string()),
                diff: None,
                started_at: now,
                finished_at: Some(now),
                timing: Default::default(),
            }],
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 120));
    assert!(
        !rendered
            .iter()
            .any(|line| line.contains("completed without warning")),
        "successful bash row should not surface warning substrings: {rendered:?}"
    );
}

#[test]
fn inline_group_selection_highlights_only_selected_nested_tool_row() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![
                ToolActivity {
                    id: "call-1".to_string(),
                    name: "read".to_string(),
                    arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Succeeded,
                    result: Some("ok".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
                ToolActivity {
                    id: "call-2".to_string(),
                    name: "bash".to_string(),
                    arguments: r#"{"command":"cargo test"}"#.to_string(),
                    delegated_model: None,
                    tool_result: None,
                    status: ToolStatus::Succeeded,
                    result: Some("ok".to_string()),
                    diff: None,
                    started_at: now,
                    finished_at: Some(now),
                    timing: Default::default(),
                },
            ],
            Some(now),
        )));
    app.selection.transcript_focus = Some(0);
    app.selection.group_tool = Some(InlineToolSelection {
        group_id: 1,
        selected_tool: 0,
    });

    let lines = transcript_lines(&app, 120);
    let line_text = |line: &Line<'static>| -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    };
    let summary = lines
        .iter()
        .find(|line| line_text(line).contains("2 calls"))
        .expect("summary row should render");
    let selected = lines
        .iter()
        .find(|line| line_text(line).contains("✓ Read"))
        .expect("selected nested row should render");
    let unselected = lines
        .iter()
        .find(|line| line_text(line).contains("✓ test"))
        .expect("unselected nested row should render");

    assert!(
        !summary
            .spans
            .iter()
            .any(|span| span.style.bg == Some(theme::palette().selection_bg)),
        "summary should not take the inline tool selection background"
    );
    assert!(
        selected
            .spans
            .iter()
            .any(|span| span.style.bg == Some(theme::palette().selection_bg)),
        "selected nested row should use selection background"
    );
    assert!(
        !unselected
            .spans
            .iter()
            .any(|span| span.style.bg == Some(theme::palette().selection_bg)),
        "unselected nested rows should not use selection background"
    );
}

#[test]
fn running_bash_waiting_for_permission_uses_stable_pending_text() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modal = Some(crate::tui::event::ModalKind::Detail(
        crate::tui::event::DetailModal::PermissionPrompt {
            scope: crate::interaction::ApprovalScope::ExactCommand,
            request_id: 1,
            command: "sleep 5".to_string(),
            origin: None,
        },
    ));
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![ToolActivity {
                id: "call-1".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"sleep 5"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Running,
                result: None,
                diff: None,
                started_at: now,
                finished_at: None,
                timing: Default::default(),
            }],
            None,
        )));

    let rendered = rendered_text(transcript_lines(&app, 120)).join("\n");
    assert!(rendered.contains("? Terminal"), "got: {rendered}");
    assert!(rendered.contains("awaiting permission"), "got: {rendered}");
    assert!(
        !rendered.contains("⠋ Terminal"),
        "permission wait should not use animated running spinner: {rendered}"
    );
}

#[test]
fn running_websearch_marks_only_an_active_domain_prompt_as_pending() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-search".to_string(),
        name: "websearch".to_string(),
        arguments: r#"{"query":"official Rust docs"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: None,
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
    };
    assert!(!tool_waits_for_permission(&activity, None));
    assert!(tool_waits_for_permission(
        &activity,
        Some("https://api.search.brave.com/res/v1/web/search")
    ));

    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.modal = Some(crate::tui::event::ModalKind::Detail(
        crate::tui::event::DetailModal::WebDomainPrompt {
            request_id: 2,
            url: "https://api.search.brave.com/res/v1/web/search".to_string(),
            host: "api.search.brave.com".to_string(),
            redirected_from: None,
            origin: None,
        },
    ));
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![activity],
            None,
        )));

    let rendered = rendered_text(transcript_lines(&app, 120)).join("\n");
    assert!(rendered.contains("? Web search"), "got: {rendered}");
    assert!(rendered.contains("awaiting permission"), "got: {rendered}");
}

#[test]
fn denied_permission_renders_as_failed_tool_row() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            now,
            vec![ToolActivity {
                id: "call-1".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"sleep 5"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Failed,
                result: Some("Error: Permission denied by user for command: sleep 5".to_string()),
                diff: None,
                started_at: now,
                finished_at: Some(now),
                timing: Default::default(),
            }],
            Some(now),
        )));

    let rendered = rendered_text(transcript_lines(&app, 120)).join("\n");
    assert!(rendered.contains("✗ Terminal"), "got: {rendered}");
    assert!(rendered.contains("Permission denied"), "got: {rendered}");
    assert_eq!(rendered.matches("sleep 5").count(), 1);
    assert!(
        !rendered.contains("[permission]"),
        "permission decision should not render as a separate status line: {rendered}"
    );
}

#[test]
fn batch_card_identifies_the_tasks_once_without_guessing_worker_progress() {
    let now = std::time::Instant::now();
    for status in [
        ToolStatus::Running,
        ToolStatus::Succeeded,
        ToolStatus::Failed,
        ToolStatus::Interrupted,
    ] {
        let start = now - std::time::Duration::from_secs(8);
        let mut agent = ToolActivity::new(
            "batch".into(),
            "agent".into(),
            r#"{"tasks":[{"id":"parse","agent":"batch"},{"id":"report","agent":"batch"}]}"#.into(),
            start,
        );
        agent.status = status;
        agent.finished_at = (status != ToolStatus::Running).then_some(now);
        agent.delegated_model = Some("codex:openai/gpt-5.6".into());
        let end = agent.finished_at;
        let item = TranscriptItem::ExecutionGroup(execution_group(1, start, vec![agent], end));
        for (serenity_mode, execution_group_expanded) in
            [(false, false), (true, false), (true, true)]
        {
            let options = TranscriptRenderOptions {
                project_root: std::path::Path::new(""),
                restore_key: None,
                selected: ItemSelection::None,
                focused: false,
                active_group_tool_selection: None,
                serenity_mode,
                linear_output: false,
                execution_group_expanded,
                reasoning_active: false,
                reasoning_duration: None,
                permission_command: None,
                tick: 0,
            };
            let mut offsets = Vec::new();
            let text =
                rendered_text(render_transcript_item(&item, 80, options, &mut offsets)).join("\n");
            for unwanted in ["Inspect", "1 tool", "1 running", "2 running", "2 passed"] {
                assert!(!text.contains(unwanted), "{status:?}: {text}");
            }
            for once in ["agent:2 tasks", "gpt-5.6"] {
                assert_eq!(text.matches(once).count(), 1, "{status:?}: {text}");
            }
            if status != ToolStatus::Running {
                assert_eq!(text.matches("8.0s").count(), 1, "{status:?}: {text}");
            }
            if serenity_mode && !execution_group_expanded {
                assert!(!text.contains("parse, report"), "{text}");
                let label = match status {
                    ToolStatus::Running => "running",
                    ToolStatus::Failed => "failed",
                    ToolStatus::Interrupted => "interrupted",
                    ToolStatus::Succeeded => "agent:2 tasks",
                };
                assert!(text.contains(label), "{text}");
            } else {
                assert!(text.contains("parse, report"), "{text}");
            }
        }
    }
}

#[test]
fn a_batch_of_agents_shows_how_many_tasks_it_holds() {
    let name = |arguments: &str| {
        let activity = ToolActivity {
            id: "call-1".into(),
            name: "agent".into(),
            arguments: arguments.into(),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Running,
            result: None,
            diff: None,
            started_at: std::time::Instant::now(),
            finished_at: None,
            timing: Default::default(),
        };
        super::super::tool_card::tool_activity_display_name(&activity)
    };
    assert_eq!(
        name(r#"{"tasks":[{"id":"a","agent":"explore"},{"id":"b","agent":"review"}]}"#),
        "agent:2 tasks"
    );
    assert_eq!(
        name(r#"{"agent":"explore","prompt":"x","tasks":[]}"#),
        "agent:explore"
    );
    assert_eq!(name(r#"{"tasks":[{"id":"a"#), "agent");

    // The row names the tasks instead of printing their JSON.
    let subject = |arguments: &str| {
        super::super::tool_card::primary_arg_value(arguments).map(|(_, value)| value)
    };
    let batch = r#"{"agent":"","prompt":"","tasks":[{"id":"left","agent":"explore"},{"id":"right","agent":"review"}]}"#;
    assert_eq!(subject(batch).as_deref(), Some("left, right"));
    let plan = r#"{"tasks":[{"id":"1","text":"Write it"}]}"#;
    assert!(subject(plan).unwrap().contains("Write it"));
}

#[test]
fn agent_tool_activity_shows_subagent_type() {
    let now = std::time::Instant::now();
    let mut app = AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
    app.transcript
        .push(TranscriptItem::ToolActivity(ToolActivity {
            id: "tool-1".to_string(),
            name: "agent".to_string(),
            arguments: r#"{"agent":"explore","prompt":"Explore the agent module"}"#.to_string(),
            delegated_model: Some("openrouter:z-ai/glm-4.7".to_string()),
            tool_result: None,
            status: ToolStatus::Running,
            result: None,
            diff: None,
            started_at: now,
            finished_at: None,
            timing: Default::default(),
        }));

    let rendered = rendered_text(transcript_lines(&app, 80)).join("\n");
    assert!(
        rendered.contains("agent:explore"),
        "agent row should show the subagent type: {rendered}"
    );
    assert!(rendered.contains("glm-4.7"), "got: {rendered}");
    assert!(!rendered.contains("openrouter"), "got: {rendered}");
    assert!(!rendered.contains("z-ai/"), "got: {rendered}");
    assert!(
        rendered.contains("Explore the agent module"),
        "agent row should still show the prompt summary: {rendered}"
    );
}

#[test]
fn delegated_agent_model_renders_in_nested_collapsed_and_linear_rows() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "agent-1".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"self-review"}"#.to_string(),
        delegated_model: Some("codex:openai/gpt-5.6".to_string()),
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some("No findings".to_string()),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };
    let item = TranscriptItem::ExecutionGroup(execution_group(1, now, vec![activity], Some(now)));
    let options = |serenity_mode, linear_output| TranscriptRenderOptions {
        project_root: std::path::Path::new(""),
        restore_key: None,
        selected: ItemSelection::None,
        focused: false,
        active_group_tool_selection: None,
        serenity_mode,
        linear_output,
        execution_group_expanded: false,
        reasoning_active: false,
        reasoning_duration: None,
        permission_command: None,
        tick: 0,
    };

    for (serenity_mode, linear_output, label) in [
        (false, false, "nested"),
        (true, false, "collapsed"),
        (false, true, "linear"),
    ] {
        let text = rendered_text(render_transcript_item(
            &item,
            30,
            options(serenity_mode, linear_output),
            &mut Vec::new(),
        ))
        .join("\n");
        assert!(text.contains("agent:self-review"), "{label}: {text}");
        assert!(text.contains("gpt-5.6"), "{label}: {text}");
        assert!(!text.contains("codex"), "{label}: {text}");
        assert!(!text.contains("openai/"), "{label}: {text}");
    }
}

#[test]
fn live_console_reserves_elapsed_time_and_never_wraps_wide_text() {
    let now = std::time::Instant::now();
    let mut activity = ToolActivity {
        id: "stream".into(),
        name: "bash".into(),
        arguments: serde_json::json!({"command":format!("echo {}", "森".repeat(90))}).to_string(),
        status: ToolStatus::Running,
        delegated_model: None,
        tool_result: None,
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
        result: Some(format!(
            "[authorization] allow\nold\none\ntwo\nthree\nfour\nprogress 1%\rprogress 99% {}",
            "本".repeat(60)
        )),
    };
    for width in [32, 68, 140] {
        let rows = transcript_lines_for_activity(&activity, width);
        assert!(rows.iter().all(|l| l.width() <= width));
        let content = rendered_text(rows).join("\n");
        assert!(
            content.contains("live") && content.contains("progress 99%") && content.contains("one")
        );
        assert!(
            !content.contains("old")
                && !content.contains("authorization")
                && !content.contains("progress 1%")
        );
    }
    activity.status = ToolStatus::Succeeded;
    activity.finished_at = Some(now);
    let completed = rendered_text(transcript_lines_for_activity(&activity, 68)).join("\n");
    assert!(!completed.contains("progress"));
    assert_eq!(
        completed.lines().filter(|l| !l.trim().is_empty()).count(),
        1
    );
}

/// `transcript_lines` itself fails on a line that is too wide.
#[test]
fn every_card_fits_a_narrow_terminal() {
    let now = std::time::Instant::now();
    let mut tools = Vec::new();
    for (name, arguments) in [
        ("read", r#"{"path":"src/tui/widgets/main.rs"}"#),
        (
            "bash",
            r#"{"command":"cargo test --locked -- --nocapture"}"#,
        ),
        ("glob", r#"{"pattern":"**/*"}"#),
        ("grep", r#"{"pattern":"żółć|漢字"}"#),
        (
            "edit",
            r#"{"path":"src/main.rs","old_string":"a","new_string":"b"}"#,
        ),
        ("write", r#"{"path":"new.md","content":"hi"}"#),
        (
            "todowrite",
            r#"{"todos":[{"content":"step","status":"pending"}]}"#,
        ),
        (
            "question",
            r#"{"question":"Really?","options":["yes","no"]}"#,
        ),
        (
            "task",
            r#"{"agent":"explorer","prompt":"look around the project"}"#,
        ),
        ("webfetch", r#"{"url":"https://example.test/a/long/path"}"#),
        ("nonsense", "{broken"),
    ] {
        for status in [
            ToolStatus::Running,
            ToolStatus::Succeeded,
            ToolStatus::Failed,
        ] {
            tools.push(ToolActivity {
                id: format!("{name}-{status:?}"),
                name: name.into(),
                arguments: arguments.into(),
                status,
                delegated_model: Some("provider/a-long-model-name".into()),
                tool_result: None,
                diff: None,
                started_at: now,
                finished_at: (status != ToolStatus::Running)
                    .then(|| now + std::time::Duration::from_secs(4000)),
                timing: Default::default(),
                result: Some("error: 漢字漢字漢字漢字漢字 went wrong\nsecond line".into()),
            });
        }
    }
    let mut items: Vec<_> = tools
        .iter()
        .cloned()
        .map(TranscriptItem::ToolActivity)
        .collect();
    for chunk in tools.chunks(3) {
        items.push(TranscriptItem::ExecutionGroup(execution_group(
            items.len() as u64,
            now,
            chunk.to_vec(),
            Some(now + std::time::Duration::from_secs(4000)),
        )));
    }
    for text in [
        "| a | b |\n|---|---:|\n| żółć | 漢字漢字 |\n| x | yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy |",
        "| a | b | c | d | e | f | g |\n|-|-|-|-|-|-|-|\n| 1 | 2 | 3 | 4 | 5 | 6 | 7 |",
        "```rust\nfn main() {\n\tprintln!(\"🌳\");\n}\n```",
        "```a-very-long-language-name-here\nx\n```",
        "- one\n  - two\n    1. three\n      - four\n        - five\n          - six deep",
        "> quote\n> > deeper\n> > > deepest quote of all of them",
        "A\u{301}👩\u{200d}👩\u{200d}👧\u{200d}👦👩\u{200d}👩\u{200d}👧\u{200d}👦👩\u{200d}👩\u{200d}👧\u{200d}👦 \t\ttabs",
    ] {
        items.push(TranscriptItem::AssistantMessage { text: text.into() });
        items.push(TranscriptItem::UserMessage { text: text.into() });
    }
    items.extend([
        TranscriptItem::Error {
            error: crate::tui::event::UiError::new(
                crate::tui::event::UiError::INVALID_REQUEST,
                "status 400: 漢字漢字漢字漢字漢字",
            ),
        },
        TranscriptItem::QueuedUserMessage {
            id: 1,
            text: "and then this one as well".into(),
            delivery: crate::tui::app::FollowUpDelivery::Queue,
        },
        TranscriptItem::PeerMessage {
            source_message_id: None,
            session_id: 123_456_789,
            outgoing: true,
            text: "hello over there".into(),
        },
        TranscriptItem::ReasoningSummary {
            text: "thinking about a rather long thing ".repeat(9),
        },
        TranscriptItem::TodoUpdate {
            text: "- [ ] one\n- [x] two".into(),
        },
        TranscriptItem::WorkLog {
            text: "Need edit.".into(),
        },
    ]);
    for (serenity, screen_reader) in [(false, false), (true, false), (false, true)] {
        for item in &items {
            let mut app =
                AppState::new("opencode", "test-model".to_string(), ".".to_string(), None);
            app.modes.serenity_mode = serenity;
            app.modes.screen_reader_mode = screen_reader;
            if let TranscriptItem::ExecutionGroup(group) = item {
                app.stream.expanded_execution_groups.insert(group.id);
            }
            app.transcript.push(item.clone());
            for width in 20..=40 {
                transcript_lines(&app, width);
            }
        }
    }
}

#[test]
fn a_file_prompt_marks_only_the_edit_it_names() {
    let edit = |path: &str| ToolActivity {
        id: path.to_string(),
        name: "edit".to_string(),
        arguments: format!(r#"{{"path":"{path}"}}"#),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: None,
        diff: None,
        started_at: std::time::Instant::now(),
        finished_at: None,
        timing: Default::default(),
    };
    let prompt = Some("edit: src/a.rs [workspace-write]\n\n[Diff preview] +1 -0\n+src/b.rs");
    assert!(tool_waits_for_permission(&edit("src/a.rs"), prompt));
    assert!(!tool_waits_for_permission(&edit("src/b.rs"), prompt));
    assert!(!tool_waits_for_permission(
        &edit("src/a.rs"),
        Some("cargo test")
    ));
}

#[test]
fn registered_chat_tool_labels_are_readable() {
    use super::super::tool_card::tool_activity_display_name;

    let now = std::time::Instant::now();
    for (name, label) in [
        ("grep", "Search"),
        ("edit", "Edit"),
        ("discover_tools", "Find tools"),
        ("read_files", "Read files"),
        ("skill", "Skill"),
        ("webfetch", "Web page"),
        ("websearch", "Web search"),
        ("mcp__fixture__grep", "mcp__fixture__grep"),
    ] {
        let tool = ToolActivity::new(name.into(), name.into(), "{}".into(), now);
        assert_eq!(tool_activity_display_name(&tool), label);
    }
}
