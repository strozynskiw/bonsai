//! Admitted engine input shared by the product surfaces.
use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::agent::{
    ActivePersona, Agent, AgentRunResult, PlanContextMode, QueuedUserMessageCommand,
    RunCancellation, TaskCompletionContract, UserInput,
};
use crate::output::SharedSink;
use crate::plan::{PlanDoc, SharedPlanStore};
use crate::verification::VerificationWorkflow;

/// Input already admitted under the runtime's workspace and autonomy policy.
#[derive(Debug)]
pub(crate) enum ExecutionInput {
    Prompt(UserInput),
    Continue,
    Retry,
    FocusedCoding {
        prompt: String,
        contract: TaskCompletionContract,
    },
    Verification(VerificationWorkflow),
    /// Run the workflow's commands and report, without a model turn.
    Checks {
        input: UserInput,
        workflow: VerificationWorkflow,
    },
    Plan {
        plan: Box<PlanDoc>,
        phase: Option<usize>,
        context: PlanContextMode,
    },
    /// Give each open task of an approved plan to an agent of its own.
    ParallelPlan {
        plan: Box<PlanDoc>,
        store: SharedPlanStore,
    },
    ReviewReply {
        input: UserInput,
        files: HashSet<PathBuf>,
    },
}

/// One engine dispatch. Managed retries and parked continuations reuse the
/// admitted run's clocks instead of starting another lifecycle.
#[derive(Debug)]
pub(crate) struct ExecutionRequest {
    admission: crate::goal::GoalAdmission,
    input: ExecutionInput,
    persona: Option<ActivePersona>,
    max_turns: Option<usize>,
}

impl ExecutionRequest {
    pub(crate) fn new(input: ExecutionInput) -> Self {
        Self {
            admission: crate::goal::GoalAdmission::Direct,
            input,
            persona: None,
            max_turns: None,
        }
    }

    pub(crate) fn with_admitted_goal(mut self, lease: Option<crate::goal::GoalRunLease>) -> Self {
        self.admission = crate::goal::GoalAdmission::Surface(lease);
        self
    }

    pub(crate) fn with_persona(mut self, persona: ActivePersona) -> Self {
        self.persona = Some(persona);
        self
    }

    pub(crate) fn with_max_turns(mut self, turns: usize) -> Self {
        self.max_turns = Some(turns);
        self
    }

    /// Apply the admitted input and dispatch through the existing agent engine.
    ///
    /// # Errors
    /// Returns context preparation and agent execution errors unchanged.
    pub(crate) async fn execute(
        self,
        agent: &mut Agent,
        context: ExecutionContext<'_>,
    ) -> Result<AgentRunResult> {
        if let Some(persona) = self.persona {
            agent.set_persona(persona);
        }
        if let Some(turns) = self.max_turns {
            agent.set_run_max_turns(turns);
        }
        let input = match self.input {
            ExecutionInput::Prompt(input) => Some(input),
            ExecutionInput::Continue => None,
            ExecutionInput::Retry => {
                agent.begin_retry_last_turn().await?;
                None
            }
            ExecutionInput::FocusedCoding { prompt, contract } => {
                agent.begin_focused_coding_run(&prompt, contract).await;
                None
            }
            ExecutionInput::Verification(workflow) => {
                agent
                    .begin_verification_run(workflow.kind, &workflow.checks, &workflow.prompt)
                    .await;
                None
            }
            ExecutionInput::Plan {
                plan,
                phase,
                context: plan_context,
            } => {
                let seeded = agent
                    .implement_plan_from_with_context(&plan, phase, plan_context)
                    .await;
                if !seeded {
                    context.update_context(agent);
                    return Ok(AgentRunResult::Completed(String::new()));
                }
                None
            }
            ExecutionInput::Checks { input, workflow } => {
                context.update_context(agent);
                return Box::pin(agent.run_checks(
                    input,
                    &workflow,
                    context.cancellation.foreground_token(),
                    context.sink,
                ))
                .await;
            }
            ExecutionInput::ParallelPlan { plan, store } => {
                context.update_context(agent);
                return Box::pin(agent.run_plan_in_parallel(
                    &plan,
                    &store,
                    context.cancellation.foreground_token(),
                    context.sink,
                ))
                .await;
            }
            ExecutionInput::ReviewReply { input, files } => {
                // Review replies use the agent's temporary file-scoped registry
                // and cannot resume with the session's broader tools.
                context.update_context(agent);
                return Box::pin(agent.run_review_reply(
                    input,
                    files,
                    context.cancellation.foreground_token(),
                    context.sink,
                    self.admission,
                ))
                .await;
            }
        };
        context.update_context(agent);
        agent
            .run_dispatch(
                context.cancellation,
                context.sink,
                context.queue,
                input.as_ref(),
                self.admission,
            )
            .await
    }
}

#[derive(Debug, Clone, Copy, Default)]
/// Whether dispatch publishes its prepared context before running the engine.
pub(crate) enum ContextUpdate {
    #[default]
    Quiet,
    Emit,
}

/// Cancellation lanes, event sink and optional borrowed follow-up receiver.
pub(crate) struct ExecutionContext<'a> {
    cancellation: RunCancellation,
    sink: SharedSink,
    queue: Option<&'a mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
    context_update: ContextUpdate,
}

impl std::fmt::Debug for ExecutionContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionContext")
            .field("cancellation", &self.cancellation)
            .field("has_queue", &self.queue.is_some())
            .field("context_update", &self.context_update)
            .finish_non_exhaustive()
    }
}

impl<'a> ExecutionContext<'a> {
    pub(crate) fn new(cancellation: RunCancellation, sink: SharedSink) -> Self {
        Self {
            cancellation,
            sink,
            queue: None,
            context_update: ContextUpdate::Quiet,
        }
    }

    pub(crate) fn with_queue(
        mut self,
        queue: &'a mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    ) -> Self {
        self.queue = Some(queue);
        self
    }

    pub(crate) fn with_context_updates(mut self) -> Self {
        self.context_update = ContextUpdate::Emit;
        self
    }

    pub(crate) fn with_context_update(mut self, update: ContextUpdate) -> Self {
        self.context_update = update;
        self
    }

    fn update_context(&self, agent: &Agent) {
        if matches!(self.context_update, ContextUpdate::Emit) {
            self.sink.context_updated(agent.context_report());
        }
    }
}

#[cfg(test)]
#[path = "execution_tests.rs"]
mod tests;
