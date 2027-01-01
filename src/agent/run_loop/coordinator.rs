use super::deferred_output::DeferredAssistantSink;
use super::model_call::RequestAttempt;
use super::quick_checks::QuickChecks;
use super::*;
use crate::hooks::{HookDecision, NOTICE_PREFIX};
use crate::tool::discovery::DiscoveryMode;
use crate::tool::plan::DraftReview;

pub(super) async fn run(
    agent: &mut Agent,
    cancellation: RunCancellation,
    sink: SharedSink,
    queued_messages: Option<&mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
    opening: Option<OpeningPrompt>,
) -> Result<AgentRunResult> {
    TurnCoordinator::new(agent, cancellation, sink, queued_messages, opening.as_ref())?
        .run(opening)
        .await
}

/// Owns the mutable state and policy decisions for one agent run.
///
/// `Agent` remains the long-lived dependency container and public façade. The
/// coordinator is deliberately short-lived: one instance advances one run
/// through model and tool turns until it produces a terminal outcome.
struct TurnCoordinator<'agent, 'receiver> {
    agent: &'agent mut Agent,
    cancellation_token: CancellationToken,
    detached_subagent_cancellation: CancellationToken,
    sink: SharedSink,
    queued_messages: Option<&'receiver mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
    pending_queued_messages: VecDeque<QueuedUserMessage>,
    cancelled_queued_message_ids: HashSet<u64>,
    tool_schema: ToolSchemaPayload,
    tool_registry: Arc<ToolRegistry>,
    tool_discovery: crate::tool::discovery::ToolDiscovery,
    goal_tool: Option<Arc<dyn crate::tool::Tool>>,
    goal_registry_cache: HashMap<crate::tool::ToolRegistryCacheKey, Arc<ToolRegistry>>,
    state: TurnState,
}

#[derive(Default)]
struct TurnState {
    turns_started: usize,
    reply_only: bool,
    policies: TurnPolicies,
}

impl TurnState {
    fn begin_turn(&mut self) {
        self.turns_started = self.turns_started.saturating_add(1);
    }
}

/// Only consecutive calls on an already accepted claim count. A new
/// instruction, action or candidate answer gives the goal a fresh window.
#[derive(Debug, Default, PartialEq, Eq)]
enum GoalReply {
    #[default]
    Ready,
    Reminded,
    Missing,
}

/// Only an uninterrupted initial batch draft can end with a local invitation.
/// Every fallback is permanent for the remainder of this run.
#[derive(Debug, Default, PartialEq, Eq)]
enum DraftReviewPolicy {
    #[default]
    Planner,
    Eligible,
}

#[derive(Default)]
struct TurnPolicies {
    draft_review: DraftReviewPolicy,
    goal_reply: GoalReply,
    session_title: SessionTitleGuard,
    planning_research: PlanningResearchGuard,
    delegated_read: DelegatedReadGuard,
    repeated_inspection: RepeatedInspectionGuard,
    read_storm: ReadStormGuard,
    repeated_failure: RepeatedFailureGuard,
    implementation_stall: ImplementationStallGuard,
    goal_progress: ImplementationStallGuard,
    recovery: super::recovery::RecoveryAdvisory,
    empty_response_nudges: usize,
    truncated_response_nudges: usize,
    stop_returns: usize,
}

impl TurnPolicies {
    fn new(session_title_policy: SessionTitleRunPolicy) -> Self {
        Self {
            session_title: SessionTitleGuard::new(session_title_policy),
            ..Self::default()
        }
    }

    fn reset_for_user_steering(&mut self) {
        self.draft_review = DraftReviewPolicy::Planner;
        self.session_title
            .reset(SessionTitleRunPolicy::ContinuationOrAutomatic);
        self.planning_research.reset();
        self.delegated_read.reset();
        self.repeated_inspection.reset();
        self.read_storm.reset();
        self.repeated_failure.reset();
        self.recovery = super::recovery::RecoveryAdvisory::default();
        self.reset_implementation_stall_for_external_progress("user steering received");
        self.goal_progress.reset();
        self.goal_reply = GoalReply::Ready;
        self.empty_response_nudges = 0;
        self.truncated_response_nudges = 0;
        self.stop_returns = 0;
    }

    fn observe_tool_execution(&mut self, execution: &ToolExecutionOutcome) {
        if self.draft_review == DraftReviewPolicy::Eligible
            && (execution.reset_loop_guards
                || execution.reused_missing_path
                || !execution.completed_plan_tasks.is_empty()
                || execution.batch_warning.is_some()
                || execution.tool_observations.iter().any(|observation| {
                    observation.status != crate::output::ToolExecutionStatus::Succeeded
                        || observation.leaves_pending_work
                        || observation.mutates_plan
                        || observation.tool_name == "question"
                }))
        {
            self.draft_review = DraftReviewPolicy::Planner;
        }
        self.session_title.observe(&execution.tool_observations);
        self.recovery.observe(&execution.tool_observations);
        self.repeated_failure
            .observe(&execution.tool_observations, execution.reset_loop_guards);
        if execution
            .tool_observations
            .iter()
            .any(|observation| observation.makes_progress)
        {
            self.empty_response_nudges = 0;
        }
        if execution.reset_loop_guards {
            self.recovery = super::recovery::RecoveryAdvisory::default();
            self.session_title
                .reset(SessionTitleRunPolicy::ContinuationOrAutomatic);
            self.planning_research.reset();
            self.delegated_read.reset();
            self.repeated_inspection.reset();
            self.read_storm.reset();
            self.reset_implementation_stall_for_external_progress(
                "queued user steering interrupted the tool batch",
            );
            self.goal_progress.reset();
        }
    }

    fn reset_implementation_stall_for_external_progress(&mut self, reason: &str) {
        let stalled_turns = self.implementation_stall.turns_without_progress;
        self.implementation_stall.reset();
        if stalled_turns > 0 {
            tracing::info!(
                target: "bonsai::guard",
                guard = "implementation_stall",
                action = "reset",
                reason,
                stalled_turns,
                "guard observed external semantic progress"
            );
        }
    }
}

#[derive(Debug)]
enum TurnOutcome {
    Continue,
    Finished(AgentRunResult),
}

impl TurnOutcome {
    /// The run ends as cancelled with no partial answer.
    fn interrupted() -> Self {
        Self::Finished(AgentRunResult::Interrupted(String::new()))
    }
}

impl<'agent, 'receiver> TurnCoordinator<'agent, 'receiver> {
    fn new(
        agent: &'agent mut Agent,
        cancellation: RunCancellation,
        sink: SharedSink,
        queued_messages: Option<&'receiver mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
        opening: Option<&OpeningPrompt>,
    ) -> Result<Self> {
        let session_title_policy = opening
            .map_or(SessionTitleRunPolicy::ContinuationOrAutomatic, |prompt| {
                prompt.policy
            });
        let mut state = TurnState {
            reply_only: std::mem::take(&mut agent.completion.reply_only_retry),
            policies: TurnPolicies::new(session_title_policy),
            ..TurnState::default()
        };
        let goal_tool: Option<Arc<dyn crate::tool::Tool>> = agent
            .goal_run_lease
            .as_ref()
            .filter(|_| agent.execution_lane.kind == ExecutionLaneKind::Parent)
            .map(|lease| {
                Arc::new(crate::tool::goal_complete::GoalCompleteTool::new(
                    agent.goal.clone(),
                    lease.clone(),
                )) as Arc<dyn crate::tool::Tool>
            });
        let mut goal_registry_cache = HashMap::new();
        let base = Self::project_goal_tool(
            agent.tool_registry_for_current_task().snapshot_extensions(),
            goal_tool.as_ref(),
            &mut goal_registry_cache,
        )?;
        let tool_registry = state.policies.session_title.project_registry(base);
        let discovery = opening.map(|prompt| prompt.discovery).unwrap_or_default();
        if discovery == DiscoveryMode::BatchDraft
            && agent.mode == AgentMode::Planning
            && agent.execution_lane.kind == ExecutionLaneKind::Parent
            && !state.reply_only
            && agent.goal_run_lease.is_none()
            && agent.hooks.hook_names().is_empty()
        {
            state.policies.draft_review = DraftReviewPolicy::Eligible;
        }
        let mut tool_discovery = crate::tool::discovery::ToolDiscovery::new(discovery);
        let (tool_registry, advertised) = tool_discovery
            .coding_reads(agent.grouped_coding_reads(agent.mode))
            .project(tool_registry)?;
        let tool_schema = agent.tool_schema_for_registry(&advertised);
        agent.set_run_tool_schema(Some(tool_schema.clone()));
        Ok(Self {
            agent,
            cancellation_token: cancellation.foreground_token(),
            detached_subagent_cancellation: cancellation.detached_subagents_token(),
            sink,
            queued_messages,
            pending_queued_messages: VecDeque::new(),
            cancelled_queued_message_ids: HashSet::new(),
            tool_schema,
            tool_registry,
            tool_discovery,
            goal_tool,
            goal_registry_cache,
            state,
        })
    }

    fn project_goal_tool(
        base: Arc<ToolRegistry>,
        tool: Option<&Arc<dyn crate::tool::Tool>>,
        cache: &mut HashMap<crate::tool::ToolRegistryCacheKey, Arc<ToolRegistry>>,
    ) -> Result<Arc<ToolRegistry>> {
        let Some(tool) = tool else {
            return Ok(base);
        };
        let key = base.cache_key();
        if let Some(projected) = cache.get(&key) {
            return Ok(projected.clone());
        }
        let projected = base.with_extra(tool.clone())?;
        cache.insert(key, projected.clone());
        Ok(projected)
    }

    fn refresh_tool_registry(&mut self) -> Result<()> {
        if self.state.reply_only {
            self.tool_registry = Arc::new(ToolRegistry::new());
            self.tool_schema = self.agent.tool_schema_for_registry(&self.tool_registry);
            self.agent
                .set_run_tool_schema(Some(self.tool_schema.clone()));
            return Ok(());
        }
        let base = Self::project_goal_tool(
            self.agent
                .tool_registry_for_current_task()
                .snapshot_extensions(),
            self.goal_tool.as_ref(),
            &mut self.goal_registry_cache,
        )?;
        let registry = self.state.policies.session_title.project_registry(base);
        let (dispatch, advertised) = self
            .tool_discovery
            .coding_reads(self.agent.grouped_coding_reads(self.agent.mode))
            .project(registry)?;
        self.tool_registry = dispatch;
        self.tool_schema = self.agent.tool_schema_for_registry(&advertised);
        self.agent
            .set_run_tool_schema(Some(self.tool_schema.clone()));
        Ok(())
    }

    async fn accept_queued_steering(&mut self) -> Result<bool> {
        if self
            .agent
            .drain_queued_messages(
                &mut self.queued_messages,
                &mut self.pending_queued_messages,
                &mut self.cancelled_queued_message_ids,
                &self.sink,
            )
            .await?
        {
            self.state.policies.reset_for_user_steering();
            self.agent.set_planning_advisory(None);
            self.refresh_tool_registry()?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn run(mut self, mut opening: Option<OpeningPrompt>) -> Result<AgentRunResult> {
        if !self.cancellation_token.is_cancelled() {
            self.accept_queued_steering().await?;
            self.agent.prepare_pending_issue().await;
        }
        let _subagent_cancel_watcher = SubagentCancelWatcher::spawn(
            self.agent.subagent_runner.clone(),
            self.detached_subagent_cancellation.clone(),
        );
        let max_iterations = self.agent.budget.max_iterations;

        while self.agent.budget.unlimited_turns || self.state.turns_started < max_iterations {
            self.refresh_tool_registry()?;
            self.state.begin_turn();
            let turn = self.advance_turn().await;
            // A later rejection may follow successful tool calls. Keep that
            // history intact, including the user request that authorized it.
            if let Some(prompt) = opening.take()
                && let Err(error) = &turn
                && error
                    .downcast_ref::<crate::provider::ProviderFailure>()
                    .is_some_and(crate::provider::ProviderFailure::rejected_input)
            {
                prompt.discard(self.agent);
                self.agent.emit_context_updated(&self.sink);
            }
            match turn? {
                TurnOutcome::Continue => {}
                TurnOutcome::Finished(result) => {
                    if matches!(result, AgentRunResult::Completed(_)) {
                        self.agent.note_completion_answered();
                        self.agent.apply_episode_completion_boundary();
                    }
                    return Ok(result);
                }
            }
        }

        debug_assert_eq!(self.state.turns_started, max_iterations);
        Err(anyhow::Error::new(
            crate::run_budget::RunBudgetExhaustion::MaxTurns {
                limit: max_iterations,
            },
        ))
    }

    async fn advance_turn(&mut self) -> Result<TurnOutcome> {
        if !self.agent.refresh_goal_context().await? {
            return Ok(TurnOutcome::interrupted());
        }
        if self.agent.execution_lane.kind == ExecutionLaneKind::Parent
            && let Some(interaction) = self.agent.interaction.clone()
        {
            if self.state.policies.draft_review == DraftReviewPolicy::Eligible
                && (interaction.has_question_work().await || interaction.pending_count().await > 0)
            {
                self.state.policies.draft_review = DraftReviewPolicy::Planner;
            }
            for result in interaction.take_question_results().await {
                self.state.policies.draft_review = DraftReviewPolicy::Planner;
                self.record_question_answer(result);
            }
        }
        if self.cancellation_token.is_cancelled() {
            if self.detached_subagent_cancellation.is_cancelled() {
                self.agent.cancel_running_subagents();
            }
            return Ok(TurnOutcome::interrupted());
        }

        // Deliver already queued messages before potentially slow refresh work.
        self.accept_queued_steering().await?;

        self.refresh_external_state().await;
        // Messages may have arrived while either refresh was awaiting work.
        self.accept_queued_steering().await?;
        // An inspection can retain the same prompt prefix. Steering, a
        // question, a failed call or a draft attempt returns to the planner.
        let stage = if self.state.policies.draft_review == DraftReviewPolicy::Eligible
            && self.agent.active_persona.builtin() == Some(AgentMode::Planning)
            && self.tool_discovery.offers_batch_draft()
        {
            PlanningStage::InitialSplit
        } else {
            PlanningStage::Standard
        };
        self.agent.set_planning_stage(stage);
        self.push_turn_budget_note();
        self.agent.caches.last_perf_report = None;
        let deferred_sink = DeferredAssistantSink::new(self.sink.clone());
        let model_sink: SharedSink = deferred_sink.clone();
        let outcome = self
            .agent
            .call_model(
                &self.tool_registry,
                &mut self.tool_schema,
                &model_sink,
                self.cancellation_token.clone(),
            )
            .await;
        // A call that produced no response delivers none of its answer text;
        // a live surface must withdraw whatever it already showed.
        let (response, response_id) = match outcome {
            Ok(ModelCallOutcome::Response(response, id, attempt)) => {
                if self.state.policies.draft_review == DraftReviewPolicy::Eligible
                    && (attempt == RequestAttempt::Retried
                        || response.tool_calls.is_empty()
                        || !self.agent.hooks.hook_names().is_empty()
                        || !matches!(
                            response.terminal,
                            crate::provider::StreamTerminal::Completed(
                                crate::provider::FinishReason::ToolCalls
                                    | crate::provider::FinishReason::Stop
                            )
                        ))
                {
                    self.state.policies.draft_review = DraftReviewPolicy::Planner;
                }
                (response, id)
            }
            Ok(ModelCallOutcome::Interrupted) => {
                deferred_sink.discard();
                return Ok(TurnOutcome::interrupted());
            }
            Err(error) => {
                deferred_sink.discard();
                if error.is::<crate::provider::ProviderFailure>()
                    && self.agent.awaiting_tool_reply()
                {
                    return Err(error.context(crate::provider::AfterToolResult));
                }
                return Err(error);
            }
        };

        self.handle_model_response(response, response_id, deferred_sink)
            .await
    }

    async fn handle_model_response(
        &mut self,
        response: StreamedResponse,
        response_id: crate::provider::ResponseId,
        deferred_sink: Arc<DeferredAssistantSink>,
    ) -> Result<TurnOutcome> {
        // A paused and resumed objective keeps its ID but gets a new run
        // generation. Never execute a response from the previous generation.
        if let Some(lease) = self.agent.goal_run_lease.as_ref()
            && self.agent.goal.snapshot_for_run(lease).await.is_none()
        {
            deferred_sink.discard();
            self.agent.log_response(&response, true);
            return Ok(TurnOutcome::interrupted());
        }

        // Providers use `Completed(Stop)` for an ordinary terminal response;
        // only an explicit interrupted terminal or a stop arriving while the
        // provider call completed ends this turn as cancelled. In particular,
        // an empty completed `Stop` remains eligible for the bounded nudge.
        if response.is_interrupted() || self.cancellation_token.is_cancelled() {
            self.agent.log_response(&response, true);
            if !response.content.is_empty() {
                deferred_sink.flush();
                self.agent
                    .push_message(incomplete_assistant_text_message(&response.content));
                self.agent.emit_context_updated(&self.sink);
            }
            return Ok(TurnOutcome::Finished(AgentRunResult::Interrupted(
                response.content,
            )));
        }

        if matches!(
            response.finish_reason(),
            Some(crate::provider::FinishReason::Length)
        ) {
            return self.continue_after_truncation(&response, &deferred_sink);
        }
        self.state.policies.truncated_response_nudges = 0;

        if let crate::provider::StreamTerminal::Incomplete(reason) = &response.terminal {
            self.agent.log_response(&response, false);
            deferred_sink.discard();
            if !response.content.trim().is_empty() {
                self.agent
                    .push_message(incomplete_assistant_text_message(&response.content));
            }
            self.agent.emit_context_updated(&self.sink);
            bail!(
                "Provider returned an incomplete response ({}); no tool calls were executed and the task was not completed.",
                reason.as_db_str(),
            );
        }

        if response.tool_calls.is_empty() {
            self.state.policies.goal_reply = GoalReply::Ready;
            return self
                .finish_or_continue_without_tools(response, response_id, &deferred_sink)
                .await;
        }

        // Some compatible endpoints emit calls even with no tool schemas.
        // Never dispatch them during answer recovery.
        if self.state.reply_only {
            deferred_sink.discard();
            bail!(
                "The model requested another action during answer recovery. No tool ran. Send a new instruction to authorize more work."
            );
        }
        deferred_sink.flush();
        // A human message may arrive while the provider is streaming. Preserve
        // the complete assistant/tool-result group, but never execute calls
        // that were planned before that steering was visible to the model.
        let queued = next_queued_messages(
            &mut self.queued_messages,
            &mut self.pending_queued_messages,
            &mut self.cancelled_queued_message_ids,
        );
        if !queued.is_empty() {
            self.skip_calls_for_steering(response, response_id, queued)
                .await?;
            return Ok(TurnOutcome::Continue);
        }
        self.execute_tool_turn(response, response_id).await
    }

    /// Keep the volatile git state honest across round-trips: writes and
    /// concurrent edits land mid-run and must be visible on the next turn. A
    /// change counts as external progress for the stall guard and voids any
    /// pending completion claim.
    async fn refresh_external_state(&mut self) {
        let volatile_changed = self.agent.refresh_volatile_project_state().await;
        if volatile_changed {
            self.agent.note_external_finalization_workspace_change();
        }
        let background_changed = self.agent.refresh_background_context(&self.sink).await;
        if !(background_changed || volatile_changed) {
            return;
        }
        if let Some(lease) = &self.agent.goal_run_lease {
            lease.invalidate_completion_claim();
        }
        self.agent.emit_context_updated(&self.sink);
        let reason = match (volatile_changed, background_changed) {
            (true, true) => "workspace and background state changed",
            (true, false) => "workspace state changed",
            (false, true) => "background state changed",
            (false, false) => "external state changed",
        };
        self.state
            .policies
            .reset_implementation_stall_for_external_progress(reason);
    }

    /// Warn the model as the turn budget runs low: the recovery note first,
    /// else (for a coding parent) the note asking it to deliver what it has.
    fn push_turn_budget_note(&mut self) {
        if self.agent.budget.unlimited_turns {
            return;
        }
        let turns = self.state.turns_started;
        let max_turns = self.agent.budget.max_iterations;
        let recovery = &mut self.state.policies.recovery;
        let note = match recovery.next_note(turns, max_turns) {
            Some(note) => Some(note),
            None if self.agent.mode == AgentMode::Coding
                && self.agent.execution_lane.kind == ExecutionLaneKind::Parent =>
            {
                recovery.delivery_note(turns, max_turns, self.agent.self_review.workspace_mutated())
            }
            None => None,
        };
        if let Some(note) = note {
            self.agent.push_harness_note(&note);
        }
    }

    /// A length terminal cannot establish completion or authorize a partially
    /// generated tool batch. Keep only the partial answer as context and nudge
    /// the model to continue, up to the nudge limit.
    fn continue_after_truncation(
        &mut self,
        response: &StreamedResponse,
        deferred_sink: &DeferredAssistantSink,
    ) -> Result<TurnOutcome> {
        self.agent.log_response(response, false);
        deferred_sink.discard();
        if !response.content.trim().is_empty() {
            self.agent
                .push_message(incomplete_assistant_text_message(&response.content));
        }
        if self.state.policies.truncated_response_nudges >= EMPTY_RESPONSE_NUDGE_LIMIT {
            self.agent.emit_context_updated(&self.sink);
            bail!(
                "Model repeatedly truncated its response at the output limit; try a lower reasoning effort or a shorter response."
            );
        }
        self.state.policies.truncated_response_nudges += 1;
        self.agent.push_harness_note(
            "Your previous generation was truncated at its output limit and did not complete the task. \
             No tool calls from that generation were executed. Continue the current task, \
             reissue any intended tool calls in full, and provide a complete concise self-contained final answer. \
             The partial answer was retained as context but was not delivered to the user.",
        );
        self.sink
            .status("Model response was truncated; continuing the current task.");
        self.agent.emit_context_updated(&self.sink);
        Ok(TurnOutcome::Continue)
    }

    /// Record the assistant turn but answer every planned call as skipped,
    /// then apply the steering that arrived while the model was responding.
    async fn skip_calls_for_steering(
        &mut self,
        response: StreamedResponse,
        response_id: crate::provider::ResponseId,
        queued: Vec<QueuedUserMessage>,
    ) -> Result<()> {
        self.agent
            .push_model_response_message(build_assistant_message(&response)?, response_id);
        self.agent.log_response(&response, false);
        self.agent
            .drain_skipped_calls(
                response.tool_calls,
                "Tool skipped because a new queued user message took priority.",
                &self.sink,
                &mut DeferredTurnMessages::default(),
            )
            .await?;
        let queued = self.agent.admit_queued_messages(queued, &self.sink).await;
        self.agent.apply_queued_messages(queued, &self.sink).await?;
        self.state.policies.reset_for_user_steering();
        self.agent.set_planning_advisory(None);
        self.refresh_tool_registry()
    }

    async fn finish_or_continue_without_tools(
        &mut self,
        response: StreamedResponse,
        response_id: crate::provider::ResponseId,
        deferred_sink: &DeferredAssistantSink,
    ) -> Result<TurnOutcome> {
        if self
            .continue_for_queued_steering(&response, &response_id, deferred_sink)
            .await?
        {
            return Ok(TurnOutcome::Continue);
        }
        if self.agent.execution_lane.kind == ExecutionLaneKind::Parent
            && let Some(interaction) = self.agent.interaction.clone()
            && interaction.has_question_work().await
        {
            deferred_sink.discard();
            return Ok(self.wait_for_pending_questions(&interaction).await);
        }
        self.agent.log_response(&response, false);
        self.agent.log_turn_line(
            &[],
            None,
            self.state
                .policies
                .implementation_stall
                .turns_without_progress,
        );
        self.agent.set_planning_advisory(None);
        if response.content.trim().is_empty() {
            deferred_sink.discard();
            return self.nudge_empty_response();
        }
        if self.agent.refresh_background_context(&self.sink).await {
            self.state
                .policies
                .reset_implementation_stall_for_external_progress(
                    "pending background work completed",
                );
            deferred_sink.flush();
            self.agent.push_model_response_message(
                assistant_text_message(&response.content),
                response_id,
            );
            self.agent.emit_context_updated(&self.sink);
            return Ok(TurnOutcome::Continue);
        }
        if let Some(outcome) = self.advance_finalization(&response.content).await? {
            deferred_sink.discard();
            return Ok(outcome);
        }

        if self
            .continue_for_queued_steering(&response, &response_id, deferred_sink)
            .await?
        {
            return Ok(TurnOutcome::Continue);
        }
        let verdict = self.agent.completion_guard_verdict(&response.content).await;
        let stop = if matches!(verdict, CompletionGuardVerdict::Continue { .. }) {
            HookDecision::Continue
        } else {
            let asked = self.agent.ask_stop_hooks(
                &response.content,
                self.state.policies.stop_returns,
                &self.cancellation_token,
                &self.sink,
            );
            match asked.await {
                Some(decision) => decision,
                None => {
                    deferred_sink.discard();
                    return Ok(TurnOutcome::interrupted());
                }
            }
        };
        // Evidence collection and hooks can take a while. Input accepted
        // during that wait must take precedence over this verdict.
        if self
            .continue_for_queued_steering(&response, &response_id, deferred_sink)
            .await?
        {
            return Ok(TurnOutcome::Continue);
        }
        if let HookDecision::Block { reason } = stop
            && matches!(verdict, CompletionGuardVerdict::Accept)
        {
            return Ok(self.send_back(&reason, response, response_id, deferred_sink));
        }
        self.apply_completion_verdict(verdict, response, response_id, deferred_sink)
    }

    /// A `Stop` hook did not accept the answer. Continue with its reason, or
    /// end as unfinished once it has had its say often enough.
    fn send_back(
        &mut self,
        reason: &str,
        response: StreamedResponse,
        response_id: crate::provider::ResponseId,
        deferred_sink: &DeferredAssistantSink,
    ) -> TurnOutcome {
        deferred_sink.flush();
        self.agent
            .push_model_response_message(assistant_text_message(&response.content), response_id);
        if self.state.policies.stop_returns == super::hooks::MAX_STOP_RETURNS {
            self.agent.emit_context_updated(&self.sink);
            self.sink.status(&format!(
                "{NOTICE_PREFIX} A Stop hook still does not accept the answer: {reason}"
            ));
            return TurnOutcome::Finished(AgentRunResult::Incomplete {
                output: response.content,
                failure: CompletionGuardFailure::hook(CompletionGap::StopBlocked, reason),
            });
        }
        self.state.policies.stop_returns += 1;
        self.sink.status(&format!(
            "{NOTICE_PREFIX} A Stop hook sent the answer back ({} of {}): {reason}",
            self.state.policies.stop_returns,
            super::hooks::MAX_STOP_RETURNS,
        ));
        self.agent.push_stop_hook_reason(reason);
        self.agent.emit_context_updated(&self.sink);
        TurnOutcome::Continue
    }

    /// Record the local choice in ordinary history before the next request.
    /// A later failure or cancellation must not erase the user's visible answer.
    fn record_question_answer(&mut self, result: crate::interaction::CompletedQuestion) {
        self.sink.status(&result.history_receipt());
        self.agent.push_harness_note(&result.harness_note());
    }

    /// Wait for the user's answers to pending questions, or for steering to
    /// arrive first, and feed any answers to the model as harness notes.
    async fn wait_for_pending_questions(
        &mut self,
        interaction: &InteractionService,
    ) -> TurnOutcome {
        self.sink.transient_status("Waiting for your answers.");
        let results = tokio::select! {
            results = interaction.wait_question_results(&self.cancellation_token) => results,
            command = async {
                match self.queued_messages.as_mut() {
                    Some(receiver) => receiver.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match command {
                    Some(QueuedUserMessageCommand::Send(message)) => self.pending_queued_messages.push_back(message),
                    Some(QueuedUserMessageCommand::Cancel(id)) => { self.cancelled_queued_message_ids.insert(id); },
                    None => self.queued_messages = None,
                }
                Vec::new()
            },
        };
        for result in results {
            self.record_question_answer(result);
        }
        if self.cancellation_token.is_cancelled() {
            TurnOutcome::interrupted()
        } else {
            TurnOutcome::Continue
        }
    }

    /// An empty answer with no tool calls gets a bounded number of nudges
    /// before the run fails.
    fn nudge_empty_response(&mut self) -> Result<TurnOutcome> {
        if self.state.policies.empty_response_nudges >= EMPTY_RESPONSE_NUDGE_LIMIT {
            bail!(
                "Model produced {} consecutive empty turns (no tool calls, no answer text). \
                 The provider may be truncating very long reasoning — try a lower reasoning \
                 effort for this model, or re-run the task.",
                self.state.policies.empty_response_nudges + 1
            );
        }
        self.state.policies.empty_response_nudges += 1;
        tracing::warn!(
            target: "bonsai::guard",
            guard = "empty_response",
            action = "nudge",
            nudges = self.state.policies.empty_response_nudges,
            "guard nudged model"
        );
        self.agent
            .push_harness_note(&empty_response_nudge_message());
        self.agent.emit_context_updated(&self.sink);
        Ok(TurnOutcome::Continue)
    }

    /// Step the finalization pipeline (self-review, then the after-edit
    /// verification gate) for a candidate final answer. `Some` means the
    /// answer is held back: a review or verification turn was injected, or
    /// the run was cancelled.
    async fn advance_finalization(&mut self, candidate: &str) -> Result<Option<TurnOutcome>> {
        let permission_denied = self.agent.completion_has_permission_denial();
        match self.agent.finalization_step() {
            FinalizationStep::Review => {
                let injected = !permission_denied
                    && self
                        .agent
                        .maybe_self_review(&self.sink, self.cancellation_token.clone())
                        .await;
                self.agent.resolve_finalization_review(injected);
                if injected {
                    self.agent.emit_context_updated(&self.sink);
                    return Ok(Some(TurnOutcome::Continue));
                }
            }
            FinalizationStep::FinishRepairs => {
                self.agent.finalize_pending_self_review(candidate);
                self.agent.finish_finalization_review_repairs();
            }
            FinalizationStep::FinalGate
            | FinalizationStep::FinishFinalGate
            | FinalizationStep::Complete => {}
        }
        if self.cancellation_token.is_cancelled() {
            return Ok(Some(TurnOutcome::interrupted()));
        }

        if self.agent.finalization_step() == FinalizationStep::FinalGate {
            let already_running = self.agent.verification_is_active();
            let quick = if already_running || permission_denied {
                QuickChecks::NotDue
            } else {
                self.agent
                    .run_quick_checks(&self.sink, &self.cancellation_token)
                    .await?
            };
            if quick == QuickChecks::Failed {
                self.agent.resolve_finalization_gate(true);
                self.agent.emit_context_updated(&self.sink);
                return Ok(Some(TurnOutcome::Continue));
            }
            let already_running = already_running || quick == QuickChecks::Settled;
            let injected = already_running
                || !permission_denied
                    && self.agent.after_edit_verification_configured()
                    && self
                        .agent
                        .maybe_verify_after_edit(&self.sink, self.cancellation_token.clone())
                        .await;
            self.agent.resolve_finalization_gate(injected);
            if injected && !already_running {
                self.agent.emit_context_updated(&self.sink);
                return Ok(Some(TurnOutcome::Continue));
            }
        }

        // A focused verification run is terminalized by the run wrapper, but
        // the completion decision must see that final typed record before it
        // can accept the candidate response. Terminalize it here with the same
        // candidate result; the wrapper's later call is then a no-op.
        let candidate_result = Ok(AgentRunResult::Completed(candidate.to_string()));
        if self.agent.finalization_step() == FinalizationStep::FinishFinalGate {
            self.agent.finish_verification_run(&candidate_result).await;
        }
        if self.cancellation_token.is_cancelled() {
            return Ok(Some(TurnOutcome::interrupted()));
        }
        Ok(None)
    }

    /// Accept the final answer, continue once with the guard's note, or end
    /// the run as incomplete, per the completion-evidence verdict.
    fn apply_completion_verdict(
        &mut self,
        verdict: CompletionGuardVerdict,
        response: StreamedResponse,
        response_id: crate::provider::ResponseId,
        deferred_sink: &DeferredAssistantSink,
    ) -> Result<TurnOutcome> {
        match verdict {
            CompletionGuardVerdict::Accept => {}
            CompletionGuardVerdict::Continue { note } => {
                deferred_sink.discard();
                tracing::warn!(
                    target: "bonsai::guard",
                    guard = "completion_evidence",
                    action = "continue_once",
                    "guard continued incomplete task"
                );
                self.agent.push_harness_note(&note);
                self.agent.emit_context_updated(&self.sink);
                return Ok(TurnOutcome::Continue);
            }
            CompletionGuardVerdict::Reject(failure) => {
                deferred_sink.flush();
                self.agent.push_model_response_message(
                    assistant_text_message(&response.content),
                    response_id,
                );
                self.agent.emit_context_updated(&self.sink);
                tracing::warn!(
                    target: "bonsai::guard",
                    guard = "completion_evidence",
                    action = "reject",
                    outcome = ?failure.outcome,
                    gaps = failure.gaps.len(),
                    "guard rejected incomplete task"
                );
                return Ok(TurnOutcome::Finished(AgentRunResult::Incomplete {
                    output: response.content,
                    failure,
                }));
            }
        }

        deferred_sink.flush();
        self.agent
            .push_model_response_message(assistant_text_message(&response.content), response_id);
        self.agent.emit_context_updated(&self.sink);
        Ok(TurnOutcome::Finished(AgentRunResult::Completed(
            response.content,
        )))
    }

    /// A response cannot finish a run while newer human input is already queued.
    async fn continue_for_queued_steering(
        &mut self,
        response: &StreamedResponse,
        response_id: &crate::provider::ResponseId,
        deferred_sink: &DeferredAssistantSink,
    ) -> Result<bool> {
        let queued = next_queued_messages(
            &mut self.queued_messages,
            &mut self.pending_queued_messages,
            &mut self.cancelled_queued_message_ids,
        );
        let queued = self.agent.admit_queued_messages(queued, &self.sink).await;
        if queued.is_empty() {
            return Ok(false);
        }
        if !response.content.trim().is_empty() {
            deferred_sink.flush();
            self.agent.push_model_response_message(
                assistant_text_message(&response.content),
                response_id.clone(),
            );
        } else {
            deferred_sink.discard();
        }
        self.agent.apply_queued_messages(queued, &self.sink).await?;
        self.state.policies.reset_for_user_steering();
        self.agent.set_planning_advisory(None);
        self.refresh_tool_registry()?;
        Ok(true)
    }

    async fn execute_tool_turn(
        &mut self,
        mut response: StreamedResponse,
        response_id: crate::provider::ResponseId,
    ) -> Result<TurnOutcome> {
        self.agent.note_completion_reply();
        super::settlement::checkpoint_child_progress(self.agent).await?;
        let mut preview_read = false;
        let dispatch = if let Some((reads, grouped)) = self
            .tool_discovery
            .expand_read_files(&response.tool_calls, &self.tool_registry)
        {
            preview_read = reads.len() > crate::tool::read_files::WAVE_SIZE;
            self.agent.tool_call_identities.record_read_group(&reads);
            response.tool_calls = reads;
            grouped
        } else {
            self.tool_registry.clone()
        };
        let has_other_tool = response
            .tool_calls
            .iter()
            .any(|call| call.name != "goal_complete");
        if has_other_tool && let Some(lease) = &self.agent.goal_run_lease {
            lease.invalidate_completion_claim();
        }
        let mut tool_decisions = self
            .evaluate_tool_guards(&response, has_other_tool, &dispatch)
            .await?;
        let refused = &self.agent.completion.unavailable_approvals;
        if !refused.is_empty()
            && response
                .tool_calls
                .iter()
                .all(|call| refused.contains(&approval_fingerprint(call)))
        {
            self.agent.log_response(&response, false);
            let failure = self.agent.repeated_unavailable_approval().await;
            return Ok(TurnOutcome::Finished(AgentRunResult::Incomplete {
                output: failure.detail.clone(),
                failure,
            }));
        }
        tool_decisions.preview_read = preview_read;

        self.agent
            .push_model_response_message(build_assistant_message(&response)?, response_id);
        self.agent.emit_context_updated(&self.sink);
        self.agent.log_response(&response, false);
        let review = self.prepare_draft_review(&response, &mut tool_decisions);

        let tool_execution = self
            .agent
            .execute_tool_calls(
                &response.tool_calls,
                &dispatch,
                tool_decisions,
                &self.sink,
                self.cancellation_token.clone(),
                QueuedMessageState {
                    receiver: &mut self.queued_messages,
                    pending: &mut self.pending_queued_messages,
                    cancelled_ids: &mut self.cancelled_queued_message_ids,
                },
            )
            .await?;
        // A completion claim in a mixed batch cannot attest to work that may
        // have run after it. Require a fresh standalone claim on a later turn.
        if has_other_tool && let Some(lease) = &self.agent.goal_run_lease {
            lease.invalidate_completion_claim();
        }
        let implementation_stall = self.observe_tool_execution(&response, &tool_execution)?;

        let review = review.filter(|_| {
            !tool_execution.reset_loop_guards
                && tool_execution.completed_plan_tasks.is_empty()
                && tool_execution.batch_warning.is_none()
                && matches!(tool_execution.tool_observations.as_slice(), [observation]
                    if observation.tool_name == "plan_replace_draft"
                        && observation.mutates_plan
                        && !observation.leaves_pending_work
                        && observation.status == crate::output::ToolExecutionStatus::Succeeded)
        });
        let outcome = self.finish_tool_turn(tool_execution, implementation_stall)?;
        if let Some(review) = review
            && matches!(outcome, TurnOutcome::Continue)
        {
            return self.offer_draft_review(review).await;
        }
        if self.state.policies.goal_reply != GoalReply::Missing
            || !matches!(outcome, TurnOutcome::Continue)
        {
            return Ok(outcome);
        }
        let failure = self.agent.missing_goal_answer().await;
        // A stop or steering accepted while collecting evidence wins.
        self.accept_queued_steering().await?;
        if self.cancellation_token.is_cancelled()
            || self
                .agent
                .goal_run_lease
                .as_ref()
                .is_some_and(|lease| lease.is_invalidated())
        {
            return Ok(TurnOutcome::interrupted());
        }
        if self.state.policies.goal_reply != GoalReply::Missing {
            return Ok(TurnOutcome::Continue);
        }
        Ok(TurnOutcome::Finished(AgentRunResult::Incomplete {
            output: failure.detail.clone(),
            failure,
        }))
    }

    /// Consume metadata on execution copies even for a declined or mixed
    /// request. Only the first standalone draft can ask to finish this run.
    fn prepare_draft_review(
        &mut self,
        response: &StreamedResponse,
        decisions: &mut ToolDecisions,
    ) -> Option<DraftReview> {
        let mut requested = None;
        for call in &response.tool_calls {
            if call.name != "plan_replace_draft" {
                continue;
            }
            let mut execution = call.clone();
            let review = self.tool_discovery.take_draft_review(&mut execution);
            if execution.arguments != call.arguments {
                decisions
                    .draft_arguments
                    .insert(call.arguments.clone(), execution.arguments);
            }
            if std::mem::take(&mut self.state.policies.draft_review) == DraftReviewPolicy::Eligible
                && response.tool_calls.len() == 1
                && response.content.trim().is_empty()
                && !call.id.trim().is_empty()
                && self.agent.hooks.hook_names().is_empty()
            {
                requested = review;
            }
        }
        requested
    }

    async fn offer_draft_review(&mut self, review: DraftReview) -> Result<TurnOutcome> {
        if self.cancellation_token.is_cancelled() {
            return Ok(TurnOutcome::interrupted());
        }
        let Some(tasks) = review.ready_tasks() else {
            return Ok(TurnOutcome::Continue);
        };
        if let Some(outcome) = self.draft_review_blocked(&review, tasks).await? {
            return Ok(outcome);
        }
        let text = format!(
            "Review the {tasks} tasks and their files, or ask for changes. To start, type go in the terminal or choose Run in parallel in the browser."
        );
        if let Some(outcome) = self.advance_finalization(&text).await? {
            return Ok(outcome);
        }
        let verdict = tokio::select! {
            biased;
            _ = self.cancellation_token.cancelled() => return Ok(TurnOutcome::interrupted()),
            verdict = self.agent.completion_guard_verdict(&text) => verdict,
        };
        // Finalization and evidence collection can both await shared state.
        // Leave any blocked or stale candidate with the planner.
        if let Some(outcome) = self.draft_review_blocked(&review, tasks).await? {
            return Ok(outcome);
        }
        if !matches!(verdict, CompletionGuardVerdict::Accept) {
            return Ok(TurnOutcome::Continue);
        }

        // This is a local invitation. Only the preceding provider response
        // owns a native response binding and a usage row.
        self.agent.set_planning_advisory(None);
        self.agent.push_message(assistant_text_message(&text));
        self.sink.assistant_delta(&text);
        self.sink.assistant_done();
        self.agent.emit_context_updated(&self.sink);
        Ok(TurnOutcome::Finished(AgentRunResult::Completed(text)))
    }

    async fn draft_review_blocked(
        &mut self,
        review: &DraftReview,
        tasks: usize,
    ) -> Result<Option<TurnOutcome>> {
        let changed = self.agent.refresh_background_context(&self.sink).await;
        let pending = match &self.agent.interaction {
            Some(interaction) => {
                interaction.pending_count().await > 0 || interaction.has_question_work().await
            }
            None => false,
        };
        let steered = self.accept_queued_steering().await?;
        if self.cancellation_token.is_cancelled() {
            return Ok(Some(TurnOutcome::interrupted()));
        }
        if changed
            || pending
            || steered
            || self.agent.completion_has_permission_denial()
            || self.agent.verification_is_active()
            || self.agent.self_review.workspace_mutated()
            || !self.agent.hooks.hook_names().is_empty()
            || review.ready_tasks() != Some(tasks)
        {
            return Ok(Some(TurnOutcome::Continue));
        }
        Ok(None)
    }

    fn finish_tool_turn(
        &mut self,
        tool_execution: ToolExecutionOutcome,
        implementation_stall: ImplementationStallDecision,
    ) -> Result<TurnOutcome> {
        if tool_execution.interrupted_mid_tools {
            if self.detached_subagent_cancellation.is_cancelled() {
                self.agent.cancel_running_subagents();
            }
            return Ok(TurnOutcome::interrupted());
        }
        if !tool_execution.detached_subagent_ids.is_empty() {
            return Ok(TurnOutcome::Finished(AgentRunResult::Waiting(
                WaitReason::Subagents(tool_execution.detached_subagent_ids),
            )));
        }
        if let Some(reason) = tool_execution.wait_reason {
            return Ok(TurnOutcome::Finished(AgentRunResult::Waiting(reason)));
        }
        if let Some(blocker) = self.agent.verification_blocker() {
            bail!(blocker.to_string());
        }

        // Harness notes are appended after tool results so they remain the
        // final model-visible message without invalidating the prompt prefix.
        if let Some(transition) = implementation_stall.transition {
            let turns = self
                .state
                .policies
                .implementation_stall
                .turns_without_progress;
            tracing::warn!(
                target: "bonsai::guard",
                guard = "implementation_stall",
                action = transition.phase.label(),
                turns,
                evidence = %transition.evidence,
                "implementation stall guard transitioned"
            );
            self.agent.push_harness_note(&transition.note);
            self.agent.emit_context_updated(&self.sink);
            if transition.phase == ImplementationStallPhase::Stop {
                let failure =
                    CompletionGuardFailure::implementation_stall(turns, &transition.evidence);
                return Ok(TurnOutcome::Finished(AgentRunResult::Incomplete {
                    output: failure.detail.clone(),
                    failure,
                }));
            }
        }

        Ok(TurnOutcome::Continue)
    }

    /// Run every pre-execution guard over the model's tool calls and collect
    /// the per-call rejections and precomputed results `execute_tool_calls`
    /// applies. Guards that resolve to a terminal action fail the turn.
    async fn evaluate_tool_guards(
        &mut self,
        response: &StreamedResponse,
        has_other_tool: bool,
        dispatch: &ToolRegistry,
    ) -> Result<ToolDecisions> {
        let guards = self.resolve_turn_guards(response).await?;
        self.record_inspection_declaration(response);
        let reads = self.agent.plan_reads(&response.tool_calls, dispatch);
        let auto_background = self
            .agent
            .auto_background_verification_calls(&response.tool_calls)
            .await;
        let mut finalization = self.agent.finalization_rejections(&response.tool_calls);
        let policy = &mut self.state.policies.goal_reply;
        *policy = if !has_other_tool
            && self.goal_tool.is_some()
            && let Some(lease) = &self.agent.goal_run_lease
            && self.agent.goal.completion_claimed(lease).await
        {
            match policy {
                GoalReply::Ready => GoalReply::Reminded,
                GoalReply::Reminded | GoalReply::Missing => GoalReply::Missing,
            }
        } else {
            GoalReply::Ready
        };
        let reason = match policy {
            GoalReply::Ready if response.tool_calls.len() == 1 => None,
            GoalReply::Ready => Some("Call goal_complete alone after all other work has finished."),
            GoalReply::Reminded | GoalReply::Missing => Some(
                "Goal completion was already claimed. Give the user the final answer now without repeating goal_complete.",
            ),
        };
        if let Some(reason) = reason {
            for call in response
                .tool_calls
                .iter()
                .filter(|call| call.name == "goal_complete")
            {
                finalization
                    .entry(call.id.clone())
                    .or_insert_with(|| reason.to_owned());
            }
        }

        Ok(ToolDecisions {
            reads,
            auto_background,
            finalization,
            ..guards
        })
    }

    async fn resolve_turn_guards(&mut self, response: &StreamedResponse) -> Result<ToolDecisions> {
        let policies = &mut self.state.policies;
        let session_title_action = policies.session_title.action_for(&response.tool_calls);
        let session_title_rejection =
            resolve_guard(self.agent, "session_title", session_title_action, response)?;
        let planning_research_action = self
            .agent
            .planning_research_action(&response.tool_calls, &mut policies.planning_research);
        let planning_research_rejection = resolve_guard(
            self.agent,
            "planning_research",
            planning_research_action,
            response,
        )?;
        // A hook, peer, or editor can change a file after request preflight
        // while the model is responding. Refresh before both delegated-overlap
        // admission and compact-reuse decisions so stale child evidence cannot
        // reject a necessary parent read.
        self.agent.refresh_read_evidence_freshness().await;
        let delegated_read_action = self
            .agent
            .delegated_read_action(&response.tool_calls, &mut policies.delegated_read);
        let delegated_read_rejection = resolve_guard(
            self.agent,
            "delegated_read",
            delegated_read_action,
            response,
        )?;
        let (repeated_inspection_rejection, read_storm_rejection) =
            self.resolve_read_guards(response).await?;
        let policies = &mut self.state.policies;
        let repeated_failure_action = policies.repeated_failure.action_for(&response.tool_calls);
        let repeated_failure_rejection = resolve_guard(
            self.agent,
            "repeated_failure",
            repeated_failure_action,
            response,
        )?;
        Ok(ToolDecisions {
            session_title: session_title_rejection.unwrap_or_default(),

            planning_research: planning_research_rejection,
            delegated_read: delegated_read_rejection.unwrap_or_default(),
            repeated_inspection: repeated_inspection_rejection,
            read_storm: read_storm_rejection,
            repeated_failure: repeated_failure_rejection.unwrap_or_default(),

            ..ToolDecisions::default()
        })
    }

    async fn resolve_read_guards(
        &mut self,
        response: &StreamedResponse,
    ) -> Result<(Option<String>, Option<HashSet<String>>)> {
        let policies = &mut self.state.policies;
        let read_target_versions = self.agent.read_target_versions(&response.tool_calls).await;
        let mut repeated_inspection_action = if self.agent.persona_planning_budget() {
            None
        } else {
            policies
                .repeated_inspection
                .action_for_with_versions(&response.tool_calls, &read_target_versions)
        };
        let read_storm_action = if self.agent.persona_planning_budget() {
            None
        } else {
            policies
                .read_storm
                .action_for_with_versions(&response.tool_calls, &read_target_versions)
        };
        // Both guards describe the same read-only behavior at different
        // granularities. Prefer the path-specific storm verdict when both fire
        // on one turn, and reset only its generic sibling. Resetting both lost
        // the recovery strike and let a true loop alternate forever.
        if read_storm_action.is_some() {
            policies.repeated_inspection.reset();
            repeated_inspection_action = None;
        } else if repeated_inspection_action.is_some() {
            policies.read_storm.reset();
        }
        let repeated_inspection_rejection = resolve_guard(
            self.agent,
            "repeated_inspection",
            repeated_inspection_action,
            response,
        )?;
        let read_storm_rejection =
            resolve_guard(self.agent, "read_storm", read_storm_action, response)?;
        Ok((repeated_inspection_rejection, read_storm_rejection))
    }

    /// Record the model's declared inspection batching for this turn's usage
    /// diagnostics when it called a batchable single-call tool.
    fn record_inspection_declaration(&mut self, response: &StreamedResponse) {
        if !response
            .tool_calls
            .iter()
            .any(|call| batchable_single_call_tool(&call.name))
        {
            return;
        }
        let (classification, dependency_reason) = inspection_declaration(&response.content);
        if let Some(turn) = self.agent.usage.turns_mut().last_mut() {
            turn.inspection_batch = Some(InspectionBatchDiagnostics {
                emitted_calls: response.tool_calls.len(),
                planned_widths: Vec::new(),
                actual_widths: Vec::new(),
                classification,
                dependency_reason,
                singleton_streak: 0,
                advisory_emitted: false,
            });
        }
    }

    /// Feed the executed batch to the loop policies and completion tracking,
    /// and return the implementation-stall verdict for the turn.
    fn observe_tool_execution(
        &mut self,
        response: &StreamedResponse,
        tool_execution: &ToolExecutionOutcome,
    ) -> Result<ImplementationStallDecision> {
        self.state.policies.observe_tool_execution(tool_execution);
        self.refresh_tool_registry()?;
        self.observe_completion_effects(tool_execution);
        if tool_execution.reset_loop_guards {
            self.agent.set_planning_advisory(None);
        }
        // A steered turn never counts toward the stall: its queued user
        // message reset the policy state before execution.
        let implementation_stall =
            if !tool_execution.reset_loop_guards && self.agent.implementation_stall_guarded() {
                self.state
                    .policies
                    .implementation_stall
                    .observe_turn(&tool_execution.tool_observations)
            } else {
                ImplementationStallDecision {
                    made_progress: tool_execution
                        .tool_observations
                        .iter()
                        .any(|observation| observation.makes_progress),
                    ..ImplementationStallDecision::default()
                }
            };
        if let Some(reason) = implementation_stall.progress_reason.as_deref() {
            tracing::info!(
                target: "bonsai::guard",
                guard = "implementation_stall",
                action = "progress",
                reason,
                "guard observed semantic progress"
            );
        }
        if implementation_stall.made_progress {
            self.state.policies.empty_response_nudges = 0;
        }
        if self.agent.goal_run_lease.is_some()
            && !tool_execution.reset_loop_guards
            && self
                .state
                .policies
                .goal_progress
                .observe_turn(&tool_execution.tool_observations)
                .made_progress
        {
            self.agent.note_goal_progress();
        }
        self.agent.log_turn_line(
            &response.tool_calls,
            Some(implementation_stall.made_progress),
            self.state
                .policies
                .implementation_stall
                .turns_without_progress,
        );

        Ok(implementation_stall)
    }

    fn observe_completion_effects(&mut self, tool_execution: &ToolExecutionOutcome) {
        if tool_execution.tool_observations.iter().any(|observation| {
            observation.tool_name != "goal_complete"
                && matches!(
                    observation.status,
                    crate::output::ToolExecutionStatus::Succeeded
                        | crate::output::ToolExecutionStatus::Started
                )
        }) {
            self.agent.note_completion_action();
        }
        if tool_execution.tool_observations.iter().any(|observation| {
            observation.status == crate::output::ToolExecutionStatus::Succeeded
                && observation.mutates_plan
        }) {
            self.agent.completion.plan_mutated = true;
        }
        if tool_execution
            .tool_observations
            .iter()
            .any(|observation| observation.leaves_pending_work)
        {
            self.agent.note_completion_pending_work_started();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_steering_is_delivered_before_workspace_refresh() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FinishedProvider;
        #[async_trait::async_trait]
        impl crate::provider::test_utils::ScriptedProvider for FinishedProvider {
            async fn stream(
                &self,
                _messages: &[ChatCompletionRequestMessage],
                _tools: &[async_openai::types::chat::ChatCompletionTool],
                _cancellation: CancellationToken,
                _sink: SharedSink,
            ) -> crate::provider::ProviderResult<StreamedResponse> {
                Ok(StreamedResponse {
                    content: "Done".to_string(),
                    ..StreamedResponse::default()
                })
            }
        }

        struct QueueSink {
            marker: std::path::PathBuf,
            delivered_before_refresh: AtomicBool,
        }
        impl crate::output::OutputSink for QueueSink {
            fn queued_user_message_sent(&self, _id: u64, _text: &str) {
                self.delivered_before_refresh
                    .store(!self.marker.exists(), Ordering::SeqCst);
            }
        }

        let fixture = crate::tool::test_utils::TestFixture::new();
        crate::util::git::setup_test_clean_filter(&fixture.project_root);
        let marker = fixture.project_root.join("clean-filter-ran");
        let project_context = crate::context::project_context_snapshot(&fixture.project_root);
        let _ = std::fs::remove_file(&marker);
        let registry = Arc::new(ToolRegistry::new());
        let mut agent = Agent::builder(
            Box::new(FinishedProvider),
            registry.clone(),
            registry,
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .project_context_snapshot(project_context)
        .build()
        .unwrap();
        agent.set_refresh_volatile(true);
        agent.begin_inferred_completion_task("Explain the module");
        let sink = Arc::new(QueueSink {
            marker: marker.clone(),
            delivered_before_refresh: AtomicBool::new(false),
        });
        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender
            .send(QueuedUserMessageCommand::Send(QueuedUserMessage {
                id: 1,
                display_text: "Also explain the edge cases".into(),
                transcript_text: "Also explain the edge cases".into(),
                input: UserInput::from_text("Also explain the edge cases"),
            }))
            .unwrap();
        let mut coordinator = TurnCoordinator::new(
            &mut agent,
            RunCancellation::split(),
            sink.clone(),
            Some(&mut receiver),
            None,
        )
        .unwrap();
        let _ = coordinator.advance_turn().await.unwrap();

        assert!(sink.delivered_before_refresh.load(Ordering::SeqCst));
        assert!(
            marker.exists(),
            "workspace refresh should have run after delivery"
        );
    }

    #[tokio::test]
    async fn steering_received_during_completion_evidence_prevents_terminal_success() {
        struct UnusedProvider;

        #[async_trait::async_trait]
        impl crate::provider::test_utils::ScriptedProvider for UnusedProvider {
            async fn stream(
                &self,
                _messages: &[ChatCompletionRequestMessage],
                _tools: &[async_openai::types::chat::ChatCompletionTool],
                _cancellation: CancellationToken,
                _sink: SharedSink,
            ) -> crate::provider::ProviderResult<StreamedResponse> {
                unreachable!("completion evidence must not call the model")
            }
        }

        let fixture = crate::tool::test_utils::TestFixture::new();
        let registry = Arc::new(ToolRegistry::new());
        let mut agent = Agent::builder(
            Box::new(UnusedProvider) as Box<dyn crate::provider::Provider>,
            registry.clone(),
            registry,
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .build()
        .unwrap();
        agent.set_self_review_mode(crate::self_review::SelfReviewMode::Off);
        agent.begin_inferred_completion_task("Explain the module");
        let todos = Arc::new(tokio::sync::Mutex::new(crate::todo::TodoStore::new()));
        agent.set_todo_store(todos.clone());
        let todo_guard = todos.lock().await;
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let sink: SharedSink = Arc::new(crate::output::StdoutSink);
        let deferred = DeferredAssistantSink::new(sink.clone());
        let mut coordinator = TurnCoordinator::new(
            &mut agent,
            RunCancellation::split(),
            sink,
            Some(&mut receiver),
            None,
        )
        .unwrap();
        let mut finish = Box::pin(coordinator.finish_or_continue_without_tools(
            StreamedResponse {
                content: "Initial answer".into(),
                ..StreamedResponse::default()
            },
            crate::provider::ResponseId::new(),
            &deferred,
        ));
        // No provider or tool can suspend this path. The held todo lock makes
        // the first poll stop inside completion evidence, after its queue check.
        assert!(futures::poll!(finish.as_mut()).is_pending());
        sender
            .send(QueuedUserMessageCommand::Send(QueuedUserMessage {
                id: 1,
                display_text: "Also explain the edge cases".into(),
                transcript_text: "Also explain the edge cases".into(),
                input: UserInput::from_text("Also explain the edge cases"),
            }))
            .unwrap();
        drop(todo_guard);
        assert!(matches!(finish.await.unwrap(), TurnOutcome::Continue));
        assert!(coordinator.agent.completion_guard_trace().is_none());
        assert!(
            coordinator.agent.messages.iter().any(|message| {
                message_content_string(message) == "Also explain the edge cases"
            })
        );
    }

    #[test]
    fn turn_state_counts_started_turns() {
        let mut state = TurnState::default();

        state.begin_turn();
        state.begin_turn();

        assert_eq!(state.turns_started, 2);
    }

    #[test]
    fn user_steering_resets_transient_policy_state() {
        let mut policies = TurnPolicies {
            empty_response_nudges: 2,
            ..TurnPolicies::default()
        };
        policies.implementation_stall.turns_without_progress = 5;

        policies.reset_for_user_steering();

        assert_eq!(policies.empty_response_nudges, 0);
        assert_eq!(policies.implementation_stall.turns_without_progress, 0);
    }

    #[test]
    fn only_progress_resets_empty_response_nudges() {
        let mut policies = TurnPolicies {
            empty_response_nudges: 2,
            ..TurnPolicies::default()
        };
        let mut execution = ToolExecutionOutcome {
            tool_observations: vec![ToolCallObservation {
                signature: "read:{}".to_string(),
                tool_name: "read".to_string(),
                resolves_plan_finding: false,
                mutates_plan: false,
                status: crate::output::ToolExecutionStatus::Succeeded,
                makes_progress: false,
                progress_reason: None,
                semantic_evidence: None,
                leaves_pending_work: false,
            }],
            ..ToolExecutionOutcome::default()
        };

        policies.observe_tool_execution(&execution);
        assert_eq!(policies.empty_response_nudges, 2);

        execution.tool_observations[0].makes_progress = true;
        policies.observe_tool_execution(&execution);
        assert_eq!(policies.empty_response_nudges, 0);
    }
}
