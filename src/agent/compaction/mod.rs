//! Context-compaction submodule: the automatic pre-flight check, the
//! `compact_context` orchestrator, and the budget/target arithmetic live here;
//! the draft, candidate, summary, and continuous-GC stages live in the child
//! modules. Most cross-file helpers stay `pub(super)` (visible within this
//! submodule only); the handful actually called from outside the cluster
//! (`run_loop`, `context_report`, `agent::tests`) are `pub(in crate::agent)`.

use super::*;
use crate::episode::EpisodeEvictionPass;

mod candidate;
mod draft;
mod gc;
mod helpers;
mod summary;
// `pub(in crate::agent)` (items inside are already agent-scoped) so the agent
// test module can construct a `CompactionDraft` to unit-test summary rendering.
pub(in crate::agent) mod types;

pub(in crate::agent) use draft::{ReadAdmission, ReadReuse};
use helpers::*;
pub(in crate::agent) use helpers::{
    CompactionCancelled, is_compaction_cancelled, message_groups, next_queued_messages,
};
use types::*;

/// The candidate-derived counters [`CompactionReport::from_candidate`] needs,
/// captured as plain values (not a `&CompactionCandidate`) because the
/// committed call site constructs its report after `candidate.messages` etc.
/// have already been moved into `Agent`'s fields.
struct CandidateReportCounts {
    messages_omitted: usize,
    tool_outputs_stubbed: usize,
    summary_source_available: bool,
    repacked: bool,
}

impl CompactionCandidate {
    fn report_counts(&self) -> CandidateReportCounts {
        CandidateReportCounts {
            messages_omitted: self.messages_omitted,
            tool_outputs_stubbed: self.tool_outputs_stubbed,
            summary_source_available: self.summary_source_available,
            repacked: self.summary_repacked,
        }
    }
}

/// The token/message counts framing a compaction outcome, shared by every
/// [`CompactionReport`] constructor.
struct CompactionFraming {
    before_tokens: usize,
    after_tokens: usize,
    target_tokens: usize,
    before_messages: usize,
    after_messages: usize,
}

impl CompactionReport {
    /// Build a report from the resolved candidate's counters, the token/message
    /// counts framing it, and the two axes (preview vs. committed,
    /// [`CompactionSummarySource`]) that distinguish the preview and committed
    /// reports. Centralizes the candidate → report field mapping so the
    /// preview and committed call sites in [`Agent::compact_context`] can never
    /// drift apart on `repacked`/`target_reached`/etc.
    fn from_candidate(
        mode: CompactionMode,
        preview: bool,
        summary_source: CompactionSummarySource,
        framing: CompactionFraming,
        counts: CandidateReportCounts,
    ) -> Self {
        Self {
            mode,
            preview,
            summary_source,
            before_tokens: framing.before_tokens,
            after_tokens: framing.after_tokens,
            target_tokens: framing.target_tokens,
            before_messages: framing.before_messages,
            after_messages: framing.after_messages,
            messages_omitted: counts.messages_omitted,
            tool_outputs_stubbed: counts.tool_outputs_stubbed,
            summary_source_available: counts.summary_source_available,
            repacked: counts.repacked,
            target_reached: framing.after_tokens <= framing.target_tokens,
        }
    }

    /// A report for a no-op compaction: nothing was omitted or stubbed, so
    /// after == before on every axis.
    fn no_change(
        mode: CompactionMode,
        preview: bool,
        before_tokens: usize,
        target_tokens: usize,
        before_messages: usize,
    ) -> Self {
        Self {
            mode,
            preview,
            summary_source: if preview {
                CompactionSummarySource::Preview
            } else {
                CompactionSummarySource::None
            },
            before_tokens,
            after_tokens: before_tokens,
            target_tokens,
            before_messages,
            after_messages: before_messages,
            messages_omitted: 0,
            tool_outputs_stubbed: 0,
            summary_source_available: false,
            repacked: false,
            target_reached: before_tokens <= target_tokens,
        }
    }
}

/// Repack telemetry recorded on a [`CompactionEvent`], computed as one unit so
/// the event's parallel `Option` fields are all set together or not at all.
fn compaction_event(
    seq: usize,
    before_tokens: usize,
    after_tokens: usize,
    counts: &CandidateReportCounts,
    repack: Option<RepackTelemetry>,
) -> CompactionEvent {
    let repack = repack.as_ref();
    CompactionEvent {
        seq,
        occurred_at_ms: crate::util::time::now_ms(),
        before_tokens,
        after_tokens,
        messages_omitted: counts.messages_omitted,
        tool_outputs_stubbed: counts.tool_outputs_stubbed,
        summary_available: counts.summary_source_available,
        repack_id: repack.map(|r| r.id.clone()),
        repack_reason: repack.map(|r| r.reason.clone()),
        prefix_hash_before: repack.map(|r| r.prefix_hash_before.clone()),
        prefix_hash_after: repack.map(|r| r.prefix_hash_after.clone()),
        cacheable_prefix_tokens_before: repack.map(|r| r.cacheable_prefix_tokens_before),
        cacheable_prefix_tokens_after: repack.map(|r| r.cacheable_prefix_tokens_after),
    }
}

struct RepackTelemetry {
    id: String,
    reason: String,
    prefix_hash_before: String,
    prefix_hash_after: String,
    cacheable_prefix_tokens_before: usize,
    cacheable_prefix_tokens_after: usize,
}

impl Agent {
    pub(super) fn validate_prompt_estimate(&self, estimate: &PromptEstimate) -> Result<()> {
        if estimate
            .input_tokens
            .saturating_add(self.output_reserve_tokens())
            > self.budget.context_budget_tokens
            && (matches!(estimate.confidence, EstimateConfidence::High)
                || estimate.native_opaque_reserve_tokens > 0
                || estimate.native_cost_unknown)
        {
            bail!("{}", self.prompt_budget_message(estimate));
        }
        Ok(())
    }

    fn prompt_budget_message(&self, estimate: &PromptEstimate) -> String {
        let mut message = format!(
            "prompt estimate {} + reserve {} exceeds context window {} ({}, {})",
            estimate.input_tokens,
            self.output_reserve_tokens(),
            self.budget.context_budget_tokens,
            estimate.source.label(),
            estimate.confidence.label()
        );
        if estimate.native_cost_unknown {
            message.push_str("; native opaque cost is unknown: neither completion usage nor an original output ceiling is available");
        }
        message
    }

    /// Project the current messages into the outgoing form and estimate their
    /// token cost. The single place `prepare_context_for_model` re-derives
    /// `(request_messages, estimate)` after a step that may have changed
    /// `self.messages` (GC reclaim, compaction), so the two can never drift out
    /// of sync with each other.
    async fn reestimate_outgoing(
        &mut self,
        tool_schema: &ToolSchemaPayload,
        perf: &mut PreflightPerfCapture,
        cancellation: &CancellationToken,
    ) -> Result<(PreparedModelRequest, PromptEstimate)> {
        // A preflight compaction or episode eviction can remove the
        // objective after the turn guard. Restore it before counting tokens.
        self.ensure_goal_context();
        let mut request_messages = self
            .context_projection_for_controls(
                &self.messages,
                &self.message_ids,
                &self.context_controls,
            )
            .into_prepared_model_request();
        let estimate = self
            .estimate_prompt_for_preflight(
                &mut request_messages,
                tool_schema.tools(),
                tool_schema.model_tool_schema_tokens(),
                perf,
                cancellation,
            )
            .await?;
        Ok((request_messages, estimate))
    }

    pub(in crate::agent) async fn prepare_context_for_model(
        &mut self,
        tool_schema: &ToolSchemaPayload,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
        perf: &mut PreflightPerfCapture,
    ) -> Result<PreparedModelRequest> {
        self.refresh_preflight_context(tool_schema, sink, cancellation_token.clone())
            .await?;
        let (mut request_messages, mut estimate) = self
            .reestimate_outgoing(tool_schema, perf, &cancellation_token)
            .await?;
        // One batched reclaim when over the trigger. Closed episodes get first
        // refusal when their aggregate savings justify a cache break or resolve
        // the pressure alone; otherwise GC handles the pass without an
        // immediately redundant episode rewrite. GC then stubs every eligible
        // superseded read and old output at once, keeping the prefix stable for
        // many warm turns until it climbs back.
        if estimate.input_tokens >= self.context_gc_trigger_tokens() {
            if self
                .apply_episode_evictions(
                    sink,
                    cancellation_token.clone(),
                    EpisodeEvictionPass::Pressure,
                )
                .await?
                > 0
            {
                self.refresh_stale_read_advisory();
                (request_messages, estimate) = self
                    .reestimate_outgoing(tool_schema, perf, &cancellation_token)
                    .await?;
            }
            if estimate.input_tokens >= self.context_gc_trigger_tokens()
                && self.apply_context_gc(true) > 0
            {
                (request_messages, estimate) = self
                    .reestimate_outgoing(tool_schema, perf, &cancellation_token)
                    .await?;
            }
        }
        // Fire only when over the trigger *and* actually above the target.
        // Persona-specific thresholds and extremely small windows can converge;
        // the second check prevents a status-emitting compaction no-op when the
        // prompt is already within its target.
        let target_tokens = self.default_compaction_target_tokens();
        if estimate.input_tokens >= self.automatic_compaction_trigger_tokens()
            && estimate.input_tokens > target_tokens
        {
            sink.transient_status("Compacting conversation…");
            let mut request =
                CompactionRequest::automatic(target_tokens, cancellation_token.clone());
            if self.compact_applies_to_active_persona() {
                request = request.with_summary_policy(CompactionSummaryPolicy::DeterministicOnly);
            }
            let report = self.compact_context(request).await?;
            if report.has_changes() {
                let session_count = self.compaction_events.last().map_or(0, |event| event.seq);
                sink.compaction_status(&compaction_done_status(&report, session_count));
                (request_messages, estimate) = self
                    .reestimate_outgoing(tool_schema, perf, &cancellation_token)
                    .await?;
            }
        }

        self.finish_preflight(request_messages, estimate, sink)
    }

    fn finish_preflight(
        &mut self,
        request_messages: PreparedModelRequest,
        estimate: PromptEstimate,
        sink: &SharedSink,
    ) -> Result<PreparedModelRequest> {
        let still_over_budget = estimate
            .input_tokens
            .saturating_add(self.output_reserve_tokens())
            > self.budget.context_budget_tokens;
        self.caches.last_prompt_estimate = Some(estimate.clone());
        self.caches.last_prompt_estimate_fingerprint = request_messages.estimate_fingerprint;
        self.caches.last_sent_prompt_estimate = Some(estimate.clone());
        self.emit_context_updated(sink);

        if still_over_budget {
            self.validate_prompt_estimate(&estimate)?;
            let message = self.prompt_budget_message(&estimate);
            sink.status(&format!(
                "{message}; continuing because the estimate is low confidence"
            ));
            tracing::debug!(
                message = %message,
                "continuing with heuristic context fallback"
            );
        }

        Ok(request_messages)
    }

    async fn refresh_preflight_context(
        &mut self,
        tool_schema: &ToolSchemaPayload,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
    ) -> Result<()> {
        // Episode lifecycle: consume any pending
        // title-change boundary first — preflight is the only point where the
        // turn is guaranteed to sit at a complete group boundary — then let
        // freshly closed episodes evict when their savings individually clear
        // the rewrite-economics guard. Runs before the advisory refresh so
        // advisories are computed against the post-eviction rows and never
        // point into a removed span.
        self.apply_pending_episode_title_signal();
        self.apply_episode_size_boundary(tool_schema);
        self.apply_episode_evictions(sink, cancellation_token, EpisodeEvictionPass::CloseTime)
            .await?;
        self.refresh_read_evidence_freshness().await;
        self.refresh_stale_read_advisory();
        self.refresh_peer_status().await;
        // IMPORTANT CODEX CACHE INVARIANT: for append-only providers this must
        // happen after every volatile source refresh and before projection.
        // Other providers return false and retain their proven mutable-tail
        // strategy; do not make this behavior global again.
        self.append_volatile_context_if_changed();
        // Estimate the prompt as it currently stands — existing GC stubs
        // re-asserted, pinned/pointer-target rows restored — but without
        // introducing any *new* stub. New stubs (superseded reads and old tool
        // outputs alike) rewrite mid-history bytes and break the provider prompt
        // cache from that point, so they only earn their keep once the prompt is
        // actually under context pressure. Below the GC trigger the cached
        // prefix stays byte-stable and the cache stays warm.
        self.apply_context_gc(false);
        Ok(())
    }

    pub(in crate::agent) fn automatic_compaction_trigger_tokens(&self) -> usize {
        let percent = if self.compact_applies_to_active_persona() {
            SMOL_AUTO_COMPACTION_TRIGGER_PERCENT
        } else {
            AUTO_COMPACTION_TRIGGER_PERCENT
        };
        self.usable_window_fraction_tokens(percent)
    }

    /// Prompt size at which continuous GC starts reclaiming old tool outputs.
    /// Below it, history is left byte-stable so the provider prompt cache stays
    /// warm; see [`DEFAULT_CONTEXT_GC_TRIGGER_PERCENT`].
    pub(super) fn context_gc_trigger_tokens(&self) -> usize {
        let percent = if self.compact_applies_to_active_persona() {
            SMOL_CONTEXT_GC_TRIGGER_PERCENT
        } else {
            self.context_gc_trigger_percent
        };
        let configured = self.usable_window_fraction_tokens(percent);
        if self.compact_applies_to_active_persona() {
            return configured;
        }

        // Preserve the pressure-ordering invariant even when an experiment is
        // run against a small context window whose output reserve is 25%.
        let floor = self.default_compaction_target_tokens().saturating_add(1);
        let ceiling = self.automatic_compaction_trigger_tokens().saturating_sub(1);
        if floor <= ceiling {
            configured.clamp(floor, ceiling)
        } else {
            configured
        }
    }

    /// `percent` of the usable input window (the context budget minus the output
    /// reserve), the shared basis for the GC and compaction triggers. Falls back
    /// to the full budget on windows too small to carry the reserve.
    fn usable_window_fraction_tokens(&self, percent: usize) -> usize {
        let usable_input_tokens = self
            .budget
            .context_budget_tokens
            .saturating_sub(self.output_reserve_tokens());
        let basis = if usable_input_tokens == 0 {
            self.budget.context_budget_tokens
        } else {
            usable_input_tokens
        };
        basis
            .saturating_mul(percent)
            .checked_div(100)
            .unwrap_or(basis)
            .max(1)
    }

    /// Compact stored chat context while keeping omitted originals available
    /// through `/ctx` restore controls.
    ///
    /// # Errors
    ///
    /// Returns an error when a required hidden-summary provider call fails or
    /// when cancellation is requested before the compaction can be applied.
    pub async fn compact_context(
        &mut self,
        request: CompactionRequest,
    ) -> Result<CompactionReport> {
        if request.cancellation_token.is_cancelled() {
            return Err(CompactionCancelled.into());
        }
        let (tool_schema, _) = self.next_request_tools(self.mode);
        let cancellation = &request.cancellation_token;
        let before_messages = self.messages.len();
        let (before_tokens, draft) = self.plan_compaction(&request, &tool_schema).await?;
        let target_tokens = draft.target_tokens;
        if !draft.has_changes() {
            return Ok(CompactionReport::no_change(
                request.mode,
                request.preview,
                before_tokens,
                target_tokens,
                before_messages,
            ));
        }

        let deterministic_summary = self.deterministic_compaction_summary(&draft).await;
        if request.preview {
            return self
                .preview_compaction(
                    &draft,
                    &deterministic_summary,
                    &request,
                    &tool_schema,
                    before_tokens,
                )
                .await;
        }

        if cancellation.is_cancelled() {
            return Err(CompactionCancelled.into());
        }

        let input_limit = self
            .budget
            .context_budget_tokens
            .saturating_sub(self.output_reserve_tokens());
        let (candidate, after_tokens, summary_source) = self
            .select_candidate(
                &draft,
                &request,
                &tool_schema,
                before_tokens,
                input_limit,
                &deterministic_summary,
            )
            .await?;
        if cancellation.is_cancelled() {
            return Err(CompactionCancelled.into());
        }
        if after_tokens >= before_tokens {
            return Ok(CompactionReport::no_change(
                request.mode,
                false,
                before_tokens,
                target_tokens,
                before_messages,
            ));
        }
        anyhow::ensure!(
            after_tokens <= input_limit,
            "compacted prompt estimate {after_tokens} + reserve {} exceeds context window {}; protected system instructions, pinned rows, or recent messages prevent further reduction; inspect /ctx or choose a larger context window",
            self.output_reserve_tokens(),
            self.budget.context_budget_tokens,
        );
        let framing = CompactionFraming {
            before_tokens,
            after_tokens,
            target_tokens: draft.target_tokens,
            before_messages,
            after_messages: candidate.messages.len(),
        };
        self.commit_compaction(
            candidate,
            &draft,
            summary_source,
            framing,
            &request,
            &tool_schema,
        )
    }

    async fn preview_compaction(
        &self,
        draft: &CompactionDraft,
        deterministic_summary: &str,
        request: &CompactionRequest,
        tool_schema: &ToolSchemaPayload,
        before_tokens: usize,
    ) -> Result<CompactionReport> {
        let candidate = self.compaction_candidate(draft, Some(deterministic_summary), None)?;
        let after_tokens = self
            .estimate_compaction_candidate(&candidate, tool_schema, &request.cancellation_token)
            .await?;
        Ok(CompactionReport::from_candidate(
            request.mode,
            true,
            CompactionSummarySource::Preview,
            CompactionFraming {
                before_tokens,
                after_tokens,
                target_tokens: draft.target_tokens,
                before_messages: self.messages.len(),
                after_messages: candidate.messages.len(),
            },
            candidate.report_counts(),
        ))
    }

    async fn plan_compaction(
        &self,
        request: &CompactionRequest,
        tool_schema: &ToolSchemaPayload,
    ) -> Result<(usize, CompactionDraft)> {
        let before_tokens = self
            .estimate_candidate_tokens(
                &self.messages,
                &self.message_ids,
                &self.context_controls,
                tool_schema,
                &request.cancellation_token,
            )
            .await?;
        let target_tokens = request
            .target_tokens
            .unwrap_or_else(|| self.default_compaction_target_tokens())
            .max(1);
        let draft = self.build_compaction_draft(target_tokens);
        Ok((before_tokens, draft))
    }

    fn commit_compaction(
        &mut self,
        candidate: CompactionCandidate,
        draft: &CompactionDraft,
        summary_source: CompactionSummarySource,
        framing: CompactionFraming,
        request: &CompactionRequest,
        tool_schema: &ToolSchemaPayload,
    ) -> Result<CompactionReport> {
        let before_tokens = framing.before_tokens;
        let after_tokens = framing.after_tokens; // Captured before the candidate is installed.
        let counts = candidate.report_counts();

        let event_seq = crate::context_view::next_compaction_sequence(&self.compaction_events)
            .context("Compaction event sequence is exhausted")?;
        let repack = candidate
            .summary_repacked
            .then(|| self.repack_telemetry(&candidate, event_seq, request.mode, tool_schema));
        let archive = self.restore_archive(&candidate.restore, draft)?;
        if request.cancellation_token.is_cancelled() {
            return Err(CompactionCancelled.into());
        }
        self.install_compaction_candidate(candidate, archive);
        self.compaction_events.push(compaction_event(
            event_seq,
            before_tokens,
            after_tokens,
            &counts,
            repack,
        ));
        self.record_context_rewrite(request.mode.rewrite_kind(), before_tokens, after_tokens);

        Ok(CompactionReport::from_candidate(
            request.mode,
            false,
            summary_source,
            framing,
            counts,
        ))
    }

    async fn select_candidate(
        &mut self,
        draft: &CompactionDraft,
        request: &CompactionRequest,
        tool_schema: &ToolSchemaPayload,
        before_tokens: usize,
        input_limit: usize,
        deterministic_summary: &str,
    ) -> Result<(CompactionCandidate, usize, CompactionSummarySource)> {
        let cancellation = &request.cancellation_token;
        let summary_token_budget =
            self.summary_budget(draft, input_limit, before_tokens, tool_schema)?;
        let (summary_text, mut summary_source) = self
            .choose_compaction_summary(draft, request, summary_token_budget, deterministic_summary)
            .await?;

        let summary_message_id = summary_text
            .as_ref()
            .map(|_summary| self.next_context_message_id());
        let mut candidate = self.compaction_candidate(
            draft,
            summary_text.as_deref(),
            summary_message_id.as_deref(),
        )?;
        let mut after_tokens = self
            .estimate_compaction_candidate(&candidate, tool_schema, cancellation)
            .await?;
        // A provider summary that failed to shrink the prompt (or still
        // overflows it) falls back to the deterministic one when that is
        // smaller.
        if (after_tokens >= before_tokens || after_tokens > input_limit)
            && summary_source == CompactionSummarySource::Provider
            && request.summary_policy == CompactionSummaryPolicy::ProviderThenDeterministic
        {
            let fallback = self.compaction_candidate(
                draft,
                Some(deterministic_summary),
                summary_message_id.as_deref(),
            )?;
            let fallback_tokens = self
                .estimate_compaction_candidate(&fallback, tool_schema, cancellation)
                .await?;
            if fallback_tokens < after_tokens {
                candidate = fallback;
                after_tokens = fallback_tokens;
                summary_source = CompactionSummarySource::Deterministic;
            }
        }
        Ok((candidate, after_tokens, summary_source))
    }

    fn summary_budget(
        &self,
        draft: &CompactionDraft,
        input_limit: usize,
        before_tokens: usize,
        tool_schema: &ToolSchemaPayload,
    ) -> Result<usize> {
        let kept = self.compaction_candidate(draft, None, None)?;
        let (_, kept_estimate) = self.payload_message_token_estimate(
            &kept.messages,
            &kept.message_ids,
            &kept.controls,
            tool_schema,
        );
        let summary_token_budget = input_limit
            .min(before_tokens.saturating_sub(1))
            .saturating_sub(kept_estimate.input_tokens)
            .min(estimated_compaction_summary_tokens(draft.omitted.len()))
            .min(self.output_reserve_tokens())
            .max(1);
        Ok(summary_token_budget)
    }

    async fn estimate_compaction_candidate(
        &self,
        candidate: &CompactionCandidate,
        tool_schema: &ToolSchemaPayload,
        cancellation: &CancellationToken,
    ) -> Result<usize> {
        self.estimate_candidate_tokens(
            &candidate.messages,
            &candidate.message_ids,
            &candidate.controls,
            tool_schema,
            cancellation,
        )
        .await
    }

    /// The summary that replaces the omitted rows, per the request's summary
    /// policy: deterministic, provider-written, or provider with a
    /// deterministic fallback when the provider call fails without being
    /// cancelled.
    async fn choose_compaction_summary(
        &mut self,
        draft: &CompactionDraft,
        request: &CompactionRequest,
        summary_token_budget: usize,
        deterministic_summary: &str,
    ) -> Result<(Option<String>, CompactionSummarySource)> {
        if draft.omitted.is_empty() {
            return Ok((None, CompactionSummarySource::None));
        }
        if request.summary_policy == CompactionSummaryPolicy::DeterministicOnly {
            return Ok((
                Some(deterministic_summary.to_string()),
                CompactionSummarySource::Deterministic,
            ));
        }
        match self
            .provider_compaction_summary(
                draft,
                summary_token_budget,
                request.cancellation_token.clone(),
            )
            .await
        {
            Ok(summary) => Ok((Some(summary), CompactionSummarySource::Provider)),
            Err(err)
                if request.summary_policy == CompactionSummaryPolicy::ProviderThenDeterministic
                    && !request.cancellation_token.is_cancelled()
                    && !is_compaction_cancelled(&err) =>
            {
                tracing::debug!(%err, "provider compaction summary failed; using deterministic fallback");
                Ok((
                    Some(deterministic_summary.to_string()),
                    CompactionSummarySource::Deterministic,
                ))
            }
            Err(err) => Err(err),
        }
    }

    /// Prefix-cache telemetry for a compaction that repacked the summary,
    /// computed as one unit so the event's repack fields are never
    /// half-populated.
    fn repack_telemetry(
        &self,
        candidate: &CompactionCandidate,
        event_seq: usize,
        mode: CompactionMode,
        tool_schema: &ToolSchemaPayload,
    ) -> RepackTelemetry {
        let before_message_ids = self.message_ids_for_messages(self.messages.len());
        RepackTelemetry {
            id: format!("repack-{event_seq}"),
            reason: mode.repack_reason_label().to_string(),
            prefix_hash_before: self.context_payload_fingerprint_for_controls(
                &self.messages,
                &before_message_ids,
                &self.context_controls,
            ),
            prefix_hash_after: self.context_payload_fingerprint_for_controls(
                &candidate.messages,
                &candidate.message_ids,
                &candidate.controls,
            ),
            cacheable_prefix_tokens_before: self.cacheable_prefix_tokens_for_controls(
                &self.messages,
                &before_message_ids,
                &self.context_controls,
                tool_schema,
            ),
            cacheable_prefix_tokens_after: self.cacheable_prefix_tokens_for_controls(
                &candidate.messages,
                &candidate.message_ids,
                &candidate.controls,
                tool_schema,
            ),
        }
    }

    /// Replace the live context with a compaction candidate and drop every
    /// cached estimate of the old one.
    fn install_compaction_candidate(
        &mut self,
        candidate: CompactionCandidate,
        archive: RestoreArchive,
    ) {
        self.messages = candidate.messages;
        self.message_ids = candidate.message_ids;
        self.context_controls = candidate.controls;
        self.summary_sources = archive.sources;
        self.summary_source_stable_ids = archive.stable_ids;
        self.native_source_response_bindings = archive.bindings;
        self.prune_native_response_bindings();
        self.caches.last_prompt_estimate = None;
        self.caches.last_sent_prompt_estimate = None;
    }

    pub(in crate::agent) fn default_compaction_target_tokens(&self) -> usize {
        // SMOL shares the standard goal size: its savings come from the outgoing
        // projection and the lean prompt, not from squeezing history further.
        let percent = COMPACTION_TARGET_PERCENT;
        let pct_target = self
            .budget
            .context_budget_tokens
            .saturating_mul(percent)
            .checked_div(100)
            .unwrap_or(self.budget.context_budget_tokens);
        // Never aim above the input budget the output reserve leaves free, or on
        // small windows compaction couldn't bring the prompt back under the limit
        // (input + reserve <= window) and the run would bail despite compacting.
        let budget_safe = self
            .budget
            .context_budget_tokens
            .saturating_sub(self.output_reserve_tokens());
        pct_target.min(budget_safe).max(1)
    }

    pub(super) fn output_reserve_tokens(&self) -> usize {
        let budget = self.budget.context_budget_tokens;
        if self.compact_applies_to_active_persona() {
            return budget
                .checked_div(8)
                .unwrap_or(0)
                .clamp(512, 2_000)
                .min(budget);
        }
        standard_output_reserve(budget)
    }
}

fn standard_output_reserve(window: usize) -> usize {
    // A fixed 16k reserve is larger than an entire small-model window. The
    // former two-thirds cap avoided a hard budget stall but left only one
    // third for input, which forced GC and compaction before half of the
    // advertised context was used. One quarter preserves useful response
    // headroom while keeping the pressure thresholds in their documented
    // order: 50% target < 75% GC < 95% compaction.
    let max_for_window = (window / SMALL_WINDOW_OUTPUT_RESERVE_DIVISOR).max(1);
    DEFAULT_OUTPUT_RESERVE_TOKENS
        .min(max_for_window)
        .min(window)
}

/// Where a chat held to `window` tokens compacts by itself. The small-model
/// profile compacts somewhat earlier.
pub(crate) fn automatic_compaction_at(window: usize) -> usize {
    window
        .saturating_sub(standard_output_reserve(window))
        .saturating_mul(AUTO_COMPACTION_TRIGGER_PERCENT)
        / 100
}
