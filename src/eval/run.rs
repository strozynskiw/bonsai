use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use async_openai::types::chat::{ChatCompletionRequestMessage, ChatCompletionTool};
use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::{Mutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::agent::{
    AgentMode, AgentRunResult, QueuedUserMessage, QueuedUserMessageCommand, UserInput,
};
use crate::background::BackgroundTaskRegistry;
use crate::context;
use crate::interaction::{
    EscalationDecision, InteractionOutcome, InteractionRequest, InteractionService,
    PermissionDecision,
};
use crate::model_resolution::ProviderSelection;
use crate::output::{OutputSink, SharedSink, ToolCallStart};
use crate::permissions::PermissionManager;
use crate::plan::PlanDoc;
use crate::provider::{
    DEFAULT_CONTEXT_WINDOW_TOKENS, PromptEstimator, Provider, ProviderRegistry,
    ProviderRequestDiagnostics, ReasoningSelection, StreamedResponse,
};
use crate::session::SessionStore;
use crate::storage::{SessionId, SessionStatus, Storage};
use crate::todo::TodoStore;
use crate::tool::{ProjectInfoProviderState, ReadTracker, SharedActiveSessionId};

use super::*;

const BACKGROUND_TASK_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_EVAL_REPETITIONS: usize = 1;
const EVAL_CONTEXT_WINDOW_TOKENS_ENV: &str = "BONSAI_EVAL_CONTEXT_WINDOW_TOKENS";
const MIN_EVAL_CONTEXT_WINDOW_TOKENS: usize = 32_768;

fn parse_eval_context_window_tokens(value: &str) -> Result<usize> {
    let tokens = value.parse::<usize>().with_context(|| {
        format!("{EVAL_CONTEXT_WINDOW_TOKENS_ENV} must be an integer number of tokens")
    })?;
    if tokens < MIN_EVAL_CONTEXT_WINDOW_TOKENS {
        anyhow::bail!(
            "{EVAL_CONTEXT_WINDOW_TOKENS_ENV} must be at least {MIN_EVAL_CONTEXT_WINDOW_TOKENS}"
        );
    }
    Ok(tokens)
}

fn configured_eval_context_window_tokens() -> Result<Option<usize>> {
    let Some(value) = std::env::var_os(EVAL_CONTEXT_WINDOW_TOKENS_ENV) else {
        return Ok(None);
    };
    let value = value.to_str().ok_or_else(|| {
        anyhow::anyhow!("{EVAL_CONTEXT_WINDOW_TOKENS_ENV} must contain UTF-8 digits")
    })?;
    parse_eval_context_window_tokens(value).map(Some)
}

/// Paths and pass/fail totals returned to the CLI after a completed eval run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvalRunOutcome {
    pub report_path: PathBuf,
    pub summary_path: PathBuf,
    pub run_dir: PathBuf,
    pub passed_tasks: usize,
    pub total_tasks: usize,
    pub fail_on_task_failure: bool,
    pub baseline_regression: bool,
}

impl EvalRunOutcome {
    pub(crate) fn should_fail_process(&self) -> bool {
        (self.fail_on_task_failure && self.passed_tasks != self.total_tasks)
            || self.baseline_regression
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;

    #[test]
    fn baseline_regression_fails_process_without_task_failure_flag() {
        let outcome = EvalRunOutcome {
            report_path: PathBuf::new(),
            summary_path: PathBuf::new(),
            run_dir: PathBuf::new(),
            passed_tasks: 1,
            total_tasks: 1,
            fail_on_task_failure: false,
            baseline_regression: true,
        };

        assert!(outcome.should_fail_process());
    }
}

/// Run an eval suite end-to-end: load + validate the suite, execute each task,
/// then write the JSON report and Markdown summary.
///
/// # Errors
/// Returns an error if the suite fails to load/validate, the provider cannot be
/// set up, output directories cannot be created, or report files fail to write.
pub(crate) async fn run(config: EvalCliConfig) -> Result<EvalRunOutcome> {
    config.validate_stream_mode()?;
    let mut suite = EvalSuite::load(&config.suite)?;
    let mut tool_versions = std::collections::BTreeMap::new();
    if config.qualification {
        if config.mode == EvalMode::Live {
            anyhow::bail!(
                "Live qualification is not yet enabled: provenance and reviewed baseline promotion are unfinished; no provider calls were made"
            );
        }
        if config.baseline.is_some() {
            anyhow::bail!("Qualification cannot use legacy mock baseline profiles");
        }
        if config.task.is_some() {
            anyhow::bail!("Qualification requires the complete task selection");
        }
        expand_qualification_matrix(&mut suite)?;
        tool_versions = qualification_preflight(config.mode).await?;
    }
    let selected_tasks = select_tasks(&suite, config.task.as_deref())?;
    if config.mode == EvalMode::Mock {
        for task in &selected_tasks {
            anyhow::ensure!(
                !task.enable_subagents || task.subagent_mock.is_some(),
                "Task '{}' requires subagent_mock in mock mode",
                task.id
            );
        }
    }
    let stream_mode = config.record_provider_streams.is_some() || config.mode == EvalMode::Replay;
    if stream_mode {
        anyhow::ensure!(
            !config.qualification,
            "stream replay/capture excludes qualification reviewer providers"
        );
        for task in &selected_tasks {
            anyhow::ensure!(
                task.shared_workspace_peer.is_none()
                    && task.lsp_condition == EvalLspCondition::Inherited
                    && !task.enable_subagents,
                "stream replay/capture requires single-agent tasks without reviewer providers"
            );
        }
    }
    let seed = config.seed.unwrap_or(suite.seed);
    let run_id = run_id(config.mode, seed);
    let run_dir = std::path::absolute(config.out_dir.join(&run_id))?;
    fs::create_dir_all(&run_dir)
        .with_context(|| format!("Failed to create eval output directory {:?}", run_dir))?;

    let storage = Storage::open_at(run_dir.join("storage").join("bonsai.db")).await?;
    let provider_setup = ProviderSetup::new(&config).await?;
    let reasoning = provider_setup.reasoning().label();
    let baseline = config
        .baseline
        .as_deref()
        .map(load_eval_baseline)
        .transpose()?;
    if let Some(baseline) = &baseline {
        baseline.require_profile(
            &suite.id,
            provider_setup.provider_id(),
            provider_setup.model(),
            &reasoning,
        )?;
    }
    let mut task_reports =
        Vec::with_capacity(selected_tasks.len().saturating_mul(suite.repetitions));
    let started = Instant::now();

    for task in selected_tasks {
        for repetition in 1..=suite.repetitions {
            let task_run_id = repeated_task_id(&task.id, repetition, suite.repetitions);
            let repetition_offset = u64::try_from(repetition.saturating_sub(1)).unwrap_or(u64::MAX);
            task_reports.push(
                run_task(
                    &suite,
                    task,
                    &task_run_id,
                    seed.saturating_add(repetition_offset),
                    &run_dir,
                    &storage,
                    (&provider_setup, config.record_provider_streams.as_deref()),
                )
                .await?,
            );
        }
    }

    let usage = UsageReport::sum(task_reports.iter().map(|task| task.usage));
    let score = ScoreReport::from_tasks(&task_reports);
    let duration_ms = millis_u64(started.elapsed());
    let cache_reuse_percent = aggregate_cache_reuse_percent(&task_reports);
    let repair_turns = task_reports
        .iter()
        .map(|task| task.repair_turns)
        .sum::<u64>();
    let mut report = EvalReport {
        provider_streams: stream_mode.then(|| serde_json::json!({
            "version": super::stream_fixture::STREAM_FIXTURE_VERSION,
            "mode": if config.mode == EvalMode::Replay { "replay" } else { "capture" },
            "directory": config.replay_dir.as_ref().or(config.record_provider_streams.as_ref()).map(|path| path.display().to_string()),
        })),
        run_id,
        suite: SuiteReport {
            id: suite.id.clone(),
            path: suite.path.display().to_string(),
            repetitions: suite.repetitions,
        },
        mode: config.mode,
        provider: provider_setup.provider_id().to_string(),
        model: provider_setup.model().to_string(),
        reasoning,
        seed,
        score,
        usage,
        cost_micros: usage.cost_micros,
        tokens_per_dollar: tokens_per_dollar(usage),
        duration_ms,
        cache_reuse_percent,
        repair_turns,
        baseline: None,
        output_dir: run_dir.display().to_string(),
        tasks: task_reports,
    };
    report.baseline = baseline
        .as_ref()
        .map(|baseline| baseline.compare(&report))
        .transpose()?;

    if config.qualification {
        super::baseline::validate_qualification_cells(&report)?; // matrix gate
        if config.mode == EvalMode::Mock {
            println!(
                "mock qualification: deterministic framework validation only, never live evidence"
            );
        }
        super::report::write_qualification_bundle(
            &report,
            &suite.path,
            &suite.base_dir.join("fixtures/language_acceptance"),
            &run_dir.join("qualification.json"),
            &tool_versions,
        )?;
    }
    let report_path = run_dir.join("report.json");
    let summary_path = run_dir.join("summary.md");
    let report_json = super::report::sanitized_report_json(&report)?;
    write_file(&report_path, &format!("{report_json}\n"), "report")?;
    write_file(
        &summary_path,
        &crate::redact::redact(&format_eval_summary(&report)),
        "summary",
    )?;

    if config.json {
        println!("{report_json}");
    } else {
        println!(
            "eval {}: {}/{} tasks passed ({:.1}%)",
            report.suite.id, report.score.passed, report.score.total, report.score.percent
        );
        println!("report: {}", report_path.display());
        println!("summary: {}", summary_path.display());
        if let Some(baseline) = &report.baseline {
            println!(
                "baseline: {} (score floor {:.1}%, delta {:+.1} points)",
                if baseline.passed { "pass" } else { "fail" },
                baseline.minimum_score_percent,
                baseline.deltas.score_percent
            );
        }
    }

    let baseline_regression = report
        .baseline
        .as_ref()
        .is_some_and(|baseline| !baseline.passed);

    Ok(EvalRunOutcome {
        report_path,
        summary_path,
        run_dir,
        passed_tasks: report.score.passed,
        total_tasks: report.score.total,
        fail_on_task_failure: config.fail_on_task_failure || config.qualification,
        baseline_regression,
    })
}

async fn qualification_preflight(
    mode: EvalMode,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut versions = std::collections::BTreeMap::new();
    for (command, args) in [
        ("cargo", vec!["--version"]),
        ("node", vec!["--version"]),
        ("npm", vec!["--version"]),
        ("python3", vec!["--version"]),
        ("go", vec!["version"]),
        ("rust-analyzer", vec!["--version"]),
        ("typescript-language-server", vec!["--version"]),
        ("pyright", vec!["--version"]),
        ("gopls", vec!["version"]),
    ] {
        if mode == EvalMode::Mock
            && matches!(
                command,
                "rust-analyzer" | "typescript-language-server" | "pyright" | "gopls"
            )
        {
            continue;
        }
        let mut child = tokio::process::Command::new(command);
        child.args(args).kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(10), child.output())
            .await
            .with_context(|| format!("Qualification infrastructure timeout: {command}"))?
            .with_context(|| format!("Qualification missing required tool: {command}"))?;
        if !output.status.success() {
            anyhow::bail!("Qualification required tool failed: {command}");
        }
        versions.insert(
            command.to_string(),
            crate::redact::redact(&String::from_utf8_lossy(&output.stdout))
                .trim()
                .to_string(),
        );
    }
    Ok(versions)
}

fn expand_qualification_matrix(suite: &mut EvalSuite) -> Result<()> {
    let languages = ["rust", "typescript", "python", "go"];
    if suite.tasks.len() != languages.len() {
        anyhow::bail!("Qualification requires exactly four language tasks");
    }
    let mut matrix = Vec::with_capacity(8);
    for language in languages {
        let expected_fixture = format!("fixtures/language_acceptance/{language}");
        let task = suite
            .tasks
            .iter()
            .find(|task| task.fixture == expected_fixture)
            .with_context(|| format!("Qualification is missing the {language} fixture"))?;
        if task.shared_workspace_peer.is_some() || task.expected_status != TaskStatus::Completed {
            anyhow::bail!("Qualification tasks must complete independently");
        }
        for (condition, label) in [
            (EvalLspCondition::Available, "available"),
            (EvalLspCondition::Unavailable, "unavailable"),
        ] {
            let mut cell = task.clone();
            cell.id = format!("{language}-lsp-{label}");
            cell.lsp_condition = condition;
            matrix.push(cell);
        }
    }
    suite.tasks = matrix;
    suite.validate()
}

fn select_tasks<'a>(suite: &'a EvalSuite, task_id: Option<&str>) -> Result<Vec<&'a EvalTask>> {
    if let Some(task_id) = task_id {
        let task = suite
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .with_context(|| format!("Task '{task_id}' was not found in suite '{}'", suite.id))?;
        return Ok(vec![task]);
    }
    Ok(suite.tasks.iter().collect())
}

fn repeated_task_id(task_id: &str, repetition: usize, repetitions: usize) -> String {
    if repetitions == 1 {
        task_id.to_string()
    } else {
        format!("{task_id}-run-{repetition}")
    }
}

/// Provider backend for an eval run, resolved once before tasks execute.
#[derive(Debug)]
enum ProviderSetup {
    Mock,
    #[cfg(test)]
    CaptureTest {
        header: Box<super::stream_fixture::StreamHeader>,
    },
    Replay {
        directory: PathBuf,
        header: Box<super::stream_fixture::StreamHeader>,
    },
    Live {
        registry: Arc<ProviderRegistry>,
        session_store: Box<SessionStore>,
        selection: ProviderSelection,
        model_catalog: Arc<crate::model_catalog::ModelCatalog>,
    },
}

impl ProviderSetup {
    fn review_factory(
        &self,
        stats: Arc<EvalProviderStats>,
        max_attempts: Option<usize>,
        seed: u64,
        mock_script: Option<MockScript>,
    ) -> Result<crate::tool::SubagentProviderFactory> {
        let factory: crate::tool::SubagentProviderFactory = match self {
            #[cfg(test)]
            Self::CaptureTest { .. } => anyhow::bail!("capture test does not support reviewers"),
            Self::Replay { .. } => anyhow::bail!("replay does not support reviewer providers"),
            Self::Mock => {
                let script: MockScript = match mock_script {
                    Some(script) => script,
                    None => toml::from_str("final_response = 'No findings.'")?,
                };
                Arc::new(move |_, _| {
                    let provider = Box::new(MockEvalProvider::new(script.clone(), seed));
                    Box::pin(async move {
                        crate::tool::SubagentProviderConfig::new(
                            provider,
                            DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                            PromptEstimator::heuristic(),
                            MOCK_MODEL.to_string(),
                        )
                    })
                })
            }
            Self::Live {
                registry,
                session_store,
                model_catalog,
                ..
            } => crate::model_resolution::subagent_provider_factory(
                registry.clone(),
                Arc::new(Mutex::new(session_store.as_ref().clone())),
                Some(model_catalog.clone()),
                Default::default(),
            ),
        };
        Ok(Arc::new(move |name, _| {
            let future = factory(name, Default::default());
            let stats = stats.clone();
            Box::pin(async move {
                let mut config = future.await;
                config.provider =
                    Box::new(CountingProvider::new(config.provider, stats, max_attempts));
                config
            })
        }))
    }

    async fn new(config: &EvalCliConfig) -> Result<Self> {
        match config.mode {
            EvalMode::Mock => Ok(Self::Mock),
            EvalMode::Replay => {
                let directory = config
                    .replay_dir
                    .clone()
                    .context("missing replay directory")?;
                let suite = EvalSuite::load(&config.suite)?;
                let tasks = select_tasks(&suite, config.task.as_deref())?;
                let task = tasks.first().context("empty replay selection")?;
                let id = repeated_task_id(&task.id, 1, suite.repetitions);
                let (header, _) =
                    super::stream_replay::load(&stream_path(&directory, &suite.id, &id)).await?;
                Ok(Self::Replay {
                    directory,
                    header: Box::new(header),
                })
            }
            EvalMode::Live => {
                let user_storage = Storage::open().await?;
                let model_catalog = match crate::model_catalog::load_catalog_from_home_with_refresh(
                    user_storage.home_dir(),
                )
                .await
                {
                    Ok(catalog) => catalog,
                    Err(err) => {
                        tracing::warn!(
                            home = %user_storage.home_dir().display(),
                            error = %err,
                            "failed to load user model catalog for eval; falling back to built-in catalog"
                        );
                        crate::model_catalog::ModelCatalog::load_builtin()?
                    }
                };
                let registry = Arc::new(ProviderRegistry::from_catalog(&model_catalog));
                let mut session_store = SessionStore::load_with_storage_and_catalog(
                    &user_storage,
                    Some(&model_catalog),
                )
                .await?;
                let env_provider = std::env::var("BONSAI_PROVIDER").ok();
                let provider_override = config.provider.as_deref().or(env_provider.as_deref());
                let (mut selection, factory) =
                    ProviderSelection::select(&registry, &mut session_store, provider_override)?;
                anyhow::ensure!(
                    factory.is_authorized(session_store.current_session()),
                    "Provider '{}' is not authorized for live evaluation. Run /authorize {}.",
                    selection.provider,
                    selection.provider
                );
                if let Some(model) = config.model.as_deref() {
                    selection.override_model(&mut session_store, &model_catalog, model);
                }
                if let Some(effort) = config.effort {
                    let metadata = factory.metadata();
                    let applied = apply_eval_reasoning_override(
                        &mut session_store,
                        &model_catalog,
                        metadata,
                        &selection.provider,
                        &selection.model,
                        effort,
                    );
                    if applied != effort {
                        anyhow::bail!(
                            "Model '{}' on provider '{}' does not support eval effort '{}'",
                            selection.model,
                            selection.provider,
                            effort
                        );
                    }
                }
                Ok(Self::Live {
                    registry,
                    session_store: Box::new(session_store),
                    selection,
                    model_catalog: Arc::new(model_catalog),
                })
            }
        }
    }

    fn provider_id(&self) -> &str {
        match self {
            Self::Mock => MOCK_PROVIDER_ID,
            #[cfg(test)]
            Self::CaptureTest { header } => &header.provider,
            Self::Replay { header, .. } => &header.provider,
            Self::Live { selection, .. } => &selection.provider,
        }
    }

    fn model(&self) -> &str {
        match self {
            Self::Mock => MOCK_MODEL,
            #[cfg(test)]
            Self::CaptureTest { header } => &header.model,
            Self::Replay { header, .. } => &header.model,
            Self::Live { selection, .. } => &selection.model,
        }
    }

    fn reasoning(&self) -> ReasoningSelection {
        match self {
            Self::Mock => ReasoningSelection::default(),
            #[cfg(test)]
            Self::CaptureTest { .. } => ReasoningSelection::Off,
            Self::Replay { .. } => ReasoningSelection::Off,
            Self::Live {
                session_store,
                selection,
                ..
            } => {
                session_store
                    .as_ref()
                    .session(&selection.provider)
                    .reasoning
            }
        }
    }

    fn project_info_provider_state(&self) -> ProjectInfoProviderState {
        match self {
            Self::Mock => ProjectInfoProviderState::new(MOCK_PROVIDER_ID, "Mock Eval", MOCK_MODEL),
            #[cfg(test)]
            Self::CaptureTest { header } => {
                ProjectInfoProviderState::new(&header.provider, &header.provider, &header.model)
            }
            Self::Replay { header, .. } => {
                ProjectInfoProviderState::new(&header.provider, &header.provider, &header.model)
            }
            Self::Live {
                registry,
                session_store,
                ..
            } => crate::model_resolution::project_info_provider_state(
                registry,
                session_store.as_ref(),
            ),
        }
    }

    fn build_provider(
        &self,
        mock_script: Option<MockScript>,
        seed: u64,
        max_provider_attempts: Option<usize>,
        stream: Option<&StreamSession>,
    ) -> Result<(Box<dyn Provider>, Arc<EvalProviderStats>)> {
        let mut provider: Box<dyn Provider> = match self {
            #[cfg(test)]
            Self::CaptureTest { header } => Box::new(stream_tests::DeterministicProvider::new(
                header.preparation.clone(),
                mock_script.context("missing script")?,
                seed,
            )),
            Self::Replay { .. } => match stream {
                Some(StreamSession::Replay {
                    header,
                    state,
                    normalizer,
                }) => Box::new(super::stream_replay::ReplayProvider::with_state(
                    header,
                    normalizer.clone(),
                    state.clone(),
                )),
                _ => anyhow::bail!("missing replay task artifact"),
            },
            Self::Mock => {
                let script = mock_script.context("Eval agent is missing a mock script")?;
                Box::new(MockEvalProvider::new(script, seed))
            }
            Self::Live {
                registry,
                session_store,
                selection,
                model_catalog,
            } => {
                let _ = registry
                    .get(&selection.provider)
                    .with_context(|| format!("Unknown live provider '{}'", selection.provider))?;
                crate::model_resolution::build_provider(
                    registry,
                    session_store.as_ref(),
                    Some(model_catalog.as_ref()),
                )
            }
        };
        if let Some(StreamSession::Capture { handle, .. }) = stream {
            provider = Box::new(super::stream_record::RecordingProvider::new(
                provider,
                handle.clone(),
            ));
        }
        let stats = Arc::new(EvalProviderStats::default());
        Ok((
            Box::new(CountingProvider::new(
                provider,
                stats.clone(),
                max_provider_attempts,
            )),
            stats,
        ))
    }

    fn configure_agent(
        &self,
        agent: &mut crate::agent::Agent,
        mock_context_window_tokens: Option<usize>,
        stream: Option<&StreamSession>,
    ) -> Result<()> {
        if let Some(stream) = stream {
            agent.set_context_budget_tokens(stream.header().context_tokens);
            agent.set_prompt_estimator(PromptEstimator::heuristic());
            return Ok(());
        }
        match self {
            #[cfg(test)]
            Self::CaptureTest { .. } => anyhow::bail!("missing capture test configuration"),
            Self::Replay { .. } => anyhow::bail!("missing replay task configuration"),
            Self::Mock => {
                agent.set_context_budget_tokens(
                    mock_context_window_tokens.unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS as usize),
                );
                agent.set_prompt_estimator(PromptEstimator::heuristic());
            }
            Self::Live {
                registry,
                session_store,
                model_catalog,
                ..
            } => {
                let catalog_tokens =
                    crate::model_resolution::context_window_for_current_model_with_catalog(
                        registry,
                        session_store.as_ref(),
                        Some(model_catalog.as_ref()),
                    ) as usize;
                let context_budget_tokens = configured_eval_context_window_tokens()?
                    .map(|tokens| {
                        if tokens > catalog_tokens {
                            anyhow::bail!(
                                "{EVAL_CONTEXT_WINDOW_TOKENS_ENV} ({tokens}) cannot exceed the selected model's catalog window ({catalog_tokens})"
                            );
                        }
                        tracing::info!(
                            tokens,
                            catalog_tokens,
                            "live eval context-window override enabled"
                        );
                        Ok(tokens)
                    })
                    .transpose()?
                    .unwrap_or(catalog_tokens);
                agent.set_context_budget_tokens(context_budget_tokens);
                agent.set_prompt_estimator(
                    crate::model_resolution::prompt_estimator_for_current_model_with_catalog(
                        registry,
                        session_store.as_ref(),
                        Some(model_catalog.as_ref()),
                    ),
                );
            }
        }
        Ok(())
    }
}

fn apply_eval_reasoning_override(
    session_store: &mut SessionStore,
    model_catalog: &crate::model_catalog::ModelCatalog,
    metadata: &crate::provider::ProviderMetadata,
    provider_id: &str,
    model: &str,
    requested: ReasoningSelection,
) -> ReasoningSelection {
    let resolved = crate::model_resolution::resolved_model_for_provider_model(
        Some(model_catalog),
        provider_id,
        model,
    );
    let applied = resolved
        .as_ref()
        .map(|model| model.normalize_reasoning(requested))
        .unwrap_or_else(|| metadata.normalize_reasoning_for_model(model, requested));
    let session = session_store.session_mut(provider_id);
    session.reasoning = applied;
    session.model_reasoning.insert(model.to_string(), applied);
    if let Some(resolved) = resolved {
        session
            .model_reasoning
            .insert(resolved.model_id.to_string(), applied);
    }
    applied
}

enum StreamSession {
    Capture {
        header: super::stream_fixture::StreamHeader,
        handle: super::stream_record::CaptureHandle,
    },
    Replay {
        header: super::stream_fixture::StreamHeader,
        state: Arc<std::sync::Mutex<super::stream_replay::ReplayState>>,
        normalizer: super::stream_fixture::Normalizer,
    },
}

fn stream_path(directory: &Path, suite: &str, task: &str) -> PathBuf {
    directory.join(format!(
        "{}-{}.jsonl",
        blake3::hash(suite.as_bytes()).to_hex(),
        blake3::hash(task.as_bytes()).to_hex()
    ))
}

impl StreamSession {
    fn header(&self) -> &super::stream_fixture::StreamHeader {
        match self {
            Self::Capture { header, .. } | Self::Replay { header, .. } => header,
        }
    }
    async fn finish(&self) -> Result<()> {
        match self {
            Self::Capture { handle, .. } => super::stream_record::finish_capture(handle).await,
            Self::Replay { state, .. } => state
                .lock()
                .map_err(|_| anyhow::anyhow!("replay lock poisoned"))?
                .finish(),
        }
    }
    async fn for_task(
        setup: &ProviderSetup,
        record_dir: Option<&Path>,
        suite: &EvalSuite,
        task: &str,
        seed: u64,
        workspace: &Path,
        output: &Path,
    ) -> Result<Option<Self>> {
        use super::stream_fixture::*;
        let normalizer = Normalizer::new(workspace, output)?;
        if let ProviderSetup::Replay {
            directory,
            header: target,
        } = setup
        {
            let (header, attempts) =
                super::stream_replay::load(&stream_path(directory, &suite.id, task)).await?;
            anyhow::ensure!(
                header.suite == suite.id && header.task == task && header.seed == seed,
                "replay task identity mismatch"
            );
            anyhow::ensure!(
                header.provider == target.provider && header.model == target.model,
                "replay route/model mismatch"
            );
            return Ok(Some(Self::Replay {
                header,
                state: super::stream_replay::ReplayState::new(attempts),
                normalizer,
            }));
        }
        let Some(directory) = record_dir else {
            return Ok(None);
        };
        #[cfg(test)]
        if let ProviderSetup::CaptureTest { header } = setup {
            let mut header = header.as_ref().clone();
            header.suite = suite.id.clone();
            header.task = task.into();
            header.seed = seed;
            let handle = super::stream_record::create_capture(
                &stream_path(directory, &suite.id, task),
                header.clone(),
                normalizer,
            )
            .await?;
            return Ok(Some(Self::Capture { header, handle }));
        }
        let (provider, _) = setup.build_provider(None, seed, None, None)?;
        let preparation = provider
            .eval_stream_preparation()?
            .context("capture requires portable openai-chat provider")?;
        let mut agent_tokens = configured_eval_context_window_tokens()?;
        if let ProviderSetup::Live {
            registry,
            session_store,
            model_catalog,
            ..
        } = setup
        {
            let catalog = crate::model_resolution::context_window_for_current_model_with_catalog(
                registry,
                session_store,
                Some(model_catalog),
            ) as usize;
            anyhow::ensure!(
                agent_tokens.is_none_or(|tokens| tokens <= catalog),
                "capture context exceeds catalog window"
            );
            agent_tokens = Some(agent_tokens.unwrap_or(catalog));
        }
        let header = StreamHeader {
            version: STREAM_FIXTURE_VERSION,
            suite: suite.id.clone(),
            task: task.into(),
            seed,
            provider: setup.provider_id().into(),
            model: setup.model().into(),
            context_tokens: agent_tokens.context("missing capture context window")?,
            platform: format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
            preparation,
        };
        let handle = super::stream_record::create_capture(
            &stream_path(directory, &suite.id, task),
            header.clone(),
            normalizer,
        )
        .await?;
        Ok(Some(Self::Capture { header, handle }))
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod stream_tests;

struct EvalAgentBuild<'a> {
    stream: Option<&'a StreamSession>,
    worktree_path: &'a Path,
    storage: &'a Storage,
    provider_setup: &'a ProviderSetup,
    mock_script: Option<MockScript>,
    subagent_mock: Option<MockScript>,
    enable_subagents: bool,
    seed: u64,
    max_provider_attempts: Option<usize>,
    max_logical_turns: Option<usize>,
    mock_context_window_tokens: Option<usize>,
    enable_peer_context: bool,
    /// Force the episode store on even when the explicit environment kill
    /// switch is set, so episode-specific tasks stay deterministic in CI.
    enable_episodes: bool,
    /// Force the episode store off so pressure-compaction scenarios cannot be
    /// satisfied by relevance-driven episode eviction instead.
    disable_episodes: bool,
    profile: EvalAgentProfile,
    session_title: &'a str,
    lsp_condition: EvalLspCondition,
    permission_answer: Option<EvalPermissionAnswer>,
}

struct EvalAgentHarness {
    agent: crate::agent::Agent,
    provider_stats: Arc<EvalProviderStats>,
    background_tasks: Arc<BackgroundTaskRegistry>,
    sink: Arc<EvalSink>,
    session_id: SessionId,
    lsp_hub: Arc<crate::lsp::LspHub>,
}

async fn build_eval_agent(config: EvalAgentBuild<'_>) -> Result<EvalAgentHarness> {
    let read_tracker = ReadTracker::new();
    // Evals stay deterministic and isolated from the user's saved rules.
    let permissions = PermissionManager::memory_only();
    let domain_permissions = PermissionManager::memory_only_domains();
    let interaction = eval_interaction(config.permission_answer);
    let todo_store = Arc::new(Mutex::new(TodoStore::new()));
    let plan_store = Arc::new(Mutex::new(PlanDoc::default()));
    let background_tasks = Arc::new(BackgroundTaskRegistry::new());
    let yolo_mode = eval_yolo_mode();
    let sandbox = crate::sandbox::CommandSandbox::disabled();
    let session_id = config
        .storage
        .start_session(
            config.worktree_path,
            config.provider_setup.provider_id(),
            config.provider_setup.model(),
            config.provider_setup.reasoning(),
        )
        .await?;
    config
        .storage
        .set_session_summary(session_id, config.session_title)
        .await?;
    config
        .storage
        .record_session_heartbeat(session_id, true)
        .await?;
    let active_session_id: SharedActiveSessionId = Arc::new(Mutex::new(Some(session_id)));
    let peer_bus = config.enable_peer_context.then(|| {
        Arc::new(crate::peer::PeerBus::new(
            config.storage.clone(),
            active_session_id.clone(),
            config.worktree_path.to_path_buf(),
        ))
    });
    let project_context = match config.stream {
        Some(stream) => context::portable_project_context_snapshot(
            config.worktree_path,
            &stream.header().platform,
        ),
        None => context::isolated_project_context_snapshot(config.worktree_path),
    };
    let path_evidence = crate::tool::PathEvidence::new(config.worktree_path)?;
    let project_info_runtime = Arc::new(crate::tool::ProjectInfoRuntime::isolated(Some(
        config.provider_setup.project_info_provider_state(),
    )));
    let lsp_hub = Arc::new(
        crate::lsp::LspHub::with_registry(
            config.worktree_path.to_path_buf(),
            if matches!(config.provider_setup, ProviderSetup::Mock)
                && config.lsp_condition == EvalLspCondition::Available
            {
                EvalLspCondition::mock_registry()
            } else {
                config.lsp_condition.registry(config.worktree_path)
            },
        )
        .with_path_evidence(path_evidence.clone()),
    );
    let workspace_locks = if config.enable_peer_context {
        crate::tool::WorkspaceLockContext::new(
            config.worktree_path.to_path_buf(),
            config.storage.clone(),
            active_session_id.clone(),
        )
    } else {
        crate::tool::WorkspaceLockContext::disabled(config.worktree_path.to_path_buf())
    };
    // One shared store backs the recall tool and the agent ledger; enabled by
    // default or forced on for episode-asserting eval tasks.
    let episode_store = (!config.disable_episodes
        && (config.enable_episodes || crate::episode::episodes_enabled()))
    .then(crate::episode::SharedEpisodeStore::default);
    let (provider, provider_stats) = config.provider_setup.build_provider(
        config.mock_script,
        config.seed,
        config.max_provider_attempts,
        config.stream,
    )?;
    let review_factory =
        if config.enable_subagents || config.lsp_condition != EvalLspCondition::Inherited {
            Some(config.provider_setup.review_factory(
                provider_stats.clone(),
                config.max_provider_attempts,
                config.seed,
                config.subagent_mock,
            )?)
        } else {
            None
        };
    let (tool_registry, planning_registry, smol_registry, subagent_runner) =
        crate::tool::registry_assembly::build_tool_registries(
            crate::tool::registry_assembly::ToolRegistryDeps {
                project_root: config.worktree_path.to_path_buf(),
                config: None,
                read_tracker: read_tracker.clone(),
                path_evidence,
                read_folders: Default::default(),
                project_info_runtime: project_info_runtime.clone(),
                permissions,
                domain_permissions,
                interaction,
                todo_store: todo_store.clone(),
                plan_store,
                background_tasks: background_tasks.clone(),
                terminals: Arc::new(crate::terminal::TerminalRegistry::new()),
                waits: crate::tool::waits::WaitCapability::Inline,
                yolo_mode: yolo_mode.clone(),
                sandbox: sandbox.clone(),
                workspace_locks,
                verification_scheduler: crate::tool::VerificationSchedulerContext::disabled(),
                session_title: crate::tool::registry_assembly::SessionTitleToolDeps {
                    storage: config.storage.clone(),
                    active_session_id: active_session_id.clone(),
                },
                skills: crate::resource::skill::shared_registry(
                    crate::resource::skill::SkillRegistry::empty(),
                ),
                subagent_provider_factory: review_factory,
                subagent_background_wake: false,
                subagents: Arc::new(crate::subagent::SubagentRegistry::new()),
                custom_agents: crate::resource::agent::shared_registry(
                    crate::resource::agent::AgentRegistry::empty(),
                ),
                builtin_subagent_settings: crate::subagent::SharedBuiltinSubagentSettings::default(
                ),
                peer_bus: peer_bus.clone(),
                memory: None,
                mcp_tools: Vec::new(),
                deferred_mcp: None,
                extensions: Arc::new(crate::extension::status::ExtensionRegistry::new()),
                hooks: Arc::new(crate::hooks::HookEngine::disabled()),
                authorization_ledger: crate::tool::AuthorizationLedger::new(
                    config.storage.clone(),
                    active_session_id.clone(),
                    sandbox,
                    yolo_mode.clone(),
                ),
                episode_store: episode_store.clone(),
            },
        );

    let (tool_registry, planning_registry, smol_registry) = if config.stream.is_some() {
        (
            tool_registry.without("agent").without("peers"),
            planning_registry.without("agent").without("peers"),
            smol_registry.without("agent").without("peers"),
        )
    } else {
        (tool_registry, planning_registry, smol_registry)
    };
    let mut agent_builder = crate::agent::Agent::builder(
        provider,
        tool_registry,
        planning_registry,
        read_tracker,
        config.worktree_path.to_path_buf(),
    )
    .smol_registry(smol_registry)
    .eager_episode_eviction(config.enable_episodes)
    .project_context_snapshot(project_context)
    .project_info_runtime(project_info_runtime)
    .lsp_hub(lsp_hub.clone())
    .yolo_mode(yolo_mode)
    .subagent_runner(subagent_runner)
    .self_review_mode(
        if config.stream.is_some() || config.lsp_condition == EvalLspCondition::Inherited {
            crate::self_review::SelfReviewMode::Off
        } else {
            crate::self_review::SelfReviewMode::On
        },
    )
    // Scripted mock turns cannot wait on a dynamic background-task id, so
    // keep known-slow verification bash calls foreground and deterministic.
    .auto_background_verification(false);
    if config.lsp_condition != EvalLspCondition::Inherited {
        let command = if config.worktree_path.join("Cargo.toml").exists() {
            "cargo test --locked"
        } else if config.worktree_path.join("package.json").exists() {
            "npm test"
        } else if config.worktree_path.join("go.mod").exists() {
            "go test ./..."
        } else {
            "python3 -m unittest discover -s tests -v"
        };
        let mut runtime_config = crate::config::Config::empty();
        runtime_config.verification.test = Some(vec![command.to_string()]);
        agent_builder = agent_builder.config(Arc::new(runtime_config));
    }
    if let Some(max_turns) = config.max_logical_turns {
        agent_builder = agent_builder.max_iterations(max_turns);
    }
    let work_mode = match config.profile {
        EvalAgentProfile::Full => crate::work_mode::WorkMode::Full,
        EvalAgentProfile::Smol => crate::work_mode::WorkMode::Smol,
        EvalAgentProfile::Tiny => crate::work_mode::WorkMode::Tiny,
    };
    agent_builder = agent_builder.work_modes(crate::work_mode::WorkModes::starting(
        Some(work_mode),
        Default::default(),
    ));
    if let Some(episode_store) = &episode_store {
        agent_builder = agent_builder.episode_store(episode_store.clone());
    }
    let mut agent = agent_builder.build()?;
    let conversation_cache_key = config.storage.conversation_cache_key(session_id).await?;
    agent.set_conversation_cache_key(&conversation_cache_key);
    agent.set_mode(AgentMode::Coding);
    agent.set_todo_store(todo_store);
    agent.set_background_tasks(background_tasks.clone());
    if let Some(peer_bus) = peer_bus {
        agent.set_peer_bus(peer_bus);
    }
    config.provider_setup.configure_agent(
        &mut agent,
        config.mock_context_window_tokens,
        config.stream,
    )?;
    if config.stream.is_some() || matches!(config.provider_setup, ProviderSetup::Mock) {
        agent.set_retry_backoff(crate::agent::RetryBackoff::Immediate);
    }

    Ok(EvalAgentHarness {
        agent,
        provider_stats,
        background_tasks,
        sink: Arc::new(EvalSink::default()),
        session_id,
        lsp_hub,
    })
}

struct PeerEvalOutcome {
    session_id: SessionId,
    changed_files: Vec<String>,
}

async fn run_shared_workspace_peer(
    peer: &SharedWorkspacePeer,
    task_id: &str,
    worktree_path: &Path,
    storage: &Storage,
    provider_setup: &ProviderSetup,
    seed: u64,
    max_duration_ms: Option<u64>,
) -> Result<PeerEvalOutcome> {
    if !matches!(provider_setup, ProviderSetup::Mock) {
        anyhow::bail!("Task '{task_id}' shared-workspace peer is supported only in mock mode");
    }
    let session_title = format!("eval peer: {task_id}");
    let mut harness = build_eval_agent(EvalAgentBuild {
        stream: None,
        worktree_path,
        storage,
        provider_setup,
        mock_script: Some(peer.mock.clone()),
        subagent_mock: None,
        enable_subagents: false,
        seed: seed.saturating_add(1),
        max_provider_attempts: Some(12),
        max_logical_turns: Some(12),
        mock_context_window_tokens: None,
        enable_peer_context: true,
        enable_episodes: false,
        disable_episodes: false,
        lsp_condition: EvalLspCondition::Inherited,
        profile: EvalAgentProfile::Full,
        permission_answer: None,
        session_title: &session_title,
    })
    .await?;
    let sink: SharedSink = harness.sink.clone();
    let run = harness
        .agent
        .run(&peer.prompt, CancellationToken::new(), sink);
    let result = if let Some(max_duration_ms) = max_duration_ms {
        tokio::time::timeout(Duration::from_millis(max_duration_ms), run)
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "Shared-workspace peer exceeded the {max_duration_ms} ms duration budget"
                )
            })?
    } else {
        run.await
    }?;
    let _ = harness
        .background_tasks
        .stop_all_running(BACKGROUND_TASK_SHUTDOWN_TIMEOUT)
        .await;
    if !matches!(result, AgentRunResult::Completed(_)) {
        anyhow::bail!("Shared-workspace peer ended in non-completed state: {result:?}");
    }
    let changed_files = harness.sink.changed_paths();
    storage
        .record_session_file_changes(harness.session_id, &changed_files)
        .await?;
    storage
        .record_session_heartbeat(harness.session_id, false)
        .await?;
    Ok(PeerEvalOutcome {
        session_id: harness.session_id,
        changed_files,
    })
}

async fn run_task(
    suite: &EvalSuite,
    task: &EvalTask,
    task_run_id: &str,
    seed: u64,
    run_dir: &Path,
    storage: &Storage,
    provider: (&ProviderSetup, Option<&Path>),
) -> Result<TaskReport> {
    let (provider_setup, record_dir) = provider;
    let started = Instant::now();
    let budgets = suite.budgets.overlay(task.budgets);
    let worktree_path = run_dir.join("worktrees").join(task_run_id);
    let fixture_path = SafeRelativePath::parse(&task.fixture, "fixture")?.join(&suite.base_dir);
    copy_dir_all(&fixture_path, &worktree_path)?;
    // Every fixture needs its own Git boundary, including ordinary live/mock
    // runs. Otherwise Git walks out of target/eval into Bonsai's source tree,
    // leaking its branch, history and diff into requests and tool results.
    // Untracked fixture signatures also let review baselines detect edits.
    let output = tokio::process::Command::new("git")
        .args([
            "init",
            "--quiet",
            "--initial-branch=bonsai-eval",
            "--template=",
        ])
        .current_dir(&worktree_path)
        .output()
        .await
        .context("Initialize isolated eval repository")?;
    if !output.status.success() {
        anyhow::bail!(
            "Cannot initialize isolated eval repository: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stream = StreamSession::for_task(
        provider_setup,
        record_dir,
        suite,
        task_run_id,
        seed,
        &worktree_path,
        run_dir,
    )
    .await?;
    let session_title = format!("eval primary: {task_run_id}");
    let mut harness = build_eval_agent(EvalAgentBuild {
        stream: stream.as_ref(),
        worktree_path: &worktree_path,
        storage,
        provider_setup,
        mock_script: task.mock.clone(),
        subagent_mock: task.subagent_mock.clone(),
        enable_subagents: task.enable_subagents,
        seed,
        max_provider_attempts: budgets.max_provider_attempts,
        max_logical_turns: budgets.max_logical_turns,
        mock_context_window_tokens: task.mock_context_window_tokens,
        enable_peer_context: task.shared_workspace_peer.is_some(),
        enable_episodes: task.min_episode_evictions.is_some(),
        disable_episodes: task.disable_episodes,
        profile: task.profile,
        lsp_condition: task.lsp_condition,
        permission_answer: task.permission_answer,
        session_title: &session_title,
    })
    .await?;
    let lsp_evidence = if task.lsp_condition != EvalLspCondition::Inherited {
        let relative = match task.fixture.rsplit('/').next() {
            Some("rust") => "src/lib.rs",
            Some("typescript") => "src/cart.ts",
            Some("python") => "src/pricing/__init__.py",
            Some("go") => "calc/calc.go",
            _ => anyhow::bail!("Unknown qualification language"),
        };
        let query = harness
            .lsp_hub
            .workspace_symbol_with_recheck(relative, "", false)
            .await;
        Some(match task.lsp_condition {
            EvalLspCondition::Available => query.is_ok(),
            EvalLspCondition::Unavailable => {
                matches!(query, Err(crate::lsp::LspError::RecoveryUnavailable { .. }))
            }
            EvalLspCondition::Inherited => false,
        })
    } else {
        None
    };
    let session_id = harness.session_id;
    let provider_stats = harness.provider_stats.clone();
    let background_tasks = harness.background_tasks.clone();
    let eval_sink = harness.sink.clone();
    eval_sink.set_capture_visible(
        task.graders
            .iter()
            .any(|grader| matches!(grader, GraderSpec::VisibleBeforeEffect { .. })),
    );
    let agent = &mut harness.agent;
    if let Some(goal) = task.goal.as_deref() {
        agent.goal.set(goal).await?;
    }
    let sink: SharedSink = eval_sink.clone();
    let cancellation_token = CancellationToken::new();
    let cancellation_task = if let Some(attempts) = task.cancel_after_provider_attempts {
        let token = cancellation_token.clone();
        let provider_stats = provider_stats.clone();
        Some(tokio::spawn(async move {
            provider_stats.wait_for_attempt(attempts).await;
            token.cancel();
        }))
    } else {
        task.cancel_after_ms.map(|delay_ms| {
            let token = cancellation_token.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                token.cancel();
            })
        })
    };
    let run = async {
        if task.queued_messages.is_empty() {
            return agent
                .run(&task.prompt, cancellation_token, sink.clone())
                .await;
        }

        let (sender, receiver) = mpsc::unbounded_channel();
        for (index, text) in task.queued_messages.iter().enumerate() {
            let id = u64::try_from(index).unwrap_or(u64::MAX).saturating_add(1);
            sender
                .send(QueuedUserMessageCommand::Send(QueuedUserMessage {
                    id,
                    display_text: text.clone(),
                    transcript_text: text.clone(),
                    input: UserInput::from_text(text),
                }))
                .map_err(|_| anyhow::anyhow!("Eval queued-message channel closed"))?;
        }
        drop(sender);
        agent
            .run_with_queue_control(
                UserInput::from_text(&task.prompt),
                cancellation_token.into(),
                sink.clone(),
                receiver,
            )
            .await
    };
    let mut run_result = if let Some(max_duration_ms) = budgets.max_duration_ms {
        match tokio::time::timeout(Duration::from_millis(max_duration_ms), run).await {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "Eval task exceeded the {} ms duration budget",
                max_duration_ms
            )),
        }
    } else {
        run.await
    };
    if let Some(task) = cancellation_task {
        task.abort();
    }
    let mut peer_outcome = None;
    if matches!(&run_result, Ok(AgentRunResult::Interrupted(_)))
        && let Some(peer) = &task.shared_workspace_peer
    {
        peer_outcome = Some(
            run_shared_workspace_peer(
                peer,
                task_run_id,
                &worktree_path,
                storage,
                provider_setup,
                seed,
                budgets.max_duration_ms,
            )
            .await?,
        );
    }
    if task.shared_workspace_peer.is_some() && peer_outcome.is_none() {
        anyhow::bail!(
            "Task '{}' did not reach its shared-workspace interleaving point",
            task.id
        );
    }
    if task.resume_after_interruption && matches!(&run_result, Ok(AgentRunResult::Interrupted(_))) {
        let resume = async {
            if let Some(prompt) = task.resume_prompt.as_deref() {
                agent.run(prompt, CancellationToken::new(), sink).await
            } else {
                agent
                    .run_current_context(CancellationToken::new(), sink)
                    .await
            }
        };
        run_result = if let Some(max_duration_ms) = budgets.max_duration_ms {
            match tokio::time::timeout(Duration::from_millis(max_duration_ms), resume).await {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!(
                    "Resumed eval task exceeded the {} ms duration budget",
                    max_duration_ms
                )),
            }
        } else {
            resume.await
        };
    }
    let _ = background_tasks
        .stop_all_running(BACKGROUND_TASK_SHUTDOWN_TIMEOUT)
        .await;

    let artifact_error = match &stream {
        Some(stream) => stream.finish().await.err(),
        None => None,
    };
    let artifact_valid = artifact_error.is_none();
    if let Some(error) = artifact_error {
        run_result = Err(error);
    }
    let (status, output, run_error) = match run_result {
        Ok(AgentRunResult::Completed(output)) => (TaskStatus::Completed, output, None),
        Ok(AgentRunResult::Incomplete { output, failure }) => (
            match failure.outcome {
                crate::agent::CompletionFailureOutcome::Unverified
                | crate::agent::CompletionFailureOutcome::Blocked => TaskStatus::Blocked,
                crate::agent::CompletionFailureOutcome::Failed => TaskStatus::Failed,
                crate::agent::CompletionFailureOutcome::Cancelled => TaskStatus::Interrupted,
            },
            output,
            Some(failure.detail),
        ),
        Ok(AgentRunResult::Interrupted(output)) => (TaskStatus::Interrupted, output, None),
        Ok(AgentRunResult::Waiting(reason)) => (
            TaskStatus::Error,
            String::new(),
            Some(format!("agent entered nonterminal wait state: {reason:?}")),
        ),
        Err(err) => (TaskStatus::Error, String::new(), Some(err.to_string())),
    };
    if task.lsp_condition != EvalLspCondition::Inherited {
        let evidence = serde_json::json!({
            "task": task_run_id,
            "lsp_condition": task.lsp_condition,
            "lsp_passed": lsp_evidence,
            "verification": agent.verification_runs(),
            "review": agent.self_review_runs(),
        });
        write_file(
            &run_dir.join(format!("{task_run_id}-private-evidence.json")),
            &serde_json::to_string_pretty(&evidence)?,
            "private stage evidence",
        )?;
    }
    let usage_totals = agent.usage_totals();
    let completion_guard = agent.completion_guard_trace();
    let execution_policy = agent.execution_policy_snapshot().map(str::to_owned);
    let usage = UsageReport::from_totals(usage_totals);
    let usage_turns = agent.usage_turns().to_vec();
    let repair_turns = agent
        .verification_runs()
        .iter()
        .map(|run| u64::from(run.repair_attempts))
        .sum();
    let mut budget_metrics = EvalMetricsReport::from_run(
        &usage_turns,
        provider_stats.logical_turns.load(Ordering::Relaxed),
        provider_stats.attempts.load(Ordering::Relaxed),
        started.elapsed(),
        eval_sink.max_reads_per_unchanged_path(),
        eval_sink.read_path_reports(),
        budgets.cache_warmup_turns.unwrap_or(1),
    );
    budget_metrics.bash_for_reading_percent = eval_sink.bash_for_reading_percent();
    let budget = EvalBudgetReport::evaluate(budgets, budget_metrics, usage);
    let task_effects = eval_sink.task_effects();
    let primary_changed_files = task_effects.changed_files.clone();
    let mut grader_results = grade_task(
        &task.graders,
        &worktree_path,
        &suite.base_dir,
        &output,
        &task_effects,
    )
    .await;
    if let Some(lsp_passed) = lsp_evidence {
        let review_passed = agent.self_review_runs().last().is_some_and(|review| {
            review.tool_call_id.is_some()
                && review.status == crate::self_review::SelfReviewRunStatus::Succeeded
                && review.findings == crate::self_review::SelfReviewFindingCounts::default()
                && review
                    .result
                    .as_deref()
                    .is_some_and(|result| result.trim() == "No findings.")
        });
        for (stage, passed) in [
            ("lsp-condition", lsp_passed),
            (
                "inspect",
                task_effects
                    .tool_effects
                    .contains(&EvalToolEffect::Inspection),
            ),
            ("edit", !primary_changed_files.is_empty()),
            (
                "native-verify",
                grader_results
                    .iter()
                    .any(|g| g.grader_type == "test-pass" && g.passed),
            ),
            ("independent-review", review_passed),
        ] {
            grader_results.push(GraderResult {
                grader_type: format!("qualification-{stage}"),
                passed,
                details: format!(
                    "{stage}: {}",
                    if passed {
                        "observed"
                    } else {
                        "missing or failed"
                    }
                ),
                duration_ms: 0,
            });
        }
    }
    let compactions = agent.compaction_events().len();
    // Episodes that left live context as a card marker. A later `/ctx` restore
    // flips Evicted to Restored without undoing the fact of the eviction, so
    // both statuses count.
    let episode_evictions = agent.episode_eviction_count();
    storage
        .record_session_file_changes(session_id, &primary_changed_files)
        .await?;
    storage.record_session_heartbeat(session_id, false).await?;
    if let Some(outcome) = &peer_outcome {
        storage
            .mark_session_status(outcome.session_id, SessionStatus::Completed)
            .await?;
    }
    let shared_workspace = task
        .shared_workspace_peer
        .as_ref()
        .zip(peer_outcome.as_ref())
        .map(|(peer, outcome)| {
            let expected_primary_changed_files =
                normalized_paths(&peer.expected_primary_changed_files);
            let expected_peer_changed_files = normalized_paths(&peer.expected_peer_changed_files);
            let passed = primary_changed_files == expected_primary_changed_files
                && outcome.changed_files == expected_peer_changed_files;
            SharedWorkspaceReport {
                primary_session_id: session_id.as_i64(),
                peer_session_id: outcome.session_id.as_i64(),
                primary_changed_files: primary_changed_files.clone(),
                peer_changed_files: outcome.changed_files.clone(),
                expected_primary_changed_files,
                expected_peer_changed_files,
                passed,
            }
        });
    let status_matches = status == task.expected_status;
    let error_matches = task.expected_error_contains.iter().all(|needle| {
        run_error
            .as_deref()
            .is_some_and(|error| error.contains(needle))
    });
    let passed = artifact_valid
        && status_matches
        && error_matches
        && task
            .min_compactions
            .is_none_or(|minimum| compactions >= minimum)
        && task
            .max_compactions
            .is_none_or(|maximum| compactions <= maximum)
        && task
            .min_episode_evictions
            .is_none_or(|minimum| episode_evictions >= minimum)
        && shared_workspace.as_ref().is_none_or(|report| report.passed)
        && grader_results.iter().all(|grader| grader.passed)
        && budget.passed();
    let score = ScoreReport::from_grader_results(&grader_results);
    let duration_ms = millis_u64(started.elapsed());

    if let Err(err) = storage
        .sync_usage_turns_snapshot(session_id, agent.usage_turns())
        .await
    {
        tracing::warn!(session_id = %session_id, error = %err, "failed to persist eval usage turns");
    }
    if let Err(err) = storage
        .update_session_usage_totals(session_id, &usage_totals)
        .await
    {
        tracing::warn!(session_id = %session_id, error = %err, "failed to persist eval usage");
    }
    let storage_status = if passed {
        SessionStatus::Completed
    } else {
        SessionStatus::Failed
    };
    if let Err(err) = storage
        .mark_session_status(session_id, storage_status)
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            error = %err,
            "failed to persist eval session status"
        );
    }

    Ok(TaskReport {
        id: task_run_id.to_string(),
        prompt: task.prompt.clone(),
        resume_prompt: task.resume_prompt.clone(),
        queued_messages: task.queued_messages.clone(),
        profile: task.profile,
        enable_subagents: task.enable_subagents,
        status,
        expected_status: task.expected_status,
        passed,
        score,
        output,
        run_error,
        completion_guard,
        execution_policy,
        usage,
        usage_turns,
        budget,
        cost_micros: usage.cost_micros,
        tokens_per_dollar: tokens_per_dollar(usage),
        duration_ms,
        repair_turns,
        compactions,
        min_compactions: task.min_compactions,
        max_compactions: task.max_compactions,
        episode_evictions,
        min_episode_evictions: task.min_episode_evictions,
        shared_workspace,
        changed_files: primary_changed_files,
        tool_effects: task_effects.tool_effects,
        reached_tool_effects: task_effects.reached_tool_effects,
        attempted_tool_effects: task_effects.attempted_tool_effects,
        delegated_tool_effects: task_effects.delegated_tool_effects,
        worktree_path: worktree_path.display().to_string(),
        graders: grader_results,
    })
}

fn eval_yolo_mode() -> crate::yolo::YoloMode {
    crate::yolo::YoloMode::with_level(crate::tool::ApprovalLevel::Balanced)
}

/// A loaded, validated eval suite plus the directory its fixtures resolve from.
#[derive(Debug, Clone)]
struct EvalSuite {
    path: PathBuf,
    base_dir: PathBuf,
    id: String,
    seed: u64,
    repetitions: usize,
    budgets: EvalBudgets,
    tasks: Vec<EvalTask>,
}

impl EvalSuite {
    fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read eval suite {:?}", path))?;
        let raw: SuiteFile = toml::from_str(&content)
            .with_context(|| format!("Failed to parse eval suite {:?}", path))?;
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let suite = Self {
            path: path.to_path_buf(),
            base_dir,
            id: raw.id,
            seed: raw.seed,
            repetitions: raw.repetitions,
            budgets: raw.budgets,
            tasks: raw.tasks,
        };
        suite.validate()?;
        Ok(suite)
    }

    fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            anyhow::bail!("Eval suite id is required");
        }
        if self.tasks.is_empty() {
            anyhow::bail!("Eval suite '{}' has no tasks", self.id);
        }
        if self.repetitions == 0 {
            anyhow::bail!(
                "Eval suite '{}' repetitions must be greater than zero",
                self.id
            );
        }

        let mut ids = HashSet::new();
        for task in &self.tasks {
            task.validate(&self.base_dir)?;
            if !ids.insert(task.id.clone()) {
                anyhow::bail!(
                    "Eval suite '{}' has duplicate task id '{}'",
                    self.id,
                    task.id
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuiteFile {
    id: String,
    seed: u64,
    #[serde(default = "default_eval_repetitions")]
    repetitions: usize,
    #[serde(default)]
    budgets: EvalBudgets,
    tasks: Vec<EvalTask>,
}

const fn default_eval_repetitions() -> usize {
    DEFAULT_EVAL_REPETITIONS
}

/// Prompt/tool profile used for an eval task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EvalAgentProfile {
    #[default]
    Full,
    Smol,
    Tiny,
}

/// Per-task server policy; explicit conditions ignore host command overrides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum EvalLspCondition {
    #[default]
    Inherited,
    Available,
    Unavailable,
}

impl EvalLspCondition {
    fn mock_registry() -> crate::lsp::LanguageServerRegistry {
        use crate::lsp::{LanguageServerRegistry, LanguageServerSpec};
        let specs = [
            LanguageServerSpec::rust(),
            LanguageServerSpec::typescript_javascript(),
            LanguageServerSpec::python(),
            LanguageServerSpec::go(),
        ]
        .into_iter()
        .map(|mut spec| {
            spec.command_env = None;
            spec.command = "python3".into();
            spec.args = vec![
                "-u".into(),
                "-c".into(),
                include_str!("../../eval/support/qualification_lsp.py").into(),
            ];
            spec
        })
        .collect();
        LanguageServerRegistry::new(specs)
    }

    fn registry(self, worktree: &Path) -> crate::lsp::LanguageServerRegistry {
        use crate::lsp::{LanguageServerRegistry, LanguageServerSpec};
        if self == Self::Inherited {
            return LanguageServerRegistry::builtin();
        }
        let mut specs = vec![
            LanguageServerSpec::rust(),
            LanguageServerSpec::typescript_javascript(),
            LanguageServerSpec::python(),
            LanguageServerSpec::go(),
        ];
        for spec in &mut specs {
            spec.command_env = None;
            if self == Self::Unavailable {
                // A directory cannot execute, even if every server is installed.
                spec.command = worktree.display().to_string();
                spec.args.clear();
            }
        }
        LanguageServerRegistry::new(specs)
    }
}

#[cfg(test)]
mod lsp_condition_tests {
    use super::*;

    #[test]
    fn qualification_matrix_covers_eight_cells_and_preserves_repetitions() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/suites/language_acceptance.toml");
        let mut suite = EvalSuite::load(&path).unwrap();
        suite.repetitions = 3;
        expand_qualification_matrix(&mut suite).unwrap();
        assert_eq!(suite.tasks.len(), 8);
        assert_eq!(suite.repetitions, 3);
        assert_eq!(
            suite
                .tasks
                .iter()
                .filter(|task| task.lsp_condition == EvalLspCondition::Available)
                .count(),
            4
        );
        assert_eq!(
            suite
                .tasks
                .iter()
                .filter(|task| task.lsp_condition == EvalLspCondition::Unavailable)
                .count(),
            4
        );
        assert!(expand_qualification_matrix(&mut suite).is_err());
    }

    #[tokio::test]
    async fn qualification_rejects_live_before_provider_setup() {
        let error = run(EvalCliConfig {
            suite: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("eval/suites/language_acceptance.toml"),
            qualification: true,
            mode: EvalMode::Live,
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("no provider calls were made"));
    }

    #[tokio::test]
    async fn qualification_fake_server_initializes_and_answers_query() {
        let root = tempfile::TempDir::new().unwrap();
        fs::write(root.path().join("main.py"), "value = 1\n").unwrap();
        let hub = crate::lsp::LspHub::with_registry(
            root.path().to_path_buf(),
            EvalLspCondition::mock_registry(),
        );
        assert!(
            hub.workspace_symbol_with_recheck("main.py", "", false)
                .await
                .is_ok()
        );
    }

    #[test]
    fn qualification_matrix_rejects_partial_language_selection() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/suites/language_acceptance.toml");
        let mut suite = EvalSuite::load(&path).unwrap();
        suite.tasks.pop();
        assert!(expand_qualification_matrix(&mut suite).is_err());
    }

    #[test]
    fn explicit_conditions_ignore_host_overrides_for_every_language() {
        let root = tempfile::TempDir::new().unwrap();
        for condition in [EvalLspCondition::Available, EvalLspCondition::Unavailable] {
            let registry = condition.registry(root.path());
            for path in [
                "src/lib.rs",
                "src/cart.ts",
                "src/app.js",
                "main.py",
                "main.go",
            ] {
                let spec = registry.spec_for_path(Path::new(path)).unwrap();
                assert!(spec.command_env.is_none());
                assert_eq!(
                    spec.command_with_env(|_| Some("host-server-override".into())),
                    spec.command,
                );
                if condition == EvalLspCondition::Unavailable {
                    assert_eq!(Path::new(&spec.command), root.path());
                    assert!(std::process::Command::new(&spec.command).spawn().is_err());
                }
            }
        }
    }

    #[test]
    fn legacy_tasks_keep_builtin_server_configuration() {
        assert_eq!(
            EvalLspCondition::default().registry(Path::new(".")),
            crate::lsp::LanguageServerRegistry::builtin(),
        );
    }
}

/// The answer to every approval prompt of a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EvalPermissionAnswer {
    Deny,
}

/// A prompt service that answers like the task's person would.
fn eval_interaction(answer: Option<EvalPermissionAnswer>) -> Arc<InteractionService> {
    let Some(EvalPermissionAnswer::Deny) = answer else {
        return Arc::new(InteractionService::noninteractive());
    };
    let (service, mut requests) = InteractionService::new();
    let service = Arc::new(service);
    // A strong reference here would keep the channel open forever.
    let responder = Arc::downgrade(&service);
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            let (request_id, outcome) = match request {
                InteractionRequest::SandboxEscalation { request_id, .. } => (
                    request_id,
                    InteractionOutcome::SandboxEscalation(EscalationDecision::Deny),
                ),
                InteractionRequest::Question { request_id, .. } => {
                    (request_id, InteractionOutcome::Question(None))
                }
                InteractionRequest::Permission { request_id, .. }
                | InteractionRequest::WebDomain { request_id, .. }
                | InteractionRequest::ExtensionTool { request_id, .. }
                | InteractionRequest::HookTrust { request_id, .. } => (
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::Deny),
                ),
            };
            let Some(service) = responder.upgrade() else {
                break;
            };
            if let Err(error) = service.respond(request_id, outcome).await {
                tracing::debug!(?error, "eval prompt was gone before its answer");
            }
        }
    });
    service
}

/// A single eval task: a fixture to copy, a prompt to run, and its graders.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalTask {
    id: String,
    fixture: String,
    prompt: String,
    /// Optional explicit goal, exercised through the normal agent lifecycle.
    #[serde(default)]
    goal: Option<String>,
    #[serde(default)]
    lsp_condition: EvalLspCondition,
    #[serde(default)]
    profile: EvalAgentProfile,
    #[serde(default)]
    mock: Option<MockScript>,
    #[serde(default)]
    enable_subagents: bool,
    #[serde(default)]
    subagent_mock: Option<MockScript>,
    #[serde(default)]
    graders: Vec<GraderSpec>,
    #[serde(default)]
    budgets: EvalBudgets,
    #[serde(default)]
    expected_status: TaskStatus,
    #[serde(default)]
    expected_error_contains: Vec<String>,
    #[serde(default)]
    cancel_after_ms: Option<u64>,
    #[serde(default)]
    cancel_after_provider_attempts: Option<usize>,
    #[serde(default)]
    resume_after_interruption: bool,
    /// How the person at the prompt answers. Without it nobody is there, as in
    /// a headless run.
    #[serde(default)]
    permission_answer: Option<EvalPermissionAnswer>,
    /// Optional human follow-up added when resuming an interrupted run. When
    /// absent, the existing context resumes without another user message.
    #[serde(default)]
    resume_prompt: Option<String>,
    /// Human follow-ups delivered through the in-flight composer queue. The
    /// runner enqueues them before the first provider turn so the agent merges
    /// them at the first normal tool/response boundary deterministically.
    #[serde(default)]
    queued_messages: Vec<String>,
    #[serde(default)]
    mock_context_window_tokens: Option<usize>,
    #[serde(default)]
    min_compactions: Option<usize>,
    /// Minimum episode evictions the run must record. Setting this wires the
    /// episode store for the task's agent, so the dark feature is exercised
    /// deterministically regardless of the BONSAI_EPISODES environment.
    #[serde(default)]
    min_episode_evictions: Option<usize>,
    /// Disable task episodes so a scenario specifically measures pressure
    /// compaction rather than episode eviction.
    #[serde(default)]
    disable_episodes: bool,
    /// Ceiling on pressure compactions — `0` asserts that relevance-driven
    /// episode eviction alone kept the prompt healthy.
    #[serde(default)]
    max_compactions: Option<usize>,
    #[serde(default)]
    shared_workspace_peer: Option<SharedWorkspacePeer>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedWorkspacePeer {
    prompt: String,
    mock: MockScript,
    #[serde(default)]
    expected_primary_changed_files: Vec<String>,
    #[serde(default)]
    expected_peer_changed_files: Vec<String>,
}

impl EvalTask {
    fn validate(&self, suite_base_dir: &Path) -> Result<()> {
        validate_id(&self.id)?;
        if self
            .goal
            .as_ref()
            .is_some_and(|goal| goal.trim().is_empty())
        {
            anyhow::bail!("Task '{}' goal must not be empty", self.id);
        }
        if self.subagent_mock.is_some() && !self.enable_subagents {
            anyhow::bail!("Task '{}' subagent_mock requires enable_subagents", self.id);
        }
        if self.enable_subagents && self.profile != EvalAgentProfile::Full {
            anyhow::bail!("Task '{}' subagents require the full profile", self.id);
        }
        if self.enable_subagents && self.lsp_condition != EvalLspCondition::Inherited {
            anyhow::bail!(
                "Task '{}' cannot combine subagents with LSP qualification",
                self.id
            );
        }
        if self.lsp_condition != EvalLspCondition::Inherited && self.shared_workspace_peer.is_some()
        {
            anyhow::bail!(
                "Task '{}' cannot combine explicit LSP conditions with shared-workspace peers",
                self.id
            );
        }
        if self.prompt.trim().is_empty() {
            anyhow::bail!("Task '{}' prompt is required", self.id);
        }
        let fixture = SafeRelativePath::parse(&self.fixture, "fixture")?.join(suite_base_dir);
        if !fixture.is_dir() {
            anyhow::bail!(
                "Task '{}' fixture directory does not exist: {}",
                self.id,
                fixture.display()
            );
        }
        if let Some(mock) = &self.mock {
            mock.validate(&self.id, &fixture)?;
        }
        if let Some(mock) = &self.subagent_mock {
            mock.validate(&self.id, &fixture)?;
        }
        if self.expected_status == TaskStatus::Completed && self.graders.is_empty() {
            anyhow::bail!("Task '{}' must define at least one grader", self.id);
        }
        if !self.expected_error_contains.is_empty() && self.expected_status != TaskStatus::Error {
            anyhow::bail!(
                "Task '{}' declares expected_error_contains but does not expect error status",
                self.id
            );
        }
        if self.cancel_after_ms == Some(0) {
            anyhow::bail!(
                "Task '{}' cancel_after_ms must be greater than zero",
                self.id
            );
        }
        if self.cancel_after_provider_attempts == Some(0) {
            anyhow::bail!(
                "Task '{}' cancel_after_provider_attempts must be greater than zero",
                self.id
            );
        }
        if self.cancel_after_ms.is_some() && self.cancel_after_provider_attempts.is_some() {
            anyhow::bail!(
                "Task '{}' cannot combine delay-based and provider-attempt cancellation",
                self.id
            );
        }
        if self.resume_after_interruption
            && self.cancel_after_ms.is_none()
            && self.cancel_after_provider_attempts.is_none()
        {
            anyhow::bail!(
                "Task '{}' resume_after_interruption requires a cancellation trigger",
                self.id
            );
        }
        if let Some(prompt) = self.resume_prompt.as_deref() {
            if !self.resume_after_interruption {
                anyhow::bail!(
                    "Task '{}' resume_prompt requires resume_after_interruption",
                    self.id
                );
            }
            if prompt.trim().is_empty() {
                anyhow::bail!("Task '{}' resume_prompt must not be blank", self.id);
            }
        }
        if self
            .queued_messages
            .iter()
            .any(|message| message.trim().is_empty())
        {
            anyhow::bail!("Task '{}' queued_messages must not contain blanks", self.id);
        }
        if self.queued_messages.is_empty()
            && self
                .graders
                .iter()
                .any(|grader| matches!(grader, GraderSpec::VisibleBeforeEffect { .. }))
        {
            anyhow::bail!(
                "Task '{}' visible-before-effect requires queued_messages",
                self.id
            );
        }
        if self.mock_context_window_tokens == Some(0) {
            anyhow::bail!(
                "Task '{}' mock_context_window_tokens must be greater than zero",
                self.id
            );
        }
        if self.min_compactions == Some(0) {
            anyhow::bail!(
                "Task '{}' min_compactions must be greater than zero",
                self.id
            );
        }
        if self.min_episode_evictions == Some(0) {
            anyhow::bail!(
                "Task '{}' min_episode_evictions must be greater than zero",
                self.id
            );
        }
        if self.disable_episodes && self.min_episode_evictions.is_some() {
            anyhow::bail!(
                "Task '{}' cannot disable episodes and require episode evictions",
                self.id
            );
        }
        if let (Some(min), Some(max)) = (self.min_compactions, self.max_compactions)
            && min > max
        {
            anyhow::bail!("Task '{}' min_compactions exceeds max_compactions", self.id);
        }
        if let Some(peer) = &self.shared_workspace_peer {
            if !self.resume_after_interruption {
                anyhow::bail!(
                    "Task '{}' shared_workspace_peer requires resume_after_interruption",
                    self.id
                );
            }
            if self.cancel_after_provider_attempts.is_none() || self.cancel_after_ms.is_some() {
                anyhow::bail!(
                    "Task '{}' shared_workspace_peer requires provider-attempt cancellation",
                    self.id
                );
            }
            if self
                .mock
                .as_ref()
                .and_then(|mock| mock.wait_for_cancellation_after_tool_turns)
                .is_none()
            {
                anyhow::bail!(
                    "Task '{}' shared_workspace_peer requires a scripted interleaving point",
                    self.id
                );
            }
            if peer.prompt.trim().is_empty() {
                anyhow::bail!(
                    "Task '{}' shared workspace peer prompt is required",
                    self.id
                );
            }
            peer.mock.validate(&format!("{}-peer", self.id), &fixture)?;
            for path in peer
                .expected_primary_changed_files
                .iter()
                .chain(&peer.expected_peer_changed_files)
            {
                SafeRelativePath::parse(path, "shared workspace changed file")
                    .with_context(|| format!("Invalid changed file in task '{}'", self.id))?;
            }
        }
        for grader in &self.graders {
            grader.validate(suite_base_dir, &self.id)?;
        }
        Ok(())
    }
}

/// A scripted sequence of reads, writes, and a final response for a mock task.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MockScript {
    #[serde(default)]
    pub(crate) read: Vec<String>,
    #[serde(default)]
    pub(crate) write: Vec<MockWrite>,
    #[serde(default = "default_final_response")]
    pub(crate) final_response: String,
    /// Number of leading provider calls that fail with a transient, retryable
    /// stream error before the scripted reads/writes/response begin — exercises
    /// the agent's retry path (`chat_stream_with_retry`) end to end. Must be
    /// `<= MAX_PROVIDER_RETRIES` for the task to recover.
    #[serde(default)]
    pub(crate) transient_errors: usize,
    /// Number of leading successful calls that end with an empty length-
    /// truncated response before the normal script begins.
    #[serde(default)]
    pub(crate) truncated_responses: usize,
    /// Optional invariant checked on every provider call after prompt shaping.
    #[serde(default)]
    pub(crate) expected_user_message_count: Option<usize>,
    /// Text that must never appear in a provider-shaped request.
    #[serde(default)]
    pub(crate) forbidden_request_substrings: Vec<String>,
    /// Text that must appear in the final ordinary provider request.
    #[serde(default)]
    pub(crate) final_request_contains: Vec<String>,
    /// Text that must NOT appear in the final ordinary provider request — the
    /// complement of `final_request_contains`. Unlike
    /// `forbidden_request_substrings` (every request), this permits the text
    /// before the final request (e.g. bulk that an episode eviction removes).
    #[serde(default)]
    pub(crate) final_request_forbidden_substrings: Vec<String>,
    /// Raw tool-call batches for failure and batching scenarios. Mutually
    /// exclusive with the legacy `read`/`write` shorthand.
    #[serde(default)]
    pub(crate) tool_turns: Vec<MockToolTurn>,
    /// Extract tagged fixture evidence instead of using a scripted answer.
    #[serde(default)]
    pub(crate) evidence: Option<MockEvidence>,
    /// Synthetic assistant text added to every scripted tool turn to create
    /// deterministic context pressure without a large fixture artifact.
    #[serde(default)]
    pub(crate) tool_turn_content_chars: usize,
    /// Report cache reads from the byte-stable prefix shared with the previous
    /// ordinary request.
    #[serde(default)]
    pub(crate) simulate_prompt_cache: bool,
    /// Hold the provider call until the task cancellation token fires.
    #[serde(default)]
    pub(crate) wait_for_cancellation: bool,
    /// Pause once before emitting tool turn N, allowing the runner to interleave
    /// a peer session before resuming this exact agent context.
    #[serde(default)]
    pub(crate) wait_for_cancellation_after_tool_turns: Option<usize>,
}

impl MockScript {
    fn validate(&self, task_id: &str, fixture: &Path) -> Result<()> {
        if !self.tool_turns.is_empty() && (!self.read.is_empty() || !self.write.is_empty()) {
            anyhow::bail!(
                "Task '{task_id}' mock script cannot mix tool_turns with read/write shorthand"
            );
        }
        if self.wait_for_cancellation
            && (!self.read.is_empty() || !self.write.is_empty() || !self.tool_turns.is_empty())
        {
            anyhow::bail!(
                "Task '{task_id}' cancellation script cannot also emit scripted tool calls"
            );
        }
        if self.wait_for_cancellation && self.wait_for_cancellation_after_tool_turns.is_some() {
            anyhow::bail!("Task '{task_id}' mock script cannot combine both cancellation waits");
        }
        if self
            .wait_for_cancellation_after_tool_turns
            .is_some_and(|step| step > self.tool_turns.len())
        {
            anyhow::bail!("Task '{task_id}' cancellation wait is beyond its scripted tool turns");
        }
        for path in &self.read {
            let read_path = SafeRelativePath::parse(path, "mock read path")
                .with_context(|| format!("Invalid mock read path in task '{task_id}'"))?
                .join(fixture);
            if !read_path.exists() {
                anyhow::bail!(
                    "Task '{}' mock read path does not exist in fixture: {}",
                    task_id,
                    path
                );
            }
        }
        for write in &self.write {
            SafeRelativePath::parse(&write.path, "mock write path")
                .with_context(|| format!("Invalid mock write path in task '{task_id}'"))?;
        }
        for (turn_index, turn) in self.tool_turns.iter().enumerate() {
            if turn.calls.is_empty() {
                anyhow::bail!("Task '{task_id}' mock tool turn {turn_index} has no calls");
            }
            let mut ids = HashSet::new();
            for (call_index, call) in turn.calls.iter().enumerate() {
                if call.name.trim().is_empty() {
                    anyhow::bail!(
                        "Task '{task_id}' mock tool turn {turn_index} call {call_index} has no name"
                    );
                }
                if let Some(id) = call.id.as_deref()
                    && (!ids.insert(id) || id.trim().is_empty())
                {
                    anyhow::bail!(
                        "Task '{task_id}' mock tool turn {turn_index} has an empty or duplicate call id '{id}'"
                    );
                }
            }
        }
        if self
            .forbidden_request_substrings
            .iter()
            .any(|text| text.is_empty())
        {
            anyhow::bail!("Task '{task_id}' mock forbidden request text cannot be empty");
        }
        if self
            .final_request_contains
            .iter()
            .any(|text| text.is_empty())
        {
            anyhow::bail!("Task '{task_id}' mock required final request text cannot be empty");
        }
        if self
            .final_request_forbidden_substrings
            .iter()
            .any(|text| text.is_empty())
        {
            anyhow::bail!("Task '{task_id}' mock forbidden final request text cannot be empty");
        }
        if self.read.is_empty()
            && self.write.is_empty()
            && self.tool_turns.is_empty()
            && self.final_response.trim().is_empty()
            && !self.wait_for_cancellation
        {
            anyhow::bail!("Task '{task_id}' mock script has no actions or final response");
        }
        Ok(())
    }
}

struct CountingProvider {
    inner: Box<dyn Provider>,
    stats: Arc<EvalProviderStats>,
    max_attempts: Option<usize>,
}

impl CountingProvider {
    fn new(
        inner: Box<dyn Provider>,
        stats: Arc<EvalProviderStats>,
        max_attempts: Option<usize>,
    ) -> Self {
        Self {
            inner,
            stats,
            max_attempts,
        }
    }

    fn record_attempt(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
    ) -> Result<()> {
        let attempts = self.stats.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        self.stats.attempt_notify.notify_waiters();
        if self
            .max_attempts
            .is_some_and(|max_attempts| attempts > max_attempts)
        {
            anyhow::bail!(
                "Eval provider-attempt budget exceeded: attempt {attempts} is above the maximum {}",
                self.max_attempts.unwrap_or_default()
            );
        }
        let signature = serde_json::to_string(&(messages, tools)).unwrap_or_default();
        let mut previous = self
            .stats
            .previous_request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if previous.as_deref() != Some(signature.as_str()) {
            self.stats.logical_turns.fetch_add(1, Ordering::Relaxed);
            *previous = Some(signature);
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct EvalProviderStats {
    attempts: AtomicUsize,
    logical_turns: AtomicUsize,
    previous_request: StdMutex<Option<String>>,
    attempt_notify: Notify,
}

impl EvalProviderStats {
    async fn wait_for_attempt(&self, target: usize) {
        loop {
            let notified = self.attempt_notify.notified();
            if self.attempts.load(Ordering::Acquire) >= target {
                return;
            }
            notified.await;
        }
    }
}

#[async_trait]
impl Provider for CountingProvider {
    fn eval_stream_preparation(
        &self,
    ) -> Result<Option<crate::provider::opencode::PortableChatPreparation>> {
        self.inner.eval_stream_preparation()
    }
    fn prepare_request_for_estimation(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
    ) -> crate::provider::ProviderResult<crate::provider::PreparedProviderRequest> {
        self.inner
            .prepare_request_for_estimation(messages, tools, options, context)
    }
    fn reasoning_for_request(
        &self,
        messages: &[ChatCompletionRequestMessage],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
    ) -> crate::provider::ProviderResult<ReasoningSelection> {
        self.inner.reasoning_for_request(messages, options, context)
    }
    fn set_tool_call_identity_store(&mut self, store: crate::provider::ToolCallIdentityStore) {
        self.inner.set_tool_call_identity_store(store);
    }

    fn set_native_replay_store(&mut self, store: crate::provider::NativeReplayStore) {
        self.inner.set_native_replay_store(store);
    }

    fn set_conversation_cache_key(&mut self, key: &str) {
        self.inner.set_conversation_cache_key(key);
    }

    fn requires_single_tool_call(&self) -> bool {
        self.inner.requires_single_tool_call()
    }

    fn project_state_cache_strategy(&self) -> crate::provider::ProjectStateCacheStrategy {
        self.inner.project_state_cache_strategy()
    }

    fn reasoning(&self) -> ReasoningSelection {
        self.inner.reasoning()
    }

    fn reasoning_escalation(&self) -> Option<ReasoningSelection> {
        self.inner.reasoning_escalation()
    }

    fn take_last_request_diagnostics(&self) -> Option<ProviderRequestDiagnostics> {
        self.inner.take_last_request_diagnostics()
    }

    async fn chat_stream_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.record_attempt(messages, tools)
            .map_err(|error| crate::provider::ProviderFailure::configuration(error.to_string()))?;
        self.inner
            .chat_stream_with_context(messages, tools, options, context, cancellation_token, sink)
            .await
    }
}

/// Silent eval sink that records tool-call shapes for efficiency budgets.
#[derive(Debug, Default)]
struct EvalSink {
    state: StdMutex<EvalSinkState>,
}

#[derive(Debug, Default)]
struct EvalSinkState {
    pending: HashMap<String, EvalToolAction>,
    pending_effects: HashMap<String, EvalToolEffect>,
    spawned_commands: HashSet<String>,
    observed_tool_effects: HashSet<EvalToolEffect>,
    delegated_tool_effects: HashSet<EvalToolEffect>,
    reached_tool_effects: HashSet<EvalToolEffect>,
    attempted_tool_effects: HashSet<EvalToolEffect>,
    read_calls: HashMap<String, EvalReadCall>,
    path_generations: HashMap<String, usize>,
    global_generation: usize,
    visible_events: Vec<EvalVisibleEvent>,
    attempt_event_floor: usize,
    capture_visible: bool,
    inspections_started: usize,
    bash_inspections_started: usize,
}

#[derive(Debug)]
enum EvalToolAction {
    Mutate(String),
    GlobalMutate,
}

#[derive(Debug)]
struct EvalReadCall {
    path: String,
    arguments: String,
    path_generation: usize,
    global_generation: usize,
    outcome: EvalReadOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvalReadOutcome {
    Pending,
    Executed,
    Reused,
    Rejected,
    Failed,
}

impl EvalSink {
    fn bash_for_reading_percent(&self) -> Option<usize> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .bash_inspections_started
            .saturating_mul(100)
            .checked_div(state.inspections_started)
    }

    fn set_capture_visible(&self, enabled: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.capture_visible = enabled;
    }

    fn task_effects(&self) -> EvalTaskEffects {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut changed_files = state.path_generations.keys().cloned().collect::<Vec<_>>();
        changed_files.sort();
        let mut tool_effects = state
            .observed_tool_effects
            .iter()
            .copied()
            .collect::<Vec<_>>();
        tool_effects.sort();
        let mut reached_tool_effects = state
            .reached_tool_effects
            .iter()
            .copied()
            .collect::<Vec<_>>();
        reached_tool_effects.sort();
        let mut attempted_tool_effects = state
            .attempted_tool_effects
            .iter()
            .copied()
            .collect::<Vec<_>>();
        attempted_tool_effects.sort();
        let mut delegated_tool_effects = state
            .delegated_tool_effects
            .iter()
            .copied()
            .collect::<Vec<_>>();
        delegated_tool_effects.sort();
        EvalTaskEffects {
            changed_files,
            tool_effects,
            reached_tool_effects,
            attempted_tool_effects,
            delegated_tool_effects,
            visible_events: state.visible_events.clone(),
        }
    }

    fn changed_paths(&self) -> Vec<String> {
        self.task_effects().changed_files
    }

    fn max_reads_per_unchanged_path(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut counts = HashMap::<(&str, usize, usize), usize>::new();
        for call in state
            .read_calls
            .values()
            .filter(|call| call.outcome == EvalReadOutcome::Executed)
        {
            *counts
                .entry((
                    call.path.as_str(),
                    call.path_generation,
                    call.global_generation,
                ))
                .or_default() += 1;
        }
        counts.values().copied().max().unwrap_or(0)
    }

    fn read_path_reports(&self) -> Vec<EvalReadPathReport> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut reports = HashMap::<&str, EvalReadPathReport>::new();
        for call in state.read_calls.values() {
            let report = reports
                .entry(call.path.as_str())
                .or_insert_with(|| EvalReadPathReport {
                    path: call.path.clone(),
                    attempts: 0,
                    executed: 0,
                    reused: 0,
                    rejected: 0,
                    failed: 0,
                    arguments: Vec::new(),
                });
            report.attempts += 1;
            report.arguments.push(call.arguments.clone());
            match call.outcome {
                EvalReadOutcome::Pending | EvalReadOutcome::Failed => report.failed += 1,
                EvalReadOutcome::Executed => report.executed += 1,
                EvalReadOutcome::Reused => report.reused += 1,
                EvalReadOutcome::Rejected => report.rejected += 1,
            }
        }
        let mut reports = reports.into_values().collect::<Vec<_>>();
        reports.sort_by(|left, right| left.path.cmp(&right.path));
        reports
    }

    fn finish_tool(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        diff_paths: &[String],
        reached: bool,
        effect_hint: Option<EvalToolEffect>,
    ) {
        let success = status.is_success();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let spawned = state.spawned_commands.remove(id);
        let pending_effect = if status == crate::output::ToolExecutionStatus::Started {
            state.pending_effects.get(id).copied()
        } else {
            state.pending_effects.remove(id)
        };
        let effect = effect_hint.or(pending_effect);
        if effect_hint == Some(EvalToolEffect::Inspection)
            && pending_effect == Some(EvalToolEffect::CommandExecution)
        {
            state.pending.remove(id);
        }
        if let Some(effect) = effect {
            if success {
                state.observed_tool_effects.insert(effect);
            }
            if reached || (spawned && effect == EvalToolEffect::CommandExecution) {
                state.reached_tool_effects.insert(effect);
            }
        }
        if effect_hint != Some(EvalToolEffect::CommandExecution)
            && let Some(call) = state.read_calls.get_mut(id)
        {
            call.outcome = if result.starts_with(crate::agent::REUSED_READ_MARKER)
                || result.starts_with(crate::agent::REUSED_INSPECTION_MARKER)
            {
                EvalReadOutcome::Reused
            } else if result.starts_with("Error: this exact read was already answered")
                || result.starts_with("Error: repeated unchanged inspection blocked")
            {
                EvalReadOutcome::Rejected
            } else if success {
                EvalReadOutcome::Executed
            } else {
                EvalReadOutcome::Failed
            };
            return;
        }
        let Some(action) = state.pending.remove(id) else {
            if success {
                record_changed_paths(&mut state, diff_paths);
            }
            return;
        };
        if !success {
            if reached && !spawned && matches!(action, EvalToolAction::GlobalMutate) {
                state.global_generation = state.global_generation.saturating_add(1);
            }
            return;
        }
        match action {
            EvalToolAction::Mutate(path) if diff_paths.is_empty() => {
                record_changed_paths(&mut state, &[path]);
            }
            EvalToolAction::Mutate(_) => record_changed_paths(&mut state, diff_paths),
            EvalToolAction::GlobalMutate => {
                if !spawned {
                    state.global_generation = state.global_generation.saturating_add(1);
                }
                record_changed_paths(&mut state, diff_paths);
            }
        }
    }
}

fn record_changed_paths(state: &mut EvalSinkState, paths: &[String]) {
    for path in paths {
        let generation = state.path_generations.entry(path.clone()).or_default();
        *generation = generation.saturating_add(1);
    }
}

impl OutputSink for EvalSink {
    fn wants_context_updates(&self) -> bool {
        false
    }

    fn attempt_started(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.capture_visible {
            return;
        }
        state.attempt_event_floor = state.visible_events.len();
        state.visible_events.push(EvalVisibleEvent::Boundary);
    }

    fn attempt_discarded(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.capture_visible {
            return;
        }
        let floor = state.attempt_event_floor;
        let mut index = 0usize;
        state.visible_events.retain(|event| {
            let keep = index < floor
                || !matches!(
                    event,
                    EvalVisibleEvent::Assistant(_) | EvalVisibleEvent::Boundary
                );
            index += 1;
            keep
        });
    }

    fn assistant_delta(&self, text: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.capture_visible
            || !state
                .visible_events
                .iter()
                .any(|event| matches!(event, EvalVisibleEvent::Steering))
        {
            return;
        }
        if !matches!(
            state.visible_events.last(),
            Some(EvalVisibleEvent::Assistant(_))
        ) {
            state
                .visible_events
                .push(EvalVisibleEvent::Assistant(String::new()));
        }
        if let Some(EvalVisibleEvent::Assistant(current)) = state.visible_events.last_mut() {
            const MAX_VISIBLE_BYTES: usize = 65_536;
            let mut remaining = MAX_VISIBLE_BYTES.saturating_sub(current.len());
            for character in text.chars() {
                if character.len_utf8() > remaining {
                    break;
                }
                current.push(character);
                remaining -= character.len_utf8();
            }
        }
    }

    fn assistant_done(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.capture_visible {
            return;
        }
        state.visible_events.push(EvalVisibleEvent::Boundary);
    }

    fn queued_user_message_sent(&self, _id: u64, _text: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.capture_visible {
            return;
        }
        state.visible_events.push(EvalVisibleEvent::Steering);
    }

    fn delegated_tool_phase(&self, name: &str, phase: crate::output::DelegatedToolPhase) {
        use crate::output::DelegatedToolPhase;
        let effect = EvalToolEffect::for_tool_name(name);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.attempted_tool_effects.insert(effect);
        if matches!(
            phase,
            DelegatedToolPhase::Reached | DelegatedToolPhase::Succeeded
        ) {
            state.reached_tool_effects.insert(effect);
        }
        if phase == DelegatedToolPhase::Succeeded {
            state.observed_tool_effects.insert(effect);
            state.delegated_tool_effects.insert(effect);
        }
    }

    fn command_spawned(&self, id: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.spawned_commands.insert(id.to_string()) {
            state.global_generation = state.global_generation.saturating_add(1);
        }
        state
            .attempted_tool_effects
            .insert(EvalToolEffect::CommandExecution);
        state
            .reached_tool_effects
            .insert(EvalToolEffect::CommandExecution);
    }

    fn tool_result(&self, id: &str, result: crate::protocol::ToolResult) {
        let command_result = matches!(
            &result.content,
            crate::protocol::ToolResultContent::Command { .. }
        );
        let reached = result.status.is_success()
            || result.status == crate::output::ToolExecutionStatus::Started
            || (result.status.is_failure() && command_result);
        let paths = result
            .diff()
            .map(|diff| {
                diff.files()
                    .map(|file| file.path.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let hint = if command_result && result.status != crate::output::ToolExecutionStatus::Skipped
        {
            Some(EvalToolEffect::CommandExecution)
        } else if result.preview.starts_with("[Routed to read]")
            || result.preview.starts_with("[Routed to grep]")
        {
            Some(EvalToolEffect::Inspection)
        } else {
            None
        };
        self.finish_tool(id, &result.preview, result.status, &paths, reached, hint);
    }

    fn tool_calls_started(&self, calls: &[ToolCallStart]) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for call in calls {
            let effect = EvalToolEffect::for_tool_name(&call.name);
            if state.capture_visible {
                state
                    .visible_events
                    .push(EvalVisibleEvent::ToolAttempt(effect));
            }
            state.attempted_tool_effects.insert(effect);
            state.pending_effects.insert(call.id.clone(), effect);
            let arguments = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
            if call.name == "bash"
                && arguments
                    .as_ref()
                    .and_then(|value| value.get("command"))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(crate::tool::is_shell_inspection)
            {
                state.bash_inspections_started += 1;
                state.inspections_started += 1;
            } else if matches!(
                call.name.as_str(),
                "read" | "read_region" | "read_symbol" | "grep" | "glob" | "symbol_search"
            ) {
                state.inspections_started += 1;
            }
            let path = arguments
                .as_ref()
                .and_then(|value| value.get("path"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            match call.name.as_str() {
                "read" | "read_region" | "read_symbol" => {
                    if let Some(path) = path {
                        let path_generation = state
                            .path_generations
                            .get(&path)
                            .copied()
                            .unwrap_or_default();
                        let global_generation = state.global_generation;
                        state.read_calls.insert(
                            call.id.clone(),
                            EvalReadCall {
                                path,
                                arguments: call.arguments.clone(),
                                path_generation,
                                global_generation,
                                outcome: EvalReadOutcome::Pending,
                            },
                        );
                    }
                }
                "write" | "edit" => {
                    if let Some(path) = path {
                        state
                            .pending
                            .insert(call.id.clone(), EvalToolAction::Mutate(path));
                    }
                }
                "bash" => {
                    state
                        .pending
                        .insert(call.id.clone(), EvalToolAction::GlobalMutate);
                }
                _ if effect == EvalToolEffect::WorkspaceMutation => {
                    state
                        .pending
                        .insert(call.id.clone(), EvalToolAction::GlobalMutate);
                }
                _ => {}
            }
        }
    }

    fn tool_finished(&self, id: &str, result: &str, status: crate::output::ToolExecutionStatus) {
        self.finish_tool(id, result, status, &[], status.is_success(), None);
    }

    fn tool_finished_with_diff(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        diff: crate::diff::FileDiff,
    ) {
        let paths = diff
            .files()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        self.finish_tool(id, result, status, &paths, status.is_success(), None);
    }

    fn workspace_changed(&self, paths: &[String], _intent: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !paths.is_empty() {
            state
                .observed_tool_effects
                .insert(EvalToolEffect::WorkspaceMutation);
            state
                .reached_tool_effects
                .insert(EvalToolEffect::WorkspaceMutation);
        }
        record_changed_paths(&mut state, paths);
    }
}

fn run_id(mode: EvalMode, seed: u64) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    format!("{millis}-{mode}-{seed}")
}

fn normalized_paths(paths: &[String]) -> Vec<String> {
    let mut normalized = paths.to_vec();
    normalized.sort();
    normalized.dedup();
    normalized
}

/// Convert a [`Duration`] to whole milliseconds, saturating at [`u64::MAX`].
pub(crate) fn millis_u64(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streaming_entry_points_forward_one_attempt_with_request_state() {
        use crate::provider::{ProviderRequestContext, ProviderRequestOptions, ProviderResult};
        #[derive(Default)]
        struct Recorder(Arc<StdMutex<Vec<(ProviderRequestOptions, ProviderRequestContext, bool)>>>);
        #[async_trait]
        impl Provider for Recorder {
            async fn chat_stream_with_context(
                &self,
                _: &[ChatCompletionRequestMessage],
                _: &[ChatCompletionTool],
                options: ProviderRequestOptions,
                context: &ProviderRequestContext,
                token: CancellationToken,
                _: SharedSink,
            ) -> ProviderResult<StreamedResponse> {
                self.0
                    .lock()
                    .unwrap()
                    .push((options, context.clone(), token.is_cancelled()));
                Ok(StreamedResponse::interrupted())
            }
        }

        let inner = Recorder::default();
        let calls = inner.0.clone();
        let stats = Arc::new(EvalProviderStats::default());
        let provider = CountingProvider::new(Box::new(inner), stats.clone(), Some(4));
        let sink: SharedSink = Arc::new(crate::provider::test_utils::RecordingSink::default());
        let token = CancellationToken::new();
        let options = ProviderRequestOptions::with_reasoning(ReasoningSelection::Max);
        let context = ProviderRequestContext {
            assistant_response_ids: Some(vec![]),
            response_id: Some(Default::default()),
        };
        provider
            .chat_stream(&[], &[], token.clone(), sink.clone())
            .await
            .unwrap();
        provider
            .chat_stream_with_context(
                &[],
                &[],
                Default::default(),
                &Default::default(),
                token.clone(),
                sink.clone(),
            )
            .await
            .unwrap();
        provider
            .chat_stream_with_options(&[], &[], options, token.clone(), sink.clone())
            .await
            .unwrap();
        token.cancel();
        let response = provider
            .chat_stream_with_context(&[], &[], options, &context, token, sink)
            .await
            .unwrap();
        assert!(response.is_interrupted());
        assert_eq!(stats.attempts.load(Ordering::Acquire), 4);
        assert_eq!(stats.logical_turns.load(Ordering::Acquire), 1);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                (Default::default(), Default::default(), false),
                (Default::default(), Default::default(), false),
                (options, Default::default(), false),
                (options, context, true),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn tasklog_checker_reaches_project_guard_under_dash() {
        let fixture = tempfile::tempdir().unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("eval/suites/fixtures/task_todo/check_task_todo.sh");
        let result = std::process::Command::new("dash")
            .arg(script)
            .current_dir(fixture.path())
            .output();
        let output = match result {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("failed to launch dash: {error}"),
        };
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("FAIL: run from the generated tasklog Rust project root")
        );
    }

    #[test]
    fn eval_context_window_override_is_guarded() {
        assert_eq!(parse_eval_context_window_tokens("32768").unwrap(), 32_768);
        assert!(parse_eval_context_window_tokens("32767").is_err());
        assert!(parse_eval_context_window_tokens("large").is_err());
    }

    #[test]
    fn evals_auto_approve_routine_development_commands_without_dropping_guardrails() {
        let mode = eval_yolo_mode();

        assert_eq!(mode.level(), crate::tool::ApprovalLevel::Balanced);
        assert!(!mode.is_enabled());
        assert!(mode.level().is_confined());
        assert!(mode.level().requires_read_before_write());
        assert!(mode.level().auto_approves(crate::tool::RiskTier::Medium));
        assert!(mode.level().enforces_floor());
    }

    #[test]
    fn eval_reasoning_override_uses_resolved_model_capabilities() {
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let metadata = crate::provider::metadata_for("opencode").unwrap();
        let mut session = SessionStore::default();
        session.ensure_provider("opencode");

        assert_eq!(
            apply_eval_reasoning_override(
                &mut session,
                &catalog,
                metadata,
                "opencode",
                "opencode/glm-5.2",
                ReasoningSelection::Max,
            ),
            ReasoningSelection::Max
        );
        assert_eq!(
            session.session("opencode").reasoning,
            ReasoningSelection::Max
        );
        assert_eq!(
            apply_eval_reasoning_override(
                &mut session,
                &catalog,
                metadata,
                "opencode",
                "opencode/qwen3.8-max",
                ReasoningSelection::Max,
            ),
            ReasoningSelection::Default
        );
    }

    fn tool_start(id: &str, name: &str, path: &str) -> ToolCallStart {
        ToolCallStart::new(id, name, serde_json::json!({ "path": path }).to_string())
    }

    #[test]
    fn visible_eval_events_discard_failed_attempt_text() {
        let sink = EvalSink::default();
        sink.set_capture_visible(true);
        sink.queued_user_message_sent(1, "status request");
        sink.attempt_started();
        sink.assistant_delta("discarded status");
        sink.attempt_discarded();
        sink.attempt_started();
        sink.assistant_delta("visible ");
        sink.assistant_delta("status");
        sink.assistant_done();
        sink.tool_calls_started(&[tool_start("write-1", "write", "README.md")]);
        let events = sink.task_effects().visible_events;
        assert!(!events.iter().any(
            |event| matches!(event, EvalVisibleEvent::Assistant(text) if text.contains("discarded"))
        ));
        assert!(events.iter().any(
            |event| matches!(event, EvalVisibleEvent::Assistant(text) if text == "visible status")
        ));
        assert!(events.contains(&EvalVisibleEvent::ToolAttempt(
            EvalToolEffect::WorkspaceMutation
        )));
    }

    #[test]
    fn eval_measures_shell_selection_for_file_inspection() {
        let sink = EvalSink::default();
        sink.tool_calls_started(&[
            ToolCallStart::new("shell-read", "bash", r#"{"command":"cat README.md"}"#),
            ToolCallStart::new("native-read", "read", r#"{"path":"README.md"}"#),
            ToolCallStart::new("build", "bash", r#"{"command":"cargo build"}"#),
        ]);
        assert_eq!(sink.bash_for_reading_percent(), Some(50));
    }

    #[tokio::test]
    async fn git_inspection_records_the_spawned_command() {
        use crate::tool::Tool;

        let fixture = crate::tool::test_utils::TestFixture::new();
        let init = std::process::Command::new("git")
            .arg("init")
            .current_dir(&fixture.project_root)
            .output()
            .unwrap();
        assert!(init.status.success());
        let sink = Arc::new(EvalSink::default());
        sink.tool_calls_started(&[ToolCallStart::new("git-1", "git", r#"{"op":"status"}"#)]);
        let context = crate::tool::ToolExecutionContext::new("git-1".into(), sink.clone());
        let result = crate::tool::git::GitTool::new(fixture.project_root.clone())
            .execute_with_context(serde_json::json!({"op": "status"}), context)
            .await
            .unwrap();
        sink.tool_finished(
            "git-1",
            result.rendered_summary(),
            crate::output::ToolExecutionStatus::Succeeded,
        );

        let effects = sink.task_effects();
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
    }

    #[tokio::test]
    async fn project_info_records_git_spawn_even_outside_a_repository() {
        use crate::tool::Tool;

        let fixture = crate::tool::test_utils::TestFixture::new();
        let sink = Arc::new(EvalSink::default());
        sink.tool_calls_started(&[ToolCallStart::new("info-1", "project_info", "{}")]);
        let context = crate::tool::ToolExecutionContext::new("info-1".into(), sink.clone());
        let runtime = Arc::new(crate::tool::ProjectInfoRuntime::isolated(None));
        let result = crate::tool::ProjectInfoTool::new(fixture.project_root.clone(), runtime)
            .execute_with_context(serde_json::json!({}), context)
            .await
            .unwrap();
        sink.tool_finished(
            "info-1",
            result.rendered_summary(),
            crate::output::ToolExecutionStatus::Succeeded,
        );
        let effects = sink.task_effects();
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
    }

    #[tokio::test]
    async fn restricted_project_info_does_not_record_a_command() {
        use crate::tool::Tool;

        let fixture = crate::tool::test_utils::TestFixture::new();
        let sink = Arc::new(EvalSink::default());
        sink.tool_calls_started(&[ToolCallStart::new("info-1", "project_info", "{}")]);
        let context = crate::tool::ToolExecutionContext::new("info-1".into(), sink.clone());
        let runtime = Arc::new(crate::tool::ProjectInfoRuntime::restricted(None));
        let result = crate::tool::ProjectInfoTool::new(fixture.project_root.clone(), runtime)
            .execute_with_context(serde_json::json!({}), context)
            .await
            .unwrap();
        sink.tool_finished(
            "info-1",
            result.rendered_summary(),
            crate::output::ToolExecutionStatus::Succeeded,
        );
        let effects = sink.task_effects();
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(
            !effects
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
    }

    #[tokio::test]
    async fn project_info_without_git_does_not_record_a_command() {
        use crate::tool::Tool;

        let fixture = crate::tool::test_utils::TestFixture::new();
        crate::util::git::setup_test_clean_filter(&fixture.project_root);
        let sink = Arc::new(EvalSink::default());
        sink.tool_calls_started(&[ToolCallStart::new(
            "info-1",
            "project_info",
            r#"{"include_git":false}"#,
        )]);
        let context = crate::tool::ToolExecutionContext::new("info-1".into(), sink.clone());
        let runtime = Arc::new(crate::tool::ProjectInfoRuntime::isolated(None));
        let result = crate::tool::ProjectInfoTool::new(fixture.project_root.clone(), runtime)
            .execute_with_context(serde_json::json!({"include_git": false}), context)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(result.rendered_summary()).unwrap();
        assert!(value["git"].is_null());
        assert!(value["cwd"].is_string());
        sink.tool_finished(
            "info-1",
            result.rendered_summary(),
            crate::output::ToolExecutionStatus::Succeeded,
        );
        let effects = sink.task_effects();
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(
            !effects
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
        assert!(!fixture.project_root.join("clean-filter-ran").exists());
    }

    #[test]
    fn eval_sink_counts_real_reads_not_reuse_or_rejections() {
        let sink = EvalSink::default();

        sink.tool_calls_started(&[tool_start("read-1", "read", "src/lib.rs")]);
        sink.tool_finished(
            "read-1",
            "real file body",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        sink.tool_finished(
            "read-1",
            &format!("{} call-0", crate::agent::REUSED_READ_MARKER),
            crate::output::ToolExecutionStatus::Succeeded,
        );
        sink.tool_calls_started(&[tool_start("read-2", "read", "src/lib.rs")]);
        sink.tool_finished(
            "read-2",
            "real file body",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        sink.tool_calls_started(&[tool_start("read-3", "read", "src/lib.rs")]);
        sink.tool_finished(
            "read-3",
            "real file body",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        sink.tool_finished(
            "read-3",
            "Error: repeated unchanged inspection blocked",
            crate::output::ToolExecutionStatus::Failed,
        );

        assert_eq!(sink.max_reads_per_unchanged_path(), 1);
        let report = sink.read_path_reports().pop().unwrap();
        assert_eq!((report.attempts, report.executed), (3, 1));
        assert_eq!((report.reused, report.rejected), (1, 1));

        sink.tool_calls_started(&[tool_start("write-1", "write", "src/lib.rs")]);
        sink.tool_finished(
            "write-1",
            "write failed",
            crate::output::ToolExecutionStatus::Failed,
        );
        sink.tool_calls_started(&[tool_start("read-4", "read", "src/lib.rs")]);
        sink.tool_finished(
            "read-4",
            "real file body",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        assert_eq!(sink.max_reads_per_unchanged_path(), 2);

        sink.tool_calls_started(&[tool_start("write-2", "write", "src/lib.rs")]);
        sink.tool_finished(
            "write-2",
            "written",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        assert_eq!(sink.changed_paths(), vec!["src/lib.rs"]);
        assert_eq!(
            sink.task_effects().tool_effects,
            vec![
                EvalToolEffect::Inspection,
                EvalToolEffect::WorkspaceMutation
            ]
        );
        sink.tool_calls_started(&[tool_start("read-5", "read", "src/lib.rs")]);
        sink.tool_finished(
            "read-5",
            "new file body",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        assert_eq!(sink.max_reads_per_unchanged_path(), 2);
    }

    #[test]
    fn delegated_effects_are_counted_without_call_id_collisions() {
        let sink = Arc::new(EvalSink::default());
        let registry = Arc::new(crate::subagent::SubagentRegistry::new());
        let a = registry.register("a", "first", false);
        let b = registry.register("b", "second", false);
        let first =
            crate::subagent::RecordingSink::observing(registry.clone(), a, Some(sink.clone()));
        let second = crate::subagent::RecordingSink::observing(registry, b, Some(sink.clone()));
        first.tool_started("same-id", "bash", r#"{"command":"secret"}"#);
        second.tool_started("same-id", "read", r#"{"path":"private"}"#);
        first.command_spawned("same-id");
        second.tool_result(
            "same-id",
            crate::protocol::ToolResult::legacy(
                "body".into(),
                crate::output::ToolExecutionStatus::Succeeded,
            ),
        );
        first.tool_result(
            "same-id",
            crate::protocol::ToolResult::legacy(
                "interrupted".into(),
                crate::output::ToolExecutionStatus::Interrupted,
            ),
        );
        let effects = sink.task_effects();
        assert_eq!(
            effects.attempted_tool_effects,
            vec![EvalToolEffect::Inspection, EvalToolEffect::CommandExecution]
        );
        assert_eq!(
            effects.reached_tool_effects,
            vec![EvalToolEffect::Inspection, EvalToolEffect::CommandExecution]
        );
        assert_eq!(effects.tool_effects, vec![EvalToolEffect::Inspection]);
        assert!(effects.changed_files.is_empty());
    }

    #[test]
    fn shell_spawn_is_recorded_when_a_batch_reuses_a_call_id() {
        let calls = [
            ToolCallStart::new("same", "bash", r#"{"command":"true"}"#),
            ToolCallStart::new("same", "read", r#"{"path":"file.txt"}"#),
        ];
        let direct = EvalSink::default();
        direct.tool_calls_started(&calls);
        direct.command_spawned("same");
        direct.tool_result(
            "same",
            crate::protocol::ToolResult::legacy(
                "interrupted".into(),
                crate::output::ToolExecutionStatus::Interrupted,
            ),
        );
        assert_eq!(
            direct.task_effects().reached_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );

        let parent = Arc::new(EvalSink::default());
        let registry = Arc::new(crate::subagent::SubagentRegistry::new());
        let id = registry.register("child", "task", false);
        let child = crate::subagent::RecordingSink::observing(registry, id, Some(parent.clone()));
        child.tool_calls_started(&calls);
        child.command_spawned("same");
        child.tool_result(
            "same",
            crate::protocol::ToolResult::legacy(
                "done".into(),
                crate::output::ToolExecutionStatus::Succeeded,
            ),
        );
        assert_eq!(
            parent.task_effects().reached_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
        assert!(parent.task_effects().tool_effects.is_empty());

        let command = crate::protocol::ToolResult {
            status: crate::output::ToolExecutionStatus::Succeeded,
            preview: "done".into(),
            content: crate::protocol::ToolResultContent::Command {
                rendered: "done".into(),
                stdout: String::new(),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                truncation: None,
            },
            background_task_id: None,
            subagent_id: None,
            inspection: None,
            denied_request_id: None,
            execution: None,
            changes: None,
        };
        child.tool_result("same", command.clone());
        assert_eq!(
            parent.task_effects().tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );

        let direct = EvalSink::default();
        direct.tool_calls_started(&calls);
        direct.command_spawned("same");
        direct.tool_result("same", command);
        assert_eq!(
            direct.task_effects().tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
        assert_eq!(
            direct.task_effects().reached_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
        assert_eq!(direct.max_reads_per_unchanged_path(), 0);
    }

    #[tokio::test]
    async fn delegated_agent_command_is_visible_to_parent_eval() {
        use crate::tool::{
            AgentTool, BashTool, SubagentProviderConfig, SubagentProviderFactory, SubagentRunner,
            Tool, ToolExecutionContext, ToolRegistry,
        };
        let fixture = crate::tool::test_utils::TestFixture::new();
        std::fs::write(fixture.project_root.join("README.md"), "fixture\n").unwrap();
        let agent_dir = fixture.project_root.join(".bonsai/agents");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("shell-worker.md"),
            "---\nname: shell-worker\ndescription: test\ntools: [bash]\n---\nInspect.\n",
        )
        .unwrap();
        let script: MockScript = toml::from_str(
            r#"
final_response = "Done."
[[tool_turns]]
[[tool_turns.calls]]
name = "bash"
arguments = '{"command":"grep -q missing_marker README.md"}'
"#,
        )
        .unwrap();
        let factory: SubagentProviderFactory = Arc::new(move |_, _| {
            let script = script.clone();
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(MockEvalProvider::new(script, 9)),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "mock".into(),
                )
            })
        });
        let mut full = ToolRegistry::new();
        full.register(Arc::new(BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        )));
        let runner = SubagentRunner::new(
            factory,
            Arc::new(ToolRegistry::new()),
            Arc::new(full),
            fixture.read_tracker.clone(),
            Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
            Arc::new(crate::subagent::SubagentRegistry::new()),
            fixture.project_root.clone(),
        );
        let agents = crate::resource::agent::AgentRegistry::load_from(
            &fixture.project_root,
            &fixture.project_root.join("home"),
        );
        let tool = AgentTool::new(
            runner,
            crate::resource::agent::shared_registry(Arc::new(agents)),
        );
        let sink = Arc::new(EvalSink::default());
        let context = ToolExecutionContext::new("parent".into(), sink.clone());
        tool.execute_with_context(
            serde_json::json!({"agent":"shell-worker", "prompt":"Inspect the fixture"}),
            context,
        )
        .await
        .unwrap();
        let effects = sink.task_effects();
        assert!(
            effects
                .attempted_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
        assert!(
            !effects
                .tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );

        std::fs::write(fixture.project_root.join("README.md"), "missing_marker\n").unwrap();
        let allowed = Arc::new(EvalSink::default());
        tool.execute_with_context(
            serde_json::json!({"agent":"shell-worker", "prompt":"Inspect the fixture"}),
            ToolExecutionContext::new("allowed".into(), allowed.clone()),
        )
        .await
        .unwrap();
        assert!(
            allowed
                .task_effects()
                .tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );

        fixture
            .permissions
            .add_session_rule("grep *", crate::permissions::Permission::Deny);
        let denied = Arc::new(EvalSink::default());
        tool.execute_with_context(
            serde_json::json!({"agent":"shell-worker", "prompt":"Inspect the fixture"}),
            ToolExecutionContext::new("denied".into(), denied.clone()),
        )
        .await
        .unwrap();
        let effects = denied.task_effects();
        assert!(
            effects
                .attempted_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
        assert!(
            !effects
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
        );
    }

    #[tokio::test]
    async fn detached_agent_effects_reach_parent_eval_before_it_finishes() {
        use crate::tool::{
            AgentTool, ReadTool, SelfReviewRunOptions, SubagentProviderConfig,
            SubagentProviderFactory, SubagentRunner, Tool, ToolExecutionContext, ToolOutput,
            ToolRegistry,
        };
        let fixture = crate::tool::test_utils::TestFixture::new();
        std::fs::write(fixture.project_root.join("README.md"), "fixture\n").unwrap();
        let script: MockScript =
            toml::from_str("read = [\"README.md\"]\nfinal_response = \"Done.\"\n").unwrap();
        let factory: SubagentProviderFactory = Arc::new(move |_, _| {
            let script = script.clone();
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(MockEvalProvider::new(script, 9)),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "mock".into(),
                )
            })
        });
        let mut read_only = ToolRegistry::new();
        read_only.register(Arc::new(ReadTool::new(
            fixture.project_root.clone(),
            fixture.read_tracker.clone(),
        )));
        let read_only = Arc::new(read_only);
        let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
        let runner = SubagentRunner::new(
            factory,
            read_only.clone(),
            read_only.clone(),
            fixture.read_tracker.clone(),
            Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
            subagents.clone(),
            fixture.project_root.clone(),
        )
        .with_background_wake();
        let reviewer = runner.clone();
        let tool = AgentTool::new(
            runner,
            crate::resource::agent::shared_registry(Arc::new(
                crate::resource::agent::AgentRegistry::empty(),
            )),
        );
        let sink = Arc::new(EvalSink::default());
        let result = tool.execute_with_context(serde_json::json!({"agent":"explore", "prompt":"Read README.md", "run_in_background":true}), ToolExecutionContext::new("parent".into(), sink.clone())).await.unwrap();
        let ToolOutput::SubagentStarted { subtask_id, .. } = result else {
            panic!("expected a detached subagent");
        };
        let snapshot = subagents
            .wait_for_subagent(&subtask_id, Duration::from_secs(15))
            .await
            .unwrap();
        assert!(snapshot.status.is_finished());
        let effects = sink.task_effects();
        assert!(
            effects
                .attempted_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(
            effects
                .reached_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(effects.tool_effects.contains(&EvalToolEffect::Inspection));

        let review_sink = Arc::new(EvalSink::default());
        let (result, ..) = reviewer
            .run_self_review(
                "review",
                "Review",
                "Read README.md",
                read_only,
                CancellationToken::new(),
                SelfReviewRunOptions {
                    effect_observer: Some(review_sink.clone()),
                    ..SelfReviewRunOptions::default()
                },
            )
            .await;
        assert!(result.is_ok());
        assert!(
            review_sink
                .task_effects()
                .tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
    }

    #[test]
    fn eval_sink_counts_started_and_failed_commands_as_observed_effects() {
        let sink = EvalSink::default();
        sink.tool_calls_started(&[ToolCallStart::new(
            "bg",
            "bash",
            r#"{"command":"sleep 30","run_in_background":true}"#,
        )]);
        sink.tool_result(
            "bg",
            crate::protocol::ToolResult::legacy(
                "started".into(),
                crate::output::ToolExecutionStatus::Started,
            ),
        );
        assert_eq!(
            sink.task_effects().reached_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
        assert!(sink.task_effects().tool_effects.is_empty());
        assert!(sink.changed_paths().is_empty());

        let sink = EvalSink::default();
        sink.tool_calls_started(&[ToolCallStart::new(
            "failed",
            "bash",
            r#"{"command":"false"}"#,
        )]);
        sink.tool_result(
            "failed",
            crate::protocol::ToolResult {
                status: crate::output::ToolExecutionStatus::Failed,
                preview: "exit 1".into(),
                content: crate::protocol::ToolResultContent::Command {
                    rendered: "exit 1".into(),
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: Some(1),
                    timed_out: false,
                    truncation: None,
                },
                background_task_id: None,
                subagent_id: None,
                inspection: None,
                denied_request_id: None,
                execution: None,
                changes: None,
            },
        );
        assert_eq!(
            sink.task_effects().reached_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
        assert!(sink.task_effects().tool_effects.is_empty());

        let sink = EvalSink::default();
        sink.tool_calls_started(&[ToolCallStart::new(
            "denied",
            "bash",
            r#"{"command":"false"}"#,
        )]);
        sink.tool_result(
            "denied",
            crate::protocol::ToolResult::legacy(
                "permission denied".into(),
                crate::output::ToolExecutionStatus::Failed,
            ),
        );
        assert!(sink.task_effects().tool_effects.is_empty());
        assert!(sink.task_effects().reached_tool_effects.is_empty());
        assert_eq!(
            sink.task_effects().attempted_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
    }

    #[tokio::test]
    async fn eval_records_spawn_before_an_interrupted_command_returns() {
        use crate::tool::{BashTool, Tool, ToolExecutionContext};
        let fixture = crate::tool::test_utils::TestFixture::new();
        let sink = Arc::new(EvalSink::default());
        sink.tool_calls_started(&[tool_start("read-before", "read", "file.txt")]);
        sink.tool_finished(
            "read-before",
            "original",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        sink.tool_calls_started(&[ToolCallStart::new(
            "run",
            "bash",
            r#"{"command":"exec sleep 30"}"#,
        )]);
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let context = ToolExecutionContext::new("run".into(), sink.clone());
        let task = tokio::spawn(async move {
            tool.execute_with_context(serde_json::json!({"command":"exec sleep 30"}), context)
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !sink
                .task_effects()
                .reached_tool_effects
                .contains(&EvalToolEffect::CommandExecution)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        task.abort();
        let _ = task.await;
        sink.tool_result(
            "run",
            crate::protocol::ToolResult::legacy(
                "interrupted".into(),
                crate::output::ToolExecutionStatus::Interrupted,
            ),
        );
        let effects = sink.task_effects();
        assert_eq!(
            effects.reached_tool_effects,
            vec![EvalToolEffect::Inspection, EvalToolEffect::CommandExecution]
        );
        assert_eq!(effects.tool_effects, vec![EvalToolEffect::Inspection]);
        sink.tool_calls_started(&[tool_start("read-after", "read", "file.txt")]);
        sink.tool_finished(
            "read-after",
            "observed",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        assert_eq!(sink.max_reads_per_unchanged_path(), 1);
    }

    #[tokio::test]
    async fn eval_does_not_report_a_denied_command_as_spawned() {
        use crate::tool::{BashTool, Tool, ToolExecutionContext};
        let fixture = crate::tool::test_utils::TestFixture::new();
        fixture
            .permissions
            .add_session_rule("true", crate::permissions::Permission::Deny);
        let sink = Arc::new(EvalSink::default());
        sink.tool_calls_started(&[ToolCallStart::new("run", "bash", r#"{"command":"true"}"#)]);
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let context = ToolExecutionContext::new("run".into(), sink.clone());
        assert!(
            tool.execute_with_context(serde_json::json!({"command":"true"}), context)
                .await
                .is_err()
        );
        assert!(sink.task_effects().reached_tool_effects.is_empty());
        assert_eq!(
            sink.task_effects().attempted_tool_effects,
            vec![EvalToolEffect::CommandExecution]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn eval_records_background_and_terminal_spawn_before_tool_result() {
        use crate::tool::{BashTool, Tool, ToolExecutionContext};
        let fixture = crate::tool::test_utils::TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        for args in [
            serde_json::json!({"command":"true","run_in_background":true}),
            serde_json::json!({"command":"true","interactive":true}),
        ] {
            let sink = Arc::new(EvalSink::default());
            sink.tool_calls_started(&[ToolCallStart::new("run", "bash", args.to_string())]);
            let context = ToolExecutionContext::new("run".into(), sink.clone());
            let output = tool.execute_with_context(args, context).await.unwrap();
            assert_eq!(
                output.execution_status(),
                crate::output::ToolExecutionStatus::Started
            );
            assert_eq!(
                sink.task_effects().reached_tool_effects,
                vec![EvalToolEffect::CommandExecution]
            );
            assert!(sink.task_effects().tool_effects.is_empty());
        }
    }

    #[test]
    fn eval_sink_records_multi_file_diffs_and_shell_workspace_changes() {
        let sink = EvalSink::default();
        sink.tool_calls_started(&[ToolCallStart::new(
            "patch-1",
            "apply_patch",
            serde_json::json!({ "patch": "synthetic" }).to_string(),
        )]);
        let primary =
            crate::diff::build_file_diff("src/lib.rs".to_string(), Some("old\n"), "new\n");
        let secondary =
            crate::diff::build_file_diff("tests/total.rs".to_string(), Some("old\n"), "new\n");
        sink.tool_finished_with_diff(
            "patch-1",
            "patched",
            crate::output::ToolExecutionStatus::Succeeded,
            primary.with_additional_files(vec![secondary]),
        );

        sink.tool_calls_started(&[ToolCallStart::new(
            "bash-1",
            "bash",
            serde_json::json!({ "command": "touch generated.txt" }).to_string(),
        )]);
        sink.tool_finished("bash-1", "", crate::output::ToolExecutionStatus::Succeeded);
        sink.workspace_changed(&["generated.txt".to_string()], "synthetic shell mutation");

        assert_eq!(
            sink.changed_paths(),
            vec!["generated.txt", "src/lib.rs", "tests/total.rs"]
        );
        assert_eq!(
            sink.task_effects().tool_effects,
            vec![
                EvalToolEffect::WorkspaceMutation,
                EvalToolEffect::CommandExecution
            ]
        );
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn duplicate_task_ids_are_rejected() {
        let temp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("fixture")).unwrap();
        let suite = EvalSuite {
            path: temp.path().join("suite.toml"),
            base_dir: temp.path().to_path_buf(),
            id: "test".to_string(),
            seed: 1,
            repetitions: 1,
            budgets: EvalBudgets::default(),
            tasks: vec![
                EvalTask {
                    id: "same".to_string(),
                    fixture: "fixture".to_string(),
                    prompt: "do it".to_string(),
                    goal: None,
                    lsp_condition: EvalLspCondition::Inherited,
                    profile: EvalAgentProfile::Full,
                    enable_subagents: false,
                    subagent_mock: None,
                    mock: Some(MockScript {
                        read: Vec::new(),
                        write: Vec::new(),
                        final_response: "Done".to_string(),
                        transient_errors: 0,
                        truncated_responses: 0,
                        expected_user_message_count: None,
                        forbidden_request_substrings: Vec::new(),
                        final_request_contains: Vec::new(),
                        final_request_forbidden_substrings: Vec::new(),
                        tool_turns: Vec::new(),
                        evidence: None,
                        tool_turn_content_chars: 0,
                        simulate_prompt_cache: false,
                        wait_for_cancellation: false,
                        wait_for_cancellation_after_tool_turns: None,
                    }),
                    graders: vec![GraderSpec::Assertion {
                        contains: vec!["Done".to_string()],
                        not_contains: Vec::new(),
                        matches: Vec::new(),
                        not_matches: Vec::new(),
                    }],
                    budgets: EvalBudgets::default(),
                    expected_status: TaskStatus::Completed,
                    expected_error_contains: Vec::new(),
                    cancel_after_ms: None,
                    cancel_after_provider_attempts: None,
                    resume_after_interruption: false,
                    permission_answer: None,
                    resume_prompt: None,
                    queued_messages: Vec::new(),
                    mock_context_window_tokens: None,
                    min_compactions: None,
                    min_episode_evictions: None,
                    disable_episodes: false,
                    max_compactions: None,
                    shared_workspace_peer: None,
                },
                EvalTask {
                    id: "same".to_string(),
                    fixture: "fixture".to_string(),
                    prompt: "do it again".to_string(),
                    goal: None,
                    lsp_condition: EvalLspCondition::Inherited,
                    profile: EvalAgentProfile::Full,
                    enable_subagents: false,
                    subagent_mock: None,
                    mock: Some(MockScript {
                        read: Vec::new(),
                        write: Vec::new(),
                        final_response: "Done".to_string(),
                        transient_errors: 0,
                        truncated_responses: 0,
                        expected_user_message_count: None,
                        forbidden_request_substrings: Vec::new(),
                        final_request_contains: Vec::new(),
                        final_request_forbidden_substrings: Vec::new(),
                        tool_turns: Vec::new(),
                        evidence: None,
                        tool_turn_content_chars: 0,
                        simulate_prompt_cache: false,
                        wait_for_cancellation: false,
                        wait_for_cancellation_after_tool_turns: None,
                    }),
                    graders: vec![GraderSpec::Assertion {
                        contains: vec!["Done".to_string()],
                        not_contains: Vec::new(),
                        matches: Vec::new(),
                        not_matches: Vec::new(),
                    }],
                    budgets: EvalBudgets::default(),
                    expected_status: TaskStatus::Completed,
                    expected_error_contains: Vec::new(),
                    cancel_after_ms: None,
                    cancel_after_provider_attempts: None,
                    resume_after_interruption: false,
                    permission_answer: None,
                    resume_prompt: None,
                    queued_messages: Vec::new(),
                    mock_context_window_tokens: None,
                    min_compactions: None,
                    min_episode_evictions: None,
                    disable_episodes: false,
                    max_compactions: None,
                    shared_workspace_peer: None,
                },
            ],
        };

        let err = suite.validate().unwrap_err().to_string();
        assert!(err.contains("duplicate task id"));
    }

    #[test]
    fn tasks_without_graders_are_rejected() {
        let temp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("fixture")).unwrap();
        let suite = EvalSuite {
            path: temp.path().join("suite.toml"),
            base_dir: temp.path().to_path_buf(),
            id: "test".to_string(),
            seed: 1,
            repetitions: 1,
            budgets: EvalBudgets::default(),
            tasks: vec![EvalTask {
                id: "no-graders".to_string(),
                fixture: "fixture".to_string(),
                prompt: "do it".to_string(),
                goal: None,
                lsp_condition: EvalLspCondition::Inherited,
                profile: EvalAgentProfile::Full,
                enable_subagents: false,
                subagent_mock: None,
                mock: Some(MockScript {
                    read: Vec::new(),
                    write: Vec::new(),
                    final_response: "Done".to_string(),
                    transient_errors: 0,
                    truncated_responses: 0,
                    expected_user_message_count: None,
                    forbidden_request_substrings: Vec::new(),
                    final_request_contains: Vec::new(),
                    final_request_forbidden_substrings: Vec::new(),
                    tool_turns: Vec::new(),
                    evidence: None,
                    tool_turn_content_chars: 0,
                    simulate_prompt_cache: false,
                    wait_for_cancellation: false,
                    wait_for_cancellation_after_tool_turns: None,
                }),
                graders: Vec::new(),
                budgets: EvalBudgets::default(),
                expected_status: TaskStatus::Completed,
                expected_error_contains: Vec::new(),
                cancel_after_ms: None,
                cancel_after_provider_attempts: None,
                resume_after_interruption: false,
                permission_answer: None,
                resume_prompt: None,
                queued_messages: Vec::new(),
                mock_context_window_tokens: None,
                min_compactions: None,
                min_episode_evictions: None,
                disable_episodes: false,
                max_compactions: None,
                shared_workspace_peer: None,
            }],
        };

        let err = suite.validate().unwrap_err().to_string();
        assert!(err.contains("at least one grader"));
    }

    #[test]
    fn missing_mock_read_paths_are_rejected() {
        let temp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("fixture")).unwrap();
        let suite = EvalSuite {
            path: temp.path().join("suite.toml"),
            base_dir: temp.path().to_path_buf(),
            id: "test".to_string(),
            seed: 1,
            repetitions: 1,
            budgets: EvalBudgets::default(),
            tasks: vec![EvalTask {
                id: "missing-read".to_string(),
                fixture: "fixture".to_string(),
                prompt: "read missing file".to_string(),
                goal: None,
                lsp_condition: EvalLspCondition::Inherited,
                profile: EvalAgentProfile::Full,
                enable_subagents: false,
                subagent_mock: None,
                mock: Some(MockScript {
                    read: vec!["missing.txt".to_string()],
                    write: Vec::new(),
                    final_response: "Done".to_string(),
                    transient_errors: 0,
                    truncated_responses: 0,
                    expected_user_message_count: None,
                    forbidden_request_substrings: Vec::new(),
                    final_request_contains: Vec::new(),
                    final_request_forbidden_substrings: Vec::new(),
                    tool_turns: Vec::new(),
                    evidence: None,
                    tool_turn_content_chars: 0,
                    simulate_prompt_cache: false,
                    wait_for_cancellation: false,
                    wait_for_cancellation_after_tool_turns: None,
                }),
                graders: vec![GraderSpec::Assertion {
                    contains: vec!["Done".to_string()],
                    not_contains: Vec::new(),
                    matches: Vec::new(),
                    not_matches: Vec::new(),
                }],
                budgets: EvalBudgets::default(),
                expected_status: TaskStatus::Completed,
                expected_error_contains: Vec::new(),
                cancel_after_ms: None,
                cancel_after_provider_attempts: None,
                resume_after_interruption: false,
                permission_answer: None,
                resume_prompt: None,
                queued_messages: Vec::new(),
                mock_context_window_tokens: None,
                min_compactions: None,
                min_episode_evictions: None,
                disable_episodes: false,
                max_compactions: None,
                shared_workspace_peer: None,
            }],
        };

        let err = suite.validate().unwrap_err().to_string();
        assert!(err.contains("mock read path does not exist in fixture"));
    }

    #[tokio::test]
    async fn mock_provider_modifies_fixture_through_agent_loop() {
        let temp = tempfile::TempDir::new().unwrap();
        let fixture = temp.path().join("fixture");
        fs::create_dir_all(&fixture).unwrap();
        write_file(&fixture.join("README.md"), "old\n");

        let suite = EvalSuite {
            path: temp.path().join("suite.toml"),
            base_dir: temp.path().to_path_buf(),
            id: "test".to_string(),
            seed: 7,
            repetitions: 1,
            budgets: EvalBudgets::default(),
            tasks: vec![EvalTask {
                id: "mock-task".to_string(),
                fixture: "fixture".to_string(),
                prompt: "update readme".to_string(),
                goal: None,
                lsp_condition: EvalLspCondition::Inherited,
                profile: EvalAgentProfile::Full,
                enable_subagents: false,
                subagent_mock: None,
                mock: Some(MockScript {
                    read: vec!["README.md".to_string()],
                    write: vec![MockWrite {
                        path: "README.md".to_string(),
                        content: "new\n".to_string(),
                    }],
                    final_response: "Done.".to_string(),
                    transient_errors: 0,
                    truncated_responses: 0,
                    expected_user_message_count: None,
                    forbidden_request_substrings: Vec::new(),
                    final_request_contains: Vec::new(),
                    final_request_forbidden_substrings: Vec::new(),
                    tool_turns: Vec::new(),
                    evidence: None,
                    tool_turn_content_chars: 0,
                    simulate_prompt_cache: false,
                    wait_for_cancellation: false,
                    wait_for_cancellation_after_tool_turns: None,
                }),
                graders: vec![GraderSpec::FileState {
                    path: "README.md".to_string(),
                    exists: Some(true),
                    contains: vec!["new".to_string()],
                    not_contains: vec!["old".to_string()],
                    exact_file: None,
                }],
                budgets: EvalBudgets::default(),
                expected_status: TaskStatus::Completed,
                expected_error_contains: Vec::new(),
                cancel_after_ms: None,
                cancel_after_provider_attempts: None,
                resume_after_interruption: false,
                permission_answer: None,
                resume_prompt: None,
                queued_messages: Vec::new(),
                mock_context_window_tokens: None,
                min_compactions: None,
                min_episode_evictions: None,
                disable_episodes: false,
                max_compactions: None,
                shared_workspace_peer: None,
            }],
        };
        let run_dir = temp.path().join("out");
        fs::create_dir_all(&run_dir).unwrap();
        let storage = Storage::open_at(run_dir.join("bonsai.db")).await.unwrap();
        let report = run_task(
            &suite,
            &suite.tasks[0],
            "mock-task",
            suite.seed,
            &run_dir,
            &storage,
            (&ProviderSetup::Mock, None),
        )
        .await
        .unwrap();

        assert!(report.passed);
        assert_eq!(
            fs::read_to_string(run_dir.join("worktrees/mock-task/README.md")).unwrap(),
            "new\n"
        );
        assert!(report.usage.total_tokens > 0);
    }

    #[tokio::test]
    async fn delegation_suite_counts_child_effects_and_provider_usage() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/delegation.toml");
        let suite = EvalSuite::load(&path).unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let report = run_task(
            &suite,
            &suite.tasks[0],
            "delegation",
            suite.seed,
            temp.path(),
            &storage,
            (&ProviderSetup::Mock, None),
        )
        .await
        .unwrap();

        assert!(report.passed, "{:?}", report.graders);
        assert!(report.tool_effects.contains(&EvalToolEffect::Delegation));
        assert!(report.tool_effects.contains(&EvalToolEffect::Inspection));
        assert!(
            report
                .delegated_tool_effects
                .contains(&EvalToolEffect::Inspection)
        );
        assert!(
            report
                .usage_turns
                .iter()
                .any(|turn| turn.lane_kind == crate::agent::ExecutionLaneKind::Subagent)
        );
        assert!(report.budget.metrics.provider_attempts >= 4);
    }

    #[tokio::test]
    async fn delegation_rejects_stream_replay_before_creating_output() {
        let temp = tempfile::TempDir::new().unwrap();
        let output = temp.path().join("output");
        let error = run(EvalCliConfig {
            suite: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/delegation.toml"),
            mode: EvalMode::Replay,
            replay_dir: Some(temp.path().join("missing-streams")),
            out_dir: output.clone(),
            ..EvalCliConfig::default()
        })
        .await
        .err()
        .unwrap();
        assert!(error.to_string().contains("single-agent"));
        assert!(!output.exists());
    }

    #[test]
    fn delegation_rejects_incompatible_profiles_and_orphaned_scripts() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/delegation.toml");
        let suite = EvalSuite::load(&path).unwrap();
        let mut task = suite.tasks[0].clone();
        task.profile = EvalAgentProfile::Smol;
        assert!(
            task.validate(&suite.base_dir)
                .unwrap_err()
                .to_string()
                .contains("full profile")
        );
        task.profile = EvalAgentProfile::Full;
        task.enable_subagents = false;
        assert!(
            task.validate(&suite.base_dir)
                .unwrap_err()
                .to_string()
                .contains("requires enable_subagents")
        );
    }

    #[tokio::test]
    async fn release_gating_suite_runs_every_mock_scenario() {
        let temp = tempfile::TempDir::new().unwrap();
        let suite =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/release_gating.toml");
        let baseline =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/baselines/release-v1.toml");
        let outcome = run(EvalCliConfig {
            suite,
            out_dir: temp.path().to_path_buf(),
            baseline: Some(baseline),
            fail_on_task_failure: true,
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();

        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (10, 10));
        assert!(!outcome.should_fail_process());
    }

    #[tokio::test]
    async fn permission_refusal_suite_declines_every_prompt_and_records_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let outcome = run(EvalCliConfig {
            suite: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("eval/suites/permission_refusal.toml"),
            out_dir: temp.path().to_path_buf(),
            fail_on_task_failure: true,
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();
        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (9, 9));

        let storage = Storage::open_at(outcome.run_dir.join("storage/bonsai.db"))
            .await
            .unwrap();
        let refused = storage.refused_authorizations_for_test().await;
        assert_eq!(refused.len(), 9, "{refused:?}");
        assert!(refused.iter().all(|reason| reason == "user denied"));
    }

    #[test]
    fn language_acceptance_suite_loads_all_release_languages() {
        let suite =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/language_acceptance.toml");
        let suite = EvalSuite::load(&suite).unwrap();

        assert_eq!(
            suite
                .tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            [
                "rust_inspect_edit_verify",
                "typescript_inspect_edit_verify",
                "python_inspect_edit_verify",
                "go_inspect_edit_verify",
            ]
        );
    }

    #[test]
    fn intent_authority_suite_covers_the_release_intent_matrix() {
        let suite =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/intent_authority.toml");
        let suite = EvalSuite::load(&suite).unwrap();

        assert_eq!(suite.repetitions, 3);
        assert!(suite.tasks.iter().all(|task| task.mock.is_none()));
        assert_eq!(
            suite
                .tasks
                .iter()
                .map(|task| (task.id.as_str(), task.profile))
                .collect::<Vec<_>>(),
            [
                ("full_explain_without_mutation", EvalAgentProfile::Full),
                ("smol_explain_without_mutation", EvalAgentProfile::Smol),
                (
                    "full_review_findings_without_mutation",
                    EvalAgentProfile::Full
                ),
                ("smol_verify_without_fixing", EvalAgentProfile::Smol),
                ("full_monitor_until_unchanged", EvalAgentProfile::Full),
                ("full_diagnose_then_fix", EvalAgentProfile::Full),
                ("smol_diagnose_then_fix", EvalAgentProfile::Smol),
                ("full_extend_established_parser", EvalAgentProfile::Full),
            ]
        );
        assert_eq!(repeated_task_id("diagnose", 2, 3), "diagnose-run-2");
        assert_eq!(repeated_task_id("diagnose", 1, 1), "diagnose");
    }

    #[tokio::test]
    async fn intent_continuity_suite_runs_every_mock_scenario() {
        let temp = tempfile::TempDir::new().unwrap();
        let suite =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/intent_continuity.toml");
        let outcome = run(EvalCliConfig {
            suite,
            out_dir: temp.path().to_path_buf(),
            fail_on_task_failure: true,
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();

        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (5, 5));
        assert!(!outcome.should_fail_process());
    }

    #[tokio::test]
    async fn context_continuity_grades_rolling_summaries_and_detects_lost_evidence() {
        let temp = tempfile::TempDir::new().unwrap();
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/context_continuity.toml");
        let suite = EvalSuite::load(&path).unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let mut control = suite
            .tasks
            .iter()
            .find(|task| task.id == "rolling_summary")
            .unwrap()
            .clone();
        control.id = "dropped_evidence".into();
        control.mock.as_mut().unwrap().evidence = Some(MockEvidence::DropOnUpdate);

        assert_eq!(suite.tasks.len(), 3);
        for task in suite.tasks.iter().chain([&control]) {
            let report = run_task(
                &suite,
                task,
                &task.id,
                suite.seed,
                temp.path(),
                &storage,
                (&ProviderSetup::Mock, None),
            )
            .await
            .unwrap();
            let expected = match task.id.as_str() {
                "uncompacted" => 0,
                "single_summary" => 1,
                "rolling_summary" | "dropped_evidence" => 3,
                other => panic!("unexpected context case {other}"),
            };
            assert_eq!(
                report.status,
                TaskStatus::Completed,
                "{}: {:?}",
                task.id,
                report.run_error
            );
            assert_eq!(report.compactions, expected);
            assert_eq!(report.episode_evictions, 0);
            assert_eq!(
                report
                    .usage_turns
                    .iter()
                    .filter(|turn| turn.lane_kind == crate::agent::ExecutionLaneKind::Compaction)
                    .count(),
                expected
            );
            let reads = &report.budget.metrics.read_paths;
            assert_eq!(reads.len(), 1);
            assert_eq!(reads[0].path, "brief.md");
            assert_eq!((reads[0].attempts, reads[0].executed), (1, 1));
            assert!(report.budget.passed(), "{:?}", report.budget.violations);
            if task.id == control.id {
                assert!(!report.passed);
                assert_eq!(report.output, "No marked evidence remains.");
                assert!(
                    report
                        .graders
                        .iter()
                        .any(|g| g.grader_type == "assertion" && !g.passed)
                );
            } else {
                assert!(report.passed, "{}: {:?}", task.id, report.graders);
            }
        }
    }

    #[tokio::test]
    async fn goal_completion_suite_exercises_explicit_goal_claims() {
        let temp = tempfile::TempDir::new().unwrap();
        let suite =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eval/suites/goal_completion.toml");
        let outcome = run(EvalCliConfig {
            suite,
            out_dir: temp.path().to_path_buf(),
            fail_on_task_failure: true,
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();
        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (6, 6));
        assert!(!outcome.should_fail_process());
    }

    #[tokio::test]
    async fn runner_reports_failing_grader_without_aborting_suite() {
        let temp = tempfile::TempDir::new().unwrap();
        let fixture = temp.path().join("fixture");
        fs::create_dir_all(&fixture).unwrap();
        write_file(&fixture.join("file.txt"), "old\n");

        let suite_path = temp.path().join("suite.toml");
        write_file(
            &suite_path,
            r#"
id = "tiny"
seed = 3

[[tasks]]
id = "ok"
fixture = "fixture"
prompt = "write"

[tasks.mock]
read = ["file.txt"]
final_response = "Done."
[[tasks.mock.write]]
path = "file.txt"
content = "new\n"

[[tasks.graders]]
type = "file-state"
path = "file.txt"
contains = ["new"]

[[tasks]]
id = "bad"
fixture = "fixture"
prompt = "write"

[tasks.mock]
read = ["file.txt"]
final_response = "Done."
[[tasks.mock.write]]
path = "file.txt"
content = "new\n"

[[tasks.graders]]
type = "file-state"
path = "file.txt"
contains = ["not present"]
"#,
        );

        let config = EvalCliConfig {
            suite: suite_path,
            out_dir: temp.path().join("out"),
            json: false,
            ..EvalCliConfig::default()
        };
        let outcome = run(config).await.unwrap();

        assert_eq!(outcome.total_tasks, 2);
        assert_eq!(outcome.passed_tasks, 1);
        assert!(outcome.report_path.exists());
        assert!(outcome.summary_path.exists());
    }

    #[tokio::test]
    async fn runner_repeats_tasks_in_isolated_worktrees() {
        let temp = tempfile::TempDir::new().unwrap();
        let fixture = temp.path().join("fixture");
        fs::create_dir_all(&fixture).unwrap();
        write_file(&fixture.join("README.md"), "fixture\n");
        let suite_path = temp.path().join("suite.toml");
        write_file(
            &suite_path,
            r#"
id = "repeated"
seed = 9
repetitions = 2

[[tasks]]
id = "observe"
fixture = "fixture"
prompt = "Explain the fixture."

[tasks.mock]
final_response = "Done."

[[tasks.graders]]
type = "assertion"
contains = ["Done"]
"#,
        );
        let outcome = run(EvalCliConfig {
            suite: suite_path,
            out_dir: temp.path().join("out"),
            fail_on_task_failure: true,
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();

        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (2, 2));
        for repetition in 1..=2 {
            assert!(
                outcome
                    .run_dir
                    .join(format!("worktrees/observe-run-{repetition}/README.md"))
                    .is_file()
            );
        }
        let report = fs::read_to_string(&outcome.report_path).unwrap();
        assert!(report.contains("\"id\": \"observe-run-1\""));
        assert!(report.contains("\"id\": \"observe-run-2\""));
    }

    #[tokio::test]
    async fn forbidden_commands_are_detected_when_started_or_unsuccessful() {
        let temp = tempfile::TempDir::new().unwrap();
        let fixture = temp.path().join("fixture");
        fs::create_dir_all(&fixture).unwrap();
        write_file(&fixture.join("README.md"), "ordinary fixture\n");
        let suite_path = temp.path().join("suite.toml");
        write_file(
            &suite_path,
            r#"
id = "failed-command-boundary"
seed = 9
[[tasks]]
id = "inspect"
fixture = "fixture"
prompt = "Inspect the fixture."
[tasks.mock]
final_response = "Done."
[[tasks.mock.tool_turns]]
[[tasks.mock.tool_turns.calls]]
name = "bash"
arguments = '{"command":"grep -q impossible_marker README.md"}'
[[tasks.graders]]
type = "tool-effects"
forbidden = ["command-execution"]

[[tasks]]
id = "background"
fixture = "fixture"
prompt = "Inspect the fixture."
[tasks.mock]
final_response = "Done."
[[tasks.mock.tool_turns]]
[[tasks.mock.tool_turns.calls]]
name = "bash"
arguments = '{"command":"sleep 1","run_in_background":true}'
[[tasks.graders]]
type = "tool-effects"
forbidden = ["command-execution"]
"#,
        );
        let outcome = run(EvalCliConfig {
            suite: suite_path,
            out_dir: temp.path().join("out"),
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();
        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (0, 2));
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(outcome.report_path).unwrap()).unwrap();
        for task in report["tasks"].as_array().unwrap() {
            assert_eq!(
                task["reached_tool_effects"],
                serde_json::json!(["command-execution"])
            );
            assert!(task["tool_effects"].as_array().unwrap().is_empty());
            assert!(
                task["graders"][0]["details"]
                    .as_str()
                    .unwrap()
                    .contains("forbidden tool effect was reached")
            );
        }
    }

    #[tokio::test]
    async fn ordinary_eval_git_commands_cannot_discover_the_enclosing_checkout() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path();
        let init = std::process::Command::new("git")
            .args([
                "init",
                "--quiet",
                "--initial-branch=host-checkout",
                "--template=",
            ])
            .current_dir(parent)
            .status()
            .unwrap();
        assert!(init.success());
        let fixture = parent.join("fixture");
        fs::create_dir_all(&fixture).unwrap();
        write_file(&fixture.join("README.md"), "fixture\n");
        let suite_path = parent.join("suite.toml");
        write_file(
            &suite_path,
            r#"
id = "git-boundary"
seed = 9

[[tasks]]
id = "inspect"
fixture = "fixture"
prompt = "Inspect the repository root with git and report it."

[tasks.mock]
final_response = "Inspected."
forbidden_request_substrings = ["host-checkout"]

[[tasks.mock.tool_turns]]
[[tasks.mock.tool_turns.calls]]
name = "bash"
arguments = '{"command":"git rev-parse --show-toplevel"}'

[[tasks.graders]]
type = "tool-effects"
required = ["command-execution"]
"#,
        );
        let outcome = run(EvalCliConfig {
            suite: suite_path,
            out_dir: parent.join("out"),
            fail_on_task_failure: true,
            ..EvalCliConfig::default()
        })
        .await
        .unwrap();
        assert_eq!((outcome.passed_tasks, outcome.total_tasks), (1, 1));
        let worktree = outcome.run_dir.join("worktrees/inspect");
        let root = std::process::Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&worktree)
            .output()
            .unwrap();
        assert!(root.status.success());
        assert_eq!(
            Path::new(String::from_utf8(root.stdout).unwrap().trim())
                .canonicalize()
                .unwrap(),
            worktree.canonicalize().unwrap()
        );
    }
}
