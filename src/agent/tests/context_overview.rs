use super::*;
use crate::context_view::{ContextCategory, ContextEdit, ContextHint, ContextOverview};

const READ_BYTES: usize = 24_000;

/// A chat with one file read and two calls in one exchange.
fn working_agent(fixture: &TestFixture) -> Agent {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(MockTool::new("read", "")));
    registry.register(Arc::new(MockTool::new("mcp__github__list_issues", "")));
    let mut agent = Agent::new(
        MockProvider::empty(),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.push_message(test_user_message("look at the parser"));
    for (id, name, arguments, result) in [
        (
            "read-1",
            "read",
            r#"{"path":"src/parser.rs"}"#,
            "let word = 1;\n".repeat(READ_BYTES / 14),
        ),
        (
            "bash-1",
            "bash",
            r#"{"command":"cargo test"}"#,
            "test passed\n".repeat(400),
        ),
    ] {
        agent.push_message(assistant_tool_call_message(id, name, arguments));
        agent.push_message(tool_result_message(id, &result));
    }
    agent
}

fn tokens_in(overview: &ContextOverview, category: ContextCategory) -> usize {
    overview
        .categories
        .iter()
        .find(|group| group.category == category)
        .map_or(0, |group| group.tokens)
}

#[tokio::test]
async fn categories_add_up_to_what_the_next_request_sends() {
    let fixture = TestFixture::new();
    let agent = working_agent(&fixture);
    let report = agent.context_report();
    let overview = ContextOverview::from_report(&report);

    let sum = overview
        .categories
        .iter()
        .map(|group| group.tokens)
        .sum::<usize>();
    // The provider's framing can also make the total smaller than its parts.
    assert!(sum >= overview.used, "{overview:#?}");
    assert!(sum - overview.used <= overview.used / 50, "{overview:#?}");
    assert_eq!(overview.used, report.used_tokens());

    // One row belongs to one category, and the largest category comes first.
    let mut ids = overview.items().map(|item| &item.id).collect::<Vec<_>>();
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count);
    assert_eq!(overview.categories[0].category, ContextCategory::Files);
}

#[tokio::test]
async fn rows_are_named_by_what_they_hold_not_by_call_ids() {
    let fixture = TestFixture::new();
    let overview = ContextOverview::from_report(&working_agent(&fixture).context_report());
    let labels = overview
        .items()
        .map(|item| (item.kind.as_str(), item.label.as_str()))
        .collect::<Vec<_>>();
    for expected in [
        ("read", "src/parser.rs"),
        ("bash", "cargo test"),
        ("you", "look at the parser"),
        ("", "discover_tools"),
    ] {
        assert!(labels.contains(&expected), "{expected:?} in {labels:?}");
    }
    assert!(tokens_in(&overview, ContextCategory::BuiltInTools) > 0);
    // A new run sends this one only once it is needed, so it has no size yet.
    assert_eq!(tokens_in(&overview, ContextCategory::McpTools), 0);
    assert_eq!(overview.on_demand, ["github list_issues"]);
}

#[tokio::test]
async fn ticked_rows_change_together_and_the_change_can_be_taken_back() {
    let fixture = TestFixture::new();
    let mut agent = working_agent(&fixture);
    let before = agent.context_report().used_tokens();
    let rows = ["tool-read-1".to_string(), "tool-bash-1".to_string()];

    for edit in [ContextEdit::Shorten(true), ContextEdit::LeaveOut(true)] {
        assert_eq!(agent.apply_context_edit(&rows, edit), rows);
        // Asking again for the same outcome never flips it back.
        assert!(agent.apply_context_edit(&rows, edit).is_empty());
        assert!(agent.context_report().used_tokens() < before / 2);

        let undo = edit.inverse().unwrap();
        assert_eq!(agent.apply_context_edit(&rows, undo), rows);
        assert_eq!(agent.context_report().used_tokens(), before);
    }
    assert!(ContextEdit::Restore.inverse().is_none());
}

#[tokio::test]
async fn calls_of_one_exchange_are_left_out_once() {
    let mut agent = compaction::tool_exchange_control_agent(false).await;
    let rows = ["tool-a".to_string(), "tool-b".to_string()];
    // The first row already takes its whole exchange with it.
    assert_eq!(
        agent.apply_context_edit(&rows, ContextEdit::LeaveOut(true)),
        ["tool-a"]
    );
    let overview = ContextOverview::from_report(&agent.context_report());
    for id in rows {
        let item = overview.item(&id).unwrap();
        assert!(item.state.drop_next_turn, "{item:?}");
        assert_eq!(item.counted_tokens(), 0);
    }
}

#[tokio::test]
async fn a_hint_appears_only_when_cleaning_up_is_worth_it() {
    let fixture = TestFixture::new();
    let mut agent = working_agent(&fixture);
    let mut report = agent.context_report();
    report.budget_tokens = 1_000_000;
    assert_eq!(ContextOverview::from_report(&report).hint, None);

    report.budget_tokens = report.used_tokens() * 2;
    let overview = ContextOverview::from_report(&report);
    let Some(ContextHint::LargeResults { ids, .. }) = &overview.hint else {
        panic!("no hint: {:?}", overview.hint);
    };
    assert!(ids.contains(&"tool-read-1".to_string()));

    // Once they are short there is nothing left to suggest.
    agent.apply_context_edit(ids, ContextEdit::Shorten(true));
    let mut report = agent.context_report();
    report.budget_tokens = overview.limit;
    let hint = ContextOverview::from_report(&report).hint;
    assert!(
        !matches!(&hint, Some(ContextHint::LargeResults { ids, .. }) if ids.contains(&"tool-read-1".to_string())),
        "{hint:?}"
    );
}

#[tokio::test]
async fn plain_text_summary_names_the_same_categories() {
    let fixture = TestFixture::new();
    let report = working_agent(&fixture).context_report();
    let text = report.summary_text();
    for group in &ContextOverview::from_report(&report).categories {
        assert!(text.contains(group.category.label()), "{text}");
    }
    assert!(text.contains("Free space"), "{text}");
}
