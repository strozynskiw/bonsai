//! The static prompt budget adds up, lists every tool once, and records the
//! harness profile the agent runs with (#265).

use std::sync::Arc;

use crate::harness_profile::HarnessProfile;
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

#[tokio::test]
async fn budget_totals_and_tools_are_consistent() {
    let fixture = TestFixture::new();
    let agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&["read", "edit", "bash"]),
        registry_with(&["read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .harness_profile(HarnessProfile::Lean)
    .build()
    .unwrap();

    let budget = agent.prompt_budget();
    assert_eq!(budget.harness_profile, "lean");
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
async fn digest_changes_with_tool_surface_not_profile_label_alone() {
    let fixture = TestFixture::new();
    let build = |tools: &[&'static str], profile| {
        Agent::builder(
            MockProvider::empty(),
            registry_with(tools),
            registry_with(&["read"]),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .harness_profile(profile)
        .build()
        .unwrap()
        .prompt_budget()
    };
    let full = build(&["read", "bash"], HarnessProfile::Full);
    let smaller = build(&["read"], HarnessProfile::Full);
    assert_ne!(full.harness_digest, smaller.harness_digest);
    assert!(smaller.tool_schema_tokens < full.tool_schema_tokens);
}

#[tokio::test]
async fn lean_profile_swaps_in_the_short_coding_persona() {
    let fixture = TestFixture::new();
    let mut agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&["read", "edit", "bash"]),
        registry_with(&["read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();
    let full = agent.prompt_budget();

    assert!(agent.set_harness_profile(HarnessProfile::Lean));
    let lean = agent.prompt_budget();
    assert!(
        lean.persona_tokens * 3 < full.persona_tokens,
        "lean persona ({}) should be well under a third of full ({})",
        lean.persona_tokens,
        full.persona_tokens
    );
    assert_ne!(lean.harness_digest, full.harness_digest);
    let system = super::message_content(&agent.context_message_snapshot().messages[0]);
    assert!(system.contains("You are Bonsai, a coding agent"));
}

#[tokio::test]
async fn lean_profile_drops_listed_builtins_and_keeps_the_rest() {
    let fixture = TestFixture::new();
    let mut agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&[
            "read",
            "edit",
            "bash",
            "git",
            "project_info",
            "mcp__docs__search",
        ]),
        registry_with(&["read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();

    agent.set_harness_profile(HarnessProfile::Lean);
    let mut lean: Vec<_> = agent.tool_registry.names().collect();
    lean.sort_unstable();
    assert_eq!(lean, ["bash", "edit", "mcp__docs__search", "read"]);

    agent.set_harness_profile(HarnessProfile::Full);
    assert!(
        agent.tool_registry.get("git").is_some(),
        "full restores the whole surface"
    );
}

#[test]
fn lean_prompt_sections_are_separated_by_one_blank_line() {
    let lean = super::super::prompts::lean_coding_system_prompt();
    assert!(lean.contains("in one turn.\n\nEfficiency"));
    assert!(lean.contains("of its own.\n\nCommunication:"));
}

#[tokio::test]
async fn steering_is_off_only_under_lean_without_the_gates_experiment() {
    use crate::harness_profile::HarnessExperiments;
    let fixture = TestFixture::new();
    let build = |profile, gates| {
        Agent::builder(
            MockProvider::empty(),
            registry_with(&["read"]),
            registry_with(&["read"]),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .harness_profile(profile)
        .harness_experiments(HarnessExperiments { gates })
        .build()
        .unwrap()
    };
    assert!(build(HarnessProfile::Full, false).steering_enabled());
    assert!(!build(HarnessProfile::Lean, false).steering_enabled());
    assert!(build(HarnessProfile::Lean, true).steering_enabled());
}

#[tokio::test]
async fn lean_honors_explicit_self_review_and_keeps_feature_tools() {
    use crate::self_review::SelfReviewMode;
    let fixture = TestFixture::new();
    let mut agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&["read", "memory_write", "set_session_title", "git"]),
        registry_with(&["read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .harness_profile(HarnessProfile::default())
    .build()
    .unwrap();
    assert_eq!(agent.harness_profile(), HarnessProfile::Lean);
    assert!(!agent.steering_enabled());
    assert!(!agent.self_review_explicitly_requested());
    agent.set_self_review_mode(SelfReviewMode::On);
    assert!(agent.self_review_explicitly_requested());
    assert!(!agent.after_edit_verification_configured());
    let budget = agent.prompt_budget();
    let names: Vec<_> = budget.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(names.contains(&"memory_write") && names.contains(&"set_session_title"));
    assert!(!names.contains(&"git"));
}
