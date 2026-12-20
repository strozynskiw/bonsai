//! A custom persona's tool set is derived from its `view:` — a `view: canvas`
//! persona additionally receives the plan-canvas (`plan_*`) tools so it can drive
//! the plan its view renders, while other views stay read-only.

use std::path::Path;
use std::sync::Arc;

use crate::agent::persona::ActivePersona;
use crate::resource::agent::{AgentRegistry, shared_registry};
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

fn custom_agents(dir: &Path, files: &[(&str, &str)]) -> AgentRegistry {
    for (name, contents) in files {
        let path = dir.join(format!(".bonsai/agents/{name}.md"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    AgentRegistry::load_from(dir, &dir.join("home"))
}

#[tokio::test]
async fn canvas_persona_gets_plan_tools_but_chat_does_not() {
    let fixture = TestFixture::new();
    let temp = tempfile::TempDir::new().unwrap();
    let custom = custom_agents(
        temp.path(),
        &[
            (
                "canvas-agent",
                "---\nname: canvas-agent\ndescription: builds the plan\nview: canvas\nsurface: [mode]\n---\nYou plan.",
            ),
            (
                "chat-agent",
                "---\nname: chat-agent\ndescription: chats\nview: chat\nsurface: [mode]\n---\nYou chat.",
            ),
        ],
    );

    let mut agent = Agent::builder(
        MockProvider::empty(),
        // coding_registry — `read_only_registry` is derived from this.
        registry_with(&["read"]),
        // planning_registry — carries the plan-canvas tools.
        registry_with(&["plan_add_task", "read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .custom_agents(shared_registry(custom))
    .build()
    .unwrap();

    agent.set_persona(ActivePersona::Custom("canvas-agent".to_string()));
    assert!(
        agent.tool_registry.get("plan_add_task").is_some(),
        "a canvas persona should receive the plan-canvas tools"
    );
    assert!(
        agent.tool_registry.get("read").is_some(),
        "a canvas persona keeps its read-only tools"
    );

    agent.set_persona(ActivePersona::Custom("chat-agent".to_string()));
    assert!(
        agent.tool_registry.get("plan_add_task").is_none(),
        "a non-canvas persona must not receive plan-canvas tools"
    );
    assert!(
        agent.tool_registry.get("read").is_some(),
        "a chat persona keeps its read-only tools"
    );
}

#[tokio::test]
async fn persona_can_be_granted_mutating_tools() {
    let fixture = TestFixture::new();
    let temp = tempfile::TempDir::new().unwrap();
    let custom = custom_agents(
        temp.path(),
        &[(
            "fixer",
            "---\nname: fixer\ndescription: edits code\ntools: [read, write]\nsurface: [mode]\n---\nYou fix.",
        )],
    );

    let mut agent = Agent::builder(
        MockProvider::empty(),
        // coding_registry carries the full tool set a persona's `tools:` scopes from.
        registry_with(&["read", "write", "bash", "agent", "skill"]),
        registry_with(&["plan_add_task", "read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .project_context_snapshot(
        crate::context::isolated_project_context_snapshot(temp.path())
            .with_skills_index("## Skills\n- deploy".to_string()),
    )
    .custom_agents(shared_registry(custom))
    .build()
    .unwrap();

    agent.set_persona(ActivePersona::Custom("fixer".to_string()));
    assert!(
        agent.tool_registry.get("write").is_some(),
        "a persona declaring write must be granted it from the coding registry"
    );
    assert!(agent.tool_registry.get("read").is_some());
    assert!(
        agent.tool_registry.get("agent").is_some(),
        "user-facing agents retain delegated-subagent access"
    );
    assert!(
        agent.tool_registry.get("bash").is_none(),
        "undeclared tools stay excluded"
    );
    assert_tool_inventory(&agent);
    assert!(agent.tool_registry.get("skill").is_some());
    assert!(super::message_content(&agent.messages[0]).contains("## Skills\n- deploy"));

    agent.refresh_system_context_message();
    assert_tool_inventory(&agent);
    assert!(super::message_content(&agent.messages[0]).contains("## Skills\n- deploy"));
}

fn assert_tool_inventory(agent: &Agent) {
    let system = super::message_content(&agent.messages[0]);
    let inventory = system
        .split_once("## Available tools\n")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    assert_eq!(
        inventory
            .split(", ")
            .map(|name| name.trim_matches('`'))
            .collect::<Vec<_>>(),
        agent.active_tool_schema().names(),
    );
}

#[tokio::test]
async fn review_advertises_the_granted_tools_and_only_loadable_resources() {
    let fixture = TestFixture::new();
    let planning = registry_with(&[
        "read",
        "read_region",
        "read_symbol",
        "skill",
        "question",
        "git",
        "project_info",
        "plan_findings",
        "agent",
        "plan_tasks",
    ]);
    let mut agent = Agent::builder(
        MockProvider::empty(),
        planning.clone(),
        planning,
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .project_context_snapshot(
        crate::context::isolated_project_context_snapshot(&fixture.project_root)
            .with_skills_index("## Skills\n- deploy".to_string())
            .with_agents_index("## Subagents\n- helper".to_string()),
    )
    .build()
    .unwrap();

    agent.set_persona(ActivePersona::Builtin(super::AgentMode::Review));
    assert_tool_inventory(&agent);
    let system = super::message_content(&agent.messages[0]);
    for name in ["read_region", "read_symbol", "skill"] {
        assert!(system.contains(&format!("`{name}`")));
    }
    assert!(!system.contains("## Subagents"));
    let projected = registry_with(&["read", "discover_tools"]);
    agent.set_run_tool_schema(Some(agent.tool_schema_for_registry(&projected)));
    assert_tool_inventory(&agent);
    agent.refresh_system_context_message();
    assert_tool_inventory(&agent);
    agent.set_run_tool_schema(None);
    assert_tool_inventory(&agent);
    assert!(system.contains("## Skills\n- deploy"));
}

#[tokio::test]
async fn unscoped_persona_uses_the_subagent_default_with_delegation() {
    let fixture = TestFixture::new();
    let expected = [
        "project_info",
        "read",
        "glob",
        "grep",
        "symbol_search",
        "git",
        "read_region",
        "read_symbol",
        "skill",
        "question",
    ];
    let mut coding = expected.to_vec();
    coding.extend(["write", "agent"]);
    let custom = custom_agents(
        &fixture.project_root,
        &[(
            "reader",
            "---\nname: reader\ndescription: reads\nsurface: [mode]\n---\nRead the code.",
        )],
    );
    let mut agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&coding),
        registry_with(&[]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .custom_agents(shared_registry(custom))
    .build()
    .unwrap();
    agent.set_persona(ActivePersona::Custom("reader".to_string()));
    assert_tool_inventory(&agent);
    assert_eq!(
        agent
            .tool_registry
            .names()
            .filter(|name| *name != "agent")
            .collect::<Vec<_>>(),
        expected,
    );
}

#[tokio::test]
async fn smol_drops_the_mcp_surface_the_other_personas_keep() {
    let fixture = TestFixture::new();
    let mut agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&[
            "read",
            "write",
            "edit",
            "bash",
            "terminal",
            "todowrite",
            "set_session_title",
            "grep",
            "mcp__github__create_issue",
            "mcp__browser__browser_navigate",
        ]),
        // Review projects from the planning registry, which carries the parent's
        // MCP surface too.
        registry_with(&["read", "mcp__github__create_issue"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .build()
    .unwrap();

    // The parent coding persona keeps the extension surface...
    agent.set_persona(ActivePersona::Builtin(super::AgentMode::Coding));
    assert!(
        agent
            .tool_registry
            .get("mcp__github__create_issue")
            .is_some()
    );

    // ...SMOL does not. Its schema budget is the whole point: a host with a few
    // MCP servers configured would otherwise spend more tokens on MCP tool
    // definitions than on the seven tools the profile actually keeps.
    agent.set_smol_mode(true);
    let schema = agent.active_tool_schema();
    let names = schema.names();
    assert!(names.iter().any(|name| name == "bash"), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|name| crate::extension::is_mcp_wire_name(name)),
        "SMOL must not inherit MCP tools: {names:?}"
    );
}

#[tokio::test]
async fn mcp_tools_reach_the_projected_read_only_and_review_registries() {
    let fixture = TestFixture::new();
    let temp = tempfile::TempDir::new().unwrap();
    let custom = custom_agents(
        temp.path(),
        &[(
            "chatter",
            "---\nname: chatter\ndescription: chats\nview: chat\nsurface: [mode]\n---\nYou chat.",
        )],
    );

    let mut agent = Agent::builder(
        MockProvider::empty(),
        // The read-only default a persona without `tools:` projects from, and
        // the review persona's source registry below.
        registry_with(&["read", "mcp__github__create_issue"]),
        registry_with(&["plan_add_task", "read", "mcp__github__create_issue"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .custom_agents(shared_registry(custom))
    .build()
    .unwrap();

    // A projection narrows the built-in set but never drops the extension
    // namespace: every agent keeps the parent's MCP surface.
    agent.set_persona(ActivePersona::Custom("chatter".to_string()));
    assert!(agent.tool_registry.get("read").is_some());
    assert!(
        agent
            .tool_registry
            .get("mcp__github__create_issue")
            .is_some(),
        "the read-only default must carry the discovered MCP tools"
    );

    agent.set_persona(ActivePersona::Builtin(super::AgentMode::Review));
    assert!(agent.tool_registry.get("read").is_some());
    assert!(
        agent
            .tool_registry
            .get("mcp__github__create_issue")
            .is_some(),
        "review is an agent too and must not lose the extension surface"
    );
    assert!(
        agent.tool_registry.get("plan_add_task").is_none(),
        "review stays without the plan-canvas tools"
    );
}

#[tokio::test]
async fn direct_persona_selection_rejects_subagent_only_and_reserved_builtin_ids() {
    let fixture = TestFixture::new();
    let temp = tempfile::TempDir::new().unwrap();
    let custom = custom_agents(
        temp.path(),
        &[
            (
                "helper",
                "---\nname: helper\ndescription: delegated only\nsurface: [subagent]\n---\nYou help.",
            ),
            (
                "explore",
                "---\nname: explore\ndescription: legacy builtin settings\n---\nCUSTOM EXPLORE",
            ),
        ],
    );

    let mut agent = Agent::builder(
        MockProvider::empty(),
        registry_with(&["read"]),
        registry_with(&["plan_add_task", "read"]),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .custom_agents(shared_registry(custom))
    .build()
    .unwrap();

    for name in ["helper", "explore"] {
        agent.set_persona(ActivePersona::Custom(name.to_string()));
        assert_eq!(
            agent.active_persona,
            ActivePersona::Builtin(super::AgentMode::Coding),
            "{name} must not become a custom main-loop persona"
        );
    }
}

#[tokio::test]
async fn pure_builtin_persona_has_empty_tool_registry() {
    let fixture = TestFixture::new();
    let coding_registry = registry_with(&["read", "write", "bash"]);
    let planning_registry = registry_with(&["plan_add_task", "read"]);

    let mut agent = Agent::builder(
        MockProvider::empty(),
        coding_registry,
        planning_registry,
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .build()
    .unwrap();

    // Set up pure mode and force registry update via mode switch.
    agent.set_persona(ActivePersona::Builtin(super::AgentMode::Planning));
    // Use the setter so mutual exclusion with smol and registry/system
    // message rebuild are exercised.
    agent.set_pure_mode(true);
    agent.set_persona(ActivePersona::Builtin(super::AgentMode::Coding));

    // Pure persona should have zero tools.
    assert!(
        agent.tool_registry.get("read").is_none(),
        "pure persona must have no tools, not even read"
    );
    assert!(
        agent.tool_registry.get("write").is_none(),
        "pure persona must have no mutating tools"
    );

    // Explicit names list should be empty too.
    assert!(
        agent.tool_registry.names().count() == 0,
        "pure tool registry should list zero tool names"
    );
}

#[tokio::test]
async fn pure_mode_survives_context_budget_change() {
    let fixture = TestFixture::new();
    let coding_registry = registry_with(&["read", "write", "bash"]);
    let planning_registry = registry_with(&["plan_add_task", "read"]);

    let mut agent = Agent::builder(
        MockProvider::empty(),
        coding_registry,
        planning_registry,
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .build()
    .unwrap();

    // Give smol a reason to activate.
    agent.set_smol_mode(true);
    assert!(agent.smol_mode(), "smol should be on before pure");

    // Enable pure — should disable smol.
    agent.set_pure_mode(true);
    assert!(agent.pure_mode(), "pure should be on");
    assert!(!agent.smol_mode(), "pure should disable smol");

    // Simulate a model switch: set_context_budget_tokens calls
    // refresh_effective_smol_profile internally. set_pure_mode(true)
    // overrides smol_preference to Off, so the budget change must not
    // re-enable smol.
    agent.set_context_budget_tokens(100_000);
    assert!(
        agent.pure_mode(),
        "pure mode should survive a budget change"
    );
    assert!(
        !agent.smol_mode(),
        "smol must not re-enable behind pure's back"
    );

    // Explicit smol activation should still override pure.
    agent.set_smol_mode(true);
    assert!(agent.smol_mode(), "explicit smol activation should work");
    assert!(!agent.pure_mode(), "explicit smol should disable pure");
}

#[tokio::test]
async fn pure_mode_blocks_internal_smol_reactivation() {
    let fixture = TestFixture::new();
    let coding_registry = registry_with(&["read", "write", "bash"]);
    let planning_registry = registry_with(&["plan_add_task", "read"]);

    let mut agent = Agent::builder(
        MockProvider::empty(),
        coding_registry,
        planning_registry,
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .build()
    .unwrap();

    // Enable smol first.
    agent.set_smol_mode(true);
    assert!(agent.smol_mode());

    // Enable pure — must disable smol and set smol_preference to Off.
    agent.set_pure_mode(true);
    assert!(agent.pure_mode());
    assert!(!agent.smol_mode());

    // Internal budget change must NOT re-enable smol behind pure's back.
    // refresh_effective_smol_profile sees pure_mode==true and returns false.
    agent.set_context_budget_tokens(10_000);
    assert!(agent.pure_mode(), "pure must survive budget change");
    assert!(!agent.smol_mode(), "smol must stay off");

    // Explicit smol activation overrides pure.
    agent.set_smol_mode(true);
    assert!(agent.smol_mode(), "explicit smol must activate");
    assert!(!agent.pure_mode(), "explicit smol must disable pure");
}
