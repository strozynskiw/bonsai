//! Scrolling, the sidebar and tool output.

use super::*;

fn context_report_with_ledger_rows(row_count: usize) -> crate::agent::ContextReport {
    let mut report = context_report();
    report.ledger = (0..row_count)
        .map(|index| crate::agent::ContextNode {
            id: format!("row-{index}").into(),
            kind: crate::agent::ContextNodeKind::ChatMessage,
            inclusion: crate::agent::ContextInclusion::Included,
            role: Some(crate::agent::ContextRole::User),
            label: format!("Message {index}"),
            tokens: 10,
            chars: 20,
            bytes: 20,
            source: crate::provider::TokenCounterKind::Heuristic,
            confidence: crate::provider::EstimateConfidence::Low,
            preview: String::new(),
            sources: Vec::new(),
            children: Vec::new(),
        })
        .collect();
    report
}

#[test]
fn clamp_scrolls_keeps_context_cursor_visible_below_header_lines() {
    let mut app = app();
    app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
        context_report_with_ledger_rows(48),
    )));
    app.focus = Focus::Modal;
    app.inspector_mut().unwrap().state.view_mode = crate::tui::app::ContextViewMode::Ledger;
    app.inspector_mut().unwrap().state.cursor = 42;

    let area = Rect::new(0, 0, 90, 18);
    clamp_scrolls(&mut app, area);

    let metrics = crate::tui::widgets::modal::context_modal_metrics(&app, area)
        .expect("context modal should report metrics");
    let selected_line = metrics
        .selected_line
        .expect("context ledger row should be selected");
    let visible_bottom = app
        .modal_ui
        .modal_scroll
        .saturating_add(metrics.body_height.saturating_sub(1));
    assert!(
        selected_line >= app.modal_ui.modal_scroll && selected_line <= visible_bottom,
        "selected line {selected_line} should be within {}..={visible_bottom}",
        app.modal_ui.modal_scroll
    );
}

#[test]
fn clamp_scrolls_preserves_manual_context_modal_page_scroll() {
    let mut app = app();
    app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
        context_report_with_ledger_rows(48),
    )));
    app.focus = Focus::Modal;
    app.inspector_mut().unwrap().state.view_mode = crate::tui::app::ContextViewMode::Ledger;
    app.inspector_mut().unwrap().state.cursor = 0;

    app.reduce(AppAction::Scroll(ScrollAction::ScrollModal(8)));
    let manual_scroll = app.modal_ui.modal_scroll;
    assert!(manual_scroll > 0, "fixture should scroll manually");

    clamp_scrolls(&mut app, Rect::new(0, 0, 90, 18));

    assert_eq!(app.modal_ui.modal_scroll, manual_scroll);
    assert!(app.context_state().manual_scroll);
}

#[test]
fn chat_page_tracks_viewport_after_resize_and_keeps_two_rows() {
    let mut app = app();
    app.transcript = vec![TranscriptItem::AssistantMessage {
        text: (0..400).map(|i| format!("row {i}\n\n")).collect(),
    }]
    .into();
    for area in [Rect::new(0, 0, 220, 65), Rect::new(0, 0, 104, 28)] {
        app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
        clamp_scrolls(&mut app, area);
        let before = app.scroll.transcript_scroll;
        let main = crate::tui::layout::split(area, app.surface()).main;
        app.reduce(AppAction::Scroll(ScrollAction::ComposerPage(-1)));
        clamp_scrolls(&mut app, area);
        assert_eq!(
            before - app.scroll.transcript_scroll,
            usize::from(main.height - 4)
        );
    }
}

#[test]
fn clamp_scrolls_clears_todo_focus_when_sidebar_is_hidden() {
    let mut app = app();
    app.focus = Focus::Todo;
    app.todo_focus_available = true;

    clamp_scrolls(&mut app, Rect::new(0, 0, 80, 24));

    assert_eq!(app.focus, Focus::Input);
    assert!(!app.todo_focus_available);
}

#[test]
fn clamp_scrolls_marks_todo_focus_available_when_sidebar_is_visible() {
    let mut app = app();

    clamp_scrolls(&mut app, Rect::new(0, 0, 120, 32));

    assert!(app.todo_focus_available);
}

#[test]
fn tall_tool_groups_reveal_the_selected_call_after_resize_and_arrow_navigation() {
    use crate::tui::app::ExecutionGroup;
    use crate::tui::event::{ExecutionGroupAction, TranscriptAction};
    use crate::tui::widgets::transcript::{ExecutionGroupRowHit, TranscriptHit, hit_at};

    for linear in [false, true] {
        let mut app = app();
        app.modes.screen_reader_mode = linear;
        let now = std::time::Instant::now();
        app.transcript
            .push(TranscriptItem::ExecutionGroup(ExecutionGroup {
                id: 8,
                tools: (0..20)
                    .map(|i| {
                        let mut tool = ToolActivity::new(
                            format!("call-{i}"),
                            "read".into(),
                            format!(r#"{{"path":"file-{i}.rs"}}"#),
                            now,
                        );
                        tool.status = ToolStatus::Succeeded;
                        tool.finished_at = Some(now);
                        tool.result = Some("one\ntwo\nthree".into());
                        tool
                    })
                    .collect(),
                finished_at: Some(now),
            }));
        let compact = Rect::new(0, 0, 74, 18);
        let visible = |app: &AppState, id: &str| {
            let main = crate::tui::layout::for_app(compact, app).main;
            (main.y+1..main.bottom()-1).any(|row| matches!(hit_at(app,main,main.x+2,row),
                Some(TranscriptHit::Group(ExecutionGroupRowHit::Tool { tool_id, .. })) if tool_id == id))
        };
        app.reduce(AppAction::Transcript(TranscriptAction::OpenToolDetail(
            "call-19".into(),
        )));
        clamp_scrolls(&mut app, Rect::new(0, 0, 144, 45));
        clamp_scrolls(&mut app, compact);
        app.dismiss_modal();
        clamp_scrolls(&mut app, compact);
        assert!(visible(&app, "call-19"));
        for (delta, id) in [(1, "call-0"), (-1, "call-19"), (-9, "call-10")] {
            app.reduce(AppAction::ExecutionGroup(
                ExecutionGroupAction::ExecutionGroupMoveSelection { delta },
            ));
            clamp_scrolls(&mut app, compact);
            assert!(visible(&app, id), "{id} linear={linear}");
        }
    }
}

#[test]
fn returning_from_review_keeps_the_sidebar_anchor_only_if_visible() {
    use crate::tui::widgets::sidebar::{enter_action, selected_link, step_link};

    let mut app = app();
    let mut edit = ToolActivity::new(
        "one".into(),
        "edit".into(),
        "{}".into(),
        std::time::Instant::now(),
    );
    edit.status = ToolStatus::Succeeded;
    edit.diff = Some(Box::new(crate::diff::build_file_diff(
        "src/parser.rs".into(),
        None,
        "new\n",
    )));
    app.transcript
        .push(crate::tui::app::TranscriptItem::ToolActivity(edit));
    let wide = Rect::new(0, 0, 104, 26);
    let narrow = Rect::new(0, 0, 52, 16);
    app.focus = Focus::Todo;
    clamp_scrolls(&mut app, wide);
    step_link(&mut app, true);
    step_link(&mut app, true);
    let link = selected_link(&app).unwrap();
    for area in [wide, narrow] {
        app.reduce(link.into());
        assert_eq!(app.focus, Focus::Modal);
        clamp_scrolls(&mut app, narrow);
        assert!(enter_action(&app).is_none());
        clamp_scrolls(&mut app, area);
        app.dismiss_modal();
        clamp_scrolls(&mut app, area);
        if area == wide {
            assert_eq!(app.focus, Focus::Todo);
            assert_eq!(selected_link(&app), Some(link));
        } else {
            assert_eq!(app.focus, Focus::Input);
            clamp_scrolls(&mut app, wide);
            assert!(selected_link(&app).is_none());
        }
    }
}

#[test]
fn keyboard_reaches_sidebar_links_below_tasks_without_sending_a_draft() {
    use crate::todo::{TodoItem, TodoStatus};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crate::tui::widgets::sidebar::{Link, selected_link};
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    let mut app = app();
    app.focus = Focus::Todo;
    app.todo = (0..35)
        .map(|id| TodoItem {
            content: format!("Run test {id}"),
            status: TodoStatus::Pending,
        })
        .collect();
    let area = Rect::new(0, 0, 104, 18);
    let press = |app: &mut AppState, code| {
        let KeyIntent::Action(action) = map_key(KeyEvent::new(code, KeyModifiers::NONE), app)
        else {
            panic!("expected action for {code:?}")
        };
        app.reduce(action);
        clamp_scrolls(app, area);
    };
    clamp_scrolls(&mut app, area);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.scroll.sidebar_scroll, 1);
    assert_eq!(selected_link(&app), None);
    let sidebar = crate::tui::layout::for_app(area, &app).sidebar.unwrap();
    let jump = |app: &AppState| crate::tui::widgets::sidebar::task_jump(app, sidebar);
    assert_eq!(jump(&app).unwrap().1.trim(), "Enter ↑ Task 1");
    press(&mut app, KeyCode::Enter);
    assert!(app.scroll.sidebar_follow);
    assert_eq!(app.scroll.sidebar_scroll, 0);
    assert!(jump(&app).is_none());
    press(&mut app, KeyCode::End);
    let bottom = app.scroll.sidebar_scroll;
    press(&mut app, KeyCode::Down);
    assert_eq!(selected_link(&app), Some(Link::DraftNextStep));
    assert!(jump(&app).is_none());
    press(&mut app, KeyCode::Up);
    assert_eq!(selected_link(&app), None);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.scroll.sidebar_scroll, bottom - 1);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let repeated =
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    assert!(matches!(map_key(repeated, &app), KeyIntent::Noop));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.focus, Focus::Input);
    assert!(app.input().contains("Run test 0"));
    assert!(matches!(map_key(repeated, &app), KeyIntent::Noop));
    assert!(matches!(
        map_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &app),
        KeyIntent::Submit
    ));
}

#[test]
fn sidebar_follows_the_current_task_across_resize_until_manual_scroll() {
    use crate::todo::{TodoItem, TodoStatus};

    let mut app = app();
    // A long list with the in-progress item far below the viewport.
    app.todo = (0..80)
        .map(|idx| TodoItem {
            content: format!("Task {idx}"),
            status: if idx == 60 {
                TodoStatus::InProgress
            } else {
                TodoStatus::Pending
            },
        })
        .collect();
    let compact = Rect::new(0, 0, 104, 16);
    let large = Rect::new(0, 0, 144, 100);
    clamp_scrolls(&mut app, large);
    assert_eq!(app.scroll.sidebar_scroll, 0);
    // Passing through a terminal with no sidebar must not lose the task.
    clamp_scrolls(&mut app, Rect::new(0, 0, 80, 24));
    assert_eq!(app.scroll.sidebar_scroll, 0);
    clamp_scrolls(&mut app, compact);
    assert_eq!(app.scroll.sidebar_scroll, 60);

    use crate::tui::event::ScrollAction;
    app.reduce(AppAction::Scroll(ScrollAction::ScrollSidebar(-2)));
    clamp_scrolls(&mut app, compact);
    assert_eq!(app.scroll.sidebar_scroll, 58);
    app.reduce(AppAction::Scroll(ScrollAction::SetSidebarScroll(0)));
    clamp_scrolls(&mut app, large);
    clamp_scrolls(&mut app, compact);
    assert_eq!(app.scroll.sidebar_scroll, 0);

    // Returning to the task resumes tracking through subsequent resizes.
    use crate::tui::widgets::sidebar::task_jump;
    let side = crate::tui::layout::for_app(compact, &app).sidebar.unwrap();
    let (button, label) = task_jump(&app, side).unwrap();
    assert_eq!(label.trim(), "↓ Task 61");
    assert_eq!(button.y, side.bottom() - 1);
    assert_eq!(button.x, side.x + 1);
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let click = |col| {
        crate::tui::mouse::map_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row: button.y,
                modifiers: KeyModifiers::NONE,
            },
            &app,
            compact,
        )
    };
    assert!(!matches!(
        click(button.right()),
        Some(AppAction::Scroll(ScrollAction::FollowSidebar))
    ));
    let action = click(button.right() - 1).unwrap();
    assert!(matches!(
        action,
        AppAction::Scroll(ScrollAction::FollowSidebar)
    ));
    app.reduce(action);
    assert_eq!(app.focus, Focus::Input);
    clamp_scrolls(&mut app, compact);
    assert!(task_jump(&app, side).is_none());
    assert_eq!(app.scroll.sidebar_scroll, 60);
    clamp_scrolls(&mut app, large);
    clamp_scrolls(&mut app, compact);
    assert_eq!(app.scroll.sidebar_scroll, 60);
}

#[test]
fn paused_tool_output_tracks_the_frame_after_backend_resize() {
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = app();
    let mut tool = ToolActivity::new(
        "checks".into(),
        "bash".into(),
        r#"{"command":"sh check.sh"}"#.into(),
        Instant::now(),
    );
    tool.result = Some((1..=80)
        .map(|i| format!("test parser::case_{i} ... ok    verifies that the original indentation survives a round trip"))
        .collect::<Vec<_>>().join("\n"));
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.modal = Some(ModalKind::Detail(
        crate::tui::event::DetailModal::ToolDetail {
            tool_id: "checks".into(),
        },
    ));
    app.modal_ui.tool_paused = true;
    app.modal_ui.modal_scroll = 34;

    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    // Change the backend only. Ratatui discovers the new dimensions in draw.
    for (width, height) in [(120, 32), (76, 19), (40, 10), (120, 32)] {
        terminal.backend_mut().resize(width, height);
        let frame = terminal
            .draw(|frame| draw_app_frame(frame, &mut app))
            .unwrap();
        let text: String = frame
            .buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            text.contains("case_35 ..."),
            "lost paused line at {width}x{height}"
        );
    }
    assert_eq!(app.modal_ui.modal_scroll, 34);
}

#[test]
fn tool_find_follows_the_selected_occurrence_not_the_stream_or_the_composer() {
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend, style::Modifier};
    let mut app = crate::tui::test_utils::input_app_with_text("draft");
    let mut tool = ToolActivity::new(
        "checks".into(),
        "bash".into(),
        r#"{"command":"make test"}"#.into(),
        Instant::now(),
    );
    let prefix = format!("{}{} ", "warmup\n".repeat(12), "界".repeat(152));
    let output = format!("{prefix}Q1.[4] Q1.[4]\n{}", "tail\n".repeat(35));
    tool.result = Some(output.clone());
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(AppAction::Transcript(TranscriptAction::OpenToolDetail(
        "checks".into(),
    )));
    let press = |app: &mut AppState, key, mods| {
        let KeyIntent::Action(action) = map_key(KeyEvent::new(key, mods), app) else {
            panic!("unbound {key:?}")
        };
        app.reduce(action);
    };
    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    let mut draw = |app: &mut AppState, width, height| {
        terminal.backend_mut().resize(width, height);
        let frame = terminal.draw(|frame| draw_app_frame(frame, app)).unwrap();
        let text: String = frame.buffer.content().iter().map(|c| c.symbol()).collect();
        let marked: String = frame
            .buffer
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::UNDERLINED))
            .map(|cell| cell.symbol())
            .collect();
        (text, marked)
    };
    let plain = KeyModifiers::NONE;
    draw(&mut app, 120, 32);
    press(&mut app, KeyCode::F(7), plain);
    for c in "q1.[4]".chars() {
        press(&mut app, KeyCode::Char(c), plain);
    }
    for (width, height) in [(120, 32), (76, 19), (40, 10)] {
        let (text, marked) = draw(&mut app, width, height);
        assert!(text.contains("1/2"), "{text}");
        assert!(marked.contains("Q1.[4]"), "{marked}");
    }
    press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    assert!(draw(&mut app, 76, 19).0.contains("2/2"));
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolResult {
        id: "checks".into(),
        result: Box::new(crate::protocol::ToolResult::legacy(
            format!("{output}Q1.[4]"),
            crate::output::ToolExecutionStatus::Succeeded,
        )),
        observed_at: Instant::now(),
        observed_at_ms: crate::util::time::now_ms(),
    })));
    let (text, marked) = draw(&mut app, 76, 19);
    assert!(text.contains("2/3") && marked.contains("Q1.[4]"));
    press(&mut app, KeyCode::Home, plain);
    assert!(draw(&mut app, 76, 19).0.contains("warmup"));
    press(&mut app, KeyCode::Enter, plain);
    assert!(draw(&mut app, 76, 19).0.contains("3/3"));
    press(&mut app, KeyCode::Down, plain);
    assert!(draw(&mut app, 76, 19).0.contains("1/3"));
    press(&mut app, KeyCode::Esc, plain);
    assert!(draw(&mut app, 76, 19).0.contains("Q1.[4]"));
    assert!(app.modal_ui.tool_find.is_none());
    press(&mut app, KeyCode::Char('/'), plain);
    app.reduce(
        crate::tui::tool_find::Action::Edit(crate::tui::filter::Edit::Paste("tail\n/exit".into()))
            .into(),
    );
    assert!(draw(&mut app, 76, 19).0.contains("1/35"));
    press(&mut app, KeyCode::Tab, plain);
    assert!(app.modal_ui.tool_find.is_none());
    assert!(draw(&mut app, 76, 19).0.contains("make test"));
    press(&mut app, KeyCode::Esc, plain);
    assert!(app.modal.is_none());
    assert_eq!(app.input(), "draft");
}

#[test]
fn paused_results_survive_tail_rotation_until_end_reveals_the_saved_ending() {
    use crate::protocol::{OutputTruncation, ToolExecutionStatus, ToolResult, ToolResultContent};
    use crate::tui::event::ToolTab;
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = app();
    let mut tool = ToolActivity::new(
        "checks".into(),
        "bash".into(),
        r#"{"command":"make test"}"#.into(),
        Instant::now(),
    );
    tool.result = Some("[authorization] allow\n\nhead\nreading here".into());
    app.transcript.push(TranscriptItem::ToolActivity(tool));
    app.reduce(AppAction::Transcript(TranscriptAction::OpenToolDetail(
        "checks".into(),
    )));
    let draw = |app: &mut AppState| -> String {
        let mut term = Terminal::new(TestBackend::new(76, 19)).unwrap();
        term.draw(|frame| draw_app_frame(frame, app))
            .unwrap()
            .buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    };
    let select = |tab| AppAction::Transcript(TranscriptAction::SelectToolTab(tab));
    app.reduce(AppAction::Scroll(ScrollAction::ScrollModal(i16::MIN)));
    app.reduce(select(ToolTab::Raw));
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolOutput {
        id: "checks".into(),
        output: "head\nnew tail".into(),
        updated_at: Instant::now(),
    })));
    assert!(draw(&mut app).contains("new tail"));
    app.reduce(select(ToolTab::Results));
    let paused = draw(&mut app);
    assert!(paused.contains("reading here") && !paused.contains("[authorization]"));

    let mut result = ToolResult::legacy("short".into(), ToolExecutionStatus::Succeeded);
    result.content = ToolResultContent::Command {
        rendered: concat!(
            "head\nFull output saved to: log.txt\n\n[Command summary]\n",
            "command: make test\nexit_code: 0\ntimed_out: false\nduration: 1s\n",
            "stdout_bytes: 42000\nstderr_bytes: 0\ncombined_output_chars: 42000\n",
            "saved_output: log.txt\nlast_output:\nAll tests passed"
        )
        .into(),
        stdout: "head".into(),
        stderr: String::new(),
        exit_code: Some(0),
        timed_out: false,
        truncation: Some(OutputTruncation {
            path: "log.txt".into(),
            total_chars: 42000,
            preview_chars: 4,
        }),
    };
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolResult {
        id: "checks".into(),
        result: Box::new(result),
        observed_at: Instant::now(),
        observed_at_ms: crate::util::time::now_ms(),
    })));
    let paused = draw(&mut app);
    assert!(paused.contains("reading here") && paused.contains("End latest"));
    app.reduce(AppAction::Scroll(ScrollAction::ScrollModal(i16::MAX)));
    let latest = draw(&mut app);
    assert!(latest.contains("Full output saved to: log.txt"));
    assert!(latest.contains("All tests passed") && !latest.contains("stdout_bytes"));
    assert!(!latest.contains("reading here"));
}

#[test]
fn finishing_bash_preserves_pause_or_follows_the_last_line_while_away() {
    use crate::tui::event::{ToolTab, TranscriptAction};
    let select = |tab| AppAction::Transcript(TranscriptAction::SelectToolTab(tab));
    let area = Rect::new(0, 0, 80, 20);
    for pause in [false, true] {
        let mut app = app();
        let mut tool = ToolActivity::new(
            "checks".into(),
            "bash".into(),
            r#"{"command":"make test"}"#.into(),
            Instant::now(),
        );
        tool.result = Some("running\n".repeat(50));
        app.transcript.push(TranscriptItem::ToolActivity(tool));
        let open = || AppAction::Transcript(TranscriptAction::OpenToolDetail("checks".into()));
        app.reduce(open());
        clamp_scrolls(&mut app, area);
        if pause {
            app.reduce(AppAction::Scroll(ScrollAction::ScrollModal(-8)));
        }
        let reading = app.modal_ui.modal_scroll;
        assert!(reading > 0);
        app.reduce(select(ToolTab::Command));
        app.reduce(AppAction::Scroll(ScrollAction::ScrollModal(if pause {
            i16::MAX
        } else {
            -1
        })));
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolResult {
            id: "checks".into(),
            result: Box::new(crate::protocol::ToolResult::legacy(
                "running\n".repeat(80),
                crate::output::ToolExecutionStatus::Succeeded,
            )),
            observed_at: Instant::now(),
            observed_at_ms: crate::util::time::now_ms(),
        })));
        app.reduce(select(ToolTab::Results));
        clamp_scrolls(&mut app, area);
        let last = crate::tui::widgets::modal::max_modal_scroll(&app, area).unwrap();
        assert!(last > reading);
        assert_eq!(
            app.modal_ui.modal_scroll,
            if pause { reading } else { last }
        );
        app.reduce(select(ToolTab::Raw));
        app.dismiss_modal();
        app.reduce(open());
        clamp_scrolls(&mut app, area);
        assert_eq!(app.modal_ui.modal_scroll, 0);
        assert!(!app.modal_ui.tool_paused);
    }
}

#[test]
fn tool_detail_modal_scroll_is_clamped_to_rendered_content() {
    let mut app = app();
    let now = Instant::now();
    let result = (1..=40)
        .map(|line| format!("{line}: {}", "long wrapped output ".repeat(8)))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript
        .push(TranscriptItem::ToolActivity(ToolActivity {
            id: "call-1".to_string(),
            name: "read".to_string(),
            arguments: r#"{"path":"src/main.rs"}"#.to_string(),
            delegated_model: None,
            tool_result: None,
            status: ToolStatus::Succeeded,
            result: Some(result),
            diff: None,
            started_at: now,
            finished_at: Some(now),
            timing: Default::default(),
        }));
    app.modal = Some(ModalKind::Detail(
        crate::tui::event::DetailModal::ToolDetail {
            tool_id: "call-1".to_string(),
        },
    ));

    for _ in 0..20 {
        app.reduce(AppAction::Scroll(ScrollAction::ScrollModal(8)));
    }

    let area = Rect::new(0, 0, 80, 18);
    let max_scroll = crate::tui::widgets::modal::max_modal_scroll(&app, area)
        .expect("tool detail should report a max scroll");
    assert!(max_scroll > 0, "fixture should be scrollable");
    assert!(
        app.modal_ui.modal_scroll > max_scroll,
        "fixture should overscroll"
    );

    clamp_scrolls(&mut app, area);

    assert_eq!(app.modal_ui.modal_scroll, max_scroll);
}

#[test]
fn finishing_a_fast_run_applies_deferred_results_before_closing_the_group() {
    let mut app = app();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let now = Instant::now();
    for n in 0..4 {
        tx.send(UiEvent::ToolStarted {
            id: n.to_string(),
            name: "edit".into(),
            arguments: "{}".into(),
            started_at: now,
            started_at_ms: 10,
        })
        .unwrap();
        tx.send(UiEvent::ToolResult {
            id: n.to_string(),
            result: Box::new(crate::protocol::ToolResult::legacy(
                "ok".into(),
                crate::output::ToolExecutionStatus::Succeeded,
            )),
            observed_at: now,
            observed_at_ms: 11,
        })
        .unwrap();
    }
    let mut deferred = None;
    apply_ui_events_for_frame(&mut app, &mut rx, &mut deferred, &mut Vec::new());
    assert!(deferred.is_some());
    flush_finished_run_output(&mut app, &mut rx, &mut deferred);
    assert!(deferred.is_none() && rx.is_empty());
    let group = app.execution_group(1).unwrap();
    assert_eq!(group.tools.len(), 4);
    assert!(
        group
            .tools
            .iter()
            .all(|tool| tool.status == crate::tui::app::ToolStatus::Succeeded)
    );
}

#[test]
fn ui_event_drain_renders_started_tools_before_queued_finishes() {
    let mut app = app();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let now = Instant::now();
    tx.send(UiEvent::ToolStarted {
        id: "call-1".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"sleep 1"}"#.to_string(),
        started_at: now,
        started_at_ms: crate::util::time::now_ms(),
    })
    .expect("tool start should enqueue");
    tx.send(UiEvent::ToolStarted {
        id: "call-2".to_string(),
        name: "read".to_string(),
        arguments: r#"{"path":"src/main.rs"}"#.to_string(),
        started_at: now,
        started_at_ms: crate::util::time::now_ms(),
    })
    .expect("second tool start should enqueue");
    tx.send(UiEvent::ToolResult {
        id: "call-1".to_string(),
        result: Box::new(crate::protocol::ToolResult::legacy(
            "ok".to_string(),
            crate::output::ToolExecutionStatus::Succeeded,
        )),
        observed_at: now,
        observed_at_ms: crate::util::time::now_ms(),
    })
    .expect("tool finish should enqueue");

    let mut deferred = None;
    apply_ui_events_for_frame(&mut app, &mut rx, &mut deferred, &mut Vec::new());

    let group = app.execution_group(1).expect("group should exist");
    assert_eq!(group.tools.len(), 2);
    assert!(
        group
            .tools
            .iter()
            .all(|activity| matches!(activity.status, crate::tui::app::ToolStatus::Running)),
        "started tools should get one rendered frame before queued finishes apply"
    );
    assert!(
        matches!(deferred, Some(UiEvent::ToolResult { ref result, .. })
        if result.status == crate::output::ToolExecutionStatus::Succeeded)
    );

    apply_ui_events_for_frame(&mut app, &mut rx, &mut deferred, &mut Vec::new());
    let group = app.execution_group(1).expect("group should still exist");
    let first = group
        .tools
        .iter()
        .find(|activity| activity.id == "call-1")
        .expect("first tool should exist");
    assert!(matches!(
        first.status,
        crate::tui::app::ToolStatus::Succeeded
    ));
}
