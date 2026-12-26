//! Request admission for a single foreground wave. All sibling futures are
//! polled by join_all on one task. The meter is dropped with that future,
//! including on cancellation, and detached tasks never inherit it.

use std::cell::Cell;

use super::{Agent, UsageTurn};
use crate::run_budget::{ChildBudget, RunBudgetExhaustion};

struct Wave {
    allowance: ChildBudget,
    tokens: Cell<u64>,
    micros: Cell<u64>,
}

tokio::task_local! {
    static WAVE: Wave;
}

/// Meter `count` children together against one allowance.
pub(crate) async fn run_wave<F: Future>(
    allowance: ChildBudget,
    count: usize,
    calls: F,
) -> F::Output {
    if count < 2 || (allowance.billed_tokens.is_none() && allowance.cost_micros.is_none()) {
        return calls.await;
    }
    let wave = Wave {
        allowance,
        tokens: Cell::new(0),
        micros: Cell::new(0),
    };
    WAVE.scope(wave, calls).await
}

/// A single response can exceed its reservation. Charge fresh provider
/// turns immediately so other lanes see the overrun before requesting more.
/// Settling or replaying an existing ledger must never charge it again.
pub(super) fn charge(turn: &UsageTurn) {
    let _ = WAVE.try_with(|wave| {
        if let (Some(prompt), Some(completion)) = (turn.prompt_tokens, turn.completion_tokens) {
            wave.tokens.set(
                wave.tokens
                    .get()
                    .saturating_add(prompt)
                    .saturating_add(completion),
            );
        }
        if let Some(cost) = turn.turn_cost_micros {
            wave.micros.set(wave.micros.get().saturating_add(cost));
        }
    });
}

pub(super) fn exhaustion() -> Option<RunBudgetExhaustion> {
    WAVE.try_with(|wave| {
        let used_tokens = wave.tokens.get();
        if let Some(limit_tokens) = wave.allowance.billed_tokens
            && used_tokens >= limit_tokens
        {
            return Some(RunBudgetExhaustion::SessionBilledTokens {
                limit_tokens,
                used_tokens,
            });
        }
        let used_micros = wave.micros.get();
        if let Some(limit_micros) = wave.allowance.cost_micros
            && used_micros >= limit_micros
        {
            return Some(RunBudgetExhaustion::SessionCost {
                limit_micros,
                used_micros,
            });
        }
        None
    })
    .ok()
    .flatten()
}

impl Agent {
    pub(super) fn remaining_child_budget(&self) -> crate::run_budget::ChildBudget {
        let billed_tokens = self.budget.max_session_billed_tokens.and_then(|limit| {
            self.usage
                .exact_session_billed_tokens()
                .map(|used| limit.saturating_sub(used))
        });
        let cost_micros = self.budget.max_session_cost_micros.and_then(|limit| {
            self.usage
                .exact_session_cost_micros()
                .map(|used| limit.saturating_sub(used))
        });
        let incomplete = (self.budget.max_session_billed_tokens.is_some()
            && billed_tokens.is_none())
            || (self.budget.max_session_cost_micros.is_some() && cost_micros.is_none());
        crate::run_budget::ChildBudget {
            billed_tokens,
            cost_micros,
            incomplete,
            width: Some(if incomplete {
                1
            } else {
                self.budget.max_parallel_subagents
            }),
        }
    }
}
