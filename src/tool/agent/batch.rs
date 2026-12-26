//! Related tasks declared together in one `agent` call.
//!
//! The whole graph is checked before anything starts. Tasks then run as soon
//! as the ones they build on have succeeded, under the same concurrency and
//! spending limits as separate delegations in one turn.
//!
//! A task that writes works in a worktree of its own, and so does every task
//! that builds on it. Nothing here changes the project: the results wait to
//! be applied.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use futures::FutureExt as _;
use futures::stream::{FuturesUnordered, StreamExt as _};
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::catalog::{SubagentRunLimits, grantable_agent_tool, registry_is_read_only};
use super::checkouts::{
    CheckoutHost, Leftover, PassedCheck, Placement, Workspace, relocated, task_paths,
};
use super::combine::{Combiner, Part};
use super::runner::{SubagentRunSpec, SubagentRunner};
use super::tool::AgentTool;
use crate::agent::{UsageTotals, UsageTurn};
use crate::output::{SharedSink, ToolExecutionStatus};
use crate::recovery::{BatchBaseline, SettledCheckout, StartingPoint};
use crate::run_budget::{ChildBudget, MAX_CONCURRENT_SUBAGENTS};
use crate::storage::{CheckoutCheck, CheckoutOutcome, CheckoutUsage, RecoveryId};
use crate::tool::read_evidence::DelegatedReadEvidence;
use crate::tool::schema::{array_property, object};
use crate::tool::{ToolOutput, ToolRegistry, ToolWorkspaceEffect};

pub(super) const MAX_TASKS: usize = 16;
/// As long as the id of a plan's task.
const MAX_ID_CHARS: usize = 64;
/// What starts the part of a report about one task.
const TASK_HEADING: &str = "\n\n## ";
/// Shared by all the findings one task receives.
const MAX_FINDINGS_CHARS: usize = 40_000;
/// Of why a task did not succeed, in the summary.
const MAX_REASON_CHARS: usize = 300;
/// Changed files the report names for one task.
const MAX_REPORTED_FILES: usize = 20;

/// Whether an `agent` call declares a batch rather than one delegation.
pub(crate) fn declares_batch(args: &serde_json::Value) -> bool {
    batch_len(args).is_some()
}

/// The number of tasks an `agent` call declares, or `None` for a single one.
pub(crate) fn batch_len(args: &serde_json::Value) -> Option<usize> {
    let tasks = args.get("tasks")?.as_array()?;
    (!tasks.is_empty()).then_some(tasks.len())
}

/// The start of a batch's report, which is about all of its tasks.
pub(crate) fn batch_summary(report: &str) -> &str {
    report
        .split_once(TASK_HEADING)
        .map_or(report, |(summary, _)| summary)
        .trim()
}

/// One declared task. Unknown fields are refused: a misspelt `after` or limit
/// would otherwise start a task too early or let it run without its cap.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskArgs {
    id: String,
    pub(super) agent: String,
    prompt: String,
    #[serde(default)]
    expect: Option<String>,
    #[serde(default)]
    after: Option<Vec<String>>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    /// The only files a writing task may change, as project-relative globs.
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    limits: Option<TaskLimits>,
}

/// Caps the parent sets for one task. The agent's own limits and the task's
/// share of the session allowance still apply, so these only ever narrow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct TaskLimits {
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
        "Replaces agent and prompt when tasks need each other's answers or write in parallel, each \
in its own worktree. Optional: after [ids], expect, tools, paths (writable globs), limits \
{turns, seconds, tokens, cost_usd}.",
        object([("id", text()), ("agent", text()), ("prompt", text())], &[]),
    )
}

/// A checked task, ready to start once every task in `after` has succeeded.
struct PlannedTask {
    id: String,
    spec: SubagentRunSpec,
    after: Vec<usize>,
    limits: TaskLimits,
    paths: Option<Vec<String>>,
    /// It writes, or builds on a task that does.
    in_checkout: bool,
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

    fn of(result: Result<String>, stop: &CancellationToken) -> Self {
        match result {
            Ok(text) => Self::Succeeded(text),
            Err(error) if stop.is_cancelled() => Self::Cancelled(error.to_string()),
            Err(error) => Self::Failed(error.to_string()),
        }
    }

    fn add(&mut self, note: &str) {
        let (Self::Succeeded(text)
        | Self::Failed(text)
        | Self::Cancelled(text)
        | Self::Skipped(text)) = self;
        if !text.trim().is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(note);
    }

    /// Whatever the subagent said, this went wrong.
    fn fail(&mut self, reason: &str) {
        self.add(reason);
        if let Self::Succeeded(text) = self {
            *self = Self::Failed(std::mem::take(text));
        }
    }
}

/// The part of the session allowance no running task has claimed.
#[derive(Debug)]
pub(super) struct Allowance(ChildBudget);

impl Allowance {
    /// Claim an even share for the next task, leaving one for each task still
    /// `waiting` (which counts the claimant).
    pub(super) fn claim(&mut self, waiting: usize, limits: &TaskLimits) -> ChildBudget {
        let mut share = self.0.share(0, waiting);
        share.billed_tokens = tighter(share.billed_tokens, limits.tokens);
        share.cost_micros = tighter(share.cost_micros, limits.cost_micros());
        self.0.billed_tokens = minus(self.0.billed_tokens, share.billed_tokens);
        self.0.cost_micros = minus(self.0.cost_micros, share.cost_micros);
        share
    }

    /// Give back what a finished task left of its share. An overrun comes out
    /// of what the others have.
    pub(super) fn settle(&mut self, share: ChildBudget, turns: &[UsageTurn]) {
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
    workspace_effect: ToolWorkspaceEffect,
}

/// What the worktrees of one batch come from.
#[derive(Clone)]
pub(super) struct Grounds {
    pub(super) host: Arc<CheckoutHost>,
    pub(super) base: Arc<BatchBaseline>,
    /// Whether the user has been told that worktrees are being set up.
    announced: Arc<AtomicBool>,
}

/// How one task ended.
struct TaskEnd {
    outcome: Outcome,
    usage: UsageTotals,
    turns: Vec<UsageTurn>,
    evidence: Vec<DelegatedReadEvidence>,
    work: Option<TaskWork>,
    /// Checks that passed on what it left.
    passed: Vec<PassedCheck>,
}

/// What a task left in its worktree.
pub(super) struct TaskWork {
    pub(super) settled: SettledCheckout,
    pub(super) checks: Vec<CheckoutCheck>,
}

/// What becomes of the results of a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Results {
    /// Each waits by itself.
    Separate,
    /// Those that fit together wait as one.
    Combined,
}

impl TaskEnd {
    /// Nothing was asked of a model, so nothing was spent.
    fn not_started(outcome: Outcome) -> Self {
        Self {
            outcome,
            usage: UsageTotals {
                cost_micros: Some(0),
                ..UsageTotals::default()
            },
            turns: Vec::new(),
            evidence: Vec::new(),
            work: None,
            passed: Vec::new(),
        }
    }
}

impl AgentTool {
    pub(super) async fn run_batch(
        &self,
        tasks: Vec<TaskArgs>,
        results: Results,
        cancellation: CancellationToken,
        budget: ChildBudget,
        observer: Option<SharedSink>,
    ) -> Result<ToolOutput> {
        let prerequisites = check_graph(&tasks)?;
        let mut tasks = tasks
            .into_iter()
            .zip(prerequisites)
            .map(|(task, after)| {
                let id = task.id.clone();
                self.plan(task, after)
                    .with_context(|| format!("Nothing was started. Task '{id}'"))
            })
            .collect::<Result<Vec<_>>>()?;
        let grounds = self.prepare_checkouts(&mut tasks).await.context(
            "Nothing was started. Tasks that write need worktrees of their own. \
Without them, delegate one writing task at a time in calls of their own",
        )?;
        let count = tasks.len();
        let run = Box::pin(run_tasks(
            &self.runner,
            grounds,
            tasks,
            results,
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
            workspace_effect,
        } = crate::agent::run_wave(budget, count, run).await;
        Ok(ToolOutput::TextWithUsage {
            text,
            status,
            usage,
            usage_turns,
            delegated_read_evidence: evidence,
            workspace_effect,
        })
    }

    fn plan(&self, task: TaskArgs, after: Vec<usize>) -> Result<PlannedTask> {
        let limits = task.limits.unwrap_or_default();
        limits.check()?;
        let mut agent = self.resolve_for(&task.agent, &task.prompt)?;
        if let Some(tools) = &task.tools {
            agent.registry = narrowed(&agent.registry, tools)?;
        }
        let read_only = agent.is_read_only().with_context(|| {
            format!(
                "agent '{}' asks for a tool that is not available here",
                task.agent
            )
        })?;
        if let Some(paths) = &task.paths {
            ensure!(
                !read_only,
                "`paths` limits what a task writes, and this one can only read. Leave it out."
            );
            ensure!(
                !paths.is_empty(),
                "`paths` is empty. Leave it out to allow every file."
            );
            task_paths(&self.runner.project_root, paths)?;
        }
        limits.narrow(&mut agent.limits);
        let mut prompt = task.prompt;
        if let Some(expect) = task.expect.filter(|text| !text.trim().is_empty()) {
            let _ = write!(prompt, "\n\nExpected output: {expect}");
        }
        Ok(PlannedTask {
            spec: SubagentRunSpec {
                batch_task: Some(task.id.clone()),
                ..agent.into_run_spec(prompt)
            },
            id: task.id,
            after,
            limits,
            paths: task.paths,
            in_checkout: !read_only,
        })
    }

    /// Find the tasks that need a worktree and make sure they can get one.
    /// `None` when every task only reads the project.
    async fn prepare_checkouts(&self, tasks: &mut [PlannedTask]) -> Result<Option<Grounds>> {
        // What builds on a changed project must see those changes.
        loop {
            let follows: Vec<usize> = (0..tasks.len())
                .filter(|&index| {
                    let task = &tasks[index];
                    !task.in_checkout && task.after.iter().any(|&after| tasks[after].in_checkout)
                })
                .collect();
            if follows.is_empty() {
                break;
            }
            for index in follows {
                tasks[index].in_checkout = true;
            }
        }
        if !tasks.iter().any(|task| task.in_checkout) {
            return Ok(None);
        }
        for task in tasks.iter().filter(|task| task.in_checkout) {
            if let Some(tool) = task
                .spec
                .registry
                .names()
                .find(|name| !crate::tool::registry_assembly::works_in_checkout(name))
            {
                bail!(
                    "task '{}' has the tool '{tool}', which cannot work in a worktree. Leave it out with `tools`",
                    task.id
                );
            }
        }
        let host = self
            .runner
            .checkouts()
            .context("this session cannot create them")?
            .clone();
        let base = host
            .baseline(&self.runner.project_root, self.runner.workspace_trust())
            .await?;
        Ok(Some(Grounds {
            host,
            base: Arc::new(base),
            announced: Arc::default(),
        }))
    }
}

/// Run one task in the project folder, which it only reads.
async fn run_in_project(
    runner: &SubagentRunner,
    spec: SubagentRunSpec,
    stop: CancellationToken,
    share: ChildBudget,
    observer: Option<SharedSink>,
) -> TaskEnd {
    let run = runner.run_new_with_budget(spec, stop.clone(), share, observer);
    let (result, usage, turns, evidence) = Box::pin(run).await;
    TaskEnd {
        outcome: Outcome::of(result, &stop),
        usage,
        turns,
        evidence,
        work: None,
        passed: Vec::new(),
    }
}

/// One task that works in a worktree, ready to run.
struct PlacedTask {
    placement: Placement,
    results: Results,
    start: StartingPoint,
    /// Where those tasks worked. Their answers may name these folders.
    folders: Vec<PathBuf>,
}

async fn run_in_checkout(
    runner: &SubagentRunner,
    grounds: Grounds,
    task: PlacedTask,
    mut spec: SubagentRunSpec,
    stop: CancellationToken,
    share: ChildBudget,
    observer: Option<SharedSink>,
) -> (TaskEnd, Option<PathBuf>) {
    let PlacedTask {
        placement,
        results,
        start,
        folders,
    } = task;
    let base = grounds.base.clone();
    let prepared = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Outcome::Cancelled("Stopped before it started.".to_owned())),
        prepared = prepare(&grounds, &runner.project_root, placement, &spec.registry, start, &stop, observer.as_ref()) => prepared,
    };
    let workspace = match prepared {
        Ok(workspace) => workspace,
        Err(outcome) => return (TaskEnd::not_started(outcome), None),
    };
    let (root, id) = (workspace.root().to_owned(), workspace.id().clone());
    let from: Vec<&Path> = std::iter::once(runner.project_root.as_path())
        .chain(folders.iter().map(PathBuf::as_path))
        .collect();
    let place = if registry_is_read_only(&spec.registry) {
        "a worktree of the project that holds the changes of the tasks you build on"
    } else {
        "your own worktree of the project. Change files only there and leave them uncommitted: \
your changes are reviewed and applied later"
    };
    spec.task = format!(
        "{}\n\nYou work in {}, {place}.",
        relocated(&spec.task, &from, &root),
        root.display()
    );
    let child = workspace.runner(runner);
    let run = child
        .run_new_with_budget(spec, stop.clone(), share, observer)
        .boxed();
    #[cfg(unix)]
    let run = crate::recovery::rewind::RewindJournal::outside_project(run);
    // What it read differs from the project, so its evidence stays here.
    let (result, usage, turns, _) = run.await;
    let mut outcome = Outcome::of(result, &stop);
    let recorded = match outcome {
        Outcome::Succeeded(_) => CheckoutOutcome::Succeeded,
        Outcome::Cancelled(_) => CheckoutOutcome::Cancelled,
        Outcome::Failed(_) | Outcome::Skipped(_) => CheckoutOutcome::Failed,
    };
    let settling = workspace.settle(recorded, recorded_usage(usage));
    let (mut work, mut passed) = (None, Vec::new());
    if stop.is_cancelled() {
        // The call ends now. Settling goes on without it.
        outcome.add(&format!("Anything it changed is kept as recovery {id}."));
    } else {
        match settling.await.map_err(anyhow::Error::from).flatten() {
            Ok((mut settled, checks)) => {
                if results == Results::Combined {
                    // Caches of two tasks would conflict, and no agent may
                    // write there.
                    match base.tidy_result(&settled).await {
                        Ok(result) => settled.result = result,
                        Err(error) => outcome.fail(&format!(
                            "Its result cannot be combined with others: {error:#}."
                        )),
                    }
                }
                if !settled.outside.is_empty() {
                    outcome.fail(&format!(
                        "It changed files outside its paths: {}.",
                        named(settled.outside.iter().map(String::as_str))
                    ));
                }
                passed = checks.passed;
                work = Some(TaskWork {
                    settled,
                    checks: checks.results,
                });
            }
            Err(error) => outcome.fail(&format!(
                "Its changes could not be captured ({error:#}). They are still in {}. Try `bonsai recovery inspect {id}`.",
                root.display()
            )),
        }
    }
    let end = TaskEnd {
        outcome,
        usage,
        turns,
        evidence: Vec::new(),
        work,
        passed,
    };
    (end, Some(root))
}

/// What a subagent spent, as it is saved.
pub(super) fn recorded_usage(usage: UsageTotals) -> CheckoutUsage {
    CheckoutUsage {
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        cost_micros: usage.cost_micros,
    }
}

/// Create a task's worktree and run the project's setup commands in it.
async fn prepare(
    grounds: &Grounds,
    project: &Path,
    placement: Placement,
    registry: &ToolRegistry,
    start: StartingPoint,
    stop: &CancellationToken,
    observer: Option<&SharedSink>,
) -> Result<Workspace, Outcome> {
    let failed = |error: anyhow::Error| Outcome::Failed(format!("Not started: {error:#}."));
    let mut workspace = Workspace::open(
        &grounds.host,
        &grounds.base,
        placement,
        start,
        registry,
        observer,
    )
    .await
    .map_err(failed)?;
    workspace.note_unconfined(registry, project);
    if let Some(observer) = observer
        && let Some(setup) = grounds.host.setup_notice(registry)
        && !grounds.announced.swap(true, Ordering::Relaxed)
    {
        observer.status(&setup);
    }
    match workspace
        .set_up(&grounds.host, registry, stop, observer)
        .await
        .map_err(failed)?
    {
        Ok(()) => Ok(workspace),
        Err(reason) => {
            let unused = CheckoutUsage {
                prompt_tokens: 0,
                completion_tokens: 0,
                cost_micros: Some(0),
            };
            let _ = workspace.settle(CheckoutOutcome::Failed, unused).await;
            Err(Outcome::Failed(format!(
                "Not started: setting up its worktree failed at {reason}"
            )))
        }
    }
}

async fn run_tasks(
    runner: &SubagentRunner,
    grounds: Option<Grounds>,
    tasks: Vec<PlannedTask>,
    results: Results,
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
    let after: Vec<Vec<usize>> = tasks.iter().map(|task| task.after.clone()).collect();
    let mut work: Vec<Option<TaskWork>> = std::iter::repeat_with(|| None).take(count).collect();
    let mut folders: Vec<Option<PathBuf>> = vec![None; count];
    let mut passed: Vec<Vec<PassedCheck>> = vec![Vec::new(); count];
    // What it takes to send a result back to the agent that wrote it.
    let mut again: Vec<Option<(SubagentRunSpec, Option<Vec<String>>)>> = vec![None; count];
    let limits: Vec<TaskLimits> = tasks.iter().map(|task| task.limits).collect();
    let mut waiting: Vec<Option<PlannedTask>> = tasks.into_iter().map(Some).collect();
    let mut outcomes: Vec<Option<Outcome>> = vec![None; count];
    let mut spent: Vec<UsageTotals> = Vec::with_capacity(count);
    let mut usage_turns = Vec::new();
    let mut evidence = Vec::new();
    let mut allowance = Allowance(budget);
    let mut combiner = grounds
        .as_ref()
        .filter(|_| results == Results::Combined)
        .map(|grounds| Combiner::new(runner, grounds, &cancellation, observer.as_ref()));
    let mut unfit = None;
    // Tasks that build on results in conflict. They start once those are
    // combined.
    let mut held = vec![false; count];
    let mut begins: Vec<Option<StartingPoint>> = vec![None; count];
    loop {
        let mut running = FuturesUnordered::new();
        loop {
            drop_unreachable(&mut waiting, &mut outcomes, &labels, &cancellation);
            while running.len() < allowance.width()
                && let Some((index, task)) = next_ready(&mut waiting, &held, &outcomes)
            {
                let grounds = grounds.clone().filter(|_| task.in_checkout);
                let start = match (&grounds, begins[index].take()) {
                    (Some(grounds), None) => {
                        let results: Vec<&StartingPoint> = task
                            .after
                            .iter()
                            .filter_map(|&after| Some(&work[after].as_ref()?.settled.result))
                            .collect();
                        match grounds.base.start_from(&results).await {
                            Ok(Ok(start)) => Some(start),
                            Ok(Err(_)) if combiner.is_some() => {
                                held[index] = true;
                                waiting[index] = Some(task);
                                continue;
                            }
                            Ok(Err(files)) => {
                                outcomes[index] = Some(Outcome::Skipped(format!(
                                    "Not started: the results it builds on conflict in {}.",
                                    named(files.iter().map(String::as_str))
                                )));
                                drop_unreachable(
                                    &mut waiting,
                                    &mut outcomes,
                                    &labels,
                                    &cancellation,
                                );
                                continue;
                            }
                            Err(error) => {
                                outcomes[index] =
                                    Some(Outcome::Failed(format!("Not started: {error:#}.")));
                                drop_unreachable(
                                    &mut waiting,
                                    &mut outcomes,
                                    &labels,
                                    &cancellation,
                                );
                                continue;
                            }
                        }
                    }
                    (_, start) => start,
                };
                let unclaimed = waiting.iter().flatten().count() + 1;
                let share = allowance.claim(unclaimed, &task.limits);
                let mut spec = task.spec;
                spec.task
                    .push_str(&findings(&task.after, &labels, &outcomes));
                if results == Results::Combined {
                    again[index] = Some((spec.clone(), task.paths.clone()));
                }
                let (stop, observer) = (cancellation.clone(), observer.clone());
                let placed = grounds.zip(start).map(|(grounds, start)| {
                    let task = PlacedTask {
                        results,
                        placement: Placement {
                            task: task.id,
                            agent: spec.label.clone(),
                            paths: task.paths,
                            leftover: Leftover::Keep,
                        },
                        start,
                        folders: task
                            .after
                            .iter()
                            .filter_map(|&after| folders[after].clone())
                            .collect(),
                    };
                    (grounds, task)
                });
                running.push(async move {
                    let (end, folder) = match placed {
                        Some((grounds, task)) => {
                            let run =
                                run_in_checkout(runner, grounds, task, spec, stop, share, observer);
                            run.boxed().await
                        }
                        None => {
                            let run = run_in_project(runner, spec, stop, share, observer);
                            (run.boxed().await, None)
                        }
                    };
                    (index, share, end, folder)
                });
            }
            let Some((index, share, end, folder)) = running.next().await else {
                break;
            };
            allowance.settle(share, &end.turns);
            outcomes[index] = Some(end.outcome);
            spent.push(end.usage);
            usage_turns.extend(end.turns);
            evidence.extend(end.evidence);
            work[index] = end.work;
            folders[index] = folder;
            passed[index] = end.passed;
        }
        drop(running);
        let Some(combiner) = combiner.as_mut().filter(|_| !cancellation.is_cancelled()) else {
            break;
        };
        let mut parts = Vec::new();
        for index in in_order(&after) {
            let (Some(Outcome::Succeeded(answer)), Some(work), Some(folder)) =
                (&outcomes[index], &work[index], &folders[index])
            else {
                continue;
            };
            let Some(recovery) = work.settled.id.clone() else {
                continue;
            };
            // Taken by the round that combined it before.
            let Some((spec, paths)) = again[index].take() else {
                continue;
            };
            parts.push(Part {
                id: labels[index].0.clone(),
                spec,
                limits: limits[index],
                paths,
                answer: answer.clone(),
                result: work.settled.result.clone(),
                recovery,
                checks: std::mem::take(&mut passed[index]),
                folder: folder.clone(),
                builds_on: ancestors(&after, index)
                    .into_iter()
                    .map(|index| labels[index].0.clone())
                    .collect(),
                left_behind: work.settled.left_behind.clone(),
            });
        }
        if !parts.is_empty() {
            let later = waiting.iter().flatten().count();
            let added = combiner.add(parts, &mut allowance, later).boxed().await;
            unfit = added.err();
        }
        let mut released = false;
        for index in 0..count {
            if waiting[index].is_none() {
                continue;
            }
            let missing = ancestors(&after, index)
                .into_iter()
                .map(|before| &labels[before].0)
                .find(|id| combiner.is_left_out(id));
            let reason = match missing {
                Some(id) => format!("the result of '{id}' does not fit the others"),
                None if !std::mem::take(&mut held[index]) => continue,
                None => match combiner.starting_point() {
                    Some(start) => {
                        begins[index] = Some(start);
                        released = true;
                        continue;
                    }
                    None => "the results it builds on could not be combined".to_owned(),
                },
            };
            waiting[index] = None;
            outcomes[index] = Some(Outcome::Skipped(format!("Not started: {reason}.")));
        }
        if !released {
            break;
        }
    }
    drop_unreachable(&mut waiting, &mut outcomes, &labels, &cancellation);
    let mut combined = None;
    if let Some(combiner) = &mut combiner {
        if unfit.is_none() && !cancellation.is_cancelled() {
            match combiner.finish().boxed().await {
                Ok(made) => combined = made,
                Err(error) => unfit = Some(error),
            }
        }
        spent.append(&mut combiner.spent);
        usage_turns.append(&mut combiner.turns);
    }
    let (heading, tasks, mut status) = report(&labels, &outcomes, &work);
    let mut text = heading;
    if results == Results::Combined {
        text.push_str(&not_done(&labels, &outcomes));
    }
    if let Some(combined) = combined {
        let _ = write!(text, "\n\n{}", combined.text);
        if !combined.complete {
            status = ToolExecutionStatus::Failed;
        }
        text.push_str(&tasks);
    } else {
        if let Some(error) = unfit {
            let _ = write!(text, "\n\nThe results could not be combined: {error:#}.");
            status = ToolExecutionStatus::Failed;
        }
        text.push_str(&tasks);
        if let Some(grounds) = grounds.as_ref().filter(|_| !cancellation.is_cancelled()) {
            text.push_str(&outlook(&grounds.base, &labels, &after, &outcomes, &work).await);
        }
    }
    let finished = |(outcome, work): (&Option<Outcome>, &Option<TaskWork>)| {
        matches!(outcome, Some(Outcome::Succeeded(_)))
            && work.as_ref().is_some_and(|work| work.settled.id.is_some())
    };
    let workspace_effect = if outcomes.iter().zip(&work).any(finished) {
        ToolWorkspaceEffect::AwaitsMerge
    } else {
        ToolWorkspaceEffect::NoMutation
    };
    BatchReport {
        text,
        status,
        usage: crate::agent::combined_usage(spent),
        usage_turns,
        evidence,
        workspace_effect,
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

/// The first declared task whose prerequisites have all succeeded, except those
/// `held` back.
fn next_ready(
    waiting: &mut [Option<PlannedTask>],
    held: &[bool],
    outcomes: &[Option<Outcome>],
) -> Option<(usize, PlannedTask)> {
    let index = waiting.iter().zip(held).position(|(task, held)| {
        task.as_ref().is_some_and(|task| {
            !held
                && task
                    .after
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

/// How many tasks succeeded, then every declared task with its outcome, in
/// the order the parent named them.
fn report(
    labels: &[(String, String)],
    outcomes: &[Option<Outcome>],
    work: &[Option<TaskWork>],
) -> (String, String, ToolExecutionStatus) {
    let succeeded = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Some(Outcome::Succeeded(_))))
        .count();
    let heading = format!("{succeeded} of {} tasks succeeded.", labels.len());
    let mut text = String::new();
    for (((id, agent), outcome), work) in labels.iter().zip(outcomes).zip(work) {
        let (label, body) = outcome
            .as_ref()
            .map_or(("skipped", "Not started."), |outcome| {
                (outcome.label(), outcome.text())
            });
        let _ = write!(
            text,
            "{TASK_HEADING}{id} · {agent} · {label}\n\n{}",
            body.trim()
        );
        if let Some(work) = work {
            let _ = write!(text, "\n\n{}", work.summary());
        }
    }
    let status = if succeeded == labels.len() {
        ToolExecutionStatus::Succeeded
    } else {
        ToolExecutionStatus::Failed
    };
    (heading, text, status)
}

/// Which tasks did not succeed and why, for the summary the user reads.
fn not_done(labels: &[(String, String)], outcomes: &[Option<Outcome>]) -> String {
    let mut text = String::new();
    for ((id, _), outcome) in labels.iter().zip(outcomes) {
        let Some(outcome) = outcome else { continue };
        if matches!(outcome, Outcome::Succeeded(_)) {
            continue;
        }
        let reason = outcome.text().trim().lines().next().unwrap_or_default();
        let reason = reason.trim_end_matches([':', '.']);
        let shown: String = reason.chars().take(MAX_REASON_CHARS).collect();
        let more = if shown.len() < reason.len() {
            "…"
        } else {
            "."
        };
        let label = did(outcome.label());
        let _ = write!(text, "\n- '{id}' {label}. {shown}{more}");
    }
    if !text.is_empty() {
        text.insert(0, '\n');
    }
    text
}

impl TaskWork {
    /// What the task left, for the parent.
    pub(super) fn summary(&self) -> String {
        let SettledCheckout {
            id,
            baseline,
            changes,
            ..
        } = &self.settled;
        let mut text = match id {
            Some(id) => {
                let (added, removed) = changes.iter().fold((0, 0), |(added, removed), file| {
                    (added + file.added, removed + file.removed)
                });
                let mut text = format!(
                    "Recovery {id}: {} changed (+{added} -{removed}) since {}: ",
                    counted(changes.len(), "file"),
                    baseline.get(..12).unwrap_or(baseline),
                );
                for (index, file) in changes.iter().take(MAX_REPORTED_FILES).enumerate() {
                    let separator = if index == 0 { "" } else { ", " };
                    let _ = write!(
                        text,
                        "{separator}`{}` +{} -{}",
                        file.path, file.added, file.removed
                    );
                }
                if let Some(more) = changes
                    .len()
                    .checked_sub(MAX_REPORTED_FILES)
                    .filter(|more| *more > 0)
                {
                    let _ = write!(text, " and {more} more");
                }
                text.push('.');
                text
            }
            None => "It changed no files.".to_owned(),
        };
        if self.checks.is_empty() {
            text.push_str(" It ran no checks.");
        } else {
            let checks: Vec<String> = self
                .checks
                .iter()
                .map(|check| format!("`{}` {}", check.command, check.result.phrase()))
                .collect();
            let _ = write!(text, " Checks: {}.", checks.join("; "));
        }
        text
    }
}

/// File names for a sentence, marked as code: many contain underscores.
pub(super) fn named<'a>(files: impl ExactSizeIterator<Item = &'a str>) -> String {
    let more = files.len().saturating_sub(MAX_REPORTED_FILES);
    let shown: Vec<String> = files
        .take(MAX_REPORTED_FILES)
        .map(|file| format!("`{file}`"))
        .collect();
    let rest = if more == 0 {
        String::new()
    } else {
        format!(" and {more} more")
    };
    format!("{}{rest}", shown.join(", "))
}

pub(super) fn counted(count: usize, thing: &str) -> String {
    format!("{count} {thing}{}", if count == 1 { "" } else { "s" })
}

/// Whether the succeeded results fit together, found without applying them,
/// and how to apply them.
async fn outlook(
    base: &BatchBaseline,
    labels: &[(String, String)],
    after: &[Vec<usize>],
    outcomes: &[Option<Outcome>],
    work: &[Option<TaskWork>],
) -> String {
    let results: Vec<(usize, &StartingPoint, &RecoveryId)> = in_order(after)
        .into_iter()
        .filter(|&index| matches!(outcomes[index], Some(Outcome::Succeeded(_))))
        .filter_map(|index| {
            let settled = &work[index].as_ref()?.settled;
            Some((index, &settled.result, settled.id.as_ref()?))
        })
        .collect();
    if results.is_empty() {
        return String::new();
    }
    let mut text = "\n\nNothing is applied to the project yet.".to_owned();
    let starts: Vec<&StartingPoint> = results.iter().map(|(_, start, _)| *start).collect();
    match base.conflicts(&starts).await {
        Ok(conflicts) => {
            for (position, files) in &conflicts {
                let _ = write!(
                    text,
                    " '{}' conflicts with the ones before it in {}.",
                    labels[results[*position].0].0,
                    named(files.iter().map(String::as_str))
                );
            }
            if conflicts.is_empty() && results.len() > 1 {
                text.push_str(" These results fit together.");
            }
        }
        Err(error) => {
            let _ = write!(text, " Could not compare the results: {error:#}.");
        }
    }
    text.push_str(" The user can apply them in this order:");
    for (_, _, id) in &results {
        let _ = write!(text, "\n`bonsai recovery merge {id}`");
    }
    text
}

/// Every task that the one at `index` builds on, directly or not.
fn ancestors(after: &[Vec<usize>], index: usize) -> Vec<usize> {
    let mut found: Vec<usize> = Vec::new();
    let mut open = after[index].clone();
    while let Some(next) = open.pop() {
        if !found.contains(&next) {
            found.push(next);
            open.extend(&after[next]);
        }
    }
    found
}

/// Task positions with every task behind the ones it builds on, otherwise as
/// declared.
fn in_order(after: &[Vec<usize>]) -> Vec<usize> {
    let mut order: Vec<usize> = Vec::with_capacity(after.len());
    while let Some(next) = (0..after.len()).find(|index| {
        !order.contains(index) && after[*index].iter().all(|before| order.contains(before))
    }) {
        order.push(next);
    }
    order
}
