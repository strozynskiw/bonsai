//! Invalidation matrix and windowing parity for the transcript layout cache.
//! The golden rendering tests already exercise cached *content* (they call
//! `transcript_lines`, which reads the cache); these tests pin *when* the
//! cache re-renders — the whole point of the buffer is that unchanged frames
//! do zero layout work.

use super::*;

/// Render counts are only deterministic while no parallel test bumps the
/// process-global theme generation (every bump drops the cache). All theme
/// mutations in tests happen under [`theme::TEST_LOCK`], so holding it here
/// serializes these tests against them.
fn theme_guard() -> tokio::sync::MutexGuard<'static, ()> {
    theme::TEST_LOCK.blocking_lock()
}

fn test_app() -> AppState {
    AppState::new("opencode", "test-model".to_string(), ".".to_string(), None)
}

#[test]
fn reasoning_preview_dims_markdown_without_dimming_the_answer() {
    use crate::tui::event::{AppAction, CoreAction, TaskState, UiEvent};

    let _guard = theme_guard();
    let mut app = test_app();
    app.task_state = TaskState::Running;
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ReasoningDelta(
        "plain **strong** `inline`".into(),
    ))));
    let live = transcript_lines(&app, 80);
    let body = live
        .iter()
        .find(|line| line.to_string().contains("plain"))
        .unwrap();
    for span in body
        .spans
        .iter()
        .skip(1)
        .filter(|s| !s.content.trim().is_empty())
    {
        assert_eq!(span.style.fg, Some(theme::palette().dim), "{span:?}");
    }
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::AssistantDelta(
        "answer".into(),
    ))));
    let answer = transcript_lines(&app, 80);
    let answer = answer
        .iter()
        .flat_map(|line| &line.spans)
        .find(|s| s.content.contains("answer"))
        .unwrap();
    assert_eq!(answer.style.fg, Some(theme::palette().text));
}

#[test]
fn reasoning_preview_folds_once_on_first_answer_delta_before_queued_followup() {
    use crate::tui::event::{AppAction, CoreAction, TaskState, UiEvent};

    let _guard = theme_guard();
    let mut app = test_app();
    app.task_state = TaskState::Running;
    let agent = |event| AppAction::Core(CoreAction::Agent(event));
    app.reduce(agent(UiEvent::ReasoningDelta("early".into())));
    app.transcript.push(TranscriptItem::QueuedUserMessage {
        id: 1,
        text: "later".into(),
        delivery: crate::tui::app::FollowUpDelivery::Queue,
    });
    app.reduce(agent(UiEvent::ReasoningDelta(" thought".into())));
    app.reduce(agent(UiEvent::AssistantDelta(String::new())));
    let lines = |app: &AppState| rendered_text(transcript_lines(app, 80)).join("\n");
    assert!(lines(&app).contains("early thought"));
    app.reduce(agent(UiEvent::AssistantDelta("answer".into())));
    let folded = lines(&app);
    assert!(!folded.contains("early thought"), "{folded}");
    let header = folded
        .lines()
        .find(|line| line.contains("✦ thought · "))
        .unwrap();
    assert!(header.trim_end().ends_with('s'), "{header}");
    app.reduce(agent(UiEvent::AssistantDelta(" continues".into())));
    app.tick += 100;
    assert!(lines(&app).contains(header));
    app.selection.transcript_focus = Some(0);
    assert!(lines(&app).contains("Enter to expand"));
    assert!(
        matches!(&app.transcript[0], TranscriptItem::ReasoningSummary { text } if text == "early thought")
    );
}

#[test]
fn reasoning_preview_folds_without_inventing_a_duration_for_history() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(TranscriptItem::ReasoningSummary {
        text: "old reasoning".into(),
    });
    let lines = rendered_text(transcript_lines(&app, 40));
    let rows = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].trim_end().ends_with("✦ thought"), "{rows:?}");
}

fn assistant(text: &str) -> TranscriptItem {
    TranscriptItem::AssistantMessage {
        text: text.to_string(),
    }
}

fn running_tool(id: &str) -> ToolActivity {
    ToolActivity {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"sleep 1"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: None,
        diff: None,
        started_at: std::time::Instant::now(),
        finished_at: None,
        timing: Default::default(),
    }
}

fn finished_tool(id: &str) -> ToolActivity {
    ToolActivity {
        id: id.to_string(),
        name: "read".to_string(),
        arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Succeeded,
        result: Some("ok".to_string()),
        diff: None,
        started_at: std::time::Instant::now(),
        finished_at: Some(std::time::Instant::now()),
        timing: Default::default(),
    }
}

/// Fill the cache and return how many item renders the fill performed.
fn fill(app: &AppState, width: usize) -> usize {
    let before = app.transcript_layout.render_count();
    let _ = app.transcript_layout.total_rows(app, width);
    app.transcript_layout.render_count() - before
}

#[test]
fn ending_a_turn_preserves_two_thousand_unchanged_rows() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript
        .extend((0..2000).map(|_| assistant("unchanged")));
    assert_eq!(fill(&app, 80), 2000);
    app.reduce(crate::tui::event::AppAction::Core(
        crate::tui::event::CoreAction::Agent(crate::tui::event::UiEvent::Interrupted),
    ));
    assert_eq!(fill(&app, 80), 0);
}

#[test]
fn unchanged_state_renders_nothing() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("first message"));
    app.transcript.push(assistant("second message"));

    assert_eq!(fill(&app, 80), 2, "first pass renders every item");
    assert_eq!(fill(&app, 80), 0, "second pass is a pure cache hit");

    // A tick alone must not disturb finished content.
    app.tick += 1;
    assert_eq!(fill(&app, 80), 0, "tick with nothing animated is free");
}

#[test]
fn reduced_motion_keeps_running_items_stable_across_ticks() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.modes.reduced_motion = true;
    app.transcript
        .push(TranscriptItem::ToolActivity(running_tool("running")));

    assert_eq!(fill(&app, 80), 1);
    app.tick += 1;
    assert_eq!(
        fill(&app, 80),
        0,
        "decorative ticks must not invalidate reduced-motion output"
    );
}

#[test]
fn pending_interpreter_invalidates_the_live_console_without_animation() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.modes.reduced_motion = true;
    app.transcript
        .push(TranscriptItem::ToolActivity(running_tool("running")));
    assert_eq!(fill(&app, 80), 1);
    app.modal = Some(crate::tui::event::ModalKind::Detail(
        crate::tui::event::DetailModal::PermissionPrompt {
            request_id: 8,
            command: "sleep 1\nAlways ask · segment 1 · example".into(),
            origin: None,
            scope: crate::interaction::ApprovalScope::Once,
        },
    ));
    assert_eq!(fill(&app, 80), 1);
    assert_eq!(fill(&app, 80), 0);
    app.modal = None;
    assert_eq!(fill(&app, 80), 1);
}

#[test]
fn a_prompt_that_gives_its_reason_still_marks_the_waiting_command() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.modal = Some(crate::tui::event::ModalKind::Detail(
        crate::tui::event::DetailModal::PermissionPrompt {
            request_id: 8,
            command: "sleep 1\nNeeds approval · writes outside the project".into(),
            origin: None,
            scope: crate::interaction::ApprovalScope::ExactCommand,
        },
    ));
    assert_eq!(
        super::super::tool_card::pending_permission_command(&app),
        Some("sleep 1")
    );
}

#[test]
fn streaming_append_rerenders_only_the_tail() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("finished reply"));
    app.transcript.push(assistant("streaming reply"));
    fill(&app, 80);

    if let Some(TranscriptItem::AssistantMessage { text }) = app.transcript.get_mut(1) {
        text.push_str(" plus a delta");
    }
    assert_eq!(fill(&app, 80), 1, "only the appended-to item re-renders");
}

#[test]
fn global_fingerprint_changes_rebuild_everything() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("a"));
    app.transcript.push(assistant("b"));
    fill(&app, 80);

    assert_eq!(fill(&app, 60), 2, "width change drops the cache");
    assert_eq!(fill(&app, 60), 0);

    // Re-selecting the current theme still bumps the generation.
    assert!(crate::tui::theme::set_theme(
        crate::tui::theme::current_theme_name()
    ));
    assert_eq!(fill(&app, 60), 2, "theme switch drops the cache");

    app.modes.serenity_mode = true;
    assert_eq!(fill(&app, 60), 2, "serenity flip drops the cache");

    app.modes.screen_reader_mode = true;
    app.modes.reduced_motion = true;
    assert_eq!(
        fill(&app, 60),
        2,
        "linear accessibility mode drops the cache"
    );
}

#[test]
fn focus_move_rerenders_exactly_both_items() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("a"));
    app.transcript.push(assistant("b"));
    app.transcript.push(assistant("c"));
    app.selection.transcript_focus = Some(0);
    fill(&app, 80);

    app.selection.transcript_focus = Some(2);
    assert_eq!(fill(&app, 80), 2, "old and new focused items re-render");
}

#[test]
fn group_expansion_and_inline_selection_are_item_precise() {
    let _guard = theme_guard();
    let mut app = test_app();
    // Serenity uses explicit expansion even for single calls.
    app.modes.serenity_mode = true;
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            1,
            std::time::Instant::now(),
            vec![finished_tool("t1")],
            Some(std::time::Instant::now()),
        )));
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            2,
            std::time::Instant::now(),
            vec![finished_tool("t2")],
            Some(std::time::Instant::now()),
        )));
    app.transcript.push(assistant("done"));
    fill(&app, 80);

    app.stream.expanded_execution_groups.insert(1);
    assert_eq!(fill(&app, 80), 1, "expansion re-renders only that group");

    app.selection.group_tool = Some(InlineToolSelection {
        group_id: 1,
        selected_tool: 0,
    });
    assert_eq!(fill(&app, 80), 1, "selecting into group 1 re-renders it");

    app.selection.group_tool = Some(InlineToolSelection {
        group_id: 2,
        selected_tool: 0,
    });
    assert_eq!(
        fill(&app, 80),
        2,
        "moving the selection re-renders exactly the two groups involved"
    );
}

#[test]
fn middle_insert_salvages_unchanged_items() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("history"));
    app.transcript.push(TranscriptItem::QueuedUserMessage {
        id: 7,
        text: "queued".to_string(),
        delivery: crate::tui::app::FollowUpDelivery::Queue,
    });
    fill(&app, 80);

    // `push_item` inserts before the trailing queued message — the structural
    // path a busy session exercises on every new item.
    let mut focus = None;
    let mut selection = None;
    app.transcript
        .push_item(assistant("inserted"), &mut focus, &mut selection);

    assert_eq!(
        fill(&app, 80),
        1,
        "index shift alone must not re-render salvaged items"
    );
}

#[test]
fn removal_renders_nothing_and_shifts_spans() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("a"));
    app.transcript.push(assistant("b"));
    app.transcript.push(assistant("c"));
    fill(&app, 80);
    let last_span = app
        .transcript_layout
        .item_row_span(&app, 80, 2)
        .expect("span for item 2");
    let total_before = app.transcript_layout.total_rows(&app, 80);

    app.transcript.remove(1);

    assert_eq!(fill(&app, 80), 0, "removal re-renders nothing");
    let shifted = app
        .transcript_layout
        .item_row_span(&app, 80, 1)
        .expect("span for shifted item");
    let removed_rows = last_span.0
        - app
            .transcript_layout
            .item_row_span(&app, 80, 0)
            .expect("span for item 0")
            .1;
    assert_eq!(
        shifted,
        (last_span.0 - removed_rows, last_span.1 - removed_rows),
        "the surviving item's span shifts up by the removed item's rows"
    );
    assert_eq!(
        app.transcript_layout.total_rows(&app, 80),
        total_before - removed_rows
    );
}

#[test]
fn running_tool_re_renders_every_tick_finished_group_does_not() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript
        .push(TranscriptItem::ToolActivity(running_tool("live")));
    // All tools finished but the group not yet closed (`finished_at: None`):
    // visually stable, so it must NOT count as animated — the group's own
    // `finished_at` is not a render input, only its tools' timestamps are.
    app.transcript
        .push(TranscriptItem::ExecutionGroup(execution_group(
            9,
            std::time::Instant::now(),
            vec![finished_tool("done")],
            None,
        )));
    fill(&app, 80);

    app.tick += 1;
    assert_eq!(
        fill(&app, 80),
        1,
        "only the running tool follows the tick; the unclosed-but-finished group stays cached"
    );
}

/// Pins the invariant that lets the cache omit `permission_command` from its
/// keys: a pending permission can only alter items hosting a `Running` tool
/// (which are tick-keyed and re-render every frame anyway). If a finished
/// tool ever starts rendering differently under a pending permission, this
/// fails and the key must learn about permissions.
#[test]
fn finished_tool_ignores_pending_permission() {
    let _guard = theme_guard();
    let item = TranscriptItem::ToolActivity(finished_tool("t"));
    let options = |permission_command| TranscriptRenderOptions {
        project_root: std::path::Path::new(""),
        restore_key: None,
        selected: ItemSelection::None,
        focused: false,
        active_group_tool_selection: None,
        serenity_mode: false,
        linear_output: false,
        execution_group_expanded: false,
        reasoning_active: false,
        reasoning_duration: None,
        permission_command,
        tick: 0,
    };
    assert_eq!(
        render_transcript_item(&item, 60, options(None), &mut Vec::new()),
        render_transcript_item(&item, 60, options(Some("cargo test")), &mut Vec::new()),
        "permission prompts must not affect finished tools"
    );
}

#[test]
fn window_slices_match_the_full_transcript() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "please refactor\n\n```rust\nfn main() {}\n```".to_string(),
    });
    app.transcript.push(assistant(
        "A longer reply that wraps across several rows at width sixty to make \
         the window math earn its keep. **Bold**, `code`, and a list:\n- one\n- two",
    ));
    app.transcript
        .push(TranscriptItem::ToolActivity(finished_tool("t")));
    app.transcript.push(assistant("tail"));

    let width = 60;
    let viewport = 5;
    let full = transcript_lines(&app, width);
    let total = app.transcript_layout.total_rows(&app, width);
    assert_eq!(full.len(), total, "cached rows == cached lines");

    app.scroll.transcript_autoscroll = false;
    for scroll in 0..=total.saturating_sub(viewport) {
        app.scroll.transcript_scroll = scroll;
        let window = app.transcript_layout.view_window(&app, width, viewport);
        assert_eq!(window.scroll, scroll);
        assert_eq!(
            window.lines,
            full[scroll..(scroll + viewport).min(total)],
            "window at scroll {scroll} must equal the full-layout slice"
        );
    }
}

#[test]
fn spans_partition_the_rows_and_locate_agrees() {
    let _guard = theme_guard();
    let mut app = test_app();
    app.transcript.push(assistant("first"));
    app.transcript.push(assistant("second, a bit longer"));
    app.transcript
        .push(TranscriptItem::ToolActivity(finished_tool("t")));

    let width = 60;
    let total = app.transcript_layout.total_rows(&app, width);
    let mut expected_start = 0;
    for index in 0..app.transcript.len() {
        let (start, end) = app
            .transcript_layout
            .item_row_span(&app, width, index)
            .expect("span");
        assert_eq!(start, expected_start, "spans must be contiguous");
        for row in start..end {
            assert_eq!(
                app.transcript_layout.locate_row(&app, width, row),
                Some((index, row - start, None))
            );
        }
        expected_start = end;
    }
    assert_eq!(expected_start, total, "spans must cover every row");
    assert_eq!(
        app.transcript_layout.locate_row(&app, width, total),
        None,
        "past-the-end rows resolve to nothing"
    );
}

#[test]
#[ignore = "manual perf probe"]
fn perf_probe_cold_vs_warm() {
    let _guard = theme_guard();
    let mut app = test_app();
    for i in 0..400 {
        app.transcript.push(assistant(&format!(
            "Reply {i} with **markdown**, `inline code`, a list:\n- alpha\n- beta\n\n\
             ```rust\nfn demo_{i}() -> usize {{ {i} }}\n```\nand a wrapping paragraph that \
             goes on long enough to span multiple rows at typical widths."
        )));
        app.transcript
            .push(TranscriptItem::ToolActivity(finished_tool(&format!(
                "t{i}"
            ))));
    }

    let width = 100;
    let cold_start = std::time::Instant::now();
    let _ = app.transcript_layout.total_rows(&app, width);
    let cold = cold_start.elapsed();

    let warm_start = std::time::Instant::now();
    let frames = 100;
    for _ in 0..frames {
        app.tick += 1;
        let _ = app
            .transcript_layout
            .view_window(&app, width, 40)
            .lines
            .len();
    }
    let warm = warm_start.elapsed() / frames;

    // Streaming: append to the tail each frame.
    let tail = app.transcript.len() - 2;
    let stream_start = std::time::Instant::now();
    for _ in 0..frames {
        app.tick += 1;
        if let Some(TranscriptItem::AssistantMessage { text }) = app.transcript.get_mut(tail) {
            text.push_str(" delta");
        }
        let _ = app
            .transcript_layout
            .view_window(&app, width, 40)
            .lines
            .len();
    }
    let stream = stream_start.elapsed() / frames;

    println!(
        "800 items · cold fill {cold:?} · warm frame {warm:?} · streaming frame {stream:?} \
         (old cost ≈ 3 × cold per frame)"
    );
}

/// A session renders far past 65,535 rows, so the scroll domain must stay
/// `usize`: a `u16` cap pins `max_scroll` and strands the transcript's tail.
#[test]
fn scroll_domain_is_not_capped_at_u16_rows() {
    use super::super::layout::resolved_scroll;

    let mut app = test_app();
    let viewport = 40;
    let total = 70_000;
    let bottom = total - viewport;

    app.scroll.transcript_autoscroll = false;
    app.scroll.transcript_scroll = bottom;
    let (scroll, max_scroll) = resolved_scroll(&app, total, viewport);
    assert_eq!(max_scroll, bottom);
    assert_eq!(scroll, bottom, "the newest rows must stay reachable");

    // Autoscroll follows to the true bottom.
    app.scroll.transcript_autoscroll = true;
    let (scroll, max_scroll) = resolved_scroll(&app, total, viewport);
    assert_eq!(max_scroll, bottom);
    assert_eq!(scroll, bottom);
    app.clamp_current_scroll(bottom);
    assert_eq!(app.current_scroll(), bottom);
}

/// A marathon transcript: enough items that the eviction bound matters.
fn long_app(items: usize) -> AppState {
    let mut app = test_app();
    for i in 0..items {
        app.transcript.push(assistant(&format!(
            "Reply {i} with **markdown** and a paragraph long enough to wrap \
             across a couple of rows at sixty columns."
        )));
    }
    app
}

#[test]
fn far_items_are_evicted_and_the_resident_set_stays_bounded() {
    let _guard = theme_guard();
    let app = long_app(2_000);
    let (width, viewport) = (60, 40);

    let window = app.transcript_layout.view_window(&app, width, viewport);
    let total = window.total_rows;
    let resident = app.transcript_layout.resident_rows();
    // Both sides of the viewport may keep `distance` rows, plus one item of
    // slack at each edge.
    let bound = 2 * super::super::layout::evict_distance(viewport) + viewport + 16;
    assert!(
        total > 4 * bound,
        "the fixture must outgrow the bound: {total}"
    );
    assert!(
        resident <= bound,
        "resident {resident} rows > bound {bound}"
    );
    assert_eq!(window.lines.len(), viewport, "the viewport still paints");
}

#[test]
fn scrolling_back_redraws_only_the_evicted_items_in_view() {
    let _guard = theme_guard();
    let mut app = long_app(2_000);
    let (width, viewport) = (60, 40);

    let full = transcript_lines(&app, width);
    // Paint at the bottom: everything near the top is evicted.
    let _ = app.transcript_layout.view_window(&app, width, viewport);

    app.scroll.transcript_autoscroll = false;
    app.scroll.transcript_scroll = 0;
    let before = app.transcript_layout.render_count();
    let window = app.transcript_layout.view_window(&app, width, viewport);
    let redrawn = app.transcript_layout.render_count() - before;

    assert_eq!(window.lines, full[..viewport], "a redrawn window is exact");
    assert!(redrawn > 0, "the top had been evicted");
    assert!(
        redrawn <= viewport,
        "only the items in view are redrawn, not the transcript: {redrawn}"
    );

    // The next idle frame finds them resident again.
    let before = app.transcript_layout.render_count();
    let _ = app.transcript_layout.view_window(&app, width, viewport);
    assert_eq!(app.transcript_layout.render_count(), before);
}

#[test]
fn the_streaming_tail_stays_resident_while_scrolled_away() {
    let _guard = theme_guard();
    let mut app = long_app(2_000);
    let (width, viewport) = (60, 40);
    app.scroll.transcript_autoscroll = false;
    app.scroll.transcript_scroll = 0;
    let _ = app.transcript_layout.view_window(&app, width, viewport);

    let tail = app.transcript.len() - 1;
    let tail_rows = {
        let (start, end) = app
            .transcript_layout
            .item_row_span(&app, width, tail)
            .expect("tail span");
        end - start
    };
    let before = app.transcript_layout.resident_rows();
    // Evicting the tail would drop its rows from the resident set; scrolling
    // around the top keeps it.
    for scroll in [10, 200, 0] {
        app.scroll.transcript_scroll = scroll;
        let _ = app.transcript_layout.view_window(&app, width, viewport);
    }
    assert!(app.transcript_layout.resident_rows() >= tail_rows);
    assert!(before >= tail_rows);

    // Streaming into the tail costs one render, not a re-render of the window.
    let before = app.transcript_layout.render_count();
    if let Some(TranscriptItem::AssistantMessage { text }) = app.transcript.get_mut(tail) {
        text.push_str(" delta");
    }
    let _ = app.transcript_layout.view_window(&app, width, viewport);
    assert_eq!(app.transcript_layout.render_count() - before, 1);
}

#[test]
fn resize_preserves_reading_position_in_one_long_reply() {
    let mut app = test_app();
    app.transcript
        .push(assistant(&"Earlier text. ".repeat(120)));
    let reply = (1..=150).map(|i| format!("**Case {i:03}** — Verify that a padded value is accepted and invalid input returns None.")).collect::<Vec<_>>().join("\n\n");
    app.transcript.push(assistant(&reply));
    let wide = Rect::new(0, 0, 103, 20);
    let narrow = Rect::new(0, 0, 70, 20);
    clamp_transcript_scroll(&mut app, wide);
    let rows = app.transcript_layout.all_lines(&app, 99);
    let original = rows
        .iter()
        .position(|row| row.to_string().contains("Case 124"))
        .expect("numbered paragraph");
    app.scroll.transcript_scroll = original;
    app.scroll.transcript_autoscroll = false;
    for area in [narrow, Rect::new(0, 0, 85, 18), wide] {
        clamp_transcript_scroll(&mut app, area);
        let window = app.transcript_layout.view_window(
            &app,
            usize::from(area.width - 4),
            transcript_viewport_height(area),
        );
        let top = window.lines[0].to_string();
        assert!(top.contains("Case 124"), "{top}");
    }
    assert_eq!(app.current_scroll(), original);
    // A user scroll replaces the anchor. Following the bottom takes priority.
    app.scroll.transcript_scroll = 0;
    clamp_transcript_scroll(&mut app, narrow);
    assert_eq!(app.current_scroll(), 0);
    app.scroll_to_bottom_current();
    let max = clamp_transcript_scroll(&mut app, wide);
    assert_eq!(app.current_scroll(), max);
    assert!(app.transcript_autoscroll_enabled());
}

#[test]
fn consecutive_resizes_do_not_drift_or_force_follow() {
    let mut app = test_app();
    app.transcript.push(assistant(
        &"A long paragraph with 日本語 and spaces. ".repeat(120),
    ));
    let initial = Rect::new(0, 0, 62, 12);
    clamp_transcript_scroll(&mut app, initial);
    app.scroll.transcript_autoscroll = false;
    app.scroll.transcript_scroll = 27;
    for width in [65, 78, 70, 81, 92, 63] {
        clamp_transcript_scroll(&mut app, Rect::new(0, 0, width, 12));
    }
    let tall = Rect::new(0, 0, 90, 200);
    for _ in 0..2 {
        clamp_transcript_scroll(&mut app, tall);
        assert_eq!(app.current_scroll(), 0);
        assert!(!app.transcript_autoscroll_enabled());
    }
    clamp_transcript_scroll(&mut app, initial);
    assert_eq!(app.current_scroll(), 27);
}

#[test]
fn first_side_panel_fact_preserves_a_long_transcript_anchor() {
    use crate::todo::{TodoItem, TodoStatus};
    let mut app = test_app();
    app.transcript.push(assistant(&(0..10_000).map(|i|
        format!("**Record {i:05}**  Keep this line in view when the first fact takes space in the sidebar.")
    ).collect::<Vec<_>>().join("\n\n")));
    let screen = Rect::new(0, 0, 104, 26);
    let initial = crate::tui::layout::for_app(screen, &app);
    assert!(initial.sidebar.is_none());
    clamp_transcript_scroll(&mut app, initial.main);
    let rows = app
        .transcript_layout
        .all_lines(&app, usize::from(initial.main.width - 4));
    let anchor = rows
        .iter()
        .position(|row| row.to_string().contains("Record 05998"))
        .unwrap();
    drop(rows);
    app.scroll.transcript_scroll = anchor;
    app.scroll.transcript_autoscroll = false;
    app.todo.push(TodoItem {
        content: "Run tests".into(),
        status: TodoStatus::InProgress,
    });
    for width in [104, 103, 104] {
        let layout = crate::tui::layout::for_app(Rect::new(0, 0, width, 26), &app);
        assert_eq!(layout.sidebar.is_some(), width == 104);
        clamp_transcript_scroll(&mut app, layout.main);
        let window = app.transcript_layout.view_window(
            &app,
            usize::from(layout.main.width - 4),
            transcript_viewport_height(layout.main),
        );
        assert!(
            window.lines[0].to_string().contains("Record 05998"),
            "{}",
            window.lines[0]
        );
    }
}
