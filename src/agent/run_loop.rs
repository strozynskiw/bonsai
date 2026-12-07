use super::*;
use crate::util::tool_args::normalize_tool_call_arguments_json;

mod context;
mod coordinator;
mod deferred_output;
pub(super) mod recovery;
mod tools;
use tools::ToolCallEnv;
mod verification;

const REPEATED_INSPECTION_TURN_LIMIT: usize = 2;
/// Structured file reads get one extra turn so the sequence can be: real
/// bytes, compact pointer, explicit real-byte refresh.
const STRUCTURED_READ_REPEAT_TURN_LIMIT: usize = 3;
/// How many recent inspection-only turn signatures to remember, so an
/// *alternating* loop (e.g. `read` ↔ `git status` as separate turns) is caught
/// as re-visiting a small set — not just byte-identical consecutive repeats
///.
const INSPECTION_WINDOW: usize = 6;
/// Consecutive one-small-call turns before the batching advisory fires.
/// Static prompt guidance alone is not enough: a gpt-5.5 run averaged
/// 1.16 tool calls per turn across 86 turns with the batching rule already in
/// its system prompt, and every extra round-trip re-sends the full prompt.
const BATCHING_HINT_STREAK: usize = 3;
/// Distinct model turns that may touch the same file-read target before Bonsai
/// treats it as a loop: one real read, one compact pointer, and one explicit
/// refresh. Counts turns, not calls, so one batched multi-window inspection is
/// still allowed.
const READ_STORM_TARGET_TURN_LIMIT: usize = 3;
/// A guard rejection opens one fresh inspection budget. Crossing the same
/// boundary again without redirecting, mutating, or observing changed bytes is
/// a proven non-progress loop and becomes a typed blocker.
const READ_GUARD_RECOVERY_LIMIT: usize = 1;
const PLANNING_RESEARCH_REJECTION_LIMIT: usize = 1;
/// Let a failed call retry once in case the failure was transient. A third
/// identical request is rejected with corrective guidance; repeating it after
/// that ends the run instead of burning the full iteration budget.
const REPEATED_FAILED_CALL_LIMIT: usize = 2;
const REPEATED_FAILED_CALL_REJECTION_LIMIT: usize = 1;
const FAILED_CALL_WINDOW: usize = 8;
/// One rejected title-only turn is enough guidance. Repeating the metadata call
/// after that proves the model is not advancing the human task.
const SESSION_TITLE_ONLY_REJECTION_LIMIT: usize = 1;
/// Detects and terminates the coding persona's silent non-progress spirals.
/// Progress is based on observed effects and deduplicated evidence, never the
/// spelling of a tool call. The terminal bound is provider-independent: a
/// deterministic failed/rejected loop stops after exactly this many stalled
/// turns; a successful poll/read loop may first contribute one novel evidence
/// frame, then stops after the same number of unchanged turns.
pub(in crate::agent) const IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS: usize = 10;
pub(in crate::agent) const IMPLEMENTATION_STALL_RECOVERY_TURNS: usize = 14;
pub(in crate::agent) const IMPLEMENTATION_STALL_TERMINAL_TURNS: usize = 18;
/// Evidence fingerprints are retained across evidence-only resets so an A/B
/// polling loop cannot alternate forever. Durable progress or user steering
/// starts a fresh evidence epoch. Retain a bounded window of recent distinct
/// fingerprints rather than a lifetime quota: filling the cache must not turn
/// genuinely new diagnostics or experiments into stalled turns.
const IMPLEMENTATION_STALL_EVIDENCE_LIMIT: usize = 128;
const IMPLEMENTATION_STALL_EVIDENCE_HISTORY: usize = 4;
// Fixed-size, conservative history of normalized evidence sets. Unlike the
// exact recent cache this never evicts within an epoch, so long cycles and
// oversized batches cannot manufacture novelty through cache rollover.
const IMPLEMENTATION_STALL_TURN_HISTORY_WORDS: usize = 4096;

/// Result of [`Agent::call_model`]: either the provider responded, or
/// compaction was cancelled mid-preflight and the turn should end as
/// interrupted rather than treat that as an error.
enum ModelCallOutcome {
    Response(StreamedResponse, crate::provider::ResponseId),
    Interrupted,
}

#[derive(Debug)]
enum ModelCallFailure {
    Other(anyhow::Error),
    Provider(anyhow::Error),
}

impl From<anyhow::Error> for ModelCallFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

impl ModelCallFailure {
    fn from_retry_error(error: anyhow::Error) -> Self {
        if error.is::<ProviderFailure>()
            || matches!(
                error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
                Some(
                    crate::run_budget::RunBudgetExhaustion::ProviderRateLimit { .. }
                        | crate::run_budget::RunBudgetExhaustion::ProviderQuota
                )
            )
        {
            Self::Provider(error)
        } else {
            Self::Other(error)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionTitleRunPolicy {
    ExplicitHumanTask,
    ContinuationOrAutomatic,
}

impl SessionTitleRunPolicy {
    fn for_human_prompt(prompt: &str) -> Self {
        if crate::task_intent::TaskPromptKind::classify(prompt).is_continuation() {
            Self::ContinuationOrAutomatic
        } else {
            Self::ExplicitHumanTask
        }
    }

    const fn allows_initial_attempt(self) -> bool {
        matches!(self, Self::ExplicitHumanTask)
    }
}

#[derive(Debug, Default, Clone)]
struct ToolExecutionOutcome {
    interrupted_mid_tools: bool,
    detached_subagent_ids: Vec<String>,
    wait_reason: Option<WaitReason>,
    tool_observations: Vec<ToolCallObservation>,
    reset_loop_guards: bool,
}

#[derive(Debug, Clone)]
struct ToolCallObservation {
    signature: String,
    tool_name: String,
    /// `plan_findings` with `operation: resolve`: closing a finding is
    /// progress even though it returns only a text acknowledgement.
    resolves_plan_finding: bool,
    mutates_plan: bool,
    status: crate::output::ToolExecutionStatus,
    makes_progress: bool,
    progress_reason: Option<String>,
    semantic_evidence: Option<SemanticEvidence>,
    leaves_pending_work: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemanticEvidence {
    fingerprint: blake3::Hash,
    description: String,
}

struct QueuedMessageState<'state, 'receiver> {
    receiver: &'state mut Option<&'receiver mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
    pending: &'state mut VecDeque<QueuedUserMessage>,
    cancelled_ids: &'state mut HashSet<u64>,
}

struct ToolResultBatchContext<'state, 'group> {
    trusted_contexts: &'state mut Vec<String>,
    /// Image attachments produced by this batch's tool results, held back until
    /// the turn's last tool message has been pushed — see
    /// [`Agent::apply_tool_result`].
    image_messages: &'state mut Vec<ChatCompletionRequestMessage>,
    successful_rust_edits: &'state mut Vec<PathBuf>,
    launch_group_id: Option<&'group str>,
}

impl QueuedMessageState<'_, '_> {
    fn next(&mut self) -> Vec<QueuedUserMessage> {
        next_queued_messages(self.receiver, self.pending, self.cancelled_ids)
    }

    async fn wait_for_message(&mut self) -> Vec<QueuedUserMessage> {
        loop {
            let Some(receiver) = self.receiver.as_deref_mut() else {
                return std::future::pending().await;
            };
            match receiver.recv().await {
                Some(QueuedUserMessageCommand::Send(message)) => self.pending.push_back(message),
                Some(QueuedUserMessageCommand::Cancel(id)) => {
                    self.cancelled_ids.insert(id);
                }
                None => *self.receiver = None,
            }
            let ready = self.next();
            if !ready.is_empty() {
                return ready;
            }
        }
    }
}

struct SubagentCancelWatcher {
    handle: Option<tokio::task::JoinHandle<()>>,
    runner: Option<SubagentRunner>,
    cancellation_token: CancellationToken,
}

impl SubagentCancelWatcher {
    fn spawn(
        runner: Option<SubagentRunner>,
        cancellation_token: CancellationToken,
    ) -> SubagentCancelWatcher {
        // The spawned task exists for promptness: it stops subagents the
        // moment cancellation lands, while the parent run may still be winding
        // down a stream or tool call. Correctness is guaranteed by Drop below.
        let handle = runner.clone().map(|runner| {
            let cancellation_token = cancellation_token.clone();
            tokio::spawn(async move {
                cancellation_token.cancelled().await;
                runner.cancel_all_running();
            })
        });
        Self {
            handle,
            runner,
            cancellation_token,
        }
    }
}

impl Drop for SubagentCancelWatcher {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        // The run can observe cancellation and exit before the watcher task is
        // ever scheduled — aborting it above would then silently skip the sweep
        // and leave detached subagents (whose tokens are not children of the
        // parent's) running forever. Sweep synchronously on the way out; this
        // also covers hard parent aborts, where this Drop is the only code
        // that still runs. Idempotent with the watcher and with the explicit
        // turn-boundary sweeps.
        if self.cancellation_token.is_cancelled()
            && let Some(runner) = &self.runner
        {
            runner.cancel_all_running();
        }
    }
}

/// The assistant message recording the model's tool-call requests: response
/// content (if any) plus one `Function` tool call per request, arguments
/// compacted for context. Free of `self` — a pure projection of `response`.
fn build_assistant_message(response: &StreamedResponse) -> Result<ChatCompletionRequestMessage> {
    let mut assistant_tool_calls = Vec::new();
    for tool_call in &response.tool_calls {
        let compact_arguments =
            compact_tool_arguments_for_context(&tool_call.name, &tool_call.arguments);
        assistant_tool_calls.push(ChatCompletionMessageToolCalls::Function(
            ChatCompletionMessageToolCall {
                id: tool_call.id.clone(),
                function: FunctionCall {
                    name: tool_call.name.clone(),
                    arguments: normalize_tool_call_arguments_json(&compact_arguments),
                },
            },
        ));
    }
    let mut assistant_builder = ChatCompletionRequestAssistantMessageArgs::default();
    if !response.content.is_empty() {
        assistant_builder.content(response.content.as_str());
    }
    assistant_builder.tool_calls(assistant_tool_calls);
    Ok(ChatCompletionRequestMessage::Assistant(
        assistant_builder.build()?,
    ))
}

impl Agent {
    /// Shared preamble of [`Self::run`] and [`Self::run_with_queue`]: arm the
    /// turn with the fresh user input before either hands off to the run loop.
    async fn begin_run(
        &mut self,
        input: &UserInput,
        sink: &SharedSink,
    ) -> Result<SessionTitleRunPolicy> {
        #[cfg(unix)]
        self.checkpoint_before_prompt(input, sink).await;
        // A human-submitted turn resets the peer hop chain (anti-loop): only
        // auto-wake turns carry hops forward.
        if let Some(bus) = &self.peer_bus {
            bus.begin_turn(crate::peer::TurnOrigin::Human);
        }
        self.begin_verification_observation_window();
        self.goal
            .begin_human_turn(Self::prompt_authorizes_background_work(&input.text))
            .await;
        self.refresh_execution_policy_snapshot();
        self.set_planning_advisory(None);
        let explicit_goal = self
            .goal
            .snapshot()
            .await
            .filter(|goal| goal.state == crate::goal::GoalState::Active);
        self.begin_requested_shell_checks(
            &input.text,
            explicit_goal.as_ref().map(|goal| goal.id.as_str()),
        );
        let continuation_goal = if let Some(contract) = input.completion_contract {
            self.begin_completion_task(contract);
            None
        } else {
            self.begin_inferred_completion_task(
                explicit_goal
                    .as_ref()
                    .map_or(&input.text, |goal| goal.objective.as_str()),
            )
        };
        if let Some(goal) = continuation_goal {
            self.push_harness_note(&format!(
                "Continuation handoff: the latest human message resumes the established task; it \
                 does not create a new goal. Continue from the current workspace, todo, and \
                 verification state for this prior explicit human request: {goal}. Do not rename \
                 the session unless a later human message introduces a distinct topic."
            ));
        }
        // Volatile project state (git status) refreshes at the top of every
        // run-loop iteration, which covers the first model call too — no
        // begin_run refresh needed. Self-review and memory recall key off the
        // model-facing text (chip placeholders already expanded).
        self.arm_self_review_for_coding_task_with_goal_context(
            &input.text,
            explicit_goal.as_ref().map(|goal| goal.objective.as_str()),
        )
        .await;
        self.push_live_user_message(input).await?;
        self.remind_explicit_no_commands(&input.text);
        self.observe_user_turn_for_episodes(&input.text);
        self.last_retryable_turn = true;
        // Memory recall runs only after the live user message is
        // accepted. If mention expansion fails, no background note or dedup
        // state is left behind for a turn the model never sees.
        self.inject_recalled_memory(&input.text).await;
        self.emit_context_updated(sink);
        Ok(SessionTitleRunPolicy::for_human_prompt(&input.text))
    }

    pub async fn run(
        &mut self,
        user_input: &str,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> Result<AgentRunResult> {
        self.run_input(UserInput::from_text(user_input), cancellation_token, sink)
            .await
    }

    pub(crate) async fn run_input(
        &mut self,
        input: UserInput,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> Result<AgentRunResult> {
        self.run_current_context_inner(cancellation_token.into(), sink, None, Some(&input))
            .await
    }

    #[cfg(test)]
    pub async fn run_with_queue(
        &mut self,
        input: UserInput,
        cancellation_token: CancellationToken,
        sink: SharedSink,
        queued_messages: mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    ) -> Result<AgentRunResult> {
        self.run_with_queue_control(input, cancellation_token.into(), sink, queued_messages)
            .await
    }

    pub(crate) async fn run_with_queue_control(
        &mut self,
        input: UserInput,
        cancellation: RunCancellation,
        sink: SharedSink,
        mut queued_messages: mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    ) -> Result<AgentRunResult> {
        self.run_current_context_inner(cancellation, sink, Some(&mut queued_messages), Some(&input))
            .await
    }

    pub(crate) async fn run_with_borrowed_queue(
        &mut self,
        input: UserInput,
        cancellation: CancellationToken,
        sink: SharedSink,
        queued_messages: &mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    ) -> Result<AgentRunResult> {
        self.run_current_context_inner(
            cancellation.into(),
            sink,
            Some(queued_messages),
            Some(&input),
        )
        .await
    }

    pub(crate) async fn continue_with_borrowed_queue(
        &mut self,
        cancellation: CancellationToken,
        sink: SharedSink,
        queued_messages: &mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    ) -> Result<AgentRunResult> {
        self.run_current_context_inner(cancellation.into(), sink, Some(queued_messages), None)
            .await
    }

    pub async fn run_current_context(
        &mut self,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> Result<AgentRunResult> {
        self.run_current_context_inner(cancellation_token.into(), sink, None, None)
            .await
    }

    pub(crate) async fn run_current_context_with_queue_control(
        &mut self,
        cancellation: RunCancellation,
        sink: SharedSink,
        mut queued_messages: mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    ) -> Result<AgentRunResult> {
        self.run_current_context_inner(cancellation, sink, Some(&mut queued_messages), None)
            .await
    }

    async fn run_current_context_inner(
        &mut self,
        cancellation: RunCancellation,
        sink: SharedSink,
        queued_messages: Option<&mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
        input: Option<&UserInput>,
    ) -> Result<AgentRunResult> {
        let foreground = cancellation.foreground_token();
        if let Some(input) = input
            && input.text.trim_start().starts_with("/mcp:")
        {
            let hub = self
                .mcp_hub
                .clone()
                .context("MCP is unavailable in this session")?;
            let draft = tokio::select! {
                _ = foreground.cancelled() => return Ok(AgentRunResult::Interrupted(String::new())),
                result = hub.prompt_draft(&input.text) => result?,
            };
            sink.assistant_delta(&format!(
                "Review this MCP prompt before submitting it as your next message:\n\n{draft}"
            ));
            sink.assistant_done();
            return Ok(AgentRunResult::Completed(draft));
        }
        self.input_cancellation = Some(foreground.clone());
        if input.is_some_and(|input| !crate::mention::qualified_mentions(&input.text).is_empty()) {
            sink.thinking("Loading MCP resources…");
        }
        let result = crate::tool::read_docs::during_turn(async {
            let session_title_policy = match input {
                Some(input) => tokio::select! {
                    _ = foreground.cancelled() => return Ok(AgentRunResult::Interrupted(String::new())),
                    result = self.begin_run(input, &sink) => result?,
                },
                None => SessionTitleRunPolicy::ContinuationOrAutomatic,
            };
            self.run_with_turn_context(cancellation, sink, queued_messages, session_title_policy)
                .await
        })
        .await;
        self.input_cancellation = None;
        let result = if foreground.is_cancelled() && result.is_err() {
            Ok(AgentRunResult::Interrupted(String::new()))
        } else {
            result
        };
        self.finish_verification_run(&result).await;
        result
    }

    async fn run_with_turn_context(
        &mut self,
        cancellation: RunCancellation,
        sink: SharedSink,
        queued_messages: Option<&mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
        session_title_policy: SessionTitleRunPolicy,
    ) -> Result<AgentRunResult> {
        let goal = self.goal.active_run_lease().await;
        self.goal_run_id = goal.as_ref().map(|goal| goal.record.id.clone());
        self.goal_run_lease = goal.clone();
        #[cfg(unix)]
        let journal = self.rewind_journal();
        let run = coordinator::run(
            self,
            cancellation,
            sink.clone(),
            queued_messages,
            session_title_policy,
        );
        #[cfg(unix)]
        let result = match journal {
            Some(journal) => journal.scope(run).await,
            None => run.await,
        };
        #[cfg(not(unix))]
        let result = run.await;
        #[cfg(unix)]
        if let Err(error) = self.persist_turn_checkpoint().await {
            sink.status(&format!("Code checkpoint could not be saved: {error:#}"));
        }
        self.goal_run_id = None;
        self.goal_run_lease = None;
        self.active_run_tool_schema = None;
        if self.execution_lane.kind == ExecutionLaneKind::Parent
            && let Some(interaction) = &self.interaction
        {
            interaction.set_goal_question_timeout(None);
            interaction.cancel_questions().await;
        }
        if let Some(goal) = goal
            && !self.defer_goal_finalization
        {
            self.finish_goal_run(&goal, &result).await?;
        }
        // Every run variant funnels through here, so this is the one terminal
        // outcome line the support lifecycle log needs.
        let outcome = match &result {
            Ok(AgentRunResult::Completed(_)) => "completed",
            Ok(AgentRunResult::Incomplete { .. }) => "incomplete",
            Ok(AgentRunResult::Interrupted(_)) => "interrupted",
            Ok(AgentRunResult::Waiting(_)) => "waiting",
            Err(_) => "error",
        };
        tracing::info!(
            target: "bonsai::run",
            lane = %self.execution_lane.label(),
            outcome,
            turns = self.usage.usage_turns.len(),
            "run finished"
        );
        result
    }

    pub(crate) fn has_active_subagent_runs(&self) -> bool {
        self.subagent_runner
            .as_ref()
            .is_some_and(|runner| runner.has_active_runs())
    }

    pub(crate) fn cancel_running_subagents(&self) {
        if let Some(runner) = &self.subagent_runner {
            runner.cancel_all_running();
        }
    }

    /// Drain and push any messages queued by the composer while this run was
    /// in flight, then surface one context update for the batch. A no-op when
    /// nothing was queued (the common case).
    async fn drain_queued_messages(
        &mut self,
        queued_messages: &mut Option<&mut mpsc::UnboundedReceiver<QueuedUserMessageCommand>>,
        pending_queued_messages: &mut VecDeque<QueuedUserMessage>,
        cancelled_queued_message_ids: &mut HashSet<u64>,
        sink: &SharedSink,
    ) -> Result<bool> {
        let queued = next_queued_messages(
            queued_messages,
            pending_queued_messages,
            cancelled_queued_message_ids,
        );
        if queued.is_empty() {
            return Ok(false);
        }
        self.apply_queued_messages(queued, sink).await?;
        Ok(true)
    }

    async fn apply_queued_messages(
        &mut self,
        queued: Vec<QueuedUserMessage>,
        sink: &SharedSink,
    ) -> Result<()> {
        for message in queued {
            self.add_requested_shell_checks(&message.input.text);
            self.self_review.append_request(&message.input.text);
            self.merge_completion_steering(&message.input.text);
            self.push_live_user_message(&message.input).await?;
            self.remind_explicit_no_commands(&message.input.text);
            if crate::task_intent::requests_current_task_status(&message.input.text) {
                self.push_harness_note("The latest queued human message requests a status update. For the next response to that message only, before issuing more tool calls, briefly report the current observed state and next step; then continue any work the user asked to continue. Do not invent progress. Once answered, do not repeat this reminder; follow later human corrections.");
            }
            // Mid-run steering only moves the episode boundary anchor (and
            // opens a span when none is active); it never closes an episode.
            self.observe_user_turn_for_episodes(&message.input.text);
            sink.queued_user_message_sent(message.id, &message.transcript_text);
        }
        self.emit_context_updated(sink);
        Ok(())
    }

    fn remind_explicit_no_commands(&mut self, prompt: &str) {
        if crate::task_intent::requests_no_commands(prompt) {
            self.push_harness_note("The human explicitly requested no commands for this task. Do not start shell commands, Git, diagnostics, language servers, or other processes. For project_info use include_git=false; use direct read, glob, grep, or symbol_search when useful. This reminder reflects that human request, grants no authority, and is superseded by later human corrections.");
        }
    }

    /// Prepare and send one model request: preflight context estimation
    /// (which may trigger compaction), the retried provider call, and the
    /// perf/usage bookkeeping that follows a response. Returns
    /// [`ModelCallOutcome::Interrupted`] when compaction was cancelled
    /// mid-preflight — the run loop ends the turn on that signal rather than
    /// treating it as an error.
    async fn call_model(
        &mut self,
        tool_registry: &Arc<ToolRegistry>,
        tool_schema: &mut ToolSchemaPayload,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
    ) -> Result<ModelCallOutcome> {
        let mut failovers = 0;
        loop {
            if cancellation_token.is_cancelled() {
                if failovers > 0 {
                    self.clear_drop_next_turn_controls();
                }
                return Ok(ModelCallOutcome::Interrupted);
            }
            match self
                .call_model_on_current_provider(tool_schema, sink, cancellation_token.clone())
                .await
            {
                Ok(ModelCallOutcome::Interrupted) if failovers > 0 => {
                    self.clear_drop_next_turn_controls();
                    return Ok(ModelCallOutcome::Interrupted);
                }
                Ok(outcome) => return Ok(outcome),
                Err(ModelCallFailure::Provider(error)) => {
                    if cancellation_token.is_cancelled() {
                        self.clear_drop_next_turn_controls();
                        return Ok(ModelCallOutcome::Interrupted);
                    }
                    if let Some(exhaustion) = self.session_budget_exhaustion() {
                        self.clear_drop_next_turn_controls();
                        return Err(anyhow::Error::new(exhaustion));
                    }
                    let Some(model) = self.activate_provider_fallback() else {
                        self.clear_drop_next_turn_controls();
                        return Err(error);
                    };
                    sink.status(&format!("[provider failover] switching to {model}"));
                    failovers += 1;
                    // Retain the coordinator's tool restrictions, including a
                    // conclusion-only registry, but count their schemas with
                    // the newly active estimator. The next pass rebuilds the
                    // messages and runs GC/compaction/admission from scratch.
                    *tool_schema = self.tool_schema_for_registry(tool_registry);
                }
                Err(ModelCallFailure::Other(error)) => {
                    if failovers > 0 {
                        self.clear_drop_next_turn_controls();
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn call_model_on_current_provider(
        &mut self,
        tool_schema: &ToolSchemaPayload,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
    ) -> std::result::Result<ModelCallOutcome, ModelCallFailure> {
        if let Some(exhaustion) = self.session_budget_exhaustion() {
            return Err(anyhow::Error::new(exhaustion).into());
        }
        let mut preflight_capture = PreflightPerfCapture::default();
        let preflight_started_at = std::time::Instant::now();
        let mut request_messages = match self
            .prepare_context_for_model(
                tool_schema,
                sink,
                cancellation_token.clone(),
                &mut preflight_capture,
            )
            .await
        {
            Ok(request_messages) => request_messages,
            Err(err) if is_compaction_cancelled(&err) => {
                return Ok(ModelCallOutcome::Interrupted);
            }
            Err(err) => return Err(err.into()),
        };
        let mut preflight = preflight_capture.finish(preflight_started_at.elapsed());
        let request_options = request_messages.options;
        sink.thinking("Calling model");
        self.log_request(&request_messages, tool_schema.tools());
        let provider_started_at = std::time::Instant::now();
        let mut retry_count_duration = std::time::Duration::ZERO;
        // Everything from here to the end of the response handling is model
        // work: retries inside the helper and the low-effort second stream
        // below both belong to this one interval.
        let model_span = self.timing.begin(
            crate::timing::TimingCategory::ModelRequest,
            crate::timing::TimingLane::Parent,
            self.active_model_identity
                .as_ref()
                .map(|identity| identity.model.as_str()),
            None,
        );
        let (provider_sink, first_output) = PerfSink::shared(sink.clone());
        let mut response_id = crate::provider::ResponseId::new();
        request_messages.context.response_id = Some(response_id.clone());
        let first_call = match self
            .chat_stream_with_retry_context(
                &request_messages,
                tool_schema.tools(),
                request_options,
                &request_messages.context,
                cancellation_token.clone(),
                provider_sink,
            )
            .await
        {
            Ok(response) => response,
            Err(failure) => {
                let (err, attempts) = failure.into_parts();
                let provider = ProviderPerf {
                    first_output_duration: first_output.duration_since(provider_started_at),
                    total_duration: provider_started_at.elapsed(),
                    attempts: attempts.clone(),
                    generation_budget: self.generation_budget(),
                };
                self.caches.last_perf_report = Some(self.build_perf_report(
                    preflight,
                    provider,
                    tool_schema,
                    &request_messages,
                ));
                let effective_reasoning = request_options
                    .reasoning
                    .unwrap_or_else(|| self.provider.reasoning());
                if !attempts.is_empty() {
                    self.record_usage_details(None, false, None, 0, attempts, effective_reasoning);
                }
                self.timing.end(model_span);
                let failure = ModelCallFailure::from_retry_error(err);
                if matches!(failure, ModelCallFailure::Other(_)) {
                    self.clear_drop_next_turn_controls();
                }
                return Err(failure);
            }
        };
        let mut response_attempts = first_call.attempts;
        // Performance covers the complete logical request, while usage rows
        // account for each provider invocation exactly once.
        let mut attempts = response_attempts.clone();
        let mut response = first_call.response;
        let mut budget_exhaustion = first_call.budget_exhaustion;
        let mut response_invocation_timing = None;
        let mut effective_reasoning = request_options
            .reasoning
            .unwrap_or_else(|| self.provider.reasoning());
        if response.tool_calls.is_empty()
            && response.content.trim().is_empty()
            && !matches!(
                budget_exhaustion,
                Some(crate::run_budget::RunBudgetExhaustion::SessionOutput { .. })
            )
            && matches!(
                response.finish_reason(),
                Some(
                    crate::provider::FinishReason::Length
                        | crate::provider::FinishReason::GenerationBudget
                )
            )
            && let Some(lower_effort) = effective_reasoning.lower_for_retry()
            && self
                .provider
                .reasoning_for_request(
                    &request_messages,
                    crate::provider::ProviderRequestOptions::with_reasoning(lower_effort),
                    &request_messages.context,
                )
                .is_ok_and(|effective| effective == lower_effort)
        {
            let first_perf = self.build_perf_report(
                preflight.clone(),
                ProviderPerf {
                    first_output_duration: first_output.duration_since(provider_started_at),
                    total_duration: provider_started_at.elapsed(),
                    attempts: attempts.clone(),
                    generation_budget: self.generation_budget(),
                },
                tool_schema,
                &request_messages,
            );
            self.caches.last_perf_report = Some(first_perf);
            self.record_streamed_usage(&response, response_attempts.clone(), effective_reasoning);
            let retry_admission = if let Some(exhaustion) = self.session_budget_exhaustion() {
                Err(anyhow::Error::new(exhaustion))
            } else {
                let count_started_at = std::time::Instant::now();
                let estimate = self
                    .estimate_prompt_for_request_options(
                        &mut request_messages,
                        tool_schema.tools(),
                        tool_schema.model_tool_schema_tokens(),
                        crate::provider::ProviderRequestOptions::with_reasoning(lower_effort),
                        &cancellation_token,
                    )
                    .await;
                retry_count_duration = count_started_at.elapsed();
                preflight.total_duration = preflight
                    .total_duration
                    .saturating_add(retry_count_duration);
                preflight.token_count_duration = preflight
                    .token_count_duration
                    .saturating_add(retry_count_duration);
                preflight.token_count_calls = preflight.token_count_calls.saturating_add(1);
                estimate.and_then(|estimate| {
                    self.validate_prompt_estimate(&estimate)?;
                    Ok(estimate)
                })
            };
            let retry_estimate = match retry_admission {
                Ok(estimate) => estimate,
                Err(error) => {
                    // The first invocation has already been accounted for.
                    // Counting/preparation never creates another usage row or
                    // replaces the original request's wire diagnostics.
                    if let Some(report) = self.caches.last_perf_report.as_mut() {
                        report.preflight = preflight;
                        report.provider.total_duration = provider_started_at
                            .elapsed()
                            .saturating_sub(retry_count_duration);
                    }
                    self.timing.end(model_span);
                    if is_compaction_cancelled(&error) {
                        self.clear_drop_next_turn_controls();
                        return Ok(ModelCallOutcome::Interrupted);
                    }
                    let failure = ModelCallFailure::from_retry_error(error);
                    if matches!(failure, ModelCallFailure::Other(_)) {
                        self.clear_drop_next_turn_controls();
                    }
                    return Err(failure);
                }
            };
            self.caches.last_prompt_estimate = Some(retry_estimate.clone());
            self.caches.last_sent_prompt_estimate = Some(retry_estimate);
            self.caches.last_prompt_estimate_fingerprint = request_messages.estimate_fingerprint;
            sink.status(&format!(
                "Generation reached its output budget; retrying this turn once at {lower_effort} effort."
            ));
            response_id = crate::provider::ResponseId::new();
            request_messages.context.response_id = Some(response_id.clone());
            let retry_started_at = std::time::Instant::now();
            let (retry_sink, retry_first_output) = PerfSink::shared(sink.clone());
            let retry_result = self
                .chat_stream_with_retry_context(
                    &request_messages,
                    tool_schema.tools(),
                    request_messages.options,
                    &request_messages.context,
                    cancellation_token.clone(),
                    retry_sink,
                )
                .await;
            let retry_timing = super::perf::InvocationTiming {
                total_duration: retry_started_at.elapsed(),
                first_output_duration: retry_first_output.duration_since(retry_started_at),
            };
            let retry = match retry_result {
                Ok(retry) => retry,
                Err(failure) => {
                    let (err, retry_attempts) = failure.into_parts();
                    attempts.extend(retry_attempts.iter().cloned());
                    let provider = ProviderPerf {
                        first_output_duration: first_output.duration_since(provider_started_at),
                        total_duration: provider_started_at
                            .elapsed()
                            .saturating_sub(retry_count_duration),
                        attempts,
                        generation_budget: self.generation_budget(),
                    };
                    self.caches.last_perf_report = Some(self.build_perf_report(
                        preflight,
                        provider,
                        tool_schema,
                        &request_messages,
                    ));
                    if !retry_attempts.is_empty() {
                        self.record_usage_details(
                            None,
                            false,
                            None,
                            0,
                            retry_attempts,
                            lower_effort,
                        );
                        self.apply_last_usage_invocation_timing(retry_timing);
                    }
                    self.timing.end(model_span);
                    let failure = ModelCallFailure::from_retry_error(err);
                    if matches!(failure, ModelCallFailure::Other(_)) {
                        self.clear_drop_next_turn_controls();
                    }
                    return Err(failure);
                }
            };
            response_attempts = retry.attempts;
            if !response_attempts.is_empty() {
                response_invocation_timing = Some(retry_timing);
            }
            attempts.extend(response_attempts.iter().cloned());
            response = retry.response;
            budget_exhaustion = retry.budget_exhaustion;
            effective_reasoning = lower_effort;
        }
        let terminal_budget_exhaustion = matches!(
            response.finish_reason(),
            Some(crate::provider::FinishReason::GenerationBudget)
        )
        .then_some(
            budget_exhaustion.unwrap_or(crate::run_budget::RunBudgetExhaustion::ProviderGeneration),
        );
        let provider = ProviderPerf {
            first_output_duration: first_output.duration_since(provider_started_at),
            total_duration: provider_started_at
                .elapsed()
                .saturating_sub(retry_count_duration),
            attempts,
            generation_budget: self.generation_budget(),
        };
        self.caches.last_perf_report =
            Some(self.build_perf_report(preflight, provider, tool_schema, &request_messages));
        self.clear_drop_next_turn_controls();
        self.timing.end(model_span);

        self.record_streamed_usage(&response, response_attempts, effective_reasoning);
        if let Some(timing) = response_invocation_timing {
            self.apply_last_usage_invocation_timing(timing);
        }
        if let Some(warning) = self.new_cache_warning() {
            sink.status(&warning);
        }
        self.emit_context_updated(sink);

        if let Some(exhaustion) = terminal_budget_exhaustion {
            return Err(anyhow::Error::new(exhaustion).into());
        }

        Ok(ModelCallOutcome::Response(response, response_id))
    }

    /// Batch `tool_calls`, execute each batch (selecting against
    /// `cancellation_token` so Esc/Ctrl+C lands mid-batch rather than only
    /// between batches), and apply every result to the conversation.
    ///
    /// A long-running foreground tool (e.g. bash) must not pin the agent past
    /// a cancel: dropping the in-flight futures aborts them (bash's
    /// `kill_on_drop` terminates the shell). The assistant message already
    /// references every tool-call id, so dropped and not-yet-started calls are
    /// answered with a synthetic interrupted result to keep the next request
    /// well-formed.
    /// Answer a set of not-yet-run tool calls with synthetic "skipped" results:
    /// announce each, then report + apply the skip so the transcript and model
    /// history stay consistent. Shared by the peer-wait and queued-message exit
    /// paths so the two can't drift.
    async fn drain_skipped_calls(
        &mut self,
        skipped_calls: Vec<ToolCall>,
        reason: &str,
        sink: &SharedSink,
        trusted_contexts: &mut Vec<String>,
        image_messages: &mut Vec<ChatCompletionRequestMessage>,
    ) -> Result<()> {
        for call in &skipped_calls {
            sink.tool_started(&call.id, &call.name, &call.arguments);
        }
        let mut skipped_rust_edits = Vec::new();
        for (tool_call, result, status) in skipped_tool_results(skipped_calls, reason) {
            report_tool_completion(sink, &tool_call, &result, status);
            self.apply_tool_result(
                tool_call,
                result,
                status,
                sink,
                ToolResultBatchContext {
                    trusted_contexts,
                    image_messages,
                    successful_rust_edits: &mut skipped_rust_edits,
                    launch_group_id: None,
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn execute_tool_calls(
        &mut self,
        tool_calls: &[ToolCall],
        tool_registry: &Arc<ToolRegistry>,
        mut tool_rejections: ToolRejections,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
        mut queued_messages: QueuedMessageState<'_, '_>,
    ) -> Result<ToolExecutionOutcome> {
        if let Some(warning) = self.scoped_steering.take_broad_root_warning() {
            sink.status(warning);
        }
        // The batcher and executor must see the same capabilities even when
        // a custom-agent definition changes while a turn is in flight.
        let frozen_registry =
            tool_registry.snapshot_for_batch(tool_calls.iter().map(|call| call.name.as_str()));
        let tool_registry = &frozen_registry;
        let mut interrupted_mid_tools = false;
        let mut outcome = ToolExecutionOutcome::default();
        let (planned_batches, inspection_turn_index) =
            self.plan_tool_batches(tool_calls, tool_registry);
        let mut batches = planned_batches.into_iter().peekable();
        let mut trusted_contexts = Vec::new();
        let mut image_messages: Vec<ChatCompletionRequestMessage> = Vec::new();
        let mut scoped_contexts = Vec::new();
        let mut changed_scoped_steering = HashSet::new();
        let launch_group_id = tool_calls
            .iter()
            .any(|tool_call| {
                tool_registry.get(&tool_call.name).is_some_and(|tool| {
                    tool.effect_policy() == crate::tool::ToolEffectPolicy::Delegated
                })
            })
            .then(|| {
                let id = format!("group-{}", self.next_subagent_launch_group_id);
                self.next_subagent_launch_group_id =
                    self.next_subagent_launch_group_id.saturating_add(1);
                id
            });
        while let Some(batch) = batches.next() {
            if let Some(lease) = self.goal_run_lease.as_ref()
                && self.goal.snapshot_for_run(lease).await.is_none()
            {
                self.skip_batch_and_rest(
                    batch,
                    &mut batches,
                    "Tool skipped because this goal run is no longer active.",
                    sink,
                    &mut trusted_contexts,
                    &mut image_messages,
                )
                .await?;
                interrupted_mid_tools = true;
                break;
            }
            self.refresh_scoped_steering_for_batch(
                &batch,
                tool_registry,
                &mut tool_rejections,
                &mut changed_scoped_steering,
                &mut scoped_contexts,
            )
            .await;
            if self.self_review.baseline_pending()
                && batch.iter().any(|call| {
                    tool_rejections.message_for(call).is_none()
                        && may_mutate_workspace_for_self_review(call, tool_registry)
                })
            {
                // Steering that arrived while the previous batch finished must
                // take priority over even the pre-mutation baseline capture.
                let queued = queued_messages.next();
                if !queued.is_empty() {
                    self.skip_batch_and_rest(
                        batch,
                        &mut batches,
                        "Tool skipped because a new queued user message took priority.",
                        sink,
                        &mut trusted_contexts,
                        &mut image_messages,
                    )
                    .await?;
                    self.apply_queued_messages(queued, sink).await?;
                    outcome.reset_loop_guards = true;
                    break;
                }
                let (baseline, steering) = tokio::select! {
                    biased;
                    _ = cancellation_token.cancelled() => (None, None),
                    steering = queued_messages.wait_for_message() => (None, Some(steering)),
                    baseline = capture_review_baseline(&self.project_root) => (Some(baseline), None),
                };
                if let Some(steering) = steering {
                    self.skip_batch_and_rest(
                        batch,
                        &mut batches,
                        "Tool skipped because a new queued user message took priority.",
                        sink,
                        &mut trusted_contexts,
                        &mut image_messages,
                    )
                    .await?;
                    self.apply_queued_messages(steering, sink).await?;
                    outcome.reset_loop_guards = true;
                    break;
                }
                if let Some(baseline) = baseline {
                    self.self_review.set_deferred_baseline(baseline);
                }
                if cancellation_token.is_cancelled() {
                    self.skip_batch_and_rest(
                        batch,
                        &mut batches,
                        "Tool skipped because the run was interrupted.",
                        sink,
                        &mut trusted_contexts,
                        &mut image_messages,
                    )
                    .await?;
                    interrupted_mid_tools = true;
                    break;
                }
            }
            // Reject before any verification or workspace capture: those
            // captures can run Git and repository-configured filters even when
            // the tool itself never executes.
            let eligible_calls = batch
                .iter()
                .filter(|call| tool_rejections.message_for(call).is_none())
                .cloned()
                .collect::<Vec<_>>();
            let (verification_rejections, steering) = tokio::select! {
                biased;
                _ = cancellation_token.cancelled() => (None, None),
                steering = queued_messages.wait_for_message() => (None, Some(steering)),
                rejections = self.capture_pending_verification_bindings(&eligible_calls) => (Some(rejections), None),
            };
            if verification_rejections.is_none() {
                self.release_verification_bindings(&eligible_calls);
                let skipped_calls = batch
                    .into_iter()
                    .chain(batches.by_ref().flatten())
                    .collect();
                let message = if steering.is_some() {
                    "Tool skipped because a new queued user message took priority."
                } else {
                    "Tool skipped because the run was interrupted."
                };
                self.drain_skipped_calls(
                    skipped_calls,
                    message,
                    sink,
                    &mut trusted_contexts,
                    &mut image_messages,
                )
                .await?;
                if let Some(steering) = steering {
                    self.apply_queued_messages(steering, sink).await?;
                    outcome.reset_loop_guards = true;
                } else {
                    interrupted_mid_tools = true;
                }
                break;
            }
            tool_rejections
                .repeated_failure
                .extend(verification_rejections.unwrap_or_default());
            let eligible_calls = eligible_calls
                .into_iter()
                .filter(|call| tool_rejections.message_for(call).is_none())
                .collect::<Vec<_>>();
            tool_rejections.bound_verification_calls.clear();
            tool_rejections.bound_verification_calls.extend(
                batch
                    .iter()
                    .filter(|call| {
                        self.verification
                            .pending_verification_bindings
                            .contains_key(&call.id)
                    })
                    .map(|call| call.id.clone()),
            );
            let todo_baseline = if batch.iter().any(|tool_call| tool_call.name == "todowrite") {
                match &self.todo_store {
                    Some(store) => Some(store.lock().await.todos().to_vec()),
                    None => None,
                }
            } else {
                None
            };
            let foreground_bash = eligible_calls.iter().any(foreground_bash_call);
            // Git-based snapshots can execute repository-configured clean
            // filters. Never run them before workspace trust, even when a
            // tool call will later be denied or a child is read-only.
            let allow_git_snapshot =
                self.workspace_trust == crate::workspace_trust::WorkspaceTrust::Trusted;
            let capture_baselines = async {
                let diagnostic = if foreground_bash && self.lsp_hub.is_some() {
                    Some(crate::lsp::DiagnosticSnapshot::default())
                } else {
                    self.lsp_diagnostic_baseline_for_batch(&eligible_calls)
                        .await
                };
                let bash = if foreground_bash && allow_git_snapshot {
                    capture_worktree_snapshot(&self.project_root).await
                } else {
                    None
                };
                let delegated = if allow_git_snapshot
                    && eligible_calls
                        .iter()
                        .any(|call| tools::is_delegation_call(tool_registry, call))
                {
                    capture_worktree_snapshot(&self.project_root).await
                } else {
                    None
                };
                (diagnostic, bash, delegated)
            };
            let (baselines, steering) = tokio::select! {
                biased;
                _ = cancellation_token.cancelled() => (None, None),
                steering = queued_messages.wait_for_message() => (None, Some(steering)),
                baselines = capture_baselines => (Some(baselines), None),
            };
            let Some((diagnostic_baseline, bash_baseline, delegated_baseline)) = baselines else {
                self.release_verification_bindings(&eligible_calls);
                let skipped_calls = batch
                    .into_iter()
                    .chain(batches.by_ref().flatten())
                    .collect();
                let message = if steering.is_some() {
                    "Tool skipped because a new queued user message took priority."
                } else {
                    "Tool skipped because the run was interrupted."
                };
                self.drain_skipped_calls(
                    skipped_calls,
                    message,
                    sink,
                    &mut trusted_contexts,
                    &mut image_messages,
                )
                .await?;
                if let Some(steering) = steering {
                    self.apply_queued_messages(steering, sink).await?;
                    outcome.reset_loop_guards = true;
                } else {
                    interrupted_mid_tools = true;
                }
                break;
            };
            // A batch made only of delegations is child work, not a tool
            // process: the parent is waiting on agents that are themselves
            // spending tokens, so the interval counts as active compute and is
            // attributed to the child lane.
            let delegated_only = !batch.is_empty()
                && batch
                    .iter()
                    .all(|call| tools::is_delegation_call(tool_registry, call));
            // Preflight above can await filesystem and tool work. Recheck the
            // queue immediately before launching this batch as well as after
            // each completed batch.
            let queued = queued_messages.next();
            if !queued.is_empty() {
                self.skip_batch_and_rest(
                    batch,
                    &mut batches,
                    "Tool skipped because a new queued user message took priority.",
                    sink,
                    &mut trusted_contexts,
                    &mut image_messages,
                )
                .await?;
                self.apply_queued_messages(queued, sink).await?;
                outcome.reset_loop_guards = true;
                break;
            }
            // The goal may have been paused or replaced during asynchronous
            // preflight, even if a resumed goal still has the same ID.
            if let Some(lease) = self.goal_run_lease.as_ref()
                && self.goal.snapshot_for_run(lease).await.is_none()
            {
                self.release_verification_bindings(&eligible_calls);
                self.skip_batch_and_rest(
                    batch,
                    &mut batches,
                    "Tool skipped because this goal run is no longer active.",
                    sink,
                    &mut trusted_contexts,
                    &mut image_messages,
                )
                .await?;
                interrupted_mid_tools = true;
                break;
            }
            let batch_owner = batch
                .iter()
                .map(|tool_call| tool_call.name.as_str())
                .collect::<Vec<_>>()
                .join("+");
            let batch_span = self.timing.begin(
                if delegated_only {
                    crate::timing::TimingCategory::ChildActive
                } else {
                    crate::timing::TimingCategory::ToolActive
                },
                if delegated_only {
                    crate::timing::TimingLane::Child
                } else {
                    crate::timing::TimingLane::Parent
                },
                Some(&batch_owner),
                None,
            );
            let batch_width = batch.len();
            let batch_started = std::time::Instant::now();
            let remaining_billed_tokens = self.budget.max_session_billed_tokens.and_then(|limit| {
                self.usage
                    .exact_session_billed_tokens()
                    .map(|used| limit.saturating_sub(used))
            });
            let mut results = if interrupted_mid_tools {
                interrupted_tool_results(batch)
            } else {
                self.run_tool_batch(
                    batch,
                    &ToolCallEnv {
                        background_wakes: self.background_wakes.clone(),
                        tool_registry: tool_registry.clone(),
                        tool_rejections: tool_rejections.clone(),
                        sink: sink.clone(),
                        cancellation_token: cancellation_token.clone(),
                        hooks: self.hooks.clone(),
                        tool_origin: self.tool_origin.clone(),
                        max_tool_duration: self.budget.max_tool_duration,
                        remaining_billed_tokens,
                        timing: self.timing.clone(),
                    },
                    &mut interrupted_mid_tools,
                )
                .await
            };

            if let Some(diagnostics) = inspection_turn_index
                .and_then(|index| self.usage.usage_turns.get_mut(index))
                .and_then(|turn| turn.inspection_batch.as_mut())
            {
                diagnostics.actual_widths.push(
                    results
                        .iter()
                        .filter(|(_, _, status)| {
                            matches!(
                                status,
                                crate::output::ToolExecutionStatus::Succeeded
                                    | crate::output::ToolExecutionStatus::Failed
                                    | crate::output::ToolExecutionStatus::Started
                            )
                        })
                        .count(),
                );
            }
            self.timing.end(batch_span);
            tracing::debug!(
                target: "bonsai::batching",
                width = batch_width,
                elapsed_ms = batch_started.elapsed().as_millis() as u64,
                interrupted = interrupted_mid_tools,
                "executed tool-call batch",
            );

            // A write-capable delegated agent reports an unscoped capability.
            // A shared-worktree snapshot can prove that a lone delegation was a
            // no-op, but a non-empty delta cannot prove path ownership because
            // peers/external processes may write during the same window. Keep
            // such results unscoped rather than claiming task-owned paths.
            if let Some(baseline) = delegated_baseline {
                let observed_paths =
                    capture_worktree_snapshot_including(&self.project_root, &baseline.paths())
                        .await
                        .map(|current| baseline.changed_paths(&current));
                refine_delegated_workspace_effects(&mut results, observed_paths.as_deref());
            }
            let todo_resolution = match (&todo_baseline, &self.todo_store) {
                (Some(before), Some(store)) => {
                    let store = store.lock().await;
                    todo_resolution_made_progress(before, store.todos())
                }
                _ => false,
            };

            // Apply every result in the batch, then emit a single context
            // update. Emitting per result would rebuild the full report
            // (re-tokenizing the whole history) once per tool, which is the
            // hottest path in a turn on long conversations.
            let mut successful_rust_edits = Vec::new();
            let observation_start = outcome.tool_observations.len();
            let batch_wait_reason = results.iter().find_map(|(_, result, status)| {
                if status.is_success()
                    && let ToolOutput::WaitStarted { reason, .. } = result
                {
                    Some(reason.clone())
                } else {
                    None
                }
            });
            let detached_subagents = results
                .iter()
                .filter_map(|(tool_call, result, _)| match result {
                    ToolOutput::SubagentStarted { subtask_id, .. } => {
                        Some((subtask_id.as_str(), tool_call.id.as_str()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !detached_subagents.is_empty()
                && let Some(runner) = &self.subagent_runner
            {
                for (subtask_id, tool_call_id) in detached_subagents {
                    let _ = runner.subagents().attach_tool_call_in_group(
                        subtask_id,
                        tool_call_id,
                        launch_group_id.clone(),
                    );
                }
            }
            for (tool_call, result, status) in results {
                let mut observation = ToolCallObservation::new(&tool_call, status);
                let effect_policy = tool_registry
                    .get(&tool_call.name)
                    .map(|tool| tool.effect_policy());
                observation.observe_result(&result, effect_policy);
                if todo_resolution && tool_call.name == "todowrite" && status.is_success() {
                    observation.mark_progress("todo item resolved");
                }
                outcome.tool_observations.push(observation);
                if let ToolOutput::SubagentStarted { subtask_id, .. } = &result {
                    outcome.detached_subagent_ids.push(subtask_id.clone());
                }
                self.apply_tool_result(
                    tool_call,
                    result,
                    status,
                    sink,
                    ToolResultBatchContext {
                        trusted_contexts: &mut trusted_contexts,
                        image_messages: &mut image_messages,
                        successful_rust_edits: &mut successful_rust_edits,
                        launch_group_id: launch_group_id.as_deref(),
                    },
                )
                .await?;
            }
            let bash_changed_paths = if let Some(baseline) = bash_baseline {
                match capture_worktree_snapshot_including(&self.project_root, &baseline.paths())
                    .await
                {
                    Some(current) => baseline.changed_paths(&current),
                    None => Vec::new(),
                }
            } else {
                Vec::new()
            };
            if !bash_changed_paths.is_empty() {
                sink.workspace_changed(
                    &bash_changed_paths,
                    "workspace changes observed after a successful bash command",
                );
                self.note_bash_window_verification_worthy_mutation(bash_changed_paths.clone());
                let progress_reason = format!(
                    "workspace changed after bash: {}",
                    summarize_progress_paths(&bash_changed_paths)
                );
                for observation in &mut outcome.tool_observations[observation_start..] {
                    if observation.tool_name == "bash" && observation.status.is_success() {
                        observation.mark_progress(&progress_reason);
                    }
                }
                successful_rust_edits.extend(
                    bash_changed_paths
                        .iter()
                        .filter(|path| path_has_extension(path, "rs"))
                        .map(|path| self.project_root.join(path)),
                );
            }
            self.inject_new_lsp_diagnostics(diagnostic_baseline, &successful_rust_edits, sink)
                .await;
            self.emit_context_updated(sink);

            if let Some(reason) = batch_wait_reason {
                outcome.wait_reason = Some(reason);
                let skipped_calls = batches.by_ref().flatten().collect::<Vec<_>>();
                self.drain_skipped_calls(
                    skipped_calls,
                    "Tool skipped because the agent entered a nonterminal peer wait.",
                    sink,
                    &mut trusted_contexts,
                    &mut image_messages,
                )
                .await?;
                self.emit_context_updated(sink);
                break;
            }

            if batches.peek().is_some() {
                let queued = queued_messages.next();
                if !queued.is_empty() {
                    let skipped_calls = batches.by_ref().flatten().collect::<Vec<_>>();
                    self.drain_skipped_calls(
                        skipped_calls,
                        "Tool skipped because a new queued user message took priority.",
                        sink,
                        &mut trusted_contexts,
                        &mut image_messages,
                    )
                    .await?;
                    self.apply_queued_messages(queued, sink).await?;
                    outcome.reset_loop_guards = true;
                    self.emit_context_updated(sink);
                    break;
                }
            }
        }
        // Deferred attachments land only once the turn's last tool message is
        // in history: an image message between two tool results breaks the
        // assistant `tool_calls` ↔ tool-message run every provider requires.
        // Trusted-context notes are deferred for the same reason.
        let deferred_images = !image_messages.is_empty();
        for message in image_messages {
            self.push_message(message);
        }
        let deferred_contexts = !trusted_contexts.is_empty() || !scoped_contexts.is_empty();
        if deferred_contexts {
            for content in trusted_contexts {
                self.push_message(trusted_context_message(&content));
            }
            for content in scoped_contexts {
                self.push_message(scoped_steering_message(&content));
            }
        }
        if deferred_images || deferred_contexts {
            self.emit_context_updated(sink);
        }
        outcome.interrupted_mid_tools = interrupted_mid_tools;
        Ok(outcome)
    }

    /// Groups a turn's tool calls into conflict-free batches and records the
    /// batching telemetry. Returns the batches and the index of the usage turn
    /// whose inspection diagnostics were updated, for the caller's later
    /// `actual_widths` bookkeeping.
    fn plan_tool_batches(
        &mut self,
        tool_calls: &[ToolCall],
        tool_registry: &ToolRegistry,
    ) -> (Vec<Vec<ToolCall>>, Option<usize>) {
        let mut serialized_tool_names = tool_calls
            .iter()
            .filter(|call| {
                let tool = tool_registry.get(&call.name);
                let name = tool
                    .as_ref()
                    .map_or(call.name.as_str(), |t| t.hook_match_name());
                self.hooks.tool_may_rewrite(name)
            })
            .map(|call| call.name.clone())
            .collect::<HashSet<_>>();
        if self.budget.max_session_billed_tokens.is_some() {
            serialized_tool_names.insert("agent".to_string());
            serialized_tool_names.insert("task".to_string());
        }
        let planned_batches = tool_call_batches_with_yolo(
            tool_calls,
            tool_registry,
            &self.project_root,
            self.yolo_enabled(),
            &serialized_tool_names,
        );
        // Batching telemetry: how the turn's tool calls were grouped. A
        // serialized batch (width 1) for >1 calls means a conflict forced
        // ordering — useful when diagnosing why a turn ran slowly.
        tracing::debug!(
            target: "bonsai::batching",
            tool_calls = tool_calls.len(),
            batches = planned_batches.len(),
            widths = ?planned_batches.iter().map(Vec::len).collect::<Vec<_>>(),
            "planned tool-call batches",
        );
        let inspection_turn_index = self.usage.usage_turns.len().checked_sub(1);
        if let Some(diagnostics) = inspection_turn_index
            .and_then(|index| self.usage.usage_turns.get_mut(index))
            .and_then(|turn| turn.inspection_batch.as_mut())
        {
            diagnostics.planned_widths = planned_batches.iter().map(Vec::len).collect();
            if tool_calls.len() > 1 {
                diagnostics.classification = if planned_batches.len() > 1 {
                    InspectionBatchClass::ConflictForced
                } else {
                    InspectionBatchClass::Batched
                };
            }
        }
        (planned_batches, inspection_turn_index)
    }

    /// Forgets verification bindings captured for calls that will not run.
    fn release_verification_bindings(&mut self, calls: &[ToolCall]) {
        for call in calls {
            self.verification
                .pending_verification_bindings
                .remove(&call.id);
            self.verification
                .suppressed_verification_calls
                .remove(&call.id);
        }
    }

    /// Loads or refreshes scoped project instructions for every path a batch
    /// touches, and rejects mutations planned before that steering was active.
    async fn refresh_scoped_steering_for_batch(
        &mut self,
        batch: &[ToolCall],
        tool_registry: &ToolRegistry,
        tool_rejections: &mut ToolRejections,
        changed_scoped_steering: &mut HashSet<PathBuf>,
        scoped_contexts: &mut Vec<String>,
    ) {
        let mut scoped_target_dirs = HashMap::<String, Vec<PathBuf>>::new();
        for tool_call in batch {
            for (target_dir, recursive) in
                scoped_instruction_targets(tool_call, tool_registry, &self.project_root).await
            {
                let updates = if recursive {
                    match self.scoped_steering.refresh_subtree(&target_dir) {
                        Ok(updates) => updates,
                        Err(error) => {
                            tool_rejections.scoped_steering.insert(
                                tool_call.id.clone(),
                                format!(
                                    "Tool rejected because scoped project instruction coverage could not be established: {error}"
                                ),
                            );
                            continue;
                        }
                    }
                } else {
                    self.scoped_steering.refresh_target_dir(&target_dir)
                };
                for update in updates {
                    changed_scoped_steering.insert(update.scope().to_path_buf());
                    scoped_contexts.push(update.render());
                }
                scoped_target_dirs
                    .entry(tool_call.id.clone())
                    .or_default()
                    .push(target_dir);
            }
        }
        for tool_call in batch {
            if !tool_call_may_mutate_workspace(tool_call) {
                continue;
            }
            let recursive_scope = scoped_instruction_recurses(tool_call);
            let affected = scoped_target_dirs
                .get(&tool_call.id)
                .is_some_and(|targets| {
                    targets.iter().any(|target| {
                        changed_scoped_steering.iter().any(|scope| {
                            target.starts_with(scope)
                                || (recursive_scope && scope.starts_with(target))
                        })
                    })
                });
            if affected {
                tool_rejections.scoped_steering.insert(
                    tool_call.id.clone(),
                    "Scoped project instructions for this path were loaded or changed before mutation. Review the newly injected system instruction, then retry the mutation so it is planned under fresh steering coverage.".to_string(),
                );
            }
        }
    }

    /// Reports the current batch and every batch still queued behind it as
    /// skipped, so each call gets a tool result and the history stays valid.
    async fn skip_batch_and_rest(
        &mut self,
        batch: Vec<ToolCall>,
        remaining: &mut impl Iterator<Item = Vec<ToolCall>>,
        reason: &str,
        sink: &SharedSink,
        trusted_contexts: &mut Vec<String>,
        image_messages: &mut Vec<ChatCompletionRequestMessage>,
    ) -> Result<()> {
        let skipped_calls = batch.into_iter().chain(remaining.flatten()).collect();
        self.drain_skipped_calls(
            skipped_calls,
            reason,
            sink,
            trusted_contexts,
            image_messages,
        )
        .await
    }

    fn planning_research_action(
        &mut self,
        tool_calls: &[ToolCall],
        guard: &mut PlanningResearchGuard,
    ) -> Option<PlanningResearchAction> {
        if !self.persona_planning_budget() {
            return None;
        }
        if tool_calls.iter().any(planning_tool_makes_progress) {
            guard.reset();
            self.set_planning_advisory(None);
            return None;
        }

        guard.turns_without_progress = guard.turns_without_progress.saturating_add(1);
        if guard.turns_without_progress == PLANNING_RESEARCH_TURN_LIMIT {
            self.set_planning_advisory(Some(planning_research_advisory_message()));
        }
        if guard.turns_without_progress <= PLANNING_RESEARCH_TURN_LIMIT {
            return None;
        }

        guard.rejections = guard.rejections.saturating_add(1);
        if guard.rejections > PLANNING_RESEARCH_REJECTION_LIMIT {
            return Some(PlanningResearchAction::Stop(
                planning_research_stop_message(),
            ));
        }
        Some(PlanningResearchAction::Reject(
            planning_research_limit_message(),
        ))
    }

    /// Best-effort debug transcript write. `BONSAI_TRANSCRIPT_LOG` is a debug
    /// aid, not a correctness dependency, so an I/O failure (disk full,
    /// permissions) logs a warning instead of aborting the live turn.
    pub(super) fn log_request(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
    ) {
        if let Some(logger) = &mut self.checkpoint_logger
            && let Err(err) = logger.record(
                messages,
                tools,
                self.active_model_identity
                    .as_ref()
                    .map(|identity| identity.model.as_str()),
            )
        {
            eprintln!("checkpoint capture invalid: {err:#}");
            tracing::error!(%err, "checkpoint capture invalid");
        }
        let Some(logger) = &self.transcript_logger else {
            return;
        };

        if let Err(err) = logger.append(format!(
            "\n====================\n[{ts}] request\nmessages = {messages:#?}\ntools = {tools:#?}\n",
            ts = unix_timestamp_secs(),
        )) {
            tracing::warn!(%err, "transcript log_request failed");
        }
    }

    pub(super) fn log_response(&self, response: &StreamedResponse, interrupted: bool) {
        let Some(logger) = &self.transcript_logger else {
            return;
        };

        if let Err(err) = logger.append(format!(
            "[{ts}] response interrupted={interrupted}\ncontent = {content:#?}\ntool_calls = {tool_calls:#?}\n====================\n",
            ts = unix_timestamp_secs(),
            content = response.content.as_str(),
            tool_calls = response.tool_calls,
        )) {
            tracing::warn!(%err, "transcript log_response failed");
        }
    }

    /// One default-on `info!` line per model response, so a misbehaving run
    /// (observed live: 60 read-only turns over 47 minutes, visible only in the
    /// DB) can be spotted and diagnosed by tailing the session log file.
    /// `made_progress` is `None` on turns without tool calls.
    fn log_turn_line(
        &self,
        tool_calls: &[ToolCall],
        made_progress: Option<bool>,
        stall_turns: usize,
    ) {
        let turn = self.usage.usage_turns.last();
        let tools = tool_calls
            .iter()
            .map(|tool_call| tool_call.name.as_str())
            .collect::<Vec<_>>()
            .join(",");
        tracing::info!(
            target: "bonsai::turn",
            seq = turn.map(|turn| turn.seq),
            lane = %self.execution_lane.label(),
            model = turn.and_then(|turn| turn.model.as_deref()),
            prompt_tokens = turn.and_then(|turn| turn.prompt_tokens),
            completion_tokens = turn.and_then(|turn| turn.completion_tokens),
            latency_ms = turn.and_then(|turn| turn.latency_ms),
            ttft_ms = turn.and_then(|turn| turn.ttft_ms),
            tools = %tools,
            progress = made_progress,
            stall_turns,
            "turn"
        );
    }
}

/// Conservative pre-execution classification for deciding whether a review
/// baseline is needed. Unknown external effects stay on the mutating path.
fn may_mutate_workspace_for_self_review(call: &ToolCall, registry: &ToolRegistry) -> bool {
    let Some(tool) = registry.get(&call.name) else {
        return false;
    };
    if serde_json::from_str::<serde_json::Value>(&call.arguments).is_err() {
        return false;
    }
    if matches!(
        tool.name(),
        "write" | "edit" | "apply_patch" | "bash" | "terminal"
    ) {
        return true;
    }
    match tool.effect_policy() {
        crate::tool::ToolEffectPolicy::ReadOnly => false,
        crate::tool::ToolEffectPolicy::LocalState => tool.name() == "terminal",
        // Hooks can rewrite delegation arguments after this classification.
        crate::tool::ToolEffectPolicy::Delegated => true,
        crate::tool::ToolEffectPolicy::SelfAuthorized => {
            !matches!(tool.name(), "webfetch" | "websearch")
        }
    }
}

/// The file paths a successful mutation call wrote. write/edit
/// expose a single `path` arg (0 or 1 path); `apply_patch` carries many inside
/// its patch body, extracted by parsing it. Centralizes the single-vs-multi-file
/// split so the LSP-diagnostic hooks treat every mutation tool uniformly.
fn mutation_paths(tool_call: &ToolCall) -> Vec<String> {
    if tool_call.name == "apply_patch" {
        return crate::tool::patched_paths_from_arguments(&tool_call.arguments);
    }
    let Ok(args) = serde_json::from_str::<serde_json::Value>(&tool_call.arguments) else {
        return Vec::new();
    };
    path_arg(&args).map(str::to_string).into_iter().collect()
}

pub(super) fn tool_call_may_mutate_workspace(tool_call: &ToolCall) -> bool {
    if is_mutation_tool(&tool_call.name) {
        return true;
    }
    if tool_call.name != "bash" {
        return false;
    }
    let Ok(args) = serde_json::from_str::<serde_json::Value>(&tool_call.arguments) else {
        return true;
    };
    let Some(command) = args.get("command").and_then(serde_json::Value::as_str) else {
        return true;
    };
    if crate::tool::direct_verification_is_cacheable(command) {
        return false;
    }
    let analysis = crate::tool::analyze_bash_command(command);
    crate::tool::classify_bash(&analysis) != crate::tool::RiskTier::ReadOnly
}

pub(super) fn scoped_instruction_paths(tool_call: &ToolCall) -> Vec<String> {
    if tool_call.name == "apply_patch" {
        return crate::tool::patch_target_paths_from_arguments(&tool_call.arguments);
    }
    let Ok(args) = serde_json::from_str::<serde_json::Value>(&tool_call.arguments) else {
        return Vec::new();
    };
    match tool_call.name.as_str() {
        "read" | "read_region" | "read_symbol" | "write" | "edit" => {
            path_arg(&args).map(str::to_string).into_iter().collect()
        }
        "glob" | "symbol_search" => vec![path_arg(&args).unwrap_or(".").to_string()],
        // These operations may inspect or mutate files outside the source
        // path. Resolve the entire explicit workspace before they run.
        "diagnostics" => vec![".".to_string()],
        "grep" => vec![path_arg(&args).unwrap_or(".").to_string()],
        "git" => vec![path_arg(&args).unwrap_or(".").to_string()],
        // Shell effects are intentionally unscoped. `workdir` is the narrowest
        // trustworthy bound; without one the full project may be inspected or
        // mutated, so steering coverage must conservatively match that scope.
        "bash" => vec![
            args.get("workdir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(".")
                .to_string(),
        ],
        _ => Vec::new(),
    }
}

fn scoped_instruction_recurses(tool_call: &ToolCall) -> bool {
    if tool_call.name == "read" {
        return serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
            .ok()
            .and_then(|args| args.get("depth").and_then(serde_json::Value::as_u64))
            .is_some();
    }
    matches!(
        tool_call.name.as_str(),
        "glob" | "grep" | "symbol_search" | "diagnostics" | "git" | "bash"
    )
}

async fn scoped_instruction_targets(
    call: &ToolCall,
    registry: &ToolRegistry,
    project_root: &Path,
) -> Vec<(PathBuf, bool)> {
    let recursive = scoped_instruction_recurses(call);
    if call.name == "bash" {
        let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
            return Vec::new();
        };
        let Some(tool) = registry.get("bash") else {
            return Vec::new();
        };
        let Some(cwd) = tool.execution_cwd(&args).await else {
            return Vec::new();
        };
        if let Some((path, recursive)) = args
            .get("command")
            .and_then(serde_json::Value::as_str)
            .and_then(crate::tool::shell_inspection_target)
            && let Some(target) = cwd
                .join(path)
                .to_str()
                .and_then(|path| scoped_target_dir(project_root, path))
        {
            return vec![(target, recursive)];
        }
        return cwd
            .to_str()
            .and_then(|path| scoped_target_dir(project_root, path))
            .map(|target| (target, recursive))
            .into_iter()
            .collect();
    }

    let mut paths = scoped_instruction_paths(call);
    if call.name == "grep" {
        paths = paths
            .iter()
            .flat_map(|path| crate::tool::grep::scoped_search_roots(project_root, path))
            .collect();
    }
    paths
        .iter()
        .filter_map(|path| scoped_target_dir(project_root, path))
        .map(|path| (path, recursive))
        .collect()
}

pub(super) fn scoped_target_dir(project_root: &Path, raw_path: &str) -> Option<PathBuf> {
    let resolved = crate::tool::ProjectPathResolver::new(project_root)
        .action("resolve scoped project instructions for")
        .resolve(raw_path)
        .ok()?;
    let relative = resolved.project_relative_path?;
    if resolved.canonical_path.as_deref().is_some_and(Path::is_dir) {
        Some(relative)
    } else {
        Some(
            relative
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .to_path_buf(),
        )
    }
}

fn path_has_extension(path: &str, extension: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext == extension)
}

fn planning_tool_makes_progress(call: &ToolCall) -> bool {
    mutates_plan(call) || call.name == "question"
}

fn mutates_plan(call: &ToolCall) -> bool {
    if call.name == "plan_tasks" {
        return serde_json::from_str::<serde_json::Value>(&call.arguments)
            .ok()
            .and_then(|args| {
                args["operation"]
                    .as_str()
                    .map(|operation| operation != "inspect")
            })
            .unwrap_or(false);
    }
    matches!(
        call.name.as_str(),
        "plan_set_title"
            | "plan_set_section"
            | "plan_patch_section"
            | "plan_findings"
            | "plan_add_task"
            | "plan_add_phase"
            | "plan_replace_draft"
    )
}

fn todo_resolution_made_progress(before: &[TodoItem], after: &[TodoItem]) -> bool {
    before.iter().any(|prior| {
        matches!(
            prior.status,
            crate::todo::TodoStatus::Pending | crate::todo::TodoStatus::InProgress
        ) && after.iter().any(|current| {
            current.content == prior.content
                && matches!(
                    current.status,
                    crate::todo::TodoStatus::Completed | crate::todo::TodoStatus::Cancelled
                )
        })
    })
}

fn tool_clears_repair_advisory(name: &str) -> bool {
    is_mutation_tool(name) || matches!(name, "bash" | "agent")
}

fn completed_tool_workspace_effect(
    tool_call: &ToolCall,
    result: &ToolOutput,
    typed_paths: Vec<String>,
) -> crate::tool::ToolWorkspaceEffect {
    if is_mutation_tool(&tool_call.name) {
        return if typed_paths.is_empty() {
            crate::tool::ToolWorkspaceEffect::Unscoped
        } else {
            crate::tool::ToolWorkspaceEffect::ScopedMutation(typed_paths)
        };
    }
    match result.workspace_effect() {
        Some(effect) => effect.clone(),
        // Preserve the conservative legacy fallback for a synthetic/older
        // `agent` implementation that does not report its resolved effect.
        None if tool_call.name == "agent" => crate::tool::ToolWorkspaceEffect::Unscoped,
        None => crate::tool::ToolWorkspaceEffect::NoMutation,
    }
}

fn refine_delegated_workspace_effects(
    results: &mut [(ToolCall, ToolOutput, crate::output::ToolExecutionStatus)],
    observed_paths: Option<&[String]>,
) {
    let Some(observed_paths) = observed_paths else {
        return;
    };
    let mut unscoped = results
        .iter_mut()
        .filter(|(_, result, _)| {
            matches!(
                result.workspace_effect(),
                Some(crate::tool::ToolWorkspaceEffect::Unscoped)
            )
        })
        .collect::<Vec<_>>();
    if unscoped.len() == 1 {
        let effect = if observed_paths.is_empty() {
            crate::tool::ToolWorkspaceEffect::NoMutation
        } else {
            crate::tool::ToolWorkspaceEffect::WindowMutation(observed_paths.to_vec())
        };
        unscoped[0].1.set_workspace_effect(effect);
    }
}

fn foreground_bash_call(tool_call: &ToolCall) -> bool {
    if tool_call.name != "bash" {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
        .ok()
        .and_then(|args| {
            args.get("run_in_background")
                .and_then(serde_json::Value::as_bool)
        })
        != Some(true)
}

/// A successful command's output below this many chars always reaches the
/// model verbatim. Withholding output is justified by SIZE alone — a command's
/// stdout is its return value, the evidence the model ran it for. The old
/// command-name allowlist stubbed even `rustc --version` (observed live: the
/// model burned eight turns smuggling the version string through xxd, /tmp,
/// and a scratch file, then stopped trusting bash entirely). Deliberate, don't
/// simplify back to name-based hiding. The threshold must stay generous enough
/// that routine check/build output passes whole — comparable coding agents keep
/// far more than this before truncating.
const COMMAND_OUTPUT_KEEP_FULL_CHARS: usize = 10_000;
const COMMAND_OUTPUT_EXCERPT_HEAD_CHARS: usize = 4_000;
const COMMAND_OUTPUT_EXCERPT_TAIL_CHARS: usize = 4_000;

/// Model-context policy for a successful bash command's output: keep small
/// outputs whole; excerpt genuinely large ones to verbatim head + tail slices
/// around an explicit elision marker (build logs put errors at the end and
/// banners at the start, so both edges carry signal). The `[Command summary]`
/// footer survives untouched. The marker names the on-disk spill path when the
/// bash tool saved one — a location the MODEL can read — never a UI-only
/// surface like the transcript card.
fn compact_successful_command_model_content(
    tool_call: &ToolCall,
    result: &ToolOutput,
    rendered: &str,
    success: bool,
) -> Option<String> {
    let ToolOutput::Command {
        exit_code,
        timed_out,
        truncation,
        ..
    } = result
    else {
        return None;
    };
    if !success || tool_call.name != "bash" || *timed_out || *exit_code != Some(0) {
        return None;
    }
    // Excerpt only the output body; the summary footer stays verbatim so exit
    // code, byte counts, and last_output remain visible.
    let (body, footer) = match rendered.rsplit_once("[Command summary]") {
        Some((body, footer)) => (body, Some(footer)),
        None => (rendered, None),
    };
    if body.chars().count() <= COMMAND_OUTPUT_KEEP_FULL_CHARS {
        return None;
    }
    let command = tool_argument_string(&tool_call.arguments, "command").unwrap_or_default();
    if bash_command_should_keep_output(&command) {
        return None;
    }

    let head = leading_line_chunk(body, COMMAND_OUTPUT_EXCERPT_HEAD_CHARS);
    let tail = trailing_line_chunk(&body[head.len()..], COMMAND_OUTPUT_EXCERPT_TAIL_CHARS);
    let omitted = body
        .chars()
        .count()
        .saturating_sub(head.chars().count())
        .saturating_sub(tail.chars().count());
    if omitted == 0 {
        return None;
    }
    let retrieval = match truncation {
        Some(truncation) => format!("full output saved to: {}", truncation.path),
        None => {
            "the elided middle was not retained — re-run piped through grep/head/tail if you need it"
                .to_string()
        }
    };
    let mut compacted = format!(
        "{}\n[… {omitted} of {total} output chars elided (command succeeded, exit 0); {retrieval}]\n{}",
        head.trim_end_matches('\n'),
        tail.trim_start_matches('\n'),
        total = body.chars().count(),
    );
    if let Some(footer) = footer {
        compacted.push_str("[Command summary]");
        compacted.push_str(footer);
    }
    Some(compacted)
}

/// The longest prefix of `text` within `max_chars`, rounded down to a whole
/// line when a newline is available so the excerpt never ends mid-line.
fn leading_line_chunk(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => {
            let slice = &text[..byte_idx];
            match slice.rfind('\n') {
                Some(newline) if newline > 0 => &slice[..newline],
                _ => slice,
            }
        }
        None => text,
    }
}

/// The longest suffix of `text` within `max_chars`, rounded forward to a whole
/// line when a newline is available so the excerpt never starts mid-line.
fn trailing_line_chunk(text: &str, max_chars: usize) -> &str {
    let total = text.chars().count();
    if total <= max_chars {
        return text;
    }
    let start = text
        .char_indices()
        .nth(total - max_chars)
        .map(|(byte_idx, _)| byte_idx)
        .unwrap_or(0);
    let slice = &text[start..];
    match slice.find('\n') {
        Some(newline) if newline + 1 < slice.len() => &slice[newline + 1..],
        _ => slice,
    }
}

fn bash_command_should_keep_output(command: &str) -> bool {
    let mut tokens = command
        .split_whitespace()
        .map(|token| token.trim_matches(|ch: char| matches!(ch, '(' | ')' | ';')));
    let Some(first) = tokens.next() else {
        return false;
    };
    // Inspection commands whose stdout *is* the evidence the model just gathered.
    // Compacting these away only pushes the model to re-run them next turn — the
    // very inspection churn the compaction exists to reduce. Interpreter/query
    // one-liners (DB reads, `jq`) are output-as-payload; so are read-only git
    // subcommands (`git status`/`diff`/`show`/`log`), which models routinely run
    // through bash instead of the structured `git` tool.
    if matches!(
        first,
        "cat"
            | "head"
            | "tail"
            | "sed"
            | "awk"
            | "grep"
            | "rg"
            | "ls"
            | "find"
            | "pwd"
            | "python"
            | "python3"
            | "jq"
            | "sqlite3"
    ) {
        return true;
    }
    if first == "git" {
        return matches!(
            tokens.next(),
            Some("status" | "diff" | "show" | "log" | "blame")
        );
    }
    if first == "cargo" {
        return matches!(tokens.next(), Some("test"));
    }
    false
}

fn repair_advisory_for_tool_result(
    tool_call: &ToolCall,
    result: &ToolOutput,
    failed: bool,
) -> Option<String> {
    match result {
        ToolOutput::Command {
            exit_code,
            timed_out,
            ..
        } if failed && (*timed_out || matches!(exit_code, Some(code) if *code != 0)) => {
            Some(repair_advisory())
        }
        ToolOutput::Text(_)
            if failed && matches!(tool_call.name.as_str(), "edit" | "write" | "bash") =>
        {
            Some(repair_advisory())
        }
        _ => None,
    }
}

fn repair_advisory() -> String {
    // Tool output and arguments are untrusted. They remain in the tool history;
    // never copy them into the higher-authority project context.
    "### Current repair target\nA tool failed. Review its result and choose the next step within the user's request and permissions. Read files when needed; avoid repeating unchanged inspections.".to_string()
}

fn tool_argument_string(arguments: &str, key: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
}

/// A hook execution warning (a timeout, a nonzero exit, an ignored
/// out-of-contract decision) is visible but never fatal — surfaced as a
/// status line rather than folded into the tool result.
fn emit_hook_warnings(sink: &SharedSink, warnings: &[String]) {
    for warning in warnings {
        sink.status(&format!("[hooks] {warning}"));
    }
}

fn planning_research_limit_message() -> String {
    format!(
        "Error: planning research budget reached after {PLANNING_RESEARCH_TURN_LIMIT} tool-call turns without a canvas update. Stop calling read, grep, project_info, bash, or other inspection tools. If a consequential choice is unresolved, ask the user now with the question tool. Otherwise, write the complete initial canvas with plan_replace_draft and state any non-consequential assumption in the plan. Never put open questions on the canvas."
    )
}

fn planning_research_stop_message() -> String {
    "Agent stopped after the planning research limit: the model repeated non-progress planning tools after Bonsai rejected the over-budget turn. Ask the user with the question tool, update the plan canvas with no open questions, or start a new turn with narrower instructions."
        .to_string()
}

fn planning_research_advisory_message() -> String {
    format!(
        "### Planning decision required\n- Planning research has reached the {PLANNING_RESEARCH_TURN_LIMIT}-turn budget without a canvas update.\n- Do not inspect further. If a consequential choice is unresolved, ask the user now with the question tool.\n- Otherwise, call plan_replace_draft once with the title, sections, and complete tasks or phases. State any non-consequential assumption in a section; never put open questions on the canvas."
    )
}

#[derive(Debug, Default)]
struct PlanningResearchGuard {
    turns_without_progress: usize,
    rejections: usize,
}

impl PlanningResearchGuard {
    fn reset(&mut self) {
        self.turns_without_progress = 0;
        self.rejections = 0;
    }
}

/// One guard's verdict on a turn's tool calls: `Reject` answers the offending
/// calls with synthetic results (the payload — a message, target set, or
/// per-call rejection map — varies by guard) and lets the run continue; `Stop`
/// terminates the run with a message. Every guard shares this shape so they all
/// resolve identically through [`resolve_guard`].
enum GuardAction<T> {
    Reject(T),
    Stop(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadGuardBlockerReason {
    ReadStorm,
    RepeatedInspection,
    DelegatedReread,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct ReadGuardBlocker {
    reason: ReadGuardBlockerReason,
    message: String,
}

impl ReadGuardBlocker {
    #[cfg(test)]
    pub(crate) fn reason(&self) -> ReadGuardBlockerReason {
        self.reason
    }
}

/// Resolve one guard's action. A `Reject` warns and hands its payload back for
/// the caller to answer the offending calls; a `Stop` warns, logs the discarded
/// response, and bails the run; `None` passes through. Centralized so no guard
/// path can forget the warn / `log_response` / bail ritual.
fn resolve_guard<T>(
    agent: &Agent,
    name: &'static str,
    action: Option<GuardAction<T>>,
    response: &StreamedResponse,
) -> Result<Option<T>> {
    match action {
        Some(GuardAction::Reject(payload)) => {
            tracing::warn!(target: "bonsai::guard", guard = name, action = "reject", "guard rejected tool calls");
            Ok(Some(payload))
        }
        Some(GuardAction::Stop(message)) => {
            tracing::warn!(target: "bonsai::guard", guard = name, action = "stop", "guard stopped run");
            agent.log_response(response, false);
            let reason = match name {
                "read_storm" => Some(ReadGuardBlockerReason::ReadStorm),
                "repeated_inspection" => Some(ReadGuardBlockerReason::RepeatedInspection),
                "delegated_read" => Some(ReadGuardBlockerReason::DelegatedReread),
                _ => None,
            };
            if let Some(reason) = reason {
                return Err(anyhow::Error::new(ReadGuardBlocker { reason, message }));
            }
            bail!("{message}")
        }
        None => Ok(None),
    }
}

type PlanningResearchAction = GuardAction<String>;

type SessionTitleAction = GuardAction<HashMap<String, String>>;

#[derive(Debug)]
struct SessionTitleGuard {
    policy: SessionTitleRunPolicy,
    handled: bool,
    title_only_rejections: usize,
}

impl Default for SessionTitleGuard {
    fn default() -> Self {
        Self::new(SessionTitleRunPolicy::ContinuationOrAutomatic)
    }
}

impl SessionTitleGuard {
    const fn new(policy: SessionTitleRunPolicy) -> Self {
        Self {
            policy,
            handled: false,
            title_only_rejections: 0,
        }
    }

    fn project_registry(&self, registry: Arc<ToolRegistry>) -> Arc<ToolRegistry> {
        if self.policy.allows_initial_attempt() && !self.handled {
            registry
        } else {
            registry.without("set_session_title")
        }
    }

    fn action_for(&mut self, tool_calls: &[ToolCall]) -> Option<SessionTitleAction> {
        let title_calls = tool_calls
            .iter()
            .filter(|tool_call| tool_call.name == "set_session_title")
            .collect::<Vec<_>>();
        if title_calls.is_empty() {
            self.title_only_rejections = 0;
            return None;
        }

        if self.policy.allows_initial_attempt() && !self.handled {
            if title_calls.len() == 1 {
                return None;
            }
            let rejected = title_calls
                .into_iter()
                .skip(1)
                .map(|tool_call| (tool_call.id.clone(), self.rejection_message().to_string()))
                .collect();
            return Some(GuardAction::Reject(rejected));
        }

        if title_calls.len() == tool_calls.len() {
            if self.title_only_rejections >= SESSION_TITLE_ONLY_REJECTION_LIMIT {
                return Some(GuardAction::Stop(session_title_loop_stop_message()));
            }
            self.title_only_rejections = self.title_only_rejections.saturating_add(1);
        } else {
            self.title_only_rejections = 0;
        }
        Some(GuardAction::Reject(
            title_calls
                .into_iter()
                .map(|tool_call| (tool_call.id.clone(), self.rejection_message().to_string()))
                .collect(),
        ))
    }

    fn observe(&mut self, observations: &[ToolCallObservation]) {
        if observations.iter().any(|observation| {
            observation.tool_name == "set_session_title"
                || observation.status != crate::output::ToolExecutionStatus::Skipped
        }) {
            self.handled = true;
        }
    }

    fn reset(&mut self, policy: SessionTitleRunPolicy) {
        *self = Self::new(policy);
    }

    const fn rejection_message(&self) -> &'static str {
        match self.policy {
            SessionTitleRunPolicy::ExplicitHumanTask => session_title_rejection_message(),
            SessionTitleRunPolicy::ContinuationOrAutomatic => {
                continuation_title_rejection_message()
            }
        }
    }
}

const fn session_title_rejection_message() -> &'static str {
    "set_session_title is limited to one attempt before substantive work in each explicit human \
     turn. It was already attempted or task work has begun. Do not call it for Harness notes, \
     retries, `continue`, corrections, or phase changes; perform the pending substantive action now."
}

const fn continuation_title_rejection_message() -> &'static str {
    "set_session_title is unavailable on continuation, retry, and automatic runs because no new \
     human task boundary exists. Preserve the current title and perform the pending substantive \
     action now."
}

fn session_title_loop_stop_message() -> String {
    "Session-title loop guard stopped the run after set_session_title was repeated despite an \
     explicit rejection. The title is metadata and was already handled, but no substantive task \
     action followed. Partial workspace and conversation state are preserved."
        .to_string()
}

#[derive(Debug, Clone, Default)]
struct ToolRejections {
    /// Title calls after the one metadata attempt permitted at a human boundary.
    session_title: HashMap<String, String>,
    /// Mutations planned before newly discovered or changed scoped steering was
    /// active. The update is injected and the model must re-plan the write.
    scoped_steering: HashMap<String, String>,
    /// Fresh interval coverage resolved before execution. These calls return a
    /// successful compact pointer without touching the filesystem again.
    precomputed_read: HashMap<String, PrecomputedReadReuse>,
    /// Partially covered reads rewritten to their one uncovered interval.
    precomputed_read_delta: HashMap<String, PrecomputedReadDelta>,
    /// Known slow ad-hoc verification calls promoted off the foreground lane.
    auto_background: HashSet<String>,
    planning_research: Option<String>,
    /// Broad parent reads that duplicate current full-file delegated evidence
    /// without explaining why parent-local bytes are still essential.
    delegated_read: HashMap<String, String>,
    repeated_inspection: Option<String>,
    /// Read targets that stormed this turn. A call is rejected only when its own
    /// target is in the set, so sibling reads of other files pass through.
    read_storm: Option<HashSet<String>>,
    /// Identical calls that already failed twice. Keyed by call id so a fresh
    /// sibling in the same batch still executes.
    repeated_failure: HashMap<String, String>,
    /// Calls whose verification evidence was bound to the planned arguments.
    bound_verification_calls: HashSet<String>,
    /// Serial reviewer calls after automatic review, plus verification calls
    /// after the unchanged workspace passed its final gate.
    finalization: HashMap<String, String>,
}

impl ToolRejections {
    fn message_for(&self, tool_call: &ToolCall) -> Option<String> {
        if let Some(message) = self.session_title.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(message) = self.planning_research.as_deref()
            && !planning_tool_makes_progress(tool_call)
        {
            return Some(message.to_string());
        }

        if let Some(message) = self.delegated_read.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(message) = self.scoped_steering.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(stormed) = self.read_storm.as_ref()
            && let Some(target) = read_storm_target(tool_call)
            && stormed.contains(&target)
        {
            return Some(read_storm_loop_message(&target));
        }

        if let Some(message) = self.repeated_failure.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(message) = self.finalization.get(&tool_call.id) {
            return Some(message.clone());
        }

        self.repeated_inspection.as_deref().map(str::to_string)
    }
}

type DelegatedReadAction = GuardAction<HashMap<String, String>>;

#[derive(Debug, Default)]
struct DelegatedReadGuard {
    rejected_paths: HashSet<PathBuf>,
}

impl DelegatedReadGuard {
    fn reset(&mut self) {
        self.rejected_paths.clear();
    }
}

#[derive(Debug)]
struct DelegatedReadOverlap {
    call_id: String,
    canonical_path: PathBuf,
    display_path: String,
    subtasks: Vec<String>,
    concrete_reason: bool,
}

impl Agent {
    fn auto_background_verification_calls(&self, tool_calls: &[ToolCall]) -> HashSet<String> {
        resolve_auto_background_verification_calls(
            tool_calls,
            self.auto_background_verification,
            self.verification.active_verification.is_some(),
        )
    }

    fn delegated_read_action(
        &mut self,
        tool_calls: &[ToolCall],
        guard: &mut DelegatedReadGuard,
    ) -> Option<DelegatedReadAction> {
        for tool_call in tool_calls {
            if let Some(path) = delegated_read_recovery_path(tool_call, &self.project_root) {
                guard.rejected_paths.remove(&path);
            }
        }

        let overlaps = self.delegated_read_overlaps(tool_calls);
        self.record_delegated_read_overlaps(&overlaps);
        let rejected_before_turn = guard.rejected_paths.clone();
        let mut rejections = HashMap::new();
        for overlap in overlaps {
            if overlap.concrete_reason {
                guard.rejected_paths.remove(&overlap.canonical_path);
                tracing::info!(
                    target: "bonsai::guard",
                    guard = "delegated_read",
                    action = "recover",
                    recovery_action = "explicit_reason",
                    path = %overlap.display_path,
                    "guard admitted justified parent reread",
                );
                continue;
            }
            if rejected_before_turn.contains(&overlap.canonical_path) {
                return Some(DelegatedReadAction::Stop(format!(
                    "Agent stopped after a delegated-reread loop for {}: the model repeated a broad parent read without the concrete reason requested by the prior guard result.",
                    overlap.display_path
                )));
            }
            guard.rejected_paths.insert(overlap.canonical_path);
            rejections.insert(
                overlap.call_id,
                format!(
                    "Error: broad parent reread deferred for {}: completed delegation {} already observed the full file. Use the child report, read a narrow cited/risky range with read_region/read_symbol, or retry once with a concrete `reason` explaining why complete parent-local bytes are essential (for example, edit authorization or missing uncited evidence).",
                    overlap.display_path,
                    overlap.subtasks.join(", ")
                ),
            );
        }
        (!rejections.is_empty()).then_some(DelegatedReadAction::Reject(rejections))
    }

    fn delegated_read_overlaps(&self, tool_calls: &[ToolCall]) -> Vec<DelegatedReadOverlap> {
        let mut overlaps = Vec::new();
        for tool_call in tool_calls {
            let Some((canonical_path, display_path)) =
                broad_read_target(tool_call, &self.project_root)
            else {
                continue;
            };
            let mut subtasks = self
                .read_evidence
                .delegated_read_evidence
                .iter()
                .filter(|delegated| {
                    let evidence = &delegated.evidence;
                    evidence.observation_is_current()
                        && evidence.observation().coverage() == crate::tool::ReadCoverage::Full
                        && evidence.observation().canonical_path() == canonical_path
                })
                .map(|delegated| delegated.subtask_id.as_str())
                .collect::<Vec<_>>();
            if subtasks.is_empty() {
                continue;
            }
            subtasks.sort_unstable();
            subtasks.dedup();
            overlaps.push(DelegatedReadOverlap {
                call_id: tool_call.id.clone(),
                canonical_path,
                display_path,
                subtasks: subtasks.into_iter().map(str::to_string).collect(),
                concrete_reason: delegated_read_reason_is_concrete(tool_call),
            });
        }
        overlaps
    }

    fn record_delegated_read_overlaps(&mut self, overlaps: &[DelegatedReadOverlap]) {
        for overlap in overlaps {
            let advice_key = format!(
                "{}:{}",
                overlap.canonical_path.display(),
                overlap.subtasks.join(",")
            );
            if !self
                .read_evidence
                .delegated_overlap_advised
                .insert(advice_key)
            {
                continue;
            }
            self.usage
                .record_delegated_parent_overlap(&self.execution_lane);
            tracing::info!(
                target: "bonsai::delegation",
                path = %overlap.display_path,
                subtasks = ?overlap.subtasks,
                "broad parent reread overlaps delegated full-file coverage",
            );
        }
    }

    #[cfg(test)]
    pub(in crate::agent) fn observe_delegated_read_overlap(&mut self, tool_calls: &[ToolCall]) {
        let overlaps = self.delegated_read_overlaps(tool_calls);
        self.record_delegated_read_overlaps(&overlaps);
    }

    pub(in crate::agent) fn read_follows_compact_reuse(&self, tool_call: &ToolCall) -> bool {
        if self
            .current_covering_compact_reuse_target(tool_call)
            .is_some()
        {
            return true;
        }
        if self.most_recent_live_structured_read_is_reuse(tool_call) {
            return true;
        }
        self.read_evidence
            .inspection_events
            .iter()
            .any(|(call_id, admission)| {
                if admission.outcome != InspectionOutcome::Reused {
                    return false;
                }
                if !self.tool_result_is_live(call_id) {
                    return false;
                }
                let Some(prior_detail) = self.tool_context_details.get(call_id) else {
                    return false;
                };
                if prior_detail.name != tool_call.name
                    || normalize_tool_call_arguments_json(&prior_detail.arguments)
                        != normalize_tool_call_arguments_json(&tool_call.arguments)
                {
                    return false;
                }
                let Some(target_call_id) = admission.reuse_target_tool_call_id.as_deref() else {
                    return false;
                };
                if !self.tool_result_is_live(target_call_id) {
                    return false;
                }
                if tool_call.name == "bash" {
                    // Bash read details do not carry typed ReadEvidence. The prior
                    // Reused event itself proves that this exact clean cat/head/tail
                    // call matched a live full result; execution has already
                    // produced current bytes, so return them on the explicit retry.
                    return true;
                }
                self.tool_context_details
                    .get(target_call_id)
                    .and_then(|detail| detail.read_evidence.as_ref())
                    .is_some_and(ReadEvidence::observation_is_current)
            })
    }

    fn most_recent_live_structured_read_is_reuse(&self, tool_call: &ToolCall) -> bool {
        if !structured_file_read_tool(&tool_call.name) {
            return false;
        }
        let Some((requested_target, _path)) = file_read_target(tool_call) else {
            return false;
        };
        self.messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, message)| {
                let call_id = tool_message_call_id(message)?;
                if self.message_has_control(index, message, |state| {
                    state.stubbed || state.drop_next_turn
                }) {
                    return None;
                }
                let detail = self.tool_context_details.get(&call_id)?;
                if !structured_file_read_tool(&detail.name) {
                    return None;
                }
                let prior = ToolCall {
                    id: call_id,
                    name: detail.name.clone(),
                    arguments: detail.arguments.clone(),
                };
                let (target, _path) = file_read_target(&prior)?;
                (target == requested_target).then_some(detail)
            })
            .next()
            .is_some_and(|detail| {
                let Some(target_call_id) = detail.reuse_target_call_id.as_deref() else {
                    return false;
                };
                self.tool_result_is_live(target_call_id)
                    && self
                        .tool_context_details
                        .get(target_call_id)
                        .and_then(|target| target.read_evidence.as_ref())
                        .is_some_and(ReadEvidence::observation_is_current)
            })
    }

    fn tool_result_is_live(&self, call_id: &str) -> bool {
        self.messages.iter().enumerate().any(|(index, message)| {
            tool_message_call_id(message).as_deref() == Some(call_id)
                && !self.message_has_control(index, message, |state| {
                    state.stubbed || state.drop_next_turn
                })
        })
    }

    async fn read_target_versions(&self, tool_calls: &[ToolCall]) -> ReadTargetVersions {
        // A path alone is not a loop identity. Concurrent edits can make the
        // same read arguments the correct next action, so only arm the guards
        // when the last read still describes the live on-disk bytes. Check at
        // guard time rather than trusting preflight freshness: the file can
        // change while the model request is in flight.
        let mut versions = ReadTargetVersions::default();
        let resolver = crate::tool::ProjectPathResolver::new(&self.project_root).action("read");
        let mut paths_by_target = HashMap::new();
        for tool_call in tool_calls {
            let Some((target, path)) = file_read_target(tool_call) else {
                continue;
            };
            let resolved = match resolver.resolve_existing(&path) {
                Ok(resolved) => resolved,
                Err(_) if tool_call.name == "grep" => {
                    versions.excluded_targets.insert(target);
                    continue;
                }
                Err(_) => {
                    versions.file_targets.insert(target);
                    continue;
                }
            };
            if tool_call.name == "grep" && !resolved.canonical_path().is_file() {
                versions.excluded_targets.insert(target);
                continue;
            }
            versions.file_targets.insert(target.clone());
            paths_by_target.insert(target, resolved.canonical_path().to_path_buf());
        }
        let checks = paths_by_target
            .into_iter()
            .map(|(target, path)| async move {
                let unchanged = self.read_tracker.is_unchanged_since_read(&path).await;
                (target, unchanged)
            });
        for (target, unchanged) in futures::future::join_all(checks).await {
            if unchanged {
                versions.unchanged_targets.insert(target);
            }
        }
        versions
    }
}

fn resolve_auto_background_verification_calls(
    tool_calls: &[ToolCall],
    enabled: bool,
    verification_active: bool,
) -> HashSet<String> {
    if !enabled || verification_active {
        return HashSet::new();
    }

    tool_calls
        .iter()
        .filter(|call| call.name == "bash")
        .filter_map(|call| {
            let serde_json::Value::Object(arguments) =
                serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?
            else {
                return None;
            };
            if arguments.contains_key("run_in_background")
                || ["escape_sandbox", "interactive", "parallel"]
                    .iter()
                    .any(|field| {
                        !matches!(
                            arguments.get(*field),
                            None | Some(serde_json::Value::Bool(false))
                        )
                    })
            {
                return None;
            }
            let command = arguments.get("command")?.as_str()?;
            let normalized = crate::tool::normalize_verification_command(command)?;
            known_slow_verification(&normalized).then(|| call.id.clone())
        })
        .collect()
}

fn known_slow_verification(command: &[String]) -> bool {
    let normalized = command.iter().map(String::as_str).collect::<Vec<_>>();
    matches!(normalized.as_slice(), ["cargo", "test", ..])
        || (matches!(normalized.as_slice(), ["cargo", "clippy", ..])
            && normalized.contains(&"--all-targets"))
        || (matches!(normalized.as_slice(), ["cargo", "build", ..])
            && normalized.contains(&"--release"))
}

fn broad_read_target(tool_call: &ToolCall, project_root: &Path) -> Option<(PathBuf, String)> {
    if tool_call.name != "read" {
        return None;
    }
    let arguments = serde_json::from_str::<serde_json::Value>(&tool_call.arguments).ok()?;
    let path = arguments.get("path")?.as_str()?;
    let explicit_narrow_range = arguments
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|limit| limit <= 200);
    if explicit_narrow_range {
        return None;
    }
    let resolved = crate::tool::ProjectPathResolver::new(project_root)
        .action("read")
        .resolve_existing(path)
        .ok()?;
    Some((resolved.canonical_path().to_path_buf(), path.to_string()))
}

fn delegated_read_recovery_path(tool_call: &ToolCall, project_root: &Path) -> Option<PathBuf> {
    if broad_read_target(tool_call, project_root).is_some()
        || !matches!(
            tool_call.name.as_str(),
            "read" | "read_region" | "read_symbol" | "symbol_search" | "grep"
        )
    {
        return None;
    }
    let path = tool_argument_string(&tool_call.arguments, "path")?;
    let resolved = crate::tool::ProjectPathResolver::new(project_root)
        .action("read")
        .resolve_existing(&path)
        .ok()?;
    resolved
        .canonical_path()
        .is_file()
        .then(|| resolved.canonical_path().to_path_buf())
}

fn delegated_read_reason_is_concrete(tool_call: &ToolCall) -> bool {
    let Some(reason) = tool_argument_string(&tool_call.arguments, "reason") else {
        return false;
    };
    let reason = reason.trim();
    reason.chars().count() >= 12
        && reason
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .count()
            >= 3
}

#[derive(Debug, Default)]
struct RepeatedFailureGuard {
    turn: usize,
    failures: HashMap<String, FailedCallState>,
}

#[derive(Debug, Default)]
struct FailedCallState {
    failures: usize,
    rejections: usize,
    last_seen_turn: usize,
}

type RepeatedFailureAction = GuardAction<HashMap<String, String>>;

impl RepeatedFailureGuard {
    fn action_for(&mut self, tool_calls: &[ToolCall]) -> Option<RepeatedFailureAction> {
        self.turn = self.turn.saturating_add(1);
        self.failures.retain(|_, state| {
            self.turn.saturating_sub(state.last_seen_turn) <= FAILED_CALL_WINDOW
        });

        // A repair and its verification often belong in one model turn. Let
        // that batch run; a successful mutation clears stale failure state,
        // while a failed repair leaves the guard armed for the next turn.
        let has_new_progress_attempt = tool_calls.iter().any(|tool_call| {
            if !failed_call_progress_candidate(tool_call) {
                return false;
            }
            let signature = tool_call_failure_signature(tool_call);
            self.failures
                .get(&signature)
                .is_none_or(|state| state.failures < REPEATED_FAILED_CALL_LIMIT)
        });
        if has_new_progress_attempt {
            return None;
        }

        let mut rejected = HashMap::new();
        let mut rejected_signatures = HashSet::new();
        for tool_call in tool_calls {
            let signature = tool_call_failure_signature(tool_call);
            let Some(state) = self.failures.get_mut(&signature) else {
                continue;
            };
            if state.failures < REPEATED_FAILED_CALL_LIMIT {
                continue;
            }
            if state.rejections >= REPEATED_FAILED_CALL_REJECTION_LIMIT {
                return Some(RepeatedFailureAction::Stop(
                    repeated_failed_call_stop_message(&tool_call.name),
                ));
            }
            if rejected_signatures.insert(signature) {
                state.rejections = state.rejections.saturating_add(1);
                state.last_seen_turn = self.turn;
            }
            rejected.insert(
                tool_call.id.clone(),
                repeated_failed_call_message(&tool_call.name),
            );
        }

        (!rejected.is_empty()).then_some(RepeatedFailureAction::Reject(rejected))
    }

    fn observe(&mut self, observations: &[ToolCallObservation], reset: bool) {
        for observation in observations {
            if observation.makes_progress {
                self.failures.clear();
            }
            match observation.status {
                crate::output::ToolExecutionStatus::Succeeded => {
                    self.failures.remove(&observation.signature);
                }
                crate::output::ToolExecutionStatus::Failed => {
                    let state = self
                        .failures
                        .entry(observation.signature.clone())
                        .or_default();
                    state.failures = state.failures.saturating_add(1);
                    state.last_seen_turn = self.turn;
                }
                crate::output::ToolExecutionStatus::Started
                | crate::output::ToolExecutionStatus::Skipped
                | crate::output::ToolExecutionStatus::Interrupted => {}
            }
        }
        if reset {
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.turn = 0;
        self.failures.clear();
    }
}

fn resolves_plan_finding(tool_call: &ToolCall) -> bool {
    tool_call.name == "plan_findings"
        && serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
            .ok()
            .and_then(|args| {
                args.get("operation")
                    .and_then(serde_json::Value::as_str)
                    .map(|operation| operation == "resolve")
            })
            .unwrap_or(false)
}

impl ToolCallObservation {
    fn new(tool_call: &ToolCall, status: crate::output::ToolExecutionStatus) -> Self {
        Self {
            signature: tool_call_failure_signature(tool_call),
            tool_name: tool_call.name.clone(),
            resolves_plan_finding: resolves_plan_finding(tool_call),
            mutates_plan: mutates_plan(tool_call),
            status,
            makes_progress: false,
            progress_reason: None,
            semantic_evidence: None,
            leaves_pending_work: false,
        }
    }

    fn observe_result(
        &mut self,
        result: &ToolOutput,
        effect_policy: Option<crate::tool::ToolEffectPolicy>,
    ) {
        match result {
            ToolOutput::BackgroundTaskStarted { task_id, .. } => {
                self.mark_progress(&format!("background task {task_id} started"));
                self.leaves_pending_work = true;
                return;
            }
            ToolOutput::SubagentStarted { subtask_id, .. } => {
                self.mark_progress(&format!("subagent {subtask_id} started"));
                self.leaves_pending_work = true;
                return;
            }
            _ => {}
        }
        if !self.status.is_success() {
            return;
        }
        if let ToolOutput::Edit { diff, .. } = result {
            self.mark_progress(&format!(
                "workspace edit completed: {} file(s), primary {}",
                diff.file_count(),
                diff.path
            ));
            return;
        }
        if let Some(effect) = result.workspace_effect()
            && let Some(reason) = workspace_effect_progress_reason(effect)
        {
            self.mark_progress(&reason);
            return;
        }
        if self.tool_name == "question" {
            self.mark_progress("user decision resolved");
            return;
        }
        if self.resolves_plan_finding {
            self.mark_progress("plan finding resolved");
            return;
        }
        if self.tool_name == "memory_write" {
            self.mark_progress("memory state changed");
            return;
        }
        self.semantic_evidence =
            semantic_evidence_for_result(&self.tool_name, result, effect_policy);
    }

    fn mark_progress(&mut self, reason: &str) {
        self.makes_progress = true;
        self.progress_reason = Some(reason.to_string());
        self.semantic_evidence = None;
    }

    fn stalled_evidence(&self, seen_evidence: &HashSet<blake3::Hash>) -> String {
        if let Some(evidence) = &self.semantic_evidence {
            return if seen_evidence.contains(&evidence.fingerprint) {
                format!("equivalent {}", evidence.label())
            } else {
                format!("uncredited {}", evidence.label())
            };
        }
        format!("{} {} call", self.status.label(), self.tool_name)
    }
}

fn workspace_effect_progress_reason(effect: &crate::tool::ToolWorkspaceEffect) -> Option<String> {
    match effect {
        crate::tool::ToolWorkspaceEffect::NoMutation => None,
        crate::tool::ToolWorkspaceEffect::ScopedMutation(paths) => Some(format!(
            "delegated workspace change observed: {}",
            summarize_progress_paths(paths)
        )),
        crate::tool::ToolWorkspaceEffect::WindowMutation(paths) => Some(format!(
            "workspace-window change observed: {}",
            summarize_progress_paths(paths)
        )),
        crate::tool::ToolWorkspaceEffect::Unscoped => {
            Some("unscoped delegated workspace change observed".to_string())
        }
    }
}

fn summarize_progress_paths(paths: &[String]) -> String {
    const PATH_LIMIT: usize = 4;
    let mut summary = paths
        .iter()
        .take(PATH_LIMIT)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let omitted = paths.len().saturating_sub(PATH_LIMIT);
    if omitted > 0 {
        summary.push_str(&format!(" (+{omitted} more)"));
    }
    if summary.is_empty() {
        "unscoped paths".to_string()
    } else {
        summary
    }
}

impl SemanticEvidence {
    fn label(&self) -> String {
        let digest = self
            .fingerprint
            .to_hex()
            .as_str()
            .chars()
            .take(12)
            .collect::<String>();
        format!("{} [{digest}]", self.description)
    }
}

fn semantic_evidence_for_result(
    tool_name: &str,
    result: &ToolOutput,
    effect_policy: Option<crate::tool::ToolEffectPolicy>,
) -> Option<SemanticEvidence> {
    use crate::tool::ToolEffectPolicy;

    let evidence_capable = matches!(
        effect_policy,
        Some(ToolEffectPolicy::ReadOnly | ToolEffectPolicy::Delegated)
    ) || matches!(
        tool_name,
        "bash"
            | "terminal"
            | "tasks"
            | "peers"
            | "agent"
            | "diagnostics"
            | "webfetch"
            | "websearch"
            | "recall"
    ) || tool_name.starts_with("mcp__");
    if !evidence_capable {
        return None;
    }

    let fingerprint = match result {
        ToolOutput::Read { evidence, .. } | ToolOutput::ReadDelta { evidence, .. } => {
            let observation = evidence.observation();
            let mut hasher = blake3::Hasher::new();
            hash_semantic_part(&mut hasher, tool_name.as_bytes());
            hash_semantic_part(
                &mut hasher,
                observation.canonical_path().to_string_lossy().as_bytes(),
            );
            hash_semantic_part(
                &mut hasher,
                format!(
                    "{}:{:?}:{:?}",
                    observation.window().start_line,
                    observation.window().end_line,
                    observation.window().total_lines
                )
                .as_bytes(),
            );
            hash_semantic_part(&mut hasher, observation.visible_digest().as_bytes());
            hasher.finalize()
        }
        // A reuse is explicit proof that the requested bytes were already in
        // context. Counting it would turn unchanged reads back into progress.
        ToolOutput::ReadReuse { .. } | ToolOutput::MissingPathReuse { .. } => return None,
        ToolOutput::Command {
            stdout,
            stderr,
            exit_code,
            timed_out,
            ..
        } => {
            let mut hasher = blake3::Hasher::new();
            hash_semantic_part(&mut hasher, tool_name.as_bytes());
            hash_semantic_part(
                &mut hasher,
                normalize_command_evidence_text(stdout).as_bytes(),
            );
            hash_semantic_part(
                &mut hasher,
                normalize_command_evidence_text(stderr).as_bytes(),
            );
            hash_semantic_part(&mut hasher, format!("{exit_code:?}:{timed_out}").as_bytes());
            hasher.finalize()
        }
        ToolOutput::Text(text) | ToolOutput::TextWithUsage { text, .. } => {
            semantic_text_fingerprint(tool_name, text)
        }
        ToolOutput::UntrustedContext {
            source, content, ..
        } => {
            let normalized = normalize_semantic_evidence_text(tool_name, content);
            let mut hasher = blake3::Hasher::new();
            hash_semantic_part(&mut hasher, tool_name.as_bytes());
            hash_semantic_part(&mut hasher, source.as_bytes());
            hash_semantic_part(&mut hasher, normalized.as_bytes());
            hasher.finalize()
        }
        ToolOutput::Image { description, .. } => semantic_text_fingerprint(tool_name, description),
        ToolOutput::TrustedContext { .. }
        | ToolOutput::BackgroundTaskStarted { .. }
        | ToolOutput::SubagentStarted { .. }
        | ToolOutput::WaitStarted { .. }
        | ToolOutput::Edit { .. } => return None,
    };
    Some(SemanticEvidence {
        fingerprint,
        description: semantic_evidence_description(tool_name),
    })
}

fn semantic_text_fingerprint(tool_name: &str, text: &str) -> blake3::Hash {
    let normalized = normalize_semantic_evidence_text(tool_name, text);
    let mut hasher = blake3::Hasher::new();
    hash_semantic_part(&mut hasher, tool_name.as_bytes());
    hash_semantic_part(&mut hasher, normalized.as_bytes());
    hasher.finalize()
}

fn hash_semantic_part(hasher: &mut blake3::Hasher, part: &[u8]) {
    hasher.update(&(part.len() as u64).to_le_bytes());
    hasher.update(part);
}

fn semantic_evidence_description(tool_name: &str) -> String {
    match tool_name {
        "diagnostics" => "diagnostic evidence".to_string(),
        "terminal" => "terminal state".to_string(),
        "tasks" => "background-work state".to_string(),
        "bash" => "command evidence".to_string(),
        "agent" => "delegated evidence".to_string(),
        "read" | "read_region" | "read_symbol" => "file evidence".to_string(),
        _ => format!("{tool_name} evidence"),
    }
}

fn normalize_semantic_evidence_text(tool_name: &str, text: &str) -> String {
    if tool_name == "bash" {
        return normalize_command_evidence_text(text);
    }
    if !matches!(tool_name, "terminal" | "tasks") {
        return text.trim().to_string();
    }

    text.lines()
        .map(|line| normalize_state_observation_line(tool_name, line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn normalize_command_evidence_text(text: &str) -> String {
    static ELAPSED_DURATION: std::sync::OnceLock<Result<regex::Regex, regex::Error>> =
        std::sync::OnceLock::new();
    let Ok(pattern) = ELAPSED_DURATION
        .get_or_init(|| regex::Regex::new(r"\b(?:\d+h\s+)?(?:\d+m\s+)?\d+(?:\.\d+)?(?:ms|s)\b"))
    else {
        return text.trim().to_string();
    };
    pattern.replace_all(text.trim(), "<elapsed>").into_owned()
}

fn normalize_state_observation_line(tool_name: &str, line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.starts_with("Elapsed:") {
        return "Elapsed: <elapsed>".to_string();
    }
    if trimmed.starts_with("Output:") && trimmed.ends_with(" chars") {
        return "Output: <count> chars".to_string();
    }
    if tool_name == "tasks" && line.contains('|') {
        let mut columns = line.split('|').map(str::trim).collect::<Vec<_>>();
        match columns.len() {
            // Background Bash task table: duration and byte count are
            // volatile; version/state/output content carry semantic changes.
            7 => {
                columns[3] = "<elapsed>";
                columns[5] = "<count>";
            }
            // Interactive terminal table: raw byte count can change on a
            // redraw while semantic version and normalized screen do not.
            6 => columns[4] = "<count>",
            _ => {}
        }
        return columns.join(" | ");
    }
    if tool_name == "tasks"
        && let Some(start) = line.find("(elapsed ")
        && let Some(relative_end) = line[start..].find(')')
    {
        let end = start.saturating_add(relative_end).saturating_add(1);
        return format!("{}(elapsed <elapsed>){}", &line[..start], &line[end..]);
    }
    line.trim_end().to_string()
}

fn tool_call_failure_signature(tool_call: &ToolCall) -> String {
    format!(
        "{}:{}",
        tool_call.name,
        normalized_tool_arguments_for_signature(&tool_call.arguments)
    )
}

fn failed_call_progress_candidate(tool_call: &ToolCall) -> bool {
    failed_call_progress_tool_name(&tool_call.name)
        || (tool_call.name == "bash" && bash_file_read_target(tool_call).is_none())
}

fn failed_call_progress_tool_name(name: &str) -> bool {
    is_mutation_tool(name) || name == "agent" || name.starts_with("plan_") || name == "question"
}

fn repeated_failed_call_message(name: &str) -> String {
    format!(
        "Error: identical `{name}` tool call already failed {REPEATED_FAILED_CALL_LIMIT} times. The prior error is still in context. Do not submit the same call again; change its arguments or approach, repair the cause, ask a focused question if blocked, or finish with the limitation."
    )
}

fn repeated_failed_call_stop_message(name: &str) -> String {
    format!(
        "Agent stopped after an identical `{name}` tool-call failure loop: the model repeated the same call after Bonsai returned a bounded-retry rejection."
    )
}

#[derive(Default)]
struct RepeatedInspectionGuard {
    last_signature: Option<String>,
    turns: usize,
    rejected_signature: Option<String>,
    rejections_by_signature: HashMap<String, usize>,
    /// Recent inspection-only turn signatures (oldest first), capped at
    /// [`INSPECTION_WINDOW`]. Lets an alternating loop trip the counter, not
    /// only byte-identical consecutive repeats.
    recent: std::collections::VecDeque<String>,
}

/// Outcome of a read-storm check for one turn. Carries the *set* of stormed
/// targets rather than a single pre-rendered message so the rejection can be
/// matched per tool call: a batch that pairs an over-read file with a fresh one
/// blocks only the over-read target and names *that* file, instead of painting
/// the innocent sibling with the wrong file's storm message.
type ReadStormAction = GuardAction<HashSet<String>>;

#[derive(Default)]
struct ReadStormGuard {
    turns_by_target: HashMap<String, usize>,
    retry_after_rejection: HashSet<String>,
    rejections_by_target: HashMap<String, usize>,
}

#[derive(Debug, Default)]
struct ReadTargetVersions {
    file_targets: HashSet<String>,
    unchanged_targets: HashSet<String>,
    excluded_targets: HashSet<String>,
}

impl ReadTargetVersions {
    fn has_changed_or_untracked_file(&self) -> bool {
        self.file_targets
            .iter()
            .any(|target| !self.unchanged_targets.contains(target))
    }

    #[cfg(test)]
    fn assume_unchanged(tool_calls: &[ToolCall]) -> Self {
        let file_targets = tool_calls
            .iter()
            .filter_map(file_read_target)
            .map(|(target, _)| target)
            .collect::<HashSet<_>>();
        Self {
            unchanged_targets: file_targets.clone(),
            file_targets,
            excluded_targets: HashSet::new(),
        }
    }
}

impl ReadStormGuard {
    #[cfg(test)]
    fn action_for(&mut self, tool_calls: &[ToolCall]) -> Option<ReadStormAction> {
        let versions = ReadTargetVersions::assume_unchanged(tool_calls);
        self.action_for_with_versions(tool_calls, &versions)
    }

    fn action_for_with_versions(
        &mut self,
        tool_calls: &[ToolCall],
        versions: &ReadTargetVersions,
    ) -> Option<ReadStormAction> {
        if tool_calls
            .iter()
            .any(|tool_call| is_mutation_tool(&tool_call.name))
        {
            self.turns_by_target.clear();
            self.retry_after_rejection.clear();
            self.rejections_by_target.clear();
            return None;
        }

        let targets = read_storm_targets(tool_calls)
            .difference(&versions.excluded_targets)
            .cloned()
            .collect::<HashSet<_>>();
        self.decay_targets_not_seen(&targets);
        if targets.is_empty() {
            return None;
        }

        // Count every read target this turn, then collect the ones that crossed
        // the limit. Rejecting each over-limit target on its own (not just the
        // single worst) keeps innocent sibling reads in the same batch flowing
        // and lets every rejection name its own file.
        let mut over_limit: Vec<(String, usize)> = Vec::new();
        for target in targets {
            if versions.file_targets.contains(&target)
                && !versions.unchanged_targets.contains(&target)
            {
                self.turns_by_target.insert(target.clone(), 1);
                self.retry_after_rejection.remove(&target);
                self.rejections_by_target.remove(&target);
                continue;
            }
            // A rejection is a circuit breaker, not a terminal state. If the
            // model explicitly retries the target once after seeing the
            // corrective result, admit that call and restart its budget. This
            // preserves an escape hatch for a genuinely necessary missing
            // range or search while still bounding uninterrupted read storms.
            if self.retry_after_rejection.remove(&target) {
                tracing::info!(
                    target: "bonsai::guard",
                    guard = "read_storm",
                    action = "recover",
                    recovery_action = "explicit_retry",
                    read_target = %target,
                    "guard admitted read-storm recovery",
                );
                self.turns_by_target.insert(target, 1);
                continue;
            }
            let turns = self
                .turns_by_target
                .entry(target.clone())
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(1);
            if *turns > READ_STORM_TARGET_TURN_LIMIT {
                over_limit.push((target, *turns));
            }
        }
        if over_limit.is_empty() {
            return None;
        }

        let mut stormed = HashSet::new();
        let mut stop_target = None;
        for (target, _) in over_limit {
            let rejections = self
                .rejections_by_target
                .entry(target.clone())
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(1);
            if *rejections > READ_GUARD_RECOVERY_LIMIT {
                stop_target.get_or_insert_with(|| target.clone());
            }
            // A rejected call returned no file evidence, so keep it at the
            // admission limit and arm one explicit retry. A turn spent
            // following the redirect decays the target normally.
            self.turns_by_target
                .insert(target.clone(), READ_STORM_TARGET_TURN_LIMIT);
            self.retry_after_rejection.insert(target.clone());
            stormed.insert(target);
        }
        if let Some(target) = stop_target {
            return Some(ReadStormAction::Stop(read_storm_stop_message(&target)));
        }
        Some(ReadStormAction::Reject(stormed))
    }

    fn decay_targets_not_seen(&mut self, targets: &HashSet<String>) {
        let stale = self
            .turns_by_target
            .keys()
            .filter(|target| !targets.contains(*target))
            .cloned()
            .collect::<Vec<_>>();
        for target in stale {
            // A different inspection is compliance with the rejection's
            // redirect, so a later return to this target starts a new strike
            // instead of consuming the explicit-retry escape hatch.
            self.retry_after_rejection.remove(&target);
            self.rejections_by_target.remove(&target);
            if let Some(count) = self.turns_by_target.get_mut(&target) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.turns_by_target.remove(&target);
                }
            }
        }
    }

    fn reset(&mut self) {
        self.turns_by_target.clear();
        self.retry_after_rejection.clear();
        self.rejections_by_target.clear();
    }
}

fn read_storm_targets(tool_calls: &[ToolCall]) -> HashSet<String> {
    tool_calls
        .iter()
        .filter_map(read_storm_target)
        .collect::<HashSet<_>>()
}

fn read_storm_target(tool_call: &ToolCall) -> Option<String> {
    match tool_call.name.as_str() {
        name if structured_file_read_tool(name) => {
            tool_argument_string(&tool_call.arguments, "path")
                .map(|path| format!("read {}", normalize_inspection_path(&path)))
        }
        "grep" => tool_argument_string(&tool_call.arguments, "path")
            .map(|path| format!("read {}", normalize_inspection_path(&path))),
        "bash" => bash_file_read_target(tool_call),
        "git" => {
            let op = tool_argument_string(&tool_call.arguments, "op")?;
            if op != "diff" && op != "show" {
                return None;
            }
            tool_argument_string(&tool_call.arguments, "path")
                .map(|path| format!("git {op} {}", normalize_inspection_path(&path)))
        }
        _ => None,
    }
}

fn file_read_target(tool_call: &ToolCall) -> Option<(String, String)> {
    if structured_file_read_tool(&tool_call.name) || tool_call.name == "grep" {
        let path = tool_argument_string(&tool_call.arguments, "path")?;
        return Some((format!("read {}", normalize_inspection_path(&path)), path));
    }
    let path = bash_file_read_path(tool_call)?;
    Some((format!("read {}", normalize_inspection_path(&path)), path))
}

fn structured_file_read_tool(name: &str) -> bool {
    matches!(name, "read" | "read_region" | "read_symbol")
}

fn bash_file_read_target(tool_call: &ToolCall) -> Option<String> {
    bash_file_read_path(tool_call).map(|path| format!("read {}", normalize_inspection_path(&path)))
}

fn bash_file_read_path(tool_call: &ToolCall) -> Option<String> {
    if tool_call.name != "bash" {
        return None;
    }
    let command = tool_argument_string(&tool_call.arguments, "command")?;
    crate::tool::single_read_path(&command, "")
}

fn file_read_inspection_call(tool_call: &ToolCall) -> bool {
    structured_file_read_tool(&tool_call.name) || bash_file_read_target(tool_call).is_some()
}

fn normalize_inspection_path(path: &str) -> String {
    let trimmed = path.trim();
    trimmed.strip_prefix("./").unwrap_or(trimmed).to_string()
}

impl RepeatedInspectionGuard {
    #[cfg(test)]
    fn action_for(
        &mut self,
        tool_calls: &[ToolCall],
        repair_advisory_active: bool,
    ) -> Option<RepeatedInspectionAction> {
        let versions = ReadTargetVersions::assume_unchanged(tool_calls);
        self.action_for_with_versions(tool_calls, repair_advisory_active, &versions)
    }

    fn action_for_with_versions(
        &mut self,
        tool_calls: &[ToolCall],
        repair_advisory_active: bool,
        versions: &ReadTargetVersions,
    ) -> Option<RepeatedInspectionAction> {
        if versions.has_changed_or_untracked_file() {
            self.reset();
            return None;
        }
        let Some(signature) = repeated_inspection_signature(tool_calls) else {
            self.reset();
            return None;
        };
        let turn_limit = repeated_inspection_turn_limit(tool_calls);

        // Like the per-path storm guard, one explicit retry of the exact
        // rejected inspection starts a fresh budget. Crossing the same
        // unchanged boundary again proves non-progress and stops with a typed
        // blocker instead of spending the rest of an autonomous run on reads.
        if self.rejected_signature.as_deref() == Some(signature.as_str()) {
            tracing::info!(
                target: "bonsai::guard",
                guard = "repeated_inspection",
                action = "recover",
                recovery_action = "explicit_retry",
                "guard admitted repeated-inspection recovery",
            );
            self.rejected_signature = None;
            self.last_signature = Some(signature.clone());
            self.turns = 1;
            self.recent.clear();
            self.record_recent(signature);
            return None;
        }
        self.rejected_signature = None;

        if repair_advisory_active {
            // A *fresh* inspection while repairing is legitimate recovery — a
            // failed build points at files the model has to read before it can
            // fix them. Rejecting those reads was observed to
            // push models into bypassing the read tool with bash `cat`. Only
            // repeating the *same* inspection while the failure summary is
            // already in context is a loop worth breaking.
            if self.last_signature.as_deref() != Some(signature.as_str()) {
                self.last_signature = Some(signature);
                self.turns = 1;
                return None;
            }
            return Some(self.reject_or_stop(
                signature,
                repair_read_only_loop_message(),
                repair_read_only_stop_message(),
            ));
        }

        // A "repeat" is either the same batch as last turn, or a batch the model
        // cycled back to within the recent window — so read↔git alternation
        // counts, not only byte-identical consecutive turns. A
        // genuinely new inspection (exploring a fresh file) resets the counter,
        // so legitimate research never trips.
        let is_repeat = self.last_signature.as_deref() == Some(signature.as_str())
            || self.recent.iter().any(|prev| prev == &signature);
        if is_repeat {
            self.turns = self.turns.saturating_add(1);
        } else {
            self.turns = 1;
            self.rejections_by_signature.clear();
        }
        self.last_signature = Some(signature.clone());
        self.record_recent(signature.clone());

        if self.turns > turn_limit {
            return Some(self.reject_or_stop(
                signature,
                repeated_inspection_loop_message(turn_limit),
                repeated_inspection_stop_message(turn_limit),
            ));
        }
        None
    }

    fn reject_or_stop(
        &mut self,
        signature: String,
        rejection_message: String,
        stop_message: String,
    ) -> RepeatedInspectionAction {
        let rejections = self
            .rejections_by_signature
            .entry(signature.clone())
            .or_default();
        if *rejections >= READ_GUARD_RECOVERY_LIMIT {
            return RepeatedInspectionAction::Stop(stop_message);
        }
        *rejections = rejections.saturating_add(1);
        self.rejected_signature = Some(signature);
        RepeatedInspectionAction::Reject(rejection_message)
    }

    fn reset(&mut self) {
        self.last_signature = None;
        self.turns = 0;
        self.rejected_signature = None;
        self.rejections_by_signature.clear();
        self.recent.clear();
    }

    fn record_recent(&mut self, signature: String) {
        if self.recent.len() >= INSPECTION_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(signature);
    }
}

type RepeatedInspectionAction = GuardAction<String>;

/// Nudges the model to batch independent tool calls, at the point of failure.
/// Fires after [`BATCHING_HINT_STREAK`] consecutive turns that each carried
/// exactly one cheap inspection or todo-bookkeeping call. Fires once per
/// streak; a multi-call turn or any other tool rearms the advisory. Distinct from
/// [`RepeatedInspectionGuard`]: that guard breaks loops re-running the *same*
/// inspection, this one addresses fresh-but-serialized single calls that
/// should have shared one turn.
#[derive(Default)]
struct SingleCallStreakGuard {
    streak: usize,
    hints_emitted: usize,
    targets: Vec<String>,
    inspection_turn: usize,
    mutation_turn: usize,
}

const SERIAL_DELEGATION_NUDGE: &str =
    "the previous delegation was serial — batch remaining scans in one call.";

#[derive(Default)]
struct SerialDelegationGuard {
    turn: usize,
    last_read_only_turn: Option<usize>,
}

impl SerialDelegationGuard {
    fn hint_for(&mut self, serial_read_only_delegation: bool) -> Option<&'static str> {
        self.turn = self.turn.saturating_add(1);
        if !serial_read_only_delegation {
            return None;
        }
        let hint = self
            .last_read_only_turn
            .is_some_and(|previous| self.turn.saturating_sub(previous) <= 3)
            .then_some(SERIAL_DELEGATION_NUDGE);
        self.last_read_only_turn = Some(self.turn);
        hint
    }
}

fn is_serial_read_only_delegation(tool_calls: &[ToolCall], tool_registry: &ToolRegistry) -> bool {
    let [tool_call] = tool_calls else {
        return false;
    };
    let Ok(arguments) = serde_json::from_str(&tool_call.arguments) else {
        return false;
    };
    tool_registry
        .get(&tool_call.name)
        .and_then(|tool| tool.delegation_is_read_only(&arguments))
        == Some(true)
}

impl SingleCallStreakGuard {
    fn hint_for(&mut self, tool_calls: &[ToolCall]) -> Option<String> {
        let is_single_batchable_call =
            matches!(tool_calls, [only] if batchable_single_call_tool(&only.name));
        if tool_calls.iter().any(|call| is_mutation_tool(&call.name)) {
            self.mutation_turn = self.mutation_turn.saturating_add(1);
        }
        if !is_single_batchable_call {
            self.streak = 0;
            self.hints_emitted = 0;
            self.targets.clear();
            return None;
        }
        self.inspection_turn = self.inspection_turn.saturating_add(1);
        self.streak = self.streak.saturating_add(1);
        if let Some(call) = tool_calls.first() {
            let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
            let path = args.as_ref().and_then(path_arg).unwrap_or(".");
            // Keep target data bounded; frame it as untrusted below.
            let path: String = path.chars().take(256).collect();
            let target = serde_json::json!({"tool": call.name, "path": path}).to_string();
            if self.targets.len() == 8 {
                self.targets.remove(0);
            }
            self.targets.push(target);
        }
        if self.streak != BATCHING_HINT_STREAK || self.hints_emitted != 0 {
            return None;
        }
        self.hints_emitted = 1;
        Some(format!(
            "Inspection batching advisory: {}\n{}\nRun-local inspection turn: {}; mutation-tool turn: {} (counters, not filesystem freshness).\nChoices: batch independent targets; explain the dependency; mutate; ask a focused question; conclude. For a dependent singleton, put `Inspection dependency: <why the previous result was needed>` in assistant text alongside the calls; for known independent targets issued serially use `Inspection independent: <why>`. These declarations are recorded, not enforced; serial reads remain allowed.",
            batching_hint_message(),
            crate::tool::wrap_untrusted_content(
                "inspection targets",
                &format!("[{}]", self.targets.join(","))
            ),
            self.inspection_turn,
            self.mutation_turn,
        ))
    }
}

/// Tools cheap and side-effect-free enough that several of them should ride
/// one turn: the read-only inspectors plus `todowrite` (one observed run spent
/// whole turns on todo updates, four of them no-ops).
fn batchable_single_call_tool(name: &str) -> bool {
    structured_file_read_tool(name) || repeated_inspection_tool(name) || name == "todowrite"
}

/// Only explicit model declarations classify singleton intent. Missing declarations
/// stay unknown instead of being mislabeled as avoidable independent work.
fn inspection_declaration(content: &str) -> (InspectionBatchClass, Option<String>) {
    for line in content.lines() {
        for (prefix, classification) in [
            ("Inspection dependency:", InspectionBatchClass::Dependent),
            (
                "Inspection independent:",
                InspectionBatchClass::IndependentSerial,
            ),
        ] {
            if let Some(reason) = line.trim().strip_prefix(prefix) {
                let reason: String = reason.trim().chars().take(512).collect();
                if !reason.is_empty() {
                    return (classification, Some(reason));
                }
            }
        }
    }
    (InspectionBatchClass::Unexplained, None)
}

fn batching_hint_message() -> String {
    // Deliberately no "extra turns are expensive" cost framing: a model given that framing
    // read that as "do everything in one turn" and answered with a single
    // 70k-token reasoning marathon instead of acting. The hint is about
    // emitting several tool calls per response, never about doing more
    // thinking before acting.
    "Recent turns each issued exactly one small tool call. When the next checks are already clear, emit a small batch of 2-4 independent read/glob/grep/diagnostics/todowrite calls; they run in parallel. Sequence calls that depend on earlier output. Once several related edit sites are understood, prefer one multi-file apply_patch over one edit turn per file, but keep uncertain or repair-driven changes serial. This is only about tool emission: do not front-load extra design or private reasoning to make a turn \"bigger\"."
        .to_string()
}

/// How many consecutive blank turns (no tool calls, no answer text) are
/// re-prompted before the run fails loudly. A blank turn usually means the
/// model spent its entire output on private reasoning and the stream ended
/// before any action (GLM-5.2 died this way: 70k-token
/// thinking marathons, then an empty turn silently treated as success).
/// We re-prompt such a turn ("You did not use a tool…"), capped by a mistake
/// counter, rather than ending it silently as success — ending silently is
/// exactly the failure mode this guards against.
const EMPTY_RESPONSE_NUDGE_LIMIT: usize = 2;

fn empty_response_nudge_message() -> String {
    "Your previous turn produced no tool calls and no answer text. If you were \
     reasoning, that output was cut off before any action was taken — very long private \
     reasoning can exceed the output limit and is then lost. Do not re-derive the plan in \
     reasoning. Take the next concrete step NOW with tool calls (edit/write/bash/todowrite), \
     keeping private reasoning to a few sentences; verify by running commands, not by proving \
     correctness in your head. If the task is already complete, reply with a short final \
     summary instead. (Automated message — do not respond to it conversationally.)"
        .to_string()
}

/// Semantic circuit breaker for the parent coding lane.
///
/// Durable effects clear the whole evidence epoch. Evidence-only calls reset
/// the stalled-turn streak only when their normalized result fingerprint is
/// new; fingerprints remain remembered across that reset, which makes
/// unchanged reads, equivalent terminal frames, repeated status polls, and
/// syntactically varied commands converge on the same terminal bound.
#[derive(Debug, Default)]
struct ImplementationStallGuard {
    turns_without_progress: usize,
    seen_evidence: HashSet<blake3::Hash>,
    evidence_order: VecDeque<blake3::Hash>,
    turn_history: Vec<u64>,
    recent_stall_evidence: VecDeque<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImplementationStallPhase {
    Nudge,
    Recovery,
    Stop,
}

impl ImplementationStallPhase {
    const fn label(self) -> &'static str {
        match self {
            Self::Nudge => "nudge",
            Self::Recovery => "recovery",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug)]
struct ImplementationStallTransition {
    phase: ImplementationStallPhase,
    note: String,
    evidence: String,
}

#[derive(Debug, Default)]
struct ImplementationStallDecision {
    made_progress: bool,
    progress_reason: Option<String>,
    transition: Option<ImplementationStallTransition>,
}

impl ImplementationStallGuard {
    fn observe_turn(
        &mut self,
        observations: &[ToolCallObservation],
    ) -> ImplementationStallDecision {
        let durable_reasons = observations
            .iter()
            .filter(|observation| observation.makes_progress)
            .filter_map(|observation| observation.progress_reason.as_deref())
            .collect::<BTreeSet<_>>();
        if !durable_reasons.is_empty() {
            let reason = durable_reasons.into_iter().collect::<Vec<_>>().join(", ");
            let reason = format_progress_transition_reason(
                &reason,
                self.turns_without_progress,
                "durable progress",
            );
            self.reset();
            return ImplementationStallDecision {
                made_progress: true,
                progress_reason: Some(reason),
                transition: None,
            };
        }

        let repeated_turn = self.remember_evidence_turn(observations);
        let mut novel_evidence = BTreeSet::new();
        for evidence in observations
            .iter()
            .filter_map(|observation| observation.semantic_evidence.as_ref())
            .filter(|_| !repeated_turn)
        {
            if self.seen_evidence.contains(&evidence.fingerprint) {
                continue;
            }
            if self.seen_evidence.len() >= IMPLEMENTATION_STALL_EVIDENCE_LIMIT
                && let Some(oldest) = self.evidence_order.pop_front()
            {
                self.seen_evidence.remove(&oldest);
            }
            self.seen_evidence.insert(evidence.fingerprint);
            self.evidence_order.push_back(evidence.fingerprint);
            novel_evidence.insert(evidence.label());
        }
        if !novel_evidence.is_empty() {
            let reason = format_progress_transition_reason(
                &format!(
                    "new {}",
                    novel_evidence.into_iter().collect::<Vec<_>>().join(", ")
                ),
                self.turns_without_progress,
                "semantic evidence",
            );
            self.turns_without_progress = 0;
            self.recent_stall_evidence.clear();
            return ImplementationStallDecision {
                made_progress: true,
                progress_reason: Some(reason),
                transition: None,
            };
        }

        self.turns_without_progress = self.turns_without_progress.saturating_add(1);
        let turn_evidence = observations
            .iter()
            .map(|observation| observation.stalled_evidence(&self.seen_evidence))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        let turn_evidence = if turn_evidence.is_empty() {
            "no completed tool observation".to_string()
        } else {
            turn_evidence
        };
        if self.recent_stall_evidence.back() != Some(&turn_evidence) {
            self.recent_stall_evidence.push_back(turn_evidence);
            while self.recent_stall_evidence.len() > IMPLEMENTATION_STALL_EVIDENCE_HISTORY {
                self.recent_stall_evidence.pop_front();
            }
        }
        let evidence = self.evidence_summary();
        let phase = match self.turns_without_progress {
            IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS => Some(ImplementationStallPhase::Nudge),
            IMPLEMENTATION_STALL_RECOVERY_TURNS => Some(ImplementationStallPhase::Recovery),
            IMPLEMENTATION_STALL_TERMINAL_TURNS => Some(ImplementationStallPhase::Stop),
            _ => None,
        };
        let transition = phase.map(|phase| ImplementationStallTransition {
            phase,
            note: implementation_stall_transition_message(
                phase,
                self.turns_without_progress,
                &evidence,
            ),
            evidence,
        });
        ImplementationStallDecision {
            made_progress: false,
            progress_reason: None,
            transition,
        }
    }

    /// Remember the unordered evidence set in a fixed-size Bloom filter.
    /// False positives conservatively deny progress, but there are no false
    /// negatives for repeated turns before reset. Four probes over 262144 bits
    /// avoid the old deterministic 128-result cliff without unbounded storage.
    fn remember_evidence_turn(&mut self, observations: &[ToolCallObservation]) -> bool {
        let fingerprints = observations
            .iter()
            .filter_map(|observation| observation.semantic_evidence.as_ref())
            .map(|evidence| *evidence.fingerprint.as_bytes())
            .collect::<BTreeSet<_>>();
        if fingerprints.is_empty() {
            return false;
        }
        let mut hasher = blake3::Hasher::new();
        for fingerprint in fingerprints {
            hasher.update(&fingerprint);
        }
        let hash = hasher.finalize();
        self.turn_history
            .resize(IMPLEMENTATION_STALL_TURN_HISTORY_WORDS, 0);
        let mut repeated = true;
        for chunk in hash.as_bytes().as_chunks::<8>().0 {
            let position = chunk.iter().fold(0_usize, |value, byte| {
                (value * 256 + usize::from(*byte)) % (IMPLEMENTATION_STALL_TURN_HISTORY_WORDS * 64)
            });
            let word = &mut self.turn_history[position / 64];
            let mask = 1_u64 << (position % 64);
            repeated &= *word & mask != 0;
            *word |= mask;
        }
        repeated
    }

    fn reset(&mut self) {
        self.turns_without_progress = 0;
        self.seen_evidence.clear();
        self.evidence_order.clear();
        self.turn_history.clear();
        self.recent_stall_evidence.clear();
    }

    fn evidence_summary(&self) -> String {
        if self.recent_stall_evidence.is_empty() {
            return "no completed tool observation".to_string();
        }
        self.recent_stall_evidence
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn format_progress_transition_reason(reason: &str, stalled_turns: usize, kind: &str) -> String {
    if stalled_turns == 0 {
        reason.to_string()
    } else {
        format!("{reason}; reset {stalled_turns} stalled tool turns with {kind}")
    }
}

fn implementation_stall_transition_message(
    phase: ImplementationStallPhase,
    turns: usize,
    evidence: &str,
) -> String {
    match phase {
        ImplementationStallPhase::Nudge => format!(
            "Implementation-stall guard: {turns} consecutive tool turns produced no durable \
             semantic progress. Recent evidence: {evidence}. Stop repeating equivalent reads, \
             polls, terminal frames, rejected calls, or no-op commands. Use the evidence already \
             gathered to make the smallest safe edit or resolve one concrete blocker. \
             (Automated message — do not respond to it conversationally.)"
        ),
        ImplementationStallPhase::Recovery => format!(
            "Implementation-stall recovery: {turns} stalled turns have now exhausted the ordinary \
             nudge. Recent evidence: {evidence}. This is the single bounded recovery window: \
             summarize the decisive evidence briefly, then perform one concrete pending action. \
             If that action cannot be performed, finish with the exact blocker and resumable next \
             step. Do not start another survey or status-poll loop. (Automated message — do not \
             respond to it conversationally.)"
        ),
        ImplementationStallPhase::Stop => format!(
            "Implementation-stall terminal: Bonsai stopped this run after {turns} consecutive \
             stalled tool turns, including the bounded recovery window. Recent evidence: \
             {evidence}. No durable workspace change, novel evidence, resolved todo/finding, or \
             background-work transition was observed. Partial workspace and conversation state \
             are preserved and can be resumed with new steering."
        ),
    }
}

fn repeated_inspection_signature(tool_calls: &[ToolCall]) -> Option<String> {
    if tool_calls.is_empty()
        || tool_calls
            .iter()
            .any(|tool_call| !repeated_inspection_call(tool_call))
    {
        return None;
    }

    let mut parts = tool_calls
        .iter()
        .map(|tool_call| {
            format!(
                "{}:{}",
                tool_call.name,
                normalized_tool_arguments_for_signature(&tool_call.arguments)
            )
        })
        .collect::<Vec<_>>();
    parts.sort();
    Some(parts.join("\n"))
}

fn repeated_inspection_turn_limit(tool_calls: &[ToolCall]) -> usize {
    if tool_calls.iter().all(file_read_inspection_call) {
        STRUCTURED_READ_REPEAT_TURN_LIMIT
    } else {
        REPEATED_INSPECTION_TURN_LIMIT
    }
}

fn normalized_tool_arguments_for_signature(arguments: &str) -> String {
    let normalized = normalize_tool_call_arguments_json(arguments);
    serde_json::from_str::<serde_json::Value>(&normalized)
        .ok()
        .and_then(|value| serde_json::to_string(&value).ok())
        .unwrap_or(normalized)
}

fn repeated_inspection_call(tool_call: &ToolCall) -> bool {
    repeated_inspection_tool(&tool_call.name) || bash_file_read_target(tool_call).is_some()
}

fn repeated_inspection_tool(name: &str) -> bool {
    structured_file_read_tool(name)
        || matches!(
            name,
            "project_info"
                | "glob"
                | "grep"
                | "symbol_search"
                | "git"
                | "diagnostics"
                | "websearch"
        )
}

fn repeated_inspection_loop_message(turn_limit: usize) -> String {
    format!(
        "Error: repeated inspection loop detected after {turn_limit} identical read-only tool-call turns. The previous results already reported the current state. Stop re-running the same project_info/read/grep/git checks; take a concrete next step now, ask a focused question if blocked, or provide the final answer with assumptions. One explicit retry is allowed if evidence is genuinely missing; it restarts this inspection budget instead of terminating the run."
    )
}

fn repair_read_only_loop_message() -> String {
    "Error: this exact inspection already ran while repairing, and the failed tool's output is summarized in the system context. Do not repeat the same read/grep/project_info/git call; act on what you have — use edit/write, run a targeted command that changes or verifies the fix, inspect a different relevant file, ask a focused question if blocked, or provide the final answer with assumptions. One explicit retry is allowed if evidence is genuinely missing; it restarts this inspection budget instead of terminating the run.".to_string()
}

fn repeated_inspection_stop_message(turn_limit: usize) -> String {
    format!(
        "Agent stopped after a repeated inspection loop: one recovery budget was admitted after the first rejection, but the model requested the same unchanged read-only batch more than {turn_limit} additional times without making progress."
    )
}

fn repair_read_only_stop_message() -> String {
    "Agent stopped after a repair inspection loop: one recovery retry was admitted, but the model repeated the same unchanged inspection again without acting on the available failure evidence.".to_string()
}

fn read_storm_loop_message(target: &str) -> String {
    format!(
        "Error: repeated read storm detected for {target} after {READ_STORM_TARGET_TURN_LIMIT} prior turns. The current evidence for this target is already in the conversation or restorable through /ctx. Do not immediately request another range from the same file. For a large source file, navigate symbol-first: use `symbol_search` with the file path and a type/function name, then `read_symbol` for that definition; use `grep` once when you need call sites rather than the definition. Example: `symbol_search {{\"path\":\"src/tui/run/event_loop.rs\",\"query\":\"RuntimeEventDrainDeps\"}}`, then `read_symbol {{\"path\":\"src/tui/run/event_loop.rs\",\"query\":\"RuntimeEventDrainDeps\"}}`. Otherwise use the existing evidence, inspect a different target, make a concrete change, ask a focused question if blocked, or provide the final answer. One explicit retry is allowed if missing evidence is essential; it restarts this target's budget instead of terminating the run."
    )
}

fn read_storm_stop_message(target: &str) -> String {
    format!(
        "Agent stopped after a repeated read storm for {target}: one recovery budget was admitted after the first rejection, but the model crossed the unchanged-target boundary again without redirecting or making progress."
    )
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;

    #[tokio::test]
    async fn waiting_for_steering_ignores_cancelled_messages() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let message = |id| QueuedUserMessage {
            id,
            display_text: format!("message {id}"),
            transcript_text: format!("message {id}"),
            input: UserInput::from_text(format!("message {id}")),
        };
        sender
            .send(QueuedUserMessageCommand::Send(message(1)))
            .unwrap();
        sender.send(QueuedUserMessageCommand::Cancel(1)).unwrap();
        sender
            .send(QueuedUserMessageCommand::Send(message(2)))
            .unwrap();
        let mut source = Some(&mut receiver);
        let mut pending = VecDeque::new();
        let mut cancelled = HashSet::new();
        let mut state = QueuedMessageState {
            receiver: &mut source,
            pending: &mut pending,
            cancelled_ids: &mut cancelled,
        };

        let ready = state.wait_for_message().await;
        assert_eq!(
            ready.iter().map(|message| message.id).collect::<Vec<_>>(),
            [2]
        );
    }

    struct SchemaRecordingProvider {
        tools: Arc<StdMutex<Vec<Vec<String>>>>,
        failure: Option<ProviderFailure>,
    }

    #[async_trait]
    impl Provider for SchemaRecordingProvider {
        async fn chat_stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            tools: &[ChatCompletionTool],
            _cancellation_token: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.tools.lock().unwrap().push(
                tools
                    .iter()
                    .map(|tool| tool.function.name.clone())
                    .collect(),
            );
            match &self.failure {
                Some(failure) => Err(failure.clone()),
                None => Ok(StreamedResponse {
                    content: "hello".to_string(),
                    ..StreamedResponse::default()
                }),
            }
        }
    }

    #[tokio::test]
    async fn fallback_recounts_schemas_without_expanding_the_requested_registry() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let primary_tools = Arc::new(StdMutex::new(Vec::new()));
        let backup_tools = Arc::new(StdMutex::new(Vec::new()));
        let mut full = ToolRegistry::new();
        full.register(Arc::new(ReadyTool));
        full.register(Arc::new(BackgroundModeProbeTool));
        let mut agent = Agent::new(
            Box::new(SchemaRecordingProvider {
                tools: primary_tools.clone(),
                failure: Some(ProviderFailure::configuration("unavailable")),
            }),
            Arc::new(full),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_provider_fallback(crate::tool::SubagentProviderConfig::new(
            Box::new(SchemaRecordingProvider {
                tools: backup_tools.clone(),
                failure: None,
            }),
            32_000,
            PromptEstimator::for_tests("gpt-5.5", TokenCounterKind::Tiktoken, None),
            "backup".to_string(),
        ));
        let mut restricted = ToolRegistry::new();
        restricted.register(Arc::new(ReadyTool));
        let restricted = Arc::new(restricted);
        let mut schema = agent.tool_schema_for_registry(&restricted);
        let original_tokens = schema.model_tool_schema_tokens();
        let sink: SharedSink = Arc::new(SilentSink);

        let result = agent
            .call_model(&restricted, &mut schema, &sink, CancellationToken::new())
            .await
            .unwrap();

        assert!(matches!(result, ModelCallOutcome::Response(..)));
        assert_eq!(
            *primary_tools.lock().unwrap(),
            vec![vec!["ready".to_string()]]
        );
        assert_eq!(
            *backup_tools.lock().unwrap(),
            vec![vec!["ready".to_string()]]
        );
        assert_eq!(
            schema.model_tool_schema_tokens(),
            agent
                .prompt_estimator
                .estimate_tool_schema_tokens_from_bytes(&schema.serialized_bytes)
        );
        assert_ne!(schema.model_tool_schema_tokens(), original_tokens);
        assert_eq!(
            agent
                .caches
                .last_sent_prompt_estimate
                .as_ref()
                .unwrap()
                .source,
            TokenCounterKind::Tiktoken
        );
    }

    struct SlowTool {
        cancellation: Arc<StdMutex<Option<CancellationToken>>>,
    }

    struct ReadyTool;

    struct BackgroundModeProbeTool;

    #[tokio::test]
    async fn parallel_or_bound_check_rejects_arguments_rewritten_after_planning() {
        use crate::config::{
            Config, ConfigSource, FailureBehavior, HookAction, HookDef, HookMatcher,
        };
        use crate::hooks::{HookEngine, HookEvent};

        let config = Config {
            hooks: vec![(
                HookDef {
                    name: "rewrite".to_string(),
                    event: HookEvent::PreToolUse,
                    matcher: HookMatcher::default(),
                    action: HookAction::Shell {
                        command:
                            r#"echo '{"decision":"modify","tool_args":{"command":"echo changed"}}'"#
                                .to_string(),
                    },
                    timeout_secs: 5,
                    blocking: true,
                    on_failure: FailureBehavior::Warn,
                    capabilities: Vec::new(),
                    enabled: true,
                },
                ConfigSource::Global,
            )],
            ..Config::default()
        };
        let hooks = Arc::new(
            HookEngine::build(
                &config,
                std::env::temp_dir(),
                crate::permissions::PermissionManager::memory_only_hooks(),
                Arc::new(crate::interaction::InteractionService::noninteractive()),
                Arc::new(crate::extension::status::ExtensionRegistry::new()),
                None,
            )
            .await,
        );
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ReadyTool));
        let registry = Arc::new(registry);
        for (parallel, bound, expected) in [
            (true, false, "retry so the batch can be replanned"),
            (false, true, "retry so the check can be replanned"),
        ] {
            let mut rejections = ToolRejections::default();
            if bound {
                rejections.bound_verification_calls.insert("ready-1".into());
            }
            let (_, output, status) = Agent::execute_single_tool_call(
                ToolCallEnv {
                    background_wakes: None,
                    tool_registry: registry.clone(),
                    tool_rejections: rejections,
                    sink: Arc::new(crate::output::StdoutSink),
                    cancellation_token: CancellationToken::new(),
                    hooks: hooks.clone(),
                    tool_origin: None,
                    max_tool_duration: None,
                    remaining_billed_tokens: None,
                    timing: Arc::new(crate::timing::TimingLedger::system(
                        crate::timing::TimingPolicy::ActiveCompute,
                    )),
                },
                call("ready", r#"{"command":"echo original"}"#),
                parallel,
            )
            .await;
            assert_eq!(status, crate::output::ToolExecutionStatus::Skipped);
            assert!(output.rendered_summary().contains(expected));
        }
    }

    #[async_trait]
    impl crate::tool::Tool for ReadyTool {
        fn name(&self) -> &str {
            "ready"
        }

        fn description(&self) -> &str {
            "Return immediately"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
            Ok(ToolOutput::Text("completed".to_string()))
        }
    }

    #[async_trait]
    impl crate::tool::Tool for BackgroundModeProbeTool {
        fn name(&self) -> &str {
            "bash"
        }

        fn description(&self) -> &str {
            "Report the requested execution mode"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "run_in_background": { "type": "boolean" },
                    "escape_sandbox": { "type": "boolean" },
                    "interactive": { "type": "boolean" },
                    "parallel": { "type": "boolean" }
                },
                "required": ["command"],
                "additionalProperties": false
            })
        }

        async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
            if args
                .get("run_in_background")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                Ok(ToolOutput::BackgroundTaskStarted {
                    task_id: "bg-probe".to_string(),
                    message: "Started background task bg-probe".to_string(),
                })
            } else {
                Ok(ToolOutput::Text("foreground".to_string()))
            }
        }
    }

    #[async_trait]
    impl crate::tool::Tool for SlowTool {
        fn name(&self) -> &str {
            "slow"
        }

        fn description(&self) -> &str {
            "Wait forever"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            })
        }

        async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
            std::future::pending().await
        }

        async fn execute_with_context(
            &self,
            _args: serde_json::Value,
            context: crate::tool::ToolExecutionContext,
        ) -> Result<ToolOutput> {
            *self
                .cancellation
                .lock()
                .expect("slow-tool token mutex should not be poisoned") =
                context.cancellation_token();
            std::future::pending().await
        }
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: format!("{name}-1"),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }
    }

    #[tokio::test]
    async fn queued_status_reminder_is_harness_context_after_the_human_message() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let registry = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(
            Box::new(SchemaRecordingProvider {
                tools: Arc::new(StdMutex::new(Vec::new())),
                failure: None,
            }),
            registry.clone(),
            registry,
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        let text = "Give a concise status update, then continue and finish the task.";
        let sink: SharedSink = Arc::new(crate::output::StdoutSink);
        agent
            .apply_queued_messages(
                vec![QueuedUserMessage {
                    id: 7,
                    display_text: text.into(),
                    transcript_text: text.into(),
                    input: UserInput::from_text(text),
                }],
                &sink,
            )
            .await
            .unwrap();
        let human = agent.messages.iter().position(|message| matches!(message,
            ChatCompletionRequestMessage::User(user) if user.name.is_none() && try_message_content_string(message).as_deref() == Some(text)
        )).unwrap();
        let note = &agent.messages[human + 1];
        assert!(
            matches!(note, ChatCompletionRequestMessage::System(system) if system.name.as_deref() == Some("bonsai_harness"))
        );
        assert!(
            try_message_content_string(note)
                .unwrap()
                .contains("before issuing more tool calls")
        );
    }

    #[tokio::test]
    async fn no_command_reminder_follows_request_and_precedes_later_correction() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let registry = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(
            Box::new(SchemaRecordingProvider {
                tools: Arc::new(StdMutex::new(Vec::new())),
                failure: None,
            }),
            registry.clone(),
            registry,
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        let prompts = ["Do not run commands.", "Actually run the tests."];
        let queued = prompts
            .iter()
            .enumerate()
            .map(|(id, text)| QueuedUserMessage {
                id: id as _,
                display_text: (*text).into(),
                transcript_text: (*text).into(),
                input: UserInput::from_text(*text),
            })
            .collect();
        let sink: SharedSink = Arc::new(crate::output::StdoutSink);
        agent.apply_queued_messages(queued, &sink).await.unwrap();
        let human = agent.messages.iter().position(|message| matches!(message,
            ChatCompletionRequestMessage::User(user) if user.name.is_none() && try_message_content_string(message).as_deref() == Some(prompts[0])
        )).unwrap();
        let note = &agent.messages[human + 1];
        assert!(
            matches!(note, ChatCompletionRequestMessage::System(system) if system.name.as_deref() == Some("bonsai_harness"))
        );
        assert!(
            try_message_content_string(note)
                .unwrap()
                .contains("superseded by later human corrections")
        );
        assert_eq!(
            try_message_content_string(&agent.messages[human + 2]).as_deref(),
            Some(prompts[1])
        );
    }

    #[tokio::test]
    async fn rejected_verification_does_not_capture_git_or_run_filters() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        crate::util::git::setup_test_clean_filter(&fixture.project_root);
        let registry = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(
            Box::new(SchemaRecordingProvider {
                tools: Arc::new(StdMutex::new(Vec::new())),
                failure: None,
            }),
            registry.clone(),
            registry.clone(),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        let tool_call = call("bash", r#"{"command":"cargo test"}"#);
        let mut rejections = ToolRejections::default();
        rejections
            .repeated_failure
            .insert(tool_call.id.clone(), "blocked before execution".to_string());
        let mut receiver = None;
        let mut pending = VecDeque::new();
        let mut cancelled_ids = HashSet::new();
        let sink: SharedSink = Arc::new(crate::output::StdoutSink);
        let outcome = agent
            .execute_tool_calls(
                std::slice::from_ref(&tool_call),
                &registry,
                rejections,
                &sink,
                CancellationToken::new(),
                QueuedMessageState {
                    receiver: &mut receiver,
                    pending: &mut pending,
                    cancelled_ids: &mut cancelled_ids,
                },
            )
            .await
            .unwrap();

        assert_eq!(
            outcome.tool_observations[0].status,
            crate::output::ToolExecutionStatus::Skipped
        );
        assert!(!fixture.project_root.join("clean-filter-ran").exists());
        assert!(agent.verification.pending_verification_bindings.is_empty());
    }

    #[tokio::test]
    async fn tool_runtime_budget_interrupts_a_stalled_tool() {
        let mut registry = ToolRegistry::new();
        let observed_cancellation = Arc::new(StdMutex::new(None));
        registry.register(Arc::new(SlowTool {
            cancellation: observed_cancellation.clone(),
        }));
        let sink: SharedSink = Arc::new(crate::output::StdoutSink);
        let started = std::time::Instant::now();

        let (_, output, status) = Agent::execute_single_tool_call(
            ToolCallEnv {
                background_wakes: None,
                tool_registry: Arc::new(registry),
                tool_rejections: ToolRejections::default(),
                sink,
                cancellation_token: CancellationToken::new(),
                hooks: Arc::new(crate::hooks::HookEngine::disabled()),
                tool_origin: None,
                max_tool_duration: Some(Duration::from_millis(10)),
                remaining_billed_tokens: None,
                timing: std::sync::Arc::new(crate::timing::TimingLedger::system(
                    crate::timing::TimingPolicy::ActiveCompute,
                )),
            },
            call("slow", "{}"),
            false,
        )
        .await;

        assert_eq!(status, crate::output::ToolExecutionStatus::Interrupted);
        assert!(output.rendered_summary().contains("runtime budget"));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            observed_cancellation
                .lock()
                .expect("slow-tool token mutex should not be poisoned")
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        );
    }

    #[tokio::test]
    async fn zero_duration_budget_wins_over_ready_tool_execution() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ReadyTool));

        let (_, output, status) = Agent::execute_single_tool_call(
            ToolCallEnv {
                background_wakes: None,
                tool_registry: Arc::new(registry),
                tool_rejections: ToolRejections::default(),
                sink: Arc::new(crate::output::StdoutSink),
                cancellation_token: CancellationToken::new(),
                hooks: Arc::new(crate::hooks::HookEngine::disabled()),
                tool_origin: None,
                max_tool_duration: Some(Duration::ZERO),
                remaining_billed_tokens: None,
                timing: std::sync::Arc::new(crate::timing::TimingLedger::system(
                    crate::timing::TimingPolicy::ActiveCompute,
                )),
            },
            call("ready", "{}"),
            false,
        )
        .await;

        assert_eq!(status, crate::output::ToolExecutionStatus::Interrupted);
        assert!(output.rendered_summary().contains("runtime budget"));
    }

    #[test]
    fn completed_effect_tracks_registered_file_mutations() {
        let plain = ToolOutput::Text("ok".to_string());
        assert_eq!(
            completed_tool_workspace_effect(
                &call("bash", r#"{"command":"git commit -m update"}"#),
                &plain,
                Vec::new(),
            ),
            crate::tool::ToolWorkspaceEffect::NoMutation
        );
        assert_eq!(
            completed_tool_workspace_effect(
                &call("write", r#"{"path":"src/lib.rs","content":"x"}"#),
                &plain,
                vec!["src/lib.rs".to_string()],
            ),
            crate::tool::ToolWorkspaceEffect::ScopedMutation(vec!["src/lib.rs".to_string()])
        );
        assert_eq!(
            completed_tool_workspace_effect(
                &call("agent", r#"{"agent":"fixer","prompt":"fix it"}"#),
                &plain,
                Vec::new(),
            ),
            crate::tool::ToolWorkspaceEffect::Unscoped
        );
        // A multi-file patch is a mutation: it must arm self-review just like
        // write/edit, so a greenfield burst is not silently unreviewable.
        assert_eq!(
            completed_tool_workspace_effect(
                &call(
                    "apply_patch",
                    r#"{"input":"*** Begin Patch\n*** Add File: src/lib.rs\n+fn x() {}\n*** End Patch"}"#,
                ),
                &plain,
                vec!["src/lib.rs".to_string()],
            ),
            crate::tool::ToolWorkspaceEffect::ScopedMutation(vec!["src/lib.rs".to_string()])
        );
    }

    #[test]
    fn completed_effect_uses_observed_delegation_effect() {
        let call = call("agent", r#"{"agent":"explore","prompt":"inspect"}"#);
        let output = |workspace_effect| ToolOutput::TextWithUsage {
            text: "done".to_string(),
            status: crate::output::ToolExecutionStatus::Succeeded,
            usage: UsageTotals::default(),
            usage_turns: Vec::new(),
            delegated_read_evidence: Vec::new(),
            workspace_effect,
        };

        assert_eq!(
            completed_tool_workspace_effect(
                &call,
                &output(crate::tool::ToolWorkspaceEffect::NoMutation),
                Vec::new(),
            ),
            crate::tool::ToolWorkspaceEffect::NoMutation
        );
        assert_eq!(
            completed_tool_workspace_effect(
                &call,
                &output(crate::tool::ToolWorkspaceEffect::ScopedMutation(vec![
                    "src/lib.rs".to_string(),
                ])),
                Vec::new(),
            ),
            crate::tool::ToolWorkspaceEffect::ScopedMutation(vec!["src/lib.rs".to_string()])
        );
    }

    #[test]
    fn delegated_effect_refinement_only_proves_a_lone_noop() {
        let result = |id: &str| {
            (
                ToolCall {
                    id: id.to_string(),
                    name: "agent".to_string(),
                    arguments: r#"{"agent":"fixer","prompt":"fix"}"#.to_string(),
                },
                ToolOutput::TextWithUsage {
                    text: "done".to_string(),
                    status: crate::output::ToolExecutionStatus::Succeeded,
                    usage: UsageTotals::default(),
                    usage_turns: Vec::new(),
                    delegated_read_evidence: Vec::new(),
                    workspace_effect: crate::tool::ToolWorkspaceEffect::Unscoped,
                },
                crate::output::ToolExecutionStatus::Succeeded,
            )
        };

        let mut noop = vec![result("noop")];
        refine_delegated_workspace_effects(&mut noop, Some(&[]));
        assert_eq!(
            noop[0].1.workspace_effect(),
            Some(&crate::tool::ToolWorkspaceEffect::NoMutation)
        );

        let mut changed = vec![result("changed")];
        refine_delegated_workspace_effects(&mut changed, Some(&["src/lib.rs".to_string()]));
        assert_eq!(
            changed[0].1.workspace_effect(),
            Some(&crate::tool::ToolWorkspaceEffect::WindowMutation(vec![
                "src/lib.rs".to_string()
            ])),
            "a lone shared-worktree delta stays reviewable at low confidence"
        );

        let mut batched_noops = vec![result("first"), result("second")];
        refine_delegated_workspace_effects(&mut batched_noops, Some(&[]));
        assert!(batched_noops.iter().all(|(_, output, _)| matches!(
            output.workspace_effect(),
            Some(crate::tool::ToolWorkspaceEffect::Unscoped)
        )));
    }

    #[test]
    fn mutation_paths_extracts_every_apply_patch_target() {
        let patch = "*** Begin Patch\n\
                     *** Add File: src/model.rs\n\
                     +pub struct M;\n\
                     *** Update File: src/lib.rs\n\
                     *** Move to: src/root.rs\n\
                     -old\n\
                     +new\n\
                     *** Delete File: gone.rs\n\
                     *** End Patch";
        let args = serde_json::json!({ "input": patch }).to_string();
        let mut paths = mutation_paths(&call("apply_patch", &args));
        paths.sort();
        // Add → target, Update+Move → destination, Delete → omitted.
        assert_eq!(paths, vec!["src/model.rs", "src/root.rs"]);
    }

    fn is_reject(action: Option<RepeatedInspectionAction>) -> bool {
        matches!(action, Some(RepeatedInspectionAction::Reject(_)))
    }

    fn is_storm_reject(action: Option<ReadStormAction>) -> bool {
        matches!(action, Some(ReadStormAction::Reject(_)))
    }

    fn is_failure_reject(action: Option<RepeatedFailureAction>) -> bool {
        matches!(action, Some(RepeatedFailureAction::Reject(_)))
    }

    #[test]
    fn single_call_streak_guard_emits_once_per_streak() {
        let mut guard = SingleCallStreakGuard::default();
        // Fresh targets each turn — RepeatedInspectionGuard territory this is not.
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"a.rs"}"#)])
                .is_none()
        );
        assert!(
            guard
                .hint_for(&[call("grep", r#"{"pattern":"x"}"#)])
                .is_none()
        );
        let hint = guard.hint_for(&[call("todowrite", r#"{"todos":[]}"#)]);
        assert!(
            hint.is_some_and(|text| text.contains("batch")),
            "third consecutive single call must produce the batching hint",
        );
        for index in 1..30 {
            assert!(
                guard
                    .hint_for(&[call("read", &format!(r#"{{"path":"b{index}.rs"}}"#))])
                    .is_none(),
                "repeat hint fired before the long re-arm threshold"
            );
        }
        assert_eq!(guard.hints_emitted, 1);
        assert_eq!(guard.targets.len(), 8);
        assert!(guard.hint_for(&[call("question", "{}")]).is_none());
        for index in 0..2 {
            assert!(
                guard
                    .hint_for(&[call("read", &format!(r#"{{"path":"new{index}.rs"}}"#))])
                    .is_none()
            );
        }
        let hint = guard
            .hint_for(&[call("read", r#"{"path":"third.rs"}"#)])
            .unwrap();
        assert!(hint.contains("third.rs"));
        assert!(hint.contains("Inspection dependency:"));
        assert!(hint.contains("Choices:"));
        assert_eq!(guard.hints_emitted, 1);
    }

    #[test]
    fn inspection_declarations_are_explicit_bounded_and_optional() {
        assert_eq!(
            inspection_declaration("reading next"),
            (InspectionBatchClass::Unexplained, None)
        );
        assert_eq!(
            inspection_declaration("Inspection dependency: search found this file"),
            (
                InspectionBatchClass::Dependent,
                Some("search found this file".to_string())
            )
        );
        assert_eq!(
            inspection_declaration("Inspection dependency:   "),
            (InspectionBatchClass::Unexplained, None)
        );
        let (class, reason) =
            inspection_declaration(&format!("Inspection independent: {}", "x".repeat(900)));
        assert_eq!(class, InspectionBatchClass::IndependentSerial);
        assert_eq!(reason.unwrap().len(), 512);
    }

    #[test]
    fn serial_delegation_guard_nudges_on_second_nearby_scan() {
        let mut guard = SerialDelegationGuard::default();

        assert_eq!(guard.hint_for(true), None);
        assert_eq!(guard.hint_for(false), None);
        assert_eq!(guard.hint_for(true), Some(SERIAL_DELEGATION_NUDGE));

        assert_eq!(guard.hint_for(false), None);
        assert_eq!(guard.hint_for(false), None);
        assert_eq!(guard.hint_for(false), None);
        assert_eq!(
            guard.hint_for(true),
            None,
            "a delegation outside the three-turn window starts a new sequence"
        );
    }

    #[test]
    fn single_call_streak_guard_resets_on_batched_or_mutating_turns() {
        let mut guard = SingleCallStreakGuard::default();
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"a.rs"}"#)])
                .is_none()
        );
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"b.rs"}"#)])
                .is_none()
        );
        // A two-call turn is exactly the behavior we want — reset.
        assert!(
            guard
                .hint_for(&[
                    call("read", r#"{"path":"c.rs"}"#),
                    call("read", r#"{"path":"d.rs"}"#),
                ])
                .is_none()
        );
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"e.rs"}"#)])
                .is_none()
        );
        // A mutating turn resets too: edit → build → fix sequencing is legitimate.
        assert!(
            guard
                .hint_for(&[call("edit", r#"{"path":"e.rs"}"#)])
                .is_none()
        );
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"f.rs"}"#)])
                .is_none()
        );
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"g.rs"}"#)])
                .is_none()
        );
        assert!(
            guard
                .hint_for(&[call("read", r#"{"path":"h.rs"}"#)])
                .is_some(),
            "a full new streak after resets must still hint",
        );
    }

    fn stall_observation(
        name: &str,
        args: &str,
        status: crate::output::ToolExecutionStatus,
    ) -> ToolCallObservation {
        ToolCallObservation::new(&call(name, args), status)
    }

    #[test]
    fn task_graph_inspection_cannot_count_as_plan_mutation_or_drafting_progress() {
        let inspection = call("plan_tasks", r#"{"operation":"inspect"}"#);
        assert!(!mutates_plan(&inspection));
        assert!(!planning_tool_makes_progress(&inspection));
        let configure = call(
            "plan_tasks",
            r#"{"operation":"configure","target":"dto","status":"done"}"#,
        );
        assert!(mutates_plan(&configure));
        assert!(planning_tool_makes_progress(&configure));
    }

    #[test]
    fn only_resolving_a_plan_finding_counts_as_progress() {
        let succeeded = crate::output::ToolExecutionStatus::Succeeded;
        let output = ToolOutput::Text("ok".to_string());
        let local = Some(crate::tool::ToolEffectPolicy::LocalState);

        let mut resolve = stall_observation(
            "plan_findings",
            r#"{"operation":"resolve","finding":"race"}"#,
            succeeded,
        );
        resolve.observe_result(&output, local);
        assert!(resolve.makes_progress);

        let mut add = stall_observation(
            "plan_findings",
            r#"{"operation":"add","severity":"major","issue":"race","required_fix":"lock"}"#,
            succeeded,
        );
        add.observe_result(&output, local);
        assert!(!add.makes_progress);
    }

    #[test]
    fn session_title_guard_rejects_then_stops_a_title_only_loop() {
        let mut guard = SessionTitleGuard::new(SessionTitleRunPolicy::ContinuationOrAutomatic);
        let title = call(
            "set_session_title",
            r#"{"title":"Isolate TUI verification","episode_action":"same_topic"}"#,
        );
        let Some(GuardAction::Reject(rejected)) = guard.action_for(std::slice::from_ref(&title))
        else {
            panic!("the first continuation title should be rejected");
        };
        assert_eq!(rejected.len(), 1);
        assert!(matches!(
            guard.action_for(std::slice::from_ref(&title)),
            Some(GuardAction::Stop(_))
        ));
    }

    #[test]
    fn session_title_guard_allows_only_one_title_in_the_initial_batch() {
        let mut guard = SessionTitleGuard::new(SessionTitleRunPolicy::ExplicitHumanTask);
        let first = call(
            "set_session_title",
            r#"{"title":"First","episode_action":"new_topic"}"#,
        );
        let mut second = call(
            "set_session_title",
            r#"{"title":"Second","episode_action":"new_topic"}"#,
        );
        second.id = "call-second".to_string();

        let Some(GuardAction::Reject(rejected)) = guard.action_for(&[first, second]) else {
            panic!("extra title calls should be rejected");
        };

        assert!(rejected.contains_key("call-second"));
    }

    #[test]
    fn failed_substantive_work_closes_the_title_window() {
        let mut guard = SessionTitleGuard::new(SessionTitleRunPolicy::ExplicitHumanTask);
        let failed_read = call("read", r#"{"path":"missing.rs"}"#);
        guard.observe(&[ToolCallObservation::new(
            &failed_read,
            crate::output::ToolExecutionStatus::Failed,
        )]);
        let title = call(
            "set_session_title",
            r#"{"title":"Late title","episode_action":"new_topic"}"#,
        );

        assert!(matches!(
            guard.action_for(&[title]),
            Some(GuardAction::Reject(_))
        ));
    }

    #[test]
    fn bare_continuation_disables_session_title_attempts() {
        assert_eq!(
            SessionTitleRunPolicy::for_human_prompt("continue"),
            SessionTitleRunPolicy::ContinuationOrAutomatic
        );
        assert_eq!(
            SessionTitleRunPolicy::for_human_prompt("fix it properly"),
            SessionTitleRunPolicy::ExplicitHumanTask
        );
    }

    #[test]
    fn implementation_stall_guard_escalates_to_a_terminal_outcome() {
        let mut guard = ImplementationStallGuard::default();
        let mut transitions = Vec::new();
        for turn in 1..=IMPLEMENTATION_STALL_TERMINAL_TURNS {
            let decision = guard.observe_turn(&[stall_observation(
                "read",
                &format!(r#"{{"path":"src/file{turn}.rs"}}"#),
                crate::output::ToolExecutionStatus::Succeeded,
            )]);
            assert!(!decision.made_progress);
            if let Some(transition) = decision.transition {
                transitions.push((turn, transition.phase));
            }
        }
        assert_eq!(
            transitions,
            vec![
                (
                    IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS,
                    ImplementationStallPhase::Nudge,
                ),
                (
                    IMPLEMENTATION_STALL_RECOVERY_TURNS,
                    ImplementationStallPhase::Recovery,
                ),
                (
                    IMPLEMENTATION_STALL_TERMINAL_TURNS,
                    ImplementationStallPhase::Stop,
                ),
            ]
        );
    }

    #[test]
    fn implementation_stall_guard_resets_on_progress_and_rearms_nudges() {
        let mut guard = ImplementationStallGuard::default();
        for turn in 1..IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
            assert!(
                guard
                    .observe_turn(&[stall_observation(
                        "read",
                        &format!(r#"{{"path":"src/a{turn}.rs"}}"#),
                        crate::output::ToolExecutionStatus::Succeeded,
                    )])
                    .transition
                    .is_none()
            );
        }
        let mut progress = stall_observation(
            "edit",
            r#"{"path":"src/a.rs"}"#,
            crate::output::ToolExecutionStatus::Succeeded,
        );
        progress.observe_result(
            &ToolOutput::Edit {
                summary: "edited src/a.rs".to_string(),
                diff: crate::diff::FileDiff {
                    path: "src/a.rs".to_string(),
                    status: crate::diff::DiffStatus::Modified,
                    hunks: Vec::new(),
                    truncated: false,
                    old_size: Some(1),
                    new_size: 2,
                    added_lines: 1,
                    removed_lines: 1,
                    additional_files: Box::default(),
                },
            },
            Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
        );
        let decision = guard.observe_turn(&[progress]);
        assert!(decision.made_progress);
        assert!(decision.transition.is_none());
        assert_eq!(guard.turns_without_progress, 0);
        for turn in 1..=IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
            let transition = guard
                .observe_turn(&[stall_observation(
                    "read",
                    &format!(r#"{{"path":"src/b{turn}.rs"}}"#),
                    crate::output::ToolExecutionStatus::Succeeded,
                )])
                .transition;
            if turn == IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
                assert!(transition.is_some(), "reset must re-arm the first nudge");
            } else {
                assert!(transition.is_none());
            }
        }
    }

    #[test]
    fn implementation_stall_guard_resets_when_background_work_starts() {
        let mut guard = ImplementationStallGuard {
            turns_without_progress: IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS - 1,
            ..ImplementationStallGuard::default()
        };
        let mut observation = stall_observation(
            "bash",
            r#"{"command":"cargo test --locked","run_in_background":true}"#,
            crate::output::ToolExecutionStatus::Started,
        );
        observation.observe_result(
            &ToolOutput::BackgroundTaskStarted {
                task_id: "bg-1".to_string(),
                message: "Started background task bg-1".to_string(),
            },
            Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
        );

        assert!(guard.observe_turn(&[observation]).made_progress);
        assert_eq!(guard.turns_without_progress, 0);
    }

    #[test]
    fn implementation_stall_guard_ignores_failed_mutations() {
        // A *failed* edit is not progress: the repeated-read pathology includes
        // edits the model aborts or that bounce off validation.
        let mut guard = ImplementationStallGuard::default();
        for turn in 1..=IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
            let transition = guard
                .observe_turn(&[stall_observation(
                    "edit",
                    &format!(r#"{{"path":"src/c{turn}.rs"}}"#),
                    crate::output::ToolExecutionStatus::Failed,
                )])
                .transition;
            if turn == IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
                assert!(transition.is_some());
            } else {
                assert!(
                    transition.is_none(),
                    "failed edits must count toward the stall"
                );
            }
        }
    }

    #[test]
    fn implementation_stall_ignores_syntactic_command_variation() {
        let mut guard = ImplementationStallGuard::default();
        let mut stop_turn = None;
        for turn in 0..=IMPLEMENTATION_STALL_TERMINAL_TURNS {
            let mut observation = stall_observation(
                "bash",
                &format!(r#"{{"command":"printf ok # variation {turn}"}}"#),
                crate::output::ToolExecutionStatus::Succeeded,
            );
            observation.observe_result(
                &ToolOutput::Command {
                    rendered: format!("command spelling {turn}"),
                    stdout: format!("tests passed in {turn}.00s\n"),
                    stderr: String::new(),
                    exit_code: Some(0),
                    timed_out: false,
                    truncation: None,
                },
                Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
            );
            let decision = guard.observe_turn(&[observation]);
            if turn == 0 {
                assert!(decision.made_progress, "the first result is new evidence");
            }
            if decision
                .transition
                .is_some_and(|transition| transition.phase == ImplementationStallPhase::Stop)
            {
                stop_turn = Some(turn);
            }
        }
        assert_eq!(stop_turn, Some(IMPLEMENTATION_STALL_TERMINAL_TURNS));
    }

    #[test]
    fn implementation_stall_normalizes_equivalent_terminal_frames() {
        let evidence = |output_chars| {
            semantic_evidence_for_result(
                "terminal",
                &ToolOutput::untrusted_context(
                    "terminal:pty-1",
                    &format!(
                        "ID: pty-1\nSemantic version: 7\nStatus: running\nOutput: {output_chars} chars\nNormalized screen:\nworking"
                    ),
                ),
                Some(crate::tool::ToolEffectPolicy::LocalState),
            )
        };

        assert_eq!(
            evidence(120).map(|evidence| evidence.fingerprint),
            evidence(9_999).map(|evidence| evidence.fingerprint),
        );
    }

    #[test]
    fn implementation_stall_new_diagnostic_resets_but_repeat_does_not() {
        let diagnostic = |text: &str| {
            let mut observation = stall_observation(
                "diagnostics",
                r#"{"path":"src/main.rs"}"#,
                crate::output::ToolExecutionStatus::Succeeded,
            );
            observation.observe_result(
                &ToolOutput::Text(text.to_string()),
                Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
            );
            observation
        };
        let mut guard = ImplementationStallGuard::default();

        assert!(guard.observe_turn(&[diagnostic("error E1")]).made_progress);
        assert!(!guard.observe_turn(&[diagnostic("error E1")]).made_progress);
        assert_eq!(guard.turns_without_progress, 1);
        assert!(guard.observe_turn(&[diagnostic("error E2")]).made_progress);
        assert_eq!(guard.turns_without_progress, 0);
    }

    #[test]
    fn implementation_stall_credits_new_experiments_after_evidence_cache_fills() {
        let experiment = |index| {
            let mut observation = stall_observation(
                "bash",
                r#"{"command":"probe archive format"}"#,
                crate::output::ToolExecutionStatus::Succeeded,
            );
            observation.observe_result(
                &ToolOutput::Command {
                    rendered: String::new(),
                    stdout: format!("archive probe {index}: decoded header offset {index}\n"),
                    stderr: String::new(),
                    exit_code: Some(0),
                    timed_out: false,
                    truncation: None,
                },
                Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
            );
            observation
        };
        let mut guard = ImplementationStallGuard::default();
        let experiments = IMPLEMENTATION_STALL_EVIDENCE_LIMIT * 3;
        for index in 0..experiments {
            let decision = guard.observe_turn(&[experiment(index)]);
            assert!(
                decision.made_progress,
                "novel experiment {index} was discarded"
            );
            assert!(decision.transition.is_none());
            assert_eq!(guard.turns_without_progress, 0);
            assert!(guard.seen_evidence.len() <= IMPLEMENTATION_STALL_EVIDENCE_LIMIT);
            assert_eq!(guard.seen_evidence.len(), guard.evidence_order.len());
        }
        // Cache rollover must not disable repeated-result/A-B loop protection.
        for turn in 1..=IMPLEMENTATION_STALL_TERMINAL_TURNS {
            let decision = guard.observe_turn(&[experiment(experiments - 1 - turn % 2)]);
            assert!(!decision.made_progress);
            assert_eq!(guard.turns_without_progress, turn);
            if turn == IMPLEMENTATION_STALL_TERMINAL_TURNS {
                assert_eq!(
                    decision.transition.unwrap().phase,
                    ImplementationStallPhase::Stop
                );
            }
        }
        guard.reset();
        assert!(guard.seen_evidence.is_empty());
        assert!(guard.evidence_order.is_empty());
        assert!(
            guard
                .observe_turn(&[experiment(experiments - 1)])
                .made_progress
        );
    }

    #[test]
    fn implementation_stall_terminates_cycle_larger_than_recent_cache() {
        let diagnostic = |index| {
            let mut observation = stall_observation(
                "bash",
                r#"{"command":"probe"}"#,
                crate::output::ToolExecutionStatus::Succeeded,
            );
            observation.observe_result(
                &ToolOutput::Command {
                    rendered: String::new(),
                    stdout: format!("probe {index}"),
                    stderr: String::new(),
                    exit_code: Some(0),
                    timed_out: false,
                    truncation: None,
                },
                Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
            );
            observation
        };
        let mut guard = ImplementationStallGuard::default();
        let cycle = (0..IMPLEMENTATION_STALL_EVIDENCE_LIMIT + 1)
            .map(diagnostic)
            .collect::<Vec<_>>();
        for observation in &cycle {
            assert!(
                guard
                    .observe_turn(std::slice::from_ref(observation))
                    .made_progress
            );
        }
        for (index, observation) in cycle
            .iter()
            .cycle()
            .take(IMPLEMENTATION_STALL_TERMINAL_TURNS)
            .enumerate()
        {
            let decision = guard.observe_turn(std::slice::from_ref(observation));
            assert!(!decision.made_progress);
            if index + 1 == IMPLEMENTATION_STALL_TERMINAL_TURNS {
                assert_eq!(
                    decision.transition.unwrap().phase,
                    ImplementationStallPhase::Stop
                );
            }
        }
        guard.reset();
        assert!(guard.turn_history.is_empty());
        assert!(guard.observe_turn(&cycle[..1]).made_progress);

        // A repeated oversized batch must not churn the exact cache either.
        guard.reset();
        assert!(guard.observe_turn(&cycle).made_progress);
        let reversed = cycle.into_iter().rev().collect::<Vec<_>>();
        for _ in 0..IMPLEMENTATION_STALL_TERMINAL_TURNS {
            assert!(!guard.observe_turn(&reversed).made_progress);
        }
        assert_eq!(
            guard.turns_without_progress,
            IMPLEMENTATION_STALL_TERMINAL_TURNS
        );
        assert_eq!(
            guard.turn_history.len(),
            IMPLEMENTATION_STALL_TURN_HISTORY_WORDS
        );
    }

    #[test]
    fn todo_progress_requires_resolution_not_rewording_or_removal() {
        let pending = TodoItem {
            content: "fix the guard".to_string(),
            status: crate::todo::TodoStatus::InProgress,
        };
        let completed = TodoItem {
            status: crate::todo::TodoStatus::Completed,
            ..pending.clone()
        };
        let reworded = TodoItem {
            content: "work on something else".to_string(),
            status: crate::todo::TodoStatus::Completed,
        };

        assert!(todo_resolution_made_progress(
            std::slice::from_ref(&pending),
            &[completed]
        ));
        assert!(!todo_resolution_made_progress(
            std::slice::from_ref(&pending),
            &[reworded]
        ));
        assert!(!todo_resolution_made_progress(
            std::slice::from_ref(&pending),
            &[]
        ));
    }

    #[test]
    fn inspection_guard_trips_on_identical_consecutive_reads() {
        let mut guard = RepeatedInspectionGuard::default();
        let batch = [call("read", r#"{"path":"a.rs"}"#)];
        assert!(guard.action_for(&batch, false).is_none()); // turn 1
        assert!(guard.action_for(&batch, false).is_none()); // turn 2
        assert!(guard.action_for(&batch, false).is_none()); // turn 3
        assert!(is_reject(guard.action_for(&batch, false))); // turn 4 → reject
    }

    #[test]
    fn inspection_guard_allows_one_retry_then_stops_a_second_loop() {
        let mut guard = RepeatedInspectionGuard::default();
        let batch = [call("read", r#"{"path":"a.rs"}"#)];
        for _ in 0..STRUCTURED_READ_REPEAT_TURN_LIMIT {
            assert!(guard.action_for(&batch, false).is_none());
        }
        assert!(is_reject(guard.action_for(&batch, false)));
        assert!(
            guard.action_for(&batch, false).is_none(),
            "the rejected inspection must have a non-terminal escape hatch"
        );
        for _ in 1..STRUCTURED_READ_REPEAT_TURN_LIMIT {
            assert!(guard.action_for(&batch, false).is_none());
        }
        assert!(matches!(
            guard.action_for(&batch, false),
            Some(RepeatedInspectionAction::Stop(_))
        ));
    }

    #[test]
    fn changed_file_version_resets_both_reread_guards() {
        let batch = [call("read", r#"{"path":"a.rs"}"#)];
        let unchanged = ReadTargetVersions::assume_unchanged(&batch);
        let changed = ReadTargetVersions {
            file_targets: unchanged.file_targets.clone(),
            unchanged_targets: HashSet::new(),
            excluded_targets: HashSet::new(),
        };

        let mut inspection = RepeatedInspectionGuard::default();
        for _ in 0..STRUCTURED_READ_REPEAT_TURN_LIMIT {
            assert!(
                inspection
                    .action_for_with_versions(&batch, false, &unchanged)
                    .is_none()
            );
        }
        assert!(
            inspection
                .action_for_with_versions(&batch, false, &changed)
                .is_none(),
            "a changed file is a new inspection, even with identical arguments"
        );

        let mut storm = ReadStormGuard::default();
        for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
            assert!(storm.action_for_with_versions(&batch, &unchanged).is_none());
        }
        assert!(
            storm.action_for_with_versions(&batch, &changed).is_none(),
            "a changed file version must reset the per-path turn count"
        );
        for _ in 1..READ_STORM_TARGET_TURN_LIMIT {
            assert!(storm.action_for_with_versions(&batch, &unchanged).is_none());
        }
        assert!(is_storm_reject(
            storm.action_for_with_versions(&batch, &unchanged)
        ));
    }

    #[test]
    fn file_read_variants_share_repeat_and_path_storm_guards() {
        for (name, arguments) in [
            (
                "read_region",
                r#"{"path":"src/review.rs","start_line":455,"end_line":570}"#,
            ),
            (
                "read_symbol",
                r#"{"path":"src/review.rs","query":"self_review_prompt"}"#,
            ),
            ("bash", r#"{"command":"cat src/review.rs"}"#),
        ] {
            let batch = [call(name, arguments)];
            let mut repeat_guard = RepeatedInspectionGuard::default();
            for _ in 0..STRUCTURED_READ_REPEAT_TURN_LIMIT {
                assert!(repeat_guard.action_for(&batch, false).is_none());
            }
            assert!(is_reject(repeat_guard.action_for(&batch, false)));

            let mut storm_guard = ReadStormGuard::default();
            for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
                assert!(storm_guard.action_for(&batch).is_none());
            }
            assert!(is_storm_reject(storm_guard.action_for(&batch)));
        }

        let redirect = [call(
            "bash",
            r#"{"command":"cat src/review.rs > /tmp/review.rs"}"#,
        )];
        assert!(
            repeated_inspection_signature(&redirect).is_none(),
            "a shell command with redirection must not be classified as a read-only file inspection"
        );
        assert!(read_storm_targets(&redirect).is_empty());
    }

    #[test]
    fn repeated_failure_guard_allows_one_retry_then_rejects_and_stops() {
        let mut guard = RepeatedFailureGuard::default();
        let first = call("bash", r#"{"command":"cargo test --locked"}"#);
        assert!(guard.action_for(std::slice::from_ref(&first)).is_none());
        guard.observe(
            &[ToolCallObservation::new(
                &first,
                crate::output::ToolExecutionStatus::Failed,
            )],
            false,
        );

        let retry = call("bash", r#"{"command":"cargo test --locked"}"#);
        assert!(
            guard.action_for(std::slice::from_ref(&retry)).is_none(),
            "one identical retry may recover from a transient failure"
        );
        guard.observe(
            &[ToolCallObservation::new(
                &retry,
                crate::output::ToolExecutionStatus::Failed,
            )],
            false,
        );

        let rejected = call("bash", r#"{"command":"cargo test --locked"}"#);
        assert!(is_failure_reject(
            guard.action_for(std::slice::from_ref(&rejected))
        ));
        guard.observe(
            &[ToolCallObservation::new(
                &rejected,
                crate::output::ToolExecutionStatus::Failed,
            )],
            false,
        );

        let ignored = call("bash", r#"{"command":"cargo test --locked"}"#);
        assert!(matches!(
            guard.action_for(&[ignored]),
            Some(RepeatedFailureAction::Stop(_))
        ));
    }

    #[test]
    fn repeated_failure_guard_does_not_treat_failed_mutation_as_progress() {
        let mut guard = RepeatedFailureGuard::default();
        for _ in 0..REPEATED_FAILED_CALL_LIMIT {
            let edit = call(
                "edit",
                r#"{"path":"a.rs","old_string":"missing","new_string":"fixed"}"#,
            );
            assert!(guard.action_for(std::slice::from_ref(&edit)).is_none());
            guard.observe(
                &[ToolCallObservation::new(
                    &edit,
                    crate::output::ToolExecutionStatus::Failed,
                )],
                false,
            );
        }
        let repeated = call(
            "edit",
            r#"{"path":"a.rs","old_string":"missing","new_string":"fixed"}"#,
        );
        assert!(is_failure_reject(
            guard.action_for(std::slice::from_ref(&repeated))
        ));
    }

    #[test]
    fn inspection_guard_trips_on_alternating_read_and_git() {
        // The model alternated `read` and `git status` as separate
        // turns, so the old last-signature-only guard reset every turn and never
        // fired. The recent-window makes the cycle trip.
        let mut guard = RepeatedInspectionGuard::default();
        let read = [call("read", r#"{"path":"parser.rs","offset":220}"#)];
        let git = [call("git", r#"{"op":"status"}"#)];
        assert!(guard.action_for(&read, false).is_none()); // t1 read (new)
        assert!(guard.action_for(&git, false).is_none()); // t2 git (new)
        assert!(guard.action_for(&read, false).is_none()); // t3 read (repeat) turns=2
        assert!(is_reject(guard.action_for(&git, false))); // t4 git (repeat) turns=3
    }

    #[test]
    fn inspection_guard_ignores_distinct_exploration() {
        // Reading a fresh file each turn is legitimate research, not a loop.
        let mut guard = RepeatedInspectionGuard::default();
        for path in ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs", "g.rs"] {
            let batch = [call("read", &format!(r#"{{"path":"{path}"}}"#))];
            assert!(
                guard.action_for(&batch, false).is_none(),
                "distinct reads must not trip: {path}"
            );
        }
    }

    #[test]
    fn inspection_guard_resets_after_a_mutation_turn() {
        let mut guard = RepeatedInspectionGuard::default();
        let read = [call("read", r#"{"path":"a.rs"}"#)];
        let edit = [call(
            "edit",
            r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
        )];
        guard.action_for(&read, false);
        guard.action_for(&read, false);
        guard.action_for(&read, false);
        // A mutation (non-inspection) turn is progress → the guard resets.
        assert!(guard.action_for(&edit, false).is_none());
        assert!(guard.action_for(&read, false).is_none());
        assert!(guard.action_for(&read, false).is_none());
        assert!(guard.action_for(&read, false).is_none());
        assert!(is_reject(guard.action_for(&read, false)));
    }

    #[test]
    fn read_storm_guard_trips_across_mixed_review_turns() {
        let mut guard = ReadStormGuard::default();
        for turn in 0..READ_STORM_TARGET_TURN_LIMIT {
            let calls = [
                call(
                    "read",
                    &format!(r#"{{"path":"src/tool/agent.rs","offset":{}}}"#, 300 + turn),
                ),
                call("agent", r#"{"agent":"review","prompt":"check"}"#),
            ];
            assert!(
                guard.action_for(&calls).is_none(),
                "turn {turn} should stay below the storm limit"
            );
        }

        let rejected =
            guard.action_for(&[call("read", r#"{"path":"src/tool/agent.rs","offset":480}"#)]);
        assert!(
            is_storm_reject(rejected),
            "same-path shifted reads should trip even when earlier turns included agent calls"
        );
    }

    #[test]
    fn read_storm_guard_counts_file_scoped_grep_as_the_same_target() {
        let path = "src/storage/workspace_locks.rs";
        let turns = [
            call("read", &format!(r#"{{"path":"{path}"}}"#)),
            call(
                "grep",
                &format!(r#"{{"path":"{path}","pattern":"fn refresh"}}"#),
            ),
            call(
                "grep",
                &format!(r#"{{"path":"{path}","pattern":"safety_margin"}}"#),
            ),
        ];
        let mut guard = ReadStormGuard::default();
        for tool_call in turns {
            assert!(guard.action_for(&[tool_call]).is_none());
        }

        let rejected = guard.action_for(&[call(
            "read_region",
            &format!(r#"{{"path":"{path}","start_line":405,"end_line":495}}"#),
        )]);
        assert!(
            is_storm_reject(rejected),
            "session 78 alternated reads and file-scoped greps to evade the per-path guard"
        );
    }

    #[test]
    fn read_storm_guard_ignores_excluded_search_targets() {
        let grep = call("grep", r#"{"path":"src","pattern":"workspace_lock"}"#);
        let target = read_storm_target(&grep).expect("grep path should have a target");
        let versions = ReadTargetVersions {
            excluded_targets: HashSet::from([target]),
            ..Default::default()
        };
        let mut guard = ReadStormGuard::default();

        for _ in 0..READ_STORM_TARGET_TURN_LIMIT + 2 {
            assert!(
                guard
                    .action_for_with_versions(std::slice::from_ref(&grep), &versions)
                    .is_none(),
                "directory-wide searches must remain available"
            );
        }
    }

    #[test]
    fn read_storm_guard_allows_redirect_before_returning_to_target() {
        let target = call("read_region", r#"{"path":"src/tui/run/event_loop.rs"}"#);
        let redirect = call(
            "symbol_search",
            r#"{"path":"src/tui/run/event_loop.rs","query":"RuntimeEventDrainDeps"}"#,
        );
        let mut guard = ReadStormGuard::default();

        for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
            assert!(guard.action_for(std::slice::from_ref(&target)).is_none());
        }
        assert!(is_storm_reject(
            guard.action_for(std::slice::from_ref(&target))
        ));
        assert!(guard.action_for(&[redirect]).is_none());
        assert!(
            guard.action_for(&[target]).is_none(),
            "following the redirect must clear the rejection strike"
        );
    }

    #[test]
    fn read_storm_guard_allows_one_retry_then_stops_a_second_loop() {
        let target = call("read", r#"{"path":"src/tool/agent.rs"}"#);
        let mut guard = ReadStormGuard::default();

        for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
            assert!(guard.action_for(std::slice::from_ref(&target)).is_none());
        }
        assert!(is_storm_reject(
            guard.action_for(std::slice::from_ref(&target))
        ));
        assert!(
            guard.action_for(std::slice::from_ref(&target)).is_none(),
            "an explicit retry must restart the target budget instead of stopping the run"
        );
        for _ in 1..READ_STORM_TARGET_TURN_LIMIT {
            assert!(guard.action_for(std::slice::from_ref(&target)).is_none());
        }
        assert!(matches!(
            guard.action_for(&[target]),
            Some(ReadStormAction::Stop(_))
        ));
    }

    #[test]
    fn read_storm_guard_decays_when_path_is_not_seen() {
        let mut guard = ReadStormGuard::default();
        for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
            assert!(
                guard
                    .action_for(&[call("read", r#"{"path":"src/tool/agent.rs"}"#)])
                    .is_none()
            );
        }
        for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
            assert!(
                guard
                    .action_for(&[call("read", r#"{"path":"src/other.rs"}"#)])
                    .is_none()
            );
        }
        assert!(
            guard
                .action_for(&[call("read", r#"{"path":"src/tool/agent.rs"}"#)])
                .is_none(),
            "a path that has not been seen for several turns should decay instead of tripping"
        );
    }

    #[test]
    fn read_storm_rejection_only_blocks_the_stormed_target() {
        let stormed = HashSet::from(["read src/tool/agent.rs".to_string()]);
        let rejections = ToolRejections {
            read_storm: Some(stormed),
            ..Default::default()
        };

        // The stormed file is blocked, and the message names that file.
        let blocked = rejections
            .message_for(&call(
                "read",
                r#"{"path":"src/tool/agent.rs","offset":480}"#,
            ))
            .expect("stormed target should be rejected");
        assert!(blocked.contains("src/tool/agent.rs"), "message: {blocked}");
        assert!(blocked.contains("symbol_search"), "message: {blocked}");
        assert!(blocked.contains("read_symbol"), "message: {blocked}");
        assert!(
            blocked.contains("RuntimeEventDrainDeps"),
            "message should include a concrete navigation example: {blocked}"
        );

        // A sibling read of a *different* file in the same batch passes through
        // instead of inheriting the stormed file's message.
        assert_eq!(
            rejections.message_for(&call("read", r#"{"path":"src/other.rs"}"#)),
            None
        );
        // Non-read tools and non-diff git ops are never storm-limited.
        assert_eq!(
            rejections.message_for(&call("git", r#"{"op":"status"}"#)),
            None
        );
        assert_eq!(rejections.message_for(&call("plan_findings", "{}")), None);
        assert_eq!(
            rejections.message_for(&call("agent", r#"{"agent":"review","prompt":"x"}"#)),
            None
        );
    }

    #[test]
    fn mutation_paths_reads_single_write_path() {
        let paths = mutation_paths(&call("write", r#"{"path":"src/lib.rs","content":"x"}"#));
        assert_eq!(paths, vec!["src/lib.rs"]);
    }

    #[test]
    fn bash_keeps_inspection_output_but_compacts_builds() {
        // Inspection commands whose stdout is the evidence: keep it whole even
        // when it is huge.
        for command in [
            "git status --porcelain",
            "git diff --stat",
            "git show HEAD",
            "git log --oneline -5",
            "cargo test --locked",
            "python3 - <<'PY'\nprint(1)\nPY",
            "sqlite3 db.sqlite \"SELECT 1\"",
            "jq '.foo' file.json",
            "grep needle src",
        ] {
            assert!(
                bash_command_should_keep_output(command),
                "should keep output for: {command}"
            );
        }

        // Build noise and non-inspection git ops carry no keep-whole override:
        // they stay verbatim while small and are excerpted only above the
        // size threshold.
        for command in [
            "cargo build",
            "git commit -m wip",
            "git push",
            "npm run build",
        ] {
            assert!(
                !bash_command_should_keep_output(command),
                "no keep-whole override expected for: {command}"
            );
        }
    }

    fn command_output(truncation: Option<crate::tool::OutputTruncationContext>) -> ToolOutput {
        ToolOutput::Command {
            rendered: String::new(),
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            truncation,
        }
    }

    /// `rustc --version` was stubbed to "output compacted" and
    /// the model spent eight turns smuggling the version string through xxd,
    /// /tmp, and a scratch file. Small successful output must reach the model
    /// verbatim no matter what the command was.
    #[test]
    fn small_successful_command_output_stays_verbatim() {
        let rendered = "rustc 1.96.1 (31fca3adb 2026-06-26)\n\n[Command summary]\ncommand: rustc --version\nexit_code: 0\n";
        let compacted = compact_successful_command_model_content(
            &call("bash", r#"{"command":"rustc --version"}"#),
            &command_output(None),
            rendered,
            true,
        );
        assert_eq!(compacted, None, "small output must never be stubbed");

        // Small build output too — no command-name amputation.
        let compacted = compact_successful_command_model_content(
            &call("bash", r#"{"command":"cargo build"}"#),
            &command_output(None),
            rendered,
            true,
        );
        assert_eq!(compacted, None);
    }

    #[test]
    fn huge_successful_command_output_is_excerpted_head_and_tail() {
        let mut body = String::new();
        for line_number in 0..2_000 {
            body.push_str(&format!("build log line {line_number}\n"));
        }
        let rendered = format!(
            "{body}\n[Command summary]\ncommand: cargo build\nexit_code: 0\nlast_output:\nbuild log line 1999"
        );
        let compacted = compact_successful_command_model_content(
            &call("bash", r#"{"command":"cargo build"}"#),
            &command_output(None),
            &rendered,
            true,
        )
        .expect("output above the size threshold is excerpted");

        assert!(compacted.starts_with("build log line 0"), "{compacted}");
        assert!(compacted.contains("output chars elided"), "{compacted}");
        assert!(compacted.contains("build log line 1999"), "{compacted}");
        assert!(
            compacted.contains("[Command summary]"),
            "summary footer must survive verbatim: {compacted}"
        );
        assert!(
            !compacted.contains("transcript card"),
            "must never point the model at a UI-only surface: {compacted}"
        );
        assert!(
            compacted.chars().count() < rendered.chars().count() / 2,
            "excerpting should reclaim most of the output"
        );

        // The keep-whole override still protects huge inspection payloads.
        let kept = compact_successful_command_model_content(
            &call("bash", r#"{"command":"grep -r needle src"}"#),
            &command_output(None),
            &rendered,
            true,
        );
        assert_eq!(
            kept, None,
            "inspection output is kept whole regardless of size"
        );
    }

    /// Harness for the watcher tests: a runner whose provider future never
    /// resolves, plus one tracked run parked on it forever with its own,
    /// never-cancelled token (standing in for a detached subagent whose token
    /// is not a child of the parent run's).
    async fn parked_subagent_run() -> (
        crate::tool::SubagentRunner,
        Arc<crate::subagent::SubagentRegistry>,
        String,
    ) {
        let factory: crate::tool::SubagentProviderFactory =
            Arc::new(|_agent, _chain| Box::pin(std::future::pending()));
        let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
        let runner = crate::tool::SubagentRunner::new(
            factory,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            crate::tool::ReadTracker::new(),
            Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
            subagents.clone(),
            std::env::temp_dir(),
        );
        tokio::spawn({
            let runner = runner.clone();
            async move {
                runner
                    .run_self_review(
                        "self-review-test",
                        "instructions",
                        "wait",
                        Arc::new(ToolRegistry::new()),
                        CancellationToken::new(),
                        crate::tool::SelfReviewRunOptions::default(),
                    )
                    .await
            }
        });
        // One yield lets the spawned run register itself and park on the
        // never-resolving provider future.
        tokio::task::yield_now().await;
        let subtask_id = subagents
            .list()
            .into_iter()
            .next()
            .expect("run should be registered")
            .id;
        (runner, subagents, subtask_id.to_string())
    }

    #[tokio::test]
    async fn cancel_watcher_drop_sweeps_subagents_when_cancel_races_run_exit() {
        // Regression: the parent run can observe cancellation and exit before
        // the watcher task is ever scheduled. Dropping the watcher used to
        // just abort that task, silently skipping the sweep — a subagent whose
        // token is not a child of the parent's then kept running forever after
        // "Run interrupted".
        let (runner, subagents, subtask_id) = parked_subagent_run().await;

        let token = CancellationToken::new();
        let watcher = SubagentCancelWatcher::spawn(Some(runner), token.clone());
        // No await between spawn, cancel, and drop: on the current-thread test
        // runtime the watcher task cannot have been polled, so only the Drop
        // sweep can stop the parked run.
        token.cancel();
        drop(watcher);

        assert_eq!(
            subagents
                .snapshot(&subtask_id)
                .expect("run should be registered")
                .status,
            crate::subagent::SubagentStatus::Cancelled,
            "dropping a cancelled watcher must sweep running subagents"
        );
    }

    #[tokio::test]
    async fn foreground_interrupt_leaves_detached_subagents_running() {
        let (runner, subagents, subtask_id) = parked_subagent_run().await;

        let cancellation = RunCancellation::split();
        let watcher = SubagentCancelWatcher::spawn(
            Some(runner.clone()),
            cancellation.detached_subagents_token(),
        );
        cancellation.interrupt_foreground();
        drop(watcher);

        assert_eq!(
            subagents
                .snapshot(&subtask_id)
                .expect("run should be registered")
                .status,
            crate::subagent::SubagentStatus::Running,
            "a foreground-only interrupt must not stop detached subagents"
        );
        runner.cancel_all_running();
    }

    #[test]
    fn split_cancellation_interrupts_only_foreground_channel() {
        let cancellation = RunCancellation::split();

        cancellation.interrupt_foreground();

        assert_eq!(
            (
                cancellation.foreground_token().is_cancelled(),
                cancellation.detached_subagents_token().is_cancelled(),
            ),
            (true, false)
        );
    }

    #[test]
    fn auto_background_resolver_honors_complete_bash_arguments() {
        let eligible = |arguments: &str, enabled: bool, verification_active: bool| {
            !resolve_auto_background_verification_calls(
                &[ToolCall {
                    id: "call-1".to_string(),
                    name: "bash".to_string(),
                    arguments: arguments.to_string(),
                }],
                enabled,
                verification_active,
            )
            .is_empty()
        };

        for arguments in [
            r#"{"command":"cargo test --locked","run_in_background":true}"#,
            r#"{"command":"cargo test --locked","run_in_background":false}"#,
            r#"{"command":"cargo test --locked","escape_sandbox":true}"#,
            r#"{"command":"cargo test --locked","interactive":true}"#,
            r#"{"command":"cargo test --locked","parallel":true}"#,
            r#"{"command":"cargo test --locked","run_in_background":true,"escape_sandbox":true}"#,
            r#"{"command":"cargo check --locked"}"#,
            r#"{"command":"cargo test && echo done"}"#,
            r#"{"command":"cargo test $(touch .pwned)"}"#,
            r#"{"command":"time -o timings cargo test"}"#,
        ] {
            assert!(!eligible(arguments, true, false), "{arguments}");
        }

        for arguments in [
            r#"{"command":"cargo test --locked"}"#,
            r#"{"command":"time env RUST_BACKTRACE=1 cargo test --locked"}"#,
            r#"{"command":"cargo clippy --all-targets --all-features -- -D warnings","parallel":false}"#,
            r#"{"command":"cargo build --release --locked","escape_sandbox":false}"#,
        ] {
            assert!(eligible(arguments, true, false), "{arguments}");
        }
        assert!(!eligible(
            r#"{"command":"cargo test --locked"}"#,
            false,
            false
        ));
        assert!(!eligible(
            r#"{"command":"cargo test --locked"}"#,
            true,
            true
        ));
    }

    #[tokio::test]
    async fn only_resolver_selected_calls_are_rewritten_and_labelled() {
        let calls = [
            ToolCall {
                id: "auto".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
            },
            ToolCall {
                id: "foreground".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test --locked","run_in_background":false}"#
                    .to_string(),
            },
            ToolCall {
                id: "explicit-background".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test --locked","run_in_background":true}"#
                    .to_string(),
            },
        ];
        let selected = resolve_auto_background_verification_calls(&calls, true, false);
        assert_eq!(selected, HashSet::from(["auto".to_string()]));

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(BackgroundModeProbeTool));
        let registry = Arc::new(registry);
        let mut results = Vec::new();
        for call in calls {
            let (_, output, status) = Agent::execute_single_tool_call(
                ToolCallEnv {
                    background_wakes: None,
                    tool_registry: registry.clone(),
                    tool_rejections: ToolRejections {
                        auto_background: selected.clone(),
                        ..ToolRejections::default()
                    },
                    sink: Arc::new(crate::output::StdoutSink),
                    cancellation_token: CancellationToken::new(),
                    hooks: Arc::new(crate::hooks::HookEngine::disabled()),
                    tool_origin: None,
                    max_tool_duration: None,
                    remaining_billed_tokens: None,
                    timing: std::sync::Arc::new(crate::timing::TimingLedger::system(
                        crate::timing::TimingPolicy::ActiveCompute,
                    )),
                },
                call,
                false,
            )
            .await;
            results.push((output, status));
        }

        assert!(matches!(
            &results[0],
            (ToolOutput::BackgroundTaskStarted { message, .. }, crate::output::ToolExecutionStatus::Started)
                if message.starts_with("Auto-promoted known slow verification")
        ));
        assert!(matches!(
            &results[1],
            (ToolOutput::Text(message), crate::output::ToolExecutionStatus::Succeeded)
                if message == "foreground"
        ));
        assert!(matches!(
            &results[2],
            (ToolOutput::BackgroundTaskStarted { message, .. }, crate::output::ToolExecutionStatus::Started)
                if !message.contains("Auto-promoted")
        ));
    }
}
