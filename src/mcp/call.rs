//! One tool call from request to result: rounds of requested input, a time
//! limit that stands still while the user answers, and long-running tasks.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ContentBlock,
    DEFAULT_MRTR_MAX_ROUNDS, GetTaskParams, InputRequest, InputRequests, InputResponses, Task,
    TaskPayload, TaskStatus, UpdateTaskParams,
};
use rmcp::service::{Peer, RoleClient};
use tokio_util::sync::CancellationToken;

use super::McpConnection;
use crate::timing::TimingSpan;
use crate::tool::ToolExecutionContext;

/// A task that never ends must not hold a run forever. Matches the longest a
/// hosted CI job may take.
const MAX_TASK_TIME: Duration = Duration::from_secs(6 * 60 * 60);
const DEFAULT_POLL: Duration = Duration::from_secs(2);
const MIN_POLL: Duration = Duration::from_millis(500);
const MAX_POLL: Duration = Duration::from_secs(30);
/// Polls that may fail in a row before the task counts as lost.
const MAX_FAILED_POLLS: u32 = 3;
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// Pause before repeating a request that only handed over new state.
const STATE_ROUND_PAUSE: Duration = Duration::from_millis(250);

/// Tells the server to stop a task unless it is known to have ended. Dropping
/// the call is how a cancelled run ends it, so this works on drop.
struct StopTask {
    peer: Peer<RoleClient>,
    task_id: Option<String>,
}

impl StopTask {
    fn ended(&mut self) {
        self.task_id = None;
    }
}

impl Drop for StopTask {
    fn drop(&mut self) {
        let (Some(task_id), Ok(runtime)) =
            (self.task_id.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let peer = self.peer.clone();
        runtime.spawn(async move {
            let stop = peer.cancel_task(CancelTaskParams::new(task_id));
            if !matches!(tokio::time::timeout(CANCEL_TIMEOUT, stop).await, Ok(Ok(()))) {
                tracing::debug!("the MCP server did not confirm that its task stopped");
            }
        });
    }
}

/// Shows a task in its tool card and counts its time as waiting, not work.
struct TaskProgress<'a> {
    context: Option<&'a ToolExecutionContext>,
    waiting: Option<TimingSpan>,
    shown: String,
}

impl<'a> TaskProgress<'a> {
    fn new(context: Option<&'a ToolExecutionContext>, tool: &str) -> Self {
        Self {
            waiting: context.and_then(|context| {
                context.begin_queue_wait(Some(tool), Some("waiting for an MCP task"))
            }),
            context,
            shown: String::new(),
        }
    }

    fn show(&mut self, task: &Task) {
        let text = match (task.status_message.as_deref(), task.status) {
            (Some(message), _) if !message.trim().is_empty() => {
                super::question::clean(message, 200)
            }
            (_, TaskStatus::InputRequired) => "Waiting for an answer".to_owned(),
            _ => "Task running".to_owned(),
        };
        if text == self.shown {
            return;
        }
        if let Some(context) = self.context {
            context
                .sink()
                .tool_output(context.tool_call_id(), &crate::redact::redact(&text));
        }
        self.shown = text;
    }
}

impl Drop for TaskProgress<'_> {
    fn drop(&mut self) {
        if let Some(context) = self.context {
            context.end_queue_wait(self.waiting.take());
        }
    }
}

impl McpConnection {
    /// Call a tool and follow it to its result.
    ///
    /// `timeout` limits every request to the server. A task may take longer:
    /// it is followed until it ends, the run is cancelled, or
    /// [`MAX_TASK_TIME`] has passed.
    pub(crate) async fn call_tool(
        &self,
        remote_name: &str,
        arguments: serde_json::Value,
        timeout: Duration,
        context: Option<&ToolExecutionContext>,
    ) -> Result<CallToolResult> {
        let arguments = match arguments {
            serde_json::Value::Object(map) => Some(map),
            serde_json::Value::Null => None,
            other => {
                let mut map = serde_json::Map::new();
                map.insert("value".to_string(), other);
                Some(map)
            }
        };
        let mut params = CallToolRequestParams::new(remote_name.to_string());
        if let Some(arguments) = arguments {
            params = params.with_arguments(arguments);
        }
        let _call = self.questions.begin_call();
        for _ in 0..DEFAULT_MRTR_MAX_ROUNDS {
            let response = self
                .questions
                .within(timeout, self.peer.call_tool_once(params.clone()))
                .await
                .with_context(|| {
                    format!("MCP call to '{remote_name}' timed out after {timeout:?}")
                })?
                .with_context(|| format!("MCP call to '{remote_name}' failed"))?;
            match response {
                CallToolResponse::Complete(result) => return Ok(result),
                CallToolResponse::Task(created) => {
                    return self
                        .follow_task(remote_name, created.task, timeout, context)
                        .await;
                }
                CallToolResponse::InputRequired(round) => {
                    let requests = round.input_requests.unwrap_or_default();
                    if requests.is_empty() {
                        tokio::time::sleep(STATE_ROUND_PAUSE).await;
                    }
                    let responses = self.answer_all(requests).await?;
                    params.input_responses = (!responses.is_empty()).then_some(responses);
                    params.request_state = round.request_state;
                }
                _ => anyhow::bail!("MCP call to '{remote_name}' got an unknown kind of answer"),
            }
        }
        anyhow::bail!("MCP call to '{remote_name}' kept asking for more input")
    }

    async fn follow_task(
        &self,
        remote_name: &str,
        mut task: Task,
        timeout: Duration,
        context: Option<&ToolExecutionContext>,
    ) -> Result<CallToolResult> {
        let task_id = task.task_id.clone();
        let mut stop = StopTask {
            peer: self.peer.peer().clone(),
            task_id: Some(task_id.clone()),
        };
        let mut progress = TaskProgress::new(context, remote_name);
        let deadline = tokio::time::Instant::now() + MAX_TASK_TIME;
        let mut answered = BTreeSet::new();
        let mut failed_polls = 0;
        // A task that starts with a question or a result has news already.
        let mut wait = task.status == TaskStatus::Working;
        loop {
            progress.show(&task);
            if std::mem::replace(&mut wait, true) {
                tokio::time::sleep(poll_interval(&task)).await;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "MCP task for '{remote_name}' was stopped after {} hours",
                MAX_TASK_TIME.as_secs() / 3_600
            );
            let poll = self.peer.get_task(GetTaskParams::new(task_id.as_str()));
            let state = match self.questions.within(timeout, poll).await {
                Some(Ok(state)) => state.task,
                missed => {
                    failed_polls += 1;
                    let lost = match missed {
                        Some(Err(error)) => anyhow::Error::new(error),
                        _ => anyhow::anyhow!("no answer within {timeout:?}"),
                    };
                    if failed_polls >= MAX_FAILED_POLLS {
                        return Err(lost.context(format!("Lost the MCP task for '{remote_name}'")));
                    }
                    continue;
                }
            };
            failed_polls = 0;
            task = state.task;
            match state.payload {
                TaskPayload::Working => {}
                TaskPayload::InputRequired { mut input_requests } => {
                    // An answer may take a moment to show in the task's state.
                    input_requests.retain(|key, _| !answered.contains(key));
                    if input_requests.is_empty() {
                        continue;
                    }
                    progress.show(&task);
                    answered.extend(input_requests.keys().cloned());
                    let responses = self.answer_all(input_requests).await?;
                    let update = UpdateTaskParams::new(task_id.as_str(), responses);
                    self.questions
                        .within(timeout, self.peer.update_task(update))
                        .await
                        .with_context(|| {
                            format!("MCP task for '{remote_name}' did not take the answer in time")
                        })?
                        .with_context(|| {
                            format!("MCP task for '{remote_name}' refused the answer")
                        })?;
                }
                TaskPayload::Completed { result } => {
                    stop.ended();
                    return serde_json::from_value(serde_json::Value::Object(result)).with_context(
                        || format!("MCP task for '{remote_name}' ended with an unreadable result"),
                    );
                }
                // The server wrote these, so they return as its framed result.
                TaskPayload::Failed { error } => {
                    stop.ended();
                    let message = error
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("the server gave no reason");
                    return Ok(failed_result(&format!("The task failed: {message}")));
                }
                TaskPayload::Cancelled => {
                    stop.ended();
                    return Ok(failed_result("The server cancelled the task."));
                }
                _ => anyhow::bail!("MCP task for '{remote_name}' is in an unknown state"),
            }
        }
    }

    /// Answer what a server needs before it can go on. Questions are the only
    /// kind Bonsai offers; models and folders are not for servers to use.
    async fn answer_all(&self, requests: InputRequests) -> Result<InputResponses> {
        let mut responses = InputResponses::new();
        for (key, request) in requests {
            let InputRequest::Elicitation(request) = request else {
                anyhow::bail!(
                    "The MCP server asked for something Bonsai does not offer to servers"
                );
            };
            let answer = self
                .questions
                .answer(request.params, &CancellationToken::new())
                .await;
            responses.insert(key, serde_json::to_value(answer)?);
        }
        Ok(responses)
    }
}

fn poll_interval(task: &Task) -> Duration {
    task.poll_interval_ms
        .map_or(DEFAULT_POLL, Duration::from_millis)
        .clamp(MIN_POLL, MAX_POLL)
}

fn failed_result(text: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text)])
}
