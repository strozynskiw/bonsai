//! What each work mode sends to the model.

use super::*;
use crate::provider::StreamedResponse;
use crate::storage::test_utils::TestStorage;
use crate::work_mode::WorkMode;

/// The first request of a session in `mode`, made with the real tools.
async fn first_request(mode: WorkMode) -> (Vec<ChatCompletionRequestMessage>, String, Vec<String>) {
    let db = TestStorage::new().await;
    std::fs::write(db.project_path().join("AGENTS.md"), "project rules").unwrap();
    let deps = crate::tool::registry_assembly::tests::fixture(&db);
    let read_tracker = deps.read_tracker.clone();
    let (coding, planning, smol, _) = crate::tool::registry_assembly::build_tool_registries(deps);
    let provider = MockProvider::new(vec![Ok(StreamedResponse {
        content: "done".to_string(),
        ..Default::default()
    })])
    .with_append_only_project_state();
    let requests = provider.requests();
    let mut agent = Agent::builder(
        Box::new(provider),
        coding,
        planning,
        read_tracker,
        db.project_path().to_path_buf(),
    )
    .smol_registry(smol)
    .project_context_snapshot(crate::context::project_context_snapshot(db.project_path()))
    .build()
    .unwrap();
    agent.set_work_mode(mode);
    let schema = agent.active_tool_schema();
    let tools = serde_json::to_string(&agent.tool_registry.to_openai_tools()).unwrap();
    agent
        .run(
            "Fix the typo in the readme",
            CancellationToken::new(),
            Arc::new(super::super::SilentSink),
        )
        .await
        .unwrap();
    let messages = requests.lock().await.remove(0);
    (messages, tools, schema.names().to_vec())
}

fn text(messages: &[ChatCompletionRequestMessage]) -> String {
    messages
        .iter()
        .map(message_content)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_tiny_request_is_short_and_has_four_tools() {
    let (messages, tools, names) = first_request(WorkMode::Tiny).await;
    assert_eq!(names, crate::tool::tiny::TOOLS);
    let sent = text(&messages);
    for left_out in ["project rules", "Skills", "discover_tools", "todowrite"] {
        assert!(!sent.contains(left_out), "{left_out} in:\n{sent}");
    }
    assert!(sent.contains("[Execution policy"));

    let wire = format!("{}{tools}", serde_json::to_string(&messages).unwrap());
    let tokens = tiktoken_rs::o200k_base()
        .unwrap()
        .encode_ordinary(&wire)
        .len();
    assert!(tokens < 800, "{tokens} tokens:\n{wire}");
}

#[tokio::test]
async fn a_pure_request_has_no_tools_and_no_policy_note() {
    let (messages, tools, names) = first_request(WorkMode::Pure).await;
    assert!(names.is_empty());
    assert_eq!(tools, "[]");
    let sent = text(&messages);
    assert!(!sent.contains("Execution policy"), "{sent}");
    assert!(!sent.contains("project rules"), "{sent}");
}

#[tokio::test]
async fn full_and_smol_requests_keep_the_project_rules_and_policy() {
    for mode in [WorkMode::Full, WorkMode::Smol] {
        let (messages, _, _) = first_request(mode).await;
        let sent = text(&messages);
        assert!(sent.contains("project rules"), "{sent}");
        assert!(sent.contains("[Execution policy snapshot"), "{sent}");
    }
}

#[tokio::test]
async fn tiny_tools_only_change_what_the_model_is_told() {
    let db = TestStorage::new().await;
    let deps = crate::tool::registry_assembly::tests::fixture(&db);
    let (_, _, smol, _) = crate::tool::registry_assembly::build_tool_registries(deps);
    let tiny = Arc::new(smol.tiny());
    for name in crate::tool::tiny::TOOLS {
        assert!(Arc::ptr_eq(
            &tiny.get(name).unwrap(),
            &smol.get(name).unwrap()
        ));
    }
    // Copies made for a run keep the short definitions.
    let described =
        |registry: &ToolRegistry| registry.to_openai_tools()[0].function.description.clone();
    assert_eq!(described(&tiny.without("bash")), described(&tiny));
    assert_ne!(described(&tiny), described(&smol));
}
