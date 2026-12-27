use super::*;
use crate::agent::{ContextInclusion, ContextNode, ContextNodeKind, ContextReport, ContextRole};
use crate::context_view::{
    CompactionEvent, ContextControlAction, ContextSourceKind, ContextSourceRef,
};
use crate::tui::event::{AppAction, ContextAction};

fn node(id: &str, kind: ContextNodeKind, label: &str, tokens: usize) -> ContextNode {
    ContextNode {
        id: id.into(),
        kind,
        inclusion: ContextInclusion::Included,
        role: None,
        label: label.to_string(),
        tokens,
        chars: 0,
        bytes: 0,
        source: crate::provider::TokenCounterKind::Heuristic,
        confidence: crate::provider::EstimateConfidence::Low,
        preview: format!("preview of {label}"),
        sources: Vec::new(),
        children: Vec::new(),
    }
}

fn call(id: &str, tool: &str, target: &str, tokens: usize) -> ContextNode {
    let mut input = node(
        &format!("{id}-input"),
        ContextNodeKind::ToolInput,
        "input",
        0,
    );
    input.sources = vec![
        ContextSourceRef::new(ContextSourceKind::ToolInput, id, "assistant tool call")
            .with_detail(target),
    ];
    let mut call = node(
        id,
        ContextNodeKind::ToolCall,
        &format!("{tool} · {id}"),
        tokens,
    );
    call.children = vec![input];
    call
}

fn root(id: &str, kind: ContextNodeKind, children: Vec<ContextNode>) -> ContextNode {
    let mut root = node(
        id,
        kind,
        id,
        children.iter().map(|child| child.tokens).sum(),
    );
    root.children = children;
    root
}

fn report() -> ContextReport {
    let mut prompt = node("msg-0", ContextNodeKind::Persona, "Persona", 11_000);
    prompt.role = Some(ContextRole::System);
    let mut question = node(
        "msg-1",
        ContextNodeKind::ChatMessage,
        "User message 1",
        3_000,
    );
    question.role = Some(ContextRole::User);
    question.preview = "Please fix the parser".to_string();
    ContextReport {
        budget_tokens: 100_000,
        prompt_estimate_tokens: 60_000,
        auto_compaction_tokens: 80_000,
        ledger: vec![
            root("root-system", ContextNodeKind::SystemRoot, vec![prompt]),
            root("root-chat", ContextNodeKind::ChatRoot, vec![question]),
            root(
                "root-tools",
                ContextNodeKind::ToolsRoot,
                vec![
                    call("tool-1", "read", "src/tui/view.rs", 26_000),
                    call("tool-2", "read", "docs/server.md", 6_000),
                    call("tool-3", "bash", "cargo test --locked", 14_000),
                ],
            ),
        ],
        on_demand_tools: vec!["web_fetch".to_string(), "lsp".to_string()],
        ..ContextReport::default()
    }
}

fn app_with(report: ContextReport) -> AppState {
    let mut app = AppState::new("codex", "gpt-5".to_string(), ".".to_string(), None);
    app.modal = Some(ModalKind::Detail(crate::tui::event::DetailModal::context(
        report,
    )));
    app
}

fn press(app: &mut AppState, action: ContextAction) {
    app.reduce(AppAction::Context(action));
}

fn draw(app: &AppState, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let report = &app.inspector().unwrap().report;
    terminal
        .draw(|frame| render_context(frame, area, app, report))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| row_text(buffer, y).trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn line_with<'a>(text: &'a str, needle: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is missing:\n{text}"))
}

#[test]
fn the_overview_answers_how_full_and_with_what() {
    for (width, height) in [(72, 22), (120, 40)] {
        let text = draw(&app_with(report()), width, height);
        assert!(line_with(&text, "60% used").contains("~60k of 100k tokens"));
        line_with(&text, "20k left until automatic compaction");
        for (label, tokens, share) in [
            ("Files read", "32k", "32%"),
            ("Tool output", "14k", "14%"),
            ("System prompt", "11k", "11%"),
            ("Messages", "3k", "3%"),
            ("Free space", "40k", "40%"),
        ] {
            let line = line_with(&text, label);
            assert!(line.contains(tokens) && line.contains(share), "{line}");
        }
        // Largest first.
        assert!(text.find("Files read") < text.find("Tool output"));
        assert!(text.find("Tool output") < text.find("System prompt"));
        // What has no known size gets no number.
        assert!(line_with(&text, "2 more tools").contains('—'));
        // The technical words wait behind Tab.
        for technical in ["tiktoken", "cache", "estimator", "drivers", "msg-0"] {
            assert!(!text.contains(technical), "{technical}:\n{text}");
        }
        assert!(text.contains("Tab details") && text.contains("Esc close"));
    }
}

#[test]
fn opening_a_category_lists_its_items_and_an_item_shows_its_start() {
    let mut app = app_with(report());
    assert!(!draw(&app, 80, 24).contains("src/tui/view.rs"));
    press(&mut app, ContextAction::ContextToggleSelected);
    let text = draw(&app, 80, 30);
    assert!(line_with(&text, "src/tui/view.rs").contains("[ ]"));
    assert!(line_with(&text, "src/tui/view.rs").contains("26k"));
    press(&mut app, ContextAction::ContextMove(1));
    press(&mut app, ContextAction::ContextToggleSelected);
    line_with(&draw(&app, 80, 30), "preview of read");

    // Left closes the preview, then goes up, then closes the category.
    for _ in 0..3 {
        press(&mut app, ContextAction::ContextCollapseSelected);
    }
    assert!(!draw(&app, 80, 30).contains("src/tui/view.rs"));
}

#[test]
fn ticked_rows_say_what_they_would_free() {
    let mut app = app_with(report());
    press(&mut app, ContextAction::ContextTickHinted);
    let text = draw(&app, 100, 40);
    for name in ["src/tui/view.rs", "docs/server.md", "bash: cargo test"] {
        assert!(line_with(&text, name).contains("[x]"), "{text}");
    }
    line_with(&text, "3 ticked. Shorten frees up to 46k: 60% becomes 14%.");

    let (items, edit) = app
        .inspector()
        .unwrap()
        .overview_edit(ContextControlAction::ToggleStub)
        .unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(edit, crate::context_view::ContextEdit::Shorten(true));
}

#[test]
fn an_action_that_cannot_work_says_why() {
    let mut app = app_with(report());
    let view = app.inspector().unwrap();
    assert!(
        view.overview_edit(ContextControlAction::ToggleStub)
            .unwrap_err()
            .contains("Open a category")
    );
    press(&mut app, ContextAction::ContextTickSelected);
    line_with(&draw(&app, 80, 24), "Open a category with Enter");

    // A message can be left out but not shortened.
    let view = app.inspector_mut().unwrap();
    view.state.overview.ticked.insert("msg-1".to_string());
    assert!(
        view.overview_edit(ContextControlAction::ToggleDropNextTurn)
            .is_ok()
    );
    assert!(
        view.overview_edit(ContextControlAction::ToggleStub)
            .is_err()
    );
}

#[test]
fn a_refresh_keeps_the_cursor_on_the_same_row() {
    let mut app = app_with(report());
    press(&mut app, ContextAction::ContextMove(1));
    let selected = app.inspector().unwrap().selected_overview_row();
    // The first category shrinks, so "Tool output" moves to the top.
    let mut smaller = report();
    smaller.ledger[2].children[0].tokens = 500;
    press(
        &mut app,
        ContextAction::RefreshContextModal(Box::new(smaller)),
    );
    let view = app.inspector().unwrap();
    assert_eq!(view.selected_overview_row(), selected);
    assert_eq!(view.state.overview.cursor, 0);
}

#[test]
fn compacting_asks_first() {
    let mut app = app_with(report());
    press(&mut app, ContextAction::ContextCompact);
    assert!(app.context_state().overview.confirm_compact);
    line_with(&draw(&app, 100, 30), "Press c again to compact");
    // Doing anything else takes the question back.
    press(&mut app, ContextAction::ContextMove(1));
    assert!(!app.context_state().overview.confirm_compact);
}

#[test]
fn the_last_compaction_is_shown_once_there_was_one() {
    assert!(!draw(&app_with(report()), 80, 24).contains("compacted"));
    let mut compacted = report();
    compacted.compaction_events.push(CompactionEvent {
        occurred_at_ms: crate::util::time::now_ms() - 15 * 60_000,
        ..CompactionEvent::default()
    });
    line_with(&draw(&app_with(compacted), 80, 24), "compacted 15 min ago");
}

#[test]
fn an_empty_or_overfull_window_still_draws() {
    for (used, limit) in [(0, 0), (0, 100_000), (150_000, 100_000)] {
        let mut odd = report();
        odd.prompt_estimate_tokens = used;
        odd.budget_tokens = limit;
        odd.auto_compaction_tokens = limit / 2;
        assert!(draw(&app_with(odd), 40, 12).contains("used"));
    }
    assert!(draw(&app_with(ContextReport::default()), 80, 24).contains("Free space"));
}
