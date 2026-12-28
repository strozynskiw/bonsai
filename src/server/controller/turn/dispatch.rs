use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::sync::broadcast;

use super::{ExecutedTurn, TurnAdmission, TurnExecution, TurnInput};
use crate::agent::{AgentRunResult, WaitReason};
use crate::background_wake::BackgroundWorkWake;
use crate::runtime::RuntimeCore;
use crate::runtime::execution::{ExecutionContext, ExecutionInput, ExecutionRequest};

impl TurnExecution<'_> {
    pub(super) async fn execute_admitted(
        &mut self,
        input: TurnInput,
        admission: &TurnAdmission,
    ) -> Result<ExecutedTurn> {
        // Subscribe first so a fast background completion cannot race registration.
        let mut wakes = self.core.background_wakes.subscribe();
        let result = if self.cancel.is_cancelled() {
            Ok(AgentRunResult::Interrupted(String::new()))
        } else if admission.timeout.preflight().is_some() {
            Err(anyhow::Error::new(
                admission
                    .timeout
                    .exhaustion()
                    .context("Missing budget reason")?,
            ))
        } else {
            let input = self.execution_input(input).await?;
            let context = ExecutionContext::new(self.cancel.clone().into(), self.sink.clone())
                .with_queue(self.turn.queue);
            let context = if matches!(input, ExecutionInput::Plan { .. }) {
                context.with_context_updates()
            } else {
                context
            };
            ExecutionRequest::new(input)
                .with_admitted_goal(self.turn.goal.cloned())
                .execute(&mut self.core.agent, context)
                .await
        };
        Ok(ExecutedTurn {
            result: self.resume_waiting(result, &mut wakes).await,
        })
    }

    async fn execution_input(&self, input: TurnInput) -> Result<ExecutionInput> {
        let checkpoint = self.turn.checkpoint_position;
        let prompt = self.turn.prompt;
        Ok(match input {
            TurnInput::Review { files, .. } => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.checkpoint_position = Some(checkpoint);
                ExecutionInput::ReviewReply { input, files }
            }
            TurnInput::Checks(workflow) => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.checkpoint_position = Some(checkpoint);
                ExecutionInput::Checks { input, workflow }
            }
            TurnInput::PlanComment { discovery, .. } => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.discovery = discovery;
                input.checkpoint_position = Some(checkpoint);
                input.completion = crate::agent::CompletionSource::Workflow(
                    crate::agent::TaskCompletionContract::plan_action(),
                );
                ExecutionInput::Prompt(input)
            }
            TurnInput::Prompt | TurnInput::QueuedGoal { .. } => {
                let mut input = crate::agent::UserInput::from_text(prompt);
                input.checkpoint_position = Some(checkpoint);
                ExecutionInput::Prompt(input)
            }
            TurnInput::Resume(images) => {
                let mut input = crate::server::images::user_input(prompt, &images);
                input.checkpoint_position = Some(checkpoint);
                input.completion = crate::agent::CompletionSource::LatestRequest;
                ExecutionInput::Prompt(input)
            }
            TurnInput::Images(images) => {
                let mut input = crate::server::images::user_input(prompt, &images);
                input.checkpoint_position = Some(checkpoint);
                ExecutionInput::Prompt(input)
            }
            TurnInput::Plan { plan, phase } => {
                self.mark_plan_started().await?;
                ExecutionInput::Plan {
                    plan,
                    phase,
                    context: crate::agent::PlanContextMode::Clean,
                }
            }
            TurnInput::ParallelPlan { plan, store } => {
                self.mark_plan_started().await?;
                ExecutionInput::ParallelPlan { plan, store }
            }
        })
    }

    /// Record in the library that the session's saved plan is being built.
    async fn mark_plan_started(&self) -> Result<()> {
        let session = self.storage.session_summary(self.id).await?;
        if let Some(saved) = session.and_then(|session| session.source_plan_id) {
            self.storage.mark_plan_started(saved, self.id).await?;
        }
        Ok(())
    }

    async fn resume_waiting(
        &mut self,
        mut result: Result<AgentRunResult>,
        wakes: &mut broadcast::Receiver<BackgroundWorkWake>,
    ) -> Result<AgentRunResult> {
        while let Ok(AgentRunResult::Waiting(wait)) = &result {
            let ready = self.wait_ready(wait.clone(), wakes).await;
            if self.cancel.is_cancelled() {
                break;
            }
            if let Err(error) = ready {
                result = Err(error);
                break;
            }
            if !self.core.agent.goal.automatic_work_allowed().await {
                break;
            }
            result = ExecutionRequest::new(ExecutionInput::Continue)
                .with_admitted_goal(self.turn.goal.cloned())
                .execute(
                    &mut self.core.agent,
                    ExecutionContext::new(self.cancel.clone().into(), self.sink.clone())
                        .with_queue(self.turn.queue),
                )
                .await;
        }
        result
    }

    async fn wait_ready(
        &mut self,
        waiting: WaitReason,
        wakes: &mut broadcast::Receiver<BackgroundWorkWake>,
    ) -> Result<()> {
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => return Ok(()),
                () = self.turn.wake.notified() => { if self.sink.has_pending_followups(self.turn.run) { return Ok(()); } },
                ready = wait_reason(self.core, waiting.clone(), wakes) => return ready,
            }
        }
    }
}

async fn wait_reason(
    core: &mut RuntimeCore,
    waiting: WaitReason,
    wakes: &mut broadcast::Receiver<BackgroundWorkWake>,
) -> Result<()> {
    match waiting {
        WaitReason::BackgroundWork(wait) => loop {
            let wake = wakes
                .recv()
                .await
                .context("Background wake stream lost; explicit recovery required")?;
            if wake.wait == wait {
                core.agent.push_background_work_wake(&wake);
                break;
            }
        },
        WaitReason::Subagents(_) => {
            while core.subagents.has_active_detached() && !core.subagents.agent_wake_ready() {
                core.subagents
                    .wait_for_any_detached(Duration::from_millis(100))
                    .await;
            }
        }
        WaitReason::Peer(wait) => {
            while !core.peer_bus.recheck_wake_subscription(wait).await?
                && core.peer_bus.pending_inbox_count().await? == 0
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        WaitReason::StartNewPlan => bail!("Planning surface handoff requires explicit user action"),
    }
    Ok(())
}
