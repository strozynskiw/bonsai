use super::*;
use crate::diff::build_file_diff;
use crate::protocol::{ToolExecutionStatus, ToolResult};
use crate::tui::app::{ToolStatus, TranscriptItem};

fn edit(id: &str, path: &str) -> ToolActivity {
    let mut tool = ToolActivity::new(
        id.into(),
        "edit".into(),
        r#"{"change_note":"Keep tabs."}"#.into(),
        std::time::Instant::now(),
    );
    tool.status = ToolStatus::Succeeded;
    tool.diff = Some(Box::new(build_file_diff(
        path.into(),
        Some("old\n"),
        "new\n",
    )));
    tool
}

fn session() -> AppState {
    let mut app = AppState::new(
        "codex",
        "model".into(),
        "grove".into(),
        Some("fix/parser-tabs".into()),
    );
    app.transcript.push(TranscriptItem::UserMessage {
        text: "Trim tabs.".into(),
    });
    app.transcript.push(TranscriptItem::ToolActivity(edit(
        "edit-1",
        "src/parser.rs",
    )));
    app
}

fn inspection(app: &AppState) -> &Inspection {
    let Some(ModalKind::Detail(DetailModal::Inspect(state))) = &app.modal else {
        panic!("expected a local view")
    };
    state
}

#[test]
fn work_counts_accepted_operations_only_and_lists_each_file_once() {
    let mut app = session();
    let mut denied = edit("preview", "denied.rs");
    let mut result = ToolResult::legacy("denied".into(), ToolExecutionStatus::Succeeded);
    result.denied_request_id = Some(1);
    denied.tool_result = Some(Box::new(result));
    assert!(change_note(&denied).is_none());
    app.transcript.push(TranscriptItem::ToolActivity(denied));
    let mut failed = edit("failed", "failed.rs");
    failed.status = ToolStatus::Failed;
    app.transcript.push(TranscriptItem::ToolActivity(failed));
    let mut last = edit("edit-2", "src/parser.rs");
    last.diff = Some(Box::new(
        build_file_diff("src/parser.rs".into(), Some("new\n"), "newer\n")
            .with_additional_files(vec![build_file_diff("test.rs".into(), None, "test\n")]),
    ));
    app.transcript
        .push(TranscriptItem::ToolActivity(last.clone()));
    app.transcript.push(TranscriptItem::ToolActivity(last));
    let mut state = Inspection::new(&app, Start::Changes, None);
    assert_eq!(state.data.files.len(), 2);
    assert_eq!(state.data.files["src/parser.rs"].len(), 3);
    assert_eq!(state.data.work.len(), 3);
    assert_eq!(state.current().unwrap().title, "src/parser.rs");
    state.update(Action::Files);
    assert_eq!(state.len(), 4);
    state.update(Action::Filter(filter::Edit::Insert('T')));
    assert_eq!(state.len(), 1);
    state.update(Action::Enter);
    assert_eq!(state.current().unwrap().title, "test.rs");
    assert!(state.parents.is_empty());
}

#[test]
fn changes_include_what_a_command_did_even_when_it_failed() {
    let mut app = session();
    let mut command = edit("bash-1", "src/parser.rs");
    command.diff = Some(Box::new(build_file_diff(
        "src/parser.rs".into(),
        Some("new\n"),
        "newer\n",
    )));
    command.name = "bash".into();
    command.arguments = r#"{"command":"./rename.sh"}"#.into();
    command.status = ToolStatus::Failed;
    let mut result = ToolResult::legacy("exit 1".into(), ToolExecutionStatus::Failed);
    result.changes = command.diff.take();
    command.tool_result = Some(Box::new(result));
    app.transcript.push(TranscriptItem::ToolActivity(command));

    let catalog = Catalog::from_session(&app, None, false);
    assert_eq!(catalog.totals[&catalog.work[0]], "2 edits · +1 -1");
    let mut state = Inspection::new(&app, Start::Changes, None);
    assert_eq!(state.data.files["src/parser.rs"].len(), 3);
    assert_eq!(
        state.current().unwrap().summary,
        "Overall · 2 edits · +1 -1"
    );
    state.update(Action::ToggleEdits);
    assert_eq!(
        state.current().unwrap().summary,
        "Edit 2 of 2 · modified by a command +1 -1"
    );
}

#[test]
fn work_lists_net_changes_and_keeps_each_original_receipt() {
    let mut app = session();
    for (id, path, old, new) in [
        ("undo", "src/parser.rs", Some("new\n"), "old\n"),
        ("add", "new.txt", None, "one\ntwo\n"),
        ("first", "new.txt", Some("one\ntwo\n"), "first\ntwo\n"),
        ("second", "new.txt", Some("first\ntwo\n"), "first\nsecond\n"),
    ] {
        let mut tool = edit(id, path);
        tool.diff = Some(Box::new(build_file_diff(path.into(), old, new)));
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    let catalog = Catalog::from_session(&app, None, false);
    let parser = &catalog.files["src/parser.rs"];
    let new = &catalog.files["new.txt"];
    assert_eq!(catalog.totals[&parser[2]], "2 edits · +0 -0");
    assert_eq!(catalog.totals[&new[3]], "3 edits · +2 -0");
    assert_eq!(catalog.docs[parser[2]].rows[0].text, "No net line changes.");
    assert!(
        catalog.docs[new[2]]
            .summary
            .contains("Edit 3 of 3 · modified +1 -1")
    );
}

#[test]
fn change_keys_walk_through_every_edit_of_a_file() {
    let mut app = session();
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("other", "src/lexer.rs")));
    app.transcript.push(TranscriptItem::ToolActivity(edit(
        "edit-2",
        "src/parser.rs",
    )));
    let mut state = Inspection::new(&app, Start::File(1), None);
    state.update(Action::ToggleEdits);
    let shown = |state: &Inspection| state.current().unwrap().summary.clone();
    assert_eq!(shown(&state), "Edit 2 of 2 · modified +1 -1");

    // From inside a change, `[` first returns to its start.
    state.update(Action::Move(isize::MAX));
    state.update(Action::Hunk(-1));
    assert_eq!(shown(&state), "Edit 2 of 2 · modified +1 -1");
    state.update(Action::Hunk(-1));
    assert_eq!(shown(&state), "Edit 1 of 2 · modified +1 -1");
    state.update(Action::Hunk(-1));
    assert_eq!(shown(&state), "Edit 1 of 2 · modified +1 -1", "no wrap");
    state.update(Action::Hunk(1));
    state.update(Action::Hunk(1));
    assert_eq!(shown(&state), "Edit 2 of 2 · modified +1 -1");
    assert_eq!(state.current().unwrap().title, "src/parser.rs");
    assert!(state.parents.is_empty());
}

fn delegation(id: &str, body: &str) -> TranscriptItem {
    let mut tool = ToolActivity::new(
        id.into(),
        "agent".into(),
        r#"{"prompt":"private arguments"}"#.into(),
        std::time::Instant::now(),
    );
    tool.status = ToolStatus::Succeeded;
    tool.result = Some(body.into());
    TranscriptItem::ToolActivity(tool)
}

#[test]
fn work_lists_each_subagent_once_and_opens_its_frozen_result_first() {
    use crate::subagent::{SubagentRegistry, SubagentStatus};
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let registry = SubagentRegistry::new();
    for agent in ["review", "research"] {
        let id = registry.register(agent, "private question", true);
        registry.attach_tool_call(&id, "batch").unwrap();
        registry.append_activity(&id, "private step");
        if agent == "review" {
            registry.finish(
                &id,
                SubagentStatus::Succeeded,
                Some("private answer".into()),
            );
        }
    }
    app.delegation.subtasks = registry.list();
    app.transcript.push(delegation("batch", "private launch"));
    app.reduce(Action::Open(Start::Work).into());
    assert_eq!(inspection(&app).len(), 2);
    for width in [49, 140] {
        let list = screen(&app, width, 25);
        assert!(
            list.contains("sub-1") && list.contains("succeeded"),
            "{list}"
        );
        assert!(list.contains("sub-2") && list.contains("running"), "{list}");
        assert!(!list.contains("private"), "{list}");
    }
    app.reduce(Action::Enter.into());
    let detail = screen(&app, 120, 32);
    let at = |s: &str| detail.find(s).unwrap_or_else(|| panic!("{s}: {detail}"));
    assert!(at("private answer") < at("private question"));
    assert!(at("private question") < at("private step"));
    app.reduce(Action::Back.into());
    app.reduce(Action::Move(1).into());
    registry.finish("sub-2", SubagentStatus::Failed, Some("retry later".into()));
    app.delegation.subtasks = registry.list();
    assert_eq!(inspection(&app).current().unwrap().summary, "running");
    app.reduce(Action::Refresh.into());
    assert_eq!(inspection(&app).current().unwrap().summary, "failed");
    app.reduce(Action::Enter.into());
    assert!(screen(&app, 80, 18).contains("retry later"));
}

#[test]
fn work_keeps_recorded_agent_results_when_the_registry_is_gone() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    app.transcript.push(delegation("reused", "First answer"));
    app.transcript.push(TranscriptItem::UserMessage {
        text: "Next".into(),
    });
    let report = format!(
        "ID: sub-1\nAgent: review\nStatus: succeeded\n\nPrompt:\nprivate prompt\n\nActivity:\nprivate trace\n\nResult:\nSecond answer\n{}",
        "界".repeat(50_000)
    );
    app.transcript.push(delegation("reused", &report));
    app.reduce(Action::Open(Start::Work).into());
    assert_eq!(inspection(&app).len(), 2);
    let list = screen(&app, 140, 25);
    assert!(
        !list.contains("private") && !list.contains("answer"),
        "{list}"
    );
    app.reduce(Action::Enter.into());
    let doc = inspection(&app).current().unwrap();
    let body = doc
        .rows
        .iter()
        .map(|row| row.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(body.contains("Second answer") && body.contains("truncated"));
    assert!(body.len() < 65_536);
    assert!(!body.contains("private arguments"));
    assert!(body.find("Second answer").unwrap() < body.find("private prompt").unwrap());
    app.reduce(Action::Back.into());
    app.reduce(Action::Move(1).into());
    app.reduce(Action::Enter.into());
    assert!(screen(&app, 80, 16).contains("First answer"));
}

#[test]
fn work_pairs_a_background_command_with_its_exit_and_retained_tail() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let mut launch = ToolActivity::new(
        "shell-call".into(),
        "bash".into(),
        r#"{"command":"npm test --private","run_in_background":true}"#.into(),
        std::time::Instant::now(),
    );
    launch.status = ToolStatus::Failed;
    launch.result = Some("Test failed".into());
    app.transcript.push(TranscriptItem::ToolActivity(launch));
    app.background_tasks
        .push(crate::background::BackgroundTaskSnapshot {
            id: "bg-1".into(),
            incarnation: "test".into(),
            command: "npm test --private".into(),
            cwd: "/tmp".into(),
            status: crate::background::BackgroundTaskStatus::Failed,
            started_at: std::time::SystemTime::UNIX_EPOCH,
            finished_at: Some(std::time::SystemTime::UNIX_EPOCH),
            exit_code: Some(9),
            timeout_secs: 60,
            timed_out: false,
            tail: "Test failed".into(),
            tail_truncated: false,
            total_output_chars: 11,
            version: 1,
            tool_call_id: Some("shell-call".into()),
        });
    app.reduce(Action::Open(Start::Work).into());
    assert_eq!(inspection(&app).len(), 1);
    let list = screen(&app, 140, 20);
    assert!(
        !list.contains("private") && !list.contains("Test failed"),
        "{list}"
    );
    assert!(
        list.contains("bg-1") && list.contains("failed · exit 9"),
        "{list}"
    );
    app.reduce(Action::Enter.into());
    assert!(screen(&app, 80, 20).contains("Test failed"));
}

#[test]
fn empty_work_explains_related_views_without_showing_unrelated_runs() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let registry = crate::subagent::SubagentRegistry::new();
    let id = registry.register("unrelated", "another session", true);
    registry.attach_tool_call(&id, "other-call").unwrap();
    app.delegation.subtasks = registry.list();
    app.reduce(Action::Open(Start::Work).into());
    let text = screen(&app, 120, 25);
    for command in ["/agents", "/subagents", "/peers", "/tasks"] {
        assert!(text.contains(command), "{text}");
    }
    assert!(!text.contains("unrelated"), "{text}");
}

#[test]
fn failures_stay_in_work_without_creating_a_sidebar() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    for (id, command, status) in [
        ("other", "correct", ToolStatus::Interrupted),
        ("reused", "obsolete", ToolStatus::Interrupted),
        ("reused", "latest", ToolStatus::Succeeded),
    ] {
        let mut tool = ToolActivity::new(
            id.into(),
            "bash".into(),
            format!(r#"{{"command":"{command}"}}"#),
            std::time::Instant::now(),
        );
        tool.status = status;
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    assert!(!crate::tui::widgets::sidebar::has_content(&app));
    let state = Inspection::new(&app, Start::Section(Section::Results), None);
    assert_eq!(state.current().unwrap().title, "$ obsolete");
    assert!(
        state
            .data
            .work
            .iter()
            .any(|&i| state.data.docs[i].title == "$ correct")
    );
}

#[test]
fn find_reaches_retained_command_output_beyond_the_short_preview() {
    let mut app = session();
    let mut tool = ToolActivity::new(
        "build".into(),
        "bash".into(),
        r#"{"command":"make"}"#.into(),
        std::time::Instant::now(),
    );
    let mut report = ToolResult::legacy("start…".into(), ToolExecutionStatus::Succeeded);
    report.content = crate::protocol::ToolResultContent::Command {
        rendered: "start\n\u{1b}[32mfinished stage three\u{1b}[0m".into(),
        stdout: "start\nfinished stage three".into(),
        stderr: String::new(),
        exit_code: Some(0),
        timed_out: false,
        truncation: None,
    };
    tool.result = Some(format!("[authorization] allow\n\n{}", report.preview));
    tool.status = ToolStatus::Succeeded;
    tool.tool_result = Some(Box::new(report));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "stage three");
    let state = inspection(&app);
    let hit = state.target(0).expect("recorded command result");
    assert_eq!(
        state.data.docs[hit.doc].rows[hit.line].text,
        "finished stage three"
    );
}

#[test]
fn permission_preempts_search_and_resumes_at_the_original_line() {
    let mut app = session();
    let mut bash = ToolActivity::new(
        "check".into(),
        "bash".into(),
        r#"{"command":"cargo test"}"#.into(),
        std::time::Instant::now(),
    );
    bash.status = ToolStatus::Failed;
    bash.result = Some("test\nÉchec · parser.rs\nend".into());
    app.transcript.push(TranscriptItem::ToolActivity(bash));
    app.composer.insert_text("Do not send");
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "échec");
    app.reduce(Action::Enter.into());
    assert_eq!(inspection(&app).page.cursor, 1);
    app.open_modal(
        ModalKind::Detail(DetailModal::PermissionPrompt {
            scope: crate::interaction::ApprovalScope::ExactCommand,
            request_id: 1,
            command: "cargo test".into(),
            origin: None,
        }),
        ModalReturn::Caller,
    );
    app.reduce(Action::Open(Start::Work).into());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(DetailModal::PermissionPrompt { .. }))
    ));
    app.dismiss_modal();
    assert_eq!(inspection(&app).page.cursor, 1);
    app.reduce(Action::Back.into());
    assert_eq!(inspection(&app).page.filter.text, "échec");
    app.reduce(Action::Back.into());
    assert!(app.modal.is_none());
    assert_eq!(app.input(), "Do not send");
}

#[test]
fn question_is_a_preview_until_explicit_insertion_into_an_empty_visible_draft() {
    let mut app = session();
    for action in [Action::Open(Start::Changes), Action::Why, Action::Ask] {
        app.reduce(action.into());
    }
    assert!(app.input().is_empty());
    assert!(inspection(&app).page.question.contains("+ new"));
    app.scroll.composer_hidden = true;
    app.reduce(Action::InsertDraft.into());
    assert!(app.input().is_empty());
    app.scroll.composer_hidden = false;
    app.reduce(Action::InsertDraft.into());
    assert!(app.modal.is_none());
    assert!(
        app.input()
            .contains("Explain this recorded change in src/parser.rs")
    );
    assert_eq!(app.transcript.as_slice().len(), 2);
}

#[test]
fn a_new_turn_invalidates_the_draft_action_without_retargeting_review() {
    let mut app = session();
    for action in [Action::Open(Start::Changes), Action::Why, Action::Ask] {
        app.reduce(action.into());
    }
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("other", "other.rs")));
    app.reduce(Action::InsertDraft.into());
    assert_eq!(inspection(&app).current().unwrap().title, "src/parser.rs");
    assert!(app.input().is_empty());
}

#[test]
fn missing_note_is_never_inferred_and_overlong_annotations_are_ignored() {
    let mut tool = edit("one", "file");
    tool.arguments = r#"{"old_string":"change_note"}"#.into();
    assert!(change_note(&tool).is_none());
    tool.arguments = serde_json::json!({"change_note":"a".repeat(601)}).to_string();
    assert!(change_note(&tool).is_none());
    tool.arguments = r#"{"change_note":"Keep\ntabs."}"#.into();
    assert_eq!(change_note(&tool).as_deref(), Some("Keep tabs."));
}

#[test]
fn panning_across_tabs_or_wide_characters_stays_inside_the_cell_budget() {
    assert_eq!(render::excerpt("\t界a", 2, 5), "  界a");
    assert_eq!(render::excerpt("\t界a", 5, 2), " a");
    assert_eq!(render::excerpt("e\u{301}界a", 0, 2), "e\u{301}…");
}

#[test]
fn split_aligns_a_replacement_and_each_panel_targets_its_own_line() {
    let app = session();
    let mut state = Inspection::new(&app, Start::Changes, None);
    state.update(Action::Split);
    let wide = Rect::new(0, 0, 104, 26);
    // Top bar, frame, metadata, gap, hunk header, then the replacement pair.
    assert_eq!(render::hit(&state, wide, &app, 12, 5), Some((1, false)));
    assert_eq!(render::hit(&state, wide, &app, 72, 5), Some((2, true)));
    state.update(Action::Select {
        line: 2,
        after: true,
    });
    let narrow = Rect::new(0, 0, 64, 16);
    assert_eq!(render::hit(&state, narrow, &app, 12, 6), Some((2, false)));
    assert_eq!(state.current().unwrap().rows[state.page.cursor].text, "new");
}

#[test]
fn split_motion_follows_visible_rows_and_preserves_the_pane_across_gaps() {
    let mut app = session();
    let mut tool = edit("multi", "multi.rs");
    tool.diff = Some(Box::new(build_file_diff(
        "multi.rs".into(),
        Some("old1\nold2\nextra\nsame\nold3\n"),
        "new1\nnew2\nsame\nnew3\n",
    )));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Char('v'));
    let text = screen(&app, 180, 55);
    assert!(
        text.contains("Tab side") && text.contains("Row 1/6"),
        "{text}"
    );
    let selected = |app: &AppState| {
        let state = inspection(app);
        state.current().unwrap().rows[state.page.cursor]
            .text
            .clone()
    };
    for (code, expected) in [
        (KeyCode::Down, "old1"),
        (KeyCode::Down, "old2"),
        (KeyCode::Tab, "new2"),
        (KeyCode::Down, "extra"),
        (KeyCode::Down, "same"),
        (KeyCode::Down, "new3"),
        (KeyCode::BackTab, "old3"),
    ] {
        key(&mut app, code);
        assert_eq!(selected(&app), expected);
    }
    // A three-row page overlaps the preceding page by exactly one row.
    screen(&app, 104, 10);
    key(&mut app, KeyCode::PageUp);
    assert_eq!(selected(&app), "extra");
    key(&mut app, KeyCode::PageUp);
    assert_eq!(selected(&app), "old1");
    key(&mut app, KeyCode::PageDown);
    assert_eq!(selected(&app), "extra");

    for (width, reader) in [(103, false), (180, true)] {
        app.modes.screen_reader_mode = reader;
        let text = screen(&app, width, 24);
        assert!(!text.contains("Tab side"), "{text}");
        key(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "new1");
        key(&mut app, KeyCode::Up);
        assert_eq!(selected(&app), "extra");
    }
    app.modes.screen_reader_mode = false;
    screen(&app, 180, 55);
    key(&mut app, KeyCode::Down);
    assert_eq!(selected(&app), "same");
}

#[test]
fn paste_filters_one_line_without_opening_a_result_or_mutating_the_draft() {
    let app = session();
    let mut state = Inspection::new(&app, Start::Find, None);
    state.paste("trim\n/exit");
    assert_eq!(state.page.filter.text, "trim");
    assert_eq!(state.len(), 1);
    state.update(Action::Enter);
    state.paste("new");
    assert!(state.page.filter.text.is_empty());
    assert_eq!(state.current().unwrap().title, "You");
    assert!(app.input().is_empty());
}

#[test]
fn find_reveals_the_source_column_after_case_expansion_tabs_and_wide_glyphs() {
    assert_eq!(
        match_cells("İ\t界Error", "error"),
        Some(MatchCells { start: 6, end: 11 })
    );
    let mut app = session();
    app.transcript.push(TranscriptItem::UserMessage {
        text: format!("{}FAILED parser_tab", "界".repeat(75)),
    });
    let mut state = Inspection::new(&app, Start::Find, None);
    state.paste("parser_tab");
    state.update(Action::Enter);
    let doc = state.current().unwrap();
    let text = render::excerpt(
        &doc.rows[0].text,
        render::reader_column(&state, 33, state.page.cursor),
        24,
    );
    assert!(text.contains("parser_tab"), "{text}");
    assert!(doc.rows[0].text.starts_with("界界"));
}

#[test]
fn returning_to_a_file_restores_the_original_line_and_column() {
    let mut app = session();
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("second", "test.rs")));
    for action in [
        Action::Open(Start::File(0)),
        Action::Move(2),
        Action::Pan(1),
        Action::Files,
        Action::Move(1),
        Action::Enter,
    ] {
        app.reduce(action.into());
    }
    assert_eq!(inspection(&app).current().unwrap().title, "test.rs");
    assert_eq!(inspection(&app).page.cursor, 0);
    for action in [Action::Files, Action::Move(-1), Action::Enter] {
        app.reduce(action.into());
    }
    assert_eq!(inspection(&app).current().unwrap().title, "src/parser.rs");
    assert_eq!(inspection(&app).page.cursor, 2);
    assert_eq!(inspection(&app).page.column, 1);
    app.reduce(Action::Back.into());
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "Later".into(),
    });
    app.reduce(Action::Open(Start::Changes).into());
    assert_eq!(inspection(&app).current().unwrap().title, "src/parser.rs");
    assert_eq!(inspection(&app).page.cursor, 2);
    app.reduce(Action::Back.into());
    app.invalidate_pending_commands();
    app.reduce(Action::Open(Start::Changes).into());
    assert_eq!(inspection(&app).current().unwrap().title, "src/parser.rs");
    assert_eq!(inspection(&app).page.cursor, 0);
}

#[test]
fn repeated_call_ids_in_different_turns_are_distinct_operations() {
    let mut app = session();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "Follow up".into(),
    });
    app.transcript.push(TranscriptItem::ToolActivity(edit(
        "edit-1",
        "src/parser.rs",
    )));
    let data = Catalog::from_session(&app, None, false);
    assert_eq!(data.files["src/parser.rs"].len(), 3);
    assert!(data.docs[data.work[0]].rows[0].text.contains("unavailable"));
    assert_eq!(data.work.len(), 1);
    assert_eq!(data.totals[&data.work[0]], "2 edits · net unavailable");
}

#[test]
fn work_only_cycles_populated_sections_without_consuming_the_queue() {
    use crate::tui::app::{FollowUpDelivery, QueuedInput};
    let mut app = session();
    app.queue.queued_inputs.push(QueuedInput {
        id: 5,
        text: "Add a regression test".into(),
        content: Default::default(),
        mode: crate::agent::AgentMode::Coding,
        delivery: FollowUpDelivery::Queue,
    });
    app.reduce(Action::Open(Start::Work).into());
    assert_eq!(inspection(&app).current().unwrap().kind, Kind::Patch);
    app.reduce(Action::NextSection(false).into());
    assert_eq!(inspection(&app).current().unwrap().kind, Kind::Queue);
    app.reduce(Action::Enter.into());
    assert_eq!(
        inspection(&app).current().unwrap().rows[0].text,
        "Add a regression test"
    );
    app.reduce(Action::Back.into());
    app.reduce(Action::NextSection(true).into());
    assert_eq!(inspection(&app).current().unwrap().kind, Kind::Patch);
    assert_eq!(app.queue.queued_inputs.len(), 1);
}

#[test]
fn command_execution_time_in_work_history_omits_legacy_waits() {
    for measured in [Some(207), None] {
        let mut app = crate::tui::test_utils::app();
        let tool = crate::tui::test_utils::timed_command(5_000, measured);
        app.transcript.push(TranscriptItem::ToolActivity(tool));
        let data = Catalog::from_session(&app, None, false);
        let label = &data.totals[&0];
        assert_eq!(label.contains("207 ms"), measured.is_some(), "{label}");
        assert!(!label.contains("11.8"), "{label}");
    }
}

#[test]
fn check_requires_unique_matching_command_and_separates_historical_pass() {
    use crate::verification::{
        VerificationCheck, VerificationCheckStatus, VerificationKind, VerificationRunRecord,
    };
    let mut run = VerificationRunRecord::running(
        VerificationKind::Test,
        &[VerificationCheck {
            name: "Parser".into(),
            command: "cargo test".into(),
        }],
    );
    run.checks[0].status = VerificationCheckStatus::Passed;
    run.checks[0].tool_call_id = Some("check1".into());
    let mut data = Catalog::default();
    data.docs.push(Document::text(
        Kind::Result,
        "$ cargo test",
        "done",
        "exit 0",
    ));
    for (command, matches) in [
        (None, false),
        (Some("other"), false),
        (Some("cargo test"), true),
    ] {
        let map =
            std::collections::BTreeMap::from([("check1", command.map(|s| (0, s.to_string())))]);
        let id = data.add_checks(checks::project(&run), &map)[0];
        assert_eq!(data.check_outputs.contains_key(&id), matches);
        assert!(
            data.docs[id]
                .rows
                .iter()
                .any(|row| row.text == "Current workspace unverified")
        );
        assert_eq!(data.docs[id].summary, "passed");
    }
    run.checks[0].command = r"python verify.py invoice\ ".into();
    let map = std::collections::BTreeMap::from([(
        "check1",
        Some((0, r"python verify.py invoice\".to_owned())),
    )]);
    let id = data.add_checks(checks::project(&run), &map)[0];
    assert!(!data.check_outputs.contains_key(&id));
}

#[test]
fn restricted_workspace_never_starts_an_inspection() {
    let mut app = session();
    app.reduce(Action::Open(Start::Work).into());
    app.reduce(Action::Workspace.into());
    assert!(poll(&mut app));
    assert!(app.modal_ui.workspace_scan.is_none());
    assert!(
        inspection(&app).current().unwrap().rows[0]
            .text
            .contains("Restricted")
    );
    app.reduce(Action::Back.into());
    assert_eq!(inspection(&app).page.view, View::Work);
}

#[test]
fn clicking_a_file_uses_its_sidebar_address() {
    use crate::tui::widgets::sidebar::Link::Open;
    let mut app = session();
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("second", "test.rs")));
    let rect = Rect::new(64, 1, 40, 20);
    assert_eq!(
        crate::tui::widgets::sidebar::work_hit(&app, rect, 2),
        Some(Open(Start::Section(Section::Files)))
    );
    let hit = crate::tui::widgets::sidebar::work_hit;
    assert_eq!(hit(&app, rect, 5), Some(Open(Start::Work)));
    assert_eq!(hit(&app, rect, 6), Some(Open(Start::Changes)));
    let short = Rect { height: 6, ..rect };
    assert_eq!(hit(&app, short, 4), Some(Open(Start::File(1))));
    let Some(Open(target)) = hit(&app, rect, 4) else {
        panic!("expected a file link")
    };
    app.reduce(Action::Open(target).into());
    assert_eq!(inspection(&app).current().unwrap().title, "test.rs");
}

#[tokio::test]
async fn compare_checks_inputs_without_replaying_commands_and_preserves_delivery() {
    crate::util::test_env::with_git_config("", compare_check_inputs()).await;
}

async fn compare_check_inputs() {
    use crate::verification::{
        VerificationBinding, VerificationCheck, VerificationCheckStatus, VerificationKind,
        VerificationRunRecord,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::write(root.join("main.rs"), "before").unwrap();
    let command = "cargo test && touch must-not-run";
    let identity = crate::agent::capture_verification_workspace_identity(
        &root,
        &root,
        command,
        crate::agent::WorkspaceCapture::Git,
    )
    .await
    .unwrap();
    let mut run = VerificationRunRecord::running(
        VerificationKind::Test,
        &[VerificationCheck {
            name: "Parser".into(),
            command: command.into(),
        }],
    );
    let check = &mut run.checks[0];
    check.status = VerificationCheckStatus::Passed;
    check.binding = Some(VerificationBinding::Bound {
        digest: identity.digest().unwrap(),
        identity: Box::new(identity),
    });
    check.delivered_binding = check.binding.clone();
    let mut app = session();
    app.activity.checks = checks::project(&run).collect();
    app.workspace.project_root = root.clone();
    app.workspace.trusted = true;
    app.reduce(Action::Open(Start::Section(Section::Checks)).into());
    app.reduce(Action::Enter.into());
    for expected in ["Inputs matched at ", "Inputs differed at "] {
        app.reduce(Action::Compare.into());
        assert!(!poll(&mut app));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !poll(&mut app) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let doc = inspection(&app).current().unwrap();
        assert_eq!(doc.rows[1].text, "Inputs matched at delivery");
        assert!(
            doc.rows[2].text.starts_with(expected),
            "{}",
            doc.rows[2].text
        );
        assert!(!root.join("must-not-run").exists());
        std::fs::write(root.join("main.rs"), "after").unwrap();
    }
}

#[tokio::test]
async fn obsolete_workspace_scan_cannot_replace_the_new_session() {
    let mut app = session();
    app.workspace.trusted = true;
    app.reduce(Action::Open(Start::Work).into());
    app.reduce(Action::Workspace.into());
    assert!(!poll(&mut app));
    assert!(app.modal_ui.workspace_scan.is_some());
    app.invalidate_pending_commands();
    assert!(poll(&mut app));
    assert!(app.modal.is_none());
    assert!(app.modal_ui.workspace_scan.is_none());
}

fn screen(app: &AppState, width: u16, height: u16) -> String {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| crate::tui::view::draw(frame, app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            // The trailing cell of a wide glyph is not an extra space.
            let mut line = String::new();
            let mut x = 0;
            while x < width {
                let symbol = buffer[(x, y)].symbol();
                line.push_str(symbol);
                x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn refresh_keeps_the_find_query_and_does_not_replace_a_source_in_the_reader() {
    let mut app = session();
    app.composer.insert_text("Do not send");
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "needs a rerun");
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "The tab case needs a rerun.".into(),
    });
    let stale = screen(&app, 80, 24);
    assert!(stale.contains("Session updated · F5 refresh"));
    assert!(stale.contains("No matches"));
    assert!(stale.contains("Coding"));
    app.reduce(Action::Refresh.into());
    assert_eq!(inspection(&app).page.filter.text, "needs a rerun");
    assert_eq!(inspection(&app).len(), 1);
    app.reduce(Action::Enter.into());
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "The second test needs a rerun.".into(),
    });
    app.reduce(Action::Refresh.into());
    assert_eq!(
        inspection(&app).current().unwrap().rows[0].text,
        "The tab case needs a rerun."
    );
    app.reduce(Action::Back.into());
    app.reduce(Action::Refresh.into());
    assert_eq!(inspection(&app).len(), 2);
    assert_eq!(inspection(&app).page.cursor, 0);
    app.reduce(Action::Back.into());
    assert_eq!(app.input(), "Do not send");
}

#[test]
fn work_starts_at_the_next_task_and_respects_manual_selection_on_refresh() {
    use crate::todo::{TodoItem, TodoStatus};
    let mut app = session();
    app.todo = [
        TodoStatus::Completed,
        TodoStatus::Pending,
        TodoStatus::InProgress,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, status)| TodoItem {
        content: format!("Task {i}"),
        status,
    })
    .collect();

    app.reduce(Action::Open(Start::Work).into());
    assert_eq!(inspection(&app).page.cursor, 2);
    app.reduce(Action::Move(-2).into());
    app.reduce(Action::Refresh.into());
    assert_eq!(inspection(&app).page.cursor, 0);
    app.reduce(Action::Back.into());
    app.todo[2].status = TodoStatus::Completed;
    app.reduce(Action::Open(Start::Work).into());
    assert_eq!(inspection(&app).page.cursor, 1);
}

fn selected_task() -> AppState {
    use crate::todo::{TodoItem, TodoStatus};
    let mut app = session();
    app.todo = vec![
        TodoItem {
            content: "Check parser".into(),
            status: TodoStatus::InProgress,
        },
        TodoItem {
            content: "Review tabs".into(),
            status: TodoStatus::Pending,
        },
    ];
    app.reduce(Action::Open(Start::Work).into());
    key(&mut app, KeyCode::Down);
    app
}

#[test]
fn work_drafts_the_selected_task_instead_of_the_active_one() {
    let mut app = selected_task();
    let view = screen(&app, 120, 26);
    assert!(view.contains("F8 draft"));
    assert_eq!(view.matches("Review tabs").count(), 2, "{view}");
    key(&mut app, KeyCode::F(8));
    assert!(app.modal.is_none());
    assert!(app.input().contains("Review tabs"));
    assert!(!app.input().contains("Check parser"));
}

#[test]
fn work_click_previews_the_open_task_and_restores_the_selection() {
    let mut app = selected_task();
    app.composer.insert_text("Keep my draft");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&app, 104, 26).contains("F8 preview"));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 10,
        row: 24,
        modifiers: KeyModifiers::NONE,
    };
    let action = inspection(&app)
        .mouse(click, Rect::new(0, 0, 104, 26), &app)
        .unwrap();
    app.reduce(action);
    assert!(
        matches!(&app.modal, Some(ModalKind::Detail(DetailModal::PlainText { lines, .. })) if lines[0].contains("Review tabs"))
    );
    app.dismiss_modal();
    assert!(matches!(inspection(&app).page.view, View::Read(_)));
    key(&mut app, KeyCode::Esc);
    assert_eq!(inspection(&app).page.cursor, 1);
    assert_eq!(app.input(), "Keep my draft");
}

#[test]
fn work_never_drafts_hidden_completed_or_outdated_tasks() {
    use crate::todo::TodoStatus;
    let mut app = selected_task();
    app.scroll.composer_hidden = true;
    key(&mut app, KeyCode::F(8));
    app.scroll.composer_hidden = false;
    app.todo[1].status = TodoStatus::Completed;
    key(&mut app, KeyCode::F(8));
    app.todo[1].status = TodoStatus::Pending;
    app.todo[1].content = "Replacement".into();
    key(&mut app, KeyCode::F(8));
    app.todo[1].content = "Review tabs".into();
    app.activity.work_changed();
    key(&mut app, KeyCode::F(8));
    assert!(!screen(&app, 104, 26).contains("F8 draft"));
    assert!(app.input().is_empty());
}

#[test]
fn work_reanchors_edits_by_identity_after_new_tasks_and_files_arrive() {
    let mut app = session();
    for action in [
        Action::Open(Start::Work),
        Action::Enter,
        Action::Move(2),
        Action::Back,
    ] {
        app.reduce(action.into());
    }
    app.todo.push(crate::todo::TodoItem {
        content: "Check parser behavior".into(),
        status: crate::todo::TodoStatus::InProgress,
    });
    app.activity.work_changed();
    assert!(screen(&app, 80, 24).contains("F5 refresh"));
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("second", "a.rs")));
    app.reduce(Action::Refresh.into());
    assert_eq!(inspection(&app).page.cursor, 2);
    app.reduce(Action::Enter.into());
    assert_eq!(inspection(&app).current().unwrap().title, "src/parser.rs");
    assert_eq!(inspection(&app).page.cursor, 2);
    app.reduce(Action::Back.into());
    app.reduce(Action::Move(-1).into());
    app.reduce(Action::Enter.into());
    assert_eq!(inspection(&app).page.cursor, 0);
}

#[test]
fn successive_prompts_return_to_the_tool_search_then_work_then_the_original_pane() {
    use crate::tui::event::{Focus, ToolTab};
    let mut app = session();
    app.focus = Focus::Transcript;
    app.composer.insert_text("saved draft");
    let now = std::time::Instant::now();
    let mut tool = ToolActivity::new(
        "check".into(),
        "bash".into(),
        r#"{"command":"make test"}"#.into(),
        now,
    );
    tool.status = ToolStatus::Succeeded;
    tool.finished_at = Some(now);
    tool.result = Some("first match\nsecond match".into());
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::Section(Section::Results)).into());
    let original = inspection(&app).page.cursor;
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Char('4'));
    key(&mut app, KeyCode::F(7));
    type_filter(&mut app, "match");
    screen(&app, 120, 32);
    key(&mut app, KeyCode::Down);
    for request_id in [1, 2] {
        app.open_modal(
            ModalKind::Detail(DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id,
                command: "make lint".into(),
                origin: None,
            }),
            ModalReturn::Input,
        );
        assert!(app.modal_ui.tool_find.is_none());
        assert!(!screen(&app, 76, 19).contains("Find match"));
    }
    app.dismiss_modal();
    assert_eq!(app.modal_ui.tool_tab, ToolTab::Raw);
    let restored = screen(&app, 76, 19);
    assert!(
        restored.contains("Find match") && restored.contains("2/2"),
        "{restored}"
    );
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Esc);
    assert_eq!(inspection(&app).page.cursor, original);
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.focus, Focus::Transcript);
    assert_eq!(app.input(), "saved draft");
}

#[test]
fn successive_permission_prompts_return_to_the_review_and_original_pane() {
    use crate::tui::event::Focus;
    let mut app = session();
    app.focus = Focus::Transcript;
    app.reduce(Action::Open(Start::Changes).into());
    app.reduce(Action::Move(2).into());
    for request_id in [1, 2] {
        app.open_modal(
            ModalKind::Detail(DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id,
                command: "cargo test".into(),
                origin: None,
            }),
            ModalReturn::Input,
        );
        app.reduce(Action::Refresh.into());
        assert!(matches!(
            app.modal,
            Some(ModalKind::Detail(DetailModal::PermissionPrompt { .. }))
        ));
    }
    app.dismiss_modal();
    assert_eq!(inspection(&app).page.cursor, 2);
    app.reduce(Action::Back.into());
    assert_eq!(app.focus, Focus::Transcript);
}

#[test]
fn work_and_find_show_the_request_and_its_outcome_together() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let path = "crates/server/src/settings/authorization/permissions.rs";
    for (offset, status) in [
        (2, ToolStatus::Failed),
        (7, ToolStatus::Failed),
        (12, ToolStatus::Interrupted),
        (17, ToolStatus::Failed),
        (22, ToolStatus::Succeeded),
    ] {
        let mut tool = ToolActivity::new(
            format!("read-{offset}"),
            "read".into(),
            serde_json::json!({"path":path,"offset":offset,"limit":3}).to_string(),
            std::time::Instant::now(),
        );
        tool.status = status;
        tool.result = Some(format!("Receipt for request {offset}"));
        if offset == 17 {
            let mut denied = ToolResult::legacy("No access".into(), ToolExecutionStatus::Failed);
            denied.denied_request_id = Some(42);
            tool.tool_result = Some(Box::new(denied));
        }
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    app.reduce(Action::Open(Start::Work).into());
    for width in [62, 112] {
        let work = screen(&app, width, 20);
        for pair in [
            "L2–4  failed",
            "L7–9  failed",
            "L12–14  interrupted",
            "L17–19  denied",
        ] {
            assert!(work.contains(pair), "{work}");
        }
        assert!(!work.contains("L22–24"), "{work}");
        assert!(work.contains("crates/server/"), "{work}");
    }
    key(&mut app, KeyCode::Esc);
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "permissions.rs");
    let list = screen(&app, 44, 18);
    assert_eq!(list.matches("failed").count(), 2, "{list}");
    assert!(
        list.contains("interrupted") && list.contains("denied"),
        "{list}"
    );
    assert!(list.contains("L22–24"), "{list}");
    for (query, count) in [
        ("interrupted", 1),
        ("denied", 1),
        ("fail", 0),
        ("FAILED", 2),
    ] {
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        type_filter(&mut app, query);
        assert_eq!(inspection(&app).page.matches.len(), count, "{query}");
    }
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    let result = screen(&app, 62, 18);
    assert!(
        result.contains("L7–9") && result.contains("Receipt for request 7"),
        "{result}"
    );
}

#[test]
fn find_reveals_a_long_symbol_match_without_hiding_its_failure() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let mut tool = ToolActivity::new("id".into(), "read_symbol".into(),
        serde_json::json!({"path":"src/account.rs", "query":"long_symbol_name_that_ends_in_权限检查"}).to_string(),
        std::time::Instant::now());
    tool.status = ToolStatus::Failed;
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "权限检查");
    let list = screen(&app, 62, 18);
    assert!(
        list.lines().any(|row| row.contains("权限检查")
            && row.contains("failed")
            && row.contains("account.rs")),
        "{list}"
    );
}

#[test]
fn find_shows_requested_ranges_and_does_not_renumber_source_lines() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    for (name, args, output) in [
        (
            "read",
            serde_json::json!({"path":"src/a.rs","offset":7,"limit":3}),
            "7: fn can_write()\n8: false",
        ),
        (
            "read_region",
            serde_json::json!({"path":"src/a.rs","start_line":12,"end_line":14}),
            "12: fn is_admin()\n13: false",
        ),
        (
            "read_symbol",
            serde_json::json!({"path":"src/a.rs","query":"can_write"}),
            "7: fn can_write()\n8: false",
        ),
    ] {
        let mut tool = ToolActivity::new(
            name.into(),
            name.into(),
            args.to_string(),
            std::time::Instant::now(),
        );
        tool.status = ToolStatus::Succeeded;
        tool.result = Some(output.into());
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "false");
    let list = screen(&app, 60, 18);
    for scope in ["L7–9", "L12–14", "can_write"] {
        assert!(
            list.lines()
                .any(|row| row.contains("false") && row.contains(scope)),
            "{list}"
        );
    }
    key(&mut app, KeyCode::Enter);
    let source = screen(&app, 60, 18);
    assert!(
        source.contains("Output 2/2") && source.contains("L7–9"),
        "{source}"
    );
    assert!(
        source.contains("8: false") && !source.contains("2 8: false"),
        "{source}"
    );
    key(&mut app, KeyCode::Esc);
    for query in ["read_symbol", "L12–14"] {
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        type_filter(&mut app, query);
        assert_eq!(inspection(&app).page.matches.len(), 1);
    }
}

#[test]
fn failed_mutations_keep_the_requested_file_without_creating_a_patch() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    for (name, path) in [
        ("edit", "src/client/policy.rs"),
        ("write", "src/server/policy.rs"),
    ] {
        let mut tool = ToolActivity::new(
            name.into(),
            name.into(),
            serde_json::json!({"path":path, "new_string":"private payload"}).to_string(),
            std::time::Instant::now(),
        );
        tool.status = ToolStatus::Failed;
        tool.result = Some(format!("Error in {path}"));
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    app.reduce(Action::Open(Start::Work).into());
    let work = screen(&app, 104, 22);
    assert!(
        work.contains("client/policy.rs") && work.contains("server/policy.rs"),
        "{work}"
    );
    assert!(work.contains("Edit ") && work.contains("Write "), "{work}");
    assert!(!work.contains("private payload"), "{work}");
    assert!(inspection(&app).data.files.is_empty());
    key(&mut app, KeyCode::Esc);
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "failed");
    let list = screen(&app, 62, 18);
    assert!(
        list.contains("client/policy.rs") && list.contains("server/policy.rs"),
        "{list}"
    );
    for query in ["edit", "client/policy.rs"] {
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        type_filter(&mut app, query);
        let matches = &inspection(&app).page.matches;
        assert_eq!(matches.len(), 1);
        assert!(matches[0].content.is_none());
    }
    key(&mut app, KeyCode::Enter);
    let source = screen(&app, 62, 18);
    assert!(
        source.contains("Edit · ") && source.contains("client/policy.rs"),
        "{source}"
    );
    assert!(
        source.contains("failed") && !source.contains("Code first"),
        "{source}"
    );
}

#[test]
fn find_shows_grep_matches_without_indexing_the_generated_warning() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let mut tool = ToolActivity::new(
        "call".into(),
        "grep".into(),
        r#"{"pattern":"needle"}"#.into(),
        std::time::Instant::now(),
    );
    let result =
        crate::tool::ToolOutput::untrusted_context("grep pattern=needle", "src/a.rs:5:needle");
    let report = result.transcript_result(
        "short".into(),
        crate::protocol::ToolExecutionStatus::Succeeded,
    );
    tool.status = ToolStatus::Succeeded;
    tool.result = Some(report.preview.clone());
    tool.tool_result = Some(Box::new(report));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "needle");
    assert_eq!(inspection(&app).page.matches.len(), 1);
    key(&mut app, KeyCode::Enter);
    let body = screen(&app, 62, 18);
    assert!(body.contains("Untrusted search results"), "{body}");
    assert!(body.contains("src/a.rs:5:needle"), "{body}");
    assert!(!body.contains("<<<"), "{body}");
}

#[test]
fn find_searches_the_request_when_grep_returned_no_matches() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    for (id, filter) in [("prod", "!**/tests/**"), ("test", "**/tests/**")] {
        let mut tool = ToolActivity::new(
            id.into(),
            "grep".into(),
            serde_json::json!({"path":"src","pattern":"can_write","glob":filter}).to_string(),
            std::time::Instant::now(),
        );
        tool.status = ToolStatus::Succeeded;
        tool.result = Some("No matches found".into());
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "can_write");
    assert_eq!(inspection(&app).page.matches.len(), 2);
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_filter(&mut app, "!**/tests/**");
    assert_eq!(inspection(&app).page.matches.len(), 1);
    let list = screen(&app, 62, 18);
    assert!(
        list.contains(r#"grep "can_write" in src · !**/tests/**"#),
        "{list}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(screen(&app, 62, 18).contains("No matches found"));
}

#[test]
fn find_distinguishes_identical_read_results_and_searches_hidden_folders() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    for folder in ["client", "server"] {
        let path = format!("crates/{folder}/src/settings/authorization/permissions.rs");
        let mut tool = ToolActivity::new(
            folder.into(),
            "read".into(),
            serde_json::json!({"path":path}).to_string(),
            std::time::Instant::now(),
        );
        tool.status = ToolStatus::Succeeded;
        tool.result = Some("1: let fallback = false; // identical line from each file".into());
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "fallback");
    let list = screen(&app, 60, 18);
    for folder in ["client", "server"] {
        assert!(
            list.lines().any(
                |s| s.contains(&format!("{folder}/…/permissions.rs")) && s.contains("fallback")
            ),
            "{list}"
        );
    }
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_filter(&mut app, "read");
    assert_eq!(inspection(&app).page.matches.len(), 2);
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_filter(&mut app, "authorization");
    assert_eq!(screen(&app, 52, 16).matches("authorization").count(), 3);
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_filter(&mut app, "server");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        inspection(&app).current().unwrap().title,
        "crates/server/src/settings/authorization/permissions.rs"
    );
    assert!(screen(&app, 52, 16).contains("server/…/permissions.rs"));
}

#[test]
fn similar_edit_labels_keep_their_folder_and_open_the_recorded_path() {
    let mut app = AppState::new("codex", "model".into(), "grove".into(), None);
    let path = |folder: &str| format!("crates/{folder}/src/settings/authorization/permissions.rs");
    for folder in ["client", "server"] {
        app.transcript
            .push(TranscriptItem::ToolActivity(edit(folder, &path(folder))));
    }
    let check = |text: String| {
        for folder in ["client", "server"] {
            assert!(
                text.contains(&format!("{folder}/…/permissions.rs")),
                "{text}"
            );
        }
    };
    check(screen(&app, 104, 26));
    app.reduce(Action::Open(Start::Work).into());
    check(screen(&app, 104, 26));
    app.reduce(Action::Files.into());
    check(screen(&app, 52, 16));
    type_filter(&mut app, "permissions");
    check(screen(&app, 52, 16));
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_filter(&mut app, "authorization");
    assert_eq!(screen(&app, 52, 16).matches("authorization").count(), 3);
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    type_filter(&mut app, "client");
    key(&mut app, KeyCode::Enter);
    assert_eq!(inspection(&app).current().unwrap().title, path("client"));
    assert!(screen(&app, 52, 16).contains("client/…/permissions.rs"));
}

#[test]
fn compact_reader_keeps_the_filename_counts_and_contiguous_pages() {
    let mut app = session();
    let path = "src/very/long/path/shared/by/multiple/components/解析.rs";
    let mut tool = edit("long", path);
    let body = (0..36).map(|n| format!("row {n}\n")).collect::<String>();
    tool.diff = Some(Box::new(build_file_diff(path.into(), None, &body)));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::File(1)).into());
    for width in [40, 45, 64, 80, 103, 104, 130] {
        let text = screen(&app, width, 10);
        assert!(text.contains("解析.rs"), "{text}");
        assert!(text.contains("+36 -0"), "{text}");
        assert!(text.contains("Hunk 1/1"), "{text}");
        let key = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
        let KeyIntent::Action(action) = crate::tui::keymap::map_key(key, &app) else {
            panic!("expected page motion")
        };
        app.reduce(action);
        assert_eq!(inspection(&app).page.cursor, 2);
        app.reduce(Action::Move(isize::MIN).into());
    }
    app.reduce(Action::Files.into());
    let text = screen(&app, 40, 10);
    assert!(
        text.contains("解析.rs") && text.contains("+36 -0"),
        "{text}"
    );
}

#[test]
fn question_excerpt_includes_the_reviewed_line_and_column_of_a_long_hunk() {
    let mut app = session();
    let mut tool = edit("long", "wide.rs");
    let body = format!(
        "{}{}needle\n{}",
        "before\n".repeat(25),
        "界".repeat(100),
        "after\n".repeat(20)
    );
    tool.diff = Some(Box::new(build_file_diff("wide.rs".into(), None, &body)));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    for action in [
        Action::Open(Start::File(1)),
        Action::Move(26),
        Action::Pan(184),
        Action::Why,
        Action::Ask,
    ] {
        app.reduce(action.into());
    }
    let question = &inspection(&app).page.question;
    assert!(question.contains("needle"), "{question}");
    assert!(question.contains("earlier lines omitted") && question.contains("later lines omitted"));
    assert_eq!(question.lines().filter(|l| l.starts_with("+ ")).count(), 12);
    assert!(app.input().is_empty());
}

#[test]
fn find_reveals_and_marks_a_distant_match_even_in_a_short_preview() {
    assert_eq!(
        match_cells("e\u{301}xx", "e"),
        Some(MatchCells { start: 0, end: 1 })
    );
    let mut app = session();
    let prefix = "界".repeat(75);
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: format!("{prefix}\n{prefix}\n{prefix}İ\t界Needle first"),
    });
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "needle");
    for height in [10, 26] {
        let text = screen(&app, 104, height);
        assert_eq!(text.matches("Needle").count(), 2, "{text}");
    }
    app.reduce(Action::Enter.into());
    let text = screen(&app, 40, 10);
    assert!(
        text.contains("Needle") && text.contains("Hit 1/1"),
        "{text}"
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 10)).unwrap();
    terminal
        .draw(|frame| crate::tui::view::draw(frame, &app))
        .unwrap();
    let marked: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| cell.modifier.contains(ratatui::style::Modifier::UNDERLINED))
        .map(|cell| cell.symbol())
        .collect();
    assert!(marked.contains("Needle"), "{marked}");
    // Widening restores the full prefix. A manual pan takes over at the
    // current visible column and survives another resize.
    assert!(screen(&app, 200, 16).contains(&prefix));
    app.reduce(Action::Pan(8).into());
    assert_eq!(inspection(&app).page.column, 8);
    assert!(!screen(&app, 200, 16).contains(&prefix));
    screen(&app, 40, 10);
    app.reduce(Action::Pan(-8).into());
    assert_eq!(inspection(&app).page.column, 0);
}

fn press(app: &mut AppState, code: KeyCode, modifiers: KeyModifiers) {
    let key = KeyEvent::new(code, modifiers);
    let KeyIntent::Action(action) = crate::tui::keymap::map_key(key, app) else {
        panic!("expected inspection action for {key:?}")
    };
    app.reduce(action);
}

fn key(app: &mut AppState, code: KeyCode) {
    press(app, code, KeyModifiers::NONE);
}

fn type_filter(app: &mut AppState, text: &str) {
    for ch in text.chars() {
        key(app, KeyCode::Char(ch));
    }
}

#[test]
fn enter_comments_on_the_exact_diff_line_and_tab_preserves_text() {
    let mut app = session();
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert_eq!(inspection(&app).page.intent, Some(ReviewIntent::Ask));
    key(&mut app, KeyCode::Enter);
    assert!(app.input().is_empty());
    type_filter(&mut app, "Keep tabs 👩‍💻");
    key(&mut app, KeyCode::Tab);
    assert_eq!(inspection(&app).page.intent, Some(ReviewIntent::Fix));
    key(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert!(app.input().contains("Keep tabs") && app.input().contains("old line 1"));
    assert!(app.input().contains("> - old") && app.input().contains("src/parser.rs"));
    assert!(app.input().contains("```diff"));
    app.composer.insert_text("!");
    assert!(app.input().contains("Keep tabs 👩‍💻!\n\n"));
    assert_eq!(app.transcript.len(), 2);
}

#[test]
fn comment_never_overwrites_a_draft_or_turns_typing_into_shortcuts() {
    let mut app = session();
    app.composer.insert_text("original");
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Char('r'));
    type_filter(&mut app, "ciwq");
    key(&mut app, KeyCode::Enter);
    assert_eq!(inspection(&app).page.filter.text, "ciwq");
    assert_eq!(app.input(), "original");
    key(&mut app, KeyCode::Esc);
    assert!(inspection(&app).patch());
}

#[test]
fn review_drafts_resume_by_patch_line_with_intent_and_caret() {
    let mut app = session();
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char('r'));
    type_filter(&mut app, "Keep 👩‍💻?");
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Char('v'));
    let split = screen(&app, 126, 28);
    assert!(
        split.contains("Enter resume Fix") && split.contains(">*"),
        "{split}"
    );
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Enter);
    assert!(inspection(&app).page.filter.text.is_empty());
    type_filter(&mut app, "New side");
    key(&mut app, KeyCode::Esc);
    let view = screen(&app, 126, 28);
    assert!(
        view.contains("Enter resume Ask") && !view.contains("Keep 👩‍💻"),
        "{view}"
    );
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Char('w'));
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Enter);
    assert_eq!(inspection(&app).page.intent, Some(ReviewIntent::Fix));
    assert_eq!(inspection(&app).page.filter.parts(), ("Keep 👩‍💻", "?"));
    type_filter(&mut app, " here");
    key(&mut app, KeyCode::Enter);
    assert!(app.input().contains("Keep 👩‍💻 here?"));
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Enter);
    assert!(inspection(&app).page.filter.text.is_empty());
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char('r'));
    assert_eq!(inspection(&app).page.filter.text, "New side");
    assert_eq!(inspection(&app).page.intent, Some(ReviewIntent::Fix));
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    key(&mut app, KeyCode::Esc);
    assert!(app.modal_ui.review_drafts.0.is_empty());
    assert!(app.input().contains("Keep 👩‍💻 here?"));
}

#[test]
fn draft_navigation_follows_picker_order_across_files_revisions_and_split_sides() {
    let mut app = session();
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("test", "tests.rs")));
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("later", "src/parser.rs")));
    app.composer.insert_text("original");
    app.reduce(Action::Open(Start::File(0)).into());
    let jump = |app: &mut AppState, backwards: bool, tool: &str, line: usize| {
        if backwards {
            press(app, KeyCode::Char('D'), KeyModifiers::SHIFT);
        } else {
            key(app, KeyCode::Char('d'));
        }
        let state = inspection(app);
        assert_eq!(state.patch_edit().unwrap().tool, tool);
        assert_eq!(state.page.cursor, line);
        assert!(state.parents.is_empty());
    };
    jump(&mut app, false, "later", 0);
    for (index, line, text) in [
        (1, 1, "first"),
        (1, 2, "second"),
        (2, 2, "older"),
        (3, 1, "tests"),
    ] {
        key(&mut app, KeyCode::Char('f'));
        app.reduce(
            Action::Select {
                line: index,
                after: false,
            }
            .into(),
        );
        key(&mut app, KeyCode::Enter);
        app.reduce(Action::Select { line, after: false }.into());
        key(&mut app, KeyCode::Char('r'));
        type_filter(&mut app, text);
        key(&mut app, KeyCode::Esc);
    }
    key(&mut app, KeyCode::Char('f'));
    let files = screen(&app, 80, 20);
    assert_eq!(files.matches("Draft  ").count(), 3, "{files}");
    type_filter(&mut app, "d");
    assert_eq!(inspection(&app).page.filter.text, "d");
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Char('v'));
    jump(&mut app, false, "later", 1);
    assert!(screen(&app, 128, 24).contains("Enter resume Fix  first"));
    jump(&mut app, false, "later", 2);
    assert!(screen(&app, 128, 24).contains("Enter resume Fix  second"));
    jump(&mut app, false, "edit-1", 2);
    assert!(screen(&app, 76, 19).contains("Enter resume Fix  older"));
    jump(&mut app, true, "later", 2);
    jump(&mut app, true, "later", 1);
    jump(&mut app, true, "test", 1);
    key(&mut app, KeyCode::Enter);
    type_filter(&mut app, "dD");
    assert_eq!(inspection(&app).page.filter.text, "testsdD");
    assert_eq!(app.input(), "original");
}

#[test]
fn a_draft_jump_from_find_returns_to_the_same_search_hit() {
    let mut app = session();
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("test", "tests.rs")));
    app.reduce(Action::Open(Start::File(1)).into());
    key(&mut app, KeyCode::Enter);
    type_filter(&mut app, "test coverage");
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Esc);
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "src/parser.rs");
    key(&mut app, KeyCode::Enter);
    let original = inspection(&app).page.clone();
    key(&mut app, KeyCode::Char('d'));
    assert_eq!(inspection(&app).patch_edit().unwrap().tool, "test");
    key(&mut app, KeyCode::Esc);
    assert_eq!(inspection(&app).page, original);
    key(&mut app, KeyCode::Esc);
    assert_eq!(inspection(&app).page.view, View::Find);
}

#[test]
fn review_drafts_do_not_cross_invocations_or_session_boundaries() {
    let mut app = session();
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Enter);
    type_filter(&mut app, "Older patch");
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Esc);
    app.transcript.clear();
    app.transcript.push(TranscriptItem::ToolActivity(edit(
        "edit-1",
        "src/parser.rs",
    )));
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, KeyCode::Enter);
    assert!(inspection(&app).page.filter.text.is_empty());
    type_filter(&mut app, "Stale");
    app.invalidate_pending_commands();
    key(&mut app, KeyCode::Esc);
    assert!(app.modal_ui.review_drafts.0.is_empty());
}

#[test]
fn find_keys_wrap_across_sources_and_return_to_the_last_selected_result() {
    let mut app = session();
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "NEW response".into(),
    });
    app.composer.insert_text("Do not send");
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "new");
    assert_eq!(inspection(&app).len(), 2);
    app.reduce(Action::Enter.into());
    assert!(inspection(&app).patch());
    key(&mut app, KeyCode::Char('n'));
    assert!(screen(&app, 64, 16).contains("NEW response"));
    key(&mut app, KeyCode::Char('n'));
    assert!(inspection(&app).patch());
    press(&mut app, KeyCode::Char('N'), KeyModifiers::SHIFT);
    assert!(screen(&app, 64, 16).contains("Hit 2/2"));
    assert_eq!(inspection(&app).parents.len(), 1);
    app.reduce(Action::Back.into());
    assert_eq!(inspection(&app).page.cursor, 1);
    app.reduce(Action::Refresh.into());
    assert_eq!(inspection(&app).page.cursor, 1);
    app.reduce(Action::Back.into());
    assert_eq!(app.input(), "Do not send");
}

#[test]
fn find_reveals_title_only_matches_without_panning_the_source() {
    let mut app = session();
    let path = format!("{}selector.rs", "modules/".repeat(12));
    app.transcript
        .push(TranscriptItem::ToolActivity(edit("long", &path)));
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "selector");
    let text = screen(&app, 104, 10);
    assert_eq!(text.matches("selector.rs").count(), 2, "{text}");
    app.reduce(Action::Enter.into());
    assert_eq!(inspection(&app).page.column, 0);
    assert!(screen(&app, 64, 16).contains("Title 1/1"));
}

#[test]
fn find_edits_in_place_and_keeps_caret_and_selection_through_refresh() {
    use KeyCode::*;
    let mut app = session();
    app.composer.insert_text("Keep the draft");
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "Trim more tabs.".into(),
    });
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "trm");
    assert_eq!(inspection(&app).len(), 0);
    key(&mut app, Left);
    key(&mut app, Char('i'));
    assert_eq!(inspection(&app).len(), 2);
    key(&mut app, Down);
    key(&mut app, Right);
    key(&mut app, Delete);
    key(&mut app, Left);
    key(&mut app, F(5));
    assert_eq!(inspection(&app).page.filter.parts(), ("tri", "m"));
    assert_eq!(inspection(&app).page.cursor, 1);
    key(&mut app, Enter);
    key(&mut app, Esc);
    assert!(screen(&app, 64, 16).contains("2/2   Filter  tri▏m"));
    key(&mut app, Esc);
    assert_eq!(app.input(), "Keep the draft");
}

#[test]
fn file_filter_inserts_a_single_pasted_line_without_losing_the_suffix() {
    use KeyCode::*;
    let mut app = session();
    app.reduce(Action::Open(Start::Changes).into());
    key(&mut app, Char('f'));
    type_filter(&mut app, "src/pars.rs");
    for _ in 0..3 {
        key(&mut app, Left);
    }
    let Some(ModalKind::Detail(DetailModal::Inspect(state))) = &mut app.modal else {
        panic!("missing file picker");
    };
    state.paste("er\n/exit");
    assert_eq!(state.page.filter.parts(), ("src/parser", ".rs"));
    assert_eq!(state.len(), 1);
    press(&mut app, Char('a'), KeyModifiers::CONTROL);
    press(&mut app, Right, KeyModifiers::CONTROL);
    assert_eq!(inspection(&app).page.filter.parts(), ("src/", "parser.rs"));
    press(&mut app, Char('e'), KeyModifiers::CONTROL);
    press(&mut app, Char('w'), KeyModifiers::CONTROL);
    assert_eq!(inspection(&app).page.filter.parts(), ("src/parser.", ""));
    key(&mut app, Enter);
    assert!(inspection(&app).patch());
    assert!(app.input().is_empty());
}

#[test]
fn compact_filter_keeps_the_caret_between_complete_graphemes() {
    use KeyCode::*;
    let mut app = session();
    app.reduce(Action::Open(Start::Find).into());
    let prefix = "界".repeat(18);
    let suffix = "🙂".repeat(16);
    type_filter(&mut app, &format!("{prefix}e\u{301}👩‍💻{suffix}"));
    for _ in 0..17 {
        key(&mut app, Left);
    }
    let text = screen(&app, 40, 10);
    let field = text.lines().find(|line| line.contains("Filter")).unwrap();
    assert!(field.contains("e\u{301}▏👩‍💻"), "{text}");
    assert_eq!(field.matches('…').count(), 2, "{text}");
    key(&mut app, Backspace);
    key(&mut app, Delete);
    assert_eq!(
        inspection(&app).page.filter.parts(),
        (prefix.as_str(), suffix.as_str())
    );
    press(&mut app, Char('u'), KeyModifiers::CONTROL);
    assert_eq!(inspection(&app).page.filter.parts(), ("", ""));
}

#[test]
fn capped_filter_paste_does_not_split_a_grapheme() {
    let mut state = Inspection::new(&session(), Start::Find, None);
    state.paste(&format!("{}e\u{301}", "x".repeat(511)));
    assert_eq!(state.page.filter.text.len(), 511);
    assert!(!state.page.filter.insert("👩‍💻"));
    assert!(state.page.filter.insert("x"));
    assert_eq!(state.page.filter.text.len(), 512);
}

#[test]
fn automatic_pan_keeps_short_context_readable_and_manual_pan_starts_on_selected_line() {
    let mut app = session();
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: format!("context before\n{}needle\ncontext after", "x".repeat(120)),
    });
    app.reduce(Action::Open(Start::Find).into());
    type_filter(&mut app, "needle");
    key(&mut app, KeyCode::Enter);
    let text = screen(&app, 40, 10);
    for expected in ["context before", "needle", "context after"] {
        assert!(text.contains(expected), "{text}");
    }
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Right);
    assert_eq!(inspection(&app).page.column, 8);
    key(&mut app, KeyCode::Left);
    assert_eq!(inspection(&app).page.column, 0);
}

#[test]
fn compact_find_keeps_approval_and_sandbox_status_readable() {
    use crate::tool::ApprovalLevel;
    let mut app = session();
    app.model = "long-model-name".repeat(4);
    app.modes.approval_level = ApprovalLevel::Ask;
    let sandbox = crate::sandbox::CommandSandbox::new(
        crate::sandbox::SandboxBackend::test_seatbelt(),
        std::path::Path::new("."),
    );
    sandbox.set_enabled(true);
    app.sandbox = Some(sandbox);
    app.reduce(Action::Open(Start::Find).into());
    for width in [40, 64, 80, 104] {
        let text = screen(&app, width, 10);
        assert!(text.contains("ask · sandbox no-net"), "{text}");
    }

    app.modes.approval_level = ApprovalLevel::AutoAccept;
    app.sandbox = Some(crate::sandbox::CommandSandbox::disabled());
    let text = screen(&app, 40, 10);
    assert!(
        text.contains("auto-accept·Bash→balanced · sandbox none"),
        "{text}"
    );
    let wide = screen(&app, 104, 26);
    assert!(
        wide.contains("auto-accept · Bash → balanced · sandbox none"),
        "{wide}"
    );
}

#[test]
fn changes_start_on_the_first_file_and_keep_original_edits_one_key_away() {
    let mut app = session();
    for (id, path, old, new) in [
        ("create", "a.txt", None, "one\ntwo\n"),
        ("first", "a.txt", Some("one\ntwo\n"), "first\ntwo\n"),
        ("second", "a.txt", Some("first\ntwo\n"), "first\nsecond\n"),
        ("other", "z.txt", None, "other\n"),
    ] {
        let mut tool = edit(id, path);
        tool.diff = Some(Box::new(build_file_diff(path.into(), old, new)));
        app.transcript.push(TranscriptItem::ToolActivity(tool));
    }
    app.reduce(Action::Open(Start::Changes).into());
    let doc = inspection(&app).current().unwrap();
    assert_eq!(doc.title, "a.txt");
    assert!(doc.summary.contains("Overall") && doc.summary.contains("+2 -0"));
    assert_eq!(doc.rows.len(), 3);
    assert_eq!(doc.rows[1].text, "first");
    assert_eq!(doc.rows[2].text, "second");
    assert!(doc.rows[1..].iter().all(|row| row.old.is_none()));
    key(&mut app, KeyCode::Enter);
    type_filter(&mut app, "overall only");
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Char('e'));
    assert!(
        inspection(&app)
            .current()
            .unwrap()
            .summary
            .contains("Edit 3 of 3")
    );
    key(&mut app, KeyCode::Enter);
    assert!(inspection(&app).page.filter.text.is_empty());
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Char('['));
    assert!(
        inspection(&app)
            .current()
            .unwrap()
            .summary
            .contains("Edit 2 of 3")
    );
    key(&mut app, KeyCode::Char('e'));
    key(&mut app, KeyCode::Enter);
    assert_eq!(inspection(&app).page.filter.text, "overall only");
    let other = Inspection::new(&app, Start::File(2), None);
    assert_eq!(other.current().unwrap().title, "z.txt");
}

#[test]
fn changes_use_full_width_without_a_note_and_pan_from_the_hunk_header() {
    let mut app = session();
    let mut tool = edit("wide", "a.txt");
    tool.arguments = "{}".into();
    let text = format!("{}tail\n", "界".repeat(90));
    tool.diff = Some(Box::new(build_file_diff("a.txt".into(), None, &text)));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(Action::Open(Start::File(0)).into());
    for width in [40, 80, 104, 160] {
        let view = screen(&app, width, 22);
        assert!(
            !view.contains("Why this change?") && !view.contains("No saved explanation"),
            "{view}"
        );
        assert!(view.contains("Left/Right pan"), "{view}");
    }
    for _ in 0..22 {
        key(&mut app, KeyCode::Right);
    }
    assert!(screen(&app, 40, 22).contains("tail"));
    key(&mut app, KeyCode::Char('v'));
    assert!(screen(&app, 120, 22).contains("After"));
}

#[test]
fn key_hints_keep_the_pan_binding_and_click_targets_on_short_patch_rows() {
    for reader in [false, true] {
        let mut app = session();
        app.modes.screen_reader_mode = reader;
        app.reduce(Action::Open(Start::Changes).into());
        for width in [40, 49, 80, 104, 140] {
            let view = screen(&app, width, 22);
            let line = view.lines().find(|line| line.contains("a Ask")).unwrap();
            assert!(line.starts_with(" a Ask  r Fix  "), "{line:?}");
            assert!(line.contains("Left/Right pan"), "{line}");
            assert!(line.trim_end().ends_with("Esc back"), "{line}");
        }
    }
}

#[test]
fn key_hints_keep_work_navigation_and_refresh_together() {
    let mut app = session();
    app.reduce(Action::Open(Start::Work).into());
    for width in [80, 140] {
        let view = screen(&app, width, 22);
        let line = view
            .lines()
            .find(|line| line.contains("Tab section"))
            .unwrap();
        assert!(line.trim_start().starts_with("Enter open"), "{line}");
        assert!(line.contains("F5 refresh"), "{line}");
        assert!(line.trim_end().ends_with("Esc chat"), "{line}");
    }
}
