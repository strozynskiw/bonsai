//! One case per protocol method a server may use during a tool call:
//! `elicitation/create`, input rounds, and `tasks/get`, `tasks/update` and
//! `tasks/cancel`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientResult,
    ContentBlock, CreateTaskResult, DetailedTask, ElicitRequest, ElicitRequestParams,
    GetTaskParams, GetTaskResult, InputRequest, InputRequiredResult, InputResponses, JsonObject,
    ProtocolVersion, ServerCapabilities, ServerConfig, ServerRequest, Task, TaskPayload,
    TaskStatus, UpdateTaskParams,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, Peer, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::McpConnection;
use super::client::McpClient;
use super::question::ServerQuestions;
use crate::interaction::{
    InteractionAnswer, InteractionOutcome, InteractionRequest, InteractionService,
};
use crate::output::OutputSink;
use crate::tool::ToolExecutionContext;

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Seen {
    peer: Mutex<Option<Peer<RoleServer>>>,
    polls: AtomicUsize,
    answers: Mutex<Option<InputResponses>>,
    updates: AtomicUsize,
    cancelled: AtomicUsize,
}

struct Server(Arc<Seen>);

fn form(message: &str, properties: &Value) -> ElicitRequestParams {
    serde_json::from_value(json!({
        "mode": "form",
        "message": message,
        "requestedSchema": {"type": "object", "properties": properties},
    }))
    .unwrap()
}

fn environment() -> ElicitRequestParams {
    form(
        "Where should this go?",
        &json!({"env": {"type": "string", "enum": ["staging", "production"], "default": "production"}}),
    )
}

async fn elicit(peer: &Peer<RoleServer>, params: ElicitRequestParams) -> Result<Value, ErrorData> {
    match peer
        .send_request(ServerRequest::ElicitRequest(ElicitRequest::new(params)))
        .await
    {
        Ok(ClientResult::ElicitResult(result)) => Ok(serde_json::to_value(result).unwrap()),
        other => Err(ErrorData::internal_error(format!("{other:?}"), None)),
    }
}

fn text(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn object(value: Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

fn task(id: &str, status: TaskStatus) -> Task {
    Task::new(id, status, "2026-12-26T09:00:00Z", "2026-12-26T09:00:00Z")
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        *self.0.peer.lock().unwrap() = Some(context.peer.clone());
        let asked = match request.name.as_ref() {
            "deploy" => environment(),
            "rename" => form("New name?", &json!({"name": {"type": "string"}})),
            "sign_in" => form("Sign in", &json!({"password": {"type": "string"}})),
            "rounds" => {
                return Ok(match request.input_responses {
                    None => InputRequiredResult::new(
                        Some([("env".to_owned(), question(environment()))].into()),
                        Some("state-1".to_owned()),
                    )
                    .into(),
                    Some(answers) => {
                        text(json!([answers, request.request_state]).to_string()).into()
                    }
                });
            }
            name @ ("build" | "failing" | "endless" | "lost" | "sampling") => {
                return Ok(CreateTaskResult::new(task(name, TaskStatus::Working)).into());
            }
            _ => return Ok(text("done").into()),
        };
        Ok(text(elicit(&context.peer, asked).await?.to_string()).into())
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        let poll = self.0.polls.fetch_add(1, Ordering::Relaxed);
        let answers = self.0.answers.lock().unwrap().clone();
        let payload = match request.task_id.as_str() {
            "build" if poll == 0 => TaskPayload::Working,
            "build" => match answers {
                None => TaskPayload::InputRequired {
                    input_requests: [("env".to_owned(), question(environment()))].into(),
                },
                Some(answers) => TaskPayload::Completed {
                    result: object(serde_json::to_value(text(json!(answers).to_string())).unwrap()),
                },
            },
            "failing" => TaskPayload::Failed {
                error: object(json!({"code": -32000, "message": "disk full"})),
            },
            "sampling" => TaskPayload::InputRequired {
                input_requests: [(
                    "ask".to_owned(),
                    serde_json::from_value(json!({"method": "roots/list"})).unwrap(),
                )]
                .into(),
            },
            "endless" => TaskPayload::Working,
            _ => return Err(ErrorData::internal_error("restarting", None)),
        };
        let status = task(&request.task_id, TaskStatus::Working)
            .with_status_message(format!("Step\u{1b}[31m {}", poll + 1));
        Ok(GetTaskResult::new(DetailedTask::new(status, payload)))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.0.updates.fetch_add(1, Ordering::Relaxed);
        *self.0.answers.lock().unwrap() = Some(request.input_responses);
        Ok(())
    }

    async fn cancel_task(
        &self,
        _request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.0.cancelled.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn question(params: ElicitRequestParams) -> InputRequest {
    InputRequest::Elicitation(ElicitRequest::new(params))
}

struct Session {
    connection: Arc<McpConnection>,
    interaction: Arc<InteractionService>,
    prompts: UnboundedReceiver<InteractionRequest>,
    seen: Arc<Seen>,
}

/// Servers on the older protocol ask during a call; newer ones return the
/// question and expect the call again.
const OLDER: ClientLifecycleMode = ClientLifecycleMode::Initialize;

async fn connect(
    questions: Arc<ServerQuestions>,
    lifecycle: ClientLifecycleMode,
) -> (Arc<McpConnection>, Arc<Seen>) {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let seen = Arc::new(Seen::default());
    let server = Server(seen.clone());
    tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        let _ = running.waiting().await;
    });
    let peer = McpClient::new(questions)
        .serve_with_lifecycle(client_io, lifecycle)
        .await
        .unwrap();
    (Arc::new(McpConnection::from_peer(peer)), seen)
}

impl Session {
    async fn new() -> Self {
        Self::with(OLDER).await
    }

    async fn with(lifecycle: ClientLifecycleMode) -> Self {
        let (interaction, prompts) = InteractionService::new();
        let interaction = Arc::new(interaction);
        let questions = Arc::new(ServerQuestions::new("fake", interaction.clone()));
        let (connection, seen) = connect(questions, lifecycle).await;
        Self {
            connection,
            interaction,
            prompts,
            seen,
        }
    }

    /// Call `tool` in the background, as a run does.
    fn call(&self, tool: &'static str) -> tokio::task::JoinHandle<anyhow::Result<CallToolResult>> {
        let connection = self.connection.clone();
        tokio::spawn(async move { connection.call_tool(tool, json!({}), TIMEOUT, None).await })
    }

    async fn prompt(&mut self) -> (u64, String, Vec<String>) {
        let asked = tokio::time::timeout(TIMEOUT * 10, self.prompts.recv()).await;
        match asked.expect("a question").unwrap() {
            InteractionRequest::Question {
                request_id,
                prompt,
                header,
                options,
                ..
            } => (
                request_id,
                format!("{}\n{prompt}", header.unwrap()),
                options.into_iter().map(|option| option.label).collect(),
            ),
            other => panic!("expected a question, got {other:?}"),
        }
    }

    async fn reply(&self, id: u64, answer: Option<InteractionAnswer>) {
        self.interaction
            .respond(id, InteractionOutcome::Question(answer))
            .await
            .unwrap();
    }
}

fn shown(result: &CallToolResult) -> String {
    let [block] = result.content.as_slice() else {
        panic!("one block");
    };
    block.as_text().unwrap().text.clone()
}

fn returned(result: &CallToolResult) -> Value {
    serde_json::from_str(&shown(result)).unwrap()
}

#[tokio::test]
async fn servers_learn_what_they_may_use() {
    for (interaction, asks) in [
        (InteractionService::new().0, true),
        (InteractionService::noninteractive(), false),
    ] {
        let questions = Arc::new(ServerQuestions::new("fake", Arc::new(interaction)));
        let (connection, seen) = connect(questions, OLDER).await;
        connection
            .call_tool("ping", json!({}), TIMEOUT, None)
            .await
            .unwrap();
        let peer = seen.peer.lock().unwrap().clone().unwrap();
        let offered = serde_json::to_value(&peer.peer_info().unwrap().capabilities).unwrap();
        assert_eq!(offered.pointer("/elicitation/form").is_some(), asks);
        for never in ["/elicitation/url", "/sampling", "/roots"] {
            assert_eq!(offered.pointer(never), None, "{never}");
        }
        assert!(offered["extensions"]["io.modelcontextprotocol/tasks"].is_object());
    }
}

#[tokio::test]
async fn a_question_shows_who_asks_and_returns_the_choice() {
    let mut session = Session::new().await;
    let call = session.call("deploy");
    let (id, prompt, options) = session.prompt().await;
    assert!(prompt.starts_with("fake (MCP server)\nWhere should this go?"));
    // The server's default comes first, because Enter takes the first row.
    assert_eq!(options, ["production", "staging", "Skip", "Don't answer"]);
    session
        .reply(id, Some(InteractionAnswer::Choices(vec![1])))
        .await;
    assert_eq!(
        returned(&call.await.unwrap().unwrap()),
        json!({"action": "accept", "content": {"env": "staging"}})
    );

    let call = session.call("rename");
    let (id, prompt, options) = session.prompt().await;
    assert!(options.is_empty() && prompt.contains("Don't enter passwords"));
    session
        .reply(id, Some(InteractionAnswer::Text("bonsai".into())))
        .await;
    assert_eq!(
        returned(&call.await.unwrap().unwrap())["content"],
        json!({"name": "bonsai"})
    );
}

#[tokio::test]
async fn refusing_and_closing_are_different_answers() {
    let mut session = Session::new().await;
    for (answer, action) in [
        (Some(InteractionAnswer::Choices(vec![3])), "decline"),
        (None, "cancel"),
    ] {
        let call = session.call("deploy");
        let (id, ..) = session.prompt().await;
        session.reply(id, answer).await;
        assert_eq!(
            returned(&call.await.unwrap().unwrap()),
            json!({"action": action})
        );
    }
}

#[tokio::test]
async fn a_password_form_is_refused_without_asking() {
    let mut session = Session::new().await;
    let result = session.call("sign_in").await.unwrap().unwrap();
    assert_eq!(returned(&result), json!({"action": "decline"}));
    assert!(session.prompts.try_recv().is_err());
    let notices = session.connection.questions.take_notices();
    assert!(notices[0].starts_with("fake asked for a password or key"));
    assert!(session.connection.questions.take_notices().is_empty());
}

#[tokio::test]
async fn a_question_ends_with_the_call_it_belongs_to() {
    let mut session = Session::new().await;
    let call = session.call("deploy");
    let (id, ..) = session.prompt().await;
    assert!(session.interaction.is_pending(id).await);
    call.abort();
    let _ = call.await;
    tokio::time::timeout(TIMEOUT, async {
        while session.interaction.is_pending(id).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the prompt is withdrawn");
    // Without a running call a server may not ask at all.
    let peer = session.seen.peer.lock().unwrap().clone().unwrap();
    assert_eq!(
        elicit(&peer, environment()).await.unwrap(),
        json!({"action": "decline"})
    );
    assert!(session.prompts.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn an_answer_may_take_longer_than_the_tool() {
    let mut session = Session::new().await;
    let call = session.call("deploy");
    let (id, ..) = session.prompt().await;
    tokio::time::sleep(TIMEOUT * 100).await;
    session
        .reply(id, Some(InteractionAnswer::Choices(vec![0])))
        .await;
    assert_eq!(
        returned(&call.await.unwrap().unwrap())["content"],
        json!({"env": "production"})
    );
}

#[tokio::test(start_paused = true)]
async fn an_unattended_goal_does_not_wait_forever_or_guess() {
    let mut session = Session::new().await;
    session.interaction.set_goal_question_timeout(Some(30));
    let call = session.call("deploy");
    let _ = session.prompt().await;
    assert_eq!(
        returned(&call.await.unwrap().unwrap()),
        json!({"action": "cancel"})
    );
}

#[tokio::test]
async fn a_call_that_needs_input_is_sent_again_with_the_answer() {
    let mut session = Session::with(ClientLifecycleMode::Discover {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
    })
    .await;
    let call = session.call("rounds");
    let (id, ..) = session.prompt().await;
    session
        .reply(id, Some(InteractionAnswer::Choices(vec![0])))
        .await;
    assert_eq!(
        returned(&call.await.unwrap().unwrap()),
        json!([{"env": {"action": "accept", "content": {"env": "production"}}}, "state-1"])
    );
}

#[derive(Default)]
struct ProgressSink(Mutex<Vec<String>>);

impl OutputSink for ProgressSink {
    fn tool_output(&self, id: &str, output: &str) {
        self.0.lock().unwrap().push(format!("{id}: {output}"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_task_is_followed_to_its_result() {
    let mut session = Session::new().await;
    let sink = Arc::new(ProgressSink::default());
    let context = ToolExecutionContext::new("call-1".into(), sink.clone());
    let connection = session.connection.clone();
    let call = tokio::spawn(async move {
        connection
            .call_tool("build", json!({}), TIMEOUT, Some(&context))
            .await
    });
    let (id, ..) = session.prompt().await;
    session
        .reply(id, Some(InteractionAnswer::Choices(vec![1])))
        .await;
    assert_eq!(
        returned(&call.await.unwrap().unwrap()),
        json!({"env": {"action": "accept", "content": {"env": "staging"}}})
    );
    assert_eq!(
        *sink.0.lock().unwrap(),
        ["call-1: Task running", "call-1: Step 1", "call-1: Step 2"]
    );
    assert_eq!(session.seen.updates.load(Ordering::Relaxed), 1);
    assert_eq!(session.seen.cancelled.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn a_failed_task_returns_as_the_servers_own_result() {
    let session = Session::new().await;
    let result = session.call("failing").await.unwrap().unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(shown(&result), "The task failed: disk full");
}

#[tokio::test(start_paused = true)]
async fn a_task_bonsai_stops_following_is_cancelled_on_the_server() {
    // The run was cancelled.
    let session = Session::new().await;
    let call = session.call("endless");
    tokio::time::sleep(TIMEOUT * 100).await;
    assert!(!call.is_finished(), "a task may outlast the call timeout");
    call.abort();
    let _ = call.await;
    tokio::time::sleep(TIMEOUT).await;
    assert_eq!(session.seen.cancelled.load(Ordering::Relaxed), 1);

    // The server stopped answering, or wants something it may not have.
    for (tool, polls, reason) in [
        ("lost", 3, "Lost the MCP task"),
        ("sampling", 1, "not offer"),
    ] {
        let session = Session::new().await;
        let error = session.call(tool).await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
        tokio::time::sleep(TIMEOUT).await;
        assert_eq!(session.seen.polls.load(Ordering::Relaxed), polls);
        assert_eq!(session.seen.cancelled.load(Ordering::Relaxed), 1, "{tool}");
    }
}
