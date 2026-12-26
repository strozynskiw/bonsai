//! Waiting for a provider's usage limit to reset.
//!
//! Plans refill at a time the provider reports. An interactive turn stays open
//! until then and sends the refused request once more, so nothing the turn did
//! is lost. A quota that only a payment lifts has no such time and never waits.

use super::*;
use std::time::SystemTime;

/// A requested delay above this is a used-up plan, not request pacing.
const PACING_LIMIT: Duration = Duration::from_secs(2 * 60);
/// Covers a five-hour window. A weekly limit ends the turn instead.
const INTERACTIVE_LIMIT: Duration = Duration::from_secs(12 * 60 * 60);
/// How often the clock is read. A suspended computer notices the reset this
/// soon after it wakes.
const TICK: Duration = Duration::from_secs(15);
/// Time a network gets to come back after the computer woke up.
const WAKE_GRACE: Duration = Duration::from_secs(10);

/// Whether a turn may stay open until a usage limit resets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum UsageLimitWait {
    #[default]
    Never,
    UpTo(Duration),
}

impl UsageLimitWait {
    /// The policy for surfaces with a person who can see and stop the wait.
    pub(crate) const fn interactive() -> Self {
        Self::UpTo(INTERACTIVE_LIMIT)
    }

    fn allows(self, delay: Duration) -> bool {
        matches!(self, Self::UpTo(limit) if delay <= limit)
    }
}

/// When the limit behind `error` resets, as Unix seconds. `None` for pacing
/// delays, which ordinary retries handle, and for limits without a time.
pub(super) fn usage_reset(error: &ProviderFailure) -> Option<i64> {
    if error.limit_kind() != Some(crate::provider::ProviderLimitKind::RateLimit) {
        return None;
    }
    let delay = error.retry_after_secs()?;
    (delay > PACING_LIMIT.as_secs())
        .then(|| unix_now().saturating_add(i64::try_from(delay).unwrap_or(i64::MAX)))
}

/// How a wait for the reset ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UsageWait {
    Reset,
    Cancelled,
    /// No wait took place; the refusal stands.
    Declined,
}

impl Agent {
    /// Set whether turns stay open until a usage limit resets.
    pub(crate) fn set_usage_limit_wait(&mut self, wait: UsageLimitWait) {
        self.usage_limit_wait = wait;
    }

    /// Keep the turn open until the limit behind `error` resets, if the policy
    /// and the run's time limit allow it. The time counts as waiting, never as
    /// active compute.
    pub(super) async fn wait_for_usage_reset(
        &self,
        error: &anyhow::Error,
        sink: &SharedSink,
        cancellation: &CancellationToken,
    ) -> UsageWait {
        let Some(crate::run_budget::RunBudgetExhaustion::ProviderRateLimit {
            resets_at: Some(resets_at),
            ..
        }) = error.downcast_ref()
        else {
            return UsageWait::Declined;
        };
        let delay = Duration::from_secs(u64::try_from(resets_at - unix_now()).unwrap_or(0));
        // A subagent reports the limit; its parent then waits for both.
        if self.execution_lane.kind != ExecutionLaneKind::Parent
            || !self.usage_limit_wait.allows(delay)
            || self.budget.max_run_duration.is_some_and(|run| delay >= run)
        {
            return UsageWait::Declined;
        }
        let at = crate::util::time::local_moment(*resets_at);
        sink.status(&format!(
            "Usage limit reached. This turn continues at {at}. To go on with another model now, \
             stop the turn and choose one with /model."
        ));
        let span = self.timing.begin(
            crate::timing::TimingCategory::Queue,
            crate::timing::TimingLane::Parent,
            None,
            Some("usage limit"),
        );
        let ended = tokio::select! {
            () = cancellation.cancelled() => UsageWait::Cancelled,
            () = sleep_until_reset(delay, |left| {
                sink.thinking(&format!("Usage limit · {left}"));
            }) => UsageWait::Reset,
        };
        self.timing.end(span);
        ended
    }
}

/// Sleep for `delay` by whichever clock gets there first. The monotonic clock
/// stands still while a computer sleeps, and the wall clock can be set back.
async fn sleep_until_reset(delay: Duration, mut show: impl FnMut(&str)) {
    let started = tokio::time::Instant::now();
    let started_wall = SystemTime::now();
    let mut shown = String::new();
    loop {
        let awake = started.elapsed();
        let wall = started_wall.elapsed().unwrap_or_default();
        let left = delay.saturating_sub(awake.max(wall));
        if left.is_zero() {
            if wall > awake + TICK {
                sleep(WAKE_GRACE).await;
            }
            return;
        }
        let label = time_left(left);
        if label != shown {
            show(&label);
            shown = label;
        }
        sleep(left.min(TICK)).await;
    }
}

/// Whole minutes left, rounded up: "3h 12m left".
fn time_left(left: Duration) -> String {
    let minutes = left.as_secs().div_ceil(60).max(1);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes}m left"),
        (hours, 0) => format!("{hours}h left"),
        (hours, minutes) => format!("{hours}h {minutes}m left"),
    }
}

fn unix_now() -> i64 {
    crate::util::time::now_ms() / 1_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_budget::RunBudgetExhaustion;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Refuses the first `refusals` requests with `failure`, then answers.
    struct LimitedProvider {
        calls: Arc<AtomicUsize>,
        refusals: usize,
        failure: ProviderFailure,
    }

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for LimitedProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            if self.calls.fetch_add(1, Ordering::SeqCst) < self.refusals {
                return Err(self.failure.clone());
            }
            Ok(StreamedResponse {
                content: "Finished.".into(),
                terminal: crate::provider::StreamTerminal::Completed(
                    crate::provider::FinishReason::Stop,
                ),
                ..StreamedResponse::default()
            })
        }
    }

    #[derive(Default)]
    struct WaitSink {
        notices: std::sync::Mutex<Vec<String>>,
        progress: std::sync::Mutex<Vec<String>>,
        waiting: tokio::sync::Notify,
    }

    impl crate::output::OutputSink for WaitSink {
        fn status(&self, text: &str) {
            self.notices.lock().unwrap().push(text.to_string());
        }
        fn thinking(&self, text: &str) {
            if text.starts_with("Usage limit") {
                self.progress.lock().unwrap().push(text.to_string());
                self.waiting.notify_one();
            }
        }
    }

    struct Setup {
        agent: Agent,
        calls: Arc<AtomicUsize>,
        sink: Arc<WaitSink>,
        _fixture: crate::tool::test_utils::TestFixture,
    }

    fn limit(retry_after_secs: Option<u64>) -> ProviderFailure {
        ProviderFailure::http(429, "The usage limit has been reached", retry_after_secs)
    }

    fn setup(refusals: usize, failure: ProviderFailure) -> Setup {
        let fixture = crate::tool::test_utils::TestFixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut agent = Agent::new(
            Box::new(LimitedProvider {
                calls: calls.clone(),
                refusals,
                failure,
            }),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_usage_limit_wait(UsageLimitWait::interactive());
        Setup {
            agent,
            calls,
            sink: Arc::new(WaitSink::default()),
            _fixture: fixture,
        }
    }

    impl Setup {
        async fn run(&mut self) -> Result<AgentRunResult> {
            self.agent
                .run(
                    "What is a bonsai?",
                    CancellationToken::new(),
                    self.sink.clone(),
                )
                .await
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    fn reset_of(error: &anyhow::Error) -> Option<i64> {
        match error.downcast_ref::<RunBudgetExhaustion>() {
            Some(RunBudgetExhaustion::ProviderRateLimit { resets_at, .. }) => *resets_at,
            other => panic!("expected a usage limit, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_limit_with_a_reset_time_waits_and_continues_once() {
        let mut test = setup(1, limit(Some(5 * 60 * 60)));
        let started = tokio::time::Instant::now();
        let result = test.run().await.unwrap();
        assert!(
            matches!(&result, AgentRunResult::Completed(text) if text == "Finished."),
            "{result:?}"
        );
        assert_eq!(
            test.calls(),
            2,
            "one refused request and one after the reset"
        );
        assert!(started.elapsed() >= Duration::from_secs(5 * 60 * 60 - 1));
        let notices = test.sink.notices.lock().unwrap();
        assert_eq!(
            notices
                .iter()
                .filter(|n| n.contains("continues at"))
                .count(),
            1
        );
        let progress = test.sink.progress.lock().unwrap();
        assert!(progress[0].contains("5h left"), "{}", progress[0]);
        assert!(progress.last().unwrap().contains("· 1m left"));
        assert_eq!(
            progress.len(),
            5 * 60,
            "the countdown changes once a minute"
        );
        // Session time budgets see a wait, between two separate requests.
        let timing = test.agent.timing.snapshot();
        let intervals = |category| {
            timing
                .categories
                .iter()
                .find(|row| row.category == category)
                .map_or(0, |row| row.interval_count)
        };
        assert_eq!(intervals(crate::timing::TimingCategory::Queue), 1);
        assert_eq!(intervals(crate::timing::TimingCategory::ModelRequest), 2);
        assert_eq!(timing.open_interval_count, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_limit_that_is_still_active_after_the_reset_stops() {
        let mut test = setup(usize::MAX, limit(Some(600)));
        let error = test.run().await.unwrap_err();
        assert_eq!(test.calls(), 2);
        assert!(reset_of(&error).is_some());
        assert!(error.to_string().contains("usage limit"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_known_and_near_reset_is_worth_a_wait() {
        // A week is too long, and headless runs wait only when asked to.
        for (wait, hours) in [
            (UsageLimitWait::interactive(), 7 * 24),
            (UsageLimitWait::Never, 1),
            (UsageLimitWait::UpTo(Duration::from_secs(60)), 1),
        ] {
            let mut test = setup(1, limit(Some(hours * 60 * 60)));
            test.agent.set_usage_limit_wait(wait);
            let error = test.run().await.unwrap_err();
            assert_eq!(test.calls(), 1, "{wait:?} {hours}");
            assert!(reset_of(&error).is_some());
            assert!(test.sink.progress.lock().unwrap().is_empty());
        }
        // Without a time, ordinary short retries are all there is.
        let mut test = setup(usize::MAX, limit(None));
        let error = test.run().await.unwrap_err();
        assert_eq!(reset_of(&error), None);
        assert!(test.sink.progress.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn exhausted_credit_never_waits() {
        for failure in [
            ProviderFailure::http(402, "Payment required", Some(600)),
            ProviderFailure::http(429, "code=insufficient_quota", Some(600)),
        ] {
            let mut test = setup(usize::MAX, failure);
            let error = test.run().await.unwrap_err();
            assert_eq!(
                error.downcast_ref::<RunBudgetExhaustion>(),
                Some(&RunBudgetExhaustion::ProviderQuota)
            );
            assert_eq!(test.calls(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_time_limit_shorter_than_the_wait_ends_the_turn() {
        let mut test = setup(1, limit(Some(3_600)));
        test.agent.set_run_budget(crate::run_budget::RunBudget {
            max_run_seconds: Some(900),
            ..crate::run_budget::RunBudget::default()
        });
        assert!(reset_of(&test.run().await.unwrap_err()).is_some());
        assert_eq!(test.calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_the_wait_is_an_ordinary_interruption() {
        let mut test = setup(1, limit(Some(3_600)));
        let cancellation = CancellationToken::new();
        let (sink, stop) = (test.sink.clone(), cancellation.clone());
        let stopper = tokio::spawn(async move {
            sink.waiting.notified().await;
            stop.cancel();
        });
        let result = test
            .agent
            .run("What is a bonsai?", cancellation, test.sink.clone())
            .await
            .unwrap();
        stopper.await.unwrap();
        assert!(matches!(result, AgentRunResult::Interrupted(_)));
        assert_eq!(test.calls(), 1);
        // The same session goes on with the next message.
        let result = test.run().await.unwrap();
        assert!(matches!(result, AgentRunResult::Completed(_)), "{result:?}");
    }

    #[test]
    fn the_time_left_reads_in_hours_and_minutes() {
        for (seconds, label) in [
            (1, "1m left"),
            (61, "2m left"),
            (3_600, "1h left"),
            (3_601, "1h 1m left"),
            (11_520, "3h 12m left"),
        ] {
            assert_eq!(time_left(Duration::from_secs(seconds)), label);
        }
    }
}
