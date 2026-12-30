//! Related tasks declared together in one `agent` call.
//!
//! The whole graph is checked before anything starts. Tasks then run as soon
//! as the ones they build on have succeeded, under the same concurrency and
//! spending limits as separate delegations in one turn.
//!
//! A task that writes works in a worktree of its own, and so does every task
//! that builds on it. Nothing here changes the project: the results wait to
//! be applied. A task may also belong to another folder that the user opened.
//! It gets a worktree of that repository, and its result is applied there.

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

use super::catalog::{
    SubagentRunLimits, builtin_agent, grantable_agent_tool, registry_is_read_only,
};
use super::checkouts::{
    CheckoutHost, Leftover, PassedCheck, Placement, Workspace, relocated, task_paths,
};
use super::combine::{BatchWarning, Combiner, Part};
use super::runner::{SubagentRunSpec, SubagentRunner};
use super::tool::AgentTool;
use crate::agent::{UsageTotals, UsageTurn};
use crate::output::{SharedSink, ToolExecutionStatus};
use crate::recovery::{BatchBaseline, SettledCheckout, StartingPoint};
use crate::run_budget::{ChildBudget, MAX_CONCURRENT_SUBAGENTS};
use crate::storage::{CheckoutCheck, CheckoutOutcome, CheckoutUsage, RecoveryId};
use crate::tool::read_evidence::DelegatedReadEvidence;
use crate::tool::schema::{array_property, object};
use crate::tool::{StartedBy, ToolOutput, ToolRegistry, ToolWorkspaceEffect};
use crate::verification::FinalResult;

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

const NEEDS_WORKTREES: &str = "Nothing was started. Tasks that write need worktrees of their own. \
Without them, delegate one writing task at a time in calls of their own";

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
    /// The opened folder it works in instead of the project.
    #[serde(default)]
    folder: Option<String>,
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
    /// `None` for the project.
    folder: Option<PathBuf>,
    /// It writes, works in another folder, or builds on a task that does.
    in_checkout: bool,
}

/// Refuse agents that only a plan of the user starts in the project.
pub(super) fn ensure_model_may_start(name: &str) -> Result<()> {
    ensure!(
        builtin_agent(name).is_none_or(|spec| spec.started_by == StartedBy::Model),
        "Only the user starts '{name}' agents here, with a plan and `/batch`. Pick another agent."
    );
    Ok(())
}

/// The folder a task asks for. Some models fill in every field, so blank means
/// absent.
fn names_folder(task: &TaskArgs) -> Option<&str> {
    task.folder
        .as_deref()
        .filter(|folder| !folder.trim().is_empty())
}

/// Check ids and dependencies, and return each task's prerequisites by
/// position.
fn check_graph(tasks: &[TaskArgs]) -> Result<Vec<Vec<usize>>> {
    ensure!(
        tasks.len() >= 2 || tasks.iter().any(|task| names_folder(task).is_some()),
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
    completed_plan_tasks: Vec<String>,
    batch_warning: Option<BatchWarning>,
    workspace_effect: ToolWorkspaceEffect,
}

/// What the worktrees of one batch come from, in one repository.
#[derive(Clone)]
pub(super) struct Grounds {
    pub(super) host: Arc<CheckoutHost>,
    pub(super) base: Arc<BatchBaseline>,
    /// The project or the opened folder, where results are applied.
    root: PathBuf,
    /// Whether the user has been told that worktrees are being set up.
    announced: Arc<AtomicBool>,
}

impl Grounds {
    /// What to call the repository in a text for a model or the user.
    fn name(&self, runner: &SubagentRunner) -> String {
        if self.root == runner.project_root {
            "the project".to_owned()
        } else {
            self.root.display().to_string()
        }
    }
}

/// The grounds of a batch by the folder its tasks name, `None` for the project.
type Sites = BTreeMap<Option<PathBuf>, Grounds>;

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
    pub(super) unconfirmed: usize,
    pub(super) settled: SettledCheckout,
    pub(super) checks: Vec<CheckoutCheck>,
}

/// What becomes of the results of a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Results {
    /// Each waits by itself.
    Separate,
    /// An approved plan spanning repositories leaves one recovery per task.
    AcrossRepositories,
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
        if results == Results::Separate {
            for task in tasks.iter().filter(|task| names_folder(task).is_none()) {
                ensure_model_may_start(&task.agent)?;
            }
        }
        let prerequisites = check_graph(&tasks)?;
        let mut tasks = tasks
            .into_iter()
            .zip(prerequisites)
            .map(|(task, after)| {
                let id = task.id.clone();
                self.plan(task, after, results)
                    .with_context(|| format!("Nothing was started. Task '{id}'"))
            })
            .collect::<Result<Vec<_>>>()?;
        let results =
            if results == Results::Combined && tasks.iter().any(|task| task.folder.is_some()) {
                Results::AcrossRepositories
            } else {
                results
            };
        let sites = self.prepare_checkouts(&mut tasks, results).await?;
        if results == Results::AcrossRepositories {
            for task in &mut tasks {
                if sites
                    .get(&task.folder)
                    .is_some_and(|grounds| grounds.base.packages.tasks.contains_key(&task.id))
                {
                    continue;
                }
                task.spec.task.push_str(
                    "\n\nThis plan spans repositories. Each change is reviewed separately. \
Run the checks for your own change and report any cross-repository checks still needed.",
                );
            }
            // Resolve profiles only after every named repository passed trust.
            for (folder, grounds) in &sites {
                let Some(focus) =
                    crate::verification::Focus::load(&grounds.root, grounds.host.verification())
                        .await
                else {
                    continue;
                };
                for task in tasks.iter_mut().filter(|task| {
                    task.folder == *folder && !grounds.base.packages.tasks.contains_key(&task.id)
                }) {
                    if let Some(advice) =
                        task.paths.as_deref().and_then(|paths| focus.advice(paths))
                    {
                        let _ = write!(task.spec.task, "\n\n{advice}");
                    }
                }
            }
        }
        for task in &mut tasks {
            if let Some(scope) = sites
                .get(&task.folder)
                .and_then(|grounds| grounds.base.packages.tasks.get(&task.id))
            {
                // A shell or Git command can reach the original checkout and
                // objects outside a sparse working tree even when read-only.
                task.spec.registry = Arc::new(task.spec.registry.filtered(|name| {
                    matches!(
                        name,
                        "read"
                            | "read_region"
                            | "read_symbol"
                            | "glob"
                            | "grep"
                            | "symbol_search"
                            | "write"
                            | "edit"
                            | "apply_patch"
                    )
                }));
                if task.spec.is_batch_writer() {
                    super::catalog::PACKAGE_WRITER_INSTRUCTIONS
                        .clone_into(&mut task.spec.instructions);
                }
                task.spec.instructions.push_str(
                    " In this package checkout use only the supplied file tools. Shell and Git \
are unavailable. Report outstanding checks instead of attempting to run them.",
                );
                let verification = if results == Results::Combined {
                    "Bonsai will attempt package checks on the combined change."
                } else {
                    "Each change needs separate review and package checks."
                };
                let _ = write!(
                    task.spec.task,
                    "\n\nPackage checkout. Affected packages: {}. Their dependencies are also present. \
{verification} Do not claim the whole workspace was checked.",
                    scope.tests.join(", ")
                );
            }
        }
        let count = tasks.len();
        let run = Box::pin(run_tasks(
            &self.runner,
            sites,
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
            completed_plan_tasks,
            batch_warning,
            workspace_effect,
        } = crate::agent::run_wave(budget, count, run).await;
        Ok(ToolOutput::TextWithUsage {
            text,
            status,
            usage,
            usage_turns,
            delegated_read_evidence: evidence,
            completed_plan_tasks,
            batch_warning,
            workspace_effect,
        })
    }

    fn plan(&self, task: TaskArgs, after: Vec<usize>, results: Results) -> Result<PlannedTask> {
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
        let folder = names_folder(&task)
            .map(|named| self.opened_folder(named))
            .transpose()?
            .flatten();
        // Opening and trusting another folder was the user's own decision.
        if results == Results::Separate && folder.is_none() {
            ensure_model_may_start(&task.agent)?;
        }
        if let Some(paths) = &task.paths {
            ensure!(
                !read_only,
                "`paths` limits what a task writes, and this one can only read. Leave it out."
            );
            ensure!(
                !paths.is_empty(),
                "`paths` is empty. Leave it out to allow every file."
            );
            task_paths(
                folder.as_deref().unwrap_or(&self.runner.project_root),
                paths,
            )?;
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
            in_checkout: !read_only || folder.is_some(),
            folder,
        })
    }

    /// The folder a task names, or `None` when that is the project itself.
    fn opened_folder(&self, named: &str) -> Result<Option<PathBuf>> {
        let project = &self.runner.project_root;
        let is_project = |folder: PathBuf| {
            folder
                .canonicalize()
                .is_ok_and(|folder| project.canonicalize().is_ok_and(|root| root == folder))
        };
        if is_project(project.join(named)) {
            return Ok(None);
        }
        self.runner
            .opened_folders()
            .opened(named)
            .map(Some)
            .with_context(|| {
                format!("`folder` {named:?} is not open. The user can open it with /add-dir")
            })
    }

    /// Find the tasks that need a worktree and make sure they can get one.
    /// Empty when every task only reads the project.
    async fn prepare_checkouts(
        &self,
        tasks: &mut [PlannedTask],
        results: Results,
    ) -> Result<Sites> {
        // What builds on a changed project must see those changes.
        loop {
            let follows: Vec<usize> = (0..tasks.len())
                .filter(|&index| {
                    let task = &tasks[index];
                    !task.in_checkout
                        && task.after.iter().any(|&after| {
                            tasks[after].in_checkout && tasks[after].folder == task.folder
                        })
                })
                .collect();
            if follows.is_empty() {
                break;
            }
            for index in follows {
                tasks[index].in_checkout = true;
            }
        }
        for task in tasks.iter().filter(|task| task.in_checkout) {
            if let Some(tool) = task
                .spec
                .registry
                .names()
                .find(|name| !crate::tool::registry_assembly::works_in_checkout(name))
            {
                bail!(
                    "{NEEDS_WORKTREES}: task '{}' has the tool '{tool}', which cannot work in a worktree. Leave it out with `tools`",
                    task.id
                );
            }
        }
        let mut sites = Sites::new();
        for task in tasks.iter().filter(|task| task.in_checkout) {
            if sites.contains_key(&task.folder) {
                continue;
            }
            // Ordinary delegation does not require file declarations.
            // When any writer names its files, keep the same package
            // boundaries as a plan. Do not mix scoped and unscoped writers.
            let mut paths: BTreeMap<_, _> = tasks
                .iter()
                .filter(|other| other.in_checkout && other.folder == task.folder)
                .map(|other| (other.id.clone(), other.paths.clone()))
                .collect();
            if results == Results::Separate && paths.values().all(Option::is_none) {
                paths.clear();
            }
            let grounds = self.grounds(task.folder.as_deref(), paths).await;
            let mut grounds = grounds.with_context(|| match &task.folder {
                Some(folder) => format!(
                    "Nothing was started. Task '{}' cannot work in {}",
                    task.id,
                    folder.display()
                ),
                None => NEEDS_WORKTREES.to_owned(),
            })?;
            if results != Results::Separate || !grounds.base.packages.tasks.is_empty() {
                Arc::make_mut(&mut grounds.host).reads = super::ReadScope::Checkout;
            }
            sites.insert(task.folder.clone(), grounds);
        }
        Ok(sites)
    }

    /// Record what tasks start from in `folder`, or in the project.
    async fn grounds(
        &self,
        folder: Option<&Path>,
        paths: BTreeMap<String, Option<Vec<String>>>,
    ) -> Result<Grounds> {
        let mut host = self
            .runner
            .checkouts()
            .context("this session cannot create them")?
            .clone();
        if let Some(folder) = folder {
            host = Arc::new(host.for_folder(folder).await?);
        }
        let root = folder.unwrap_or(&self.runner.project_root);
        let base = host
            .baseline(root, self.runner.workspace_trust(), paths)
            .await?;
        Ok(Grounds {
            host,
            base: Arc::new(base),
            root: root.to_owned(),
            announced: Arc::default(),
        })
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
    // An earlier response can exhaust a waiting task's share. Its setup
    // commands can take minutes and ask for approval even without a model.
    if let Err(error) = SubagentRunner::check_allowance(share) {
        return (TaskEnd::not_started(Outcome::of(Err(error), &stop)), None);
    }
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
    let from: Vec<&Path> = std::iter::once(grounds.root.as_path())
        .chain(folders.iter().map(PathBuf::as_path))
        .collect();
    let of = grounds.name(runner);
    let place = if registry_is_read_only(&spec.registry) {
        format!("a worktree of {of} that holds the changes of the tasks you build on")
    } else {
        format!(
            "your own worktree of {of}. Change files only there and leave them uncommitted: \
your changes are reviewed and applied later"
        )
    };
    // Built-in writers already receive the checkout path in their system
    // context. Explicit paths in assignments still need relocation.
    spec.task = relocated(&spec.task, &from, &root);
    let location = if spec.is_batch_writer() {
        // Only the initial checkout lacks concurrent changes. A repair runs
        // in the combined tree and must address the failing integration check.
        if results == Results::Combined
            && spec.registry.get("bash").is_some()
            && let Some(task) = &spec.batch_task
        {
            spec.instructions.push_str(
                " Defer only checks requiring unfinished work from other tasks. In mixed \
suites, select all independent cases by name up front when possible. Keep deferred tests \
enabled for the combined run and report them.",
            );
            // The goal and shared plan can end with instructions for the final tree.
            let _ = write!(
                spec.task,
                "\n\nUse the local checks assigned to '{task}' here. Keep new cross-task tests \
separately selectable for the combined run when possible."
            );
        }
        "the cwd shown in Project context".into()
    } else {
        root.to_string_lossy()
    };
    let _ = write!(spec.task, "\n\nYou work in {location}, {place}.");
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
                    unconfirmed: checks.unconfirmed,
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
    sites: Sites,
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
    let order = launch_order(&after, budget);
    let mut work: Vec<Option<TaskWork>> = std::iter::repeat_with(|| None).take(count).collect();
    let mut folders: Vec<Option<PathBuf>> = vec![None; count];
    let mut passed: Vec<Vec<PassedCheck>> = vec![Vec::new(); count];
    // What it takes to send a result back to the agent that wrote it.
    let mut again: Vec<Option<(SubagentRunSpec, Option<Vec<String>>)>> = vec![None; count];
    let limits: Vec<TaskLimits> = tasks.iter().map(|task| task.limits).collect();
    let homes: Vec<Option<PathBuf>> = tasks.iter().map(|task| task.folder.clone()).collect();
    let mut waiting: Vec<Option<PlannedTask>> = tasks.into_iter().map(Some).collect();
    let mut outcomes: Vec<Option<Outcome>> = vec![None; count];
    let mut spent: Vec<UsageTotals> = Vec::with_capacity(count);
    let mut usage_turns = Vec::new();
    let mut evidence = Vec::new();
    let mut allowance = Allowance(budget);
    let mut combiner = sites
        .get(&None)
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
                && let Some((index, task)) = next_ready(&mut waiting, &held, &outcomes, &order)
            {
                let grounds = sites
                    .get(&task.folder)
                    .filter(|_| task.in_checkout)
                    .cloned();
                let start = match (&grounds, begins[index].take()) {
                    (Some(grounds), None) => {
                        let results: Vec<&StartingPoint> = task
                            .after
                            .iter()
                            .filter(|&&after| homes[after] == task.folder)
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
                let mut findings = findings(&task.after, &labels, &outcomes);
                for &after in &task.after {
                    // The worktree of a task in another repository is gone, and
                    // this one does not hold its files.
                    if homes[after] != task.folder
                        && let (Some(site), Some(worktree)) =
                            (sites.get(&homes[after]), &folders[after])
                    {
                        findings = relocated(&findings, &[worktree], &site.root);
                    }
                }
                spec.task.push_str(&findings);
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
                            .filter(|&&after| homes[after] == homes[index])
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
            // A successful task with no edits has no recovery point and
            // hence no Part. Its checks still apply to the final checkout
            // if the results it was inspecting made it into the assembly.
            for (index, checks) in passed.iter().enumerate() {
                if !checks.is_empty()
                    && matches!(outcomes[index], Some(Outcome::Succeeded(_)))
                    && work[index].as_ref().is_some_and(|w| w.settled.id.is_none())
                    && let Some(folder) = &folders[index]
                    && ancestors(&after, index)
                        .into_iter()
                        .all(|before| !combiner.is_left_out(&labels[before].0))
                {
                    combiner.include_checks(folder, checks);
                }
            }
            match combiner.finish().boxed().await {
                Ok(made) => combined = made,
                Err(error) => unfit = Some(error),
            }
        }
        spent.append(&mut combiner.spent);
        usage_turns.append(&mut combiner.turns);
    }
    let (heading, tasks, mut status) = report(&labels, &outcomes, &work);
    // Task success does not imply the combined checkout passed.
    let batch_warning = combined.as_ref().and_then(|result| result.warning);
    let task_checks = if results != Results::Separate && batch_warning.is_none() {
        task_check_notes(&outcomes, &work)
    } else {
        Vec::new()
    };
    let mut text = match batch_warning {
        Some(warning) => warning.summary().to_owned(),
        // All workers can finish even when only a subset fits together.
        None if status.is_success() && combined.as_ref().is_some_and(|result| !result.complete) => {
            "Only some changes were combined.".to_owned()
        }
        None if status.is_success() && !task_checks.is_empty() => {
            format!("{} finished.", counted(labels.len(), "task"))
        }
        None => heading,
    };
    if results != Results::Separate {
        if !task_checks.is_empty() {
            let _ = write!(text, " Task checks · {}.", task_checks.join(", "));
        }
        text.push_str(&not_done(&labels, &outcomes));
    }
    if results == Results::AcrossRepositories
        || (results == Results::Separate
            && sites
                .values()
                .any(|site| !site.base.packages.tasks.is_empty()))
    {
        text.push_str("\n\nReview each change separately. Nothing has been applied.");
        for index in in_order(&after) {
            if let Some(id) = work[index].as_ref().and_then(|w| w.settled.id.as_ref()) {
                let name = sites[&homes[index]].name(runner);
                let _ = write!(
                    text,
                    "\n- {} in {name} · `bonsai recovery inspect {id}`",
                    labels[index].0
                );
                if let Some(scope) = sites[&homes[index]]
                    .base
                    .packages
                    .tasks
                    .get(&labels[index].0)
                {
                    let _ = write!(
                        text,
                        " · Package checks pending for {}. No full workspace tests ran here.",
                        scope.tests.join(", ")
                    );
                }
            }
        }
    }
    if results == Results::Combined
        && combined.is_none()
        && let Some(scope) = sites
            .get(&None)
            .and_then(|site| site.base.packages.combined.as_ref())
    {
        let _ = write!(
            text,
            " Combined package tests were not run for {}.",
            scope.tests.join(", ")
        );
    }
    let mut completed_plan_tasks = Vec::new();
    if let Some(combined) = combined {
        completed_plan_tasks = combined.accepted;
        let _ = write!(text, "\n\n{}", combined.text);
        if !combined.complete {
            status = ToolExecutionStatus::Failed;
        }
        text.push_str(&tasks);
    } else {
        if let Some(error) = &unfit {
            let _ = write!(text, "\n\nThe results could not be combined: {error:#}.");
            status = ToolExecutionStatus::Failed;
        }
        text.push_str(&tasks);
        for (home, grounds) in sites.iter().filter(|_| !cancellation.is_cancelled()) {
            let here = in_order(&after)
                .into_iter()
                .filter(|&index| homes[index] == *home)
                .collect();
            let name = grounds.name(runner);
            text.push_str(&outlook(&grounds.base, &name, here, &labels, &outcomes, &work).await);
        }
    }
    // A task that needed no edits leaves no recovery point. It still
    // finished if the work it relied on made it into the combined result.
    // In dependency order, that also covers chains of clean worktrees.
    if results == Results::Combined && unfit.is_none() && !cancellation.is_cancelled() {
        for index in in_order(&after) {
            if matches!(outcomes[index], Some(Outcome::Succeeded(_)))
                && work[index].as_ref().is_some_and(|w| w.settled.id.is_none())
                && after[index]
                    .iter()
                    .all(|&before| completed_plan_tasks.contains(&labels[before].0))
            {
                completed_plan_tasks.push(labels[index].0.clone());
            }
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
        completed_plan_tasks,
        batch_warning,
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

/// Start long dependency chains early so independent tasks can fill the
/// other slots. Keep declaration order for ties and for budgets whose
/// rounding or unused shares depend on which tasks start first.
fn launch_order(after: &[Vec<usize>], budget: ChildBudget) -> Vec<usize> {
    let mut order: Vec<_> = (0..after.len()).collect();
    if !(2..after.len()).contains(&Allowance(budget).width())
        || budget.billed_tokens.is_some()
        || budget.cost_micros.is_some()
    {
        return order;
    }
    let mut depth = vec![0usize; after.len()];
    for task in in_order(after).into_iter().rev() {
        for &before in &after[task] {
            depth[before] = depth[before].max(depth[task] + 1);
        }
    }
    order.sort_by_key(|&task| std::cmp::Reverse(depth[task]));
    order
}

/// The first ready task in launch order, except those held back by conflicts.
fn next_ready(
    waiting: &mut [Option<PlannedTask>],
    held: &[bool],
    outcomes: &[Option<Outcome>],
    order: &[usize],
) -> Option<(usize, PlannedTask)> {
    let index = order.iter().copied().find(|&index| {
        !held[index]
            && waiting[index].as_ref().is_some_and(|task| {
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

/// A task can finish even if a check in its own worktree failed. ChildChecks
/// has already resolved retries by command and directory on the final files.
fn task_check_notes(outcomes: &[Option<Outcome>], work: &[Option<TaskWork>]) -> Vec<String> {
    let (mut failed, mut blocked, mut stale, mut unconfirmed) = (0, 0, 0, 0);
    for (outcome, work) in outcomes.iter().zip(work) {
        let (Some(Outcome::Succeeded(_)), Some(work)) = (outcome, work) else {
            continue;
        };
        unconfirmed += work.unconfirmed;
        for check in &work.checks {
            match check.result {
                FinalResult::Passed => {}
                FinalResult::Failed => failed += 1,
                FinalResult::Blocked => blocked += 1,
                FinalResult::FilesChanged => stale += 1,
            }
        }
    }
    [
        (failed, "failed"),
        (blocked, "blocked"),
        (stale, "out of date"),
        (unconfirmed, "unconfirmed"),
    ]
    .into_iter()
    .filter(|(count, _)| *count != 0)
    .map(|(count, state)| format!("{count} {state}"))
    .collect()
}

/// Which tasks did not succeed and why, for the summary the user reads.
fn not_done(labels: &[(String, String)], outcomes: &[Option<Outcome>]) -> String {
    let mut text = String::new();
    for ((id, agent), outcome) in labels.iter().zip(outcomes) {
        let Some(outcome) = outcome else { continue };
        if matches!(outcome, Outcome::Succeeded(_)) {
            continue;
        }
        let reason = outcome.text().trim().lines().next().unwrap_or_default();
        // The task label already says it failed. Only shorten a denial from
        // this worker in the summary, leaving its full report unchanged.
        let (separator, reason) = if matches!(outcome, Outcome::Failed(_))
            && let Some(denial) = reason.strip_prefix(&format!(
                "'{agent}' subagent did not complete: Completion rejected: "
            ))
            && denial.starts_with("permission denied by user for ")
        {
            // Drop only the guard's period. The command can itself end in dots.
            (" · ", denial.strip_suffix('.').unwrap_or(denial))
        } else {
            (". ", reason.trim_end_matches([':', '.']))
        };
        let shown: String = reason.chars().take(MAX_REASON_CHARS).collect();
        let more = if shown.len() < reason.len() {
            "…"
        } else if shown.ends_with('.') {
            ""
        } else {
            "."
        };
        let label = did(outcome.label());
        let _ = write!(text, "\n- '{id}' {label}{separator}{shown}{more}");
    }
    if !text.is_empty() {
        text.insert(0, '\n');
    }
    text
}

impl TaskWork {
    /// What the task left, for the parent.
    pub(super) fn summary(&self) -> String {
        let mut text = match &self.settled.id {
            Some(id) => format!("Recovery {id}: {}", self.change_summary()),
            None => "It changed no files.".to_owned(),
        };
        if self.unconfirmed == 0 || !self.checks.is_empty() {
            text.push_str(&self.check_summary("No checks recorded.", &[]));
        }
        if self.unconfirmed > 0 {
            let _ = write!(text, " {} unconfirmed.", counted(self.unconfirmed, "check"));
        }
        text
    }

    /// The file list and baseline, kept in the expandable tool report.
    pub(super) fn change_summary(&self) -> String {
        let SettledCheckout {
            changes, baseline, ..
        } = &self.settled;
        let (added, removed) = changes.iter().fold((0, 0), |(added, removed), file| {
            (added + file.added, removed + file.removed)
        });
        let mut text = format!(
            "{} changed (+{added} -{removed}) since {}: ",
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

    /// Verification shown with the result as well as each task.
    pub(super) fn check_summary(&self, empty: &str, inconclusive: &[usize]) -> String {
        let mut text = String::new();
        if self.checks.is_empty() {
            let _ = write!(text, " {empty}");
        } else {
            let checks: Vec<String> = self
                .checks
                .iter()
                .enumerate()
                .map(|(index, check)| {
                    let phrase = if inconclusive.contains(&index) {
                        "ran without a clear result"
                    } else {
                        check.result.phrase()
                    };
                    format!("`{}` {phrase}", check.command)
                })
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

/// Whether the succeeded results `here`, all from the repository `name`, fit
/// together, found without applying them, and how to apply them.
async fn outlook(
    base: &BatchBaseline,
    name: &str,
    here: Vec<usize>,
    labels: &[(String, String)],
    outcomes: &[Option<Outcome>],
    work: &[Option<TaskWork>],
) -> String {
    let results: Vec<(usize, &StartingPoint, &RecoveryId)> = here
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
    let mut text = format!("\n\nNothing is applied to {name} yet.");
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
    text.push_str(match results.len() {
        1 => " The user can apply it with:",
        _ => " The user can apply them in this order:",
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_denial_summary_keeps_the_action_and_full_detail() {
        let labels = [("report".to_owned(), "batch".to_owned())];
        for (action, end) in [
            (r#"write: "report.txt" [workspace-write]"#, "."),
            ("ls ..", ""),
        ] {
            let reason = format!("permission denied by user for {action}");
            let detail = format!(
                "'batch' subagent did not complete: Completion rejected: {reason}.\n\nRecovery note."
            );
            let outcomes = [Some(Outcome::Failed(detail.clone()))];
            let (heading, tasks, status) = report(&labels, &outcomes, &[None]);

            assert_eq!(status, ToolExecutionStatus::Failed);
            assert_eq!(heading, "0 of 1 tasks succeeded.");
            assert_eq!(tasks, format!("\n\n## report · batch · failed\n\n{detail}"));
            assert_eq!(
                not_done(&labels, &outcomes),
                format!("\n\n- 'report' failed · {reason}{end}")
            );
        }
    }

    #[test]
    fn batch_denial_summary_only_shortens_the_matching_failure_prefix() {
        let labels = [("report".to_owned(), "batch".to_owned())];
        let wrapper = "subagent did not complete: Completion rejected:";
        for reason in [
            format!("'other' {wrapper} permission denied by user for ls"),
            format!("quoted: 'batch' {wrapper} permission denied by user for ls"),
            format!("'batch' {wrapper} a required check failed"),
        ] {
            let outcomes = [Some(Outcome::Failed(format!("{reason}.")))];
            assert_eq!(
                not_done(&labels, &outcomes),
                format!("\n\n- 'report' failed. {reason}.")
            );
        }
    }
}
