//! An approved plan whose tasks run at the same time.
use super::*;
use crate::plan::{ParallelTask, SharedPlanStore};
use crate::plan::{PlanDoc, PlanTaskConfiguration, PlanTaskId, PlanTaskStatus};
use crate::storage::RecoveryId;
use crate::task_intent::TaskPromptKind;

/// What a model may read of the approved plan and of how it is carried out.
const STARTED: &str = "Carry out this plan now, its tasks in parallel. Bonsai has started an agent \
for each open task and combines their results.";

impl Agent {
    /// Give every open task of `plan` to an agent of its own and combine what
    /// they do. Bonsai makes the `agent` call itself, so what runs is what the
    /// user approved, and no model turn is spent on it. `store` learns which
    /// tasks are done.
    ///
    /// # Errors
    /// Fails, starting nothing, when the plan's tasks cannot run in parallel,
    /// and when the result cannot be recorded.
    pub(crate) async fn run_plan_in_parallel(
        &mut self,
        plan: &PlanDoc,
        store: &SharedPlanStore,
        cancellation: CancellationToken,
        sink: SharedSink,
    ) -> Result<AgentRunResult> {
        let across = plan.has_folder_tasks();
        let focus = if across {
            None
        } else {
            crate::verification::Focus::load(&self.project_root, &self.config.verification).await
        };
        let request = self.request_to_split();
        let tasks = plan.parallel_tasks_in(focus.as_ref(), request.as_deref())?;
        let _ = self.set_mode(AgentMode::Coding);
        self.reset_for_hard_boundary().await;
        self.refresh_execution_policy_snapshot();
        self.begin_completion_task(TaskCompletionContract::workspace_action());
        if let Some(todos) = &self.todo_store {
            // The board of the batch replaces the checklist.
            todos.lock().await.clear();
        }
        let started = if across {
            "Carry out the approved tasks in their own repositories. Review each result separately."
        } else {
            STARTED
        };
        let prompt = format!("{started}\n\n{}", plan.to_markdown_for_handoff());
        self.push_user_message_raw(&prompt);
        self.open_episode_for_seeded_message(started);
        self.last_retryable_turn = false;

        let call = ToolCall {
            id: format!("batch_{}", uuid::Uuid::now_v7().simple()),
            name: "agent".to_string(),
            arguments: batch_arguments(&tasks).to_string(),
        };
        let batch = call.id.clone();
        let response = StreamedResponse {
            tool_calls: vec![call],
            ..StreamedResponse::default()
        };
        self.push_model_response_message(
            build_assistant_message(&response)?,
            crate::provider::ResponseId::new(),
        );
        let registry = self.tool_registry.clone();
        let outcome = self
            .execute_tool_calls(
                &response.tool_calls,
                &registry,
                ToolDecisions {
                    started_by: crate::tool::StartedBy::Bonsai,
                    ..ToolDecisions::default()
                },
                &sink,
                cancellation,
                QueuedMessageState {
                    receiver: &mut None,
                    pending: &mut VecDeque::new(),
                    cancelled_ids: &mut HashSet::new(),
                },
            )
            .await?;
        let text = if outcome.interrupted_mid_tools {
            "Stopped. What the tasks changed so far is kept, one result for each. Nothing is \
applied to the project."
                .to_string()
        } else {
            self.mark_combined_tasks(&batch, store).await;
            crate::tool::batch_summary(&self.latest_tool_text()).to_string()
        };
        // Close the tool exchange: the next request may go to a provider that
        // rejects a conversation ending in tool results.
        self.push_message(
            ChatCompletionRequestAssistantMessageArgs::default()
                .content(text.as_str())
                .build()?
                .into(),
        );
        sink.assistant_delta(&text);
        sink.assistant_done();
        self.emit_context_updated(&sink);
        Ok(if outcome.interrupted_mid_tools {
            AgentRunResult::Interrupted(text)
        } else {
            self.note_completion_answered();
            AgentRunResult::Completed(text)
        })
    }

    /// What the user asked `/batch` for and said about the plan since. The
    /// agents start from the plan, which may have dropped a detail of it.
    pub(in crate::agent) fn request_to_split(&self) -> Option<String> {
        let mut said = Vec::new();
        for message in self.messages.iter().rev() {
            if !is_human_user_message(message) {
                continue;
            }
            let Some(text) = try_message_content_string(message) else {
                continue;
            };
            if let Some(goal) = crate::plan::goal_to_split(&text) {
                said.push(goal.to_string());
                said.reverse();
                return Some(said.join("\n\n"));
            }
            let text = crate::mention::typed_text(&text).trim();
            if !text.is_empty() && !TaskPromptKind::classify(text).is_continuation() {
                said.push(text.to_string());
            }
        }
        None
    }

    /// Mark the tasks whose results are in the combined one as done.
    async fn mark_combined_tasks(&self, batch: &str, store: &SharedPlanStore) {
        let done = match self.combined_tasks(batch).await {
            Ok(done) => done,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "could not read what a batch combined");
                return;
            }
        };
        let mut plan = store.lock().await;
        for id in done {
            let config = PlanTaskConfiguration {
                status: Some(PlanTaskStatus::Done),
                ..PlanTaskConfiguration::default()
            };
            // The user may have edited the plan while it ran.
            let known = plan
                .all_tasks()
                .any(|task| task.id.as_ref().is_some_and(|known| known.as_str() == id));
            if known && let Err(error) = plan.edit().configure_task(&id, config) {
                tracing::warn!(error = %format!("{error:#}"), %id, "could not mark a task as done");
            }
        }
    }

    /// The tasks of `batch` whose results wait as one.
    async fn combined_tasks(&self, batch: &str) -> Result<Vec<String>> {
        let (Some(storage), Some(session)) = (&self.session_storage, self.parent_session_id())
        else {
            return Ok(Vec::new());
        };
        let open = storage.open_subagent_checkouts(session).await?;
        let mut tasks = Vec::new();
        for checkout in open.iter().filter(|checkout| checkout.batch_id == batch) {
            let id: &RecoveryId = &checkout.recovery_id;
            let parts = storage.parts_of(id).await?;
            tasks.extend(parts.into_iter().map(|part| part.task_id));
        }
        Ok(tasks)
    }

    /// The latest tool result as the model reads it.
    fn latest_tool_text(&self) -> String {
        self.messages
            .iter()
            .rev()
            .find(|message| matches!(message, ChatCompletionRequestMessage::Tool(_)))
            .and_then(|message| serde_json::to_value(message).ok())
            .map(|message| message_content_text(&message))
            .unwrap_or_default()
    }
}

/// The `agent` call for these tasks.
fn batch_arguments(tasks: &[ParallelTask]) -> serde_json::Value {
    let ids = |ids: &[PlanTaskId]| -> Vec<String> {
        ids.iter().map(|id| id.as_str().to_owned()).collect()
    };
    let tasks: Vec<serde_json::Value> = tasks
        .iter()
        .map(|task| {
            let mut value = serde_json::json!({
                "id": task.id.as_str(),
                "agent": crate::subagent::BuiltinSubagentId::Batch.as_str(),
                "prompt": task.prompt,
                "after": ids(&task.after),
            });
            if let Some(folder) = &task.folder {
                value["folder"] = serde_json::json!(folder);
            }
            if let Some(paths) = &task.paths {
                value["paths"] = serde_json::json!(paths);
            }
            value
        })
        .collect();
    serde_json::json!({ "tasks": tasks })
}
