//! Independent reviewers for a caller that decides itself what to ask and
//! what to do with the answers.

use tokio_util::sync::CancellationToken;

use super::Agent;
use crate::tool::ReviewerRun;

impl Agent {
    /// Runs the reviewers side by side and returns their answers in order.
    /// Their usage counts in this session, and they share what is left of its
    /// budget. `finished` learns the index of each one that is done.
    pub(crate) async fn run_reviewers(
        &mut self,
        runs: Vec<ReviewerRun>,
        cancellation: &CancellationToken,
        finished: &(dyn Fn(usize) + Sync),
    ) -> Vec<anyhow::Result<String>> {
        let Some(runner) = self.subagent_runner.clone() else {
            return runs
                .iter()
                .map(|_| Err(anyhow::anyhow!("This session cannot start reviewers.")))
                .collect();
        };
        let budget = self.remaining_child_budget();
        let count = runs.len();
        let outputs =
            futures::future::join_all(runs.into_iter().enumerate().map(|(index, run)| {
                let review =
                    runner.run_reviewer(run, cancellation.clone(), budget.share(index, count));
                async move {
                    let output = review.await;
                    finished(index);
                    output
                }
            }))
            .await;
        outputs
            .into_iter()
            .map(|(result, usage, turns, _)| {
                self.absorb_usage_totals(usage);
                self.absorb_usage_turns(&turns);
                result
            })
            .collect()
    }
}
