use super::*;

impl Agent {
    pub(crate) fn can_retry_last_turn(&self) -> bool {
        self.last_retryable_turn
    }

    /// A tool result without a following answer is already part of the
    /// conversation. Ignore named environment notes, including on resume.
    pub(super) fn awaiting_tool_reply(&self) -> bool {
        self.messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ChatCompletionRequestMessage::Tool(_) => Some(true),
                ChatCompletionRequestMessage::Assistant(_) => Some(false),
                message if is_human_user_message(message) => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Arm a new attempt of the latest human turn without adding the user
    /// prompt to context a second time.
    ///
    /// # Errors
    ///
    /// Returns an error when this context has no human turn to retry.
    pub(crate) async fn begin_retry_last_turn(&mut self) -> Result<()> {
        if !self.last_retryable_turn {
            bail!("No user turn is available to retry in this conversation.");
        }
        if let Some(bus) = &self.peer_bus {
            bus.begin_turn(crate::peer::TurnOrigin::Human);
        }
        self.begin_verification_observation_window();
        self.set_planning_advisory(None);
        self.retry_completion_task();
        if self.awaiting_tool_reply() {
            self.completion.reply_only_retry = true;
            self.push_harness_note(
                "Recover the answer from the recorded tool results. No tools are available on this retry. Report what actually succeeded, any failures, and any remaining work. Do not repeat the actions.",
            );
            // Nothing can be asked for again without tools: keep the denials.
            return Ok(());
        }
        self.forget_permission_denials();
        self.arm_self_review_for_coding_task("retry the latest user request")
            .await;
        self.push_harness_note(
            "Retry the latest human turn. The previous attempt was unsuccessful or unsatisfactory. Keep the original user request as the source of truth, continue from the current workspace and evidence, avoid repeating completed work, and produce a fresh final answer.",
        );
        Ok(())
    }

    /// Reset the per-conversation transient state shared by [`Self::clear`],
    /// [`Self::implement_plan_from_with_context`], and [`Self::review_pending_changes`].
    ///
    /// Deliberately does **not** touch `messages` (each caller installs its own
    /// system/user messages), the read tracker, the todo store, the session
    /// usage meter, or the cumulative compaction ledger — those are owned by
    /// the durable session and reset selectively by the new-session path.
    fn reset_transient_state(&mut self) {
        self.last_background_status_report = None;
        self.delivered_background_wake = None;
        self.volatile_terminal_context = None;
        self.pending_peer_delivery_receipts.clear();
        self.advisories.subagent_status_advisory.clear();
        self.tool_context_details.clear();
        self.read_evidence.inspection_events.clear();
        self.read_evidence.mention_read_evidence.clear();
        self.read_evidence.delegated_read_evidence.clear();
        self.read_evidence.delegated_overlap_advised.clear();
        self.context_controls.clear();
        self.summary_sources.clear();
        self.native_source_response_bindings.clear();
        self.summary_source_stable_ids.clear();
        self.pending_context_rewrite = PendingContextRewrite::default();
        self.completion = CompletionGuardState::default();
        self.finalization = FinalizationState::default();
        self.verification.pending_verification_bindings.clear();
        self.verification.suppressed_verification_calls.clear();
        self.begin_verification_observation_window();
        self.caches.last_prompt_estimate = None;
        self.caches.last_sent_prompt_estimate = None;
        self.caches.last_perf_report = None;
        self.caches.previous_request_body = None;
        self.rebuild_project_system_context();
    }

    /// Reset every field owned by one durable session.
    ///
    /// `/start`, `/review`, and focused workflows deliberately use
    /// [`Self::reset_for_hard_boundary`] instead: they replace the working
    /// context inside the same durable session and must preserve accumulated
    /// verification and review evidence.
    pub(crate) async fn reset_for_new_session(&mut self) {
        #[cfg(unix)]
        self.clear_active_checkpoint();
        self.goal.detach().await;
        // A dropped run may not have reached its normal schema cleanup.
        self.set_run_tool_schema(None);
        // Episode hard boundary: must run before the message buffer is
        // replaced, or the active span's end could never be resolved.
        self.close_active_episode_for_hard_boundary();
        self.reset_context_messages(self.system_message_for_mode(self.mode));
        self.next_message_id = 1;
        self.read_tracker.clear().await;
        if let Some(store) = &self.todo_store {
            store.lock().await.clear();
        }
        // Memory recall dedup resets only here (`/new`, `/clear`) — the
        // transient-state reset below also runs for `/start`/`/review`, which
        // continue the same conversation and must keep the dedup set.
        if let Some(memory) = &self.memory {
            memory.clear_recalled();
        }
        self.reset_transient_state();
        self.compaction_events.clear();
        self.verification = VerificationState::default();
        self.self_review.reset_for_new_session();
        self.self_review_runs.clear();
        self.usage = SessionUsage::default();
        self.tool_call_identities.clear();
        self.native_replay.clear();
        // Loaded skill bodies are gone with the conversation; start fresh.
        self.loaded_skills.clear();
    }

    /// Clear the current durable conversation and all of its owned evidence.
    pub async fn clear(&mut self) {
        self.pending_session_rotation_snapshot = None;
        self.reset_for_new_session().await;
    }

    /// Clear the live conversation while retaining its durable ledgers for the
    /// outgoing session flush performed by the TUI.
    pub(crate) async fn clear_for_session_rotation(&mut self) {
        let snapshot = SessionRotationSnapshot {
            context: self.context_message_snapshot(),
            context_controls: self.context_controls.clone(),
            context_sources: self.summary_sources.clone(),
            context_source_stable_ids: self.summary_source_stable_ids.clone(),
            native_replay: self.native_replay_snapshot(),
            tool_call_identities: self.tool_call_identity_snapshot(),
            compaction_events: std::mem::take(&mut self.compaction_events),
            verification_runs: std::mem::take(&mut self.verification.verification_runs),
            self_review_runs: std::mem::take(&mut self.self_review_runs),
        };
        self.reset_for_new_session().await;
        self.pending_session_rotation_snapshot = Some(snapshot);
    }

    pub(crate) fn take_pending_session_rotation_snapshot(
        &mut self,
    ) -> Option<SessionRotationSnapshot> {
        self.pending_session_rotation_snapshot.take()
    }

    pub(crate) fn tool_call_identity_snapshot(&self) -> Vec<crate::provider::ToolCallIdentity> {
        self.tool_call_identities.snapshot()
    }

    pub(crate) fn native_replay_snapshot(&self) -> NativeReplaySnapshot {
        NativeReplaySnapshot {
            pending_issue: self.pending_issue(),
            records: self.native_replay.snapshot(),
            live_bindings: self.native_response_bindings.clone(),
            source_bindings: self.native_source_response_bindings.clone(),
        }
    }

    pub(crate) fn restore_native_replay(&mut self, snapshot: &NativeReplaySnapshot) -> Result<()> {
        snapshot.validate(&self.messages, &self.message_ids, &self.summary_sources)?;
        self.native_replay.restore(&snapshot.records)?;
        self.native_response_bindings = snapshot.live_bindings.clone();
        self.native_source_response_bindings = snapshot.source_bindings.clone();
        self.provider
            .set_native_replay_store(self.native_replay.clone());
        Ok(())
    }

    pub(crate) fn restore_tool_call_identities(
        &mut self,
        records: &[crate::provider::ToolCallIdentity],
    ) {
        self.tool_call_identities.restore(records);
        self.provider
            .set_tool_call_identity_store(self.tool_call_identities.clone());
    }

    #[cfg(test)]
    pub async fn restore_text_history(&mut self, messages: &[(String, String)]) -> Result<()> {
        self.restore_text_history_inner(messages).await;
        Ok(())
    }

    pub(crate) async fn restore_persisted_text_history(&mut self, messages: &[(String, String)]) {
        self.restore_text_history_inner(messages).await;
    }

    async fn restore_text_history_inner(&mut self, messages: &[(String, String)]) {
        self.clear().await;
        for (role, content) in messages {
            match role.as_str() {
                "user" => {
                    self.push_user_message_raw(content);
                    self.last_retryable_turn = true;
                }
                "assistant" => {
                    self.push_message(assistant_text_message(content));
                }
                other => {
                    tracing::warn!(
                        role = other,
                        "restore_text_history: dropping message with unsupported role"
                    );
                }
            }
        }
        self.rebuild_recalled_memory_from_messages();
    }

    #[cfg(test)]
    pub fn context_messages(&self) -> &[ChatCompletionRequestMessage] {
        &self.messages
    }

    #[cfg(test)]
    pub async fn restore_context_messages(
        &mut self,
        messages: Vec<ChatCompletionRequestMessage>,
    ) -> Result<()> {
        self.restore_context_messages_with_ids_inner_async(messages, Vec::new())
            .await;
        Ok(())
    }

    async fn restore_context_messages_with_ids_inner_async(
        &mut self,
        messages: Vec<ChatCompletionRequestMessage>,
        ids: Vec<String>,
    ) {
        self.clear().await;
        if messages.is_empty() {
            return;
        }
        self.restore_context_messages_with_ids_inner(messages, ids);
        self.restore_recall_pages();
        self.scoped_steering.reset();
        for message in &self.messages {
            if is_scoped_steering_message(message)
                && let Some(text) = try_message_content_string(message)
            {
                self.scoped_steering.restore_rendered_update(&text);
            }
        }
        self.normalize_project_state_cache_strategy(ProjectStateNormalization::RestoredHistory);
        // Append-only providers normally keep the saved prefix in this folder.
        // An in-flight split checkpoint carries a temporary persona and tool
        // inventory. Neither is valid for an ordinary continuation.
        if let Some(ChatCompletionRequestMessage::System(system)) = self.messages.first()
            && system.name.is_none()
            && let async_openai::types::chat::ChatCompletionRequestSystemMessageContent::Text(text) =
                &system.content
            && text.starts_with(initial_split_prompt())
        {
            self.refresh_system_context_message();
        }
        self.rebuild_recalled_memory_from_messages();
    }

    #[cfg(test)]
    pub(crate) async fn restore_context_messages_with_ids(
        &mut self,
        messages: Vec<ChatCompletionRequestMessage>,
        ids: Vec<String>,
    ) -> Result<()> {
        self.restore_context_messages_with_ids_inner_async(messages, ids)
            .await;
        Ok(())
    }

    pub(crate) async fn restore_persisted_context_messages_with_ids(
        &mut self,
        messages: Vec<ChatCompletionRequestMessage>,
        ids: Vec<String>,
    ) {
        self.restore_context_messages_with_ids_inner_async(messages, ids)
            .await;
    }

    pub fn restore_usage_totals(
        &mut self,
        prompt_tokens: u64,
        completion_tokens: u64,
        cost_micros: Option<u64>,
        no_cache_cost_micros: Option<u64>,
        input_cache: Option<InputCacheUsage>,
    ) {
        self.usage.restore(
            prompt_tokens,
            completion_tokens,
            cost_micros,
            no_cache_cost_micros,
            input_cache,
        );
    }

    pub(crate) fn restore_usage_turns(&mut self, turns: Vec<UsageTurn>) {
        self.usage.restore_turns(turns);
    }

    pub fn usage_totals(&self) -> UsageTotals {
        self.usage.totals()
    }

    /// Prompt-cache savings, known only when every turn was priced.
    pub(crate) fn session_savings_micros(&self) -> Option<u64> {
        self.usage.session_savings_micros()
    }

    pub(crate) fn session_budget_usage(&self) -> crate::run_budget::SessionBudgetUsage {
        let time = self.session_time_reading();
        crate::run_budget::SessionBudgetUsage {
            exact_billed_tokens: self.usage.exact_session_billed_tokens(),
            billed_token_limit: self.budget.max_session_billed_tokens,
            turns: self.usage.session_turn_count(),
            turn_limit: self.budget.max_session_turns,
            output_chars: self.usage.session_output_chars(),
            output_char_limit: self.budget.max_session_output_chars,
            active_run_ms: time.used_ms,
            active_compute_ms: time.active_compute_ms,
            waiting_ms: time.waiting_ms,
            timing_policy: time.policy,
            active_limit_seconds: self.budget.max_session_active_seconds,
            exact_cost_micros: self.usage.exact_session_cost_micros(),
            cost_limit_micros: self.budget.max_session_cost_micros,
            billed_token_alert: self.budget.alert_session_billed_tokens,
            turn_alert: self.budget.alert_session_turns,
            active_alert_seconds: self.budget.alert_session_active_seconds,
            cost_alert_micros: self.budget.alert_session_cost_micros,
        }
    }

    pub(crate) fn shared_usage_turns(&self) -> std::sync::Arc<Vec<UsageTurn>> {
        self.usage.usage_turns.clone()
    }

    pub(crate) fn usage_turns(&self) -> &[UsageTurn] {
        &self.usage.usage_turns
    }

    pub(super) fn absorb_usage_totals(&mut self, totals: UsageTotals) {
        self.usage.absorb_totals(totals);
    }

    pub(super) fn absorb_usage_turns(&mut self, turns: &[UsageTurn]) {
        self.usage.absorb_turns(turns);
    }

    /// Opt a parent run into durable intent and settlement around external effects.
    pub(crate) fn enable_mutation_checkpoints(
        &mut self,
        transcript: impl Fn() -> Vec<crate::protocol::TranscriptItem> + Send + Sync + 'static,
    ) {
        self.mutation_transcript = Some(Box::new(transcript));
    }

    pub(crate) fn enable_session_checkpoints(&mut self, storage: crate::storage::Storage) {
        self.session_storage = Some(storage);
    }

    pub(crate) fn set_execution_lane(&mut self, lane: ExecutionLane) {
        if self.execution_lane != lane {
            #[cfg(unix)]
            self.clear_active_checkpoint();
            self.execution_lane = lane;
            self.caches.previous_request_body = None;
        }
    }

    pub(super) fn session_input_cache(&self) -> Option<InputCacheUsage> {
        self.usage.input_cache()
    }

    pub fn set_todo_store(&mut self, todo_store: SharedTodoStore) {
        self.todo_store = Some(todo_store);
    }

    pub fn set_background_tasks(&mut self, background_tasks: Arc<BackgroundTaskRegistry>) {
        self.background_tasks = background_tasks;
        self.last_background_status_report = None;
        self.delivered_background_wake = None;
    }

    pub(crate) fn set_terminals(&mut self, terminals: Arc<crate::terminal::TerminalRegistry>) {
        self.terminals = terminals;
        self.volatile_terminal_context = None;
    }

    pub(crate) fn set_background_wakes(
        &mut self,
        background_wakes: Arc<crate::background_wake::BackgroundWakeCoordinator>,
    ) {
        self.background_wakes = Some(background_wakes);
    }

    /// Wire the inter-agent communication bus (peers P2). `None` (the default)
    /// disables peer-message injection — evals and tests never see it.
    pub fn set_peer_bus(&mut self, peer_bus: Arc<crate::peer::PeerBus>) {
        self.peer_bus = Some(peer_bus);
    }

    /// Wire persistent memory after construction — the builder mirror
    /// for test agents assembled with `Agent::new` (TUI/headless use `.memory()`).
    #[cfg(test)]
    pub(crate) fn set_memory(&mut self, memory: Arc<crate::memory::MemoryService>) {
        self.memory = Some(memory);
    }

    pub async fn background_tasks_report(&self) -> String {
        let (background, terminals) =
            tokio::join!(self.background_tasks.list(), self.terminals.list());
        let mut report = crate::background::format_task_list(&background);
        if !terminals.is_empty() {
            report.push_str("\n\n");
            report.push_str(&crate::terminal::format_terminal_list(&terminals));
        }
        report
    }

    pub async fn stop_background_task(&self, task_id: &str) -> Result<String> {
        if task_id.starts_with("pty-") {
            Ok(self.terminals.stop(task_id).await?.detail())
        } else {
            Ok(self.background_tasks.stop(task_id).await?.detail())
        }
    }

    /// Begin an "implement plan" session.
    ///
    /// The user has finished planning and is asking the agent to execute
    /// the plan on the canvas. We:
    ///
    /// 1. Reset the conversation so the agent doesn't get distracted
    ///    by the planning history. The system prompt is rebuilt with
    ///    the project context for the current cwd (matching the
    ///    initial `run`/refresh behaviour).
    /// 2. Seed the todo list with the plan's tasks when present
    ///    (preserving order, promoting the first open task to
    ///    `in_progress`). The model now has a real checklist to work
    ///    through instead of having to re-derive one from the prompt.
    /// 3. Ship a single user message describing what to do. The
    ///    rendered plan is appended so the model sees the same view
    ///    the user is looking at, even if it ignored earlier turns
    ///    where the plan was built.
    /// 4. Return `true` if the plan had any content; the TUI uses this
    ///    to decide whether to dispatch the implementation run.
    ///
    /// `phase` selects which phase of a phased plan to implement (`None` for a
    /// flat plan, which seeds the whole checklist). For a phase, only that
    /// phase's todos are seeded and the instruction scopes the agent to it,
    /// while the full plan markdown is still appended for context.
    #[cfg(test)]
    pub async fn implement_plan_from(
        &mut self,
        plan: &crate::plan::PlanDoc,
        phase: Option<usize>,
    ) -> bool {
        self.implement_plan_from_with_context(plan, phase, PlanContextMode::Clean)
            .await
    }

    pub async fn implement_plan_from_with_context(
        &mut self,
        plan: &crate::plan::PlanDoc,
        phase: Option<usize>,
        context_mode: PlanContextMode,
    ) -> bool {
        let _ = self.set_mode(AgentMode::Coding);
        let phase_name = phase.and_then(|idx| plan.phases.get(idx).map(|p| p.name.clone()));
        let tasks = match phase {
            Some(idx) => plan.phase_todo_items(idx),
            None => plan.tasks_as_todo_items(),
        };
        let has_tasks = !tasks.is_empty();
        let has_plan = !plan.is_empty();
        let todo_block = implementation_todo_block(&tasks);

        if context_mode == PlanContextMode::Clean {
            self.close_active_episode_for_hard_boundary();
            // Build the system message the same way the initial run() does,
            // so the model gets fresh project context for the cwd.
            self.reset_context_messages(self.system_message_for_mode(self.mode));
            self.read_tracker.clear().await;
        }
        self.reset_transient_state();

        if has_plan {
            self.begin_completion_task(TaskCompletionContract::workspace_action());
        }

        if let Some(store) = &self.todo_store {
            let mut store = store.lock().await;
            if has_tasks {
                store.set_todos(tasks);
            } else {
                store.clear();
            }
        }

        if has_plan {
            // Compose the user message. We always include the plan
            // markdown (cheap, gives the model a canonical view) and
            // append a brief instruction so the model knows the user
            // is asking it to execute, not re-plan.
            let intro = match &phase_name {
                Some(name) => format!(
                    "The plan on the canvas is ready. Implement only this phase — {name} — then stop; the remaining phases run afterward."
                ),
                None => "The plan on the canvas is ready. Please implement it.".to_string(),
            };
            // Structured review findings ride as their own predictable section,
            // built from `plan.findings` rather than the plan prose — so a
            // finding can never be silently dropped on handoff. Emitted only
            // when unresolved findings exist.
            let findings_section = {
                let block = plan.findings_handoff_block();
                if block.is_empty() {
                    String::new()
                } else {
                    format!("\n\n{block}")
                }
            };
            // In a workspace of several packages, say which of them the plan
            // reaches, so that unrelated ones are not built for every edit.
            let packages_section = match plan.open_task_files(phase) {
                Some(files) => {
                    crate::verification::Focus::load(&self.project_root, &self.config.verification)
                        .await
                        .and_then(|focus| focus.advice(&files))
                        .map(|advice| {
                            format!("\n\n{advice} Run the project's own checks once at the end.")
                        })
                        .unwrap_or_default()
                }
                None => String::new(),
            };
            let body = format!(
                "{intro}\n\n{todo_block}\n\nUse todowrite explicitly: before editing files, call todowrite with the implementation todo list above, preserving the statuses and keeping at most one item in_progress. Keep todowrite updated as you complete work. If a Review findings section is present, include those fixes in todowrite progress and the final summary; do not mutate the plan canvas to mark them done.{packages_section}{findings_section}\n\nPlan markdown:\n\n{}",
                plan.to_markdown_for_handoff()
            );
            let review_goal_context = plan_self_review_goal_context(plan, phase_name.as_deref());
            self.arm_self_review_for_coding_task_with_goal_context(
                &body,
                Some(&review_goal_context),
            )
            .await;
            if !packages_section.is_empty() {
                self.verification.affected_packages_noted = true;
            }
            self.push_message(user_text_message(&body));
            // The implementation episode opens on the seeded handoff message.
            self.open_episode_for_seeded_message(&intro);
        }

        has_plan
    }

    /// Begin a focused coding session seeded by a generated workflow prompt.
    ///
    /// This resets conversation context like `/start` so command workflows do not
    /// inherit unrelated chat history, then installs `prompt` as the sole user
    /// message for the next run.
    pub(crate) async fn begin_focused_coding_run(
        &mut self,
        prompt: &str,
        completion_contract: TaskCompletionContract,
    ) {
        let _ = self.set_mode(AgentMode::Coding);
        self.reset_for_hard_boundary().await;
        self.begin_completion_task(completion_contract);
        self.arm_self_review_for_coding_task(prompt).await;
        self.push_message(user_text_message(prompt));
        self.open_episode_for_seeded_message(prompt);
    }

    /// Clear conversation context, read tracking, and transient run state at a
    /// hard boundary (fresh session, review, focused run). Rebuilds the system
    /// message for the current mode so the model gets fresh project context;
    /// the caller must set the target mode first.
    pub(super) async fn reset_for_hard_boundary(&mut self) {
        self.close_active_episode_for_hard_boundary();
        self.reset_context_messages(self.system_message_for_mode(self.mode));
        self.read_tracker.clear().await;
        self.reset_transient_state();
        // Completed review records are durable, but arming and disposition
        // tracking belong to the workflow whose context was just discarded.
        self.self_review.reset_for_new_session();
    }

    /// Enter Review mode over a freshly captured diff, seeding the next run with
    /// a prompt built by `build_prompt`. Returns false when there is nothing to
    /// review. Shared by the standard and security review entry points.
    async fn seed_review(
        &mut self,
        scope: ReviewScope,
        build_prompt: impl FnOnce(ReviewScope, &CapturedDiff) -> String,
    ) -> bool {
        if self.workspace_trust == crate::workspace_trust::WorkspaceTrust::Restricted {
            return false;
        }
        let diff: CapturedDiff = match capture_diff(&self.project_root, scope).await {
            Some(diff) => diff.with_reach(&self.project_root).await,
            None => return false,
        };
        let _ = self.set_mode(AgentMode::Review);
        self.reset_for_hard_boundary().await;
        let body = build_prompt(scope, &diff);
        self.push_message(user_text_message(&body));
        self.open_episode_for_seeded_message(&format!("Review {}", scope.label()));
        true
    }

    pub async fn review_pending_changes(&mut self, scope: ReviewScope) -> bool {
        self.seed_review(scope, review_prompt).await
    }

    /// Begin a focused security audit over a captured diff using the enforced
    /// read-only review registry.
    pub async fn security_review_pending_changes(&mut self, scope: ReviewScope) -> bool {
        self.seed_review(scope, security_review_prompt).await
    }

    pub fn set_provider(
        &mut self,
        mut provider: Box<dyn Provider>,
        context_budget_tokens: usize,
        prompt_estimator: PromptEstimator,
        identity: ActiveModelIdentity,
    ) {
        provider.set_conversation_cache_key(&self.conversation_cache_key);
        provider.set_tool_call_identity_store(self.tool_call_identities.clone());
        provider.set_native_replay_store(self.native_replay.clone());
        self.provider = provider;
        self.active_model_identity = Some(identity);
        // IMPORTANT CACHE STRATEGY BOUNDARY: switching providers may switch
        // how volatile state is represented. Normalize immediately so Codex's
        // append-only snapshots never leak into Qwen/GLM/Anthropic requests,
        // and their mutable system tail never rewrites a Codex cache lineage.
        self.normalize_project_state_cache_strategy(ProjectStateNormalization::ProviderSwitch);
        self.set_context_budget_tokens(context_budget_tokens);
        self.prompt_estimator = prompt_estimator;
        self.clear_tool_schema_cache();
        self.caches.last_prompt_estimate = None;
        self.caches.last_sent_prompt_estimate = None;
        self.caches.last_perf_report = None;
        self.caches.previous_request_body = None;
    }

    #[cfg(test)]
    pub(crate) fn active_model_identity_for_test(&self) -> Option<&ActiveModelIdentity> {
        self.active_model_identity.as_ref()
    }

    /// Install a backup used by delegated subagents after a model request fails.
    pub(crate) fn set_provider_fallback(&mut self, fallback: crate::tool::SubagentProviderConfig) {
        self.provider_fallback = Some(fallback);
    }

    /// Observe the effective delegated model whenever runtime fallback changes it.
    pub(crate) fn set_provider_fallback_model_observer(
        &mut self,
        observer: std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        self.provider_fallback_model_observer = Some(observer);
    }

    /// Switch permanently to the configured backup for the rest of this run.
    /// Returns its display label when a backup was available.
    pub(super) fn activate_provider_fallback(&mut self) -> Option<String> {
        let mut fallback = self.provider_fallback.take()?;
        self.provider_fallback = fallback.backup.take().map(|backup| *backup);
        let label = fallback.model.clone();
        match fallback.active_model_identity {
            Some(identity) => self.set_provider(
                fallback.provider,
                fallback.context_budget_tokens,
                fallback.prompt_estimator,
                identity,
            ),
            None => {
                fallback
                    .provider
                    .set_conversation_cache_key(&self.conversation_cache_key);
                fallback
                    .provider
                    .set_tool_call_identity_store(self.tool_call_identities.clone());
                fallback
                    .provider
                    .set_native_replay_store(self.native_replay.clone());
                self.provider = fallback.provider;
                self.active_model_identity = None;
                self.normalize_project_state_cache_strategy(
                    ProjectStateNormalization::ProviderSwitch,
                );
                self.set_context_budget_tokens(fallback.context_budget_tokens);
                self.set_prompt_estimator(fallback.prompt_estimator);
            }
        }
        if let Some(observer) = &self.provider_fallback_model_observer {
            observer(&label);
        }
        Some(label)
    }

    /// Apply the durable cache-routing key owned by the persisted session.
    /// Empty keys are ignored so corrupt legacy state cannot collapse unrelated
    /// conversations onto one provider route.
    pub(crate) fn set_conversation_cache_key(&mut self, key: &str) {
        if key.trim().is_empty() {
            return;
        }
        self.provider.set_conversation_cache_key(key);
        self.conversation_cache_key.clear();
        self.conversation_cache_key.push_str(key);
    }

    pub fn set_prompt_estimator(&mut self, prompt_estimator: PromptEstimator) {
        self.prompt_estimator = prompt_estimator;
        self.clear_tool_schema_cache();
        self.caches.last_prompt_estimate = None;
        self.caches.last_sent_prompt_estimate = None;
        self.caches.last_perf_report = None;
        self.caches.previous_request_body = None;
    }

    pub fn set_context_budget_tokens(&mut self, context_budget_tokens: usize) {
        self.budget.context_budget_tokens = context_budget_tokens.max(1);
        self.budget.context_sizes = None;
        self.refresh_effective_smol_profile();
    }

    /// Hold requests to the size chosen for the current model.
    pub(crate) fn set_context_sizes(&mut self, sizes: crate::context_size::ContextSizes) {
        self.set_context_budget_tokens(sizes.effective() as usize);
        self.budget.context_sizes = Some(sizes);
    }

    /// What the current model allows and the user chose. `None` when the
    /// window was set by something else, such as an eval.
    pub(crate) const fn context_sizes(&self) -> Option<crate::context_size::ContextSizes> {
        self.budget.context_sizes
    }
}

const MAX_SELF_REVIEW_PLAN_ANCHOR_BYTES: usize = 384;
const MAX_SELF_REVIEW_PLAN_ANCHORS_BYTES: usize = 600;
const MAX_SELF_REVIEW_FINDING_ANCHOR_BYTES: usize = 200;
const MAX_SELF_REVIEW_FINDING_ANCHORS_BYTES: usize = 1_400;

/// Render the plan information a self-reviewer must retain independently of
/// the display-oriented `/start` handoff. The selected phase scopes current
/// implementation, while compact no-drop anchors ensure important plan intent
/// survives the review prompt's request cap.
fn plan_self_review_goal_context(plan: &crate::plan::PlanDoc, phase_name: Option<&str>) -> String {
    let active_scope = phase_name
        .map(|name| format!("Implement only active phase: {name}."))
        .unwrap_or_else(|| "Implement the plan's flat task list.".to_string());
    let anchors = plan_self_review_goal_anchors(plan);
    let finding_anchors = plan_self_review_finding_anchors(plan);
    let findings = plan.findings_handoff_block();
    let findings_reference = if findings.is_empty() {
        String::new()
    } else {
        format!("\n\nUnresolved review findings:\n{findings}")
    };
    format!(
        "Authoritative implementation plan goal contract:\n\
         Review semantic completion against this full plan — including its requirements, scope, non-goals, assumptions, decisions, and unresolved review findings — not merely the current todo labels.\n\n\
         Active implementation scope:\n{active_scope}\n\n\
         Priority unresolved finding anchors:\n{finding_anchors}\n\n\
         Priority plan intent anchors:\n{anchors}\n\n\
         Full plan reference:\n{}{findings_reference}",
        plan.to_markdown_for_handoff()
    )
}

fn plan_self_review_goal_anchors(plan: &crate::plan::PlanDoc) -> String {
    let mut anchors = String::new();
    for section in plan
        .sections
        .iter()
        .filter(|section| is_plan_goal_anchor_heading(&section.heading))
    {
        let body = truncate_plan_goal_anchor(&section.body, MAX_SELF_REVIEW_PLAN_ANCHOR_BYTES);
        let anchor = format!("### {}\n{body}\n\n", section.heading);
        if anchors.len().saturating_add(anchor.len()) > MAX_SELF_REVIEW_PLAN_ANCHORS_BYTES {
            anchors.push_str("…(remaining plan-intent anchors are in the full plan reference)…\n");
            break;
        }
        anchors.push_str(&anchor);
    }
    if anchors.is_empty() {
        "(No explicitly named requirements, scope, non-goals, assumptions, goals, overview, or decisions section; use the full plan reference.)"
            .to_string()
    } else {
        anchors.trim_end().to_string()
    }
}

fn plan_self_review_finding_anchors(plan: &crate::plan::PlanDoc) -> String {
    let mut anchors = String::new();
    for finding in plan
        .findings_in_severity_order()
        .into_iter()
        .filter(|finding| !finding.resolved)
    {
        let location = finding
            .location_label()
            .unwrap_or_else(|| "(no file)".to_string());
        let detail = format!(
            "[{}] {location} — {}\nRequired fix: {}",
            finding.severity.label(),
            finding
                .issue
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            finding
                .required_fix
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
        let detail = truncate_plan_goal_anchor(&detail, MAX_SELF_REVIEW_FINDING_ANCHOR_BYTES);
        let anchor = format!("{detail}\n\n");
        if anchors.len().saturating_add(anchor.len()) > MAX_SELF_REVIEW_FINDING_ANCHORS_BYTES {
            anchors
                .push_str("…(remaining unresolved findings are in the full findings reference)…\n");
            break;
        }
        anchors.push_str(&anchor);
    }
    if anchors.is_empty() {
        "(No unresolved review findings.)".to_string()
    } else {
        anchors.trim_end().to_string()
    }
}

fn is_plan_goal_anchor_heading(heading: &str) -> bool {
    let heading = heading.to_ascii_lowercase();
    [
        "requirement",
        "scope",
        "non-goal",
        "assumption",
        "goal",
        "overview",
        "decision",
        "implementation detail",
    ]
    .iter()
    .any(|needle| heading.contains(needle))
}

fn truncate_plan_goal_anchor(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_string();
    }

    const OMITTED: &str = "\n…(middle omitted; full section remains below)…\n";
    let content_budget = budget.saturating_sub(OMITTED.len());
    let head_budget = content_budget / 2;
    let tail_budget = content_budget.saturating_sub(head_budget);

    let mut head_end = head_budget.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    if let Some(line_end) = text[..head_end].rfind('\n') {
        head_end = line_end;
    }

    let mut tail_start = text.len().saturating_sub(tail_budget);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if let Some(line_start) = text[tail_start..].find('\n') {
        tail_start += line_start + 1;
    }

    format!("{}{OMITTED}{}", &text[..head_end], &text[tail_start..])
}
