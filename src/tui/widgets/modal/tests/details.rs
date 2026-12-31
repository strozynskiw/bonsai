use super::*;

#[test]
fn context_modal_control_legend_stays_on_bottom_row() {
    let area = Rect::new(0, 0, 88, 14);
    let report = context_report_with_rows(48);
    let buffer = render_context_to_buffer(area, report, 24, ContextViewMode::Ledger);
    let footer = row_text(&buffer, area.height.saturating_sub(2));

    assert!(
        footer.contains("p/d/s/r edit") && footer.contains("Tab request"),
        "context control legend should stay in the bottom modal row: {footer}"
    );
}

#[test]
fn context_modal_shows_stub_retention_reason() {
    let area = Rect::new(0, 0, 120, 40);
    let mut report = context_report_with_rows(1);
    report.ledger[0].id = crate::agent::ContextNodeId::raw("tool-call-1");
    report.controls.insert(
        "tool-call-1".to_string(),
        crate::agent::ContextControlState {
            stubbed: true,
            stub_reason: Some(crate::agent::ContextStubReason::SupersededRead),
            ..Default::default()
        },
    );

    let text = buffer_text(&render_context_to_buffer(
        area,
        report,
        0,
        ContextViewMode::Ledger,
    ));

    assert!(
        text.contains("superseded read"),
        "/ctx should render automatic retention reasons, got {text:?}"
    );
}

#[test]
fn context_ledger_uses_spare_width_for_long_labels() {
    let area = Rect::new(0, 0, 100, 24);
    let mut report = context_report_with_rows(2);
    report.ledger[0].label = "30 active tool definitions".to_string();
    let buffer = render_context_to_buffer(area, report, 0, ContextViewMode::Ledger);
    let text = buffer_text(&buffer);

    assert!(text.contains("30 active tool definitions"), "{text}");
}

#[test]
fn wire_raw_json_row_aligns_with_section_rows() {
    let area = Rect::new(0, 0, 120, 36);
    let report = context_report_with_wire_preview();
    let buffer = render_context_to_buffer(area, report, 0, ContextViewMode::Wire);
    // Both the section rows and the Raw JSON row share the prefix + label width,
    // so their path columns (`$…`) begin at the same screen column.
    let path_col = |needle: &str| -> u16 {
        for y in 0..area.height {
            let row = row_text(&buffer, y);
            if row.contains(needle) {
                let byte = row.find('$').expect("row has a path column");
                return row[..byte].chars().count() as u16;
            }
        }
        panic!("no row containing {needle}");
    };
    assert_eq!(
        path_col("$.messages"),
        path_col("Raw JSON"),
        "the Raw JSON path column should line up with the section path columns"
    );
}

#[test]
fn context_wire_view_renders_serialized_body_order_separately_from_ledger_order() {
    let area = Rect::new(0, 0, 120, 36);
    let report = context_report_with_wire_preview();
    let ledger = buffer_text(&render_context_to_buffer(
        area,
        report.clone(),
        0,
        ContextViewMode::Ledger,
    ));
    let wire = buffer_text(&render_context_to_buffer(
        area,
        report.clone(),
        0,
        ContextViewMode::Wire,
    ));

    let ledger_system = ledger.find("System group").expect("ledger system row");
    let ledger_tools = ledger.find("Tools group").expect("ledger tools row");
    assert!(
        ledger_system < ledger_tools,
        "ledger groups should keep grouped order"
    );

    let wire_messages = wire.find("$.messages").expect("wire messages row");
    let wire_system = wire.find("$.system").expect("wire system row");
    let wire_tools = wire.find("$.tools").expect("wire tools row");
    assert!(
        wire_messages < wire_system && wire_system < wire_tools,
        "wire rows should keep serialized JSON body order"
    );
    assert!(wire.contains("chars"));
    assert!(wire.contains("bytes"));
    assert!(wire.contains("Tab turns"));
    assert!(
        !wire.contains("\"name\": \"read\""),
        "wire sections should be collapsed by default"
    );
    assert!(
        !wire.contains("tool 1: read"),
        "wire child rows should also be collapsed by default"
    );
    assert!(
        !wire.contains("Persona"),
        "wire system parts should also be collapsed by default"
    );

    let expanded_system = buffer_text(&render_context_wire_expanded_to_buffer(
        area,
        report.clone(),
        &["wire-system"],
    ));
    assert!(expanded_system.contains("Persona"));
    assert!(expanded_system.contains("Project context"));

    let expanded = buffer_text(&render_context_wire_expanded_to_buffer(
        area,
        report,
        &["wire-tools"],
    ));
    assert!(expanded.contains("tool 1: read"));
}

#[test]
fn context_turns_view_renders_cache_story_with_interleaved_compaction() {
    let area = Rect::new(0, 0, 120, 44);
    let report = context_report_with_usage_turns();
    let text = buffer_text(&render_context_to_buffer(
        area,
        report,
        0,
        ContextViewMode::Turns,
    ));

    assert!(text.contains("TURNS"), "{text}");
    assert!(text.contains("session"), "{text}");
    // Turn 1 read 38.6k of 42k → warm; turn 2 cold, attributed to the
    // hash-matched compaction event; turn 3 partial with unexplained churn.
    assert!(text.contains("warm"), "{text}");
    assert!(text.contains("COLD · compaction #1"), "{text}");
    assert!(text.contains("partial · prefix changed"), "{text}");
    // The compaction event row sits between the warm turn and the cold turn.
    let event_row = text.find("── compaction #1").expect("event row");
    let warm_note = text.find("warm").expect("warm note");
    let cold_note = text.find("COLD ·").expect("cold note");
    assert!(
        warm_note < event_row && event_row < cold_note,
        "compaction row should interleave chronologically: {text}"
    );
    assert!(text.contains("162.2k→101k"), "{text}");
    assert!(text.contains("prefix 140k→95k"), "{text}");
    // Turns is a read-only view; controls stay ledger-only.
    assert!(text.contains("Tab overview"), "{text}");
}

#[test]
fn context_turns_view_reports_legacy_compaction_gaps_without_renumbering() {
    let area = Rect::new(0, 0, 120, 44);
    let mut report = context_report_with_usage_turns();
    report.compaction_events[0].seq = 3;

    let text = buffer_text(&render_context_to_buffer(
        area,
        report,
        0,
        ContextViewMode::Turns,
    ));

    assert!(
        text.contains("compaction ledger gap: missing #1–#2 before #3"),
        "{text}"
    );
    assert!(text.contains("── compaction #3"), "{text}");
}

#[test]
fn episodes_view_owns_tracked_episode_details() {
    let area = Rect::new(0, 0, 120, 44);
    let mut report = context_report_with_usage_turns();
    // Episode diagnostics have a dedicated view and do not crowd the turn table.
    let without = buffer_text(&render_context_to_buffer(
        area,
        report.clone(),
        0,
        ContextViewMode::Turns,
    ));
    assert!(!without.contains("Episodes"), "{without}");

    report.episodes = vec![
        crate::context_view::EpisodeReport {
            seq: 1,
            title: "Fix resume flake".to_string(),
            status_label: "evicted".to_string(),
            close_reason_label: Some("title_change".to_string()),
            goal: "fix the flake".to_string(),
            card: String::new(),
            paths: Vec::new(),
            live_span_messages: None,
            evicted_tokens: Some(21_400),
            recall_count: 2,
            archived_messages: 14,
            completable: false,
            repaired: false,
        },
        crate::context_view::EpisodeReport {
            seq: 2,
            title: "Build exporter".to_string(),
            status_label: "active".to_string(),
            close_reason_label: None,
            goal: "build it".to_string(),
            card: String::new(),
            paths: Vec::new(),
            live_span_messages: Some(9),
            evicted_tokens: None,
            recall_count: 0,
            archived_messages: 0,
            completable: false,
            repaired: false,
        },
    ];
    let turns = buffer_text(&render_context_to_buffer(
        area,
        report.clone(),
        0,
        ContextViewMode::Turns,
    ));
    assert!(!turns.contains("Fix resume flake"), "{turns}");

    let text = buffer_text(&render_episodes_to_buffer(area, report, 0, 0));
    assert!(text.contains("Episodes"), "{text}");
    assert!(text.contains("evicted"), "{text}");
    assert!(text.contains("Fix resume flake"), "{text}");
    assert!(text.contains("title_change"), "{text}");
    assert!(text.contains("21400"), "{text}");
    assert!(text.contains("Archived messages 14"), "{text}");
    assert!(text.contains("Recall count      2"), "{text}");
}

#[test]
fn context_header_shows_cache_verdict_in_every_mode_and_keeps_extras_scoped() {
    let area = Rect::new(0, 0, 120, 44);
    let report = context_report_with_usage_turns();
    let render = |mode| buffer_text(&render_context_to_buffer(area, report.clone(), 0, mode));
    let ledger = render(ContextViewMode::Ledger);
    let wire = render(ContextViewMode::Wire);
    let turns = render(ContextViewMode::Turns);

    // The last turn read 29.8k of 42k (70%) after unexplained prefix churn —
    // the verdict is pinned to the header in every mode.
    for (mode, text) in [("ledger", &ledger), ("wire", &wire), ("turns", &turns)] {
        assert!(
            text.contains("cache partial (70."),
            "{mode} header should carry the cache verdict: {text}"
        );
    }
    // Drivers and legend are ledger-only; session totals live in Turns.
    assert!(!wire.contains("drivers "), "{wire}");
    assert!(!turns.contains("drivers "), "{turns}");
    for text in [&ledger, &wire, &turns] {
        assert!(
            !text.contains("session total"),
            "the old session-total header line should be gone: {text}"
        );
    }
    assert!(turns.contains("session  "), "{turns}");
}

#[test]
fn context_turns_expanded_row_shows_diagnosis_and_reconciliation() {
    let area = Rect::new(0, 0, 120, 44);
    let report = context_report_with_usage_turns();
    let collapsed = buffer_text(&render_context_to_buffer(
        area,
        report.clone(),
        0,
        ContextViewMode::Turns,
    ));
    assert!(
        !collapsed.contains("prefix hash"),
        "detail lines should be collapsed by default: {collapsed}"
    );

    let expanded = buffer_text(&render_context_turns_expanded_to_buffer(area, report, &[2]));
    assert!(
        expanded.contains("compaction #1 rewrote prefix"),
        "{expanded}"
    );
    assert!(expanded.contains("wrote 43k to cache"), "{expanded}");
    assert!(
        expanded.contains("est 41.8k (tiktoken/high confidence) vs actual 42k"),
        "{expanded}"
    );
    assert!(expanded.contains("prefix hash bbbb2222"), "{expanded}");
    assert!(expanded.contains("cacheable ~38k"), "{expanded}");
    assert!(expanded.contains("request 80.1 KiB request"), "{expanded}");
    assert!(expanded.contains("cache hint cache_control"), "{expanded}");
    assert!(
        expanded.contains("cache expected 91.0% vs read 0.0%"),
        "{expanded}"
    );
    assert!(expanded.contains("tools read, bash"), "{expanded}");
}

#[test]
fn context_wire_rows_render_cache_tags_and_plan_line() {
    use crate::provider::WireCacheHint;
    let area = Rect::new(0, 0, 120, 36);
    let mut report = context_report_with_wire_preview();
    report.cacheable_prefix_tokens = 38_000;
    report.volatile_tail_tokens = 4_200;
    {
        let sections = &mut report
            .payload_preview
            .as_mut()
            .expect("wire preview")
            .wire_sections;
        sections[0].cache = Some(WireCacheHint::CachedPrefix);
        sections[1].cache = Some(WireCacheHint::Breakpoint);
        sections[2].cache = Some(WireCacheHint::Volatile);
    }

    let text = buffer_text(&render_context_to_buffer(
        area,
        report,
        0,
        ContextViewMode::Wire,
    ));

    assert!(text.contains("▐ cached"), "{text}");
    assert!(text.contains("◆ cache-bp"), "{text}");
    assert!(text.contains("~ volatile"), "{text}");
    assert!(
        text.contains("cache plan  prefix ~38,000 tok · volatile tail ~4,200 tok · 1 breakpoints"),
        "{text}"
    );
}

#[test]
fn context_wire_mouse_hit_testing_counts_wrapped_rows() {
    let area = Rect::new(0, 0, 72, 32);
    let report = context_report_with_wire_preview();
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    let mut app = AppState::new("codex", "gpt-5".to_string(), ".".to_string(), None);
    app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
        report,
    )));
    app.inspector_mut().unwrap().state.view_mode = ContextViewMode::Wire;
    terminal
        .draw(|frame| {
            render(frame, area, &app);
        })
        .expect("context modal should render");
    let buffer = terminal.backend().buffer().clone();
    let system_row = (0..area.height)
        .find(|row| {
            let text = row_text(&buffer, *row);
            text.contains("System") && text.contains("$.system")
        })
        .expect("system wire row should be visible");

    let modal = modal_area(
        area,
        app.modal.as_ref().expect("context modal should be open"),
    );
    let content = context_body_regions(&app, modal).body;
    let click_column = content.x.saturating_add(2);

    assert_eq!(
        context_row_index_at(&app, area, click_column, system_row),
        Some(1),
        "clicking the visible + on System should target the System wire row"
    );
}

#[test]
fn context_click_inside_the_shell_body_resolves_to_the_row_the_shell_drew() {
    let area = Rect::new(0, 0, 90, 30);
    let report = context_report_with_rows(3);
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    let mut app = AppState::new("codex", "gpt-5".to_string(), ".".to_string(), None);
    app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
        report,
    )));
    app.inspector_mut().unwrap().state.view_mode = ContextViewMode::Ledger;
    terminal
        .draw(|frame| {
            render(frame, area, &app);
        })
        .expect("context modal should render");
    let buffer = terminal.backend().buffer().clone();

    let modal = modal_area(
        area,
        app.modal.as_ref().expect("context modal should be open"),
    );
    let body = context_body_regions(&app, modal).body;
    let drawn_row = (body.y..body.bottom())
        .find(|row| row_text(&buffer, *row).contains("Message 1"))
        .expect("the second ledger row is drawn inside the shell body");
    let click_column = body.x.saturating_add(2);

    assert_eq!(
        context_row_index_at(&app, area, click_column, drawn_row),
        Some(1),
        "a click inside the shell body resolves to the row drawn on that line"
    );
    // The pinned hint row sits below the body, so it is not a row target.
    let hint_row = body.bottom().saturating_add(1);
    if hint_row < modal.bottom() {
        assert_eq!(
            context_row_index_at(&app, area, click_column, hint_row),
            None,
            "the hint footer is not part of the body"
        );
    }
}

#[test]
fn tool_detail_summarizes_json_arguments_as_key_value_rows() {
    let area = Rect::new(0, 0, 100, 24);
    let arguments =
        r#"{"todos":[{"content":"Spawn three sleep 5 tasks in parallel","status":"completed"}]}"#;
    let buffer = render_tool_detail_with_arguments_to_buffer(area, arguments, "done", 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("todos"));
    assert!(text.contains("1 todo"));
    assert!(text.contains("Spawn three sleep 5 tasks in parallel"));
    assert!(text.contains("completed"));
    assert!(!text.contains(r#""todos""#), "raw JSON key leaked: {text}");
    assert!(!text.contains('{'), "raw JSON object leaked: {text}");
}

#[test]
fn tool_detail_summarizes_json_array_arguments_without_dumping_json() {
    let area = Rect::new(0, 0, 100, 24);
    let arguments = r#"[{"content":"Spawn three sleep 5 tasks in parallel","status":"completed"}]"#;
    let buffer = render_tool_detail_with_arguments_to_buffer(area, arguments, "done", 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("items"));
    assert!(text.contains("1 item"));
    assert!(text.contains("content, status"));
    assert!(!text.contains("│ ["), "array JSON leaked: {text}");
    assert!(!text.contains('{'), "raw JSON object leaked: {text}");
}

#[test]
fn terminal_output_frame_keeps_last_line_reachable() {
    use crate::tui::event::ToolTab;
    for (height, tab, framed) in [
        (22, ToolTab::Results, true),
        (10, ToolTab::Results, false),
        (22, ToolTab::Raw, false),
    ] {
        let output = format!("{}last line", "wide 界 output\n".repeat(40));
        let buffer = render_tool_detail_activity_to_buffer(
            Rect::new(0, 0, 68, height),
            "bash",
            r#"{"command":"ls"}"#,
            &output,
            tab,
            u16::MAX,
        );
        let text = buffer_text(&buffer);
        assert_eq!(text.contains("╭ Terminal "), framed, "{text}");
        assert!(text.contains("last line"), "{text}");
    }
}

#[test]
fn command_execution_time_in_tool_details_ignores_legacy_waits() {
    for measured in [Some(207), None] {
        let mut app = crate::tui::test_utils::app();
        let tool = crate::tui::test_utils::timed_command(5_000, measured);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::ToolDetail {
                tool_id: tool.id.clone(),
            },
        ));
        app.transcript.push(TranscriptItem::ToolActivity(tool));
        let text = buffer_text(&render_app_to_buffer(Rect::new(0, 0, 100, 24), &app));
        assert!(text.contains("Tool: bash"), "{text}");
        assert_eq!(text.contains("207 ms"), measured.is_some(), "{text}");
        assert!(!text.contains("11.8"), "{text}");
    }
}

#[test]
fn bash_tool_detail_summarizes_command_arguments() {
    let area = Rect::new(0, 0, 100, 24);
    let arguments = serde_json::json!({
        "command": "cargo test --locked",
        "timeout_secs": 120,
        "run_in_background": true
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "bash",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(text.contains("command"));
    assert!(text.contains("cargo test --locked"));
    assert!(text.contains("timeout"));
    assert!(text.contains("120"));
    assert!(text.contains("background"));
    assert!(text.contains("true"));
    assert!(
        !text.contains(r#""command""#),
        "raw JSON key leaked: {text}"
    );
    assert!(!text.contains('{'), "raw JSON object leaked: {text}");
}

#[test]
fn question_tool_detail_summarizes_options() {
    let area = Rect::new(0, 0, 110, 24);
    let arguments = serde_json::json!({
        "question": "Which path should we use?",
        "options": [
            {"label": "Primary", "description": "Use the main implementation path"},
            {"label": "Fallback", "description": "Use the fallback implementation path"}
        ],
        "multi_select": false
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "question",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(text.contains("question"));
    assert!(text.contains("Which path should we use?"));
    assert!(text.contains("options"));
    assert!(text.contains("2 options: Primary, Fallback"));
    assert!(text.contains("multi select"));
    assert!(
        !text.contains(r#""options""#),
        "raw JSON key leaked: {text}"
    );
    assert!(!text.contains('{'), "raw JSON object leaked: {text}");
}

#[test]
fn plan_tool_detail_summarizes_patch_arguments() {
    let area = Rect::new(0, 0, 110, 24);
    let arguments = serde_json::json!({
        "heading": "Implementation",
        "operation": "replace_text",
        "old_text": "old plan text",
        "new_text": "new plan text"
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "plan_patch_section",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(text.contains("heading"));
    assert!(text.contains("Implementation"));
    assert!(text.contains("operation"));
    assert!(text.contains("replace_text"));
    assert!(text.contains("old text"));
    assert!(text.contains("new plan text"));
    assert!(
        !text.contains(r#""heading""#),
        "raw JSON key leaked: {text}"
    );
    assert!(!text.contains('{'), "raw JSON object leaked: {text}");
}

#[test]
fn write_tool_detail_summarizes_arguments_without_content_json() {
    let area = Rect::new(0, 0, 100, 24);
    let arguments = serde_json::json!({
        "path": "src/main.rs",
        "content": "secret\npayload\n"
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "write",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(text.contains("src/main.rs"));
    assert!(text.contains("write"));
    assert!(text.contains("15 bytes, 2 lines"));
    assert!(text.contains("new"));
    assert!(text.contains("\"secret payload\""));
    assert!(!text.contains("\"content\""), "raw JSON key leaked: {text}");
    assert!(!text.contains('{'), "raw JSON object leaked: {text}");
}

#[test]
fn edit_tool_detail_summarizes_replacement_arguments() {
    let area = Rect::new(0, 0, 100, 24);
    let old = "this old parameter value is intentionally long enough to truncate in the modal";
    let new = "this new parameter value is also intentionally long enough to truncate cleanly";
    let arguments = serde_json::json!({
        "path": "src/lib.rs",
        "old_string": old,
        "new_string": new,
        "replace_all": true
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "edit",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(text.contains("src/lib.rs"));
    assert!(text.contains("replace all"));
    assert!(text.contains("..."));
    assert!(
        !text.contains("\"old_string\""),
        "raw JSON key leaked: {text}"
    );
    assert!(
        !text.contains("\"new_string\""),
        "raw JSON key leaked: {text}"
    );
    assert!(!text.contains(old), "full old_string leaked: {text}");
    assert!(!text.contains(new), "full new_string leaked: {text}");
}

#[test]
fn edit_tool_detail_summarizes_multi_region_arguments() {
    let area = Rect::new(0, 0, 120, 24);
    let old = "this old multi-region parameter value is intentionally long enough to truncate";
    let new = "this new multi-region parameter value is also intentionally long enough to truncate";
    let arguments = serde_json::json!({
        "path": "src/lib.rs",
        "edits": [
            {"old_string": old, "new_string": new},
            {"old_string": "alpha", "new_string": "beta", "replace_all": true}
        ]
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "edit",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(text.contains("src/lib.rs"));
    assert!(text.contains("2 edits"));
    assert!(text.contains("old #1"));
    assert!(text.contains("new #1"));
    assert!(text.contains("old #2 (all)"));
    assert!(text.contains("new #2"));
    assert!(text.contains("alpha"));
    assert!(text.contains("beta"));
    assert!(text.contains("..."));
    assert!(
        !text.contains("1 more edit"),
        "multi-edit should render every region: {text}"
    );
    assert!(!text.contains("\"edits\""), "raw JSON key leaked: {text}");
    assert!(
        !text.contains("\"old_string\""),
        "raw JSON key leaked: {text}"
    );
    assert!(!text.contains(old), "full old_string leaked: {text}");
    assert!(!text.contains(new), "full new_string leaked: {text}");
}

#[test]
fn edit_argument_summary_names_create_and_delete_variants() {
    let create = edit_argument_lines(
        &serde_json::json!({
            "path": "created.txt",
            "old_string": "",
            "new_string": "created content"
        })
        .to_string(),
    )
    .expect("create args should summarize");
    let delete = edit_argument_lines(
        &serde_json::json!({
            "path": "deleted.txt",
            "old_string": "remove me",
            "new_string": ""
        })
        .to_string(),
    )
    .expect("delete args should summarize");

    let create_text = rendered_lines_text(&create);
    let delete_text = rendered_lines_text(&delete);
    assert!(create_text.contains("create"), "got: {create_text}");
    assert!(
        create_text.contains("created content"),
        "got: {create_text}"
    );
    assert!(delete_text.contains("delete"), "got: {delete_text}");
    assert!(delete_text.contains("remove me"), "got: {delete_text}");
}

#[test]
fn task_results_use_the_recorded_update_and_keep_exceptional_receipts() {
    let args = r#"{"todos":[{"status":"completed","content":"Built"},{"status":"pending","content":"Check"},{"status":"cancelled","content":"Skip"},{"status":"in_progress","content":" Test "}]}"#;
    let mut activity = ToolActivity::new(
        "one".into(),
        "todo_write".into(),
        args.into(),
        std::time::Instant::now(),
    );
    let receipt = "Todo list updated:\n- [Completed] Built\n- [Pending] Check\n- [Cancelled] Skip\n- [InProgress] Test";
    activity.status = ToolStatus::Succeeded;
    activity.result = Some(receipt.into());
    let render = |tool: &ToolActivity| {
        rendered_lines_text(&tool_detail_lines(
            tool,
            None,
            42,
            std::path::Path::new("."),
        ))
    };
    let view = render(&activity);
    let groups = [
        "Active · 1",
        "Pending · 1",
        "Completed · 1",
        "Cancelled · 1",
    ];
    let positions = groups.map(|heading| view.find(heading).unwrap());
    assert!(positions.is_sorted());
    for name in ["Built", "Check", "Skip", "Test"] {
        assert_eq!(view.matches(name).count(), 1);
    }
    for raw in [
        format!("{receipt}\n\nNote: dropped 1 unfinished item"),
        receipt.replace("Built", "Different"),
        "Todo list unchanged".into(),
    ] {
        activity.result = Some(raw.clone());
        let view = render(&activity);
        assert!(view.contains(raw.lines().last().unwrap()), "{view}");
        assert!(!view.contains("Active · 1"));
    }
    activity.result = Some(receipt.into());
    activity.status = ToolStatus::Failed;
    assert!(render(&activity).contains("Todo list updated"));
}

#[test]
fn tool_detail_caps_rendered_diff_rows() {
    let now = std::time::Instant::now();
    let new = (1..=200)
        .map(|line| format!("new-{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let activity = ToolActivity {
        id: "call-1".to_string(),
        name: "write".to_string(),
        arguments: serde_json::json!({
            "path": "large.txt",
            "content": new
        })
        .to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some("done".to_string()),
        diff: Some(Box::new(crate::diff::build_file_diff(
            "large.txt".to_string(),
            None,
            &(1..=200)
                .map(|line| format!("new-{line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ))),
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let text = rendered_lines_text(&tool_detail_lines(
        &activity,
        None,
        80,
        std::path::Path::new("/project"),
    ));

    assert!(
        text.contains("more"),
        "hidden-row note should render: {text}"
    );
    assert!(
        !text.contains("new-200"),
        "tool detail should not render the entire diff"
    );
}

#[test]
fn edit_detail_does_not_repeat_the_diff_in_the_result() {
    let now = std::time::Instant::now();
    let mut activity = ToolActivity {
        id: "call-1".to_string(),
        name: "edit".to_string(),
        arguments: r#"{"path":"src/lib.rs"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some(format!(
            "File edited successfully: /project/src/lib.rs\nLines added: 1, Lines removed: 1\n\n{}\n  2: unique-excerpt-line",
            crate::tool::POST_EDIT_EXCERPT_HEADING
        )),
        diff: Some(Box::new(crate::diff::build_file_diff(
            "/project/src/lib.rs".to_string(),
            Some("old\n"),
            "new\n",
        ))),
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let text = rendered_lines_text(&tool_detail_lines(
        &activity,
        None,
        100,
        std::path::Path::new("/project"),
    ));
    assert!(!text.contains("File edited successfully"), "{text}");
    assert!(
        text.contains("modified src/lib.rs") && !text.contains("/project/"),
        "{text}"
    );
    assert_eq!(text.matches("+1 -1").count(), 1);
    activity.result = Some("File edited successfully: src/lib.rs\nAdditional diagnostic".into());
    let warning = rendered_lines_text(&tool_detail_lines(
        &activity,
        None,
        100,
        std::path::Path::new("/project"),
    ));
    assert!(warning.contains("Additional diagnostic"));
    assert!(
        !text.contains("changed regions") && !text.contains("unique-excerpt-line"),
        "the excerpt duplicates the diff: {text}"
    );
}

#[test]
fn tool_detail_preserves_raw_result_line_breaks() {
    let area = Rect::new(0, 0, 80, 18);
    let buffer = render_tool_detail_to_buffer(area, "1: first line\n2: second line\n", 0);
    let rows = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>();
    let first = rows
        .iter()
        .position(|row| row.contains("1: first line"))
        .expect("first read output line should render");
    let second = rows
        .iter()
        .position(|row| row.contains("2: second line"))
        .expect("second read output line should render");

    assert!(
        first < second,
        "read output lines should stay on separate rows: {rows:?}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("1: first line") && row.contains("2: second line")),
        "tool detail must not collapse result newlines into one row: {rows:?}"
    );
}

#[test]
fn ten_char_argument_label_keeps_space_before_value() {
    let area = Rect::new(0, 0, 100, 24);
    let arguments = serde_json::json!({
        "command": "sleep 5",
        "run_in_background": true
    })
    .to_string();
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "bash",
        &arguments,
        "done",
        crate::tui::event::ToolTab::Command,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(
        !text.contains("backgroundtrue"),
        "a 10-char label must not fuse with its value: {text}"
    );
    assert!(text.contains("background true"), "got: {text}");
}

#[test]
fn tool_detail_extracts_authorization_into_its_own_section() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-1".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some(
            "[authorization] allow · high · network,code-execution · built-in-default · \
             autonomy=ask · sandbox=none:off,network:allow · delegated tools retain their own effect gates\n\n\
             test result: ok"
                .to_string(),
        ),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let text = rendered_lines_text(&tool_detail_lines(
        &activity,
        None,
        100,
        std::path::Path::new("/project"),
    ));

    let result = text;
    let text = rendered_lines_text(&access_lines(&activity));
    assert!(text.contains("authorization"), "{text}");
    assert!(
        text.contains("allow  high risk  · network, code-execution"),
        "{text}"
    );
    assert!(text.contains("rule built-in-default"), "{text}");
    assert!(
        text.contains("autonomy=ask") || text.contains("ask"),
        "{text}"
    );
    assert!(text.contains("sandbox none:off,network:allow"), "{text}");
    assert!(text.contains("delegated tools retain"), "{text}");
    assert!(result.contains("test result: ok"), "{result}");
    assert!(!result.contains("authorization") && !result.contains("high risk"));
    assert!(!text.contains("test result: ok") && !text.contains("[authorization]"));
}

#[test]
fn agent_tool_detail_sections_subagent_report() {
    let now = std::time::Instant::now();
    let result = "[authorization] allow · high · network,code-execution · built-in-default · \
                  autonomy=ask · sandbox=none:off,network:allow · delegated tools retain their own effect gates\n\n\
                  sub-2 succeeded as 'review'\n\n\
                  ID: sub-2\n\
                  Agent: review\n\
                  Mode: background\n\
                  Model: codex:openai/gpt-5.6-terra\n\
                  Launch group: group-1\n\
                  Status: succeeded\n\
                  Elapsed: 27s\n\n\
                  Prompt:\n\
                  Review uncommitted changes limited to eval files.\n\n\
                  Activity:\n\
                  ▸ git {\"op\":\"diff\"} ↳ ok\n\
                  ▸ git {\"op\":\"diff\",\"path\":\"eval/README.md\"} ↳ ok\n\n\
                  Result:\n\
                  No substantive findings.";
    let activity = ToolActivity {
        id: "call-1".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"review","background":true}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some(result.to_string()),
        diff: None,
        started_at: now,
        finished_at: Some(now),
        timing: Default::default(),
    };

    let lines = tool_detail_lines(&activity, None, 100, std::path::Path::new("/project"));
    let text = rendered_lines_text(&lines);

    // Every report part lands in its own section, in reading order.
    let order = ["subagent response", "subagent run", "prompt", "activity"];
    let mut last = 0;
    for section in order {
        let at = text.find(section).unwrap_or_else(|| {
            panic!("section {section} missing: {text}");
        });
        assert!(at >= last, "section {section} out of order: {text}");
        last = at;
    }

    // Run metadata renders as one kv row per field, not one soft-wrapped
    // paragraph.
    assert!(text.contains("id         sub-2"), "{text}");
    assert!(
        text.contains("model      codex:openai/gpt-5.6-terra"),
        "{text}"
    );
    assert!(text.contains("status     succeeded"), "{text}");
    assert!(text.contains("elapsed    27s"), "{text}");
    let model_row = lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .find(|row| row.contains("codex:openai/gpt-5.6-terra"))
        .expect("model row");
    assert!(
        !model_row.contains("succeeded"),
        "meta fields must not share a row: {model_row}"
    );

    // The redundant headline is dropped in favor of the structured run rows.
    assert!(!text.contains("succeeded as"), "{text}");
    // Activity entries stay one per line.
    assert!(text.contains("▸ git {\"op\":\"diff\"} ↳ ok"), "{text}");
    // The final response renders under its own header.
    assert!(text.contains("No substantive findings."), "{text}");
}

#[test]
fn agent_tool_detail_shows_adopted_subagent_model_while_running() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-1".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"research"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: None,
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
    };

    let text = rendered_lines_text(&tool_detail_lines(
        &activity,
        Some("openrouter:z-ai/glm-4.7"),
        100,
        std::path::Path::new(""),
    ));

    // The row must carry the subagent run's own model — a running call has no
    // completion report yet, and the parent turn's model must never stand in.
    assert!(
        text.contains("model      openrouter:z-ai/glm-4.7"),
        "{text}"
    );
}

#[test]
fn tool_detail_has_no_model_row_without_a_subagent_run() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-1".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: None,
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
    };

    let text = rendered_lines_text(&tool_detail_lines(
        &activity,
        None,
        100,
        std::path::Path::new("/project"),
    ));

    assert!(
        !text.contains("model"),
        "a plain tool call must not claim a model: {text}"
    );
}

#[test]
fn agent_tool_detail_shows_placeholder_while_subagent_runs() {
    let now = std::time::Instant::now();
    let activity = ToolActivity {
        id: "call-1".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"review"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: Some("[authorization] allow · high · network · built-in-default".to_string()),
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
    };

    let text = rendered_lines_text(&tool_detail_lines(
        &activity,
        None,
        100,
        std::path::Path::new("/project"),
    ));

    assert!(!text.contains("authorization"), "{text}");
    assert!(
        text.contains("subagent still running"),
        "an authorization-only result must still show the running placeholder: {text}"
    );
}

#[test]
fn agent_tool_detail_renders_markdown_result() {
    let area = Rect::new(0, 0, 96, 24);
    let result = "# Agent Report\n\n- Read `src/bootstrap.rs`\n- Mapped provider flow";
    let buffer = render_tool_detail_activity_to_buffer(
        area,
        "agent",
        r#"{"prompt":"map"}"#,
        result,
        crate::tui::event::ToolTab::Results,
        0,
    );
    let text = buffer_text(&buffer);

    assert!(
        text.contains("subagent response"),
        "result label missing: {text}"
    );
    assert!(text.contains("Agent Report"), "heading missing: {text}");
    assert!(text.contains("Read"), "list item missing: {text}");
    assert!(
        text.contains("src/bootstrap.rs"),
        "inline code text missing: {text}"
    );
    assert!(
        !text.contains("# Agent Report"),
        "agent result should not render raw Markdown heading markers: {text}"
    );
}

#[test]
fn tool_detail_scroll_changes_visible_result_rows() {
    let area = Rect::new(0, 0, 70, 12);
    let result = (1..=30)
        .map(|line| format!("{line}: {}", "abcdefghij ".repeat(8)))
        .collect::<Vec<_>>()
        .join("\n");

    let top = render_tool_detail_to_buffer(area, &result, 0);
    let scrolled = render_tool_detail_to_buffer(area, &result, 8);

    let mut diffs = 0;
    for y in 0..area.height {
        if row_text(&top, y) != row_text(&scrolled, y) {
            diffs += 1;
        }
    }
    assert!(
        diffs > 0,
        "scrolling tool detail should change visible result rows"
    );
}

#[test]
fn permission_prompt_keeps_a_worker_file_change_visible_on_narrow_terminals() {
    let request = concat!(
        "write: \"output.txt\" [workspace-write]\n\n[Diff preview] +1 -0\n",
        "diff --bonsai created output.txt\n--- /dev/null\n+++ output.txt\n",
        "@@ -0 +1 @@\n+output-ready",
    );
    let approval = |command| {
        app_with_modal(ModalKind::Detail(DetailModal::PermissionPrompt {
            scope: crate::interaction::ApprovalScope::Files,
            request_id: 7,
            origin: Some("task 'output', subagent batch (sub-3)".into()),
            command,
        }))
    };
    for width in [40, 49] {
        let area = Rect::new(0, 0, width, 22);
        let app = approval(request.to_owned());
        let text = buffer_text(&render_full_modal(area, &app));
        for marker in [
            "Allow this file change?",
            "from task 'output'",
            "(sub-3)",
            "S, P and N cover only these",
            "write: \"output.txt\"",
            "[workspace-write]",
            "+output-ready",
            "A/Enter once",
            "D/Esc deny",
            "S allow for this session",
            "P always allow in this project",
            "N always deny in this project",
        ] {
            assert!(
                text.contains(marker),
                "missing {marker} at {width}:\n{text}"
            );
        }
        assert_eq!(max_modal_scroll(&app, area), Some(0));

        let mut long = approval(format!("{request}{}\n+last", "\n+another".repeat(80)));
        let limit = max_modal_scroll(&long, area).unwrap();
        assert!(limit > 0);
        long.modal_ui.modal_scroll = limit;
        let end = buffer_text(&render_full_modal(area, &long));
        for marker in ["from task 'output'", "+last", "D/Esc deny", "N always deny"] {
            assert!(end.contains(marker), "missing {marker} at {width}:\n{end}");
        }
    }
}

#[test]
fn deny_and_explain_keeps_one_line_and_the_action_visible_on_small_terminals() {
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = app_with_modal(ModalKind::Detail(DetailModal::PermissionPrompt {
        request_id: 7,
        origin: None,
        scope: crate::interaction::ApprovalScope::Files,
        command: "write: draft.txt\n+draft".into(),
    }));
    let area = Rect::new(0, 0, 40, 10);
    let before = buffer_text(&render_full_modal(area, &app));
    for hint in [
        "A/Enter once",
        "D/Esc deny",
        "E say why",
        "S session",
        "P project",
        "N never",
    ] {
        assert!(before.contains(hint), "missing {hint}: {before}");
    }

    for ch in "eShow the complete patch instead of editing café".chars() {
        let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
        let KeyIntent::Action(action) = map_key(key, &app) else {
            panic!("missing editor action for {ch}");
        };
        app.reduce(action);
    }
    for size in [area, Rect::new(0, 0, 120, 34)] {
        let text = buffer_text(&render_full_modal(size, &app));
        for marker in [
            "Deny and explain",
            "draft.txt",
            "editing café▏",
            "Enter deny and send",
            "Esc back",
        ] {
            assert!(text.contains(marker), "missing {marker}: {text}");
        }
        assert!(!text.contains("A/Enter once"), "{text}");
    }
}

#[test]
fn permission_prompt_pages_follow_the_visible_body_on_resize() {
    use crate::tui::event::{
        AppAction, PendingConfirmation, PromptDecision, PromptFamily, ScrollAction,
    };
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = app_with_modal(ModalKind::Detail(DetailModal::PermissionPrompt {
        request_id: 7,
        origin: None,
        scope: crate::interaction::ApprovalScope::ExactCommand,
        command: (0..100)
            .map(|row| format!("row-{row:03}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }));
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for (width, height) in [(120, 65), (40, 10), (80, 24)] {
        let area = Rect::new(0, 0, width, height);
        let first = buffer_text(&render_full_modal(area, &app));
        let body = app.modal_ui.modal_body_rect.get().unwrap();
        let stride = body.height.saturating_sub(1).max(1);
        assert!(
            first.contains("row-000") && first.contains("D/Esc deny"),
            "{first}"
        );
        for (code, expected) in [(KeyCode::PageDown, stride), (KeyCode::PageUp, 0)] {
            let KeyIntent::Action(action @ AppAction::Scroll(ScrollAction::ScrollModal(_))) =
                map_key(key(code), &app)
            else {
                panic!("expected scroll for {code:?}");
            };
            app.reduce(action);
            assert_eq!(app.modal_ui.modal_scroll, expected, "{width}x{height}");
            let page = buffer_text(&render_full_modal(area, &app));
            assert!(page.contains(&format!("row-{expected:03}")), "{page}");
            assert!(page.contains("D/Esc deny"), "{page}");
        }
    }

    app.modal_ui.confirmation = Some(PendingConfirmation::Project {
        family: PromptFamily::Permission,
        decision: PromptDecision::AllowProject,
        request: 7,
    });
    let text = buffer_text(&render_full_modal(Rect::new(0, 0, 120, 65), &app));
    let height = app.modal_ui.modal_body_rect.get().unwrap().height;
    assert!(text.contains("Y save project allow rule") && text.contains("Esc back"));
    assert!(matches!(
        map_key(key(KeyCode::PageDown), &app),
        KeyIntent::Action(AppAction::Scroll(ScrollAction::ScrollModal(n))) if n == height as i16 - 1
    ));
    for code in [KeyCode::Enter, KeyCode::Home, KeyCode::End] {
        assert!(matches!(map_key(key(code), &app), KeyIntent::Noop));
    }
}

#[test]
fn permission_prompt_pages_hint_uses_only_spare_footer_space() {
    let long = "command ".repeat(1200);
    for (width, command, show) in [
        (120, long.as_str(), true),
        (120, "pwd", false),
        (40, long.as_str(), false),
    ] {
        let area = Rect::new(0, 0, width, 16);
        let mut app = app_with_modal(ModalKind::Detail(DetailModal::PermissionPrompt {
            request_id: 7,
            origin: None,
            scope: crate::interaction::ApprovalScope::Once,
            command: command.into(),
        }));
        let limit = max_modal_scroll(&app, area).unwrap();
        assert_eq!(limit > 0, command == long);
        for offset in [0, limit] {
            app.modal_ui.modal_scroll = offset;
            let frame = render_full_modal(area, &app);
            let text = buffer_text(&frame);
            let footer = text
                .lines()
                .find(|line| line.contains("A/Enter once"))
                .unwrap();
            assert!(footer.contains("D/Esc deny"), "{text}");
            assert_eq!(text.contains("PgUp/PgDn"), show, "{text}");
            assert_eq!(footer.contains("PgUp/PgDn scroll"), show, "{text}");
        }
    }
}

#[test]
fn permission_prompt_scrolls_long_command() {
    let area = Rect::new(0, 0, 60, 12);
    let long_command = "echo ".to_string() + &"abcdefghij ".repeat(40);

    let unscrolled = render_to_buffer(area, &long_command, 0);
    let scrolled = render_to_buffer(area, &long_command, 5);

    // At least one row should differ between the two renders, proving the
    // scroll actually changes what's visible in the body.
    let mut diffs = 0;
    for y in 0..area.height {
        if row_text(&unscrolled, y) != row_text(&scrolled, y) {
            diffs += 1;
        }
    }
    assert!(
        diffs > 0,
        "scrolling the body should change what the user sees in the body"
    );
}

#[test]
fn question_prompt_scroll_changes_visible_options() {
    let area = Rect::new(0, 0, 60, 12);
    let top = render_question_to_buffer(area, 0);
    let scrolled = render_question_to_buffer(area, u16::MAX);
    let top_text = (0..area.height)
        .map(|y| row_text(&top, y))
        .collect::<Vec<_>>()
        .join("\n");
    let scrolled_text = (0..area.height)
        .map(|y| row_text(&scrolled, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(top_text.contains("Option 0"));
    assert!(!top_text.contains("Option 8"));
    // The last options are only reachable by scrolling, and the first ones are
    // gone once they are. Which indices land on the fold is the body height's
    // business (the shell reserves a header gap), so assert the reveal itself.
    assert!(!scrolled_text.contains("Option 0"));
    assert!(
        (1..12).any(|index| scrolled_text.contains(&format!("Option {index}"))
            && !top_text.contains(&format!("Option {index}"))),
        "scrolling must reveal options below the fold",
    );
}

#[test]
fn question_prompt_last_option_visible_at_max_scroll() {
    // With the cursor on the last option, rendering at the metric's reported
    // max scroll must reveal it — the class of clamp bug the shared body
    // builder makes unrepresentable.
    let area = Rect::new(0, 0, 60, 12);
    let options = (0..12)
        .map(|index| crate::interaction::QuestionOption {
            label: format!("Option {index} has a label that wraps in narrow modals"),
            description: format!("Description {index} wraps as well"),
            preselected: false,
        })
        .collect::<Vec<_>>();
    let selected = vec![false; options.len()];
    let last = options.len() - 1;
    let metrics = question_prompt_metrics(area, "Pick one", None, &options, false, last);

    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    terminal
        .draw(|frame| {
            render_question_prompt(
                frame,
                area,
                QuestionPromptView {
                    prompt: "Pick one",
                    header: Some("Question header"),
                    origin: None,
                    options: &options,
                    multiple: false,
                    cursor: last,
                    selected: &selected,
                    typed: false,
                    mode: &crate::tui::event::QuestionMode::Fixed,
                    answer: ("", ""),
                },
                metrics.max_scroll,
            );
        })
        .expect("question prompt should render");
    let text = buffer_text(&terminal.backend().buffer().clone());
    assert!(
        text.contains("Option 11"),
        "last option should be visible at max scroll:\n{text}"
    );
}

#[test]
fn question_prompt_height_tracks_the_option_count() {
    let area = Rect::new(0, 0, 100, 30);
    let options = |count: usize| {
        (0..count)
            .map(|index| crate::interaction::QuestionOption {
                label: format!("Option {index}"),
                description: "A short description".to_string(),
                preselected: false,
            })
            .collect::<Vec<_>>()
    };
    let three = question_prompt_area(area, "Pick one", None, &options(3), false);
    let twelve = question_prompt_area(area, "Pick one", None, &options(12), false);
    assert!(
        three.height < twelve.height,
        "the popup grows with the option count"
    );
    let fitted = question_prompt_metrics(three, "Pick one", None, &options(3), false, 0);
    assert_eq!(
        fitted.max_scroll, 0,
        "three options fit without scrolling (body {})",
        fitted.body_height
    );
    let capped = question_prompt_metrics(twelve, "Pick one", None, &options(12), false, 11);
    assert!(
        capped.max_scroll > 0,
        "twelve options hit the tier cap and scroll instead"
    );
}

#[test]
fn start_plan_choice_explains_itself_and_pins_its_hints() {
    let area = Rect::new(0, 0, 80, 24);
    let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    app.modal = Some(ModalKind::Picker(
        crate::tui::event::PickerModal::StartPlanChoice {
            modes: StartPlanMode::ALL,
            cursor: 1,
        },
    ));
    let buffer = render_full_modal(area, &app);
    let text = buffer_text(&buffer);
    assert!(
        text.contains("The plan canvas is ready to implement."),
        "{text}"
    );
    assert!(text.contains("How should it be carried out?"), "{text}");
    for mode in StartPlanMode::ALL {
        assert!(text.contains(mode.label()), "{text}");
    }
    assert!(text.contains("Enter") && text.contains("start"), "{text}");
}

#[test]
fn question_prompt_metrics_uses_the_drawn_header_geometry() {
    let area = Rect::new(0, 0, 60, 12);
    let options = (0..6)
        .map(|index| crate::interaction::QuestionOption {
            label: format!("Option {index}"),
            description: format!("Description {index}"),
            preselected: false,
        })
        .collect::<Vec<_>>();

    // The measured body is the drawn body, whatever the header holds.
    for origin in [None, Some("subagent explore (sub-1)")] {
        let metrics = question_prompt_metrics(area, "Pick one", origin, &options, false, 0);
        let header = question_prompt_header_lines("Pick one", origin, false);
        let footer = question_prompt_footer_lines(&options, false, false);
        let body = split_scrollable_modal_lines(area, &header, &footer).body;
        assert_eq!(metrics.body_height, body.height, "origin {origin:?}");
    }

    // An origin that wraps past the frame costs a header row, not body rows.
    let short = question_prompt_metrics(area, "Pick one", Some("sub-1"), &options, false, 0);
    let long = question_prompt_metrics(
        area,
        "Pick one",
        Some("subagent explore with a deliberately long origin that wraps past the frame"),
        &options,
        false,
        0,
    );
    assert!(
        long.body_height < short.body_height,
        "a wrapped origin should shorten the body by a row"
    );
}

#[test]
fn permission_prompt_terminal_size_matrix_keeps_footer_and_tail_reachable() {
    for (width, height) in [(40, 10), (60, 12), (80, 24), (120, 40)] {
        let area = Rect::new(0, 0, width, height);
        let command = format!("cargo test {} TAIL-MARKER", "--workspace ".repeat(48));
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 1,
                command,
                origin: Some("subagent explore with a deliberately long origin".to_string()),
            },
        ));
        let modal = modal_area(area, app.modal.as_ref().expect("modal"));
        assert!(modal.width <= area.width && modal.height <= area.height);
        assert!(modal.width >= MIN_MODAL_WIDTH.min(area.width));
        assert!(modal.height >= MIN_MODAL_HEIGHT.min(area.height));

        // The narrow sizes cannot show a 600-character command, so the clamp has to
        // carry its tail; a roomy terminal measures enough height to fit it and then
        // scrolling to the clamp is a no-op. Either way the tail and the footer must
        // be on screen after scrolling.
        let max_scroll = max_modal_scroll(&app, area).expect("permission scroll metrics");
        if width <= 60 {
            assert!(max_scroll > 0, "{width}x{height} should still clamp");
        }
        app.modal_ui.modal_scroll = max_scroll;
        let buffer = render_full_modal(area, &app);
        let text = buffer_text(&buffer);
        assert!(text.contains("Permission"), "{width}x{height}:\n{text}");
        assert!(text.contains("RKER"), "{width}x{height}:\n{text}");
        assert!(
            text.contains("D/Esc") && text.contains("deny"),
            "{width}x{height}:\n{text}"
        );
    }
}

#[test]
fn question_prompt_terminal_size_matrix_keeps_selection_and_footer_visible() {
    for (width, height) in [(40, 10), (60, 12), (80, 24), (120, 40)] {
        let area = Rect::new(0, 0, width, height);
        let prompt = "Choose the safest next action after reviewing all available evidence";
        let options = (0..20)
            .map(|index| crate::interaction::QuestionOption {
                label: format!("Option {index}"),
                description: String::new(),
                preselected: false,
            })
            .collect::<Vec<_>>();
        let last = options.len() - 1;
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id: 1,
                prompt: prompt.to_string(),
                header: Some("Matrix question".to_string()),
                options,
                multiple: false,
                origin: Some("subagent explore with a deliberately long origin".to_string()),
                cursor: last,
                selected: vec![false; 20],
            },
        ));
        let modal = modal_area(area, app.modal.as_ref().expect("modal"));
        assert!(modal.width <= area.width && modal.height <= area.height);
        assert!(modal.width >= MIN_MODAL_WIDTH.min(area.width));
        assert!(modal.height >= MIN_MODAL_HEIGHT.min(area.height));
        let max_scroll = max_modal_scroll(&app, area).expect("question scroll metrics");
        assert!(max_scroll > 0, "{width}x{height} should scroll");
        app.modal_ui.modal_scroll = max_scroll;

        let buffer = render_full_modal(area, &app);
        let text = buffer_text(&buffer);
        assert!(
            text.contains("Matrix question"),
            "{width}x{height}:\n{text}"
        );
        assert!(text.contains("> Option 19"), "{width}x{height}:\n{text}");
        assert!(
            text.contains("Esc") && text.contains("cancel"),
            "{width}x{height}:\n{text}"
        );
    }
}

fn render_full_modal(area: Rect, app: &AppState) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    terminal
        .draw(|frame| render(frame, area, app))
        .expect("modal should render");
    terminal.backend().buffer().clone()
}

#[test]
fn a_question_without_options_shows_a_field_and_its_keys() {
    let area = Rect::new(0, 0, 80, 24);
    let mut app = app_with_modal(ModalKind::Detail(DetailModal::QuestionPrompt {
        request_id: 4,
        prompt: "Which branch?".into(),
        header: Some("github".into()),
        options: Vec::new(),
        multiple: false,
        origin: None,
        cursor: 0,
        reveal_cursor: false,
        selected: Vec::new(),
    }));
    for ch in "main".chars() {
        app.reduce(crate::tui::event::AppAction::Modal(
            crate::tui::event::ModalAction::QuestionEdit(crate::tui::filter::Edit::Insert(ch)),
        ));
    }
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    terminal
        .draw(|frame| render(frame, area, &app))
        .expect("question prompt should render");
    let text = buffer_text(terminal.backend().buffer());
    for expected in [
        "github",
        "Which branch?",
        "> main▏",
        "Enter answer",
        "Esc cancel",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(
        !text.contains("Up/Down"),
        "there is nothing to move to: {text}"
    );
}

#[test]
fn question_prompt_uses_its_header_as_the_title_and_aligns_option_details() {
    let area = Rect::new(0, 0, 80, 10);
    let options = vec![
        crate::interaction::QuestionOption {
            label: "Trust this project".to_string(),
            description: "Enable workspace resources next launch.".to_string(),
            preselected: false,
        },
        crate::interaction::QuestionOption {
            label: "Keep restricted".to_string(),
            description: "Leave workspace resources disabled.".to_string(),
            preselected: false,
        },
    ];
    let selected = vec![false; options.len()];
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");

    terminal
        .draw(|frame| {
            render_question_prompt(
                frame,
                area,
                QuestionPromptView {
                    prompt: "Project: /tmp/grove\n\nProject-owned configuration is disabled until trusted.",
                    header: Some("Workspace trust"),
                    origin: None,
                    options: &options,
                    multiple: false,
                    cursor: 0,
                    selected: &selected,
                    typed: false,
                    mode: &crate::tui::event::QuestionMode::Fixed,
                    answer: ("", ""),
                },
                0,
            );
        })
        .expect("question prompt should render");

    let buffer = terminal.backend().buffer().clone();
    let first_row = (0..area.height)
        .map(|row| row_text(&buffer, row))
        .find(|row| row.contains("Trust this project"))
        .expect("first option should render");
    let second_row = (0..area.height)
        .map(|row| row_text(&buffer, row))
        .find(|row| row.contains("Keep restricted"))
        .expect("second option should render");

    assert!(buffer_text(&buffer).contains("Workspace trust"));
    let project = (0..area.height)
        .find(|&row| row_text(&buffer, row).contains("Project: /tmp/grove"))
        .expect("project path");
    assert!(row_text(&buffer, project + 2).contains("Project-owned configuration"));
    assert_eq!(
        first_row.find("Enable"),
        second_row.find("Leave"),
        "option descriptions should share an aligned detail column"
    );
}

#[test]
fn permission_prompt_has_a_visible_frame() {
    let area = Rect::new(0, 0, 60, 12);
    let buffer = render_to_buffer(area, "ls -la", 0);

    // The frame uses a rounded border, so the top-left corner is a '╭'
    // and the top-right corner is a '╮'. The vertical edges should be
    // '│' (not blank, not the scrollbar glyph).
    assert_eq!(
        buffer[(0, 0)].symbol(),
        "╭",
        "top-left corner should be a rounded frame border"
    );
    assert_eq!(
        buffer[(area.width - 1, 0)].symbol(),
        "╮",
        "top-right corner should be a rounded frame border"
    );
    assert_eq!(
        buffer[(0, area.height - 1)].symbol(),
        "╰",
        "bottom-left corner should be a rounded frame border"
    );
    assert_eq!(
        buffer[(area.width - 1, area.height - 1)].symbol(),
        "╯",
        "bottom-right corner should be a rounded frame border"
    );
}

#[test]
fn report_detail_keeps_literal_rows_and_shows_check_evidence() {
    use crate::completion_report::{
        CompletionEvidenceSnapshot, CompletionFileChange, CompletionReport,
        CompletionSessionEvidence, CompletionStatus,
    };
    use crate::verification::{
        VerificationCheck, VerificationCheckStatus, VerificationKind, VerificationRunRecord,
    };

    let mut run = VerificationRunRecord::running(
        VerificationKind::Test,
        &[
            VerificationCheck {
                name: "test".into(),
                command: "cargo test _lib_\n\u{1b}[32mecho done".into(),
            },
            VerificationCheck {
                name: "lint".into(),
                command: "cargo clippy".into(),
            },
            VerificationCheck {
                name: "suite".into(),
                command: "node --test".into(),
            },
            VerificationCheck {
                name: "chain".into(),
                command: "sh check.sh".into(),
            },
            VerificationCheck {
                name: "masked".into(),
                command: "pytest || true".into(),
            },
        ],
    );
    run.checks[0].status = VerificationCheckStatus::Failed;
    run.checks[0].exit_code = Some(2);
    run.checks[0].attempt_count = 2;
    run.checks[2].record_attempt("suite", VerificationCheckStatus::Pending, Some(0), 1);
    run.checks[3].record_attempt("chain", VerificationCheckStatus::Pending, None, 2);
    run.checks[4].record_attempt("masked", VerificationCheckStatus::Failed, Some(0), 3);
    let report = CompletionReport::from_evidence(
        CompletionStatus::Completed,
        CompletionEvidenceSnapshot {
            changed_files: vec![CompletionFileChange {
                path: "src/_lib_.rs".into(),
                status: crate::diff::DiffStatus::Modified,
                intent: "File edited successfully: src/_lib_.rs".into(),
                added_lines: 2,
                removed_lines: 1,
                net_unavailable: false,
            }],
            ..Default::default()
        },
        CompletionSessionEvidence {
            verification: Some(run),
            completion_guard: None,
            review: None,
            authorization_decisions: &[],
            usage: Default::default(),
            session_budget: Default::default(),
            budget_exhaustion: None,
        },
    );
    let mut app = app_with_modal(ModalKind::Detail(DetailModal::BlockDetail {
        item_index: 0,
    }));
    app.transcript
        .push(TranscriptItem::CompletionReport(Box::new(report)));
    let area = Rect::new(0, 0, 112, 31);
    let text = buffer_text(&render_app_to_buffer(area, &app));
    assert!(
        text.lines()
            .any(|line| line.contains("src/_lib_.rs  +2 -1") && !line.contains("Checks")),
        "{text}"
    );
    for row in [
        "Recorded checks",
        "failed · exit 2 · 2 attempts",
        "$ cargo test _lib_",
        "echo done",
        "not run",
        "$ cargo clippy",
        "unconfirmed · exit 0",
        "$ node --test",
        "$ pytest || true",
        "$ sh check.sh",
    ] {
        assert!(text.contains(row), "{row} missing in {text}");
    }
    assert!(!text.contains('\u{1b}'));
    assert!(!text.contains("failed · exit 0"), "{text}");
    assert_eq!(text.matches("unconfirmed").count(), 2, "{text}");
    assert_eq!(text.matches("not run").count(), 1, "{text}");
    assert_eq!(max_modal_scroll(&app, area), Some(0));
    assert!(max_modal_scroll(&app, Rect::new(0, 0, 55, 10)).is_some_and(|max| max > 0));
}

#[test]
fn end_in_reading_views_leaves_up_one_row_from_the_bottom() {
    let area = Rect::new(0, 0, 55, 10);
    let mut app = AppState::new("codex", "m".into(), ".".into(), None);
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: format!("{}\n\nLast paragraph", "Some long sentence. ".repeat(50)),
    });
    for kind in [
        DetailModal::BlockDetail { item_index: 0 },
        DetailModal::Help,
    ] {
        app.modal = Some(ModalKind::Detail(kind));
        app.modal_ui.modal_scroll = u16::MAX;
        let end = buffer_text(&render_app_to_buffer(area, &app));
        let max = max_modal_scroll(&app, area).expect("bounded reading view");
        assert!(max > 1);
        app.modal_ui.modal_scroll = max;
        assert_eq!(buffer_text(&render_app_to_buffer(area, &app)), end);
        app.modal_ui.modal_scroll -= 1;
        assert_ne!(buffer_text(&render_app_to_buffer(area, &app)), end);
    }
}

#[test]
fn block_detail_renders_markdown_and_scrolls() {
    let area = Rect::new(0, 0, 60, 12);
    let text = "# Title\n\n".to_string()
        + &(0..30)
            .map(|index| format!("- body line {index}\n"))
            .collect::<String>();

    let top = render_block_detail_to_buffer(area, &text, 0);
    let scrolled = render_block_detail_to_buffer(area, &text, 8);

    let top_rows = (0..area.height)
        .map(|y| row_text(&top, y))
        .collect::<Vec<_>>();
    assert!(
        top_rows.iter().any(|row| row.contains("Title")),
        "markdown heading should render in block detail"
    );

    let mut diffs = 0;
    for y in 0..area.height {
        if row_text(&top, y) != row_text(&scrolled, y) {
            diffs += 1;
        }
    }
    assert!(diffs > 0, "modal scroll should change visible block body");
}

#[test]
fn review_scope_decisions_stay_reachable_at_every_size() {
    let scopes = crate::agent::ReviewScope::all();
    let last = scopes.len() - 1;
    let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    app.modal = Some(ModalKind::Picker(
        crate::tui::event::PickerModal::ReviewScopePicker { cursor: last },
    ));

    // A roomy terminal shows every scope with no scroll: the measured height is
    // the content height.
    let roomy = Rect::new(0, 0, 80, 24);
    assert_eq!(max_modal_scroll(&app, roomy), Some(0), "all scopes fit");

    // A short terminal keeps the decision reachable by scrolling instead of
    // clipping the selected scope behind the footer.
    let short = Rect::new(0, 0, 60, 10);
    let max = max_modal_scroll(&app, short).expect("review scope scroll metrics");
    assert!(max > 0, "a short terminal needs to scroll");
    app.modal_ui.modal_scroll = max;
    let text = buffer_text(&render_full_modal(short, &app));
    assert!(
        text.contains(scopes[last].label()),
        "the last scope stays reachable:\n{text}"
    );
}

#[test]
fn review_scope_picker_renders_all_options_and_marks_selected() {
    let area = Rect::new(0, 0, 60, 16);
    let app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    terminal
        .draw(|frame| {
            render_review_scope_picker(frame, area, &app, 1);
        })
        .expect("review scope picker should render");
    let buffer = terminal.backend().buffer().clone();
    let rows = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>();
    let text = rows.join("\n");

    assert!(text.contains("Review"));
    assert!(text.contains("Uncommitted changes"));
    assert!(text.contains("Last commit"));
    assert!(text.contains("Diff vs main branch"));
    assert!(text.contains("git diff HEAD"));
    assert!(text.contains("git diff master/main...HEAD"));

    // The selected row (cursor 1 = "Last commit") carries the arrow marker.
    let selected = rows
        .iter()
        .find(|row| row.contains("Last commit"))
        .expect("selected scope should render");
    assert!(
        selected.contains("> Last commit"),
        "selected row should use the arrow marker, got: {selected:?}"
    );
    // A non-selected row does not.
    let unselected = rows
        .iter()
        .find(|row| row.contains("Uncommitted changes"))
        .expect("first scope should render");
    assert!(
        !unselected.contains("> Uncommitted"),
        "non-selected row should not use the arrow marker, got: {unselected:?}"
    );
}

#[test]
fn diff_preview_wraps_wide_line_and_reaches_the_tail() {
    // A single very wide added line has few logical lines but many wrapped
    // rows. The old logical-line clamp could not scroll to the wrapped tail;
    // render_scrollable_modal clamps on wrapped rows, so it becomes reachable.
    let area = Rect::new(0, 0, 40, 12);
    let diff = file_diff_with_wide_line("ENDMARKER", 300);
    // Scroll past the end; the modal clamps to the real (wrapped) max.
    let buffer = render_diff_preview_to_buffer(area, diff, u16::MAX);
    let text = buffer_text(&buffer);
    // The marker may straddle a wrap; join the visible fragments, which the
    // scrollbar gutter guarantees are all drawn.
    let joined: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '│' | '┃' | '┊'))
        .collect();
    assert!(
        joined.contains("ENDMARKER"),
        "wrapped tail should be reachable at max scroll:\n{text}"
    );
}

#[test]
fn diff_preview_reports_wrapped_max_scroll() {
    // The wrapped rows of a wide line exceed the viewport even though the
    // logical line count does not, so max scroll must be positive.
    let area = Rect::new(0, 0, 40, 12);
    let diff = file_diff_with_wide_line("ENDMARKER", 300);
    assert!(
        max_diff_preview_scroll(area, &diff) > 0,
        "a wide wrapped diff line should produce a positive max scroll"
    );
}

#[test]
fn diff_preview_pins_footer_hints() {
    let area = Rect::new(0, 0, 60, 12);
    let diff = file_diff_with_wide_line("tail", 10);
    let buffer = render_diff_preview_to_buffer(area, diff, 0);
    let (_, hint_row) =
        find_cell(&buffer, "close").expect("diff preview should render a close hint");
    assert!(
        hint_row >= area.height.saturating_sub(3),
        "the scroll/close footer should be pinned near the bottom, got row {hint_row}"
    );
    assert!(
        row_text(&buffer, hint_row).contains("Esc"),
        "footer hint row should name the Esc key"
    );
}

#[test]
fn plan_finding_detail_lines_render_header_and_sections() {
    let finding = crate::plan::Finding {
        severity: crate::plan::Severity::Major,
        file: Some("src/main.rs".to_string()),
        line: Some(42),
        issue: "Off-by-one in the loop bound".to_string(),
        required_fix: "Use `<=` instead of `<`".to_string(),
        acceptance_tests: vec!["covers the last element".to_string()],
        source_ids: vec!["call-1".to_string()],
        task: None,
        resolved: false,
    };
    let mut app = app_with_modal(ModalKind::Detail(DetailModal::PlanFindingDetail {
        index: 0,
    }));
    app.plan.findings.push(finding.clone());
    assert!(max_modal_scroll(&app, Rect::new(0, 0, 55, 10)).is_some_and(|max| max > 0));
    assert_eq!(max_modal_scroll(&app, Rect::new(0, 0, 120, 45)), Some(0));
    let text = rendered_lines_text(&plan_finding_detail_lines(&finding, 60));
    assert!(text.contains("severity"), "header shows severity: {text}");
    assert!(text.contains("MAJOR"));
    assert!(
        text.contains("src/main.rs:42"),
        "location row shows file:line: {text}"
    );
    assert!(text.contains("location"));
    assert!(text.contains("issue"));
    assert!(text.contains("required fix"));
    assert!(text.contains("acceptance"));
    assert!(text.contains("evidence"));
    // An unresolved finding shows no status row.
    assert!(
        !text.contains("resolved"),
        "unresolved finding omits status: {text}"
    );
}

#[test]
fn one_time_reason_keeps_command_and_origin_without_a_second_explanation() {
    use crate::interaction::ApprovalScope;
    let command =
        "python3 -B -m unittest && git diff --check\nAlways ask · python3 · can run any code";
    let p = permission_prompt(command, Some("tests"), ApprovalScope::Once);
    assert_eq!(rendered_lines_text(&p.subtitle), "from tests");
    // A gap keeps the reason from reading as part of the command.
    assert_eq!(
        rendered_lines_text(&p.body),
        "python3 -B -m unittest && git diff --check\n\nAlways ask · python3 · can run any code"
    );
    let footer = rendered_lines_text(&approval_footer(&p));
    assert!(footer.contains("once") && footer.contains("deny"));
    assert!(!footer.contains("session") && !footer.contains("project"));

    for command in ["python3 test.py", "echo 'x\nAlways ask · mock\n'"] {
        let prompt = permission_prompt(command, None, ApprovalScope::Once);
        assert!(rendered_lines_text(&prompt.subtitle).contains("every run"));
        assert_eq!(rendered_lines_text(&prompt.body), command);
    }
}

#[test]
fn confirm_prompt_specs_render_expected_content() {
    // Permission: offers the project scope; the command is the body.
    let p = permission_prompt(
        "ls -la",
        None,
        crate::interaction::ApprovalScope::ExactCommand,
    );
    assert!(p.scopes.iter().any(|(key, _)| *key == "P"));
    assert_eq!(rendered_lines_text(&p.body), "ls -la");
    let footer = rendered_lines_text(&approval_footer(&p));
    assert!(
        footer.contains("A/Enter once"),
        "permission advertises Enter as allow-once: {footer}"
    );
    assert!(
        footer.contains("S allow for this session")
            && footer.contains("P always allow in this project"),
        "permission offers session and project: {footer}"
    );
    // The persistent-deny "Never" hint rides alongside the project scope.
    assert!(
        footer.contains("N always deny in this project"),
        "permission offers a per-project never: {footer}"
    );
    assert!(
        footer.contains("cover only this exact command in this directory.\nS allow"),
        "the scope sits right above the choices it limits: {footer}"
    );

    let once = permission_prompt("delete", None, crate::interaction::ApprovalScope::Once);
    let footer = rendered_lines_text(&approval_footer(&once));
    assert!(!footer.contains("session") && !footer.contains("project"));
    let read = permission_prompt(
        "GET /doc",
        None,
        crate::interaction::ApprovalScope::HttpsRead,
    );
    let footer = rendered_lines_text(&approval_footer(&read));
    assert!(footer.contains("session") && !footer.contains("project"));

    let family = permission_prompt(
        "gh pr diff 42 -R org/repo",
        None,
        crate::interaction::ApprovalScope::SuggestedFamily("Same PR"),
    );
    let footer = rendered_lines_text(&approval_footer(&family));
    assert!(footer.contains("Enter/F similar") && footer.contains("A once"));
    assert!(rendered_lines_text(&family.subtitle).contains("Same PR"));

    let network = sandbox_escalation_prompt(
        "cargo test one",
        None,
        crate::interaction::SandboxEscalationKind::Family {
            access: crate::interaction::SandboxAccess::Network,
            detail: "Same package",
        },
    );
    let text = rendered_lines_text(&network.subtitle);
    assert!(text.contains("Same package") && text.contains("Writes stay confined"));
    let footer = rendered_lines_text(&approval_footer(&network));
    assert!(footer.contains("Enter network for similar") && footer.contains("A escape once"));

    // Sandbox escalation: never offers project; subtitle warns about confinement.
    let s = sandbox_escalation_prompt(
        "rm -rf /",
        None,
        crate::interaction::SandboxEscalationKind::SandboxOnly,
    );
    assert!(!s.scopes.iter().any(|(key, _)| *key == "P"));
    let s_footer = rendered_lines_text(&approval_footer(&s));
    assert!(
        !s_footer.contains("P always"),
        "sandbox escape never offers a persistent project rule: {s_footer}"
    );
    assert!(
        !s_footer.contains("N always"),
        "sandbox escape never offers a persistent per-project deny: {s_footer}"
    );
    let subtitle = rendered_lines_text(&s.subtitle);
    assert!(subtitle.contains("Bypasses file and network limits"));
    assert!(subtitle.contains("exact command and directory"));
    let destructive = sandbox_escalation_prompt(
        "python3 -c 'print(1)'",
        None,
        crate::interaction::SandboxEscalationKind::DestructiveCommandAndSandbox,
    );
    let subtitle = rendered_lines_text(&destructive.subtitle);
    assert!(subtitle.contains("one run only"));
    assert!(subtitle.contains("both the command and its sandbox escape"));
    let footer = rendered_lines_text(&approval_footer(&destructive));
    assert!(!footer.contains("session") && !footer.contains("project"));

    // Web domain: the redirect subtitle appears only when redirected.
    let direct = web_domain_prompt("example.com", "https://example.com/x", None, None);
    assert_eq!(direct.title, "Web access");
    assert!(
        rendered_lines_text(std::slice::from_ref(&direct.heading)).contains("Allow web access")
    );
    // Every approval prompt explains itself even with no origin recorded.
    assert!(
        rendered_lines_text(&approval_footer(&direct)).contains("S, P and N cover this host."),
        "the plain web prompt carries its one-line explanation"
    );
    let redirected = web_domain_prompt("evil.com", "https://evil.com/x", Some("good.com"), None);
    assert!(
        rendered_lines_text(&redirected.subtitle).contains("Redirected from good.com"),
        "redirect warning names the origin"
    );

    // Extension tool: undeclared caps, and the args line is dropped when empty.
    let no_caps = extension_tool_prompt("srv.tool", "srv", &[], "");
    assert_eq!(no_caps.body.len(), 2, "id + caps, no args line");
    assert!(rendered_lines_text(&no_caps.body).contains("capabilities: undeclared"));
    let with = extension_tool_prompt("srv.tool", "srv", &["read".to_string()], "{\"path\":\"x\"}");
    assert_eq!(with.body.len(), 3, "id + caps + args line");
    let with_body = rendered_lines_text(&with.body);
    assert!(with_body.contains("capabilities: read"));
    assert!(with_body.contains("path"));

    // Hook trust: the subtitle names the event and action kind.
    let h = hook_trust_prompt("format", "PostToolUse", "shell", "prettier --write");
    assert!(rendered_lines_text(&h.subtitle).contains("fires on PostToolUse · shell"));
    assert!(rendered_lines_text(&h.body).contains("prettier --write"));
}

#[test]
fn refresh_modal_places_source_list_left_and_changes_right() {
    let sources = vec![
        crate::commands::RefreshSourceState {
            display_name: "Models.dev".to_string(),
            status: crate::commands::RefreshSourceStatus::Ok,
            model_count: Some(120),
            added: vec!["openai/gpt-x".to_string()],
            removed: vec!["openai/gpt-old".to_string()],
        },
        crate::commands::RefreshSourceState {
            display_name: "OpenCode".to_string(),
            status: crate::commands::RefreshSourceStatus::Failed("connection refused".to_string()),
            model_count: None,
            added: Vec::new(),
            removed: Vec::new(),
        },
    ];
    let area = Rect::new(0, 0, 110, 30);
    let kind = ModalKind::Detail(crate::tui::event::DetailModal::Refresh {
        sources: sources.clone(),
        cursor: 0,
        generation: 1,
    });
    let modal = modal_area(area, &kind);
    let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    app.modal = Some(kind);
    let buffer = render_full_modal(area, &app);
    let text = buffer_text(&buffer);

    // Both panes start at the top of the body — the detail is beside the list,
    // not below it.
    let (list_area, detail_area, footer_area) =
        list_detail_regions(modal, ListDetailSplit::Refresh);
    assert_eq!(
        detail_area.y, list_area.y,
        "horizontal split should start both panes on the same row"
    );
    assert!(list_area.width > detail_area.width);

    // The source table renders inside the left pane.
    let header_row = row_text(&buffer, list_area.y);
    let source_col = header_row.find("Source").expect("source column header");
    assert!(header_row.contains("Models"), "{header_row}");
    assert!(header_row.contains("Changes"), "{header_row}");
    assert!(
        (list_area.x as usize..list_area.right() as usize).contains(&source_col),
        "source table should sit inside the left pane, column {source_col} vs {list_area:?}"
    );
    assert!(text.contains("Models.dev"), "{text}");
    assert!(text.contains("OpenCode"), "{text}");

    // The detail title renders on the right pane's top border, and its
    // content follows.
    let detail_border = row_text(&buffer, detail_area.y);
    let detail_title_col = detail_border.find("Model Changes").expect("detail title");
    assert!(
        detail_title_col >= detail_area.x as usize,
        "detail title should sit inside the right pane: {detail_border}"
    );
    assert!(text.contains("Added (1):"), "{text}");
    assert!(text.contains("+ openai/gpt-x"), "{text}");
    assert!(text.contains("- openai/gpt-old"), "{text}");

    // The footer stays beneath both panes.
    let footer = row_text(&buffer, footer_area.y);
    assert!(footer.contains("Refresh complete"), "{footer}");
    assert!(
        row_text(&buffer, footer_area.y + 1).contains("Esc/Enter"),
        "hint row should name the close key"
    );
}

#[test]
fn refresh_detail_scroll_uses_the_horizontal_detail_pane() {
    // 20 added models: they fit the full-height right pane (no scroll) but
    // would overflow the short pane of the vertical layout — so a zero scroll
    // proves the helper measures the horizontal geometry.
    let sources = vec![crate::commands::RefreshSourceState {
        display_name: "Models.dev".to_string(),
        status: crate::commands::RefreshSourceStatus::Ok,
        model_count: Some(240),
        added: (0..20).map(|i| format!("provider/model-{i}")).collect(),
        removed: Vec::new(),
    }];
    let area = Rect::new(0, 0, 110, 40);
    let kind = ModalKind::Detail(crate::tui::event::DetailModal::Refresh {
        sources: sources.clone(),
        cursor: 0,
        generation: 1,
    });
    let modal = modal_area(area, &kind);

    let (_, vertical_detail, _) = list_detail_regions(modal, ListDetailSplit::Vertical);
    let vertical_scroll = detail_max_scroll(
        detail_pane_inner(vertical_detail),
        &refresh_detail_lines(&sources[0]),
    );
    let horizontal_scroll = max_refresh_detail_scroll(modal, &sources, 0);

    assert_eq!(
        horizontal_scroll, 0,
        "20 added models should fit the full-height right pane"
    );
    assert!(
        vertical_scroll > horizontal_scroll,
        "the same detail would overflow the short vertical pane (vertical scroll {vertical_scroll})"
    );
}

#[test]
fn refresh_modal_stacks_compact_details_on_narrow_terminals() {
    let sources = vec![crate::commands::RefreshSourceState {
        display_name: "Xiaomi MiMo Coding Plan".to_string(),
        status: crate::commands::RefreshSourceStatus::Ok,
        model_count: Some(4),
        added: Vec::new(),
        removed: Vec::new(),
    }];
    let area = Rect::new(0, 0, 80, 24);
    let kind = ModalKind::Detail(crate::tui::event::DetailModal::Refresh {
        sources,
        cursor: 0,
        generation: 1,
    });
    let modal = modal_area(area, &kind);
    let (list_area, detail_area, footer_area) =
        list_detail_regions(modal, ListDetailSplit::Refresh);
    assert_eq!(list_area.width, detail_area.width);
    assert_eq!(detail_area.y, list_area.bottom());
    assert_eq!(detail_area.height, 6);
    assert_eq!(footer_area.y, detail_area.bottom());

    let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    app.modal = Some(kind);
    let buffer = render_full_modal(area, &app);
    let header = row_text(&buffer, list_area.y);
    for label in ["Source", "Status", "Models", "Changes"] {
        assert!(header.contains(label), "{header}");
    }
    assert!(row_text(&buffer, list_area.y + 1).contains("Xiaomi MiMo Coding Plan"));
    assert!(buffer_text(&buffer).contains("No model changes"));
}

#[test]
fn refresh_detail_scroll_matches_responsive_render_geometry() {
    let sources = vec![crate::commands::RefreshSourceState {
        display_name: "Models.dev".to_string(),
        status: crate::commands::RefreshSourceStatus::Ok,
        model_count: Some(120),
        added: (0..20)
            .map(|i| format!("provider/a-long-model-name-{i}"))
            .collect(),
        removed: Vec::new(),
    }];
    for width in [50, 80, 110, 160] {
        let area = Rect::new(0, 0, width, 24);
        let (_, detail, _) = list_detail_regions(area, ListDetailSplit::Refresh);
        assert_eq!(
            max_refresh_detail_scroll(area, &sources, 0),
            detail_max_scroll(
                detail_pane_inner(detail),
                &refresh_detail_lines(&sources[0])
            )
        );
    }
}
