use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const MIN_STREAMED_CHAR_BUDGET: usize = 64_000;
const MAX_STREAMED_CHAR_BUDGET: usize = 240_000;

/// Timing policy between retryable provider attempts.
///
/// Production runs preserve provider-requested delays and exponential backoff.
/// Deterministic evals use [`Self::Immediate`] so injected failures cover the
/// recovery path without making the suite wait on wall-clock timers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryBackoff {
    Exponential,
    Immediate,
}

impl RetryBackoff {
    fn delay(self, provider_error: &ProviderFailure, attempt: usize) -> Duration {
        match self {
            Self::Exponential => Duration::from_secs(
                provider_error
                    .retry_after_secs()
                    .unwrap_or(1u64 << attempt.min(6))
                    .max(1),
            ),
            Self::Immediate => Duration::ZERO,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GenerationBudget {
    /// Optional inactivity deadline: the longest a single attempt may stream
    /// **without producing any output** before it is abandoned. Reset by every
    /// streamed delta, so a still-working generation is never cut off. `None`
    /// (the default) means no deadline — the stall guard and retry limits catch
    /// a genuinely stuck model instead.
    pub(super) max_duration: Option<Duration>,
    pub(super) max_streamed_chars: usize,
}

impl GenerationBudget {
    pub(super) fn for_context(
        context_budget_tokens: usize,
        max_duration_override: Option<Duration>,
        max_streamed_chars_override: Option<usize>,
    ) -> Self {
        // Off by default: an unset generation budget means no deadline at all.
        // A stuck or looping model is caught by the stall guard and retry
        // limits, not by a wall-clock cap that would also cut off a slow but
        // still-streaming generation. `None` here = unbounded; a value opts into
        // an inactivity deadline (see `GenerationBudget::max_duration`).
        let max_duration = max_duration_override.or_else(|| {
            std::env::var("BONSAI_MAX_GENERATION_SECONDS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|seconds| *seconds > 0)
                .map(Duration::from_secs)
        });
        let default_chars = context_budget_tokens
            .saturating_mul(2)
            .clamp(MIN_STREAMED_CHAR_BUDGET, MAX_STREAMED_CHAR_BUDGET);
        let max_streamed_chars = max_streamed_chars_override.unwrap_or_else(|| {
            std::env::var("BONSAI_MAX_STREAMED_CHARS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|chars| *chars > 0)
                .unwrap_or(default_chars)
        });
        Self {
            max_duration,
            max_streamed_chars,
        }
    }
}

impl Default for GenerationBudget {
    fn default() -> Self {
        Self::for_context(
            crate::provider::DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
            None,
            None,
        )
    }
}

enum StreamAttempt {
    Completed(StreamedResponse),
    Failed(ProviderFailure),
    Exhausted(crate::run_budget::RunBudgetExhaustion),
}

struct FailedStreamAttempt {
    err: ProviderFailure,
    output: AttemptOutput,
    started_at: std::time::Instant,
}

/// Overrides shared by every attempt of a single logical provider request.
struct RetryRequestPolicy<'a> {
    options: crate::provider::ProviderRequestOptions,
    context: &'a crate::provider::ProviderRequestContext,
    generation_budget: GenerationBudget,
}

#[derive(Debug, Default, Clone, Copy)]
struct AttemptOutput {
    assistant_chars: usize,
    reasoning_chars: usize,
}

pub(super) struct RetriedStream {
    pub(super) response: StreamedResponse,
    pub(super) attempts: Vec<ProviderAttemptReport>,
    pub(super) budget_exhaustion: Option<crate::run_budget::RunBudgetExhaustion>,
}

#[derive(Debug, thiserror::Error)]
#[error("{source:#}")]
pub(super) struct ProviderRetryError {
    #[source]
    source: anyhow::Error,
    attempts: Vec<ProviderAttemptReport>,
}

impl ProviderRetryError {
    fn new(source: anyhow::Error, attempts: Vec<ProviderAttemptReport>) -> Self {
        Self { source, attempts }
    }

    pub(super) fn into_parts(self) -> (anyhow::Error, Vec<ProviderAttemptReport>) {
        (self.source, self.attempts)
    }
}

/// Streams one provider attempt through to the surfaces while metering it.
/// Deltas are forwarded immediately — thinking and text must render while the
/// model is generating, not replay after the stream ends. A retryable stream
/// that dies after emitting output is withdrawn with `attempt_discarded`
/// (paired with the `attempt_started` floor) instead of being buffered until
/// success: buffering here previously suppressed all live streaming for the
/// entire generation.
struct AttemptSink {
    inner: SharedSink,
    assistant_chars: AtomicUsize,
    reasoning_chars: AtomicUsize,
    streamed_chars: AtomicUsize,
    budget_exceeded: AtomicBool,
    max_streamed_chars: usize,
    cancellation: CancellationToken,
    /// Anchors the inactivity deadline. `tokio::time::Instant` so paused-time
    /// tests can exercise the timeout deterministically.
    base: tokio::time::Instant,
    /// Milliseconds since `base` at the last streamed delta. The generation
    /// deadline measures idle time from here, so a stream that keeps producing
    /// output keeps pushing the deadline out.
    last_progress_ms: AtomicU64,
}

impl AttemptSink {
    fn new(
        inner: SharedSink,
        budget: GenerationBudget,
        cancellation: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            assistant_chars: AtomicUsize::new(0),
            reasoning_chars: AtomicUsize::new(0),
            streamed_chars: AtomicUsize::new(0),
            budget_exceeded: AtomicBool::new(false),
            max_streamed_chars: budget.max_streamed_chars,
            cancellation,
            base: tokio::time::Instant::now(),
            last_progress_ms: AtomicU64::new(0),
        })
    }

    /// Record that the provider just streamed output, resetting the inactivity
    /// deadline. Called on every content-bearing delta.
    fn note_progress(&self) {
        let elapsed = u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_progress_ms.store(elapsed, Ordering::Relaxed);
    }

    /// Time since the last streamed delta (or since the attempt began, if the
    /// provider has produced nothing yet). The generation deadline fires once
    /// this reaches `max_duration`.
    fn idle_duration(&self) -> Duration {
        let last = self.last_progress_ms.load(Ordering::Relaxed);
        self.base
            .elapsed()
            .saturating_sub(Duration::from_millis(last))
    }

    fn admitted_stream_prefix<'a>(&self, channel: &AtomicUsize, text: &'a str) -> &'a str {
        let offered_chars = text.chars().count();
        // `AtomicUsize::fetch_update` is deprecated on newer toolchains while the
        // release build denies warnings; a compare-exchange loop is stable across
        // every supported compiler. It returns the previous admission ceiling.
        let mut previous = self.streamed_chars.load(Ordering::Acquire);
        loop {
            let next = previous
                .saturating_add(offered_chars)
                .min(self.max_streamed_chars);
            match self.streamed_chars.compare_exchange_weak(
                previous,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => previous = observed,
            }
        }
        let admitted_chars = offered_chars.min(self.max_streamed_chars.saturating_sub(previous));
        channel.fetch_add(admitted_chars, Ordering::Relaxed);
        if admitted_chars < offered_chars {
            self.budget_exceeded.store(true, Ordering::Release);
            self.cancellation.cancel();
        }
        if admitted_chars == offered_chars {
            return text;
        }
        let end = text
            .char_indices()
            .nth(admitted_chars)
            .map_or(text.len(), |(index, _)| index);
        &text[..end]
    }

    fn budget_exceeded(&self) -> bool {
        self.budget_exceeded.load(Ordering::Acquire)
    }

    fn output(&self) -> AttemptOutput {
        AttemptOutput {
            assistant_chars: self.assistant_chars.load(Ordering::Relaxed),
            reasoning_chars: self.reasoning_chars.load(Ordering::Relaxed),
        }
    }

    /// This attempt's streamed output will not become the turn's response.
    /// Tell the surfaces to withdraw what they already showed live; must run
    /// before any retry status line so the retraction lands first.
    fn discard(&self) -> AttemptOutput {
        let output = self.output();
        if output.assistant_chars + output.reasoning_chars > 0 {
            self.inner.attempt_discarded();
        }
        output
    }
}

impl crate::output::OutputSink for AttemptSink {
    fn assistant_delta(&self, text: &str) {
        self.note_progress();
        let admitted = self.admitted_stream_prefix(&self.assistant_chars, text);
        if !admitted.is_empty() {
            self.inner.assistant_delta(admitted);
        }
    }

    fn assistant_done(&self) {
        self.inner.assistant_done();
    }

    fn reasoning_delta(&self, text: &str) {
        self.note_progress();
        let admitted = self.admitted_stream_prefix(&self.reasoning_chars, text);
        if !admitted.is_empty() {
            self.inner.reasoning_delta(admitted);
        }
    }

    fn thinking(&self, text: &str) {
        self.note_progress();
        self.inner.thinking(text);
    }

    fn transient_status(&self, text: &str) {
        self.inner.transient_status(text);
    }

    fn status(&self, text: &str) {
        self.inner.status(text);
    }

    fn error(&self, text: &str) {
        self.inner.error(text);
    }
}

impl Agent {
    pub(super) fn session_budget_exhaustion(
        &self,
    ) -> Option<crate::run_budget::RunBudgetExhaustion> {
        if let Some(exhaustion) = super::delegation_budget::exhaustion() {
            return Some(exhaustion);
        }
        if let (Some(limit_tokens), Some(used_tokens)) = (
            self.budget.max_session_billed_tokens,
            self.usage.exact_session_billed_tokens(),
        ) && used_tokens >= limit_tokens
        {
            return Some(
                crate::run_budget::RunBudgetExhaustion::SessionBilledTokens {
                    limit_tokens,
                    used_tokens,
                },
            );
        }
        if let Some(limit) = self.budget.max_session_turns {
            let used = self.usage.session_turn_count();
            if used >= limit {
                return Some(crate::run_budget::RunBudgetExhaustion::SessionTurns { limit, used });
            }
        }
        if let Some(limit_chars) = self.budget.max_session_output_chars {
            let used_chars = self.usage.session_output_chars();
            if used_chars >= limit_chars {
                return Some(crate::run_budget::RunBudgetExhaustion::SessionOutput {
                    limit_chars,
                    used_chars,
                });
            }
        }
        if let Some(limit_seconds) = self.budget.max_session_active_seconds {
            let reading = self.session_time_reading();
            if let Some((limit_seconds, used_seconds)) = reading.exhausted_at(limit_seconds) {
                // The clock that was charged is part of the evidence: under the
                // default policy this number is compute, not wall time, and a
                // message that calls it "foreground execution" misreads the run.
                return Some(crate::run_budget::RunBudgetExhaustion::SessionTime {
                    limit_seconds,
                    used_seconds,
                    clock: crate::run_budget::SessionTimeClock::of(reading.policy),
                });
            }
        }
        if let (Some(limit_micros), Some(used_micros)) = (
            self.budget.max_session_cost_micros,
            self.usage.exact_session_cost_micros(),
        ) && used_micros >= limit_micros
        {
            return Some(crate::run_budget::RunBudgetExhaustion::SessionCost {
                limit_micros,
                used_micros,
            });
        }
        None
    }

    pub(super) fn generation_budget(&self) -> GenerationBudget {
        GenerationBudget::for_context(
            self.budget.context_budget_tokens,
            self.budget.max_generation_duration,
            self.budget.max_streamed_chars,
        )
    }

    pub(super) async fn chat_stream_with_retry(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> std::result::Result<RetriedStream, ProviderRetryError> {
        self.chat_stream_with_retry_options(
            messages,
            tools,
            crate::provider::ProviderRequestOptions::default(),
            cancellation_token,
            sink,
        )
        .await
    }

    pub(super) async fn chat_stream_with_retry_options(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> std::result::Result<RetriedStream, ProviderRetryError> {
        self.chat_stream_with_retry_context(
            messages,
            tools,
            options,
            &crate::provider::ProviderRequestContext::default(),
            cancellation_token,
            sink,
        )
        .await
    }

    pub(super) async fn chat_stream_with_retry_context(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> std::result::Result<RetriedStream, ProviderRetryError> {
        self.chat_stream_with_retry_policy(
            messages,
            tools,
            RetryRequestPolicy {
                options,
                context,
                generation_budget: self.generation_budget(),
            },
            cancellation_token,
            sink,
        )
        .await
    }

    /// Bound hidden-summary generation without changing the foreground budget.
    pub(super) async fn chat_stream_with_retry_budget(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        generation_budget: GenerationBudget,
        cancellation_token: CancellationToken,
    ) -> std::result::Result<RetriedStream, ProviderRetryError> {
        self.chat_stream_with_retry_policy(
            messages,
            &[],
            RetryRequestPolicy {
                options: crate::provider::ProviderRequestOptions::default(),
                context: &crate::provider::ProviderRequestContext::default(),
                generation_budget,
            },
            cancellation_token,
            Arc::new(SilentSink),
        )
        .await
    }

    /// A long-running goal can outlive a transient outage, so its parent lane
    /// retries past the normal limit. Not when a fallback exists (the bounded
    /// policy hands over to it first), and never for rate/quota limits, which
    /// stay terminal rather than hidden.
    fn goal_retry_allowed(&self, err: &ProviderFailure) -> bool {
        self.goal_run_lease.is_some()
            && self.execution_lane.kind == ExecutionLaneKind::Parent
            && self.provider_fallback.is_none()
            && self.retry_backoff == RetryBackoff::Exponential
            // Failed attempts are metered after this retry sequence.
            // Keep bounded retries when an exact billed-token or
            // cost limit must be enforced between requests.
            && self.budget.max_session_billed_tokens.is_none()
            && self.budget.max_session_cost_micros.is_none()
            && !matches!(err, ProviderFailure::Decode { .. })
            && err.limit_kind().is_none()
    }

    async fn chat_stream_with_retry_policy(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
        policy: RetryRequestPolicy<'_>,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> std::result::Result<RetriedStream, ProviderRetryError> {
        let mut attempts = Vec::new();
        if let Some(exhaustion) = self.session_budget_exhaustion() {
            return Err(ProviderRetryError::new(
                anyhow::Error::new(exhaustion),
                attempts,
            ));
        }
        let base_budget = policy.generation_budget;
        let mut session_output_remaining = self.remaining_output_budget();
        loop {
            let (budget, output_exhaustion) =
                output_budget_for_attempt(base_budget, session_output_remaining);
            let attempt_cancellation = cancellation_token.child_token();
            // Set the retraction floor before the first delta: if this attempt
            // dies after streaming, `discard` withdraws exactly what it
            // streamed and nothing from earlier calls.
            sink.attempt_started();
            let attempt_sink = AttemptSink::new(sink.clone(), budget, attempt_cancellation);

            let started_at = std::time::Instant::now();
            let response = self
                .stream_attempt(
                    messages,
                    tools,
                    &policy,
                    budget,
                    output_exhaustion,
                    &attempt_sink,
                )
                .await;
            match response {
                StreamAttempt::Exhausted(exhaustion) => {
                    return Ok(budget_exit(
                        &attempt_sink,
                        attempts.len(),
                        started_at,
                        attempts,
                        exhaustion,
                    ));
                }
                StreamAttempt::Completed(response) => {
                    return Ok(Self::successful_stream(
                        response,
                        attempts,
                        started_at,
                        &attempt_sink,
                    ));
                }
                StreamAttempt::Failed(err) => {
                    let failure = FailedStreamAttempt {
                        err,
                        output: attempt_sink.discard(),
                        started_at,
                    };
                    if let Some(exit) = self
                        .retry_failed_stream(
                            failure,
                            &mut attempts,
                            &mut session_output_remaining,
                            &sink,
                            &cancellation_token,
                        )
                        .await?
                    {
                        return Ok(exit);
                    }
                }
            }
        }
    }

    fn remaining_output_budget(&self) -> Option<(usize, usize)> {
        self.budget.max_session_output_chars.map(|limit| {
            (
                limit,
                limit.saturating_sub(self.usage.session_output_chars()),
            )
        })
    }

    fn successful_stream(
        response: StreamedResponse,
        mut attempts: Vec<ProviderAttemptReport>,
        started_at: std::time::Instant,
        attempt_sink: &AttemptSink,
    ) -> RetriedStream {
        let output = attempt_sink.output();
        attempts.push(attempt_report(
            attempts.len() + 1,
            started_at.elapsed(),
            &output,
            &response,
        ));
        RetriedStream {
            response,
            attempts,
            budget_exhaustion: None,
        }
    }

    async fn stream_attempt(
        &mut self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
        policy: &RetryRequestPolicy<'_>,
        budget: GenerationBudget,
        output_exhaustion: crate::run_budget::RunBudgetExhaustion,
        attempt_sink: &Arc<AttemptSink>,
    ) -> StreamAttempt {
        let attempt_cancellation = &attempt_sink.cancellation;
        self.provider
            .set_tool_call_identity_store(self.tool_call_identities.clone());
        self.provider
            .set_native_replay_store(self.native_replay.clone());
        let provider_call = self.provider.chat_stream_with_context(
            messages,
            tools,
            policy.options,
            policy.context,
            attempt_cancellation.clone(),
            attempt_sink.clone(),
        );
        // Optional inactivity deadline from the generation budget.
        match with_idle_deadline(
            provider_call,
            budget.max_duration,
            attempt_sink,
            attempt_cancellation,
        )
        .await
        {
            None => {
                StreamAttempt::Exhausted(crate::run_budget::RunBudgetExhaustion::GenerationTime {
                    limit_seconds: budget.max_duration.map_or(0, |d| d.as_secs()),
                })
            }
            Some(_) if attempt_sink.budget_exceeded() => {
                StreamAttempt::Exhausted(output_exhaustion)
            }
            Some(Ok(response)) => StreamAttempt::Completed(response),
            Some(Err(error)) => StreamAttempt::Failed(error),
        }
    }
    async fn retry_failed_stream(
        &self,
        failure: FailedStreamAttempt,
        attempts: &mut Vec<ProviderAttemptReport>,
        session_output_remaining: &mut Option<(usize, usize)>,
        sink: &SharedSink,
        cancellation_token: &CancellationToken,
    ) -> std::result::Result<Option<RetriedStream>, ProviderRetryError> {
        let FailedStreamAttempt {
            output,
            err,
            started_at,
        } = failure;
        let attempt = attempts.len();
        // Compute the (owned) backoff while the borrow of `err` is
        // live, then fall through to retry; any non-retryable error
        // or exhausted budget returns `err` directly.
        let goal_retry = self.goal_retry_allowed(&err);
        // A used-up plan is no transient failure. The model-call boundary
        // decides between another provider, waiting for the reset and ending.
        let used_up = self.retry_backoff == RetryBackoff::Exponential
            && super::usage_wait::usage_reset(&err).is_some();
        let retry = match err.is_retryable() && !used_up {
            true if attempt < MAX_PROVIDER_RETRIES || goal_retry => Some((
                self.retry_backoff.delay(&err, attempt),
                retry_status_label(&err),
            )),
            _ => None,
        };
        attempts.push(failed_attempt_report(
            attempt + 1,
            started_at.elapsed(),
            &output,
            Some(&err),
            retry.map(|(delay, _)| delay),
        ));

        if let Some(exhaustion) = Self::charge_failed_attempt(session_output_remaining, output) {
            return Ok(Some(RetriedStream {
                response: generation_budget_response(),
                attempts: std::mem::take(attempts),
                budget_exhaustion: Some(exhaustion),
            }));
        }
        let Some((delay, retry_label)) = retry else {
            // A different provider needs a fresh request projection,
            // estimator, and context admission. The model-call
            // boundary owns failover after metering this provider's
            // failed attempts; transport retries reuse this request.
            return Err(terminal_retry_error(err, attempt, std::mem::take(attempts)));
        };
        sink.transient_status(&retry_status_message(
            retry_label,
            delay,
            attempt,
            goal_retry && attempt >= MAX_PROVIDER_RETRIES,
        ));
        tokio::select! {
            _ = cancellation_token.cancelled() => {
                return Ok(Some(RetriedStream {
                    response: StreamedResponse::interrupted(),
                    attempts:std::mem::take(attempts),
                    budget_exhaustion: None,
                }));
            }
            _ = sleep(delay) => {}
        }

        Ok(None)
    }

    fn charge_failed_attempt(
        remaining: &mut Option<(usize, usize)>,
        output: AttemptOutput,
    ) -> Option<crate::run_budget::RunBudgetExhaustion> {
        let (limit, remaining) = remaining.as_mut()?;
        *remaining = remaining.saturating_sub(
            output
                .assistant_chars
                .saturating_add(output.reasoning_chars),
        );
        (*remaining == 0).then_some(crate::run_budget::RunBudgetExhaustion::SessionOutput {
            limit_chars: *limit,
            used_chars: *limit,
        })
    }
}

/// Await `call`, giving up once the attempt's stream has been idle (no streamed
/// delta) for `max_duration`. Each delta advances the sink's idle floor, so a
/// generation that keeps producing output — however long in total — never
/// trips it; only a genuinely stalled stream does. `None` means the call
/// stalled: the attempt is cancelled. Without a deadline the call is unbounded
/// here; the stall guard and retry limits catch a stuck model instead.
async fn with_idle_deadline<T>(
    call: impl std::future::Future<Output = T>,
    max_duration: Option<Duration>,
    attempt_sink: &AttemptSink,
    attempt_cancellation: &CancellationToken,
) -> Option<T> {
    let Some(max_duration) = max_duration else {
        return Some(call.await);
    };
    let idle_deadline = async {
        loop {
            let idle = attempt_sink.idle_duration();
            if idle >= max_duration {
                break;
            }
            sleep(max_duration - idle).await;
        }
    };
    tokio::select! {
        response = call => Some(response),
        _ = idle_deadline => {
            attempt_cancellation.cancel();
            None
        }
    }
}

/// The error for a failure that will not be retried: provider rate/quota
/// limits become typed budget exhaustions, anything else passes through.
fn terminal_retry_error(
    err: ProviderFailure,
    attempt: usize,
    attempts: Vec<ProviderAttemptReport>,
) -> ProviderRetryError {
    let Some(limit) = err.limit_kind() else {
        return ProviderRetryError::new(err.into(), attempts);
    };
    let exhaustion = match limit {
        crate::provider::ProviderLimitKind::RateLimit => {
            crate::run_budget::RunBudgetExhaustion::ProviderRateLimit {
                attempts: attempt + 1,
                resets_at: super::usage_wait::usage_reset(&err),
            }
        }
        crate::provider::ProviderLimitKind::Quota => {
            crate::run_budget::RunBudgetExhaustion::ProviderQuota
        }
    };
    ProviderRetryError::new(anyhow::Error::new(exhaustion), attempts)
}

/// The transient status shown while waiting to retry `attempt` (0-based).
/// Goal retries past the normal limit are unbounded, so they show no total.
fn retry_status_message(
    label: &str,
    delay: Duration,
    attempt: usize,
    beyond_normal_limit: bool,
) -> String {
    let attempt = attempt + 1;
    let when = if delay.is_zero() {
        "immediately".to_string()
    } else {
        format!("in {}s", delay.as_secs())
    };
    if beyond_normal_limit {
        format!("[{label}] goal will retry {when} (attempt {attempt})")
    } else {
        format!("[{label}] retrying {when} (attempt {attempt}/{MAX_PROVIDER_RETRIES})")
    }
}

fn output_budget_for_attempt(
    mut budget: GenerationBudget,
    session_output_remaining: Option<(usize, usize)>,
) -> (GenerationBudget, crate::run_budget::RunBudgetExhaustion) {
    if let Some((limit_chars, remaining_chars)) = session_output_remaining
        && remaining_chars <= budget.max_streamed_chars
    {
        budget.max_streamed_chars = remaining_chars;
        return (
            budget,
            crate::run_budget::RunBudgetExhaustion::SessionOutput {
                limit_chars,
                used_chars: limit_chars,
            },
        );
    }
    (
        budget,
        crate::run_budget::RunBudgetExhaustion::ProviderOutput {
            limit_chars: budget.max_streamed_chars,
        },
    )
}

fn generation_budget_response() -> StreamedResponse {
    StreamedResponse {
        terminal: crate::provider::StreamTerminal::Incomplete(
            crate::provider::FinishReason::GenerationBudget,
        ),
        ..StreamedResponse::default()
    }
}

/// The generation-budget exit ritual shared by the timeout and output-cap
/// paths: discard the aborted attempt, record it in `attempts`, and return the
/// budget-exhausted stream. Centralized so no exit path can forget the
/// `attempt_report` push. (The `Err`-arm session-output exit is not routed here:
/// it already recorded a `failed_attempt_report` and only differs in the exhaustion.)
fn budget_exit(
    attempt_sink: &AttemptSink,
    attempt: usize,
    started_at: std::time::Instant,
    mut attempts: Vec<ProviderAttemptReport>,
    exhaustion: crate::run_budget::RunBudgetExhaustion,
) -> RetriedStream {
    let output = attempt_sink.discard();
    let response = generation_budget_response();
    attempts.push(attempt_report(
        attempt + 1,
        started_at.elapsed(),
        &output,
        &response,
    ));
    RetriedStream {
        response,
        attempts,
        budget_exhaustion: Some(exhaustion),
    }
}

fn attempt_report(
    attempt: usize,
    latency: Duration,
    output: &AttemptOutput,
    response: &StreamedResponse,
) -> ProviderAttemptReport {
    let outcome = match &response.terminal {
        crate::provider::StreamTerminal::Completed(_) => ProviderAttemptOutcome::Completed,
        crate::provider::StreamTerminal::Incomplete(_) => ProviderAttemptOutcome::Incomplete,
        crate::provider::StreamTerminal::Interrupted => ProviderAttemptOutcome::Interrupted,
    };
    ProviderAttemptReport {
        attempt,
        outcome,
        latency_ms: crate::util::time::duration_to_ms(latency),
        assistant_chars: output.assistant_chars,
        reasoning_chars: output.reasoning_chars,
        finish_reason: response.finish_reason().cloned(),
        error_class: None,
        backoff_ms: None,
        prompt_tokens: response.usage.map(|usage| u64::from(usage.prompt_tokens)),
        completion_tokens: response
            .usage
            .map(|usage| u64::from(usage.completion_tokens)),
        cache_read_input_tokens: response
            .usage
            .and_then(|usage| usage.input_cache)
            .map(|cache| cache.read_tokens),
        cache_creation_input_tokens: response
            .usage
            .and_then(|usage| usage.input_cache)
            .map(|cache| cache.creation_tokens),
        cache_measured_input_tokens: response
            .usage
            .and_then(|usage| usage.input_cache)
            .map(|cache| cache.total_input_tokens),
    }
}

fn failed_attempt_report(
    attempt: usize,
    latency: Duration,
    output: &AttemptOutput,
    error: Option<&ProviderFailure>,
    backoff: Option<Duration>,
) -> ProviderAttemptReport {
    ProviderAttemptReport {
        attempt,
        outcome: ProviderAttemptOutcome::Failed,
        latency_ms: crate::util::time::duration_to_ms(latency),
        assistant_chars: output.assistant_chars,
        reasoning_chars: output.reasoning_chars,
        finish_reason: None,
        error_class: Some(error.map_or("unclassified", retry_status_label).to_string()),
        backoff_ms: backoff.map(crate::util::time::duration_to_ms),
        prompt_tokens: None,
        completion_tokens: None,
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
        cache_measured_input_tokens: None,
    }
}

fn retry_status_label(error: &ProviderFailure) -> &'static str {
    if error.limit_kind() == Some(crate::provider::ProviderLimitKind::Quota) {
        return "provider quota";
    }
    match error {
        ProviderFailure::Http {
            code: crate::provider::ProviderErrorCode::RateLimit,
            ..
        }
        | ProviderFailure::Http { status: 429, .. } => "rate limit",
        ProviderFailure::Http {
            code: crate::provider::ProviderErrorCode::Overloaded,
            ..
        }
        | ProviderFailure::Http { status: 529, .. } => "provider overloaded",
        ProviderFailure::Http { .. } => "provider error",
        ProviderFailure::Transport { .. } => "transport error",
        ProviderFailure::Decode { .. } => "decode error",
        ProviderFailure::Configuration { .. } => "configuration error",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    struct CapturingSink {
        assistant: Mutex<String>,
        reasoning: Mutex<String>,
        attempt_floor: Mutex<(usize, usize)>,
        statuses: Mutex<Vec<String>>,
    }

    struct StreamingRetryProvider {
        attempts: AtomicUsize,
    }

    struct ConfigurationFailureProvider {
        attempts: Arc<AtomicUsize>,
    }

    struct CountingSuccessProvider {
        attempts: Arc<AtomicUsize>,
        content: &'static str,
    }

    struct StreamingFailureProvider {
        attempts: Arc<AtomicUsize>,
        failure: ProviderFailure,
    }

    struct CancellationProvider {
        attempts: Arc<AtomicUsize>,
    }

    struct RecordingBackupProvider {
        requests: Arc<Mutex<Vec<Vec<ChatCompletionRequestMessage>>>>,
        cache_key: Arc<Mutex<String>>,
        content: String,
    }

    struct CancelOnFailoverSink {
        cancellation: CancellationToken,
    }

    impl crate::output::OutputSink for CancelOnFailoverSink {
        fn status(&self, text: &str) {
            if text.starts_with("[provider failover]") {
                self.cancellation.cancel();
            }
        }
    }

    #[async_trait::async_trait]
    impl Provider for RecordingBackupProvider {
        fn set_conversation_cache_key(&mut self, key: &str) {
            *self.cache_key.lock().unwrap() = key.to_string();
        }

        async fn chat_stream_with_context(
            &self,
            messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _options: crate::provider::ProviderRequestOptions,
            _context: &crate::provider::ProviderRequestContext,
            _cancellation_token: CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.requests.lock().unwrap().push(messages.to_vec());
            sink.assistant_delta(&self.content);
            Ok(StreamedResponse {
                content: self.content.clone(),
                ..StreamedResponse::default()
            })
        }
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for StreamingRetryProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
            if attempt == 0 {
                sink.assistant_delta("abc");
                return Err(ProviderFailure::http(429, "retry", None));
            }
            sink.assistant_delta("def");
            Ok(StreamedResponse {
                terminal: crate::provider::StreamTerminal::Interrupted,
                ..StreamedResponse::default()
            })
        }
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for ConfigurationFailureProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            Err(ProviderFailure::configuration("missing credentials"))
        }
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for CountingSuccessProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            sink.assistant_delta(self.content);
            Ok(StreamedResponse {
                content: self.content.to_string(),
                terminal: crate::provider::StreamTerminal::Completed(
                    crate::provider::FinishReason::Stop,
                ),
                usage: Some(crate::provider::TokenUsage {
                    prompt_tokens: 3,
                    completion_tokens: 2,
                    input_cache: None,
                }),
                ..StreamedResponse::default()
            })
        }
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for StreamingFailureProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            sink.assistant_delta("discarded-primary");
            Err(self.failure.clone())
        }
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for CancellationProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            cancellation_token: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            cancellation_token.cancelled().await;
            Ok(StreamedResponse::interrupted())
        }
    }

    /// Streams `deltas` chunks, sleeping `step` between each. Used to prove a
    /// slow-but-progressing generation is never abandoned when its per-delta
    /// gap stays under the inactivity budget, even if its total runtime does
    /// not.
    struct SlowStreamingProvider {
        deltas: usize,
        step: Duration,
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for SlowStreamingProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            cancellation_token: CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            for _ in 0..self.deltas {
                sleep(self.step).await;
                if cancellation_token.is_cancelled() {
                    return Ok(StreamedResponse::interrupted());
                }
                sink.assistant_delta("x");
            }
            Ok(StreamedResponse {
                content: "x".repeat(self.deltas),
                terminal: crate::provider::StreamTerminal::Completed(
                    crate::provider::FinishReason::Stop,
                ),
                ..StreamedResponse::default()
            })
        }
    }

    /// Produces no output and never returns on its own — the inactivity
    /// deadline must abandon it.
    struct StallingProvider;

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for StallingProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            sleep(Duration::from_secs(3_600)).await;
            Ok(StreamedResponse::interrupted())
        }
    }

    impl crate::output::OutputSink for CapturingSink {
        fn assistant_delta(&self, text: &str) {
            self.assistant.lock().unwrap().push_str(text);
        }

        fn reasoning_delta(&self, text: &str) {
            self.reasoning.lock().unwrap().push_str(text);
        }

        fn attempt_started(&self) {
            *self.attempt_floor.lock().unwrap() = (
                self.assistant.lock().unwrap().len(),
                self.reasoning.lock().unwrap().len(),
            );
        }

        fn attempt_discarded(&self) {
            let (assistant, reasoning) = *self.attempt_floor.lock().unwrap();
            self.assistant.lock().unwrap().truncate(assistant);
            self.reasoning.lock().unwrap().truncate(reasoning);
        }

        fn status(&self, text: &str) {
            self.statuses.lock().unwrap().push(text.to_string());
        }
    }

    fn fallback_config(
        provider: Box<dyn Provider>,
        provider_id: &str,
        model: &str,
    ) -> crate::tool::SubagentProviderConfig {
        crate::tool::SubagentProviderConfig::new(
            provider,
            32_000,
            PromptEstimator::heuristic(),
            crate::subagent::provider_model_label(provider_id, model),
        )
        .with_active_model_identity(provider_id, model)
    }

    #[test]
    fn explicit_generation_limits_override_context_defaults() {
        let budget = GenerationBudget::for_context(128_000, Some(Duration::from_secs(7)), Some(9));

        assert_eq!(budget.max_duration, Some(Duration::from_secs(7)));
        assert_eq!(budget.max_streamed_chars, 9);
    }

    #[tokio::test]
    async fn hidden_generation_limit_does_not_change_the_foreground_budget() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut agent = Agent::new(
            Box::new(SlowStreamingProvider {
                deltas: 4,
                step: Duration::ZERO,
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        let foreground_budget = agent.generation_budget();
        let mut hidden_budget = foreground_budget;
        hidden_budget.max_streamed_chars = 2;
        let hidden = agent
            .chat_stream_with_retry_budget(&[], hidden_budget, cancellation.clone())
            .await
            .unwrap();
        assert!(hidden.budget_exhaustion.is_some());
        assert_eq!(hidden.attempts.len(), 1);
        assert!(
            hidden.response.content.is_empty(),
            "partial summary must be discarded"
        );
        assert!(!cancellation.is_cancelled());
        assert_eq!(agent.generation_budget(), foreground_budget);
        let foreground = agent
            .chat_stream_with_retry(&[], &[], cancellation, Arc::new(CapturingSink::default()))
            .await
            .unwrap();
        assert_eq!(foreground.response.content, "xxxx");
        assert!(foreground.budget_exhaustion.is_none());
    }

    #[test]
    fn generation_time_budget_is_off_by_default() {
        // No override and no env opt-in: there is no generation deadline at all.
        // A stuck model is the stall guard's job, not a wall-clock cap that
        // would also cut off a slow-but-streaming generation.
        let budget = GenerationBudget::for_context(128_000, None, None);

        assert_eq!(budget.max_duration, None);
    }

    #[tokio::test(start_paused = true)]
    async fn generation_deadline_resets_on_streamed_progress() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        // Six deltas 600ms apart run 3.6s in total — far past the 1s budget —
        // but no single gap between deltas reaches 1s, so the generation is
        // never abandoned.
        let provider = Box::new(SlowStreamingProvider {
            deltas: 6,
            step: Duration::from_millis(600),
        });
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_run_budget(crate::run_budget::RunBudget {
            max_generation_seconds: Some(1),
            ..crate::run_budget::RunBudget::default()
        });

        let stream = agent
            .chat_stream_with_retry(
                &[],
                &[],
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap();

        assert!(stream.budget_exhaustion.is_none());
        assert_eq!(stream.response.content, "xxxxxx");
    }

    #[tokio::test(start_paused = true)]
    async fn generation_deadline_abandons_a_stalled_stream() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let provider = Box::new(StallingProvider);
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_run_budget(crate::run_budget::RunBudget {
            max_generation_seconds: Some(1),
            ..crate::run_budget::RunBudget::default()
        });

        let stream = agent
            .chat_stream_with_retry(
                &[],
                &[],
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap();

        assert_eq!(
            stream.budget_exhaustion,
            Some(crate::run_budget::RunBudgetExhaustion::GenerationTime { limit_seconds: 1 })
        );
    }

    #[test]
    fn attempt_sink_enforces_exact_combined_char_cap_at_utf8_boundary() {
        let captured = Arc::new(CapturingSink::default());
        let cancellation = CancellationToken::new();
        let budget = GenerationBudget {
            max_duration: Some(Duration::from_secs(1)),
            max_streamed_chars: 5,
        };
        let sink = AttemptSink::new(captured.clone(), budget, cancellation.clone());

        sink.reasoning_delta("éé");
        sink.assistant_delta("abcd");

        assert_eq!(captured.reasoning.lock().unwrap().as_str(), "éé");
        assert_eq!(captured.assistant.lock().unwrap().as_str(), "abc");
        assert_eq!(sink.output().reasoning_chars, 2);
        assert_eq!(sink.output().assistant_chars, 3);
        assert!(sink.budget_exceeded());
        assert!(cancellation.is_cancelled());
    }

    #[test]
    fn session_output_remaining_tightens_attempt_budget_and_reason() {
        let base = GenerationBudget {
            max_duration: Some(Duration::from_secs(1)),
            max_streamed_chars: 100,
        };

        let (budget, reason) = output_budget_for_attempt(base, Some((1_000, 25)));

        assert_eq!(budget.max_streamed_chars, 25);
        assert_eq!(
            reason,
            crate::run_budget::RunBudgetExhaustion::SessionOutput {
                limit_chars: 1_000,
                used_chars: 1_000,
            }
        );
    }

    #[test]
    fn per_call_output_budget_wins_when_it_is_lower_than_session_remaining() {
        let base = GenerationBudget {
            max_duration: Some(Duration::from_secs(1)),
            max_streamed_chars: 100,
        };

        let (budget, reason) = output_budget_for_attempt(base, Some((1_000, 250)));

        assert_eq!(budget.max_streamed_chars, 100);
        assert_eq!(
            reason,
            crate::run_budget::RunBudgetExhaustion::ProviderOutput { limit_chars: 100 }
        );
    }

    #[tokio::test]
    async fn retry_attempts_share_one_exact_session_output_allowance() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let provider = Box::new(StreamingRetryProvider {
            attempts: AtomicUsize::new(0),
        });
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_retry_backoff(RetryBackoff::Immediate);
        agent.set_run_budget(crate::run_budget::RunBudget {
            max_output_chars: Some(100),
            max_session_output_chars: Some(5),
            ..crate::run_budget::RunBudget::default()
        });

        let error = agent
            .run(
                "test",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap_err();

        assert_eq!(
            error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
            Some(&crate::run_budget::RunBudgetExhaustion::SessionOutput {
                limit_chars: 5,
                used_chars: 5,
            })
        );
        assert_eq!(agent.session_budget_usage().output_chars, 5);
    }

    #[tokio::test(start_paused = true)]
    async fn active_goal_recovers_after_more_than_the_normal_retry_limit() {
        struct RecoveringProvider(AtomicUsize);
        #[async_trait::async_trait]
        impl crate::provider::test_utils::ScriptedProvider for RecoveringProvider {
            async fn stream(
                &self,
                _messages: &[ChatCompletionRequestMessage],
                _tools: &[async_openai::types::chat::ChatCompletionTool],
                _cancellation: CancellationToken,
                _sink: SharedSink,
            ) -> crate::provider::ProviderResult<StreamedResponse> {
                if self.0.fetch_add(1, Ordering::Relaxed) < MAX_PROVIDER_RETRIES + 2 {
                    Err(ProviderFailure::http(500, "temporary outage", None))
                } else {
                    Ok(StreamedResponse {
                        content: "recovered".into(),
                        ..StreamedResponse::default()
                    })
                }
            }
        }
        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut agent = Agent::new(
            Box::new(RecoveringProvider(AtomicUsize::new(0))),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent
            .goal
            .set("Keep working through transient outages")
            .await
            .unwrap();
        agent.goal_run_lease = agent.goal.active_run_lease().await;
        let stream = agent
            .chat_stream_with_retry(
                &[],
                &[],
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap();
        assert_eq!(stream.response.content, "recovered");
        assert_eq!(stream.attempts.len(), MAX_PROVIDER_RETRIES + 3);
    }

    #[test]
    fn exponential_retry_delay_stays_bounded_for_long_running_goals() {
        let failure = ProviderFailure::http(500, "temporary outage", None);
        assert_eq!(
            RetryBackoff::Exponential.delay(&failure, 1000),
            Duration::from_secs(64)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn goal_outages_keep_bounded_retries_with_billed_usage_limits() {
        for budget in [
            crate::run_budget::RunBudget {
                max_session_billed_tokens: Some(100_000),
                ..crate::run_budget::RunBudget::default()
            },
            crate::run_budget::RunBudget {
                max_session_cost_micros: Some(1_000_000),
                ..crate::run_budget::RunBudget::default()
            },
        ] {
            let fixture = crate::tool::test_utils::TestFixture::new();
            let attempts = Arc::new(AtomicUsize::new(0));
            let mut agent = Agent::new(
                Box::new(StreamingFailureProvider {
                    attempts: attempts.clone(),
                    failure: ProviderFailure::http(500, "temporary outage", None),
                }),
                Arc::new(ToolRegistry::new()),
                Arc::new(ToolRegistry::new()),
                fixture.read_tracker.clone(),
                String::new(),
                fixture.project_root.clone(),
            )
            .unwrap();
            agent.goal.set("Keep working").await.unwrap();
            agent.goal_run_lease = agent.goal.active_run_lease().await;
            agent.set_run_budget(budget);
            assert!(
                agent
                    .chat_stream_with_retry(
                        &[],
                        &[],
                        CancellationToken::new(),
                        Arc::new(CapturingSink::default())
                    )
                    .await
                    .is_err()
            );
            assert_eq!(attempts.load(Ordering::Relaxed), MAX_PROVIDER_RETRIES + 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn persistent_decode_errors_do_not_retry_forever_for_a_goal() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: attempts.clone(),
                failure: ProviderFailure::stream_decode("invalid response"),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.goal.set("Keep working").await.unwrap();
        agent.goal_run_lease = agent.goal.active_run_lease().await;
        assert!(
            agent
                .chat_stream_with_retry(
                    &[],
                    &[],
                    CancellationToken::new(),
                    Arc::new(CapturingSink::default())
                )
                .await
                .is_err()
        );
        assert_eq!(attempts.load(Ordering::Relaxed), MAX_PROVIDER_RETRIES + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn persistent_goal_outage_remains_interruptible() {
        struct CancelRetry(CancellationToken);
        impl crate::output::OutputSink for CancelRetry {
            fn status(&self, text: &str) {
                if text.contains("goal will retry") {
                    self.0.cancel();
                }
            }
        }
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: attempts.clone(),
                failure: ProviderFailure::http(500, "temporary outage", None),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.goal.set("Keep working").await.unwrap();
        agent.goal_run_lease = agent.goal.active_run_lease().await;
        let cancellation = CancellationToken::new();
        let result = agent
            .chat_stream_with_retry(
                &[],
                &[],
                cancellation.clone(),
                Arc::new(CancelRetry(cancellation)),
            )
            .await
            .unwrap();
        assert!(matches!(
            result.response.terminal,
            crate::provider::StreamTerminal::Interrupted
        ));
        assert_eq!(attempts.load(Ordering::Relaxed), MAX_PROVIDER_RETRIES + 1);
    }

    #[tokio::test]
    async fn configuration_failure_is_not_retried() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = Box::new(ConfigurationFailureProvider {
            attempts: attempts.clone(),
        });
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_retry_backoff(RetryBackoff::Immediate);

        let error = agent
            .run(
                "test",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap_err();

        assert!(error.to_string().contains("missing credentials"));
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn permanent_failure_switches_immediately_and_backup_is_sticky() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let primary_attempts = Arc::new(AtomicUsize::new(0));
        let backup_attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: primary_attempts.clone(),
                failure: ProviderFailure::configuration("bad primary"),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_provider_fallback(fallback_config(
            Box::new(CountingSuccessProvider {
                attempts: backup_attempts.clone(),
                content: "backup",
            }),
            "backup-provider",
            "backup-model",
        ));
        let sink = Arc::new(CapturingSink::default());

        for _ in 0..2 {
            agent
                .run("hello", CancellationToken::new(), sink.clone())
                .await
                .expect("backup succeeds");
        }

        assert_eq!(primary_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(backup_attempts.load(Ordering::Relaxed), 2);
        assert_eq!(sink.assistant.lock().unwrap().as_str(), "backupbackup");
        assert_eq!(
            sink.statuses.lock().unwrap().as_slice(),
            ["[provider failover] switching to backup-provider:backup-model"]
        );
    }

    #[tokio::test]
    async fn activating_fallback_preserves_a_nested_backup() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut agent = Agent::new(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        let last = fallback_config(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            "last-provider",
            "last-model",
        );
        let middle = fallback_config(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            "middle-provider",
            "middle-model",
        )
        .with_backup(Some(last));
        agent.set_provider_fallback(middle);

        assert_eq!(
            agent.activate_provider_fallback().as_deref(),
            Some("middle-provider:middle-model")
        );
        assert_eq!(
            agent.activate_provider_fallback().as_deref(),
            Some("last-provider:last-model")
        );
        assert_eq!(agent.activate_provider_fallback(), None);
    }

    #[tokio::test]
    async fn chained_failover_resets_attempts_and_reaches_final_provider() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let primary_attempts = Arc::new(AtomicUsize::new(0));
        let middle_attempts = Arc::new(AtomicUsize::new(0));
        let final_attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: primary_attempts.clone(),
                failure: ProviderFailure::transport("primary reset"),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_retry_backoff(RetryBackoff::Immediate);
        let final_config = fallback_config(
            Box::new(CountingSuccessProvider {
                attempts: final_attempts.clone(),
                content: "final-success",
            }),
            "final-provider",
            "final-model",
        );
        let middle_config = fallback_config(
            Box::new(StreamingFailureProvider {
                attempts: middle_attempts.clone(),
                failure: ProviderFailure::transport("middle reset"),
            }),
            "middle-provider",
            "middle-model",
        )
        .with_backup(Some(final_config));
        agent.set_provider_fallback(middle_config);
        let sink = Arc::new(CapturingSink::default());

        let response = agent
            .run("hello", CancellationToken::new(), sink.clone())
            .await
            .expect("final fallback succeeds");

        assert_eq!(
            response,
            AgentRunResult::Completed("final-success".to_string())
        );
        assert_eq!(
            primary_attempts.load(Ordering::Relaxed),
            MAX_PROVIDER_RETRIES + 1
        );
        assert_eq!(
            middle_attempts.load(Ordering::Relaxed),
            MAX_PROVIDER_RETRIES + 1,
            "retry counter resets after switching providers"
        );
        assert_eq!(final_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(sink.assistant.lock().unwrap().as_str(), "final-success");
        let statuses = sink.statuses.lock().unwrap();
        let failovers = statuses
            .iter()
            .filter(|status| status.starts_with("[provider failover]"))
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(
            failovers,
            [
                "[provider failover] switching to middle-provider:middle-model",
                "[provider failover] switching to final-provider:final-model",
            ]
        );
    }

    #[tokio::test]
    async fn transient_primary_exhausts_retries_before_failover() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let primary_attempts = Arc::new(AtomicUsize::new(0));
        let backup_attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: primary_attempts.clone(),
                failure: ProviderFailure::transport("reset"),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_retry_backoff(RetryBackoff::Immediate);
        agent.set_provider_fallback(fallback_config(
            Box::new(CountingSuccessProvider {
                attempts: backup_attempts.clone(),
                content: "recovered",
            }),
            "backup-provider",
            "backup-model",
        ));
        let sink = Arc::new(CapturingSink::default());

        agent
            .run("hello", CancellationToken::new(), sink.clone())
            .await
            .expect("backup succeeds after retries");

        assert_eq!(
            primary_attempts.load(Ordering::Relaxed),
            MAX_PROVIDER_RETRIES + 1
        );
        assert_eq!(backup_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(sink.assistant.lock().unwrap().as_str(), "recovered");
    }

    #[tokio::test]
    async fn sustained_rate_limit_returns_a_persistable_terminal_reason() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: attempts.clone(),
                failure: ProviderFailure::http(429, "requests per minute exceeded", None),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_retry_backoff(RetryBackoff::Immediate);

        let error = agent
            .run(
                "test",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap_err();

        assert_eq!(
            error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
            Some(&crate::run_budget::RunBudgetExhaustion::ProviderRateLimit {
                attempts: MAX_PROVIDER_RETRIES + 1,
                resets_at: None,
            })
        );
        assert_eq!(attempts.load(Ordering::Relaxed), MAX_PROVIDER_RETRIES + 1);
    }

    #[tokio::test]
    async fn provider_quota_wall_stops_without_retries() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(StreamingFailureProvider {
                attempts: attempts.clone(),
                failure: ProviderFailure::http(429, "code=insufficient_quota", None),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();

        let error = agent
            .run(
                "test",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap_err();

        assert_eq!(
            error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
            Some(&crate::run_budget::RunBudgetExhaustion::ProviderQuota)
        );
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn cancellation_never_activates_backup() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let primary_attempts = Arc::new(AtomicUsize::new(0));
        let backup_attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(CancellationProvider {
                attempts: primary_attempts.clone(),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_provider_fallback(fallback_config(
            Box::new(CountingSuccessProvider {
                attempts: backup_attempts.clone(),
                content: "must-not-run",
            }),
            "backup-provider",
            "backup-model",
        ));
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let response = agent
            .chat_stream_with_retry(&[], &[], cancellation, Arc::new(CapturingSink::default()))
            .await
            .expect("cancellation is an interrupted response")
            .response;

        assert!(response.is_interrupted());
        assert_eq!(primary_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(backup_attempts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn successful_fallback_turn_is_attributed_to_backup_model() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut agent = Agent::builder(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .active_model_identity(ActiveModelIdentity {
            provider_id: "primary-provider".parse().unwrap(),
            model: "primary-model".to_string(),
        })
        .build()
        .unwrap();
        agent.set_provider_fallback(fallback_config(
            Box::new(CountingSuccessProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
                content: "done",
            }),
            "backup-provider",
            "backup-model",
        ));

        agent
            .run(
                "hello",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .expect("backup completes run");

        let turn = agent.usage_turns().last().expect("usage turn");
        assert_eq!(turn.provider_id.as_deref(), Some("backup-provider"));
        assert_eq!(turn.model.as_deref(), Some("backup-model"));
        let turns = agent.usage_turns();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].provider_id.as_deref(), Some("primary-provider"));
        assert_eq!(turns[0].model.as_deref(), Some("primary-model"));
        assert_eq!(turns[0].provider_attempts.len(), 1);
        assert_eq!(
            turns[0].provider_attempts[0].outcome,
            ProviderAttemptOutcome::Failed
        );
        assert_eq!(turns[1].provider_attempts.len(), 1);
    }

    #[tokio::test]
    async fn fallback_rejects_a_high_confidence_prompt_that_cannot_fit() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut agent = Agent::builder(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .context_budget_tokens(120_000)
        .build()
        .unwrap();
        agent.set_provider_fallback(crate::tool::SubagentProviderConfig::new(
            Box::new(RecordingBackupProvider {
                requests: requests.clone(),
                cache_key: Arc::new(Mutex::new(String::new())),
                content: "must not run".to_string(),
            }),
            1,
            PromptEstimator::for_tests("gpt-5.5", TokenCounterKind::Tiktoken, None),
            "tiny-backup".to_string(),
        ));

        let error = agent
            .run(
                "hello",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .expect_err("the fallback must pass its own admission check");

        assert!(format!("{error:#}").contains("exceeds context window 1"));
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(agent.usage_turns().len(), 1, "no phantom backup invocation");
    }

    #[tokio::test]
    async fn cancellation_at_failover_does_not_admit_a_backup_request() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let primary_attempts = Arc::new(AtomicUsize::new(0));
        let backup_attempts = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(ConfigurationFailureProvider {
                attempts: primary_attempts.clone(),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_provider_fallback(fallback_config(
            Box::new(CountingSuccessProvider {
                attempts: backup_attempts.clone(),
                content: "must not run",
            }),
            "backup-provider",
            "backup-model",
        ));
        let cancellation = CancellationToken::new();

        let result = agent
            .run(
                "hello",
                cancellation.clone(),
                Arc::new(CancelOnFailoverSink { cancellation }),
            )
            .await
            .unwrap();

        assert_eq!(result, AgentRunResult::Interrupted(String::new()));
        assert_eq!(primary_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(backup_attempts.load(Ordering::Relaxed), 0);
        assert_eq!(agent.usage_turns().len(), 1);
    }

    #[tokio::test]
    async fn fallback_compacts_with_its_estimator_before_sending_any_request() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let cache_key = Arc::new(Mutex::new(String::new()));
        let estimator = PromptEstimator::for_tests("gpt-5.5", TokenCounterKind::Tiktoken, None);
        let mut agent = Agent::builder(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .context_budget_tokens(120_000)
        .build()
        .unwrap();
        agent.set_provider_fallback(crate::tool::SubagentProviderConfig::new(
            Box::new(RecordingBackupProvider {
                requests: requests.clone(),
                cache_key: cache_key.clone(),
                content: "backup".to_string(),
            }),
            32_000,
            estimator.clone(),
            "small-backup".to_string(),
        ));
        let history = (0..30)
            .map(|index| {
                (
                    "user".to_string(),
                    format!("message {index} {}", "old evidence ".repeat(1_000)),
                )
            })
            .collect::<Vec<_>>();
        agent.restore_text_history(&history).await.unwrap();

        let result = agent
            .run_current_context(CancellationToken::new(), Arc::new(CapturingSink::default()))
            .await
            .expect("the smaller backup can use compacted history");

        assert_eq!(result, AgentRunResult::Completed("backup".to_string()));
        assert_eq!(
            cache_key.lock().unwrap().as_str(),
            agent.conversation_cache_key
        );
        let requests = requests.lock().unwrap().clone();
        assert!(!requests.is_empty());
        for request in &requests {
            let estimate = estimator.estimate_prompt(request, &[]).await;
            assert_eq!(estimate.confidence, EstimateConfidence::High);
            assert!(estimate.input_tokens + agent.output_reserve_tokens() <= 32_000);
        }
        assert!(requests.last().unwrap().iter().any(|message| {
            describe_message_full(message)
                .1
                .contains("# Compacted Context Summary")
        }));
        assert!(!agent.compaction_events.is_empty());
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

    #[tokio::test]
    async fn fallback_uses_its_own_generation_limit() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut agent = Agent::builder(
            Box::new(ConfigurationFailureProvider {
                attempts: Arc::new(AtomicUsize::new(0)),
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .context_budget_tokens(120_000)
        .build()
        .unwrap();
        agent.set_provider_fallback(crate::tool::SubagentProviderConfig::new(
            Box::new(RecordingBackupProvider {
                requests: requests.clone(),
                cache_key: Arc::new(Mutex::new(String::new())),
                content: "x".repeat(75_000),
            }),
            32_000,
            PromptEstimator::heuristic(),
            "small-backup".to_string(),
        ));
        let sink = Arc::new(CapturingSink::default());

        let error = agent
            .run("hello", CancellationToken::new(), sink.clone())
            .await
            .unwrap_err();

        assert_eq!(
            error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
            Some(&crate::run_budget::RunBudgetExhaustion::ProviderOutput {
                limit_chars: 64_000
            })
        );
        assert_eq!(
            requests.lock().unwrap().len(),
            2,
            "the bounded lower-effort retry also uses the backup limit"
        );
        assert!(
            sink.assistant.lock().unwrap().is_empty(),
            "aborted output was withdrawn"
        );
        assert_eq!(
            agent.usage_turns().last().unwrap().provider_attempts[0].assistant_chars,
            64_000
        );
    }

    #[tokio::test]
    async fn exact_session_cost_budget_stops_before_provider_call() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = Box::new(ConfigurationFailureProvider {
            attempts: attempts.clone(),
        });
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.restore_usage_totals(100, 10, Some(5_000_000), Some(5_000_000), None);
        agent.set_run_budget(crate::run_budget::RunBudget {
            max_session_cost_micros: Some(5_000_000),
            ..crate::run_budget::RunBudget::default()
        });

        let error = agent
            .run(
                "test",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap_err();

        assert_eq!(
            error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
            Some(&crate::run_budget::RunBudgetExhaustion::SessionCost {
                limit_micros: 5_000_000,
                used_micros: 5_000_000,
            })
        );
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn incomplete_session_cost_never_claims_exact_exhaustion() {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = Box::new(ConfigurationFailureProvider {
            attempts: attempts.clone(),
        });
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.restore_usage_totals(100, 10, Some(5_000_000), Some(5_000_000), None);
        agent.usage.record(
            None,
            None,
            crate::agent::usage_ledger::UsageTurnDiagnostics::default(),
        );
        agent.set_run_budget(crate::run_budget::RunBudget {
            max_session_cost_micros: Some(5_000_000),
            ..crate::run_budget::RunBudget::default()
        });

        let error = agent
            .run(
                "test",
                CancellationToken::new(),
                Arc::new(CapturingSink::default()),
            )
            .await
            .unwrap_err();

        assert!(error.to_string().contains("missing credentials"));
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn retry_status_message_shows_the_bound_only_for_normal_retries() {
        assert_eq!(
            retry_status_message("rate limit", Duration::ZERO, 0, false),
            format!("[rate limit] retrying immediately (attempt 1/{MAX_PROVIDER_RETRIES})")
        );
        assert_eq!(
            retry_status_message("transport error", Duration::from_secs(4), 1, false),
            format!("[transport error] retrying in 4s (attempt 2/{MAX_PROVIDER_RETRIES})")
        );
        assert_eq!(
            retry_status_message("provider error", Duration::ZERO, 5, true),
            "[provider error] goal will retry immediately (attempt 6)"
        );
        assert_eq!(
            retry_status_message("provider error", Duration::from_secs(30), 5, true),
            "[provider error] goal will retry in 30s (attempt 6)"
        );
    }
}
