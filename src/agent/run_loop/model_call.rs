//! One model request: preflight, the retried provider stream, provider
//! failover, the wait for a usage limit to reset, the lower-effort retry after
//! an empty budget-capped response, and the perf/usage bookkeeping around them.

use super::*;
use crate::agent::perf::{
    FirstOutputTracker, PerfSink, PreflightPerf, PreflightPerfCapture, ProviderPerf,
};
use crate::agent::retry::RetriedStream;
use crate::agent::usage_wait::UsageWait;

/// Result of [`Agent::call_model`]: either the provider responded, or
/// compaction was cancelled mid-preflight and the turn should end as
/// interrupted rather than treat that as an error.
pub(super) enum ModelCallOutcome {
    Response(
        StreamedResponse,
        crate::provider::ResponseId,
        RequestAttempt,
    ),
    Interrupted,
}

/// A replacement response still needs the ordinary planning follow-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestAttempt {
    First,
    Retried,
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

/// Timing of one logical model request (the first stream plus an optional
/// lower-effort retry); every exit builds its perf report from it.
struct ModelRequestPerf {
    preflight: PreflightPerf,
    started_at: std::time::Instant,
    first_output: Arc<FirstOutputTracker>,
    /// Prompt re-counting before the retry: preflight work, so it is added
    /// to `preflight` and excluded from provider time.
    retry_count_duration: std::time::Duration,
    span: crate::timing::TimingSpan,
}

impl ModelRequestPerf {
    fn provider_duration(&self) -> std::time::Duration {
        self.started_at
            .elapsed()
            .saturating_sub(self.retry_count_duration)
    }

    fn provider(
        &self,
        attempts: Vec<ProviderAttemptReport>,
        generation_budget: crate::agent::GenerationBudget,
    ) -> ProviderPerf {
        ProviderPerf {
            first_output_duration: self.first_output.duration_since(self.started_at),
            total_duration: self.provider_duration(),
            attempts,
            generation_budget,
        }
    }

    fn record_retry_count(&mut self, duration: std::time::Duration) {
        self.retry_count_duration = duration;
        self.preflight.total_duration = self.preflight.total_duration.saturating_add(duration);
        self.preflight.token_count_duration =
            self.preflight.token_count_duration.saturating_add(duration);
        self.preflight.token_count_calls = self.preflight.token_count_calls.saturating_add(1);
    }
}

/// How a lower-effort retry that could not run ends the model call.
enum RetryAbort {
    /// Prompt re-counting was cancelled.
    Interrupted,
    Failed(ModelCallFailure),
}

/// The response a model call will report and the attempts behind it.
struct ModelResponse {
    /// The invocation whose response is reported; its attempts become usage rows.
    stream: RetriedStream,
    /// Every attempt of the logical request, for the perf report.
    all_attempts: Vec<ProviderAttemptReport>,
    response_id: crate::provider::ResponseId,
    /// Set when the reported response came from the lower-effort retry.
    invocation_timing: Option<crate::agent::perf::InvocationTiming>,
    effective_reasoning: ReasoningSelection,
}

struct ModelCallContext<'a> {
    tool_schema: &'a ToolSchemaPayload,
    sink: &'a SharedSink,
    cancellation_token: &'a CancellationToken,
}

impl Agent {
    /// Prepare and send one model request: preflight context estimation
    /// (which may trigger compaction), the retried provider call, and the
    /// perf/usage bookkeeping that follows a response. Returns
    /// [`ModelCallOutcome::Interrupted`] when compaction was cancelled
    /// mid-preflight — the run loop ends the turn on that signal rather than
    /// treating it as an error.
    pub(super) async fn call_model(
        &mut self,
        tool_registry: &Arc<ToolRegistry>,
        tool_schema: &mut ToolSchemaPayload,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
    ) -> Result<ModelCallOutcome> {
        let mut failovers = 0;
        let mut waited = false;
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
                Ok(ModelCallOutcome::Response(response, id, _)) if waited || failovers > 0 => {
                    return Ok(ModelCallOutcome::Response(
                        response,
                        id,
                        RequestAttempt::Retried,
                    ));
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
                        // One wait per request: a limit that outlives its
                        // own reset time ends the turn.
                        if !waited {
                            match self
                                .wait_for_usage_reset(&error, sink, &cancellation_token)
                                .await
                            {
                                UsageWait::Reset => {
                                    waited = true;
                                    continue;
                                }
                                UsageWait::Cancelled => {
                                    self.clear_drop_next_turn_controls();
                                    return Ok(ModelCallOutcome::Interrupted);
                                }
                                UsageWait::Declined => {}
                            }
                        }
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

    /// Ends the model interval and classifies a failed provider call. A
    /// provider-side failure may be retried on another provider, so only
    /// [`ModelCallFailure::Other`] consumes this turn's drop-next-turn controls.
    fn fail_model_call(
        &mut self,
        model_span: crate::timing::TimingSpan,
        error: anyhow::Error,
    ) -> ModelCallFailure {
        self.timing.end(model_span);
        let failure = ModelCallFailure::from_retry_error(error);
        if matches!(failure, ModelCallFailure::Other(_)) {
            self.clear_drop_next_turn_controls();
        }
        failure
    }

    async fn call_model_on_current_provider(
        &mut self,
        tool_schema: &ToolSchemaPayload,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
    ) -> std::result::Result<ModelCallOutcome, ModelCallFailure> {
        self.count_side_questions();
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
        let preflight = preflight_capture.finish(preflight_started_at.elapsed());
        let context = ModelCallContext {
            tool_schema,
            sink,
            cancellation_token: &cancellation_token,
        };
        let (mut call, mut perf) = self
            .first_model_invocation(&mut request_messages, preflight, &context)
            .await?;
        if let Some(lower_effort) = self.lower_effort_retry(&call, &request_messages)
            && let Err(finished) = self
                .retry_at_lower_effort(
                    lower_effort,
                    &mut call,
                    &mut perf,
                    &mut request_messages,
                    context,
                )
                .await
        {
            return match finished {
                RetryAbort::Interrupted => Ok(ModelCallOutcome::Interrupted),
                RetryAbort::Failed(failure) => Err(failure),
            };
        }
        self.finish_model_response(call, perf, tool_schema, &request_messages, sink)
    }

    async fn first_model_invocation(
        &mut self,
        request_messages: &mut PreparedModelRequest,
        preflight: PreflightPerf,
        context: &ModelCallContext<'_>,
    ) -> std::result::Result<(ModelResponse, ModelRequestPerf), ModelCallFailure> {
        let ModelCallContext {
            tool_schema,
            sink,
            cancellation_token,
        } = *context;
        let request_options = request_messages.options;
        sink.thinking("Calling model");
        self.log_request(request_messages, tool_schema.tools());
        self.share_request(request_messages, &tool_schema.tools);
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
        let perf = ModelRequestPerf {
            preflight,
            started_at: std::time::Instant::now(),
            first_output,
            retry_count_duration: std::time::Duration::ZERO,
            span: model_span,
        };
        let response_id = crate::provider::ResponseId::new();
        request_messages.context.response_id = Some(response_id.clone());
        let effective_reasoning = request_options
            .reasoning
            .unwrap_or_else(|| self.provider.reasoning());
        let first_call = match self
            .chat_stream_with_retry_context(
                request_messages,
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
                self.store_perf_report(&perf, attempts.clone(), tool_schema, request_messages);
                if !attempts.is_empty() {
                    self.record_usage_details(None, false, None, 0, attempts, effective_reasoning);
                }
                return Err(self.fail_model_call(perf.span, err));
            }
        };
        let call = ModelResponse {
            // Performance covers the complete logical request, while usage
            // rows account for each provider invocation exactly once.
            all_attempts: first_call.attempts.clone(),
            stream: first_call,
            response_id,
            invocation_timing: None,
            effective_reasoning,
        };
        Ok((call, perf))
    }

    fn finish_model_response(
        &mut self,
        call: ModelResponse,
        perf: ModelRequestPerf,
        tool_schema: &ToolSchemaPayload,
        request_messages: &PreparedModelRequest,
        sink: &SharedSink,
    ) -> std::result::Result<ModelCallOutcome, ModelCallFailure> {
        let ModelResponse {
            stream:
                RetriedStream {
                    response,
                    attempts: response_attempts,
                    budget_exhaustion,
                },
            all_attempts,
            response_id,
            invocation_timing,
            effective_reasoning,
        } = call;
        let terminal_budget_exhaustion = matches!(
            response.finish_reason(),
            Some(crate::provider::FinishReason::GenerationBudget)
        )
        .then_some(
            budget_exhaustion.unwrap_or(crate::run_budget::RunBudgetExhaustion::ProviderGeneration),
        );
        // Includes transport retries and the optional lower-effort retry.
        let attempt = if all_attempts.len() == 1 {
            RequestAttempt::First
        } else {
            RequestAttempt::Retried
        };
        self.store_perf_report(&perf, all_attempts, tool_schema, request_messages);
        self.clear_drop_next_turn_controls();
        self.timing.end(perf.span);

        self.record_streamed_usage(&response, response_attempts, effective_reasoning);
        if let Some(timing) = invocation_timing {
            self.apply_last_usage_invocation_timing(timing);
        }
        self.emit_context_updated(sink);

        if let Some(exhaustion) = terminal_budget_exhaustion {
            return Err(anyhow::Error::new(exhaustion).into());
        }

        Ok(ModelCallOutcome::Response(response, response_id, attempt))
    }

    /// The lower reasoning effort to retry at when the first stream produced
    /// nothing but ran out of its output budget, if the provider honors it.
    fn lower_effort_retry(
        &self,
        call: &ModelResponse,
        request_messages: &PreparedModelRequest,
    ) -> Option<ReasoningSelection> {
        let response = &call.stream.response;
        let exhausted_output = matches!(
            response.finish_reason(),
            Some(
                crate::provider::FinishReason::Length
                    | crate::provider::FinishReason::GenerationBudget
            )
        );
        if !response.tool_calls.is_empty()
            || !response.content.trim().is_empty()
            || matches!(
                call.stream.budget_exhaustion,
                Some(crate::run_budget::RunBudgetExhaustion::SessionOutput { .. })
            )
            || !exhausted_output
        {
            return None;
        }
        let lower_effort = call.effective_reasoning.lower_for_retry()?;
        self.provider
            .reasoning_for_request(
                request_messages,
                crate::provider::ProviderRequestOptions::with_reasoning(lower_effort),
                &request_messages.context,
            )
            .is_ok_and(|effective| effective == lower_effort)
            .then_some(lower_effort)
    }

    /// Streams the turn once more at `lower_effort`. On success `call` now
    /// describes the retry's response; on `Err` the model call is over and its
    /// span already closed.
    async fn retry_at_lower_effort(
        &mut self,
        lower_effort: ReasoningSelection,
        call: &mut ModelResponse,
        perf: &mut ModelRequestPerf,
        request_messages: &mut PreparedModelRequest,
        context: ModelCallContext<'_>,
    ) -> std::result::Result<(), RetryAbort> {
        let ModelCallContext {
            tool_schema,
            sink,
            cancellation_token,
        } = context;
        self.store_perf_report(
            perf,
            call.all_attempts.clone(),
            tool_schema,
            request_messages,
        );
        self.record_streamed_usage(
            &call.stream.response,
            call.stream.attempts.clone(),
            call.effective_reasoning,
        );
        self.admit_lower_effort_retry(
            lower_effort,
            perf,
            request_messages,
            tool_schema,
            cancellation_token,
        )
        .await?;
        sink.status(&format!(
            "Generation reached its output budget; retrying this turn once at {lower_effort} effort."
        ));
        let response_id = crate::provider::ResponseId::new();
        request_messages.context.response_id = Some(response_id.clone());
        let retry_started_at = std::time::Instant::now();
        let (retry_sink, retry_first_output) = PerfSink::shared(sink.clone());
        let retry_result = self
            .chat_stream_with_retry_context(
                request_messages,
                tool_schema.tools(),
                request_messages.options,
                &request_messages.context,
                cancellation_token.clone(),
                retry_sink,
            )
            .await;
        let retry_timing = super::super::perf::InvocationTiming {
            total_duration: retry_started_at.elapsed(),
            first_output_duration: retry_first_output.duration_since(retry_started_at),
        };
        let retry = match retry_result {
            Ok(retry) => retry,
            Err(failure) => {
                let (err, retry_attempts) = failure.into_parts();
                call.all_attempts.extend(retry_attempts.iter().cloned());
                self.store_perf_report(
                    perf,
                    std::mem::take(&mut call.all_attempts),
                    tool_schema,
                    request_messages,
                );
                if !retry_attempts.is_empty() {
                    self.record_usage_details(None, false, None, 0, retry_attempts, lower_effort);
                    self.apply_last_usage_invocation_timing(retry_timing);
                }
                return Err(RetryAbort::Failed(self.fail_model_call(perf.span, err)));
            }
        };
        if !retry.attempts.is_empty() {
            call.invocation_timing = Some(retry_timing);
        }
        call.all_attempts.extend(retry.attempts.iter().cloned());
        call.stream = retry;
        call.response_id = response_id;
        call.effective_reasoning = lower_effort;
        Ok(())
    }
    async fn admit_lower_effort_retry(
        &mut self,
        lower_effort: ReasoningSelection,
        perf: &mut ModelRequestPerf,
        request_messages: &mut PreparedModelRequest,
        tool_schema: &ToolSchemaPayload,
        cancellation_token: &CancellationToken,
    ) -> std::result::Result<(), RetryAbort> {
        let retry_admission = if let Some(exhaustion) = self.session_budget_exhaustion() {
            Err(anyhow::Error::new(exhaustion))
        } else {
            let count_started_at = std::time::Instant::now();
            let estimate = self
                .estimate_prompt_for_request_options(
                    request_messages,
                    tool_schema.tools(),
                    tool_schema.model_tool_schema_tokens(),
                    crate::provider::ProviderRequestOptions::with_reasoning(lower_effort),
                    cancellation_token,
                )
                .await;
            perf.record_retry_count(count_started_at.elapsed());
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
                    report.preflight = perf.preflight.clone();
                    report.provider.total_duration = perf.provider_duration();
                }
                if is_compaction_cancelled(&error) {
                    self.timing.end(perf.span);
                    self.clear_drop_next_turn_controls();
                    return Err(RetryAbort::Interrupted);
                }
                return Err(RetryAbort::Failed(self.fail_model_call(perf.span, error)));
            }
        };
        self.caches.last_prompt_estimate = Some(retry_estimate.clone());
        self.caches.last_sent_prompt_estimate = Some(retry_estimate);
        self.caches.last_prompt_estimate_fingerprint = request_messages.estimate_fingerprint;
        Ok(())
    }

    /// Stores the perf report for the logical request so far.
    fn store_perf_report(
        &mut self,
        perf: &ModelRequestPerf,
        attempts: Vec<ProviderAttemptReport>,
        tool_schema: &ToolSchemaPayload,
        request_messages: &[ChatCompletionRequestMessage],
    ) {
        let provider = perf.provider(attempts, self.generation_budget());
        self.caches.last_perf_report = Some(self.build_perf_report(
            perf.preflight.clone(),
            provider,
            tool_schema,
            request_messages,
        ));
    }
}
