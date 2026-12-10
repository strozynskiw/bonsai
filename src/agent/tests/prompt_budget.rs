//! The static prompt budget adds up and lists every tool once (#265).

use std::sync::Arc;

use crate::tool::ToolRegistry;
use crate::tool::test_utils::TestFixture;

use super::Agent;
use super::mocks::{MockProvider, MockTool};

fn registry_with(names: &[&'static str]) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    for name in names {
        registry.register(Arc::new(MockTool::new(name, "ok")));
    }
    Arc::new(registry)
}

fn agent_with(tools: &[&'static str]) -> Agent {
    let fixture = TestFixture::new();
    Agent::builder(
        MockProvider::empty(),
        registry_with(tools),
        registry_with(&["read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap()
}

#[tokio::test]
async fn budget_totals_and_tools_are_consistent() {
    let agent = agent_with(&["read", "edit", "bash"]);
    let budget = agent.prompt_budget();
    assert_eq!(budget.mode, agent.mode.label());
    assert!(
        budget.persona_tokens > 0,
        "the coding persona is never empty"
    );
    let mut names: Vec<_> = budget.tools.iter().map(|tool| tool.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["bash", "edit", "read"]);
    assert_eq!(
        budget.tool_schema_tokens,
        budget.tools.iter().map(|tool| tool.tokens).sum::<usize>()
    );
    assert_eq!(
        budget.total_tokens,
        budget.persona_tokens + budget.project_context_tokens + budget.tool_schema_tokens
    );
    assert_eq!(budget.harness_digest.len(), 16);
}

#[tokio::test]
async fn digest_changes_with_tool_surface() {
    let larger = agent_with(&["read", "bash"]).prompt_budget();
    let smaller = agent_with(&["read"]).prompt_budget();
    assert_ne!(larger.harness_digest, smaller.harness_digest);
    assert!(smaller.tool_schema_tokens < larger.tool_schema_tokens);
}

#[tokio::test]
async fn coding_persona_stays_short() {
    let budget = agent_with(&["read"]).prompt_budget();
    assert!(
        budget.persona_tokens < 1_000,
        "the coding persona grew to {} tokens; tool guidance belongs in tool descriptions",
        budget.persona_tokens
    );
}

#[test]
fn coding_prompt_sections_are_separated_by_one_blank_line() {
    let prompt = super::super::prompts::coding_system_prompt();
    assert!(prompt.starts_with("You are Bonsai, a coding agent"));
    assert!(prompt.contains("in one turn.\n\nEfficiency"));
    assert!(prompt.contains("of its own.\n\nCommunication:"));
}
