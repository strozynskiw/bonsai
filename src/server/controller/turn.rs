//! One admitted server turn, projected onto the shared runtime lifecycle.
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{SharedGoalClock, TurnInput};
use crate::agent::{AgentRunResult, QueuedUserMessageCommand};
use crate::completion_report::CompletionStatus;
use crate::protocol::TranscriptItem;
use crate::runtime::RuntimeCore;
use crate::runtime::run_session::{RunDeadline, RunKeepAlive, RunLease, RunTimeout};
use crate::server::inspection::InspectionSources;
use crate::server::sink::SessionSink;
use crate::storage::{SessionId, Storage, TaskRunId};

mod admission;
mod completion;
mod dispatch;

const IMAGE_MESSAGE: &str = "Image message";

/// Controller-owned input and follow-up channels retained for one turn.
pub(super) struct ServerTurn<'a> {
    pub(super) keep_alive: RunKeepAlive,
    pub(super) run: &'a str,
    pub(super) prompt: &'a str,
    pub(super) input: TurnInput,
    pub(super) checkpoint_position: usize,
    pub(super) request: &'a str,
    pub(super) goal: Option<&'a crate::goal::GoalRunLease>,
    pub(super) queued_messages: &'a mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    pub(super) wake: &'a tokio::sync::Notify,
    pub(super) inspections: &'a InspectionSources,
}

impl std::fmt::Debug for ServerTurn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerTurn")
            .field("run", &self.run)
            .field("checkpoint_position", &self.checkpoint_position)
            .finish_non_exhaustive()
    }
}

struct TurnContext<'a> {
    run: &'a str,
    prompt: &'a str,
    checkpoint_position: usize,
    request: &'a str,
    goal: Option<&'a crate::goal::GoalRunLease>,
    queue: &'a mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    wake: &'a tokio::sync::Notify,
    inspections: &'a InspectionSources,
}

struct TurnExecution<'a> {
    core: &'a mut RuntimeCore,
    sink: &'a Arc<SessionSink>,
    storage: &'a Storage,
    id: SessionId,
    goal_clock: &'a SharedGoalClock,
    cancel: CancellationToken,
    turn: TurnContext<'a>,
}

struct TurnBaseline {
    verification: usize,
    review: usize,
    authorization: i64,
}

struct TurnAdmission {
    task: TaskRunId,
    lease: RunLease,
    timeout: RunTimeout,
    deadline: RunDeadline,
    baseline: TurnBaseline,
}

struct ExecutedTurn {
    result: Result<AgentRunResult>,
}

struct SettledTurn {
    result: Result<AgentRunResult>,
    active_ms: u64,
    exhaustion: Option<crate::run_budget::RunBudgetExhaustion>,
    status: CompletionStatus,
    delivered: Vec<String>,
    pending: Vec<String>,
}

pub(super) async fn execute_turn(
    core: &mut RuntimeCore,
    sink: &Arc<SessionSink>,
    storage: &Storage,
    id: SessionId,
    turn: ServerTurn<'_>,
    goal_clock: &SharedGoalClock,
    cancel: CancellationToken,
) -> Result<CompletionStatus> {
    let ServerTurn {
        keep_alive,
        input,
        run,
        prompt,
        checkpoint_position,
        request,
        goal,
        queued_messages,
        wake,
        inspections,
    } = turn;
    let mut execution = TurnExecution {
        core,
        sink,
        storage,
        id,
        goal_clock,
        cancel,
        turn: TurnContext {
            run,
            prompt,
            checkpoint_position,
            request,
            goal,
            queue: queued_messages,
            wake,
            inspections,
        },
    };
    let title = title_source(
        &input,
        prompt,
        sink,
        goal.map(|lease| lease.record.objective.as_str()),
    );
    let mut admission = execution.admit(&input, keep_alive).await?;
    let executed = execution.execute_admitted(input, &admission).await?;
    let settled = execution.settle_children(&mut admission, executed).await?;
    if let Some(title) = title.filter(|_| settled.answered()) {
        execution.name_untitled(&title).await;
    }
    execution.complete(&admission, settled).await
}

/// The words that can name an untitled session, as the reader sees them.
/// Retrying repeats an earlier request, so that request is the subject.
fn title_source(
    input: &TurnInput,
    prompt: &str,
    sink: &SessionSink,
    objective: Option<&str>,
) -> Option<String> {
    match input {
        TurnInput::Checks(_) => None,
        // The launch message activates a goal but says nothing about it.
        // Use the objective captured at dispatch, even if it is replaced
        // or paused before the run settles.
        TurnInput::Prompt if prompt == crate::server::queue::START_GOAL => {
            Some(objective.unwrap_or(prompt).to_owned())
        }
        TurnInput::QueuedGoal {
            objective: display, ..
        }
        | TurnInput::Review { display, .. }
        | TurnInput::PlanComment { display, .. } => Some(display.clone()),
        TurnInput::Images(images) | TurnInput::Resume(images)
            if !images.is_empty() && prompt.trim().is_empty() =>
        {
            Some(IMAGE_MESSAGE.to_owned())
        }
        TurnInput::Resume(_) => sink
            .transcript()
            .into_iter()
            .rev()
            .find_map(|item| match item {
                TranscriptItem::UserMessage { text }
                | TranscriptItem::UserImageMessage { text, .. }
                    if text != prompt =>
                {
                    Some(text)
                }
                _ => None,
            }),
        TurnInput::Prompt
        | TurnInput::Images(_)
        | TurnInput::Plan { .. }
        | TurnInput::ParallelPlan { .. } => Some(prompt.to_owned()),
    }
}

impl SettledTurn {
    /// The model took the request on. A rejected one must not name a session.
    fn answered(&self) -> bool {
        self.exhaustion.is_some()
            || match &self.result {
                Ok(_) => true,
                Err(error) => error.is::<crate::provider::AfterToolResult>(),
            }
    }
}

impl TurnExecution<'_> {
    /// Many models never call `set_session_title`, so fall back to the request
    /// like the terminal does. A title the model did set stays.
    async fn name_untitled(&self, source: &str) {
        let Some(title) = crate::persistence::derive_chat_title(source) else {
            return;
        };
        if let Err(error) = self.storage.seed_session_summary(self.id, &title).await {
            tracing::warn!(%error, "failed to seed session title");
        }
    }

    async fn settle_children(
        &mut self,
        admission: &mut TurnAdmission,
        executed: ExecutedTurn,
    ) -> Result<SettledTurn> {
        self.turn.queue.close();
        let (mut delivered, pending) = self.sink.close_followups(self.turn.run);
        delivered.push(self.turn.request.to_owned());
        // Admission remains owned until actual futures and processes settle.
        self.core.agent.cancel_running_subagents();
        let processes = self.core.stop_processes(Duration::from_secs(5)).await;
        let drain = tokio::time::timeout(Duration::from_secs(5), async {
            while self.core.agent.has_active_subagent_runs() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        anyhow::ensure!(
            drain.is_ok() && processes == crate::runtime::ProcessDrain::Finished,
            "Children did not drain; session retains ownership"
        );
        self.turn.inspections.refresh(self.sink).await;
        self.sink.settle_running_tools();
        let active_ms = admission.lease.finish_main().await?.active_run_ms;
        let exhaustion = if admission.deadline.expired() {
            admission.timeout.exhaustion()
        } else {
            executed
                .result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>())
                .copied()
        };
        let status = completion::execution_status(&executed.result, &self.cancel, exhaustion);
        Ok(SettledTurn {
            result: executed.result,
            active_ms,
            exhaustion,
            status,
            delivered,
            pending,
        })
    }
}
