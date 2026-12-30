use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Result, anyhow};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::catalog::{SubagentRunLimits, registry_is_read_only};
use super::checkouts::{CheckoutHost, ChildChecks};
use super::lifecycle::{ActiveSubagentRun, CancelSubagentOnDrop};
use crate::agent::{
    ActiveModelIdentity, Agent, AgentRunResult, ExecutionLane, ExecutionLaneKind, UsageTotals,
    UsageTurn,
};
use crate::model_catalog::ConnectionId;
use crate::output::SharedSink;
use crate::provider::{PromptEstimator, Provider};
use crate::resource::skill::{SharedSkillRegistry, SkillRegistry, shared_registry, snapshot};
use crate::run_budget::MAX_CONCURRENT_SUBAGENTS;
use crate::self_review::SelfReviewMode;
use crate::subagent::{
    RecordingSink, SubagentModelChain, SubagentRegistry, SubagentRunGuard, SubagentStatus,
};
use crate::tool::read_evidence::DelegatedReadEvidence;
use crate::tool::{ProjectInfoRuntime, ReadTracker, ToolRegistry};

const SELF_REVIEW_MAX_ITERATIONS: usize = 12;
const SELF_REVIEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(360);
// Self-review runs the same slow reasoning models through the same "budget
// exhausted, conclude now" path as the delegation lanes, so a 45s conclude window
// cut them off mid-synthesis and discarded the review. Match the generous
// delegation conclude budget (catalog.rs SUBAGENT_CONCLUDE_TIMEOUT), scaled to
// self-review's tighter 270s wall-clock. Don't shrink this back.
const SELF_REVIEW_CONCLUDE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// A pull request can touch many files, and nobody waits in a conversation.
const REVIEWER_LIMITS: SubagentRunLimits = SubagentRunLimits {
    max_iterations: 40,
    timeout: std::time::Duration::from_secs(900),
    conclude_timeout: SELF_REVIEW_CONCLUDE_TIMEOUT,
};
/// All a reviewer of other people's code gets: nothing that runs commands,
/// changes files or reaches the network.
const REVIEWER_TOOLS: [&str; 6] = [
    "read",
    "read_region",
    "read_symbol",
    "grep",
    "glob",
    "symbol_search",
];

/// Runtime provider and model-budget settings for a nested subagent.
pub(crate) struct SubagentProviderConfig {
    pub(crate) provider: Box<dyn Provider>,
    pub(crate) context_budget_tokens: usize,
    pub(crate) prompt_estimator: PromptEstimator,
    /// The model this config targets (the override model, or the parent's current
    /// model), recorded on the run so `/subagents` can show what it used.
    pub(crate) model: String,
    /// Exact provider/model attribution for persisted per-turn usage. Test-only
    /// factories may omit it; production resolution always supplies it.
    pub(crate) active_model_identity: Option<ActiveModelIdentity>,
    /// Optional one-shot backup resolved alongside the primary assignment.
    pub(crate) backup: Option<Box<SubagentProviderConfig>>,
}

impl SubagentProviderConfig {
    pub(crate) fn new(
        provider: Box<dyn Provider>,
        context_budget_tokens: usize,
        prompt_estimator: PromptEstimator,
        model: String,
    ) -> Self {
        Self {
            provider,
            context_budget_tokens,
            prompt_estimator,
            model,
            active_model_identity: None,
            backup: None,
        }
    }

    #[must_use]
    pub(crate) fn with_active_model_identity(mut self, provider_id: &str, model: &str) -> Self {
        self.active_model_identity = Some(ActiveModelIdentity {
            provider_id: provider_id
                .parse()
                .unwrap_or_else(|_| ConnectionId::fallback("unknown")),
            model: model.to_string(),
        });
        self
    }

    #[must_use]
    pub(crate) fn with_backup(mut self, backup: Option<Self>) -> Self {
        self.backup = backup.map(Box::new);
        self
    }
}

type SubagentProviderFuture = Pin<Box<dyn Future<Output = SubagentProviderConfig> + Send>>;

/// Mints a fresh provider and model-budget settings for a nested subagent. Takes
/// the agent name (so a live `/subagents` override can be looked up) and the
/// agent's declared frontmatter override; precedence is **live > frontmatter >
/// parent's current model**.
pub(crate) type SubagentProviderFactory =
    Arc<dyn Fn(String, SubagentModelChain) -> SubagentProviderFuture + Send + Sync>;

/// Rebuilds a scoped subagent registry for one run.
///
/// The source registry carries the granted tool names. The factory swaps in
/// run-local instances for tools that hold mutable safety state, such as the
/// read-before-write tracker.
pub(crate) type SubagentToolRegistryFactory = Arc<
    dyn Fn(&ToolRegistry, Arc<ProjectInfoRuntime>, ReadTracker) -> Result<Arc<ToolRegistry>>
        + Send
        + Sync,
>;

/// Zero usage that reads as *priced* (`cost_micros: Some(0)`), returned alongside
/// failures that happen before the nested model receives a request.
fn zero_priced_usage() -> UsageTotals {
    UsageTotals {
        cost_micros: Some(0),
        ..UsageTotals::default()
    }
}

/// The shared core that runs a nested subagent to completion: builds a
/// fresh [`Agent`], runs it on a [`RecordingSink`] (so `/subagents` shows it live),
/// and returns only its conclusion + token usage. Used by both the `agent` tool
/// and the self-review pass. `Clone` (all fields are `Arc`/cheap), so one runner
/// can be shared between the tool and the parent agent.
#[derive(Clone)]
pub(crate) struct SubagentRunner {
    provider_factory: SubagentProviderFactory,
    /// Read-only registry built-in subagents run with. Excludes write/mutating
    /// tools and the `agent` tool itself (no recursion).
    sub_registry: Arc<ToolRegistry>,
    /// The full grantable registry (read-only + write/edit/bash/rename/…), the
    /// filter source for a *custom* subagent's declared `tools:`. Mutating tools
    /// prompt under the current policy. Built-ins never use this.
    full_registry: Arc<ToolRegistry>,
    /// Rebuilds the granted registry for a single run, binding tools that carry
    /// safety state to that run's fresh read tracker.
    registry_factory: SubagentToolRegistryFactory,
    /// Base project_info runtime; cloned per run so concurrent subagents don't
    /// clobber each other's advertised tool list.
    project_info_runtime: Arc<ProjectInfoRuntime>,
    /// Live registry of subagent runs, surfaced by `/subagents`.
    subagents: Arc<SubagentRegistry>,
    pub(super) project_root: PathBuf,
    semaphore: Arc<Semaphore>,
    active_runs: Arc<StdMutex<BTreeMap<String, CancellationToken>>>,
    background_wake_enabled: bool,
    skills: SharedSkillRegistry,
    /// Folders outside the project the session may read, so its helpers may too.
    read_folders: crate::tool::ReadFolders,
    policy: Option<ToolPolicy>,
    /// Gives tasks of a batch a worktree of their own. `None` where sessions
    /// are not saved, as in evals.
    checkouts: Option<Arc<CheckoutHost>>,
    workplace: Workplace,
}

/// What decides about the tool calls of a subagent. The tools enforce it, and
/// the subagent is told.
#[derive(Clone)]
pub(crate) struct ToolPolicy {
    pub(crate) yolo_mode: crate::yolo::YoloMode,
    pub(crate) sandbox: crate::sandbox::CommandSandbox,
    pub(crate) interaction: Arc<crate::interaction::InteractionService>,
}

/// Where the runs of a [`SubagentRunner`] work.
#[derive(Clone)]
enum Workplace {
    /// The project folder, which one writer at a time may change.
    Project,
    /// A worktree nobody else uses. The checks run there are kept.
    Checkout {
        config: Arc<crate::config::Config>,
        checks: ChildChecks,
        memory: Option<Arc<crate::memory::MemoryService>>,
    },
}

impl std::fmt::Debug for SubagentRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubagentRunner")
            .field("project_root", &self.project_root)
            .finish_non_exhaustive()
    }
}

struct ScopedRunTools {
    run_registry: Arc<ToolRegistry>,
    run_read_tracker: ReadTracker,
    project_info_runtime: Arc<ProjectInfoRuntime>,
    trust: crate::workspace_trust::WorkspaceTrust,
    skills_index: String,
}

#[derive(Clone)]
pub(super) struct SubagentRunSpec {
    pub(super) label: String,
    /// Its id among tasks that were declared together.
    pub(super) batch_task: Option<String>,
    pub(super) instructions: String,
    pub(super) task: String,
    pub(super) registry: Arc<ToolRegistry>,
    // A skipped grant leaves a narrower registry, but the original target
    // still cannot be classified as read-only for concurrent dispatch.
    pub(super) unresolved_grant: Option<String>,
    pub(super) model_chain: SubagentModelChain,
    pub(super) lane_kind: ExecutionLaneKind,
    pub(super) limits: SubagentRunLimits,
}

impl SubagentRunSpec {
    pub(super) fn is_batch_writer(&self) -> bool {
        self.batch_task.is_some()
            && self.label == crate::subagent::BuiltinSubagentId::Batch.as_str()
    }
}

/// One reviewer with a fresh context that can only read the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewerRun {
    pub(crate) label: String,
    pub(crate) instructions: String,
    pub(crate) task: String,
}

#[derive(Clone, Default)]
pub(crate) struct SelfReviewRunOptions {
    pub(crate) model_override: Option<crate::subagent::SubagentModelOverride>,
    pub(crate) child_budget: crate::run_budget::ChildBudget,
    pub(crate) effect_observer: Option<SharedSink>,
}

impl std::fmt::Debug for SelfReviewRunOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelfReviewRunOptions")
            .field("model_override", &self.model_override)
            .field("child_budget", &self.child_budget)
            .field("effect_observer", &self.effect_observer.is_some())
            .finish()
    }
}

/// What one nested run hands back: its conclusion or error, the usage it
/// spent, and the read evidence the parent may import.
type SubagentRunOutput = (
    Result<String>,
    UsageTotals,
    Vec<UsageTurn>,
    Vec<DelegatedReadEvidence>,
);

/// End a run that failed before any model request. No usage was incurred, so
/// report zero-but-priced usage and absorbing it stays a no-op.
fn abort_before_model(
    guard: &SubagentRunGuard,
    status: SubagentStatus,
    detail: Option<String>,
    error: anyhow::Error,
) -> SubagentRunOutput {
    guard.finish_with_usage(status, detail, Some(zero_priced_usage()), Vec::new());
    (Err(error), zero_priced_usage(), Vec::new(), Vec::new())
}

/// A finished nested run, ready to be recorded and turned into its result.
struct RunSettlement<'a> {
    guard: &'a SubagentRunGuard,
    subagent: &'a Agent,
    subtask_id: &'a str,
    subagents: &'a Arc<SubagentRegistry>,
    usage: UsageTotals,
    usage_turns: &'a [UsageTurn],
}

impl RunSettlement<'_> {
    fn finish(&self, status: SubagentStatus, detail: Option<String>) {
        self.guard
            .finish_with_usage(status, detail, Some(self.usage), self.usage_turns.to_vec());
    }

    /// Read evidence the child gathered for `conclusion`, also recorded for
    /// `/subagents`.
    fn delegated_evidence(&self, conclusion: &str) -> Vec<DelegatedReadEvidence> {
        let evidence = self
            .subagent
            .delegated_read_evidence_manifest(self.subtask_id, conclusion);
        self.subagents
            .set_delegated_read_evidence(self.subtask_id, evidence.clone());
        evidence
    }

    /// Settle a run that returned on its own.
    fn settle_result(
        &self,
        label: &str,
        run_result: AgentRunResult,
    ) -> (Result<String>, Vec<DelegatedReadEvidence>) {
        match run_result {
            AgentRunResult::Completed(conclusion) => {
                let evidence = self.delegated_evidence(&conclusion);
                self.finish(SubagentStatus::Succeeded, Some(conclusion.clone()));
                (Ok(conclusion), evidence)
            }
            AgentRunResult::Interrupted(partial) => {
                let report = failure_with_partial(
                    &format!("'{label}' subagent interrupted"),
                    (!partial.trim().is_empty()).then_some(partial.as_str()),
                );
                self.finish(SubagentStatus::Cancelled, Some(report.clone()));
                (Err(anyhow!(report)), Vec::new())
            }
            AgentRunResult::Incomplete { failure, .. } => {
                self.finish(SubagentStatus::Failed, Some(failure.detail.clone()));
                (
                    Err(anyhow!(
                        "'{label}' subagent did not complete: {}",
                        failure.detail
                    )),
                    Vec::new(),
                )
            }
            AgentRunResult::Waiting(reason) => {
                self.finish(
                    SubagentStatus::Failed,
                    Some(format!("nested wait state: {reason:?}")),
                );
                (
                    Err(anyhow!("nested agent entered wait state: {reason:?}")),
                    Vec::new(),
                )
            }
        }
    }

    /// Settle an errored or timed-out run, keeping whatever partial result
    /// and read evidence it produced.
    fn fail_with_partial(
        &self,
        status: SubagentStatus,
        message: &str,
        partial_result: Option<&str>,
    ) -> (Result<String>, Vec<DelegatedReadEvidence>) {
        let report = failure_with_partial(message, partial_result);
        let evidence = self.delegated_evidence(partial_result.unwrap_or(""));
        self.finish(status, Some(report.clone()));
        (Err(anyhow!(report)), evidence)
    }
}

impl SubagentRunner {
    #[cfg(test)]
    pub(crate) fn new(
        provider_factory: SubagentProviderFactory,
        sub_registry: Arc<ToolRegistry>,
        full_registry: Arc<ToolRegistry>,
        _read_tracker: ReadTracker,
        project_info_runtime: Arc<ProjectInfoRuntime>,
        subagents: Arc<SubagentRegistry>,
        project_root: PathBuf,
    ) -> Self {
        let registry_factory = default_subagent_registry_factory(project_root.clone());
        Self::new_with_registry_factory(
            provider_factory,
            sub_registry,
            full_registry,
            registry_factory,
            project_info_runtime,
            subagents,
            project_root,
        )
    }

    pub(crate) fn new_with_registry_factory(
        provider_factory: SubagentProviderFactory,
        sub_registry: Arc<ToolRegistry>,
        full_registry: Arc<ToolRegistry>,
        registry_factory: SubagentToolRegistryFactory,
        project_info_runtime: Arc<ProjectInfoRuntime>,
        subagents: Arc<SubagentRegistry>,
        project_root: PathBuf,
    ) -> Self {
        Self {
            provider_factory,
            sub_registry,
            full_registry,
            registry_factory,
            project_info_runtime,
            subagents,
            project_root,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_SUBAGENTS)),
            active_runs: Arc::new(StdMutex::new(BTreeMap::new())),
            background_wake_enabled: false,
            skills: shared_registry(SkillRegistry::empty()),
            read_folders: crate::tool::ReadFolders::default(),
            policy: None,
            checkouts: None,
            workplace: Workplace::Project,
        }
    }

    #[must_use]
    pub(crate) fn with_checkouts(mut self, checkouts: CheckoutHost) -> Self {
        self.checkouts = Some(Arc::new(checkouts));
        self
    }

    pub(super) fn checkouts(&self) -> Option<&Arc<CheckoutHost>> {
        self.checkouts.as_ref()
    }

    pub(super) fn workspace_trust(&self) -> crate::workspace_trust::WorkspaceTrust {
        self.project_info_runtime.workspace_trust()
    }

    /// The same runner for one task that works in a checkout at `root`, with
    /// tools from `registry_factory`. `checks` receives what the task checked.
    pub(super) fn in_checkout(
        &self,
        root: PathBuf,
        other_project: Option<&std::path::Path>,
        registry_factory: SubagentToolRegistryFactory,
        config: Arc<crate::config::Config>,
        checks: ChildChecks,
        memory: Option<Arc<crate::memory::MemoryService>>,
    ) -> Self {
        Self {
            project_root: root,
            project_info_runtime: Arc::new(
                self.project_info_runtime
                    .fork(self.project_info_runtime.provider_state())
                    .in_worktree(&self.project_root, other_project),
            ),
            registry_factory,
            workplace: Workplace::Checkout {
                config,
                checks,
                memory,
            },
            ..self.clone()
        }
    }

    /// Share the live skills index used by the registered skill tool.
    pub(crate) fn skills(mut self, skills: SharedSkillRegistry) -> Self {
        self.skills = skills;
        self
    }

    #[must_use]
    pub(crate) fn read_folders(mut self, folders: crate::tool::ReadFolders) -> Self {
        self.read_folders = folders;
        self
    }

    #[must_use]
    pub(crate) fn policy(mut self, policy: ToolPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// The same runner for tools whose commands `sandbox` confines.
    pub(super) fn confined_by(mut self, sandbox: crate::sandbox::CommandSandbox) -> Self {
        if let Some(policy) = &mut self.policy {
            policy.sandbox = sandbox;
        }
        self
    }

    pub(super) fn opened_folders(&self) -> &crate::tool::ReadFolders {
        &self.read_folders
    }

    #[must_use]
    pub(crate) fn with_background_wake(mut self) -> Self {
        self.background_wake_enabled = true;
        self
    }

    pub(crate) fn has_background_wake(&self) -> bool {
        self.background_wake_enabled
    }

    /// The default read-only registry, used by built-in agents and as the default
    /// (`tools:` unset) for a custom agent.
    pub(crate) fn read_only_registry(&self) -> &Arc<ToolRegistry> {
        &self.sub_registry
    }

    /// The full grantable registry a *custom* subagent's `tools:` scopes from.
    pub(crate) fn full_registry(&self) -> &Arc<ToolRegistry> {
        &self.full_registry
    }

    /// The read-only registry without Git or user interaction, for self-review.
    /// The reviewer is handed a curated, baseline-scoped diff in its task and
    /// must judge *that*; letting it run its own `git diff` would pull in
    /// unrelated working-tree changes the baseline deliberately excluded.
    /// Enforcing the exclusion in the registry — not just the prose instruction
    /// the model can ignore — is the real guardrail.
    pub(crate) fn review_registry(&self) -> Arc<ToolRegistry> {
        Arc::new(
            self.sub_registry
                .filtered(|name| !matches!(name, "git" | "question")),
        )
    }

    /// Cancel every currently running subagent backed by this runner. This is
    /// used by parent-run cancellation so the `/subagents` state and nested
    /// provider calls are stopped together.
    pub(crate) fn cancel_all_running(&self) -> usize {
        let active = {
            let active_runs = self.active_runs.lock().unwrap_or_else(|p| p.into_inner());
            active_runs
                .iter()
                .map(|(id, token)| (id.clone(), token.clone()))
                .collect::<Vec<_>>()
        };
        for (_id, token) in &active {
            token.cancel();
        }
        for (id, _token) in &active {
            self.subagents.finish(id, SubagentStatus::Cancelled, None);
        }
        active.len()
    }

    /// Let [`Self::cancel_all_running`] stop a batch as a whole, including the
    /// tasks that have not started. Lasts as long as the returned guard.
    pub(super) fn track_group(&self, token: CancellationToken) -> ActiveSubagentRun {
        let id = format!("batch-{}", uuid::Uuid::now_v7());
        ActiveSubagentRun::insert(self.active_runs.clone(), id, token)
    }

    /// True until the run futures have actually dropped, not merely until their
    /// display records were terminalized by cancellation.
    pub(crate) fn has_active_runs(&self) -> bool {
        !self
            .active_runs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    }

    pub(crate) fn subagents(&self) -> &Arc<SubagentRegistry> {
        &self.subagents
    }

    /// Runs one reviewer to its answer.
    pub(crate) async fn run_reviewer(
        &self,
        run: ReviewerRun,
        cancellation: CancellationToken,
        child_budget: crate::run_budget::ChildBudget,
    ) -> SubagentRunOutput {
        let registry = self
            .sub_registry
            .filtered(|name| REVIEWER_TOOLS.contains(&name));
        let spec = SubagentRunSpec {
            batch_task: None,
            label: run.label,
            instructions: run.instructions,
            task: run.task,
            registry: Arc::new(registry),
            unresolved_grant: None,
            model_chain: SubagentModelChain::single(None),
            lane_kind: ExecutionLaneKind::Subagent,
            limits: REVIEWER_LIMITS,
        };
        self.run_new_with_budget(spec, cancellation, child_budget, None)
            .await
    }

    pub(crate) async fn run_self_review(
        &self,
        tool_call_id: &str,
        instructions: &str,
        task: &str,
        registry: Arc<ToolRegistry>,
        cancellation: CancellationToken,
        options: SelfReviewRunOptions,
    ) -> (
        Result<String>,
        UsageTotals,
        Vec<UsageTurn>,
        Vec<DelegatedReadEvidence>,
        SubagentStatus,
    ) {
        let spec = SubagentRunSpec {
            batch_task: None,
            label: "self-review".to_string(),
            instructions: instructions.to_string(),
            task: task.to_string(),
            registry,
            unresolved_grant: None,
            model_chain: SubagentModelChain::single(options.model_override),
            lane_kind: ExecutionLaneKind::SelfReview,
            limits: SubagentRunLimits {
                max_iterations: SELF_REVIEW_MAX_ITERATIONS,
                timeout: SELF_REVIEW_TIMEOUT,
                conclude_timeout: SELF_REVIEW_CONCLUDE_TIMEOUT,
            },
        };
        let subtask_id = self.subagents.register(&spec.label, &spec.task, false);
        let _ = self
            .subagents
            .attach_tool_call(&subtask_id, tool_call_id.to_string());
        let (result, usage, turns, evidence) = self
            .run_registered(
                spec,
                subtask_id.clone(),
                cancellation,
                true,
                options.child_budget,
                options.effect_observer,
            )
            .await;
        let status = self
            .subagents
            .snapshot(&subtask_id)
            .map_or(SubagentStatus::Failed, |snapshot| snapshot.status);
        (result, usage, turns, evidence, status)
    }

    #[cfg(test)]
    pub(super) async fn run_new(
        &self,
        spec: SubagentRunSpec,
        cancellation: CancellationToken,
    ) -> (
        Result<String>,
        UsageTotals,
        Vec<UsageTurn>,
        Vec<DelegatedReadEvidence>,
    ) {
        self.run_new_with_budget(spec, cancellation, Default::default(), None)
            .await
    }

    pub(super) async fn run_new_with_budget(
        &self,
        spec: SubagentRunSpec,
        cancellation: CancellationToken,
        child_budget: crate::run_budget::ChildBudget,
        effect_observer: Option<SharedSink>,
    ) -> (
        Result<String>,
        UsageTotals,
        Vec<UsageTurn>,
        Vec<DelegatedReadEvidence>,
    ) {
        let subtask_id = self.subagents.register(&spec.label, &spec.task, false);
        // Link the run to the `agent` tool call driving it (foreground runs
        // never reach the detached attach path in the run loop), so the TUI
        // can surface run details — e.g. the actual model — on that call.
        // Internal lanes (self-review) run outside a tool dispatch and get no id.
        if let Some(tool_call_id) = crate::tool::current_tool_call_id() {
            let _ = self.subagents.attach_tool_call(&subtask_id, tool_call_id);
        }
        self.run_registered(
            spec,
            subtask_id,
            cancellation,
            true,
            child_budget,
            effect_observer,
        )
        .await
    }

    /// Start a read-only detached subagent and return immediately. The spawned
    /// run records completion in [`SubagentRegistry`]; the parent agent drains it
    /// later through the background-context wake path.
    pub(super) fn run_in_background(
        &self,
        spec: SubagentRunSpec,
        effect_observer: Option<SharedSink>,
    ) -> String {
        let subtask_id = self.subagents.register(&spec.label, &spec.task, true);
        let runner = self.clone();
        let token = CancellationToken::new();
        // Track the token before spawning. If Ctrl+C lands after this method
        // returns but before the spawned future is first polled, cancellation
        // must still reach the detached run.
        let active_run =
            ActiveSubagentRun::insert(self.active_runs.clone(), subtask_id.clone(), token.clone());
        tokio::spawn({
            let subtask_id = subtask_id.clone();
            async move {
                let _active_run = active_run;
                let (result, _totals, _turns, _evidence) = runner
                    .run_registered(
                        spec,
                        subtask_id,
                        token,
                        false,
                        Default::default(),
                        effect_observer,
                    )
                    .await;
                if let Err(err) = result {
                    tracing::error!(%err, "subagent execution failed");
                }
            }
        });
        subtask_id
    }

    /// Reject a fully spent share before opening a checkout or admitting a run.
    pub(super) fn check_allowance(budget: crate::run_budget::ChildBudget) -> Result<()> {
        anyhow::ensure!(
            budget.billed_tokens != Some(0) && budget.cost_micros != Some(0),
            "No session token or cost allowance remains for this subagent"
        );
        Ok(())
    }

    async fn run_registered(
        &self,
        mut spec: SubagentRunSpec,
        subtask_id: String,
        cancellation: CancellationToken,
        track_active: bool,
        child_budget: crate::run_budget::ChildBudget,
        effect_observer: Option<SharedSink>,
    ) -> SubagentRunOutput {
        // A child token lets this nested run be cancelled from the parent token,
        // while the drop guard covers hard parent aborts where the parent token
        // might otherwise never be flipped before the future is dropped.
        let run_cancellation = cancellation.child_token();
        let _cancellation_guard = CancelSubagentOnDrop::new(run_cancellation.clone());
        let guard = SubagentRunGuard::new(self.subagents.clone(), subtask_id.clone());
        let _active_run = track_active.then(|| {
            ActiveSubagentRun::insert(
                self.active_runs.clone(),
                subtask_id.clone(),
                run_cancellation.clone(),
            )
        });

        // These set-up failures happen before any model request, so no usage was
        // incurred; report zero-but-priced usage so absorbing it stays a no-op.
        if let Err(error) = Self::check_allowance(child_budget) {
            return Self::fail_setup(&guard, error);
        }
        let tools = match self.scoped_run_tools(&spec.registry) {
            Ok(tools) => tools,
            Err(err) => return Self::fail_setup(&guard, err),
        };
        let (_permit, run_config) = match self.admit_subagent(&mut spec, &run_cancellation).await {
            Ok(value) => value,
            Err(SubagentStatus::Cancelled) => {
                return abort_before_model(
                    &guard,
                    SubagentStatus::Cancelled,
                    None,
                    anyhow!("'{}' subagent cancelled", spec.label),
                );
            }
            Err(_) => {
                return abort_before_model(
                    &guard,
                    SubagentStatus::Failed,
                    Some("error: subagent scheduler unavailable".to_string()),
                    anyhow!("subagent scheduler unavailable"),
                );
            }
        };
        let subagent = match self.build_scoped_agent(
            &mut spec,
            &subtask_id,
            tools,
            run_config,
            child_budget,
        ) {
            Ok(subagent) => subagent,
            Err(err) => return Self::fail_setup(&guard, err),
        };
        // Record the subagent's live activity so `/subagents` can show it while it
        // runs; only the final conclusion crosses back to the caller.
        let sink: SharedSink = Arc::new(RecordingSink::observing(
            self.subagents.clone(),
            subtask_id.clone(),
            effect_observer,
        ));

        self.execute_scoped_agent(
            subagent,
            &spec,
            &subtask_id,
            &run_cancellation,
            &guard,
            sink,
        )
        .await
    }
    fn fail_setup(guard: &SubagentRunGuard, err: anyhow::Error) -> SubagentRunOutput {
        let detail = format!("error: {err}");
        abort_before_model(guard, SubagentStatus::Failed, Some(detail), err)
    }
    async fn admit_subagent(
        &self,
        spec: &mut SubagentRunSpec,
        cancel: &CancellationToken,
    ) -> Result<(tokio::sync::SemaphorePermit<'_>, SubagentProviderConfig), SubagentStatus> {
        // Detached runs and other callers of this runner can outlive
        // the planner's batch. Reserve the entire pool atomically for a
        // writer so two writers cannot each hold a partial reservation.
        // In a checkout of its own it has nobody to disturb.
        let alone = matches!(self.workplace, Workplace::Checkout { .. });
        let read_only = spec.unresolved_grant.is_none() && registry_is_read_only(&spec.registry);
        let permits = if alone || read_only {
            1
        } else {
            MAX_CONCURRENT_SUBAGENTS as u32
        };
        let permit = self.acquire_run_slot(permits, cancel).await?;
        let config =
            (self.provider_factory)(spec.label.clone(), std::mem::take(&mut spec.model_chain));
        tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(SubagentStatus::Cancelled),
        config=config=>Ok((permit,config)),
        }
    }
    async fn acquire_run_slot(
        &self,
        permits: u32,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, SubagentStatus> {
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SubagentStatus::Cancelled),
            permit = self.semaphore.acquire_many(permits) => permit.map_err(|_| SubagentStatus::Failed)?,
        };
        if cancel.is_cancelled() {
            return Err(SubagentStatus::Cancelled);
        }
        Ok(permit)
    }
    fn scoped_run_tools(&self, registry: &ToolRegistry) -> Result<ScopedRunTools> {
        let run_read_tracker = ReadTracker::new();
        let trust = self.project_info_runtime.workspace_trust();
        // The runtime builds this registry with project skills only for trusted
        // workspaces. Global and built-in skills are available in either case.
        let skills_index = if registry.get("skill").is_some() {
            snapshot(&self.skills).index_section()
        } else {
            String::new()
        };
        let without_skill;
        let granted = if skills_index.is_empty() && registry.get("skill").is_some() {
            // The template keeps the skill tool so reloads take effect on the
            // next run. A run with no advertised skills does not need its schema.
            without_skill = registry.filtered(|name| name != "skill");
            &without_skill
        } else {
            registry
        };

        let (run_registry, project_info_runtime) =
            self.registry_for_run(granted, run_read_tracker.clone())?;
        Ok(ScopedRunTools {
            run_registry,
            run_read_tracker,
            project_info_runtime,
            trust,
            skills_index,
        })
    }
    fn build_scoped_agent(
        &self,
        spec: &mut SubagentRunSpec,
        subtask_id: &str,
        tools: ScopedRunTools,
        run_config: SubagentProviderConfig,
        child_budget: crate::run_budget::ChildBudget,
    ) -> Result<Agent> {
        let ScopedRunTools {
            run_registry,
            run_read_tracker,
            project_info_runtime,
            trust,
            skills_index,
        } = tools;
        let SubagentProviderConfig {
            provider,
            context_budget_tokens,
            prompt_estimator,
            model,
            active_model_identity,
            backup,
        } = run_config;
        // Record which model this run actually used (the override or the base
        // model), so `/subagents` can show when an override took effect.
        self.subagents.set_model(subtask_id, model);
        let max_iterations = spec.limits.max_iterations;
        let builder = Agent::builder(
            provider,
            run_registry.clone(),
            run_registry,
            run_read_tracker,
            self.project_root.clone(),
        )
        .max_iterations(max_iterations)
        .run_budget(crate::run_budget::RunBudget {
            max_turns: Some(max_iterations),
            max_session_billed_tokens: child_budget.billed_tokens,
            max_session_cost_micros: child_budget.cost_micros,
            ..crate::run_budget::RunBudget::default()
        })
        .context_budget_tokens(context_budget_tokens)
        .execution_lane(match spec.lane_kind {
            ExecutionLaneKind::SelfReview => ExecutionLane::self_review(subtask_id.to_owned()),
            _ => ExecutionLane::subagent(subtask_id.to_owned()),
        })
        .project_context_snapshot(crate::context::subagent_project_context_snapshot(
            &self.project_root,
            &project_info_runtime,
            skills_index,
            // Writers work only in a checkout. The session database and
            // its table names are outside their scope.
            if spec.is_batch_writer() {
                crate::context::EnvironmentScope::Project
            } else {
                crate::context::EnvironmentScope::ProjectAndSession
            },
        ))
        .system_prompt_suffix(std::mem::take(&mut spec.instructions))
        .workspace_trust(trust)
        .read_folders(self.read_folders.clone())
        .project_info_runtime(project_info_runtime)
        .tool_origin(match &spec.batch_task {
            Some(task) => format!("task '{task}', subagent {} ({subtask_id})", spec.label),
            None => format!("subagent {} ({subtask_id})", spec.label),
        })
        // A scoped delegation never self-reviews.
        .self_review_mode(SelfReviewMode::Off);
        let builder = match active_model_identity {
            Some(identity) => builder.active_model_identity(identity),
            None => builder,
        };
        let builder = match &self.workplace {
            Workplace::Checkout { config, memory, .. } => {
                let mut builder = builder.config(config.clone());
                if let Some(memory) = memory {
                    builder = builder.memory(memory.clone());
                }
                if let Some(policy) = &self.policy
                    && policy.sandbox.is_active()
                {
                    let hub = crate::lsp::LspHub::for_checkout(
                        self.project_root.clone(),
                        policy.sandbox.clone(),
                    );
                    builder = builder.lsp_hub(Arc::new(hub));
                }
                builder
            }
            Workplace::Project => builder,
        };
        let builder = match self.policy.clone() {
            Some(policy) => builder
                .yolo_mode(policy.yolo_mode)
                .sandbox(policy.sandbox)
                .tool_prompts(policy.interaction),
            None => builder,
        };
        let mut subagent = builder.build()?;
        subagent.set_prompt_estimator(prompt_estimator);
        if let Some(backup) = backup {
            let subagents = self.subagents.clone();
            let observed_subtask_id = subtask_id.to_owned();
            subagent.set_provider_fallback_model_observer(Arc::new(move |model| {
                subagents.set_model(&observed_subtask_id, model.to_string());
            }));
            subagent.set_provider_fallback(*backup);
        }

        Ok(subagent)
    }
    async fn execute_scoped_agent(
        &self,
        mut subagent: Agent,
        spec: &SubagentRunSpec,
        subtask_id: &str,
        run_cancellation: &CancellationToken,
        guard: &SubagentRunGuard,
        sink: SharedSink,
    ) -> SubagentRunOutput {
        // Let a cooperative provider observe cancellation and return any final
        // usage. A stalled provider must still release the agent immediately.
        let (outcome, limit_expired) = tokio::select! {
            biased;
            outcome = Self::run_with_conclusion(&mut subagent, spec, run_cancellation, sink) => outcome,
            _ = run_cancellation.cancelled() => (Ok(Ok(AgentRunResult::Interrupted(String::new()))), false),
        };
        // `run` borrows `&mut subagent`, so once the future resolves (success,
        // error, or timeout-drop) the subagent is readable again — capture its
        // usage here so every branch below can return it.
        let usage = subagent.usage_totals();
        let usage_turns = subagent.usage_turns().to_vec();
        if let Workplace::Checkout { checks, .. } = &self.workplace {
            checks.record(subagent.verification_runs());
        }
        let partial_result = self
            .subagents
            .snapshot(subtask_id)
            .and_then(|snapshot| snapshot.partial_result());

        let settlement = RunSettlement {
            guard,
            subagent: &subagent,
            subtask_id,
            subagents: &self.subagents,
            usage,
            usage_turns: &usage_turns,
        };
        let (result, delegated_read_evidence) = match outcome {
            // A run cancelled via the token returns `Interrupted` with partial
            // output; treat it as cancelled rather than a real conclusion.
            Ok(Ok(_)) if run_cancellation.is_cancelled() => {
                settlement.finish(SubagentStatus::Cancelled, None);
                (
                    Err(anyhow!("'{}' subagent cancelled", spec.label)),
                    Vec::new(),
                )
            }
            Ok(Ok(run_result)) => settlement.settle_result(&spec.label, run_result),
            Ok(Err(err)) => settlement.fail_with_partial(
                SubagentStatus::Failed,
                &format!("{err:#}"),
                partial_result.as_deref(),
            ),
            Err(_) => {
                run_cancellation.cancel();
                let mut timeout_message = format!(
                    "'{}' subagent timed out after {}s",
                    spec.label,
                    if limit_expired {
                        spec.limits.conclude_timeout.as_secs()
                    } else {
                        spec.limits.timeout.as_secs()
                    }
                );
                if subagent.awaiting_worker_checkpoint() {
                    timeout_message.push_str(" while waiting for worker progress to be saved");
                }
                settlement.fail_with_partial(
                    SubagentStatus::TimedOut,
                    &timeout_message,
                    partial_result.as_deref(),
                )
            }
        };
        (result, usage, usage_turns, delegated_read_evidence)
    }
    async fn run_with_conclusion(
        subagent: &mut Agent,
        spec: &SubagentRunSpec,
        run_cancellation: &CancellationToken,
        sink: SharedSink,
    ) -> (
        Result<Result<AgentRunResult>, tokio::time::error::Elapsed>,
        bool,
    ) {
        let timeout = spec.limits.timeout;
        let initial_cancellation = run_cancellation.child_token();
        let mut input = crate::agent::UserInput::from_text(&spec.task);
        if spec.is_batch_writer() {
            input.discovery = crate::tool::discovery::DiscoveryMode::BatchWriter;
        }
        let run = Box::pin(subagent.run_input(input, initial_cancellation.clone(), sink.clone()));
        let mut outcome = tokio::time::timeout(timeout, run).await;
        if outcome.is_err() {
            initial_cancellation.cancel();
            if subagent.awaiting_worker_checkpoint() {
                // A conclusion request would spend more tokens before the
                // parent confirmed the previous response was saved.
                return (outcome, false);
            }
        }
        let limit_expired = match &outcome {
            Err(_) => true,
            Ok(Err(err)) => iteration_limit_expired(err, spec.limits.max_iterations),
            _ => false,
        };
        if limit_expired {
            subagent.restrict_to_conclusion_turn();
            let conclude = subagent.run(
                "Your subagent budget is exhausted. Conclude with your concrete findings now. Tools are disabled; return only the final conclusion.",
                run_cancellation.child_token(),
                sink,
            );
            outcome = tokio::time::timeout(spec.limits.conclude_timeout, Box::pin(conclude)).await;
        }

        (outcome, limit_expired)
    }

    /// Clone a scoped registry for a single nested run, replacing run-local
    /// tools so concurrent scoped agents cannot share mutable safety state.
    pub(super) fn registry_for_run(
        &self,
        registry: &ToolRegistry,
        read_tracker: ReadTracker,
    ) -> Result<(Arc<ToolRegistry>, Arc<ProjectInfoRuntime>)> {
        let runtime = Arc::new(
            self.project_info_runtime
                .fork(self.project_info_runtime.provider_state()),
        );
        let registry = Arc::new(registry.filtered(|_| true)).snapshot_extensions();
        let isolated = (self.registry_factory)(&registry, runtime.clone(), read_tracker)?;
        anyhow::ensure!(
            !registry_is_read_only(&registry) || registry_is_read_only(&isolated),
            "Subagent tools gained effects while preparing a read-only run"
        );
        Ok((isolated, runtime))
    }
}

fn failure_with_partial(error: &str, partial: Option<&str>) -> String {
    match partial {
        Some(partial) => format!("{error}\n\n{partial}"),
        None => error.to_string(),
    }
}

fn iteration_limit_expired(error: &anyhow::Error, max_iterations: usize) -> bool {
    matches!(
        error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>(),
        Some(crate::run_budget::RunBudgetExhaustion::MaxTurns { limit })
            if *limit == max_iterations
    )
}

#[cfg(test)]
fn default_subagent_registry_factory(project_root: PathBuf) -> SubagentToolRegistryFactory {
    Arc::new(move |registry, runtime, _read_tracker| {
        let mut isolated = ToolRegistry::new();
        for name in registry.names() {
            if name == "project_info" {
                isolated.register(Arc::new(crate::tool::ProjectInfoTool::new(
                    project_root.clone(),
                    runtime.clone(),
                )));
                continue;
            }
            let Some(tool) = registry.get(&name) else {
                return Err(anyhow!(
                    "subagent registry entry '{name}' disappeared while preparing a run"
                ));
            };
            isolated.register(tool);
        }
        Ok(Arc::new(isolated))
    })
}
