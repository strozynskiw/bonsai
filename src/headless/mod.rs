use std::io::{self, IsTerminal, Read};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

use crate::agent::Agent;
use crate::model_resolution::{ProviderSelection, ProviderSelectionError};
use crate::output::OutputSink;
use crate::plan::PlanDoc;
use crate::provider::ProviderRegistry;
use crate::recovery::{RecoveryMode, RecoveryWorkspace};
use crate::runtime::run_session::{RunLimits, RunTimeout, RunWatch, TaskConclusion};
use crate::session::SessionStore;
use crate::storage::{RecoveryId, SessionId, SessionStatus, Storage};
use crate::todo::TodoStore;
use crate::tool::ApprovalLevel;

mod admission;
mod command;
mod execution;
mod managed;
mod output_schema;
mod report;
mod review;
mod setup;
mod sink;
use crate::runtime::transcript::TranscriptRecorder;
pub(crate) use managed::{ManagedRunOptions, ReportMode};
pub(crate) use output_schema::OutputSchema;
pub(crate) use review::PullRequestReview;
pub(crate) use sink::HeadlessSink;

const BACKGROUND_TASK_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

impl OutputFormat {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "stream-json" => Some(Self::StreamJson),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptSource {
    Inline(String),
    Stdin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeadlessConfig {
    pub prompt: PromptSource,
    pub output_format: OutputFormat,
    /// `--output-schema`: the JSON Schema the final answer has to match.
    pub output_schema: Option<OutputSchema>,
    pub resume: Option<crate::cli::ResumeTarget>,
    pub autonomy: Option<ApprovalLevel>,
    pub model: Option<String>,
    pub reasoning: Option<crate::provider::ReasoningSelection>,
    pub max_turns: Option<usize>,
    /// Explicitly disable the per-run turn ceiling; other limits still apply.
    pub unlimited_turns: bool,
    /// Disable the per-run wall clock only; session and per-call budgets remain.
    pub unlimited_time: bool,
    /// Optional wall-time ceiling for each provider generation attempt.
    pub max_generation_duration: Option<Duration>,
    /// Optional combined reasoning + assistant output cap per provider attempt.
    pub max_streamed_chars: Option<usize>,
    /// Optional wall-time ceiling for each individual tool execution.
    pub max_tool_duration: Option<Duration>,
    /// `--wait-for-limit`: how long a run may wait for a usage limit to reset.
    pub wait_for_limit: Option<Duration>,
    pub append_system_prompt: Option<String>,
    /// `--add-dir`: folders outside the project the run may read.
    pub add_dirs: Vec<String>,
    /// `--mode`: how much goes out with each request of this run.
    pub work_mode: Option<crate::work_mode::WorkMode>,
    /// `--harness-profile`; overrides `BONSAI_HARNESS_PROFILE` for this run.
    /// `--prompt-budget`: print the static prompt token breakdown and exit
    /// without reading a prompt or calling the model.
    pub prompt_budget: bool,
    pub timeout: Option<Duration>,
    pub isolation: RecoveryMode,
    /// Managed-subagent options (`--report`, `--verify`, `--scope`, …).
    pub managed: ManagedRunOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeadlessRunOutcome {
    exit_code: i32,
    /// `None` for a slash command, which starts no session.
    session_id: Option<SessionId>,
}

impl HeadlessRunOutcome {
    fn from_status(status: HeadlessStatus, session_id: SessionId) -> Self {
        Self {
            exit_code: status.exit_code(),
            session_id: Some(session_id),
        }
    }

    pub(crate) const fn exit_code(self) -> i32 {
        self.exit_code
    }

    const fn with_exit_code(self, exit_code: i32) -> Self {
        Self { exit_code, ..self }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HeadlessStatus {
    Completed,
    Unverified,
    Blocked,
    Failed,
    BudgetExhausted,
    Interrupted,
    Terminated,
    TimedOut,
}

impl HeadlessStatus {
    pub(crate) const fn exit_code(self) -> i32 {
        match self {
            Self::Completed => 0,
            Self::Unverified | Self::Blocked | Self::Failed | Self::BudgetExhausted => 1,
            Self::Interrupted => 130,
            Self::Terminated => 143,
            Self::TimedOut => 124,
        }
    }

    const fn storage_status(self) -> SessionStatus {
        match self {
            Self::Completed => SessionStatus::Completed,
            Self::Unverified => SessionStatus::Unverified,
            Self::Blocked | Self::Failed => SessionStatus::Failed,
            Self::BudgetExhausted | Self::Interrupted | Self::Terminated | Self::TimedOut => {
                SessionStatus::Interrupted
            }
        }
    }

    const fn completion_status(self) -> crate::completion_report::CompletionStatus {
        match self {
            Self::Completed => crate::completion_report::CompletionStatus::Completed,
            Self::Unverified => crate::completion_report::CompletionStatus::Unverified,
            Self::Blocked => crate::completion_report::CompletionStatus::Blocked,
            Self::Failed => crate::completion_report::CompletionStatus::Failed,
            Self::BudgetExhausted => crate::completion_report::CompletionStatus::BudgetExhausted,
            Self::Interrupted | Self::Terminated | Self::TimedOut => {
                crate::completion_report::CompletionStatus::Interrupted
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeadlessEvidenceBaseline {
    verification_runs: usize,
    self_review_runs: usize,
    authorization_decision_id: Option<i64>,
}

impl HeadlessEvidenceBaseline {
    async fn capture(agent: &Agent, storage: &Storage, session_id: SessionId) -> Self {
        let authorization_decision_id =
            match storage.recent_authorization_decisions(session_id, 1).await {
                Ok(records) => Some(records.first().map_or(0, |record| record.id)),
                Err(err) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %format!("{err:#}"),
                        "failed to capture authorization evidence baseline"
                    );
                    None
                }
            };
        Self {
            verification_runs: agent.verification_runs().len(),
            self_review_runs: agent.self_review_runs().len(),
            authorization_decision_id,
        }
    }
}

fn run_local_last<T: Clone>(records: &[T], baseline: usize) -> Option<T> {
    records.get(baseline..)?.last().cloned()
}

fn classify_headless_status(
    run_status: HeadlessStatus,
    evidence: &crate::completion_report::CompletionEvidenceSnapshot,
    verification: Option<&crate::verification::VerificationRunRecord>,
    guard: Option<&crate::agent::CompletionGuardTrace>,
) -> HeadlessStatus {
    match crate::completion_report::classify_completion_status(
        run_status.completion_status(),
        evidence,
        verification,
        guard,
    ) {
        crate::completion_report::CompletionStatus::Blocked => HeadlessStatus::Blocked,
        crate::completion_report::CompletionStatus::Unverified => HeadlessStatus::Unverified,
        crate::completion_report::CompletionStatus::Failed => HeadlessStatus::Failed,
        _ => run_status,
    }
}

/// One-line runtime breakdown for the run's status output.
///
/// Category and policy names come from the same enums the ledger records, so a
/// new category cannot be reported under a stale or invented label.
fn timing_summary(timing: &crate::storage::TaskRunTiming) -> String {
    let mut parts: Vec<String> = timing
        .categories
        .iter()
        .map(|row| {
            format!(
                "{} {} {}ms",
                row.category.label(),
                row.lane.label(),
                row.summed_ms
            )
        })
        .collect();
    if parts.is_empty() {
        parts.push("no intervals recorded".to_string());
    }
    format!(
        "timing ({}): critical path {}ms, active compute {}ms, waiting {}ms | {}",
        timing
            .policy
            .map_or("unrecorded", crate::timing::TimingPolicy::label),
        timing.critical_path_ms,
        timing.active_compute_ms,
        timing.waiting_ms,
        parts.join(", ")
    )
}

fn headless_task_conclusion(
    status: HeadlessStatus,
    budget_exhaustion: Option<crate::run_budget::RunBudgetExhaustion>,
    report: &crate::completion_report::CompletionReport,
    terminal_detail: Option<&str>,
) -> TaskConclusion {
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};
    let report_detail = report.caveats.join(" ");
    let completion_detail = terminal_detail.unwrap_or(&report_detail);

    let (outcome, reason) = match status {
        HeadlessStatus::Completed => (TaskOutcome::Succeeded, None),
        HeadlessStatus::Unverified => (
            TaskOutcome::Blocked,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::VerificationFailure,
                completion_detail,
            )),
        ),
        HeadlessStatus::Blocked => (
            TaskOutcome::Blocked,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::ExecutionFailure,
                completion_detail,
            )),
        ),
        HeadlessStatus::Failed => {
            return TaskConclusion::failed(
                report
                    .verification
                    .as_ref()
                    .map(|verification| verification.status),
                completion_detail,
            );
        }
        HeadlessStatus::BudgetExhausted | HeadlessStatus::TimedOut => (
            TaskOutcome::Blocked,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::BudgetExhausted,
                &budget_exhaustion.map_or_else(
                    || "The headless run timed out.".to_string(),
                    |exhaustion| exhaustion.to_string(),
                ),
            )),
        ),
        HeadlessStatus::Interrupted => (
            TaskOutcome::Cancelled,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::UserCancelled,
                terminal_detail.unwrap_or("The user interrupted the headless task."),
            )),
        ),
        HeadlessStatus::Terminated => (
            TaskOutcome::Failed,
            Some(TaskTerminalReason::new(
                TaskTerminalReasonCode::ProcessInterrupted,
                "The headless process received a termination signal.",
            )),
        ),
    };
    TaskConclusion { outcome, reason }
}

#[derive(Debug, Error)]
pub(crate) enum HeadlessError {
    #[error("{0}")]
    AuthConfig(String),
    #[error(transparent)]
    Runtime(#[from] anyhow::Error),
}

impl HeadlessError {
    pub(crate) const fn exit_code(&self) -> i32 {
        match self {
            Self::AuthConfig(_) => 3,
            Self::Runtime(_) => 1,
        }
    }
}

pub(crate) async fn run(config: HeadlessConfig) -> Result<HeadlessRunOutcome, HeadlessError> {
    if let PromptSource::Inline(input) = &config.prompt
        && input.split_whitespace().next() == Some("/rewind")
    {
        let sink = HeadlessSink::stdio(config.output_format);
        let result = run_rewind(&config, input, &sink).await;
        if let Err(error) = &result {
            sink.error(&error.to_string());
            sink.finish_pending_writes()?;
        }
        return result;
    }
    if let Some(report) = command::answer(&config).await {
        if config.managed.report == ReportMode::Brief {
            print_brief(&managed::BriefReport::from_command(
                &report,
                config.managed.summary_cap(),
            ))?;
        } else {
            HeadlessSink::stdio(config.output_format).finish_command(&report)?;
        }
        return Ok(HeadlessRunOutcome {
            exit_code: report.exit_code,
            session_id: None,
        });
    }
    if config.managed.report == ReportMode::Brief {
        return run_brief(config).await;
    }
    let mut sink = HeadlessSink::stdio(config.output_format);
    if config.output_schema.is_some() {
        sink.hold_answer();
    }
    let sink = Arc::new(sink);
    #[cfg(unix)]
    let _stdout_watch = sink.watch_output_pipe(io::stdout());
    let result = run_with_recovery(config, sink.clone(), None).await;
    match result {
        Ok(outcome) => Ok(outcome),
        Err(err) => {
            sink.error(&err.to_string());
            sink.finish_pending_writes()?;
            Err(err)
        }
    }
}

async fn run_rewind(
    config: &HeadlessConfig,
    input: &str,
    sink: &HeadlessSink,
) -> Result<HeadlessRunOutcome, HeadlessError> {
    use crate::recovery::rewind::{RewindMode, rewind_session};
    let mode = match input
        .split_whitespace()
        .skip(1)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => Some(RewindMode::Both),
        [arg] => RewindMode::parse(arg),
        _ => None,
    }
    .context("Usage: /rewind [code|conversation|both]")?;
    let storage = Storage::open().await?;
    let root = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .context("Failed to resolve the current worktree")?;
    let target = config.resume.unwrap_or(crate::cli::ResumeTarget::Latest);
    let session = resolve_resume_snapshot(&storage, &root, target)
        .await?
        .summary
        .id;
    let _owner = storage
        .try_session_owner(session)?
        .with_context(|| format!("Session #{session} is live in another Bonsai process"))?;
    // A competing resume can claim the session between lookup and locking.
    if storage.is_session_live(session).await? {
        return Err(HeadlessError::Runtime(anyhow::anyhow!(
            "Session #{session} is live in another Bonsai process"
        )));
    }
    let snapshot = storage
        .load_runtime_session_snapshot(session)
        .await?
        .with_context(|| format!("No session #{session}."))?;
    let project = storage.ensure_project(&root).await?;
    let trust = crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project)
        .await?
        .state();
    let entries = storage.list_turn_checkpoints(session).await?;
    let (checkpoint, _) = entries
        .first()
        .context("No turn checkpoints are available in this session")?;
    let rewound = rewind_session(
        &storage,
        session,
        *checkpoint,
        &root,
        &snapshot.transcript,
        trust,
        mode,
    )
    .await?;
    sink.finish_rewind(session, &rewound.message)?;
    Ok(HeadlessRunOutcome::from_status(
        HeadlessStatus::Completed,
        session,
    ))
}

/// `--report brief`: the run streams nowhere, and stdout receives exactly one
/// JSON object. Only a fatal error is also written to stderr.
async fn run_brief(config: HeadlessConfig) -> Result<HeadlessRunOutcome, HeadlessError> {
    let summary_cap = config.managed.summary_cap();
    let sink = Arc::new(HeadlessSink::silent());
    #[cfg(unix)]
    let _stdout_watch = sink.watch_output_pipe(io::stdout());
    let mut workspace = managed::BriefWorkspace::default();
    let result = run_with_recovery(config, sink.clone(), Some(&mut workspace)).await;
    let (report, result) = match (sink.take_managed_capture(), result) {
        (Some(capture), Ok(outcome)) => (
            managed::BriefReport::from_capture(capture, workspace),
            Ok(outcome),
        ),
        (_, Err(error)) => {
            let message = format!("{error:#}");
            eprintln!("bonsai: {message}");
            (
                managed::BriefReport::fatal(&message, error.exit_code(), summary_cap, workspace),
                Err(error),
            )
        }
        (None, Ok(outcome)) => {
            let message = "headless run finished without a final report";
            eprintln!("bonsai: {message}");
            (
                managed::BriefReport::fatal(message, 1, summary_cap, workspace),
                Ok(outcome.with_exit_code(1)),
            )
        }
    };
    print_brief(&report)?;
    result
}

fn print_brief(report: &managed::BriefReport) -> Result<()> {
    use std::io::Write;
    let mut line = serde_json::to_string(report)?;
    line.push('\n');
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(line.as_bytes())
        .and_then(|()| stdout.flush())
        .context("Failed to write brief report")
}

async fn run_with_recovery(
    config: HeadlessConfig,
    sink: Arc<HeadlessSink>,
    brief_workspace: Option<&mut managed::BriefWorkspace>,
) -> Result<HeadlessRunOutcome, HeadlessError> {
    let autonomy = resolve_autonomy(
        config.autonomy,
        std::env::var("BONSAI_AUTONOMY").ok().as_deref(),
    )?;
    let storage = Storage::open().await?;
    // Arm the opt-in lifecycle log: the JSONL layer is already installed by
    // init_headless_tracing; the persisted preference just opens the gate.
    crate::logging::set_support_log_enabled(storage.support_log_enabled().await.unwrap_or(false));
    let source_path = std::env::current_dir().context("Failed to determine current directory")?;
    let mode = config.isolation;
    let mut recovery = match reopen_resumed_recovery(&storage, &source_path, &config).await? {
        Some(workspace) => Some(workspace),
        None => RecoveryWorkspace::prepare(storage.clone(), &source_path, mode, autonomy).await?,
    };
    if let Some(workspace) = recovery.as_ref() {
        sink.status(&format!(
            "Working in a separate copy of the project at {} (bonsai recovery inspect {})",
            workspace.execution_path().display(),
            workspace.id()
        ));
    }
    let project_root = recovery
        .as_ref()
        .map(|workspace| workspace.execution_path().to_path_buf())
        .unwrap_or_else(|| source_path.clone());
    let session_project_root = recovery
        .as_ref()
        .map(|workspace| workspace.source_path().to_path_buf())
        .unwrap_or(source_path);
    let recovery_id = recovery.as_ref().map(|workspace| workspace.id().clone());
    let brief_project_root = project_root.clone();
    let run_result = run_inner(
        config,
        sink.clone(),
        storage,
        autonomy,
        project_root,
        session_project_root,
        recovery_id,
    )
    .await;
    if let Some(workspace) = recovery.as_mut() {
        if let Err(finalize_err) = workspace.finalize().await {
            if run_result.is_ok() {
                return Err(HeadlessError::Runtime(finalize_err));
            }
            tracing::warn!(error = %finalize_err, "failed to finalize recovery point after run failure");
        } else {
            sink.status(&format!(
                "This run worked in a separate copy. Review and apply its changes: bonsai recovery inspect {}",
                workspace.id()
            ));
        }
    }
    if let Some(slot) = brief_workspace {
        *slot = managed::BriefWorkspace::collect(recovery.as_ref(), &brief_project_root).await;
    }
    run_result
}

/// A resumed isolated run continues in the session's own recovery worktree,
/// so `bonsai -c <id> -p "<answer>"` builds on the work it is answering for.
async fn reopen_resumed_recovery(
    storage: &Storage,
    source_path: &std::path::Path,
    config: &HeadlessConfig,
) -> Result<Option<RecoveryWorkspace>, HeadlessError> {
    let Some(target) = config.resume else {
        return Ok(None);
    };
    if config.isolation == crate::recovery::RecoveryMode::Off {
        return Ok(None);
    }
    let session_id = match target {
        crate::cli::ResumeTarget::Session(id) => SessionId::from_raw(id),
        crate::cli::ResumeTarget::Latest => {
            match storage
                .recent_sessions_for_project(source_path, 1)
                .await?
                .into_iter()
                .next()
            {
                Some(summary) => summary.id,
                None => return Ok(None),
            }
        }
    };
    Ok(RecoveryWorkspace::reopen_for_session(storage.clone(), source_path, session_id).await?)
}

async fn run_inner(
    config: HeadlessConfig,
    sink: Arc<HeadlessSink>,
    storage: Storage,
    autonomy: ApprovalLevel,
    project_root: std::path::PathBuf,
    session_project_root: std::path::PathBuf,
    recovery_id: Option<RecoveryId>,
) -> Result<HeadlessRunOutcome, HeadlessError> {
    run_inner_with_provider_runtime(
        config,
        sink,
        HeadlessRunEnvironment {
            storage,
            autonomy,
            project_root,
            session_project_root,
            recovery_id,
            trust: ProjectTrust::Saved,
        },
        None,
    )
    .await
}

struct HeadlessProviderRuntime {
    model_catalog: Arc<crate::model_catalog::ModelCatalog>,
    registry: Arc<ProviderRegistry>,
    session_store: SessionStore,
    retry_backoff: crate::agent::RetryBackoff,
}

#[derive(Debug)]
struct HeadlessRunEnvironment {
    storage: Storage,
    autonomy: ApprovalLevel,
    project_root: std::path::PathBuf,
    session_project_root: std::path::PathBuf,
    recovery_id: Option<RecoveryId>,
    trust: ProjectTrust,
}

/// Which decision about project-owned configuration a run follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectTrust {
    /// What the user saved for the project.
    Saved,
    /// None of it applies, because the files are someone else's.
    Restricted,
}

struct HeadlessRun {
    config: HeadlessConfig,
    sink: Arc<HeadlessSink>,
    prepared: setup::PreparedRun,
}

#[derive(Debug)]
struct RunAdmission {
    task_run_id: crate::storage::TaskRunId,
    verification: Option<crate::verification::VerificationWorkflow>,
    evidence_baseline: HeadlessEvidenceBaseline,
    lease: crate::runtime::run_session::RunLease,
    cancellation: CancellationToken,
    limits: RunLimits,
}

struct ExecutedRun {
    attempts: managed::ManagedAttempts,
    cancel_reason: Option<CancelReason>,
    tail: crate::runtime::run_session::DetachedTail,
}

struct ClassifiedRun {
    status: HeadlessStatus,
    output: String,
    budget_exhaustion: Option<crate::run_budget::RunBudgetExhaustion>,
    completion_failure: Option<crate::agent::CompletionGuardFailure>,
}

struct RunDelivery {
    classified: ClassifiedRun,
    checks: managed::ManagedChecks,
    retries: usize,
    answer: Option<output_schema::CheckedAnswer>,
    tail: crate::runtime::run_session::DetachedTail,
}

async fn run_inner_with_provider_runtime(
    config: HeadlessConfig,
    sink: Arc<HeadlessSink>,
    environment: HeadlessRunEnvironment,
    provider_runtime: Option<HeadlessProviderRuntime>,
) -> Result<HeadlessRunOutcome, HeadlessError> {
    let mut prepared = setup::prepare(&config, environment, provider_runtime).await?;
    let prefix = Arc::clone(&prepared.transcript_prefix);
    let recorder = Arc::clone(&sink);
    prepared
        .runtime
        .agent
        .enable_mutation_checkpoints(move || recorder.checkpoint_transcript(&prefix));
    HeadlessRun {
        config,
        sink,
        prepared,
    }
    .run()
    .await
}

fn spawn_terminal_event_forwarder(
    mut events: tokio::sync::broadcast::Receiver<crate::terminal::TerminalEvent>,
    sink: Arc<HeadlessSink>,
) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let (stop_sender, mut stop_receiver) = oneshot::channel();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Ok(event) => forward_terminal_event(&sink, event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                _ = &mut stop_receiver => {
                    while let Ok(event) = events.try_recv() {
                        forward_terminal_event(&sink, event);
                    }
                    break;
                }
            }
        }
    });
    (stop_sender, task)
}

fn forward_terminal_event(sink: &HeadlessSink, event: crate::terminal::TerminalEvent) {
    match event {
        crate::terminal::TerminalEvent::Output {
            tool_call_id: Some(id),
            output,
            semantic_changed: true,
            ..
        } => sink.tool_output(&id, &output),
        crate::terminal::TerminalEvent::WaitingForInput {
            tool_call_id: Some(id),
            summary,
            ..
        } => sink.tool_output(&id, &summary),
        crate::terminal::TerminalEvent::Finished {
            tool_call_id: Some(id),
            status,
            summary,
            finished_at_ms,
            ..
        } => {
            let status = match status {
                crate::terminal::TerminalStatus::Succeeded => {
                    crate::output::ToolExecutionStatus::Succeeded
                }
                crate::terminal::TerminalStatus::Stopped => {
                    crate::output::ToolExecutionStatus::Interrupted
                }
                crate::terminal::TerminalStatus::Failed
                | crate::terminal::TerminalStatus::TimedOut => {
                    crate::output::ToolExecutionStatus::Failed
                }
                crate::terminal::TerminalStatus::Running => {
                    crate::output::ToolExecutionStatus::Started
                }
            };
            if let Some(finished_at_ms) = finished_at_ms {
                sink.tool_finished_at(&id, &summary, status, finished_at_ms);
            } else {
                sink.tool_finished(&id, &summary, status);
            }
        }
        crate::terminal::TerminalEvent::Started { .. }
        | crate::terminal::TerminalEvent::Output { .. }
        | crate::terminal::TerminalEvent::WaitingForInput { .. }
        | crate::terminal::TerminalEvent::Resized { .. }
        | crate::terminal::TerminalEvent::Finished { .. }
        | crate::terminal::TerminalEvent::Removed { .. } => {}
    }
}

async fn fire_headless_wake_subscriptions(peer_bus: &crate::peer::PeerBus) {
    match peer_bus.fire_own_wake_subscriptions().await {
        Ok(requesters) if !requesters.is_empty() => {
            tracing::debug!(
                count = requesters.len(),
                "fired headless peer wake subscriptions"
            );
        }
        Ok(_) => {}
        Err(err) => {
            tracing::debug!(%err, "headless wake-subscription firing failed");
        }
    }
}

async fn persist_headless_snapshots(
    storage: &Storage,
    session_id: SessionId,
    agent: &Agent,
    sink: &HeadlessSink,
    todo_store: &Arc<Mutex<TodoStore>>,
    plan_store: &Arc<Mutex<PlanDoc>>,
    transcript_prefix: &[crate::protocol::TranscriptItem],
) -> Result<()> {
    let mut transcript = transcript_prefix.to_vec();
    transcript.extend(sink.take_transcript());
    crate::runtime::session::persist(
        storage,
        session_id,
        agent,
        todo_store,
        plan_store,
        &transcript,
    )
    .await
    .context("Failed to persist headless session snapshot")
}

/// SessionEnd, capped independently of any hook's own configured
/// timeout — a one-shot `-p` run must still exit promptly.
async fn fire_session_end_hooks(hooks: &Arc<crate::hooks::HookEngine>, session_id: SessionId) {
    const SESSION_END_HOOK_TIMEOUT: Duration = Duration::from_secs(5);
    match tokio::time::timeout(
        SESSION_END_HOOK_TIMEOUT,
        hooks.fire(
            crate::hooks::HookEvent::SessionEnd,
            crate::hooks::HookContext::default(),
        ),
    )
    .await
    {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                tracing::warn!(session_id = %session_id, %warning, "SessionEnd hook warning");
            }
        }
        Err(_) => {
            tracing::warn!(
                session_id = %session_id,
                "SessionEnd hooks did not finish within the shutdown cap"
            );
        }
    }
}

async fn mark_headless_session_status(
    storage: &Storage,
    session_id: SessionId,
    status: SessionStatus,
    reason: Option<crate::run_budget::RunBudgetExhaustion>,
) {
    if let Err(err) = storage
        .mark_session_termination(session_id, status.clone(), reason)
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            status = status.as_db_str(),
            error = %err,
            "failed to mark headless session status"
        );
    }
}

async fn resolve_prompt(source: &PromptSource) -> Result<String, HeadlessError> {
    match source {
        PromptSource::Inline(prompt) => Ok(prompt.clone()),
        PromptSource::Stdin => tokio::task::spawn_blocking(|| -> Result<String> {
            let mut stdin = io::stdin();
            if stdin.is_terminal() {
                anyhow::bail!(
                    "-p without a prompt reads stdin, but stdin is a terminal. Pass a prompt, pipe input, or use --print=<text> for prompts starting with '-'."
                );
            }
            let mut input = String::new();
            stdin
                .read_to_string(&mut input)
                .context("Failed to read prompt from stdin")?;
            if input.trim().is_empty() {
                anyhow::bail!("stdin prompt is empty; pass a prompt or pipe non-empty input.");
            }
            Ok(input)
        })
        .await
        .context("Failed to read prompt from stdin")?
        .map_err(HeadlessError::Runtime),
    }
}

pub(crate) fn resolve_autonomy(
    flag: Option<ApprovalLevel>,
    env: Option<&str>,
) -> Result<ApprovalLevel, HeadlessError> {
    if let Some(level) = flag {
        return Ok(level);
    }
    let Some(value) = env.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(ApprovalLevel::Ask);
    };
    ApprovalLevel::parse(value).ok_or_else(|| {
        HeadlessError::AuthConfig(format!(
            "Invalid BONSAI_AUTONOMY '{value}'. Expected one of: ask, conservative, balanced, auto-accept, yolo."
        ))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancelReason {
    Interrupted,
    Terminated,
    TimedOut,
    BudgetExhausted(crate::run_budget::RunBudgetExhaustion),
}

impl CancelReason {
    const fn status(self) -> HeadlessStatus {
        match self {
            Self::Interrupted => HeadlessStatus::Interrupted,
            Self::Terminated => HeadlessStatus::Terminated,
            Self::TimedOut => HeadlessStatus::TimedOut,
            Self::BudgetExhausted(_) => HeadlessStatus::BudgetExhausted,
        }
    }
}

fn spawn_cancellation_watchers(
    cancellation_token: CancellationToken,
    timeout: RunTimeout,
) -> (RunWatch, Arc<OnceLock<CancelReason>>) {
    let reason = Arc::new(OnceLock::new());
    let task_reason = reason.clone();
    let handle = tokio::spawn(async move {
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if result.is_ok() {
                    let _ = task_reason.set(CancelReason::Interrupted);
                    cancellation_token.cancel();
                }
            }
            () = wait_for_sigterm() => {
                let _ = task_reason.set(CancelReason::Terminated);
                cancellation_token.cancel();
            }
            () = timeout.wait() => {
                let reason = timeout.exhaustion()
                    .map_or(CancelReason::TimedOut, CancelReason::BudgetExhausted);
                let _ = task_reason.set(reason);
                cancellation_token.cancel();
            }
        }
    });
    (RunWatch::new(handle), reason)
}

#[cfg(unix)]
pub(crate) async fn wait_for_sigterm() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut signal) => {
            let _ = signal.recv().await;
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to install SIGTERM handler");
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(windows)]
pub(crate) async fn wait_for_sigterm() {
    match crate::util::windows_stop::StopRequests::listen() {
        Ok(mut requests) => requests.recv().await,
        Err(err) => {
            tracing::warn!(error = %err, "failed to listen for a closed console");
            std::future::pending::<()>().await;
        }
    }
}

async fn resolve_resume_snapshot(
    storage: &Storage,
    project_root: &std::path::Path,
    target: crate::cli::ResumeTarget,
) -> Result<crate::storage::SessionSnapshot, HeadlessError> {
    let session_id = match target {
        crate::cli::ResumeTarget::Latest => storage
            .recent_sessions_for_project(project_root, 1)
            .await?
            .into_iter()
            .next()
            .map(|summary| summary.id)
            .ok_or_else(|| {
                HeadlessError::Runtime(anyhow::anyhow!(
                    "No prior session for this project; use -p without -c to start one."
                ))
            })?,
        crate::cli::ResumeTarget::Session(id) => SessionId::from_raw(id),
    };
    if storage.is_session_live(session_id).await? {
        return Err(HeadlessError::Runtime(anyhow::anyhow!(
            "Session #{session_id} is live in another bonsai process."
        )));
    }
    let snapshot = storage
        .load_runtime_session_snapshot(session_id)
        .await?
        .ok_or_else(|| HeadlessError::Runtime(anyhow::anyhow!("No session #{session_id}.")))?;
    let current_project = crate::storage::canonical_project_path(project_root);
    if snapshot.summary.project_path != current_project {
        return Err(HeadlessError::Runtime(anyhow::anyhow!(
            "Session #{} belongs to a different project ({}); resume it from there.",
            session_id,
            snapshot.summary.project_path
        )));
    }
    Ok(snapshot)
}

fn select_resumed_provider(
    registry: &ProviderRegistry,
    session_store: &mut SessionStore,
    catalog: &crate::model_catalog::ModelCatalog,
    snapshot: &crate::storage::SessionSnapshot,
) -> Result<ProviderSelection, HeadlessError> {
    let summary = &snapshot.summary;
    let factory = registry.get(&summary.provider_id).ok_or_else(|| {
        HeadlessError::AuthConfig(format!(
            "Provider '{}' saved in session #{} is no longer available. Restore its provider configuration, or start a new session and choose an available provider with /provider.",
            summary.provider_id, summary.id
        ))
    })?;
    let metadata = factory.metadata();
    session_store.ensure_provider(&summary.provider_id);
    if !factory.is_authorized(session_store.session(&summary.provider_id)) {
        return Err(HeadlessError::AuthConfig(format!(
            "Provider '{}' is not authorized; {}",
            summary.provider_id,
            authorization_hint(metadata, session_store.session(&summary.provider_id))
        )));
    }
    Ok(crate::model_resolution::restore_model(
        session_store,
        catalog,
        metadata,
        &summary.model,
        summary.reasoning,
    ))
}

pub(crate) fn select_provider(
    registry: &ProviderRegistry,
    session_store: &mut SessionStore,
    provider_override: Option<&str>,
) -> Result<ProviderSelection, HeadlessError> {
    let (selection, factory) =
        ProviderSelection::select(registry, session_store, provider_override).map_err(|error| {
            HeadlessError::AuthConfig(match error {
                ProviderSelectionError::Unknown(_) => format!("{error} from BONSAI_PROVIDER"),
                ProviderSelectionError::NoDefault(_) => error.to_string(),
            })
        })?;
    let session = session_store.current_session();
    if !factory.is_authorized(session) {
        return Err(HeadlessError::AuthConfig(format!(
            "Provider '{}' is not authorized; {}",
            selection.provider,
            authorization_hint(factory.metadata(), session)
        )));
    }
    Ok(selection)
}

fn apply_reasoning_override(
    registry: &ProviderRegistry,
    session_store: &mut SessionStore,
    catalog: &crate::model_catalog::ModelCatalog,
    selection: &ProviderSelection,
    reasoning: crate::provider::ReasoningSelection,
) -> Result<(), HeadlessError> {
    let factory = registry.get(&selection.provider).ok_or_else(|| {
        HeadlessError::AuthConfig(format!("Unknown provider '{}'.", selection.provider))
    })?;
    // Catalog-aware validation: a catalog-defined provider (DeepSeek, GLM, Kimi,
    // …) declares its reasoning options per model in the catalog, but the flat
    // provider metadata reports NO_REASONING (capabilities_for_model is
    // model-agnostic). The metadata-only path would wrongly reject a valid
    // effort like DeepSeek's `high`, so resolve support through the catalog and
    // fall back to metadata only when the catalog has nothing.
    let applied = crate::model_resolution::normalize_reasoning_for_provider_model(
        Some(catalog),
        &selection.provider,
        &selection.model,
        factory.metadata(),
        reasoning,
    );
    if applied != reasoning {
        return Err(HeadlessError::AuthConfig(format!(
            "Model '{}' on provider '{}' does not support reasoning effort '{}'.",
            selection.model, selection.provider, reasoning
        )));
    }
    session_store
        .session_mut(&selection.provider)
        .store_model_reasoning(&selection.model, applied);
    Ok(())
}

fn authorization_hint(
    metadata: &crate::provider::ProviderMetadata,
    session: &crate::session::ProviderSession,
) -> String {
    if session.unavailable_keyring_credential() {
        return "the OS credential store could not be read; unlock it or restore access, then restart Bonsai (the saved credential reference was retained)".to_string();
    }
    if let Some(var) = metadata.env_var_api_key.as_deref() {
        return format!("set {var} or run /authorize {}", metadata.id);
    }
    format!("run /authorize {} in the TUI", metadata.id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HeadlessFinalOutput {
    pub status: HeadlessStatus,
    /// Intended durable session/process lifecycle for this invocation.
    pub session_lifecycle: String,
    /// Durable result of the user task; never inferred from session lifecycle.
    pub task_outcome: crate::storage::TaskOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_terminal_reason: Option<crate::storage::TaskTerminalReason>,
    pub output: String,
    /// The checked answer of a run with `--output-schema`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<output_schema::Answer>,
    pub provider: String,
    pub model: String,
    pub session_id: i64,
    pub usage: HeadlessUsage,
    /// Wall-clock time spent durably writing the final shared session snapshot.
    pub persistence_duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_exhaustion: Option<crate::run_budget::RunBudgetExhaustion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<crate::verification::VerificationRunRecord>,
    pub completion_report: crate::completion_report::CompletionReport,
    /// Typed runtime breakdown of the finished task run (issue #146): what the
    /// run spent its time on, and what it spent it waiting for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<HeadlessTiming>,
    /// Managed-subagent verdict, present when any managed option was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed: Option<managed::ManagedOutcome>,
}

/// The persisted runtime breakdown of one task run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HeadlessTiming {
    /// Clock the run's budgets consumed: `active_compute` or `wall_clock`.
    /// `unrecorded` when the run never reached a timing checkpoint.
    pub policy: String,
    /// Run clock elapsed across every recorded segment.
    pub wall_ms: i64,
    /// Union of every interval: what the run actually took, without double
    /// counting concurrent work.
    pub critical_path_ms: i64,
    pub active_compute_ms: i64,
    pub waiting_ms: i64,
    /// Per-category resource time. Concurrent work appears in full in each
    /// category, so these can sum to more than the critical path.
    pub categories: Vec<HeadlessTimingCategory>,
    /// Intervals restart reconciliation had to abandon. Their duration is
    /// unknown, so it is left out of the totals instead of invented.
    pub recovered_intervals: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HeadlessTimingCategory {
    pub category: String,
    pub lane: String,
    pub summed_ms: i64,
    pub interval_count: u32,
    /// Intervals still open at the last checkpoint.
    pub open_count: u32,
}

impl From<&crate::storage::TaskRunTiming> for HeadlessTiming {
    fn from(timing: &crate::storage::TaskRunTiming) -> Self {
        Self {
            policy: timing.policy.map_or_else(
                || "unrecorded".to_string(),
                |policy| policy.as_db_str().to_string(),
            ),
            wall_ms: timing.wall_ms,
            critical_path_ms: timing.critical_path_ms,
            active_compute_ms: timing.active_compute_ms,
            waiting_ms: timing.waiting_ms,
            categories: timing
                .categories
                .iter()
                .map(|row| HeadlessTimingCategory {
                    category: row.category.as_db_str().to_string(),
                    lane: row.lane.as_db_str().to_string(),
                    summed_ms: row.summed_ms,
                    interval_count: row.interval_count,
                    open_count: row.open_count,
                })
                .collect(),
            recovered_intervals: timing.recovered_interval_count,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct HeadlessUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_micros: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_cache: Option<HeadlessInputCacheUsage>,
}

impl HeadlessUsage {
    fn from_totals(totals: crate::agent::UsageTotals) -> Self {
        let prompt_tokens = totals.prompt_tokens;
        let completion_tokens = totals.completion_tokens;
        let total_tokens = prompt_tokens.saturating_add(completion_tokens);
        Self {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cost_micros: if total_tokens == 0 {
                None
            } else {
                totals.cost_micros
            },
            input_cache: totals.input_cache.map(HeadlessInputCacheUsage::from),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct HeadlessInputCacheUsage {
    pub read_tokens: u64,
    pub creation_tokens: u64,
    pub total_input_tokens: u64,
    pub hit_rate_percent: Option<u64>,
}

impl From<crate::provider::InputCacheUsage> for HeadlessInputCacheUsage {
    fn from(value: crate::provider::InputCacheUsage) -> Self {
        Self {
            read_tokens: value.read_tokens,
            creation_tokens: value.creation_tokens,
            total_input_tokens: value.total_input_tokens,
            hit_rate_percent: value.hit_rate_percent(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex as StdMutex};

    use async_trait::async_trait;

    use super::*;
    use crate::output::SharedSink;
    use crate::provider::{
        AuthInput, AuthorizeOutcome, NO_PARAMETERS, NO_REASONING, Protocol, Provider,
        ProviderCapabilities, ProviderFactory, ProviderFailure, ProviderMetadata, StreamedResponse,
    };
    use crate::runtime::run_session::RunSession;
    use crate::session::{ProviderSession, SessionStore};
    use crate::storage::{PeerMessageKind, test_utils::TestStorage};
    use crate::tool::SharedActiveSessionId;

    static TEST_A_METADATA: LazyLock<ProviderMetadata> = LazyLock::new(|| {
        ProviderMetadata::new(
            "provider-a",
            "Provider A",
            "model-a",
            "https://a.example/v1",
            Protocol::OpenAiChat,
            ProviderCapabilities::new(NO_REASONING, NO_PARAMETERS),
        )
        .with_env_vars(
            Some("PROVIDER_A_API_KEY"),
            Some("PROVIDER_A_MODEL"),
            Some("PROVIDER_A_BASE_URL"),
        )
        .with_seed_models(&["model-a"])
        .with_endpoint_path("chat/completions")
    });

    static TEST_B_METADATA: LazyLock<ProviderMetadata> = LazyLock::new(|| {
        ProviderMetadata::new(
            "provider-b",
            "Provider B",
            "model-b",
            "https://b.example/v1",
            Protocol::OpenAiChat,
            ProviderCapabilities::new(NO_REASONING, NO_PARAMETERS),
        )
        .with_env_vars(
            Some("PROVIDER_B_API_KEY"),
            Some("PROVIDER_B_MODEL"),
            Some("PROVIDER_B_BASE_URL"),
        )
        .with_seed_models(&["model-b"])
        .with_endpoint_path("chat/completions")
    });

    struct TestFactory {
        metadata: &'static ProviderMetadata,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum ProviderScenario {
        ExpiredAuthorization,
        Offline,
        DisconnectAfterOutput,
        RemovedTarget,
        Success,
        DelayedSuccess,
        Blocker,
        UnsupportedTestPass,
        RepeatRefusal {
            tool: &'static str,
            args: &'static str,
        },
        /// Gives these final messages, one per attempt.
        Answers(&'static [&'static str]),
        /// Reviews a pull request: finds what a line with `BUG` marks.
        PullRequestReviewer,
        /// Finds the same, but gives no verdicts.
        UndecidedChecker,
    }

    pub(super) struct ScenarioFactory {
        scenario: Arc<StdMutex<ProviderScenario>>,
        attempts: Arc<AtomicUsize>,
    }

    struct ScenarioProvider {
        scenario: Arc<StdMutex<ProviderScenario>>,
        attempts: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for ScenarioProvider {
        async fn stream(
            &self,
            messages: &[async_openai::types::chat::ChatCompletionRequestMessage],
            tools: &[async_openai::types::chat::ChatCompletionTool],
            cancellation_token: CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            let scenario = *self
                .scenario
                .lock()
                .expect("provider scenario lock should remain available");
            match scenario {
                ProviderScenario::RepeatRefusal { tool, args } => {
                    let attempt = self.attempts.load(Ordering::SeqCst);
                    if attempt > 2 {
                        return Ok(StreamedResponse {
                            content: "I could not complete the task.".into(),
                            terminal: crate::provider::StreamTerminal::Completed(
                                crate::provider::FinishReason::Stop,
                            ),
                            ..StreamedResponse::default()
                        });
                    }
                    Ok(StreamedResponse {
                        tool_calls: vec![crate::provider::ToolCall {
                            id: format!("attempt-{attempt}"),
                            name: tool.into(),
                            arguments: args.into(),
                        }],
                        terminal: crate::provider::StreamTerminal::Completed(
                            crate::provider::FinishReason::ToolCalls,
                        ),
                        ..StreamedResponse::default()
                    })
                }
                ProviderScenario::ExpiredAuthorization => {
                    Err(ProviderFailure::http(401, "credential expired", None))
                }
                ProviderScenario::Offline => Err(ProviderFailure::transport("offline")),
                ProviderScenario::DisconnectAfterOutput => {
                    sink.assistant_delta("discarded partial response");
                    Err(ProviderFailure::transport("connection lost mid-stream"))
                }
                ProviderScenario::RemovedTarget => {
                    Err(ProviderFailure::http(404, "selected model not found", None))
                }
                ProviderScenario::Blocker
                | ProviderScenario::UnsupportedTestPass
                | ProviderScenario::Answers(_) => {
                    let content = match scenario {
                        ProviderScenario::UnsupportedTestPass => "Wszystkie testy przeszły.",
                        ProviderScenario::Answers(answers) => {
                            answers[self.attempts.load(Ordering::SeqCst) - 1]
                        }
                        _ => "Done: none\nOpen questions: API\nBLOCKER: Keep the v1 API?",
                    };
                    sink.assistant_delta(content);
                    sink.assistant_done();
                    Ok(StreamedResponse {
                        content: content.to_string(),
                        terminal: crate::provider::StreamTerminal::Completed(
                            crate::provider::FinishReason::Stop,
                        ),
                        ..StreamedResponse::default()
                    })
                }
                ProviderScenario::PullRequestReviewer | ProviderScenario::UndecidedChecker => {
                    let request = serde_json::to_string(messages).unwrap();
                    let content = super::review::test_utils::answer(
                        &request,
                        tools,
                        scenario == ProviderScenario::PullRequestReviewer,
                    );
                    sink.assistant_delta(&content);
                    sink.assistant_done();
                    Ok(StreamedResponse {
                        content,
                        usage: Some(crate::provider::TokenUsage {
                            prompt_tokens: 100,
                            completion_tokens: 10,
                            input_cache: None,
                        }),
                        terminal: crate::provider::StreamTerminal::Completed(
                            crate::provider::FinishReason::Stop,
                        ),
                        ..StreamedResponse::default()
                    })
                }
                ProviderScenario::Success | ProviderScenario::DelayedSuccess => {
                    if scenario == ProviderScenario::DelayedSuccess {
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_secs(2)) => {}
                            () = cancellation_token.cancelled() => {
                                return Ok(StreamedResponse::interrupted());
                            }
                        }
                    }
                    sink.assistant_delta("recovered response");
                    sink.assistant_done();
                    Ok(StreamedResponse {
                        content: "recovered response".to_string(),
                        terminal: crate::provider::StreamTerminal::Completed(
                            crate::provider::FinishReason::Stop,
                        ),
                        ..StreamedResponse::default()
                    })
                }
            }
        }
    }

    #[async_trait]
    impl ProviderFactory for ScenarioFactory {
        fn metadata(&self) -> &ProviderMetadata {
            crate::provider::metadata_for("opencode")
                .expect("built-in OpenCode metadata should exist")
        }

        fn build_target(
            &self,
            _session: &ProviderSession,
            _target: &crate::model_catalog::RunTarget,
        ) -> Box<dyn Provider> {
            Box::new(ScenarioProvider {
                scenario: self.scenario.clone(),
                attempts: self.attempts.clone(),
            })
        }

        async fn authorize(&self, _input: AuthInput) -> anyhow::Result<AuthorizeOutcome> {
            Ok(AuthorizeOutcome::new("token"))
        }

        fn is_authorized(&self, _session: &ProviderSession) -> bool {
            true
        }

        fn clear_authorization(&self, session: &mut ProviderSession) {
            session.api_key.clear();
        }
        async fn list_available_models(
            &self,
            _session: &ProviderSession,
        ) -> anyhow::Result<crate::model_catalog::LiveModelAvailability> {
            Ok(crate::model_catalog::LiveModelAvailability::from_remote_ids(Vec::new()))
        }
    }

    #[async_trait]
    impl ProviderFactory for TestFactory {
        fn metadata(&self) -> &ProviderMetadata {
            self.metadata
        }

        async fn authorize(&self, _input: AuthInput) -> anyhow::Result<AuthorizeOutcome> {
            Ok(AuthorizeOutcome::new("token"))
        }

        fn is_authorized(&self, session: &ProviderSession) -> bool {
            !session.api_key.trim().is_empty()
        }

        fn clear_authorization(&self, session: &mut ProviderSession) {
            session.api_key.clear();
        }

        async fn list_available_models(
            &self,
            _session: &ProviderSession,
        ) -> anyhow::Result<crate::model_catalog::LiveModelAvailability> {
            Ok(crate::model_catalog::LiveModelAvailability::default())
        }
    }

    fn test_registry() -> ProviderRegistry {
        ProviderRegistry::new(vec![
            Arc::new(TestFactory {
                metadata: &TEST_A_METADATA,
            }),
            Arc::new(TestFactory {
                metadata: &TEST_B_METADATA,
            }),
        ])
    }

    fn test_store() -> SessionStore {
        let mut providers = HashMap::new();
        providers.insert(
            "provider-a".parse().unwrap(),
            ProviderSession::new(
                "sk-a".to_string(),
                TEST_A_METADATA.default_base_url.to_string(),
                TEST_A_METADATA.default_model.to_string(),
            ),
        );
        providers.insert(
            "provider-b".parse().unwrap(),
            ProviderSession::new(
                "sk-b".to_string(),
                TEST_B_METADATA.default_base_url.to_string(),
                TEST_B_METADATA.default_model.to_string(),
            ),
        );
        SessionStore::from_persistent_parts(crate::session::PersistedSession {
            current_provider: "provider-a".to_string(),
            active_connection_id: None,
            active_model_id: None,
            providers,
            model_roles: Default::default(),
            model_shortcuts: Default::default(),
            theme: String::new(),
            mode_models: Default::default(),
        })
    }

    pub(super) fn scenario_factory(
        scenario: ProviderScenario,
    ) -> (
        Arc<ScenarioFactory>,
        Arc<StdMutex<ProviderScenario>>,
        Arc<AtomicUsize>,
    ) {
        let scenario = Arc::new(StdMutex::new(scenario));
        let attempts = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(ScenarioFactory {
                scenario: scenario.clone(),
                attempts: attempts.clone(),
            }),
            scenario,
            attempts,
        )
    }

    pub(super) fn scenario_runtime(factory: Arc<ScenarioFactory>) -> HeadlessProviderRuntime {
        let model_catalog = Arc::new(
            crate::model_catalog::ModelCatalog::load_builtin()
                .expect("built-in model catalog should load"),
        );
        let registry = Arc::new(ProviderRegistry::new(vec![factory]));
        let mut session_store = SessionStore::default();
        session_store.ensure_provider("opencode");
        session_store.session_mut("opencode").api_key = "test-key".to_string();
        session_store.set_current_kind_id("opencode");
        HeadlessProviderRuntime {
            model_catalog,
            registry,
            session_store,
            retry_backoff: crate::agent::RetryBackoff::Immediate,
        }
    }

    pub(super) fn headless_test_config(
        prompt: &str,
        resume: Option<crate::cli::ResumeTarget>,
    ) -> HeadlessConfig {
        HeadlessConfig {
            prompt: PromptSource::Inline(prompt.to_string()),
            output_format: OutputFormat::Json,
            output_schema: None,
            resume,
            autonomy: None,
            model: None,
            reasoning: None,
            max_turns: None,
            unlimited_turns: false,
            unlimited_time: false,
            max_generation_duration: None,
            max_streamed_chars: None,
            max_tool_duration: None,
            wait_for_limit: None,
            append_system_prompt: None,
            add_dirs: Vec::new(),
            work_mode: None,
            prompt_budget: false,
            timeout: None,
            isolation: RecoveryMode::Off,
            managed: ManagedRunOptions::default(),
        }
    }

    pub(super) async fn run_headless_scenario(
        fixture: &TestStorage,
        config: HeadlessConfig,
        runtime: HeadlessProviderRuntime,
    ) -> Result<HeadlessRunOutcome, HeadlessError> {
        let sink = Arc::new(HeadlessSink::new(
            OutputFormat::Json,
            Box::new(std::io::sink()),
            Box::new(std::io::sink()),
        ));
        let project_root = fixture.project_path().to_path_buf();
        run_inner_with_provider_runtime(
            config,
            sink,
            HeadlessRunEnvironment {
                storage: fixture.storage.clone(),
                autonomy: ApprovalLevel::Ask,
                project_root: project_root.clone(),
                session_project_root: project_root,
                recovery_id: None,
                trust: ProjectTrust::Saved,
            },
            Some(runtime),
        )
        .await
    }

    async fn run_managed_scenario(
        fixture: &TestStorage,
        config: HeadlessConfig,
        runtime: HeadlessProviderRuntime,
    ) -> (HeadlessRunOutcome, managed::ManagedCapture) {
        let sink = Arc::new(HeadlessSink::silent());
        let project_root = fixture.project_path().to_path_buf();
        let outcome = run_inner_with_provider_runtime(
            config,
            sink.clone(),
            HeadlessRunEnvironment {
                storage: fixture.storage.clone(),
                autonomy: ApprovalLevel::Ask,
                project_root: project_root.clone(),
                session_project_root: project_root,
                recovery_id: None,
                trust: ProjectTrust::Saved,
            },
            Some(runtime),
        )
        .await
        .expect("managed run should finish");
        let capture = sink
            .take_managed_capture()
            .expect("managed run records its verdict");
        (outcome, capture)
    }

    #[tokio::test]
    async fn unsupported_test_claim_cannot_return_a_successful_exit_code() {
        let fixture = TestStorage::new().await;
        let (factory, _, attempts) = scenario_factory(ProviderScenario::UnsupportedTestPass);
        let outcome = run_headless_scenario(
            &fixture,
            headless_test_config("Odpal testy", None),
            scenario_runtime(factory),
        )
        .await
        .unwrap();
        assert_eq!(outcome.exit_code(), 1);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        let snapshot = fixture
            .storage
            .load_session_snapshot(outcome.session_id.unwrap())
            .await
            .unwrap()
            .expect("saved session");
        assert_eq!(snapshot.summary.status, SessionStatus::Unverified);
    }

    #[tokio::test]
    async fn managed_verify_failure_sends_the_agent_back_until_checks_pass() {
        let fixture = TestStorage::new().await;
        let (factory, _scenario, attempts) = scenario_factory(ProviderScenario::Success);
        let mut config = headless_test_config("do the task", None);
        config.managed.report = ReportMode::Brief;
        config.managed.verify =
            vec!["test -f .verified || { touch .verified; echo not yet; exit 7; }".to_string()];
        config.managed.verify_retries = 2;

        let (outcome, capture) =
            run_managed_scenario(&fixture, config, scenario_runtime(factory)).await;

        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "one retry turn");
        assert_eq!(capture.outcome.status, managed::BriefStatus::Succeeded);
        assert_eq!(capture.outcome.verify_retries_used, 1);
        assert_eq!(capture.outcome.verification[0].exit, Some(0));
        assert_eq!(capture.outcome.verification[0].tail, None);
    }

    #[tokio::test]
    async fn managed_verify_failure_after_retries_fails_with_the_tail() {
        let fixture = TestStorage::new().await;
        let (factory, _scenario, attempts) = scenario_factory(ProviderScenario::Success);
        let mut config = headless_test_config("do the task", None);
        config.managed.verify = vec!["echo broken build; exit 2".to_string()];
        config.managed.verify_retries = 1;

        let (outcome, capture) =
            run_managed_scenario(&fixture, config, scenario_runtime(factory)).await;

        assert_eq!(outcome.exit_code(), 1);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(capture.outcome.status, managed::BriefStatus::Failed);
        assert_eq!(capture.outcome.verification[0].exit, Some(2));
        assert_eq!(
            capture.outcome.verification[0].tail.as_deref(),
            Some("broken build")
        );
    }

    #[tokio::test]
    async fn managed_blocker_exits_four_without_running_checks() {
        let fixture = TestStorage::new().await;
        let (factory, _scenario, attempts) = scenario_factory(ProviderScenario::Blocker);
        let mut config = headless_test_config("do the task", None);
        config.managed.blocker_exit = true;
        config.managed.verify = vec!["exit 1".to_string()];
        config.managed.verify_retries = 3;

        let (outcome, capture) =
            run_managed_scenario(&fixture, config, scenario_runtime(factory)).await;

        assert_eq!(outcome.exit_code(), managed::BLOCKER_EXIT_CODE);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(capture.outcome.status, managed::BriefStatus::Blocked);
        assert_eq!(capture.outcome.blocker.as_deref(), Some("Keep the v1 API?"));
        assert!(capture.outcome.verification.is_empty());
        assert_eq!(capture.outcome.summary, "Done: none\nOpen questions: API");
    }

    #[test]
    fn select_provider_uses_bonsai_provider_override() {
        let registry = test_registry();
        let mut store = test_store();

        let selected = select_provider(&registry, &mut store, Some("provider-b")).unwrap();

        assert_eq!(selected.provider, "provider-b");
        assert_eq!(selected.model, "model-b");
        assert_eq!(store.current_kind_id(), "provider-b");
    }

    #[test]
    fn select_provider_falls_back_to_persisted_current_provider() {
        let registry = test_registry();
        let mut store = test_store();

        let selected = select_provider(&registry, &mut store, None).unwrap();

        assert_eq!(selected.provider, "provider-a");
        assert_eq!(selected.model, "model-a");
    }

    #[test]
    fn select_provider_rejects_unauthorized_provider() {
        let registry = test_registry();
        let mut store = test_store();
        store.session_mut("provider-b").api_key.clear();

        let err = select_provider(&registry, &mut store, Some("provider-b")).unwrap_err();

        assert_eq!(err.exit_code(), 3);
        assert!(err.to_string().contains("not authorized"));
    }

    #[test]
    fn unavailable_keyring_credential_has_actionable_headless_error() {
        let registry = test_registry();
        let mut store = test_store();
        let session = store.session_mut("provider-b");
        session.api_key.clear();
        session.credential_source = crate::session::CredentialSource::Keyring;

        let error = select_provider(&registry, &mut store, Some("provider-b")).unwrap_err();
        assert_eq!(error.exit_code(), 3);
        assert!(error.to_string().contains("unlock"));
        assert!(error.to_string().contains("reference was retained"));
    }

    #[tokio::test]
    async fn resumed_session_with_removed_provider_has_actionable_recovery_guidance() {
        let fixture = TestStorage::new().await;
        let session_id = fixture
            .start_session_with("removed-provider", "removed-model")
            .await;
        let snapshot = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .expect("persisted session should load");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let mut store = test_store();

        let error =
            select_resumed_provider(&test_registry(), &mut store, &catalog, &snapshot).unwrap_err();
        let message = error.to_string();

        assert_eq!(error.exit_code(), 3);
        assert!(message.contains("removed-provider"));
        assert!(message.contains("no longer available"));
        assert!(message.contains("/provider"));
    }

    #[tokio::test]
    async fn resumed_session_preserves_unlisted_model_for_provider_resolution() {
        let fixture = TestStorage::new().await;
        let session_id = fixture
            .start_session_with("provider-a", "retired-model")
            .await;
        let snapshot = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .expect("persisted session should load");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let mut store = test_store();

        let selection =
            select_resumed_provider(&test_registry(), &mut store, &catalog, &snapshot).unwrap();

        assert_eq!(selection.provider, "provider-a");
        assert_eq!(selection.model, "retired-model");
    }

    #[tokio::test]
    async fn resumed_session_replaces_global_provider_and_persona_defaults() {
        let fixture = TestStorage::new().await;
        let session_id = fixture.start_session_with("provider-b", "model-b").await;
        let snapshot = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .expect("persisted session should load");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let mut store = test_store();
        store
            .mode_models
            .insert("coding".to_string(), "provider-a:model-a".to_string());

        let selection =
            select_resumed_provider(&test_registry(), &mut store, &catalog, &snapshot).unwrap();

        assert_eq!(selection.provider, "provider-b");
        assert_eq!(selection.model, "model-b");
        assert_eq!(store.current_kind_id(), "provider-b");
        assert!(store.mode_model("coding").is_none());
    }

    #[tokio::test]
    async fn removed_provider_and_model_fail_without_mutating_committed_selection() {
        let removed_provider_fixture = TestStorage::new().await;
        let removed_provider_session = removed_provider_fixture
            .start_session_with("removed-provider", "removed-model")
            .await;
        removed_provider_fixture
            .storage
            .mark_session_termination(removed_provider_session, SessionStatus::Completed, None)
            .await
            .unwrap();
        let (factory, _scenario, attempts) = scenario_factory(ProviderScenario::Success);

        let provider_error = run_headless_scenario(
            &removed_provider_fixture,
            headless_test_config(
                "resume removed provider",
                Some(crate::cli::ResumeTarget::Session(
                    removed_provider_session.as_i64(),
                )),
            ),
            scenario_runtime(factory),
        )
        .await
        .unwrap_err();

        assert_eq!(provider_error.exit_code(), 3);
        assert!(provider_error.to_string().contains("no longer available"));
        assert!(provider_error.to_string().contains("/provider"));
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        let provider_snapshot = removed_provider_fixture
            .storage
            .load_session_snapshot(removed_provider_session)
            .await
            .unwrap()
            .expect("original session should remain committed");
        assert_eq!(provider_snapshot.summary.status, SessionStatus::Completed);
        assert_eq!(provider_snapshot.summary.provider_id, "removed-provider");
        assert_eq!(provider_snapshot.summary.model, "removed-model");

        let removed_model_fixture = TestStorage::new().await;
        let (factory, scenario, attempts) = scenario_factory(ProviderScenario::RemovedTarget);
        let mut config = headless_test_config("use removed model", None);
        config.model = Some("retired-model".to_string());

        let model_error = run_headless_scenario(
            &removed_model_fixture,
            config,
            scenario_runtime(factory.clone()),
        )
        .await
        .unwrap_err();

        assert_eq!(model_error.exit_code(), 1);
        assert!(model_error.to_string().contains("selected model not found"));
        assert!(model_error.to_string().contains("/model"));
        assert!(model_error.to_string().contains("/provider"));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        let summaries = removed_model_fixture
            .storage
            .recent_sessions_for_project(removed_model_fixture.project_path(), 10)
            .await
            .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].status, SessionStatus::Failed);
        assert_eq!(summaries[0].model, "retired-model");

        *scenario
            .lock()
            .expect("provider scenario lock should remain available") = ProviderScenario::Success;
        let mut recovery_config = headless_test_config(
            "retry with replacement model",
            Some(crate::cli::ResumeTarget::Session(summaries[0].id.as_i64())),
        );
        recovery_config.model = Some(
            crate::provider::metadata_for("opencode")
                .expect("built-in OpenCode metadata should exist")
                .default_model
                .to_string(),
        );
        let outcome = run_headless_scenario(
            &removed_model_fixture,
            recovery_config,
            scenario_runtime(factory),
        )
        .await
        .unwrap();

        assert_eq!(outcome.session_id, Some(summaries[0].id));
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn expired_authorization_failure_persists_and_resumes_successfully() {
        let fixture = TestStorage::new().await;
        let (factory, scenario, attempts) =
            scenario_factory(ProviderScenario::ExpiredAuthorization);

        let error = run_headless_scenario(
            &fixture,
            headless_test_config("first prompt", None),
            scenario_runtime(factory.clone()),
        )
        .await
        .unwrap_err();

        assert_eq!(error.exit_code(), 1);
        assert!(error.to_string().contains("credential expired"));
        assert!(error.to_string().contains("/authorize"));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        let summaries = fixture
            .storage
            .recent_sessions_for_project(fixture.project_path(), 10)
            .await
            .unwrap();
        assert_eq!(summaries.len(), 1);
        let session_id = summaries[0].id;
        assert_eq!(summaries[0].status, SessionStatus::Failed);
        let failed_task = summaries[0]
            .latest_task
            .as_ref()
            .expect("provider failure should persist a task outcome");
        assert_eq!(
            failed_task.outcome,
            Some(crate::storage::TaskOutcome::Failed)
        );
        assert_eq!(
            failed_task
                .terminal_reason
                .as_ref()
                .map(|reason| reason.code),
            Some(crate::storage::TaskTerminalReasonCode::ProviderFailure)
        );
        let failed_snapshot = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .expect("failed session should remain resumable");
        assert!(failed_snapshot.transcript.iter().any(|item| matches!(
            item,
            crate::protocol::TranscriptItem::UserMessage { text } if text == "first prompt"
        )));

        *scenario
            .lock()
            .expect("provider scenario lock should remain available") = ProviderScenario::Success;
        let outcome = run_headless_scenario(
            &fixture,
            headless_test_config(
                "retry prompt",
                Some(crate::cli::ResumeTarget::Session(session_id.as_i64())),
            ),
            scenario_runtime(factory),
        )
        .await
        .unwrap();

        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(outcome.session_id, Some(session_id));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let resumed_snapshot = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .expect("resumed session should load");
        assert_eq!(resumed_snapshot.summary.status, SessionStatus::Completed);
        assert!(resumed_snapshot.transcript.iter().any(|item| matches!(
            item,
            crate::protocol::TranscriptItem::AssistantMessage { text }
                if text == "recovered response"
        )));
    }

    #[tokio::test]
    async fn verification_setup_failure_terminalizes_the_headless_task() {
        let fixture = TestStorage::new().await;
        let (factory, _scenario, attempts) = scenario_factory(ProviderScenario::Success);

        let error = run_headless_scenario(
            &fixture,
            headless_test_config("/test", None),
            scenario_runtime(factory),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("No test verification checks"));
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        let summaries = fixture
            .storage
            .recent_sessions_for_project(fixture.project_path(), 10)
            .await
            .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].status, SessionStatus::Failed);
        let task = summaries[0]
            .latest_task
            .as_ref()
            .expect("verification setup failure should persist a task outcome");
        assert_eq!(task.outcome, Some(crate::storage::TaskOutcome::Failed));
        assert_eq!(
            task.terminal_reason.as_ref().map(|reason| reason.code),
            Some(crate::storage::TaskTerminalReasonCode::VerificationFailure)
        );
    }

    #[tokio::test]
    async fn offline_and_midstream_failures_retry_boundedly_without_committing_partial_output() {
        for scenario in [
            ProviderScenario::Offline,
            ProviderScenario::DisconnectAfterOutput,
        ] {
            let fixture = TestStorage::new().await;
            let (factory, scenario_state, attempts) = scenario_factory(scenario);

            let error = run_headless_scenario(
                &fixture,
                headless_test_config("preserve this prompt", None),
                scenario_runtime(factory.clone()),
            )
            .await
            .unwrap_err();

            assert_eq!(error.exit_code(), 1);
            assert!(error.to_string().contains("bounded retries"));
            assert_eq!(attempts.load(Ordering::SeqCst), 4);
            let summaries = fixture
                .storage
                .recent_sessions_for_project(fixture.project_path(), 10)
                .await
                .unwrap();
            assert_eq!(summaries.len(), 1);
            assert_eq!(summaries[0].status, SessionStatus::Failed);
            let snapshot = fixture
                .storage
                .load_session_snapshot(summaries[0].id)
                .await
                .unwrap()
                .expect("failed session should remain persisted");
            assert!(snapshot.transcript.iter().any(|item| matches!(
                item,
                crate::protocol::TranscriptItem::UserMessage { text }
                    if text == "preserve this prompt"
            )));
            assert!(!snapshot.transcript.iter().any(|item| matches!(
                item,
                crate::protocol::TranscriptItem::AssistantMessage { text }
                    if text.contains("discarded partial response")
            )));

            *scenario_state
                .lock()
                .expect("provider scenario lock should remain available") =
                ProviderScenario::Success;
            let outcome = run_headless_scenario(
                &fixture,
                headless_test_config(
                    "resume after provider recovery",
                    Some(crate::cli::ResumeTarget::Session(summaries[0].id.as_i64())),
                ),
                scenario_runtime(factory),
            )
            .await
            .unwrap();

            assert_eq!(outcome.session_id, Some(summaries[0].id));
            assert_eq!(outcome.exit_code(), 0);
            assert_eq!(attempts.load(Ordering::SeqCst), 5);
        }
    }

    #[test]
    fn provider_auth_failure_detail_includes_recovery_action() {
        let error =
            anyhow::Error::new(crate::provider::ProviderFailure::http(401, "expired", None));

        let detail = crate::provider::agent_failure_detail(&error);

        assert!(detail.contains("provider HTTP error (401)"));
        assert!(detail.contains("Action:"));
        assert!(detail.contains("/authorize"));
    }

    #[test]
    fn resolve_autonomy_prefers_flag_then_env_then_ask() {
        assert_eq!(
            resolve_autonomy(Some(ApprovalLevel::AutoAccept), Some("balanced")).unwrap(),
            ApprovalLevel::AutoAccept
        );
        assert_eq!(
            resolve_autonomy(None, Some("balanced")).unwrap(),
            ApprovalLevel::Balanced
        );
        assert_eq!(resolve_autonomy(None, None).unwrap(), ApprovalLevel::Ask);
    }

    #[test]
    fn resolve_autonomy_rejects_invalid_env() {
        let err = resolve_autonomy(None, Some("wild")).unwrap_err();

        assert_eq!(err.exit_code(), 3);
        assert!(err.to_string().contains("Invalid BONSAI_AUTONOMY"));
    }

    #[test]
    fn unverified_headless_status_preserves_non_success_without_claiming_failure() {
        let status = HeadlessStatus::Unverified;
        assert_eq!(status.exit_code(), 1);
        assert_eq!(status.storage_status(), SessionStatus::Unverified);
        assert_eq!(
            status.completion_status(),
            crate::completion_report::CompletionStatus::Unverified
        );
        assert_eq!(serde_json::to_value(status).unwrap(), "unverified");
        assert_eq!(
            classify_headless_status(status, &Default::default(), None, None),
            HeadlessStatus::Unverified
        );
    }

    #[test]
    fn headless_status_exit_codes_match_shell_conventions() {
        assert_eq!(HeadlessStatus::Completed.exit_code(), 0);
        assert_eq!(HeadlessStatus::Failed.exit_code(), 1);
        assert_eq!(HeadlessStatus::BudgetExhausted.exit_code(), 1);
        assert_eq!(HeadlessStatus::Interrupted.exit_code(), 130);
        assert_eq!(HeadlessStatus::TimedOut.exit_code(), 124);
        assert_eq!(HeadlessStatus::Terminated.exit_code(), 143);
    }

    #[test]
    fn terminal_status_is_single_source_for_process_and_storage_outcomes() {
        let cases = [
            (HeadlessStatus::Completed, 0, SessionStatus::Completed),
            (HeadlessStatus::Failed, 1, SessionStatus::Failed),
            (
                HeadlessStatus::BudgetExhausted,
                1,
                SessionStatus::Interrupted,
            ),
            (HeadlessStatus::Interrupted, 130, SessionStatus::Interrupted),
            (HeadlessStatus::TimedOut, 124, SessionStatus::Interrupted),
            (HeadlessStatus::Terminated, 143, SessionStatus::Interrupted),
        ];

        for (status, exit_code, storage_status) in cases {
            let outcome = HeadlessRunOutcome::from_status(status, SessionId::from_raw(1));
            assert_eq!(outcome.exit_code(), exit_code);
            assert_eq!(status.storage_status(), storage_status);
        }
    }

    #[tokio::test]
    async fn terminated_process_persists_a_failed_task_with_a_typed_reason() {
        let fixture = TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let task = fixture
            .storage
            .start_task_run(session_id, None, "Survive process termination")
            .await
            .unwrap();
        let report = crate::completion_report::CompletionReport::from_evidence(
            crate::completion_report::CompletionStatus::Interrupted,
            crate::completion_report::CompletionEvidenceSnapshot::default(),
            crate::completion_report::CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: crate::agent::UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: None,
            },
        );

        let finished = RunSession::new(
            fixture.storage.clone(),
            Arc::new(crate::subagent::SubagentRegistry::new()),
        )
        .settle(
            task.id,
            headless_task_conclusion(HeadlessStatus::Terminated, None, &report, None),
        )
        .await
        .unwrap();

        assert_eq!(finished.outcome, Some(crate::storage::TaskOutcome::Failed));
        assert_eq!(
            finished.terminal_reason.as_ref().map(|reason| reason.code),
            Some(crate::storage::TaskTerminalReasonCode::ProcessInterrupted)
        );
    }

    #[tokio::test]
    async fn typed_stall_detail_is_persisted_for_headless_failures() {
        let fixture = TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let task = fixture
            .storage
            .start_task_run(session_id, None, "Avoid polling forever")
            .await
            .unwrap();
        let report = crate::completion_report::CompletionReport::from_evidence(
            crate::completion_report::CompletionStatus::Failed,
            crate::completion_report::CompletionEvidenceSnapshot::default(),
            crate::completion_report::CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: crate::agent::UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: None,
            },
        );
        let detail = "Agent stopped after 18 stalled tool turns; state was preserved.";

        let finished = RunSession::new(
            fixture.storage.clone(),
            Arc::new(crate::subagent::SubagentRegistry::new()),
        )
        .settle(
            task.id,
            headless_task_conclusion(HeadlessStatus::Failed, None, &report, Some(detail)),
        )
        .await
        .unwrap();

        assert_eq!(finished.outcome, Some(crate::storage::TaskOutcome::Failed));
        assert_eq!(
            finished
                .terminal_reason
                .as_ref()
                .map(|reason| reason.detail.as_str()),
            Some(detail)
        );
    }

    #[test]
    fn run_local_evidence_does_not_reuse_historical_records() {
        let records = vec!["historical verification"];

        assert_eq!(run_local_last(&records, records.len()), None);
    }

    #[tokio::test]
    async fn unlimited_time_preserves_session_limits_and_saved_policy() {
        let fixture = TestStorage::new().await;
        let budget = crate::run_budget::RunBudget {
            max_run_seconds: Some(1),
            max_session_active_seconds: Some(60),
            ..Default::default()
        };
        fixture.storage.set_run_budget(budget).await.unwrap();
        let (factory, _, attempts) = scenario_factory(ProviderScenario::DelayedSuccess);
        let config = headless_test_config("hello", None);
        let limited =
            run_headless_scenario(&fixture, config.clone(), scenario_runtime(factory.clone()))
                .await
                .unwrap();
        assert_eq!(
            limited.exit_code(),
            HeadlessStatus::BudgetExhausted.exit_code()
        );
        let limited_attempts = attempts.load(Ordering::SeqCst);
        assert_eq!(fixture.storage.run_budget().await.unwrap(), budget);

        let mut config = config;
        config.unlimited_time = true;
        let outcome = run_headless_scenario(&fixture, config, scenario_runtime(factory))
            .await
            .unwrap();
        assert_eq!(outcome.exit_code(), 0);
        assert!(attempts.load(Ordering::SeqCst) > limited_attempts);
        assert_eq!(fixture.storage.run_budget().await.unwrap(), budget);
    }

    #[test]
    fn cumulative_session_timeout_competes_with_run_and_cli_timeouts() {
        let selected = crate::run_budget::select_runtime_timeout(
            Some(Duration::from_secs(20)),
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(60)),
            55_000,
            crate::timing::TimingPolicy::WallClock,
        );

        assert_eq!(
            selected,
            Some((
                Duration::from_secs(5),
                Some(crate::run_budget::RunBudgetExhaustion::SessionTime {
                    limit_seconds: 60,
                    used_seconds: 55,
                    clock: crate::run_budget::SessionTimeClock::WallClock,
                })
            ))
        );
    }

    #[test]
    fn exhausted_session_timeout_is_a_zero_duration_preflight() {
        let selected = crate::run_budget::select_runtime_timeout(
            None,
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(60)),
            61_001,
            crate::timing::TimingPolicy::WallClock,
        );

        assert_eq!(
            selected,
            Some((
                Duration::ZERO,
                Some(crate::run_budget::RunBudgetExhaustion::SessionTime {
                    limit_seconds: 60,
                    used_seconds: 62,
                    clock: crate::run_budget::SessionTimeClock::WallClock,
                })
            ))
        );
    }

    #[tokio::test]
    async fn saved_run_timeout_reports_typed_budget_exhaustion() {
        let cancellation = CancellationToken::new();
        let expected = crate::run_budget::RunBudgetExhaustion::RunTime { limit_seconds: 300 };
        let (watcher, reason) = spawn_cancellation_watchers(
            cancellation.clone(),
            RunTimeout::from_selection(Some((Duration::from_millis(1), Some(expected)))),
        );

        tokio::time::timeout(Duration::from_secs(1), cancellation.cancelled())
            .await
            .unwrap();
        watcher.await.unwrap();
        assert_eq!(reason.get(), Some(&CancelReason::BudgetExhausted(expected)));
    }

    #[tokio::test]
    async fn headless_wake_firing_delivers_done_notice() {
        let fixture = TestStorage::new().await;
        let requester = fixture.start_session().await;
        let target = fixture.start_session().await;
        fixture
            .storage
            .add_wake_subscription(fixture.project_path(), requester, target, "validate", 0)
            .await
            .unwrap();
        let active_session_id: SharedActiveSessionId = Arc::new(Mutex::new(Some(target)));
        let bus = crate::peer::PeerBus::new(
            fixture.storage.clone(),
            active_session_id,
            fixture.project_path().to_path_buf(),
        );

        fire_headless_wake_subscriptions(&bus).await;

        let inbox = fixture
            .storage
            .claim_ui_undelivered_messages(requester)
            .await
            .unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].kind, PeerMessageKind::DoneNotice);
        assert_eq!(inbox[0].from_session_id, target);
    }
}
