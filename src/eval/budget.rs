use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::agent::{ExecutionLaneKind, UsageTurnReport, UsageTurnStatus};

use super::{UsageReport, millis_u64};

/// Optional efficiency limits declared at suite or task scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EvalBudgets {
    pub max_logical_turns: Option<usize>,
    pub max_provider_attempts: Option<usize>,
    pub max_duration_ms: Option<u64>,
    pub max_prompt_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub max_uncached_prompt_tokens: Option<u64>,
    pub max_cost_micros: Option<u64>,
    pub max_completion_tokens_per_turn: Option<u64>,
    pub max_missing_usage_turns: Option<usize>,
    pub min_post_warmup_cache_percent: Option<u64>,
    pub cache_warmup_turns: Option<usize>,
    pub max_unmeasured_post_warmup_cache_turns: Option<usize>,
    pub max_reads_per_unchanged_path: Option<usize>,
}

impl EvalBudgets {
    pub(crate) fn overlay(self, task: Self) -> Self {
        Self {
            max_logical_turns: task.max_logical_turns.or(self.max_logical_turns),
            max_provider_attempts: task.max_provider_attempts.or(self.max_provider_attempts),
            max_duration_ms: task.max_duration_ms.or(self.max_duration_ms),
            max_prompt_tokens: task.max_prompt_tokens.or(self.max_prompt_tokens),
            max_completion_tokens: task.max_completion_tokens.or(self.max_completion_tokens),
            max_uncached_prompt_tokens: task
                .max_uncached_prompt_tokens
                .or(self.max_uncached_prompt_tokens),
            max_cost_micros: task.max_cost_micros.or(self.max_cost_micros),
            max_completion_tokens_per_turn: task
                .max_completion_tokens_per_turn
                .or(self.max_completion_tokens_per_turn),
            max_missing_usage_turns: task
                .max_missing_usage_turns
                .or(self.max_missing_usage_turns),
            min_post_warmup_cache_percent: task
                .min_post_warmup_cache_percent
                .or(self.min_post_warmup_cache_percent),
            cache_warmup_turns: task.cache_warmup_turns.or(self.cache_warmup_turns),
            max_unmeasured_post_warmup_cache_turns: task
                .max_unmeasured_post_warmup_cache_turns
                .or(self.max_unmeasured_post_warmup_cache_turns),
            max_reads_per_unchanged_path: task
                .max_reads_per_unchanged_path
                .or(self.max_reads_per_unchanged_path),
        }
    }
}

/// Observed task metrics used by the budget evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EvalMetricsReport {
    pub logical_turns: usize,
    pub provider_attempts: usize,
    pub unaccounted_retry_attempts: usize,
    pub duration_ms: u64,
    pub uncached_prompt_tokens: u64,
    pub max_completion_tokens_per_turn: u64,
    pub missing_usage_turns: usize,
    pub missing_prompt_token_turns: usize,
    pub missing_completion_token_turns: usize,
    pub missing_uncached_token_turns: usize,
    pub missing_cost_turns: usize,
    pub post_warmup_cache_percent: Option<u64>,
    pub unmeasured_post_warmup_cache_turns: usize,
    pub max_reads_per_unchanged_path: usize,
    pub inspection_executed: usize,
    pub inspection_reused: usize,
    pub inspection_rejected: usize,
    pub inspection_returned_chars: usize,
    pub inspection_avoided_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bash_for_reading_percent: Option<usize>,
    pub read_paths: Vec<EvalReadPathReport>,
}

/// Per-path read attempts and final admission outcomes. Raw argument shapes
/// make range variation visible in live-eval reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EvalReadPathReport {
    pub path: String,
    pub attempts: usize,
    pub executed: usize,
    pub reused: usize,
    pub rejected: usize,
    pub failed: usize,
    pub arguments: Vec<String>,
}

impl EvalMetricsReport {
    pub(crate) fn from_run(
        turns: &[UsageTurnReport],
        logical_turns: usize,
        provider_attempts: usize,
        elapsed: std::time::Duration,
        max_reads_per_unchanged_path: usize,
        read_paths: Vec<EvalReadPathReport>,
        warmup_turns: usize,
    ) -> Self {
        let uncached_prompt_tokens = turns
            .iter()
            .map(|turn| {
                turn.cache_measured_input_tokens
                    .or(turn.prompt_tokens)
                    .unwrap_or(0)
                    .saturating_sub(turn.cache_read_input_tokens.unwrap_or(0))
            })
            .sum();
        let (cache_percent, unmeasured_cache_turns) =
            post_warmup_cache_coverage(turns, warmup_turns);
        Self {
            logical_turns,
            provider_attempts,
            unaccounted_retry_attempts: turns
                .iter()
                .map(|turn| turn.provider_attempts.len().saturating_sub(1))
                .sum(),
            duration_ms: millis_u64(elapsed),
            uncached_prompt_tokens,
            max_completion_tokens_per_turn: turns
                .iter()
                .filter_map(|turn| turn.completion_tokens)
                .max()
                .unwrap_or(0),
            missing_usage_turns: turns
                .iter()
                .filter(|turn| turn.status == UsageTurnStatus::Missing)
                .count(),
            missing_prompt_token_turns: turns
                .iter()
                .filter(|turn| turn.prompt_tokens.is_none())
                .count(),
            missing_completion_token_turns: turns
                .iter()
                .filter(|turn| turn.completion_tokens.is_none())
                .count(),
            missing_uncached_token_turns: turns
                .iter()
                .filter(|turn| {
                    turn.cache_measured_input_tokens
                        .or(turn.prompt_tokens)
                        .is_none()
                })
                .count(),
            missing_cost_turns: turns
                .iter()
                .filter(|turn| turn.turn_cost_micros.is_none())
                .count(),
            post_warmup_cache_percent: cache_percent,
            unmeasured_post_warmup_cache_turns: unmeasured_cache_turns,
            max_reads_per_unchanged_path,
            inspection_executed: turns.iter().map(|turn| turn.inspection_executed).sum(),
            inspection_reused: turns.iter().map(|turn| turn.inspection_reused).sum(),
            inspection_rejected: turns.iter().map(|turn| turn.inspection_rejected).sum(),
            inspection_returned_chars: turns
                .iter()
                .map(|turn| turn.inspection_returned_chars)
                .sum(),
            inspection_avoided_chars: turns.iter().map(|turn| turn.inspection_avoided_chars).sum(),
            bash_for_reading_percent: None,
            read_paths,
        }
    }
}

/// Declared limits, observed metrics, and all violations for one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EvalBudgetReport {
    pub declared: EvalBudgets,
    pub metrics: EvalMetricsReport,
    pub violations: Vec<String>,
}

impl EvalBudgetReport {
    pub(crate) fn evaluate(
        declared: EvalBudgets,
        metrics: EvalMetricsReport,
        usage: UsageReport,
    ) -> Self {
        let mut violations = Vec::new();
        Self::check_limits(&declared, &metrics, &usage, &mut violations);
        Self::check_measurements(&declared, &metrics, &usage, &mut violations);
        Self {
            declared,
            metrics,
            violations,
        }
    }
    fn check_limits(
        declared: &EvalBudgets,
        metrics: &EvalMetricsReport,
        usage: &UsageReport,
        violations: &mut Vec<String>,
    ) {
        check_max(
            violations,
            "logical turns",
            metrics.logical_turns as u64,
            declared.max_logical_turns.map(|value| value as u64),
        );
        check_max(
            violations,
            "provider attempts",
            metrics.provider_attempts as u64,
            declared.max_provider_attempts.map(|value| value as u64),
        );
        check_max(
            violations,
            "duration (ms)",
            metrics.duration_ms,
            declared.max_duration_ms,
        );
        check_max(
            violations,
            "prompt tokens",
            usage.prompt_tokens,
            declared.max_prompt_tokens,
        );
        check_max(
            violations,
            "completion tokens",
            usage.completion_tokens,
            declared.max_completion_tokens,
        );
        check_max(
            violations,
            "uncached prompt tokens",
            metrics.uncached_prompt_tokens,
            declared.max_uncached_prompt_tokens,
        );
        check_max(
            violations,
            "completion tokens in one turn",
            metrics.max_completion_tokens_per_turn,
            declared.max_completion_tokens_per_turn,
        );
        check_max(
            violations,
            "missing usage turns",
            metrics.missing_usage_turns as u64,
            declared.max_missing_usage_turns.map(|value| value as u64),
        );
        check_max(
            violations,
            "reads per unchanged path",
            metrics.max_reads_per_unchanged_path as u64,
            declared
                .max_reads_per_unchanged_path
                .map(|value| value as u64),
        );
        check_max(
            violations,
            "unmeasured post-warmup cache turns",
            metrics.unmeasured_post_warmup_cache_turns as u64,
            declared
                .max_unmeasured_post_warmup_cache_turns
                .map(|value| value as u64),
        );
    }
    fn check_measurements(
        declared: &EvalBudgets,
        metrics: &EvalMetricsReport,
        usage: &UsageReport,
        violations: &mut Vec<String>,
    ) {
        for (label, missing, configured) in [
            (
                "prompt tokens",
                metrics.missing_prompt_token_turns,
                declared.max_prompt_tokens.is_some(),
            ),
            (
                "completion tokens",
                metrics.missing_completion_token_turns,
                declared.max_completion_tokens.is_some()
                    || declared.max_completion_tokens_per_turn.is_some(),
            ),
            (
                "uncached prompt tokens",
                metrics.missing_uncached_token_turns,
                declared.max_uncached_prompt_tokens.is_some(),
            ),
        ] {
            if configured && missing > 0 {
                violations.push(format!(
                    "{label} budget cannot be verified: usage missing for {missing} turn(s)"
                ));
            }
        }

        if metrics.unaccounted_retry_attempts > 0
            && (declared.max_prompt_tokens.is_some()
                || declared.max_completion_tokens.is_some()
                || declared.max_uncached_prompt_tokens.is_some()
                || declared.max_completion_tokens_per_turn.is_some()
                || declared.max_cost_micros.is_some())
        {
            violations.push(format!("token or cost budget cannot be verified: {} earlier retry attempt(s) are not included in usage totals", metrics.unaccounted_retry_attempts));
        }

        if let Some(maximum) = declared.max_cost_micros {
            match usage.cost_micros {
                Some(actual) => check_max(violations, "cost (micros)", actual, Some(maximum)),
                None => violations.push(format!(
                    "cost is unavailable, so maximum {maximum} micros cannot be verified"
                )),
            }
            if metrics.missing_cost_turns > 0 {
                violations.push(format!(
                    "cost budget cannot be verified: cost missing for {} turn(s)",
                    metrics.missing_cost_turns
                ));
            }
        }
        if let Some(minimum) = declared.min_post_warmup_cache_percent {
            match metrics.post_warmup_cache_percent {
                Some(actual) if actual < minimum => violations.push(format!(
                    "post-warmup cache was {actual}%, below minimum {minimum}%"
                )),
                Some(_) => {}
                None => violations.push(format!(
                    "post-warmup cache is unavailable, so minimum {minimum}% cannot be verified"
                )),
            }
        }
    }

    pub(crate) fn passed(&self) -> bool {
        self.violations.is_empty()
    }
}

fn check_max(violations: &mut Vec<String>, label: &str, actual: u64, maximum: Option<u64>) {
    if let Some(maximum) = maximum
        && actual > maximum
    {
        violations.push(format!("{label} was {actual}, above maximum {maximum}"));
    }
}

fn post_warmup_cache_coverage(
    turns: &[UsageTurnReport],
    warmup_turns: usize,
) -> (Option<u64>, usize) {
    let mut lane_seen = HashMap::<(ExecutionLaneKind, &str), usize>::new();
    let mut read_tokens = 0u64;
    let mut measured_tokens = 0u64;
    let mut unmeasured = 0;
    for turn in turns {
        let seen = lane_seen
            .entry((turn.lane_kind, turn.lane_id.as_str()))
            .or_default();
        *seen += 1;
        if *seen <= warmup_turns {
            continue;
        }
        unmeasured += turn.provider_attempts.len().saturating_sub(1);
        if turn.cache_measured_input_tokens.is_none() || turn.cache_read_input_tokens.is_none() {
            unmeasured += 1;
        }
        let Some(measured) = turn.cache_measured_input_tokens else {
            continue;
        };
        read_tokens = read_tokens.saturating_add(turn.cache_read_input_tokens.unwrap_or(0));
        measured_tokens = measured_tokens.saturating_add(measured);
    }
    (
        read_tokens.saturating_mul(100).checked_div(measured_tokens),
        unmeasured,
    )
}

#[cfg(test)]
fn post_warmup_cache_percent(turns: &[UsageTurnReport], warmup_turns: usize) -> Option<u64> {
    post_warmup_cache_coverage(turns, warmup_turns).0
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn usage_turn_fixture() -> UsageTurnReport {
        use crate::agent::Agent;
        use crate::output::StdoutSink;
        use crate::tool::{ToolRegistry, test_utils::TestFixture};
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        let fixture = TestFixture::new();
        let script = serde_json::from_value(serde_json::json!({"final_response":"Done."})).unwrap();
        let provider = crate::eval::mock::MockEvalProvider::new(script, 0);
        let mut agent = Agent::new(
            Box::new(provider),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent
            .run(
                "Explain this",
                CancellationToken::new(),
                Arc::new(StdoutSink),
            )
            .await
            .unwrap();
        agent.context_report().usage_turns.remove(0)
    }

    #[tokio::test]
    async fn cache_floor_uses_whole_percent_after_independent_lane_warmups() {
        let template = usage_turn_fixture().await;
        let rows = [
            (ExecutionLaneKind::Parent, "a", 100, 100),
            (ExecutionLaneKind::Subagent, "a", 100, 100),
            (ExecutionLaneKind::Subagent, "b", 100, 100),
            (ExecutionLaneKind::Parent, "a", 30, 100),
            (ExecutionLaneKind::Subagent, "a", 0, 200),
        ];
        let turns = rows
            .into_iter()
            .map(|(kind, id, read, measured)| {
                let mut turn = template.clone();
                turn.lane_kind = kind;
                turn.lane_id = id.to_string();
                turn.cache_read_input_tokens = Some(read);
                turn.cache_measured_input_tokens = Some(measured);
                turn
            })
            .collect::<Vec<_>>();
        let metrics =
            EvalMetricsReport::from_run(&turns, 5, 5, std::time::Duration::ZERO, 0, Vec::new(), 1);
        assert_eq!(metrics.post_warmup_cache_percent, Some(10));
        let report = EvalBudgetReport::evaluate(
            EvalBudgets {
                min_post_warmup_cache_percent: Some(65),
                ..EvalBudgets::default()
            },
            metrics,
            UsageReport {
                prompt_tokens: 600,
                completion_tokens: 0,
                total_tokens: 600,
                cost_micros: None,
            },
        );
        assert!(!report.passed());
        assert_eq!(
            report.violations,
            ["post-warmup cache was 10%, below minimum 65%"]
        );
    }

    #[tokio::test]
    async fn cache_floor_accepts_a_sufficient_hit_rate_and_rejects_missing_measurement() {
        let mut turn = usage_turn_fixture().await;
        turn.cache_read_input_tokens = Some(75);
        turn.cache_measured_input_tokens = Some(100);
        let metrics = EvalMetricsReport::from_run(
            &[turn.clone()],
            1,
            1,
            std::time::Duration::ZERO,
            0,
            Vec::new(),
            0,
        );
        assert_eq!(metrics.post_warmup_cache_percent, Some(75));
        let declared = EvalBudgets {
            min_post_warmup_cache_percent: Some(65),
            ..EvalBudgets::default()
        };
        let usage = UsageReport {
            prompt_tokens: 100,
            completion_tokens: 0,
            total_tokens: 100,
            cost_micros: None,
        };
        assert!(EvalBudgetReport::evaluate(declared, metrics, usage).passed());
        for measured in [None, Some(0)] {
            turn.cache_measured_input_tokens = measured;
            let metrics = EvalMetricsReport::from_run(
                &[turn.clone()],
                1,
                1,
                std::time::Duration::ZERO,
                0,
                Vec::new(),
                0,
            );
            assert_eq!(metrics.post_warmup_cache_percent, None);
            assert!(!EvalBudgetReport::evaluate(declared, metrics, usage).passed());
        }
        assert_eq!(post_warmup_cache_percent(&[turn], 1), None);
    }

    #[tokio::test]
    async fn cache_coverage_limit_counts_unmeasured_turns_after_each_lane_warmup() {
        let mut measured = usage_turn_fixture().await;
        measured.cache_measured_input_tokens = Some(100);
        measured.cache_read_input_tokens = Some(90);
        let mut missing = measured.clone();
        missing.cache_measured_input_tokens = None;
        let turns = [missing.clone(), measured.clone(), missing.clone()];
        let metrics =
            EvalMetricsReport::from_run(&turns, 3, 3, std::time::Duration::ZERO, 0, Vec::new(), 1);
        assert_eq!(metrics.post_warmup_cache_percent, Some(90));
        assert_eq!(metrics.unmeasured_post_warmup_cache_turns, 1);
        let usage = UsageReport {
            prompt_tokens: 100,
            completion_tokens: 0,
            total_tokens: 100,
            cost_micros: None,
        };
        let strict = EvalBudgets {
            min_post_warmup_cache_percent: Some(65),
            max_unmeasured_post_warmup_cache_turns: Some(0),
            ..EvalBudgets::default()
        };
        assert!(!EvalBudgetReport::evaluate(strict, metrics.clone(), usage).passed());
        let permissive = EvalBudgets {
            max_unmeasured_post_warmup_cache_turns: Some(1),
            ..strict
        };
        assert!(EvalBudgetReport::evaluate(permissive, metrics, usage).passed());
        missing.lane_kind = ExecutionLaneKind::Subagent;
        assert_eq!(post_warmup_cache_coverage(&[measured, missing], 1).1, 0);
    }

    #[tokio::test]
    async fn token_limits_cannot_pass_with_missing_usage() {
        let mut turn = usage_turn_fixture().await;
        turn.status = UsageTurnStatus::Interrupted;
        turn.prompt_tokens = None;
        turn.completion_tokens = None;
        turn.cache_measured_input_tokens = None;
        let metrics =
            EvalMetricsReport::from_run(&[turn], 1, 1, std::time::Duration::ZERO, 0, Vec::new(), 0);
        let usage = UsageReport {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cost_micros: None,
        };
        assert!(
            EvalBudgetReport::evaluate(EvalBudgets::default(), metrics.clone(), usage).passed()
        );
        for budgets in [
            EvalBudgets {
                max_prompt_tokens: Some(100),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_completion_tokens: Some(100),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_completion_tokens_per_turn: Some(100),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_uncached_prompt_tokens: Some(100),
                ..EvalBudgets::default()
            },
        ] {
            let result = EvalBudgetReport::evaluate(budgets, metrics.clone(), usage);
            assert!(!result.passed(), "{budgets:?}");
            assert!(
                result
                    .violations
                    .iter()
                    .any(|message| message.contains("cannot be verified"))
            );
        }
    }

    #[tokio::test]
    async fn partial_cost_cannot_satisfy_budget() {
        let mut measured = usage_turn_fixture().await;
        measured.cache_measured_input_tokens = Some(100);
        measured.cache_read_input_tokens = Some(90);
        measured.turn_cost_micros = Some(1);
        let mut missing = measured.clone();
        missing.cache_measured_input_tokens = None;
        missing.turn_cost_micros = None;
        let metrics = EvalMetricsReport::from_run(
            &[measured.clone(), missing.clone()],
            2,
            2,
            std::time::Duration::ZERO,
            0,
            Vec::new(),
            0,
        );
        let usage = UsageReport {
            prompt_tokens: 200,
            completion_tokens: 10,
            total_tokens: 210,
            cost_micros: Some(1),
        };
        let report = EvalBudgetReport::evaluate(
            EvalBudgets {
                max_cost_micros: Some(100),
                ..EvalBudgets::default()
            },
            metrics,
            usage,
        );
        assert!(!report.passed());
        assert!(
            report
                .violations
                .iter()
                .any(|message| message.contains("cost budget cannot be verified"))
        );
    }

    #[tokio::test]
    async fn successful_retry_does_not_hide_unaccounted_attempt() {
        let mut turn = usage_turn_fixture().await;
        let mut failed = turn.provider_attempts.last().cloned().unwrap();
        failed.outcome = crate::agent::ProviderAttemptOutcome::Failed;
        failed.prompt_tokens = None;
        failed.completion_tokens = None;
        turn.provider_attempts.insert(0, failed);
        turn.cache_measured_input_tokens = Some(100);
        turn.cache_read_input_tokens = Some(90);
        turn.turn_cost_micros = Some(1);
        let metrics =
            EvalMetricsReport::from_run(&[turn], 1, 2, std::time::Duration::ZERO, 0, Vec::new(), 0);
        assert_eq!(metrics.unaccounted_retry_attempts, 1);
        assert_eq!(metrics.unmeasured_post_warmup_cache_turns, 1);
        let usage = UsageReport {
            prompt_tokens: 100,
            completion_tokens: 10,
            total_tokens: 110,
            cost_micros: Some(1),
        };
        for budgets in [
            EvalBudgets {
                max_prompt_tokens: Some(1000),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_completion_tokens: Some(1000),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_uncached_prompt_tokens: Some(1000),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_completion_tokens_per_turn: Some(1000),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_cost_micros: Some(1000),
                ..EvalBudgets::default()
            },
            EvalBudgets {
                max_unmeasured_post_warmup_cache_turns: Some(0),
                ..EvalBudgets::default()
            },
        ] {
            assert!(
                !EvalBudgetReport::evaluate(budgets, metrics.clone(), usage).passed(),
                "{budgets:?}"
            );
        }
        assert!(EvalBudgetReport::evaluate(EvalBudgets::default(), metrics, usage).passed());
    }

    #[test]
    fn task_budgets_overlay_suite_defaults() {
        let suite = EvalBudgets {
            max_logical_turns: Some(10),
            max_prompt_tokens: Some(1_000),
            ..EvalBudgets::default()
        };
        let task = EvalBudgets {
            max_logical_turns: Some(4),
            ..EvalBudgets::default()
        };

        let merged = suite.overlay(task);

        assert_eq!(merged.max_logical_turns, Some(4));
        assert_eq!(merged.max_prompt_tokens, Some(1_000));
    }

    #[test]
    fn budget_report_collects_every_violation() {
        let declared = EvalBudgets {
            max_logical_turns: Some(2),
            max_prompt_tokens: Some(50),
            max_cost_micros: Some(10),
            ..EvalBudgets::default()
        };
        let metrics = EvalMetricsReport {
            logical_turns: 3,
            provider_attempts: 3,
            unaccounted_retry_attempts: 0,
            duration_ms: 1,
            uncached_prompt_tokens: 60,
            max_completion_tokens_per_turn: 5,
            missing_usage_turns: 0,
            missing_prompt_token_turns: 0,
            missing_completion_token_turns: 0,
            missing_uncached_token_turns: 0,
            missing_cost_turns: 0,
            post_warmup_cache_percent: None,
            unmeasured_post_warmup_cache_turns: 0,
            max_reads_per_unchanged_path: 1,
            inspection_executed: 0,
            inspection_reused: 0,
            inspection_rejected: 0,
            inspection_returned_chars: 0,
            inspection_avoided_chars: 0,
            bash_for_reading_percent: None,
            read_paths: Vec::new(),
        };
        let usage = UsageReport {
            prompt_tokens: 60,
            completion_tokens: 5,
            total_tokens: 65,
            cost_micros: None,
        };

        let report = EvalBudgetReport::evaluate(declared, metrics, usage);

        assert_eq!(report.violations.len(), 3);
    }
}
