//! Related read-only tasks declared together in one `agent` call.
//!
//! The whole graph is checked before anything starts. Tasks then run as soon
//! as the ones they build on have succeeded, under the same concurrency and
//! spending limits as separate delegations in one turn.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use futures::stream::{FuturesUnordered, StreamExt as _};
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::catalog::{SubagentRunLimits, grantable_agent_tool};
use super::runner::{SubagentRunSpec, SubagentRunner};
use super::tool::AgentTool;
use crate::agent::{UsageTotals, UsageTurn};
use crate::output::{SharedSink, ToolExecutionStatus};
use crate::run_budget::{ChildBudget, MAX_CONCURRENT_SUBAGENTS};
use crate::tool::read_evidence::DelegatedReadEvidence;
use crate::tool::schema::{array_property, object};
use crate::tool::{ToolOutput, ToolRegistry, ToolWorkspaceEffect};

pub(super) const MAX_TASKS: usize = 16;
const MAX_ID_CHARS: usize = 40;
/// Shared by all the findings one task receives.
const MAX_FINDINGS_CHARS: usize = 40_000;

/// Whether an `agent` call declares a batch rather than one delegation.
pub(crate) fn declares_batch(args: &serde_json::Value) -> bool {
    batch_len(args).is_some()
}

/// The number of tasks an `agent` call declares, or `None` for a single one.
pub(crate) fn batch_len(args: &serde_json::Value) -> Option<usize> {
    let tasks = args.get("tasks")?.as_array()?;
    (!tasks.is_empty()).then_some(tasks.len())
}

/// One declared task. Unknown fields are refused: a misspelt `after` or limit
/// would otherwise start a task too early or let it run without its cap.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskArgs {
    id: String,
    agent: String,
    prompt: String,
    #[serde(default)]
    expect: Option<String>,
    #[serde(default)]
    after: Option<Vec<String>>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    limits: Option<TaskLimits>,
}

/// Caps the parent sets for one task. The agent's own limits and the task's
/// share of the session allowance still apply, so these only ever narrow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TaskLimits {
    turns: Option<usize>,
    seconds: Option<u64>,
    tokens: Option<u64>,
    cost_usd: Option<f64>,
}

impl TaskLimits {
    fn check(&self) -> Result<()> {
        ensure!(
            self.turns != Some(0) && self.seconds != Some(0) && self.tokens != Some(0),
            "limits must be greater than zero"
        );
        ensure!(
            self.cost_usd.is_none_or(|cost| cost.is_finite()) && self.cost_micros() != Some(0),
            "limits.cost_usd must be at least 0.000001"
        );
        Ok(())
    }

    fn cost_micros(&self) -> Option<u64> {
        // The cast saturates, and sends negative amounts to zero.
        self.cost_usd
            .map(|cost| (cost * 1_000_000.0).round() as u64)
    }

    fn narrow(&self, limits: &mut SubagentRunLimits) {
        if let Some(turns) = self.turns {
            limits.max_iterations = limits.max_iterations.min(turns);
        }
        if let Some(seconds) = self.seconds {
            limits.timeout = limits.timeout.min(Duration::from_secs(seconds));
        }
    }
}

/// Every request carries this schema, and most never use it. So it spells out
/// the optional fields in words, and [`TaskArgs`] refuses what does not fit.
pub(super) fn tasks_schema() -> serde_json::Value {
    let text = || json!({"type": "string"});
    array_property(
        "Replaces agent and prompt when read-only tasks need each other's answers. Optional: \
after [ids], expect, tools, limits {turns, seconds, tokens, cost_usd}.",
        object([("id", text()), ("agent", text()), ("prompt", text())], &[]),
    )
}

/// A checked task, ready to start once every task in `after` has succeeded.
struct PlannedTask {
    id: String,
    spec: SubagentRunSpec,
    after: Vec<usize>,
    limits: TaskLimits,
}

/// Check ids and dependencies, and return each task's prerequisites by
/// position.
fn check_graph(tasks: &[TaskArgs]) -> Result<Vec<Vec<usize>>> {
    ensure!(
        tasks.len() >= 2,
        "`tasks` needs at least two tasks. Use `agent` and `prompt` for a single one."
    );
    ensure!(
        tasks.len() <= MAX_TASKS,
        "`tasks` holds {} tasks, and at most {MAX_TASKS} can run in one batch.",
        tasks.len()
    );
    let mut positions = BTreeMap::new();
    for (index, task) in tasks.iter().enumerate() {
        ensure!(
            !task.id.is_empty()
                && task.id.chars().count() <= MAX_ID_CHARS
                && task
                    .id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')),
            "Task id {:?} must be 1 to {MAX_ID_CHARS} letters, digits, '-', '_' or '.'.",
            task.id
        );
        ensure!(
            positions.insert(task.id.as_str(), index).is_none(),
            "Task id '{}' is used more than once.",
            task.id
        );
    }
    let mut prerequisites = Vec::with_capacity(tasks.len());
    for task in tasks {
        let mut after = Vec::new();
        for name in task.after.iter().flatten() {
            let Some(&index) = positions.get(name.as_str()) else {
                bail!(
                    "Task '{}' waits for '{name}', which is not in this batch.",
                    task.id
                );
            };
            if !after.contains(&index) {
                after.push(index);
            }
        }
        prerequisites.push(after);
    }
    // Take away tasks whose prerequisites are gone until nothing changes.
    // Whatever is left waits for itself.
    let mut open: Vec<usize> = (0..tasks.len()).collect();
    loop {
        let blocked: Vec<usize> = open
            .iter()
            .copied()
            .filter(|&index| {
                prerequisites[index]
                    .iter()
                    .any(|after| open.contains(after))
            })
            .collect();
        if blocked.is_empty() {
            return Ok(prerequisites);
        }
        if blocked.len() == open.len() {
            let names: Vec<&str> = blocked.iter().map(|&index| &*tasks[index].id).collect();
            bail!(
                "These tasks wait for each other and could never start: {}.",
                names.join(", ")
            );
        }
        open = blocked;
    }
}

/// The agent's registry cut down to the tools the parent named.
fn narrowed(registry: &ToolRegistry, tools: &[String]) -> Result<Arc<ToolRegistry>> {
    ensure!(
        !tools.is_empty(),
        "`tools` is empty. Leave it out to keep all of the agent's tools."
    );
    let mut keep = HashSet::new();
    for name in tools {
        let Some(tool) = grantable_agent_tool(registry, name) else {
            let available: Vec<String> = registry.names().collect();
            bail!(
                "tool '{name}' is not one this agent has. Available: {}.",
                available.join(", ")
            );
        };
        keep.insert(tool.name().to_owned());
    }
    Ok(Arc::new(registry.filtered(move |name| keep.contains(name))))
}

/// What became of one task. Every declared task ends with exactly one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Succeeded(String),
    Failed(String),
    Cancelled(String),
    Skipped(String),
}

impl Outcome {
    const fn label(&self) -> &'static str {
        match self {
            Self::Succeeded(_) => "succeeded",
            Self::Failed(_) => "failed",
            Self::Cancelled(_) => "cancelled",
            Self::Skipped(_) => "skipped",
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Succeeded(text)
            | Self::Failed(text)
            | Self::Cancelled(text)
            | Self::Skipped(text) => text,
        }
    }
}

/// The part of the session allowance no running task has claimed.
#[derive(Debug)]
struct Allowance(ChildBudget);

impl Allowance {
    /// Claim an even share for the next task, leaving one for each task still
    /// `waiting` (which counts the claimant).
    fn claim(&mut self, waiting: usize, limits: &TaskLimits) -> ChildBudget {
        let mut share = self.0.share(0, waiting);
        share.billed_tokens = tighter(share.billed_tokens, limits.tokens);
        share.cost_micros = tighter(share.cost_micros, limits.cost_micros());
        self.0.billed_tokens = minus(self.0.billed_tokens, share.billed_tokens);
        self.0.cost_micros = minus(self.0.cost_micros, share.cost_micros);
        share
    }

    /// Give back what a finished task left of its share. An overrun comes out
    /// of what the others have.
    fn settle(&mut self, share: ChildBudget, turns: &[UsageTurn]) {
        let tokens = turns.iter().try_fold(0u64, |sum, turn| {
            Some(
                sum.saturating_add(turn.prompt_tokens?)
                    .saturating_add(turn.completion_tokens?),
            )
        });
        let micros = turns.iter().try_fold(0u64, |sum, turn| {
            Some(sum.saturating_add(turn.turn_cost_micros?))
        });
        self.0.incomplete |= (self.0.billed_tokens.is_some() && tokens.is_none())
            || (self.0.cost_micros.is_some() && micros.is_none());
        // Without exact usage the whole share counts as spent.
        self.0.billed_tokens = returned(self.0.billed_tokens, share.billed_tokens, tokens);
        self.0.cost_micros = returned(self.0.cost_micros, share.cost_micros, micros);
    }

    fn width(&self) -> usize {
        if self.0.incomplete {
            return 1;
        }
        self.0.width.unwrap_or(MAX_CONCURRENT_SUBAGENTS).max(1)
    }
}

fn tighter(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (limit, None) | (None, limit) => limit,
    }
}

fn minus(total: Option<u64>, part: Option<u64>) -> Option<u64> {
    total.map(|total| total.saturating_sub(part.unwrap_or(0)))
}

fn returned(left: Option<u64>, share: Option<u64>, used: Option<u64>) -> Option<u64> {
    let share = share.unwrap_or(0);
    left.map(|left| {
        left.saturating_add(share)
            .saturating_sub(used.unwrap_or(share))
    })
}

/// Everything the finished batch hands back to the parent.
struct BatchReport {
    text: String,
    status: ToolExecutionStatus,
    usage: UsageTotals,
    usage_turns: Vec<UsageTurn>,
    evidence: Vec<DelegatedReadEvidence>,
}

impl AgentTool {
    pub(super) async fn run_batch(
        &self,
        tasks: Vec<TaskArgs>,
        cancellation: CancellationToken,
        budget: ChildBudget,
        observer: Option<SharedSink>,
    ) -> Result<ToolOutput> {
        let prerequisites = check_graph(&tasks)?;
        let tasks = tasks
            .into_iter()
            .zip(prerequisites)
            .map(|(task, after)| {
                let id = task.id.clone();
                self.plan(task, after)
                    .with_context(|| format!("Nothing was started. Task '{id}'"))
            })
            .collect::<Result<Vec<_>>>()?;
        let count = tasks.len();
        let run = Box::pin(run_tasks(
            &self.runner,
            tasks,
            cancellation,
            budget,
            observer,
        ));
        let BatchReport {
            text,
            status,
            usage,
            usage_turns,
            evidence,
        } = crate::agent::run_wave(budget, count, run).await;
        Ok(ToolOutput::TextWithUsage {
            text,
            status,
            usage,
            usage_turns,
            delegated_read_evidence: evidence,
            workspace_effect: ToolWorkspaceEffect::NoMutation,
        })
    }

    fn plan(&self, task: TaskArgs, after: Vec<usize>) -> Result<PlannedTask> {
        let limits = task.limits.unwrap_or_default();
        limits.check()?;
        let mut agent = self.resolve_for(&task.agent, &task.prompt)?;
        ensure!(
            agent.is_read_only() == Some(true),
            "agent '{}' is not confirmed read-only, and tasks in a batch must be. Delegate it in a call of its own.",
            task.agent
        );
        if let Some(tools) = &task.tools {
            agent.registry = narrowed(&agent.registry, tools)?;
        }
        limits.narrow(&mut agent.limits);
        let mut prompt = task.prompt;
        if let Some(expect) = task.expect.filter(|text| !text.trim().is_empty()) {
            let _ = write!(prompt, "\n\nExpected output: {expect}");
        }
        Ok(PlannedTask {
            id: task.id,
            spec: agent.into_run_spec(prompt),
            after,
            limits,
        })
    }
}

async fn run_tasks(
    runner: &SubagentRunner,
    tasks: Vec<PlannedTask>,
    cancellation: CancellationToken,
    budget: ChildBudget,
    observer: Option<SharedSink>,
) -> BatchReport {
    // Stopping every subagent must also stop the tasks that have not started.
    let cancellation = cancellation.child_token();
    let _group = runner.track_group(cancellation.clone());
    let labels: Vec<(String, String)> = tasks
        .iter()
        .map(|task| (task.id.clone(), task.spec.label.clone()))
        .collect();
    let count = tasks.len();
    let mut waiting: Vec<Option<PlannedTask>> = tasks.into_iter().map(Some).collect();
    let mut outcomes: Vec<Option<Outcome>> = vec![None; count];
    let mut spent: Vec<UsageTotals> = Vec::with_capacity(count);
    let mut usage_turns = Vec::new();
    let mut evidence = Vec::new();
    let mut allowance = Allowance(budget);
    let mut running = FuturesUnordered::new();
    loop {
        drop_unreachable(&mut waiting, &mut outcomes, &labels, &cancellation);
        while running.len() < allowance.width()
            && let Some((index, task)) = next_ready(&mut waiting, &outcomes)
        {
            let unclaimed = waiting.iter().flatten().count() + 1;
            let share = allowance.claim(unclaimed, &task.limits);
            let mut spec = task.spec;
            spec.task
                .push_str(&findings(&task.after, &labels, &outcomes));
            let (stop, observer) = (cancellation.clone(), observer.clone());
            running.push(async move {
                let run = runner.run_new_with_budget(spec, stop, share, observer);
                (index, share, Box::pin(run).await)
            });
        }
        let Some((index, share, (result, usage, turns, reads))) = running.next().await else {
            break;
        };
        allowance.settle(share, &turns);
        outcomes[index] = Some(match result {
            Ok(text) => Outcome::Succeeded(text),
            Err(error) if cancellation.is_cancelled() => Outcome::Cancelled(error.to_string()),
            Err(error) => Outcome::Failed(error.to_string()),
        });
        spent.push(usage);
        usage_turns.extend(turns);
        evidence.extend(reads);
    }
    let (text, status) = report(&labels, &outcomes);
    BatchReport {
        text,
        status,
        usage: crate::agent::combined_usage(spent),
        usage_turns,
        evidence,
    }
}

/// Settle the waiting tasks that can no longer start: all of them once the
/// batch is stopped, otherwise those behind a task that did not succeed.
fn drop_unreachable(
    waiting: &mut [Option<PlannedTask>],
    outcomes: &mut [Option<Outcome>],
    labels: &[(String, String)],
    cancellation: &CancellationToken,
) {
    let stopped = cancellation.is_cancelled();
    // Skipping one task can cut off another that was declared before it.
    loop {
        let mut changed = false;
        for index in 0..waiting.len() {
            let Some(task) = &waiting[index] else {
                continue;
            };
            let blocker = task.after.iter().find_map(|&after| match &outcomes[after] {
                Some(Outcome::Succeeded(_)) | None => None,
                Some(outcome) => Some((&labels[after].0, outcome.label())),
            });
            let outcome = if stopped {
                Outcome::Cancelled("Stopped before it started.".to_owned())
            } else if let Some((id, label)) = blocker {
                Outcome::Skipped(format!("Not started: '{id}' {}.", did(label)))
            } else {
                continue;
            };
            outcomes[index] = Some(outcome);
            waiting[index] = None;
            changed = true;
        }
        if !changed {
            return;
        }
    }
}

fn did(label: &str) -> String {
    match label {
        "failed" => label.to_owned(),
        _ => format!("was {label}"),
    }
}

/// The first declared task whose prerequisites have all succeeded.
fn next_ready(
    waiting: &mut [Option<PlannedTask>],
    outcomes: &[Option<Outcome>],
) -> Option<(usize, PlannedTask)> {
    let index = waiting.iter().position(|task| {
        task.as_ref().is_some_and(|task| {
            task.after
                .iter()
                .all(|&after| matches!(outcomes[after], Some(Outcome::Succeeded(_))))
        })
    })?;
    waiting[index].take().map(|task| (index, task))
}

/// The answers a task builds on, framed as data. They come from a model that
/// may have read untrusted content.
fn findings(after: &[usize], labels: &[(String, String)], outcomes: &[Option<Outcome>]) -> String {
    let mut text = String::new();
    let share = MAX_FINDINGS_CHARS / after.len().max(1);
    for &index in after {
        let Some(outcome) = &outcomes[index] else {
            continue;
        };
        let answer = outcome.text();
        let total = answer.chars().count();
        let body = match answer.char_indices().nth(share) {
            Some((end, _)) => format!(
                "{}\n[Shortened: first {share} of {total} characters.]",
                &answer[..end]
            ),
            None => answer.to_owned(),
        };
        let (id, agent) = &labels[index];
        let frame = crate::tool::wrap_untrusted_content(&format!("task {id} ({agent})"), &body);
        let _ = write!(text, "\n\nAnswer of the earlier task '{id}':\n{frame}");
    }
    text
}

/// Every declared task with its outcome, in the order the parent named them.
fn report(
    labels: &[(String, String)],
    outcomes: &[Option<Outcome>],
) -> (String, ToolExecutionStatus) {
    let succeeded = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Some(Outcome::Succeeded(_))))
        .count();
    let mut text = format!("{succeeded} of {} tasks succeeded.", labels.len());
    for ((id, agent), outcome) in labels.iter().zip(outcomes) {
        let (label, body) = outcome
            .as_ref()
            .map_or(("skipped", "Not started."), |outcome| {
                (outcome.label(), outcome.text())
            });
        let _ = write!(text, "\n\n## {id} · {agent} · {label}\n\n{}", body.trim());
    }
    let status = if succeeded == labels.len() {
        ToolExecutionStatus::Succeeded
    } else {
        ToolExecutionStatus::Failed
    };
    (text, status)
}
