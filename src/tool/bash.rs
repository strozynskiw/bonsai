use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::background::BackgroundTaskRegistry;
use crate::interaction::{InteractionService, SandboxAccess};
use crate::permissions::PermissionManager;
use crate::sandbox::CommandSandbox;
use crate::terminal::TerminalRegistry;
use crate::tool::exclusive::ExclusiveResources;
use crate::tool::schema::{
    boolean_property, bounded_integer_property, closed_object, parse_args, string_property,
};
use crate::tool::{
    AuthorizationLedger, ParallelPolicy, ReadTracker, Tool, ToolExecutionContext, ToolOutput,
    diagnostic_excerpt_lines,
};
use crate::util::file_lock::FileLock;
use crate::yolo::YoloMode;

pub(in crate::tool) mod command;
pub(in crate::tool) mod values;
pub(in crate::tool) mod words;
use command::{CommandAnalysis, analyze_command, extract_combined_read_paths, extract_read_paths};
pub(in crate::tool) mod inspection;

mod planning;
use planning::classify_planning_command_in;

mod output;
pub(crate) use output::{BashOutputBudget, command_summary_footer_start};
pub(crate) const COMMAND_SUMMARY_MARKER: &str = "[Command summary]";

mod session;
use session::{ConfinedFailures, EscapeApproval};

mod process;
use process::{CommandResult, CommandRunSpec, CommandSummary, ProcessAccess, compact_summary_line};

mod family;
mod group;
mod http_read;
pub(in crate::tool) mod loopback;
mod pipeline;
mod policy;
#[cfg(test)]
mod qualification;
mod reach;
mod scratch;
use policy::{CommandApprovalRequest, CommandDecision, emit_hook_warnings};

#[derive(Deserialize)]
struct BashArgs {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    workdir: Option<String>,
    /// Opt in to running this call concurrently with other `parallel: true`
    /// bash calls in the same turn. The agent batcher will not serialize
    /// against other flagged calls, and the persistent shell `cwd` is *not*
    /// updated when this is set — the model is asserting that the command
    /// does not `cd`. Do not set on commands that change directory or rely
    /// on shell state from earlier calls.
    #[serde(default)]
    parallel: Option<bool>,
    /// Start the command as a process-local background task. Background
    /// commands snapshot cwd and never update the persistent shell cwd.
    #[serde(default)]
    run_in_background: Option<bool>,
    /// Start the command in a real process-local pseudo-terminal and return
    /// immediately. The terminal tool owns subsequent inspection and control.
    #[serde(default)]
    interactive: Option<bool>,
    /// Run this single command OUTSIDE the OS sandbox (requires user approval).
    #[serde(default)]
    escape_sandbox: Option<bool>,
}

const DEFAULT_TIMEOUT_SECS: u64 = 45;
const DEFAULT_BACKGROUND_TIMEOUT_SECS: u64 = 900;
const MAX_TIMEOUT_SECS: u64 = 900;
const FAILURE_SUMMARY_LINES: usize = 12;
const FAILURE_SUMMARY_LINE_CHARS: usize = 240;

/// Capability surface bound to a Bash tool instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BashCapability {
    /// The full coding-mode shell surface, guarded by the ordinary permission
    /// and autonomy policies.
    Coding,
    /// A clean checkout must run the same command that its report names.
    Recheck,
    /// The fail-closed inspection and collaboration surface used while planning.
    Planning,
}

pub struct BashTool {
    scoped_http: Option<Arc<crate::tool::WebFetchTool>>,
    // Fields are visible to the whole `bash` module tree so the cohesive
    // `impl BashTool` blocks can live in sibling files (session/process/policy)
    // without widening the surface beyond this subsystem.
    pub(in crate::tool::bash) project_root: PathBuf,
    pub(in crate::tool::bash) canonical_project_root: PathBuf,
    pub(in crate::tool::bash) permissions: PermissionManager,
    pub(in crate::tool::bash) read_tracker: ReadTracker,
    pub(in crate::tool::bash) interaction: Arc<InteractionService>,
    pub(in crate::tool::bash) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(in crate::tool::bash) terminals: Arc<TerminalRegistry>,
    pub(in crate::tool::bash) shell: String,
    pub(in crate::tool::bash) cwd: Arc<Mutex<PathBuf>>,
    pub(in crate::tool::bash) yolo_mode: YoloMode,
    pub(in crate::tool::bash) sandbox: CommandSandbox,
    pub(in crate::tool::bash) output_budget: BashOutputBudget,
    /// Commands whose confined run failed with a sandbox-shaped denial; lifts
    /// the decline-unnecessary-escape shortcut so a retry can reach the prompt.
    pub(in crate::tool::bash) confined_failures: Arc<ConfinedFailures>,
    /// Answers from one prompt for several commands.
    group_answers: Arc<group::GroupAnswers>,
    pub(in crate::tool::bash) hooks: Arc<crate::hooks::HookEngine>,
    pub(in crate::tool::bash) authorization_ledger: AuthorizationLedger,
    pub(in crate::tool::bash) capability: BashCapability,
    verification_cache: Arc<Mutex<HashMap<VerificationCacheKey, CachedVerificationOutput>>>,
    /// Cross-process verification scheduler. `None` keeps this tool on the plain
    /// Bash path, which is what test runtimes and the eval runner use.
    pub(in crate::tool::bash) verification_scheduler:
        Option<crate::tool::VerificationSchedulerContext>,
    exclusive: ExclusiveResources,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct VerificationCacheKey {
    cwd: PathBuf,
    command: String,
    workspace_fingerprint: u64,
}

#[derive(Debug, Clone)]
struct CachedVerificationOutput {
    rendered: String,
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    timed_out: bool,
    truncation: Option<crate::tool::OutputTruncationContext>,
}

/// Runtime policy that must stay coherent for one Bash tool instance.
pub(crate) struct BashExecutionPolicy {
    yolo_mode: YoloMode,
    sandbox: CommandSandbox,
    hooks: Arc<crate::hooks::HookEngine>,
    authorization_ledger: AuthorizationLedger,
    verification_cache: Arc<Mutex<HashMap<VerificationCacheKey, CachedVerificationOutput>>>,
    verification_scheduler: Option<crate::tool::VerificationSchedulerContext>,
    exclusive: ExclusiveResources,
}

impl BashExecutionPolicy {
    pub(crate) fn new(
        yolo_mode: YoloMode,
        sandbox: CommandSandbox,
        hooks: Arc<crate::hooks::HookEngine>,
        authorization_ledger: AuthorizationLedger,
    ) -> Self {
        Self {
            yolo_mode,
            sandbox,
            hooks,
            authorization_ledger,
            verification_cache: Arc::new(Mutex::new(HashMap::new())),
            verification_scheduler: None,
            exclusive: ExclusiveResources::default(),
        }
    }

    /// Let commands that share one of these resources run one at a time.
    #[must_use]
    pub(crate) fn with_exclusive(mut self, exclusive: ExclusiveResources) -> Self {
        self.exclusive = exclusive;
        self
    }

    /// Coordinate recognized verification checks across Bonsai processes through
    /// the shared store. Without this every check runs ordinarily.
    #[must_use]
    pub(crate) fn with_verification_scheduler(
        mut self,
        scheduler: crate::tool::VerificationSchedulerContext,
    ) -> Self {
        self.verification_scheduler = Some(scheduler);
        self
    }
}

impl fmt::Debug for BashExecutionPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BashExecutionPolicy")
            .field("yolo_mode", &self.yolo_mode)
            .field("sandbox", &self.sandbox)
            .field("hooks", &"configured")
            .field("authorization_ledger", &"configured")
            .finish()
    }
}

/// Cohesive construction context for a Bash tool bound to one runtime.
pub(crate) struct BashRuntimeDeps {
    project_root: PathBuf,
    permissions: PermissionManager,
    read_tracker: ReadTracker,
    interaction: Arc<InteractionService>,
    background_tasks: Arc<BackgroundTaskRegistry>,
    terminals: Arc<TerminalRegistry>,
    execution_policy: BashExecutionPolicy,
}

impl BashRuntimeDeps {
    pub(crate) fn new(
        project_root: PathBuf,
        permissions: PermissionManager,
        read_tracker: ReadTracker,
        interaction: Arc<InteractionService>,
        background_tasks: Arc<BackgroundTaskRegistry>,
        terminals: Arc<TerminalRegistry>,
        execution_policy: BashExecutionPolicy,
    ) -> Self {
        Self {
            project_root,
            permissions,
            read_tracker,
            interaction,
            background_tasks,
            terminals,
            execution_policy,
        }
    }
}

impl fmt::Debug for BashRuntimeDeps {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BashRuntimeDeps")
            .field("project_root", &self.project_root)
            .field("permissions", &"configured")
            .field("read_tracker", &"configured")
            .field("interaction", &"configured")
            .field("background_tasks", &"configured")
            .field("terminals", &"configured")
            .field("execution_policy", &self.execution_policy)
            .finish()
    }
}

impl BashTool {
    #[cfg(test)]
    pub fn new(
        project_root: PathBuf,
        permissions: PermissionManager,
        read_tracker: ReadTracker,
        interaction: Arc<InteractionService>,
    ) -> Self {
        Self::with_background_tasks_and_yolo_mode(
            project_root,
            permissions,
            read_tracker,
            interaction,
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::new(),
            CommandSandbox::disabled(),
        )
    }

    #[cfg(test)]
    pub fn with_background_tasks(
        project_root: PathBuf,
        permissions: PermissionManager,
        read_tracker: ReadTracker,
        interaction: Arc<InteractionService>,
        background_tasks: Arc<BackgroundTaskRegistry>,
    ) -> Self {
        Self::with_background_tasks_and_yolo_mode(
            project_root,
            permissions,
            read_tracker,
            interaction,
            background_tasks,
            YoloMode::new(),
            CommandSandbox::disabled(),
        )
    }

    #[cfg(test)]
    pub fn with_background_tasks_and_yolo_mode(
        project_root: PathBuf,
        permissions: PermissionManager,
        read_tracker: ReadTracker,
        interaction: Arc<InteractionService>,
        background_tasks: Arc<BackgroundTaskRegistry>,
        yolo_mode: YoloMode,
        sandbox: CommandSandbox,
    ) -> Self {
        let terminals = Arc::new(TerminalRegistry::with_sandbox(sandbox.clone()));
        let execution_policy = BashExecutionPolicy::new(
            yolo_mode,
            sandbox,
            Arc::new(crate::hooks::HookEngine::disabled()),
            AuthorizationLedger::disabled(),
        );
        Self::from_runtime(BashRuntimeDeps::new(
            project_root,
            permissions,
            read_tracker,
            interaction,
            background_tasks,
            terminals,
            execution_policy,
        ))
    }

    pub(crate) fn for_recheck(deps: BashRuntimeDeps) -> Self {
        Self {
            capability: BashCapability::Recheck,
            ..Self::from_runtime(deps)
        }
    }

    pub(crate) fn from_runtime(deps: BashRuntimeDeps) -> Self {
        let BashRuntimeDeps {
            project_root,
            permissions,
            read_tracker,
            interaction,
            background_tasks,
            terminals,
            execution_policy,
        } = deps;
        let BashExecutionPolicy {
            yolo_mode,
            sandbox,
            hooks,
            authorization_ledger,
            verification_cache,
            verification_scheduler,
            exclusive,
        } = execution_policy;
        let canonical_project_root = project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.clone());
        let shell = crate::util::shell::model_shell();
        Self {
            project_root,
            scoped_http: None,
            canonical_project_root: canonical_project_root.clone(),
            permissions,
            read_tracker,
            interaction,
            background_tasks,
            terminals,
            shell,
            cwd: Arc::new(Mutex::new(canonical_project_root)),
            yolo_mode,
            sandbox,
            output_budget: BashOutputBudget::normal(),
            confined_failures: Arc::new(ConfinedFailures::default()),
            group_answers: Arc::default(),
            hooks,
            authorization_ledger,
            capability: BashCapability::Coding,
            verification_cache,
            verification_scheduler,
            exclusive,
        }
    }

    pub(crate) fn with_scoped_http(mut self, web: Arc<crate::tool::WebFetchTool>) -> Self {
        self.scoped_http = Some(web);
        self
    }

    pub(crate) fn with_shared_session_and_output_budget(
        &self,
        output_budget: BashOutputBudget,
    ) -> Self {
        Self {
            project_root: self.project_root.clone(),
            scoped_http: self.scoped_http.clone(),
            canonical_project_root: self.canonical_project_root.clone(),
            permissions: self.permissions.clone(),
            read_tracker: self.read_tracker.clone(),
            interaction: self.interaction.clone(),
            background_tasks: self.background_tasks.clone(),
            terminals: self.terminals.clone(),
            shell: self.shell.clone(),
            cwd: self.cwd.clone(),
            yolo_mode: self.yolo_mode.clone(),
            sandbox: self.sandbox.clone(),
            output_budget,
            confined_failures: self.confined_failures.clone(),
            // Another agent never uses up answers given to this one.
            group_answers: Arc::default(),
            hooks: self.hooks.clone(),
            authorization_ledger: self.authorization_ledger.clone(),
            capability: self.capability,
            verification_cache: self.verification_cache.clone(),
            verification_scheduler: self.verification_scheduler.clone(),
            exclusive: self.exclusive.clone(),
        }
    }

    /// Bind this session's shared shell state to the restricted planning-mode
    /// capability. This is intentionally a separate instance so coding Bash
    /// keeps its existing surface and policy.
    pub(crate) fn for_planning(&self) -> Self {
        let mut tool = self.with_shared_session_and_output_budget(self.output_budget);
        tool.capability = BashCapability::Planning;
        tool
    }

    fn cache_background_verification(
        &self,
        task_id: String,
        key: VerificationCacheKey,
        timeout_secs: u64,
    ) {
        let background_tasks = self.background_tasks.clone();
        let verification_cache = self.verification_cache.clone();
        let project_root = self.canonical_project_root.clone();
        tokio::spawn(async move {
            let snapshot = match background_tasks
                .wait_for_task(
                    &task_id,
                    Duration::from_secs(timeout_secs.saturating_add(5)),
                )
                .await
            {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::debug!(%error, %task_id, "background verification cache watcher stopped");
                    return;
                }
            };
            if !snapshot.status.is_success() || snapshot.exit_code != Some(0) || snapshot.timed_out
            {
                return;
            }
            if workspace_fingerprint_async(&project_root).await != key.workspace_fingerprint {
                tracing::debug!(%task_id, "background verification changed inputs; skipping cache");
                return;
            }
            verification_cache.lock().await.insert(
                key,
                CachedVerificationOutput {
                    rendered: snapshot.completion_report(),
                    stdout: snapshot.tail,
                    stderr: String::new(),
                    exit_code: snapshot.exit_code,
                    timed_out: snapshot.timed_out,
                    truncation: None,
                },
            );
        });
    }
}

fn bounded_output_base(command: &str) -> Option<&str> {
    let (left, right) = command.trim().rsplit_once('|')?;
    if left.trim_end().ends_with('|') {
        return None;
    }
    let filter = right.split_whitespace().collect::<Vec<_>>();
    let is_bounded_output_filter = match filter.as_slice() {
        ["head" | "tail"] => true,
        ["head" | "tail", count] => compact_line_count(count),
        ["head" | "tail", "-n" | "--lines", count] => line_count(count),
        _ => false,
    };
    is_bounded_output_filter.then(|| left.trim_end())
}

fn compact_line_count(value: &str) -> bool {
    value.strip_prefix("--lines=").is_some_and(line_count)
        || value.strip_prefix(['-', '+']).is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn line_count(value: &str) -> bool {
    let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn command_without_stderr_merge(command: &str) -> &str {
    command
        .strip_suffix("2>&1")
        .map(str::trim_end)
        .unwrap_or(command)
}

fn has_shell_control_operator(command: &str) -> bool {
    command.contains(['|', ';', '&', '\n', '\r', '<', '>'])
}

fn canonical_check_command(command: &str) -> Option<String> {
    let mut base = command.trim();
    if base.contains('|') {
        base = bounded_output_base(base)?;
    }
    base = command_without_stderr_merge(base);
    if has_shell_control_operator(base) {
        return None;
    }
    let mut tokens = base.split_whitespace().peekable();
    if tokens.next() != Some("cargo") || !matches!(tokens.next(), Some("check" | "clippy")) {
        return None;
    }
    let mut normalized = vec!["cargo".to_string()];
    normalized.push(
        base.split_whitespace()
            .nth(1)
            .unwrap_or("check")
            .to_string(),
    );
    while let Some(token) = tokens.next() {
        if token == "--quiet" || token.starts_with("--message-format=") {
            continue;
        }
        if token == "--message-format" {
            let _ = tokens.next();
            continue;
        }
        normalized.push(token.to_string());
    }
    Some(normalized.join(" "))
}

/// Bonsai already bounds and spools shell output, so a final `head`/`tail`
/// filter is redundant for verification commands. Running the direct command
/// also preserves Cargo's exit status instead of reporting the filter's zero.
fn verification_command_without_output_filter(command: &str) -> Option<String> {
    let base = command_without_stderr_merge(bounded_output_base(command).unwrap_or(command));
    if has_shell_control_operator(base) {
        return None;
    }
    let mut tokens = base.split_whitespace();
    if tokens.next() != Some("cargo")
        || !matches!(
            tokens.next(),
            Some("test" | "build" | "bench" | "doc" | "fmt")
        )
    {
        return None;
    }
    Some(base.to_string())
}

pub(crate) fn direct_verification_is_cacheable(command: &str) -> bool {
    let mut tokens = command.split_whitespace();
    if tokens.next() != Some("cargo") {
        return false;
    }
    match tokens.next() {
        Some("test" | "build" | "bench" | "doc") => true,
        // Plain `cargo fmt` writes the workspace. Only its read-only check mode
        // can be reused as verification evidence.
        Some("fmt") => tokens.any(|token| token == "--check"),
        _ => false,
    }
}

fn structured_cargo_command(canonical: &str) -> String {
    if let Some((cargo_args, rustc_args)) = canonical.split_once(" -- ") {
        format!("{cargo_args} --message-format=json --quiet -- {rustc_args}")
    } else {
        format!("{canonical} --message-format=json --quiet")
    }
}

/// Runs [`workspace_fingerprint`] on the blocking pool: the walk touches every
/// file in the project and must not stall an async worker thread.
async fn workspace_fingerprint_async(root: &Path) -> u64 {
    let root = root.to_path_buf();
    // A panicked walk yields a unique value so the cache is never trusted.
    tokio::task::spawn_blocking(move || workspace_fingerprint(&root))
        .await
        .unwrap_or_else(|_| {
            use std::sync::atomic::{AtomicU64, Ordering};
            static POISON: AtomicU64 = AtomicU64::new(0);
            POISON.fetch_add(1, Ordering::Relaxed)
        })
}

fn workspace_fingerprint(root: &Path) -> u64 {
    // Cargo inputs are not confined to `src/`: tests, workspace members,
    // build scripts, and `include_*` data can all change a check result. Walk
    // the project while excluding only VCS/build-output trees; hashing file
    // metadata keeps this cheap enough for each verification lookup.
    let mut paths = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.path() == root || !matches!(entry.file_name().to_str(), Some(".git" | "target"))
        })
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    let mut hasher = DefaultHasher::new();
    for path in paths {
        path.strip_prefix(root).unwrap_or(&path).hash(&mut hasher);
        if let Ok(metadata) = std::fs::metadata(&path) {
            metadata.len().hash(&mut hasher);
            metadata
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

#[async_trait]
impl Tool for BashTool {
    fn verification_command_rewrite(&self, command: &str) -> Option<String> {
        if self.capability != BashCapability::Coding {
            return None;
        }
        canonical_check_command(command)
            .or_else(|| verification_command_without_output_filter(command))
    }

    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::SelfAuthorized
    }

    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        match self.capability {
            BashCapability::Recheck => "Run a configured verification command in a clean checkout.",
            BashCapability::Coding => {
                "Run a shell command from the persistent project cwd. Use workdir instead of a repo `cd`; \
                 supports bounded foreground, background task, PTY, parallel, and approved sandbox-escape modes. \
                 Prefer the built-in grep tool (mode=content, limit caps files) for code search. \
                 Shell pipelines use pipefail where supported. Piping checks to head can interrupt them."
            }
            BashCapability::Planning => {
                "Run a restricted planning command: safe local inspection or approved gh/glab issue and pull/merge-request collaboration. gh/glab resolve from fixed trusted directories or validated collaboration-only PATH entries; local tools never resolve from PATH. Foreground only; shell syntax, redirects, project mutation, and sandbox escape requests are unavailable. Commands follow the session's current sandbox setting."
            }
        }
    }

    fn batch_writer_description(&self, parameter: Option<&str>) -> Option<&'static str> {
        if self.capability == BashCapability::Planning {
            return parameter.is_none().then_some(
                "Foreground only. Safe local inspection (fixed paths) or approved gh/glab issue \
                 and PR/MR collaboration (validated PATH allowed). Session sandbox applies. \
                 No shell syntax, redirects, project mutation or sandbox escape.",
            );
        }
        if self.capability != BashCapability::Coding {
            return None;
        }
        // Keep the original sandbox approval and mode restrictions verbatim.
        Some(match parameter {
            None => {
                "Run shell commands from persistent cwd. Use workdir instead of cd. Prefer grep \
                 (mode=content, limit caps files). Uses pipefail where supported. Piping checks \
                 to head can interrupt them. Sandbox escape requires approval."
            }
            Some("command") => "Shell command (initial cwd is project root)",
            Some("timeout") => {
                "Seconds. Defaults to 45 foreground, 900 background. Use background above 30s."
            }
            Some("workdir") => "Project-relative working directory",
            Some("run_in_background") => "Return a task ID immediately",
            _ => return None,
        })
    }

    fn parallel_policy(&self) -> ParallelPolicy {
        ParallelPolicy::Serialized
    }

    fn parameters_schema(&self) -> serde_json::Value {
        let mut properties = vec![
            (
                "command",
                string_property(
                    "Command to execute in the persistent cwd (initially the project root).",
                ),
            ),
            (
                "timeout",
                bounded_integer_property(
                    if self.capability == BashCapability::Planning {
                        "Foreground timeout in seconds (default: 45)"
                    } else {
                        "Timeout in seconds (foreground default: 45; background default: 900; max: 900). Use background for work expected to take over 30 seconds."
                    },
                    Some(1),
                    Some(MAX_TIMEOUT_SECS as i64),
                ),
            ),
            (
                "workdir",
                string_property("Optional project-relative working directory"),
            ),
            (
                "parallel",
                boolean_property(
                    "Run with sibling parallel:true calls; does not update persistent cwd",
                ),
            ),
            (
                "run_in_background",
                boolean_property("Return a background task ID immediately (default timeout: 900s)"),
            ),
            (
                "interactive",
                boolean_property(
                    "Return a PTY ID; incompatible with parallel, background, or escape",
                ),
            ),
            (
                "escape_sandbox",
                boolean_property(if self.interaction.is_noninteractive() {
                    "Foreground non-PTY only. This session cannot prompt for new sandbox approvals."
                } else {
                    "Request approval to run outside the sandbox; foreground non-PTY only"
                }),
            ),
        ];
        if self.capability == BashCapability::Planning {
            properties.truncate(3);
        }
        closed_object(properties, &["command"])
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        self.execute_inner(args, None).await
    }

    async fn execute_with_context(
        &self,
        args: serde_json::Value,
        context: ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.execute_inner(args, Some(context)).await
    }

    async fn execution_cwd(&self, args: &serde_json::Value) -> Option<PathBuf> {
        let args = serde_json::from_value::<BashArgs>(args.clone()).ok()?;
        self.resolve_workdir(args.workdir.as_deref()).await.ok()
    }

    async fn runs_without_asking(&self, args: &serde_json::Value) -> bool {
        let Ok(args) = serde_json::from_value::<BashArgs>(args.clone()) else {
            return false;
        };
        let Ok(prepared) = self.prepare_command(&args).await else {
            return false;
        };
        matches!(prepared.mode, RunMode::Foreground)
            && !prepared.escape_sandbox
            && prepared.planning_command.is_none()
            && self.command_runs_without_asking(&prepared)
    }

    async fn ask_together(
        &self,
        calls: &[serde_json::Value],
        origin: Option<&str>,
        cancellation: &CancellationToken,
    ) {
        self.ask_about_group(calls, origin, cancellation).await;
    }

    fn withdraw_shared_answers(&self, which: crate::tool::SharedAnswers) {
        self.group_answers.withdraw(which);
    }
}

#[derive(Debug)]
enum RunMode {
    Foreground,
    Interactive,
    Background,
}

#[derive(Debug)]
struct PreparedCommand {
    mode: RunMode,
    parallel: bool,
    escape_sandbox: bool,
    timeout_secs: u64,
    cwd: PathBuf,
    requested_command: String,
    command: String,
    planning_command: Option<planning::PlanningCommand>,
    canonical_check: Option<String>,
    direct_verification: Option<String>,
    analysis: CommandAnalysis,
}

#[derive(Debug)]
struct CommandAuthorization {
    decision: CommandDecision,
    escape_needed: bool,
    escape_auto_declined: bool,
}

#[derive(Debug)]
struct Confinement {
    confined: bool,
    network_denied: bool,
    escape: EscapeApproval,
    guidance: EscapeGuidance,
}

/// Guidance only. The permission gate still decides whether a command may run.
#[derive(Debug)]
enum EscapeGuidance {
    NoPrompt,
    Ask,
    RetryAfterDecline,
}

impl BashTool {
    async fn execute_inner(
        &self,
        args: serde_json::Value,
        context: Option<ToolExecutionContext>,
    ) -> Result<ToolOutput> {
        let args: BashArgs = parse_args("bash tool", args)?;
        let prepared = self.prepare_command(&args).await?;
        let PreparedCommand {
            ref command,
            ref cwd,
            ref requested_command,
            parallel,
            escape_sandbox,
            ref planning_command,
            ..
        } = prepared;
        let origin = context.as_ref().and_then(|ctx| ctx.origin());
        if let Some(output) = self.try_https_read(&prepared, context.as_ref()).await? {
            return Ok(output);
        }
        let CommandAuthorization {
            decision,
            escape_needed,
            escape_auto_declined,
        } = self.authorize_prepared(&prepared, origin).await?;
        self.run_pre_bash_hook(command, context.as_ref()).await?;
        let combined_escape = match &decision {
            CommandDecision::Standard(escape) => *escape,
            CommandDecision::Similar(key) => {
                self.validate_family(&prepared, key).await?;
                EscapeApproval::None
            }
        };

        if matches!(prepared.mode, RunMode::Foreground)
            && !escape_sandbox
            && args.timeout.is_none()
            && planning_command.is_none()
            && let Some(context) = &context
            && let Some(result) = self
                .execute_native_inspection(command, cwd, parallel, context)
                .await?
        {
            return Ok(result);
        }

        let verification_cache_key = self.command_cache_key(&prepared).await;
        if !escape_sandbox
            && !matches!(prepared.mode, RunMode::Interactive)
            && let Some(key) = verification_cache_key.as_ref()
            && let Some(cached) = self.verification_cache.lock().await.get(key).cloned()
        {
            return Ok(cached_verification_output(requested_command, cached));
        }

        // A command that needed both approvals already received them in the
        // combined modal. Otherwise resolve cached or
        // standalone sandbox authorization now.
        let escape = if combined_escape.escaped() {
            combined_escape
        } else if escape_needed {
            self.authorize_escape(&prepared, origin).await?
        } else {
            EscapeApproval::None
        };

        if escape.escaped() {
            self.ensure_not_denied(cwd, command, &prepared.analysis)?;
        }
        if matches!(escape, EscapeApproval::Cached | EscapeApproval::Session) {
            anyhow::ensure!(
                !self.escape_requires_prompt(cwd, command),
                "Sandbox escape revoked before execution"
            );
        }
        if let CommandDecision::Similar(key) = &decision {
            self.validate_family(&prepared, key).await?;
        }
        self.dispatch_command(
            prepared,
            escape,
            escape_auto_declined,
            verification_cache_key,
            context,
        )
        .await
    }

    async fn dispatch_command(
        &self,
        prepared: PreparedCommand,
        escape: EscapeApproval,
        escape_auto_declined: bool,
        verification_cache_key: Option<VerificationCacheKey>,
        context: Option<ToolExecutionContext>,
    ) -> Result<ToolOutput> {
        let PreparedCommand {
            ref command,
            ref cwd,
            timeout_secs,
            ..
        } = prepared;
        // Waiting comes before the command starts, so it never counts towards
        // the command's own time limit.
        let resources = self
            .exclusive
            .needed_by(prepared.analysis.permission_commands());
        anyhow::ensure!(
            resources.is_empty() || !matches!(prepared.mode, RunMode::Interactive),
            "This command uses '{}', which only one command may use at a time. Run it without interactive.",
            resources.join("', '")
        );
        let held = self
            .exclusive
            .hold(&resources, |name| {
                if let Some(context) = &context {
                    context
                        .sink()
                        .status(&format!("Waiting for '{name}', in use by another command"));
                }
            })
            .await?;
        match prepared.mode {
            RunMode::Interactive => {
                self.start_interactive_terminal(command, cwd, timeout_secs, context.as_ref())
                    .await
            }
            RunMode::Background => {
                self.start_background_command(
                    command,
                    cwd,
                    timeout_secs,
                    verification_cache_key,
                    context.as_ref(),
                    held,
                )
                .await
            }
            RunMode::Foreground => {
                let output = self
                    .execute_foreground(
                        prepared,
                        escape,
                        escape_auto_declined,
                        verification_cache_key,
                        context,
                    )
                    .await;
                drop(held);
                output
            }
        }
    }

    async fn prepare_command(&self, args: &BashArgs) -> Result<PreparedCommand> {
        if args.command.is_empty() {
            anyhow::bail!("command is required");
        }

        let run_in_background = args.run_in_background.unwrap_or(false);
        let interactive = args.interactive.unwrap_or(false);
        let parallel = args.parallel.unwrap_or(false);
        let escape_sandbox = args.escape_sandbox.unwrap_or(false);
        anyhow::ensure!(
            !(crate::tool::repair_scope::active()
                && (interactive || run_in_background || escape_sandbox)),
            "A PR repair can run foreground commands only. Omit interactive, run_in_background and escape_sandbox."
        );
        check_mode_combination(interactive, run_in_background, parallel, escape_sandbox)?;
        let timeout_secs = effective_timeout_secs(args.timeout, run_in_background || interactive);
        let cwd = self.resolve_workdir(args.workdir.as_deref()).await?;
        let requested_command = if self.capability == BashCapability::Recheck {
            args.command.clone()
        } else {
            self.normalize_redundant_leading_cd(&args.command, &cwd)
                .await
        };
        let planning_command = (self.capability == BashCapability::Planning)
            .then(|| {
                classify_planning_command_in(&requested_command, Some(&self.canonical_project_root))
            })
            .transpose()?;
        if planning_command.is_some()
            && (run_in_background || interactive || parallel || escape_sandbox)
        {
            anyhow::bail!(
                "planning Bash only supports foreground commands; background, interactive, parallel, and sandbox escape requests are unavailable"
            );
        }
        let canonical_check = (self.capability == BashCapability::Coding)
            .then(|| canonical_check_command(&requested_command))
            .flatten();
        let direct_verification = (self.capability == BashCapability::Coding)
            .then(|| verification_command_without_output_filter(&requested_command))
            .flatten();
        let command = planning_command
            .as_ref()
            .map(|command| command.command().to_string())
            .or_else(|| canonical_check.as_deref().map(structured_cargo_command))
            .or(direct_verification.clone())
            .unwrap_or_else(|| requested_command.clone());
        let analysis = analyze_command(&command);

        let mode = if interactive {
            RunMode::Interactive
        } else if run_in_background {
            RunMode::Background
        } else {
            RunMode::Foreground
        };
        Ok(PreparedCommand {
            mode,
            parallel,
            escape_sandbox,
            timeout_secs,
            cwd,
            requested_command,
            command,
            planning_command,
            canonical_check,
            direct_verification,
            analysis,
        })
    }

    async fn authorize_prepared(
        &self,
        prepared: &PreparedCommand,
        origin: Option<&str>,
    ) -> Result<CommandAuthorization> {
        let PreparedCommand {
            ref command,
            ref cwd,
            ref analysis,
            escape_sandbox,
            ref planning_command,
            ..
        } = *prepared;
        // Serialize related variants at the same scope as the offered grant.
        // Keep the exact gate too, including for non-eligible execution modes.
        let family = self.command_family(prepared).await;
        let _family_guard = match &family {
            Some(family) => Some(self.interaction.approval_lock(&family.key).await),
            None => None,
        };
        let _exact_guard = self
            .interaction
            .approval_lock(&crate::permissions::fingerprint(cwd, command))
            .await;
        if let Some(family) = &family {
            anyhow::ensure!(
                self.command_family(prepared)
                    .await
                    .is_some_and(|current| current.key == family.key),
                "Command scope changed while awaiting approval"
            );
        }
        // Resolve whether this call genuinely needs to leave confinement before
        // command authorization. When both gates would prompt, the command gate
        // absorbs the escape into one sandbox-warning decision.
        let escape_requested = escape_sandbox && self.sandbox.is_active();
        let escape_auto_declined = escape_requested
            && (escape_is_unnecessary(analysis) || self.confined_inspection(prepared))
            && !self
                .confined_failures
                .take(cwd, &self.escape_key(cwd, command));
        if escape_auto_declined {
            tracing::debug!(
                command = %command,
                "declining unnecessary sandbox escape: workspace-only command"
            );
        }
        let escape_needed = escape_requested && !escape_auto_declined;
        // An escape approved earlier leaves the sandbox without a new prompt,
        // so it never counts as confined.
        let confinement = if escape_needed {
            crate::tool::risk::Confinement::Open
        } else {
            self.sandbox_confinement()
        };
        let command_approval_request = if escape_needed && self.escape_requires_prompt(cwd, command)
        {
            CommandApprovalRequest::CommandAndSandbox
        } else if escape_needed {
            CommandApprovalRequest::EscapedCommand(family.as_ref())
        } else {
            CommandApprovalRequest::CommandOnly(family.as_ref())
        };

        let decision = if let Some(planning_command) = planning_command {
            self.authorize_planning_command(cwd, command, analysis, planning_command, origin)
                .await?;
            CommandDecision::Standard(EscapeApproval::None)
        } else {
            self.authorize_command(
                cwd,
                command,
                analysis,
                origin,
                command_approval_request,
                confinement,
            )
            .await?
        };

        Ok(CommandAuthorization {
            decision,
            escape_needed,
            escape_auto_declined,
        })
    }

    fn command_runs_without_asking(&self, prepared: &PreparedCommand) -> bool {
        let PreparedCommand {
            command,
            cwd,
            analysis,
            ..
        } = prepared;
        self.is_unasked(cwd, command, analysis, self.sandbox_confinement())
    }

    /// How closely the sandbox holds a command that does not leave it.
    fn sandbox_confinement(&self) -> crate::tool::risk::Confinement {
        use crate::tool::risk::Confinement;

        if self.sandbox.process_network_denied() {
            Confinement::Offline
        } else if self.sandbox.is_active()
            && self.sandbox.network_mode() == crate::sandbox::NetworkMode::Allow
        {
            Confinement::Networked
        } else {
            Confinement::Open
        }
    }

    async fn command_cache_key(&self, prepared: &PreparedCommand) -> Option<VerificationCacheKey> {
        if crate::tool::repair_scope::active() {
            return None;
        }
        let PreparedCommand {
            canonical_check,
            direct_verification,
            cwd,
            ..
        } = prepared;
        let cacheable_command = canonical_check.as_ref().or_else(|| {
            direct_verification
                .as_ref()
                .filter(|command| direct_verification_is_cacheable(command))
        });
        match cacheable_command {
            Some(canonical) => Some(VerificationCacheKey {
                cwd: cwd.clone(),
                command: canonical.clone(),
                workspace_fingerprint: workspace_fingerprint_async(&self.canonical_project_root)
                    .await,
            }),
            None => None,
        }
    }

    async fn run_foreground(
        &self,
        prepared: &PreparedCommand,
        escape: EscapeApproval,
        context: Option<ToolExecutionContext>,
    ) -> Result<CommandResult> {
        let PreparedCommand {
            ref command,
            ref cwd,
            timeout_secs,
            ref planning_command,
            ref canonical_check,
            ref direct_verification,
            ..
        } = *prepared;
        // A recognized, single Cargo verification command may be coordinated
        // with other Bonsai processes; everything else keeps ordinary execution.
        if let EscapeApproval::Similar(access) = escape {
            self.validate_sandbox_family(prepared, access).await?;
        }
        let schedulable = self.verification_scheduler.is_some()
            && !matches!(escape, EscapeApproval::Similar(_))
            && planning_command.is_none()
            && canonical_check.is_none()
            && direct_verification.is_some();
        let scheduled = if schedulable {
            self.run_scheduled_verification(
                command,
                cwd,
                timeout_secs,
                escape.escaped(),
                context.clone(),
            )
            .await
        } else {
            None
        };

        match scheduled {
            Some(result) => result,
            None => {
                let access = ProcessAccess::from_approval(escape, planning_command.as_ref());
                let answers_itself =
                    matches!(access, ProcessAccess::Inherit | ProcessAccess::Offline)
                        && self.sandbox.process_network_denied();
                let replayed = if answers_itself {
                    let cancelled = context
                        .as_ref()
                        .and_then(ToolExecutionContext::cancellation_token)
                        .unwrap_or_default();
                    tokio::select! {
                        biased;
                        () = cancelled.cancelled() => anyhow::bail!("command cancelled"),
                        replayed = self.replay_loopback_read(command) => replayed?,
                    }
                } else {
                    None
                };
                self.run_command(CommandRunSpec {
                    command: replayed
                        .as_ref()
                        .map_or(command.as_str(), |replayed| &replayed.command),
                    cwd,
                    timeout_secs,
                    access,
                    context,
                    cancellation: None,
                })
                .await
            }
        }
    }

    async fn execute_foreground(
        &self,
        prepared: PreparedCommand,
        escape: EscapeApproval,
        escape_auto_declined: bool,
        verification_cache_key: Option<VerificationCacheKey>,
        context: Option<ToolExecutionContext>,
    ) -> Result<ToolOutput> {
        let formatter_reads = self
            .fresh_reads_a_formatter_may_touch(&prepared.command)
            .await;
        let result = self
            .run_foreground(&prepared, escape, context.clone())
            .await?;
        // A scheduler error can discard a produced attempt and retry locally.
        // Report only the attempt supplying this result, never a shared replay.
        if let Some(execution) = result.execution
            && let Some(measurement) = context
                .as_ref()
                .and_then(|ctx| ctx.command_execution.as_ref())
        {
            let _ = measurement.set(execution);
        }
        let output = self
            .finish_foreground(
                &prepared,
                result,
                escape,
                escape_auto_declined,
                formatter_reads,
                context.as_ref(),
            )
            .await;
        let PreparedCommand {
            escape_sandbox,
            planning_command,
            ..
        } = prepared;
        if !escape_sandbox
            && matches!(output.exit_code, Some(0))
            && !output.timed_out
            && let Some(key) = verification_cache_key
        {
            self.remember_verification_success(key, &output).await;
        }

        if planning_command
            .as_ref()
            .is_some_and(|command| command.permits_network())
        {
            return Ok(remote_cli_output(&output));
        }

        Ok(ToolOutput::Command {
            rendered: output.rendered,
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: output.exit_code,
            timed_out: output.timed_out,
            truncation: output.truncation,
        })
    }

    async fn finish_foreground(
        &self,
        prepared: &PreparedCommand,
        result: CommandResult,
        escape: EscapeApproval,
        escape_auto_declined: bool,
        formatter_reads: Vec<PathBuf>,
        context: Option<&ToolExecutionContext>,
    ) -> CachedVerificationOutput {
        let PreparedCommand {
            ref command,
            ref requested_command,
            ref cwd,
            ref canonical_check,
            ..
        } = *prepared;
        let CommandResult {
            mut stdout,
            mut stderr,
            mut body,
            truncation,
            mut exit_code,
            timed_out,
            mut summary,
            execution: _,
            confined,
            network_denied,
            cargo_output,
        } = result;
        let nothing_matched = exit_code == Some(1)
            && !timed_out
            && stderr.is_empty()
            && command::ends_in_read_only_search(command);
        if nothing_matched
            || exit_code == Some(141) && !timed_out && command::ends_in_read_only_head(command)
        {
            exit_code = Some(0);
            summary.exit_code = exit_code;
        }
        if nothing_matched && body.trim().is_empty() {
            body = "No matches.".to_string();
        }
        if canonical_check.is_some() {
            body = cargo_output.unwrap_or_else(|| {
                crate::tool::cargo_output::format_cargo_json_for_bash(&stdout, &stderr)
            });
            stdout = body.clone();
            stderr.clear();
        }

        self.run_post_bash_hooks(command, exit_code, &body, context)
            .await;

        // Remember sandbox-shaped confined failures so a follow-up
        // escape_sandbox=true retry for this exact command reaches the real
        // approval prompt instead of being auto-declined again.
        if confined
            && !timed_out
            && matches!(exit_code, Some(code) if code != 0)
            && failure_looks_sandbox_related(&body, network_denied)
        {
            let key = self.escape_key(cwd, command);
            self.confined_failures.record(cwd, &key);
            if escape == EscapeApproval::Similar(SandboxAccess::Network) {
                self.confined_failures
                    .record(cwd, &format!("network-only:{key}"));
            }
        }

        let mut rendered = Self::finalize_foreground(
            requested_command,
            &body,
            exit_code,
            timed_out,
            Confinement {
                confined,
                network_denied,
                escape,
                guidance: if self.interaction.is_noninteractive()
                    || self.capability == BashCapability::Planning
                {
                    EscapeGuidance::NoPrompt
                } else if escape_auto_declined {
                    EscapeGuidance::RetryAfterDecline
                } else {
                    EscapeGuidance::Ask
                },
            },
            &summary,
        );
        if command != requested_command {
            rendered = format!(
                "[Executed command: {}]\nThe requested command was adjusted before execution.\n\n{rendered}",
                compact_summary_line(command)
            );
        }

        self.update_shell_state(prepared, formatter_reads, &stdout, exit_code, &mut rendered)
            .await;
        CachedVerificationOutput {
            rendered,
            stdout,
            stderr,
            exit_code,
            timed_out,
            truncation,
        }
    }

    async fn update_shell_state(
        &self,
        prepared: &PreparedCommand,
        formatter_reads: Vec<PathBuf>,
        stdout: &str,
        exit_code: Option<i32>,
        rendered: &mut String,
    ) {
        let PreparedCommand {
            ref cwd,
            ref analysis,
            parallel,
            ..
        } = *prepared;
        let stale = self.reads_changed_since(formatter_reads).await;
        if let Some(note) = stale_read_evidence_note(&stale) {
            Self::push_paragraph(rendered, &note);
        }

        self.mark_read_files(cwd, analysis, stdout, exit_code).await;
        // Parallel-mode calls do not update the persistent shell `cwd` —
        // the model is asserting no `cd` in exchange for concurrent
        // execution. Updating here would race with other in-flight calls.
        if !parallel {
            self.update_cwd(cwd, analysis.permission_command()).await;
        }
        // Make persistent cwd drift visible while it lasts: `cd` persists
        // across bash calls, and models that forget this misread the next
        // failure as path/sandbox trouble (observed live: several recovery
        // rounds re-deriving "the cwd changed"). One line, only while the
        // tracked cwd is away from the project root.
        let persistent_cwd = self.cwd.lock().await.clone();
        if let Some(note) = persistent_cwd_note(&persistent_cwd, &self.canonical_project_root) {
            Self::push_paragraph(rendered, &note);
        }
    }

    /// Block the call when a pre-bash hook says so; surface hook warnings.
    async fn run_pre_bash_hook(
        &self,
        command: &str,
        context: Option<&ToolExecutionContext>,
    ) -> Result<()> {
        let pre_outcome = self
            .hooks
            .fire(
                crate::hooks::HookEvent::PreBash,
                crate::hooks::HookContext {
                    tool_name: Some("bash"),
                    command: Some(command),
                    ..Default::default()
                },
            )
            .await;
        emit_hook_warnings(context, &pre_outcome.warnings);
        if let crate::hooks::HookDecision::Block { reason } = pre_outcome.decision {
            anyhow::bail!(reason);
        }
        Ok(())
    }

    /// Start `command` in an observed PTY the model drives with the terminal
    /// tool.
    async fn start_interactive_terminal(
        &self,
        command: &str,
        cwd: &Path,
        timeout_secs: u64,
        context: Option<&ToolExecutionContext>,
    ) -> Result<ToolOutput> {
        let notify_spawn = || {
            if let Some(context) = context {
                context.sink().command_spawned(context.tool_call_id());
            }
        };
        let terminal = self
            .terminals
            .start_observed(
                &self.shell,
                command,
                cwd,
                timeout_secs,
                context.map(|context| context.tool_call_id().to_string()),
                Some(&notify_spawn),
            )
            .await?;
        let message = format!(
            "Started interactive terminal {} (timeout {}s) in {}. Use the terminal tool to read, send bounded non-secret input, resize, interrupt, or stop it.",
            terminal.id,
            timeout_secs,
            cwd.display()
        );
        Ok(ToolOutput::BackgroundTaskStarted {
            task_id: terminal.id,
            message,
        })
    }

    /// Start `command` as a background task; a cacheable verification records
    /// its result when the task finishes.
    async fn start_background_command(
        &self,
        command: &str,
        cwd: &Path,
        timeout_secs: u64,
        verification_cache_key: Option<VerificationCacheKey>,
        context: Option<&ToolExecutionContext>,
        held: Vec<FileLock>,
    ) -> Result<ToolOutput> {
        let notify_spawn = || {
            if let Some(context) = context {
                context.sink().command_spawned(context.tool_call_id());
            }
        };
        let task = self
            .background_tasks
            .start_observed(&self.shell, command, cwd, timeout_secs, Some(&notify_spawn))
            .await?;
        if let Some(key) = verification_cache_key {
            self.cache_background_verification(task.id.clone(), key, timeout_secs);
        }
        if !held.is_empty() {
            let (tasks, id) = (self.background_tasks.clone(), task.id.clone());
            let limit = Duration::from_secs(timeout_secs.saturating_add(5));
            tokio::spawn(async move {
                if let Err(error) = tasks.wait_for_task(&id, limit).await {
                    tracing::debug!(%error, task = %id, "stopped waiting for a background task");
                }
                drop(held);
            });
        }
        let message = format!(
            "Started background task {} (timeout {}s) in {}",
            task.id,
            timeout_secs,
            cwd.display()
        );
        Ok(ToolOutput::BackgroundTaskStarted {
            task_id: task.id,
            message,
        })
    }

    /// Project files read and still unchanged, when `command` may run a
    /// formatter that rewrites them.
    async fn fresh_reads_a_formatter_may_touch(&self, command: &str) -> Vec<PathBuf> {
        let mut formatter_reads = Vec::new();
        if command::may_format_files(command) {
            for path in self
                .read_tracker
                .paths_within(&self.canonical_project_root)
                .await
            {
                if self.read_tracker.is_unchanged_since_read(&path).await {
                    formatter_reads.push(path);
                }
            }
        }
        formatter_reads
    }

    /// Project-relative display paths of `reads` changed since they were read.
    async fn reads_changed_since(&self, reads: Vec<PathBuf>) -> Vec<String> {
        let mut stale = Vec::new();
        for path in reads {
            if !self.read_tracker.is_unchanged_since_read(&path).await {
                stale.push(
                    path.strip_prefix(&self.canonical_project_root)
                        .unwrap_or(&path)
                        .display()
                        .to_string(),
                );
            }
        }
        stale
    }

    /// Associate a success only with the exact inputs it observed. Cargo.lock
    /// rewrites or concurrent editor changes conservatively invalidate this
    /// run instead of caching old evidence under the post-command workspace.
    async fn remember_verification_success(
        &self,
        key: VerificationCacheKey,
        output: &CachedVerificationOutput,
    ) {
        if workspace_fingerprint_async(&self.canonical_project_root).await
            == key.workspace_fingerprint
        {
            self.verification_cache
                .lock()
                .await
                .insert(key, output.clone());
        }
    }

    async fn run_post_bash_hooks(
        &self,
        command: &str,
        exit_code: Option<i32>,
        body: &str,
        context: Option<&ToolExecutionContext>,
    ) {
        let excerpt = crate::hooks::truncate_excerpt(body);
        let outcome = self
            .hooks
            .fire(
                crate::hooks::HookEvent::PostBash,
                crate::hooks::HookContext {
                    tool_name: Some("bash"),
                    command: Some(command),
                    exit_code,
                    output_excerpt: Some(&excerpt),
                    ..Default::default()
                },
            )
            .await;
        emit_hook_warnings(context, &outcome.warnings);
    }

    /// Assemble the model-visible rendering of a finished foreground command:
    /// exit-code frame, failure summary, sandbox-escape audit/nudge, and the
    /// command-summary footer. Pure string assembly — unit-testable without
    /// spawning a process.
    fn finalize_foreground(
        command: &str,
        body: &str,
        exit_code: Option<i32>,
        timed_out: bool,
        confinement: Confinement,
        summary: &CommandSummary,
    ) -> String {
        let mut rendered = Self::frame_output(body, exit_code, timed_out);
        if let Some(failure) = Self::failure_summary(command, body, exit_code, timed_out) {
            rendered = if rendered.is_empty() {
                failure
            } else {
                format!("{failure}\n\n{rendered}")
            };
        }
        if !timed_out && let Some(hint) = shell_failure_hint(command, body, exit_code) {
            Self::push_paragraph(&mut rendered, hint);
        }
        Self::append_confinement_guidance(
            &mut rendered,
            command,
            body,
            exit_code,
            timed_out,
            confinement,
        );
        const SHORT_OUTPUT_LINES: usize = 10;
        if exit_code != Some(0)
            || timed_out
            || summary.saved_output.is_some()
            || summary.masked_shell_error.is_some()
            || summary.stderr_bytes != 0
            || body.lines().nth(SHORT_OUTPUT_LINES).is_some()
        {
            Self::push_paragraph(&mut rendered, &summary.footer(command));
        }
        rendered
    }
    fn append_confinement_guidance(
        rendered: &mut String,
        command: &str,
        body: &str,
        exit_code: Option<i32>,
        timed_out: bool,
        confinement: Confinement,
    ) {
        let Confinement {
            escape,
            confined,
            network_denied,
            guidance,
        } = confinement;
        match escape {
            EscapeApproval::None | EscapeApproval::Similar(SandboxAccess::Network) => {
                // Soft nudge: a confined command failed *because the sandbox
                // blocked it*. Gated on a denial signature in the output, not on
                // failure alone — otherwise every ordinary non-zero exit (a
                // failing test, a clippy warning under a `git commit` pre-commit
                // hook, a bad path) told the model to escape, and it would burn a
                // user escape-approval on a command the sandbox never touched
                // (writes to `.git/` and the workspace succeed confined). See
                // `failure_looks_sandbox_related`.
                if confined
                    && !timed_out
                    && matches!(exit_code, Some(code) if code != 0)
                    && failure_requires_privileges(body)
                {
                    // Checked first and *instead of* the escape nudge: escaping
                    // does not make a root-requiring command runnable either (an
                    // unconfined child still has no terminal to answer a password
                    // prompt), so steering the model to `escape_sandbox=true`
                    // would just burn an approval and fail the same way.
                    Self::push_paragraph(rendered, PRIVILEGE_ESCALATION_HINT);
                } else if confined
                    && !timed_out
                    && matches!(exit_code, Some(code) if code != 0)
                    && failure_looks_sandbox_related(body, network_denied)
                {
                    let nudge = match guidance {
                        EscapeGuidance::NoPrompt => {
                            "The sandbox may have blocked this operation. This session cannot request new sandbox approvals. Use a permitted alternative or report the blocked step and continue independent checks."
                        }
                        EscapeGuidance::RetryAfterDecline => {
                            "The sandbox may have blocked this operation. The previous request was declined as workspace-only. If needed, retry with escape_sandbox=true to reach the approval prompt."
                        }
                        EscapeGuidance::Ask => {
                            "The sandbox may have blocked this operation. If it legitimately needs writes outside the project root or network access, retry with escape_sandbox=true."
                        }
                    };
                    Self::push_paragraph(rendered, nudge);
                }
            }
            scope => {
                // Structured audit on every escaped run (incl. cached). The visible
                // transcript banner is emitted by the TUI escalation handler.
                tracing::warn!(
                    command = %command,
                    grant = scope.label(),
                    "bash command ran outside the sandbox (approved escape)"
                );
            }
        }
    }
}

fn shell_failure_hint(command: &str, body: &str, exit_code: Option<i32>) -> Option<&'static str> {
    let code = exit_code.filter(|code| *code != 0)?;
    // With pipefail, a short reader can terminate a producer before it finishes.
    // Keep the actual exit status. Never assume a partial check passed.
    if code == 141 {
        let segments = command::verification_shell_segments(command)?;
        return segments.iter().any(|part| {
            part.piped_input && part.arguments.first().is_some_and(|name| name == "head")
        }).then_some("Exit 141 may mean head closed the pipe early (SIGPIPE). For checks, inspect saved output or use a filter that reads to the end, such as sed -n '1,40p'.");
    }
    let body = body.to_ascii_lowercase();
    if code != 127 && !body.contains("command not found") && !body.contains("not recognized as") {
        return None;
    }
    let missing = |name: &str| {
        body.lines().any(|line| {
            (line.contains("command not found")
                || line.contains("not recognized as")
                || (code == 127 && line.contains("not found")))
                && line
                    .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
                    .any(|word| word == name)
        })
    };
    if missing("rg") || missing("ripgrep") {
        return Some(
            "`rg` is unavailable. Use the built-in grep tool with pattern, path and mode=content. It accepts a file limit and returns empty searches normally.",
        );
    }
    if missing("fd") {
        return Some("`fd` is unavailable. Use the built-in glob tool for path searches.");
    }
    if missing("sqlite3") {
        return Some(
            "`sqlite3` is unavailable. The project-context data-surfaces note lists the Bonsai database path and key tables; use an installed SQLite-capable project tool instead of guessing columns.",
        );
    }
    if missing("jq") {
        return Some(
            "`jq` is unavailable; narrow the producer output or use a project-native parser.",
        );
    }
    None
}

impl BashTool {
    /// Frame the combined command body. The command summary footer is appended
    /// separately so it remains the final parseable section.
    fn frame_output(body: &str, exit_code: Option<i32>, timed_out: bool) -> String {
        let mut result = body.to_string();

        if result.is_empty() && !timed_out && matches!(exit_code, Some(0)) {
            result.push_str("Command completed successfully (no output)");
        }

        result
    }

    fn failure_summary(
        command: &str,
        body: &str,
        exit_code: Option<i32>,
        timed_out: bool,
    ) -> Option<String> {
        if !timed_out && !matches!(exit_code, Some(code) if code != 0) {
            return None;
        }

        let mut lines = vec![
            "[Command failure summary]".to_string(),
            format!("command: {}", compact_summary_line(command)),
            format!(
                "exit_code: {}",
                exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "none".to_string())
            ),
            format!("timed_out: {timed_out}"),
        ];
        let excerpt =
            diagnostic_excerpt_lines(body, FAILURE_SUMMARY_LINES, FAILURE_SUMMARY_LINE_CHARS);
        if !excerpt.is_empty() {
            lines.push("diagnostic_excerpt:".to_string());
            lines.extend(excerpt);
        }
        Some(lines.join("\n"))
    }

    fn push_paragraph(result: &mut String, text: &str) {
        if !result.is_empty() {
            result.push_str("\n\n");
        }
        result.push_str(text);
    }

    async fn mark_read_files(
        &self,
        cwd: &Path,
        analysis: &CommandAnalysis,
        stdout: &str,
        exit_code: Option<i32>,
    ) {
        let mut read_paths = extract_read_paths(analysis, stdout);
        if read_paths.is_empty() {
            read_paths = extract_combined_read_paths(analysis, exit_code == Some(0));
        }
        for operand in read_paths {
            self.mark_read_path(cwd, &operand.path, operand.full_coverage)
                .await;
        }
    }

    async fn mark_read_path(&self, cwd: &Path, path: &str, full_coverage: bool) {
        if path.trim().is_empty() || path.contains('*') || path.contains('?') || path.contains('[')
        {
            return;
        }

        let path = Path::new(path);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };

        if let Ok(canonical) = tokio::fs::canonicalize(&path).await
            && canonical.starts_with(&self.canonical_project_root)
            && tokio::fs::metadata(&canonical)
                .await
                .map(|meta| meta.is_file())
                .unwrap_or(false)
        {
            // `head`/`tail`/`grep` only showed a window or the matching lines, so
            // they mark partial coverage — the read still satisfies `edit`
            // (content-addressed) but not a whole-file `write` (P4). `cat` stays
            // full.
            if full_coverage {
                self.read_tracker.mark_read(&canonical).await;
            } else {
                self.read_tracker.mark_read_partial(&canonical).await;
            }
        }
    }
}

/// Model-facing guidance for a confined command that tried to become root.
const PRIVILEGE_ESCALATION_HINT: &str = "This failed while confined to the sandbox because the command needs root: privilege escalation (sudo, pkexec, polkit) cannot work confined, since the sandbox runs the command in a user namespace the host's authentication service cannot identify, and a password prompt has no terminal to read from. Do not retry this confined, and do not retry it with escape_sandbox=true — an escaped child still has no terminal for a password. If the command genuinely needs root, tell the user and let them run it themselves (or have them approve turning the sandbox off with /sandbox off). Otherwise find a non-privileged way to do the work.";

/// Whether a confined command's failure output carries a signature of the
/// sandbox itself blocking it — an OS write denial or a denied-network error.
/// Only these should steer the model toward `escape_sandbox`; every other
/// non-zero exit (lint/test failure, missing path, non-sandbox auth error) is a
/// real failure that escaping cannot fix. Kept deliberately narrow: false
/// negatives just withhold a nudge (the tool schema still documents escape),
/// whereas the old always-nudge trained the model to escape on any failure.
///
/// Signatures span both backends: macOS Seatbelt surfaces write and network
/// denials as EPERM ("operation not permitted"); Linux Bubblewrap surfaces a
/// read-only bind as EROFS ("read-only file system") and other blocks as EACCES
/// ("permission denied"). The DNS/route strings catch denied network egress,
/// which fails before any connection when resolution or routing is walled off.
fn failure_looks_sandbox_related(body: &str, network_denied: bool) -> bool {
    const FILE: &[&str] = &[
        "operation not permitted",
        "read-only file system",
        "permission denied",
    ];
    const NETWORK: &[&str] = &[
        "could not resolve host",
        "couldn't resolve host",
        "temporary failure in name resolution",
        "network is unreachable",
        "no route to host",
        // Landlock refuses the connection itself, after name resolution.
        "could not connect to server",
        "couldn't connect to server",
        "connect eacces",
    ];
    let lower = body.to_ascii_lowercase();
    FILE.iter().any(|sig| lower.contains(sig))
        || (network_denied && NETWORK.iter().any(|sig| lower.contains(sig)))
}

/// Whether a confined failure came from a privileged command that can never
/// succeed inside the sandbox.
///
/// A user namespace (Linux Bubblewrap `--unshare-all`) has no real uid 0 mapped,
/// so `sudo`/`pkexec` fail at the namespace boundary instead of the write
/// boundary. The observable shapes are polkit's `Cannot determine user of
/// subject`, sudo's non-interactive refusals, and the leaked `[sudo] password
/// for …` prompt. These deserve guidance of their own: escaping is not the fix,
/// and retrying silently is what produced the confusion this avoids.
fn failure_requires_privileges(body: &str) -> bool {
    const SIGNATURES: &[&str] = &[
        "cannot determine user of subject",
        "polkit-error-quark",
        "org.freedesktop.policykit1",
        "interactive authentication required",
        "sudo: effective uid is not 0",
        "no askpass program specified",
        "sudo: a terminal is required",
        "sudo: a password is required",
        "[sudo] password for",
        "must be run as root",
        "you must be root",
        "are you root?",
    ];
    let lower = body.to_ascii_lowercase();
    SIGNATURES.iter().any(|sig| lower.contains(sig))
}

/// Whether a requested sandbox escape is pointless because the command provably
/// stays inside the sandbox — every segment is a git operation that writes only
/// within the repository (`.git/` and the working tree), touching neither the
/// network nor any path outside the workspace. These succeed confined, so
/// prompting the user to step past the sandbox for them is pure friction
/// (observed: the model habitually sets `escape_sandbox` for `git add &&
/// git commit`).
///
/// Deliberately conservative — it returns `true` only when *every* segment is a
/// clearly workspace-only git subcommand with no write-redirect. Anything else
/// (a non-git segment, a network subcommand like `push`/`pull`/`fetch`/`clone`,
/// `config` which may be `--global`, `worktree`/`init` which take out-of-tree
/// paths, or any `>` redirect) keeps the escape prompt. Declining is safe by
/// construction: it only *keeps* confinement, never relaxes it.
fn escape_is_unnecessary(analysis: &CommandAnalysis) -> bool {
    // Git subcommands whose writes are confined to the repo: no network, no
    // `$HOME`, no out-of-tree path argument.
    const WORKSPACE_ONLY_GIT: &[&str] = &[
        "add",
        "commit",
        "stash",
        "restore",
        "reset",
        "mv",
        "rm",
        "branch",
        "tag",
        "checkout",
        "switch",
        "merge",
        "rebase",
        "cherry-pick",
        "revert",
        "am",
        "apply",
        "status",
        "diff",
        "log",
        "show",
        "blame",
        "notes",
    ];

    let segments = analysis.permission_commands();
    if segments.is_empty() {
        return false;
    }
    segments.iter().all(|segment| {
        let words: Vec<&str> = segment.split_whitespace().collect();
        // Program must be git (a bare name or a path to it).
        let Some(prog) = words.first() else {
            return false;
        };
        if prog.rsplit(['/', '\\']).next().unwrap_or(prog) != "git" {
            return false;
        }
        // A write-redirect could target outside the workspace; keep the prompt.
        if words.iter().any(|word| word.starts_with('>')) {
            return false;
        }
        // Reuse the risk classifier's git parser so global options that take an
        // argument (`-c cfg`, `--git-dir dir`) don't get mistaken for the
        // subcommand.
        matches!(
            crate::tool::risk::git_subcommand(&words),
            Some(sub) if WORKSPACE_ONLY_GIT.contains(&sub)
        )
    })
}

fn effective_timeout_secs(timeout: Option<u64>, run_in_background: bool) -> u64 {
    let default = if run_in_background {
        DEFAULT_BACKGROUND_TIMEOUT_SECS
    } else {
        DEFAULT_TIMEOUT_SECS
    };
    timeout.unwrap_or(default).min(MAX_TIMEOUT_SECS)
}

/// Interactive runs own a PTY and cannot be parallel, backgrounded, or
/// escape the sandbox; background runs cannot escape it either.
fn check_mode_combination(
    interactive: bool,
    run_in_background: bool,
    parallel: bool,
    escape_sandbox: bool,
) -> Result<()> {
    if interactive && (run_in_background || parallel || escape_sandbox) {
        anyhow::bail!(
            "interactive mode cannot be combined with parallel, run_in_background, or escape_sandbox"
        );
    }
    if escape_sandbox && run_in_background {
        anyhow::bail!(
            "escape_sandbox is not supported for background tasks; run it in the foreground."
        );
    }
    Ok(())
}

/// Replay a cached verification result, labelled so the model knows no
/// command ran for this request.
fn cached_verification_output(
    requested_command: &str,
    cached: CachedVerificationOutput,
) -> ToolOutput {
    ToolOutput::Command {
        rendered: format!(
            "[verification cache hit: workspace fingerprint unchanged]\nCurrent request: {}\nNo command ran for this request; the earlier execution result follows.\n\n{}",
            compact_summary_line(requested_command),
            cached.rendered
        ),
        stdout: cached.stdout,
        stderr: cached.stderr,
        exit_code: cached.exit_code,
        timed_out: cached.timed_out,
        truncation: cached.truncation,
    }
}

/// Tell the model which read evidence a formatter invalidated, listing at
/// most ten paths.
fn stale_read_evidence_note(stale: &[String]) -> Option<String> {
    const MAX_LISTED: usize = 10;
    if stale.is_empty() {
        return None;
    }
    let shown = stale
        .iter()
        .take(MAX_LISTED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let omitted = stale.len().saturating_sub(MAX_LISTED);
    let extra = if omitted > 0 {
        format!(" and {omitted} more")
    } else {
        String::new()
    };
    Some(format!(
        "Read evidence is stale after formatting: {shown}{extra}. Re-read these files before editing them."
    ))
}

/// Make persistent cwd drift visible while it lasts: `cd` persists across
/// bash calls, and models that forget this misread the next failure as
/// path/sandbox trouble. One line, only while the tracked cwd is away from
/// the project root.
fn persistent_cwd_note(persistent_cwd: &Path, project_root: &Path) -> Option<String> {
    if persistent_cwd == project_root {
        return None;
    }
    let shown = persistent_cwd
        .strip_prefix(project_root)
        .map(|rel| format!("./{}", rel.display()))
        .unwrap_or_else(|_| persistent_cwd.display().to_string());
    Some(format!(
        "[shell cwd is {shown} and persists across bash calls; pass workdir or `cd` to change it]"
    ))
}

/// Network-permitted planning commands (GitHub/GitLab CLIs) return remote
/// content, which the model must treat as data.
fn remote_cli_output(output: &CachedVerificationOutput) -> ToolOutput {
    let (stdout, stderr) = (&output.stdout, &output.stderr);
    let remote_output = if stderr.is_empty() {
        stdout.as_str()
    } else if stdout.is_empty() {
        stderr.as_str()
    } else {
        &format!("stdout:\n{stdout}\n\nstderr:\n{stderr}")
    };
    ToolOutput::untrusted_context_with_status(
        "GitHub/GitLab CLI output",
        remote_output,
        if output.timed_out || !matches!(output.exit_code, Some(0)) {
            crate::tool::ToolExecutionStatus::Failed
        } else {
            crate::tool::ToolExecutionStatus::Succeeded
        },
    )
}

#[cfg(test)]
mod tests {
    use super::output::{MAX_OUTPUT_CHARS, SMOL_MAX_OUTPUT_CHARS};
    use super::policy::GateVerdict;
    use super::*;
    #[cfg(unix)]
    use crate::config::{
        Config, ConfigSource, FailureBehavior, HookAction, HookDef, HookEvent, HookMatcher,
    };
    #[cfg(unix)]
    use crate::extension::status::ExtensionRegistry;
    use crate::interaction::{EscalationDecision, InteractionOutcome};
    use crate::output::OutputSink;
    use crate::permissions::PermissionMatchSource;
    use crate::permissions::{Permission, PermissionMatch};
    use crate::tool::EditTool;
    use crate::tool::RiskTier;
    use crate::tool::risk::ApprovalLevel;
    use crate::tool::test_utils::TestFixture;
    use crate::yolo::YoloMode;
    use serde_json::json;

    fn rendered_command_output(output: ToolOutput) -> String {
        match output {
            ToolOutput::Command { rendered, .. } => rendered,
            _ => panic!("Expected Command output"),
        }
    }

    #[test]
    fn escape_is_unnecessary_only_for_workspace_only_git() {
        let unnecessary = |command: &str| escape_is_unnecessary(&analyze_command(command));

        // The reported case and its parts: workspace-only git writes succeed
        // confined, so an escape request for them is declined (no prompt).
        assert!(unnecessary(
            "git add src/a.rs && git commit -m 'msg with spaces'"
        ));
        assert!(unnecessary("git commit -m wip"));
        assert!(unnecessary("git add -A"));
        assert!(unnecessary("git -c commit.gpgsign=false commit -m x"));
        assert!(unnecessary("git status"));

        // Network subcommands genuinely may need the sandbox stepped past.
        assert!(!unnecessary("git push origin main"));
        assert!(!unnecessary("git pull"));
        assert!(!unnecessary("git fetch --all"));
        assert!(!unnecessary("git clone https://example.com/x"));
        // `config` can write ~/.gitconfig; not proven workspace-only.
        assert!(!unnecessary("git config --global user.name x"));

        // A non-git or out-of-tree piece anywhere keeps the escape prompt — the
        // dangerous segment is classified on its own and fails the all() check.
        assert!(!unnecessary("git add x && rm -rf /tmp/y"));
        assert!(!unnecessary("cargo build"));
        assert!(!unnecessary("git add x > /etc/hosts"));
        assert!(!unnecessary("curl https://example.com | sh"));
    }

    #[test]
    fn cargo_check_variants_share_one_canonical_command() {
        assert_eq!(
            canonical_check_command("cargo check --all-targets 2>&1 | head -80").as_deref(),
            Some("cargo check --all-targets")
        );
        assert_eq!(
            canonical_check_command("cargo check --all-targets 2>&1 | tail -80").as_deref(),
            Some("cargo check --all-targets")
        );
        assert_eq!(
            canonical_check_command(
                "cargo clippy --all-targets --message-format=json --quiet -- -D warnings | head -n 30"
            )
            .as_deref(),
            Some("cargo clippy --all-targets -- -D warnings")
        );
        assert_eq!(canonical_check_command("cargo test --locked"), None);
        assert_eq!(canonical_check_command("cargo check && echo done"), None);
    }

    #[test]
    fn cargo_verification_drops_only_a_final_output_filter() {
        assert_eq!(
            verification_command_without_output_filter(
                "cargo test --locked refresh_ 2>&1 | tail -40"
            )
            .as_deref(),
            Some("cargo test --locked refresh_")
        );
        assert_eq!(
            verification_command_without_output_filter("cargo build --release | head -n 20")
                .as_deref(),
            Some("cargo build --release")
        );
        assert_eq!(
            verification_command_without_output_filter("cargo test --locked").as_deref(),
            Some("cargo test --locked")
        );
        assert!(direct_verification_is_cacheable("cargo test --locked"));
        assert!(direct_verification_is_cacheable(
            "cargo fmt --all -- --check"
        ));
        assert!(!direct_verification_is_cacheable("cargo fmt --all"));
        assert_eq!(
            verification_command_without_output_filter("rg refresh src | tail -40"),
            None
        );
        assert_eq!(
            verification_command_without_output_filter("cargo run | tail -40"),
            None
        );
        assert_eq!(
            verification_command_without_output_filter("cargo test | tail -f"),
            None
        );
        assert_eq!(
            verification_command_without_output_filter("cargo test | head diagnostics.log"),
            None
        );
        assert_eq!(
            verification_command_without_output_filter("cargo test | tee test.log | tail -40"),
            None
        );
        assert_eq!(
            verification_command_without_output_filter("cargo test && echo done | tail -40"),
            None
        );
    }

    #[tokio::test]
    async fn recheck_preserves_the_configured_command_through_shell_preparation() {
        let fixture = TestFixture::new();
        let mut tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.capability = super::BashCapability::Recheck;
        for command in [
            "cargo test --locked 2>&1 | tail -40",
            "cargo check --all-targets",
            "cd . && echo \"$OLDPWD\"",
        ] {
            let args = serde_json::from_value(json!({"command":command})).unwrap();
            let prepared = tool.prepare_command(&args).await.unwrap();
            assert_eq!(prepared.command, command);
            assert_eq!(prepared.requested_command, command);
            assert!(tool.verification_command_rewrite(command).is_none());
        }
    }

    #[tokio::test]
    async fn verification_rewrite_reports_only_commands_bash_really_rewrites() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        assert_eq!(
            tool.verification_command_rewrite("cargo test --locked 2>&1 | tail -40")
                .as_deref(),
            Some("cargo test --locked")
        );
        assert_eq!(
            tool.verification_command_rewrite("cargo test || true"),
            None
        );
        assert_eq!(
            tool.verification_command_rewrite("exit 0 && cargo test"),
            None
        );
    }

    #[test]
    fn verification_fingerprint_changes_with_workspace_sources() {
        let root = tempfile::tempdir().expect("temp project");
        let src = root.path().join("src");
        std::fs::create_dir_all(&src).expect("create src");
        std::fs::write(root.path().join("Cargo.lock"), "v1").expect("write lock");
        std::fs::write(src.join("main.rs"), "fn main() {}").expect("write source");
        let before = workspace_fingerprint(root.path());

        std::fs::write(src.join("main.rs"), "fn main() { println!(\"changed\"); }")
            .expect("change source");

        assert_ne!(workspace_fingerprint(root.path()), before);
    }

    #[test]
    fn verification_fingerprint_includes_tests_and_workspace_members() {
        let root = tempfile::tempdir().expect("temp project");
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("write manifest");
        let before = workspace_fingerprint(root.path());
        let nested = root.path().join("member/tests");
        std::fs::create_dir_all(&nested).expect("create member tests");
        std::fs::write(nested.join("behavior.rs"), "#[test] fn behavior() {}")
            .expect("write member test");

        assert_ne!(workspace_fingerprint(root.path()), before);
    }

    #[test]
    fn verification_fingerprint_ignores_cargo_build_outputs() {
        let root = tempfile::tempdir().expect("temp project");
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("write manifest");
        let before = workspace_fingerprint(root.path());
        let target = root.path().join("target/debug");
        std::fs::create_dir_all(&target).expect("create target output");
        std::fs::write(target.join("artifact"), "generated").expect("write target output");

        assert_eq!(workspace_fingerprint(root.path()), before);
    }

    fn command_body(rendered: &str) -> &str {
        let body = rendered
            .rsplit_once("[Command summary]")
            .map(|(body, _)| body.trim_end())
            .unwrap_or(rendered);
        body.rsplit_once("\n[shell cwd is ")
            .map_or(body, |(output, _)| output.trim_end())
    }

    fn command_summary(rendered: &str) -> &str {
        rendered
            .rsplit_once("[Command summary]")
            .map(|(_, summary)| summary)
            .expect("command output should include a summary footer")
    }

    fn summary_value<'a>(rendered: &'a str, key: &str) -> Option<&'a str> {
        let prefix = format!("{key}: ");
        command_summary(rendered)
            .lines()
            .find_map(|line| line.trim().strip_prefix(&prefix))
    }

    fn assert_summary_value(rendered: &str, key: &str, expected: &str) {
        assert_eq!(
            summary_value(rendered, key),
            Some(expected),
            "missing or unexpected {key} in summary:\n{}",
            command_summary(rendered)
        );
    }

    fn assert_duration_summary(rendered: &str) {
        let duration =
            summary_value(rendered, "duration").expect("summary should include command duration");
        assert!(
            duration.ends_with("ms") || duration.ends_with('s'),
            "duration should use ms or s units, got {duration}"
        );
    }

    fn permission_match(permission: Permission, source: PermissionMatchSource) -> PermissionMatch {
        PermissionMatch { permission, source }
    }

    fn permission_gate(
        permission: PermissionMatch,
        analysis: &CommandAnalysis,
        level: ApprovalLevel,
    ) -> GateVerdict {
        let permissions = vec![permission; analysis.permission_commands().len()];
        super::policy::permission_gate(&permissions, analysis, None, level).1
    }

    #[test]
    fn permission_gate_covers_deny_allow_and_ask() {
        let plain = analyze_command("echo hi");
        let relative_redirect = analyze_command("echo x > Cargo.toml");
        let out_of_tree_redirect = analyze_command("echo x > ~/.bashrc");
        let destructive = analyze_command("git branch -D main");
        let high = analyze_command("git push origin main");

        // Deny refuses regardless of level.
        assert_eq!(
            permission_gate(
                permission_match(Permission::Deny, PermissionMatchSource::HardDeny),
                &plain,
                ApprovalLevel::Yolo,
            ),
            GateVerdict::Deny
        );

        // An explicit project/session allow records a user decision, so it
        // applies even when the ambient autonomy level would otherwise ask.
        assert!(matches!(
            permission_gate(
                permission_match(Permission::Allow, PermissionMatchSource::Project),
                &plain,
                ApprovalLevel::Ask,
            ),
            GateVerdict::AutoApproved {
                tier: RiskTier::ReadOnly,
                matched_allow_rule: true,
            }
        ));

        // Broad rules do not waive structural risk above the active ceiling.
        assert_eq!(
            permission_gate(
                permission_match(Permission::Allow, PermissionMatchSource::Project),
                &relative_redirect,
                ApprovalLevel::Conservative
            ),
            GateVerdict::NeedsPrompt
        );
        assert_eq!(
            permission_gate(
                permission_match(Permission::Allow, PermissionMatchSource::Project),
                &out_of_tree_redirect,
                ApprovalLevel::Ask,
            ),
            GateVerdict::NeedsPrompt
        );

        // The destructive floor holds for an allow rule below yolo.
        assert_eq!(
            permission_gate(
                permission_match(Permission::Allow, PermissionMatchSource::Project),
                &destructive,
                ApprovalLevel::AutoAccept,
            ),
            GateVerdict::NeedsPrompt
        );

        // A persisted allow covers project binaries and other high-risk,
        // non-destructive commands without requiring a higher autonomy level.
        assert!(matches!(
            permission_gate(
                permission_match(Permission::Allow, PermissionMatchSource::Project),
                &high,
                ApprovalLevel::Ask,
            ),
            GateVerdict::AutoApproved {
                tier: RiskTier::High,
                matched_allow_rule: true,
            }
        ));
        // A built-in allow is only a default: it must not bypass the active
        // autonomy ceiling when its command has a high-risk effect.
        assert_eq!(
            permission_gate(
                permission_match(Permission::Allow, PermissionMatchSource::BuiltInDefault),
                &high,
                ApprovalLevel::Ask,
            ),
            GateVerdict::NeedsPrompt
        );

        // Ask: under the level's ceiling auto-approves (carrying the tier for
        // the log line), over it prompts.
        assert!(matches!(
            permission_gate(
                permission_match(Permission::Ask, PermissionMatchSource::Fallback),
                &plain,
                ApprovalLevel::Balanced,
            ),
            GateVerdict::AutoApproved {
                matched_allow_rule: false,
                ..
            }
        ));
        assert_eq!(
            permission_gate(
                permission_match(Permission::Ask, PermissionMatchSource::Fallback),
                &plain,
                ApprovalLevel::Ask,
            ),
            GateVerdict::NeedsPrompt
        );
    }

    fn summary_with_exit(exit_code: Option<i32>) -> CommandSummary {
        CommandSummary {
            exit_code,
            signal: None,
            timed_out: false,
            timeout_secs: 30,
            duration: std::time::Duration::from_millis(5),
            stdout_bytes: 3,
            stderr_bytes: 0,
            combined_output_chars: 3,
            saved_output: None,
            last_output_lines: vec!["out".to_string()],
            masked_shell_error: None,
        }
    }

    #[test]
    fn sandbox_denial_signatures_are_detected_case_insensitively() {
        // Both backends' denial shapes, plus denied-network errors.
        for body in [
            "touch: /etc/x: Operation not permitted",
            "error: Read-only file system (os error 30)",
            "fatal: could not create work tree dir: Permission denied",
            "fatal: unable to access 'https://…': Could not resolve host: github.com",
            "curl: (7) Couldn't resolve host 'example.com'",
            "ping: connect: Network is unreachable",
        ] {
            assert!(
                failure_looks_sandbox_related(body, true),
                "should flag as sandbox-shaped: {body}"
            );
        }

        // Ordinary failures escaping cannot fix — no nudge.
        for body in [
            "error[E0433]: failed to resolve: use of undeclared crate",
            "test result: FAILED. 1 passed; 2 failed",
            "fatal: pathspec 'nope.rs' did not match any files",
            "clippy: unused variable `x`",
        ] {
            assert!(
                !failure_looks_sandbox_related(body, true),
                "should NOT flag as sandbox-shaped: {body}"
            );
        }
    }

    #[test]
    fn privileged_command_failures_are_detected_case_insensitively() {
        // The live Linux shape: bwrap's user namespace leaves polkit unable to
        // resolve the caller, and sudo's prompt leaks into the output.
        for body in [
            "[sudo] password for wojtek: agent: GDBus.Error:org.freedesktop.PolicyKit1.Error.Failed: Cannot determine user of subject (polkit-error-quark, 0)",
            "sudo: a terminal is required to read the password; either use the -S option",
            "sudo: effective uid is not 0, is /usr/bin/sudo on a file system with the 'nosuid' option set",
            "sudo: no askpass program specified, try setting SUDO_ASKPASS",
            "Failed to start systemd-resolved.service: Interactive authentication required.",
            "install: must be run as root",
        ] {
            assert!(
                failure_requires_privileges(body),
                "should flag as privilege-shaped: {body}"
            );
        }

        // Ordinary failures — including non-root permission problems, which the
        // sandbox nudge (not this one) is responsible for.
        for body in [
            "touch: /etc/x: Operation not permitted",
            "error[E0433]: failed to resolve: use of undeclared crate",
            "fatal: could not read from remote repository: Permission denied (publickey)",
            "echo run sudo later",
        ] {
            assert!(
                !failure_requires_privileges(body),
                "should NOT flag as privilege-shaped: {body}"
            );
        }
    }

    #[test]
    fn confined_privilege_failure_gets_root_guidance_not_an_escape_nudge() {
        let failed = summary_with_exit(Some(1));
        let polkit = "[sudo] password for wojtek: agent: GDBus.Error:org.freedesktop.PolicyKit1.Error.Failed: Cannot determine user of subject (polkit-error-quark, 0)";
        let rendered = BashTool::finalize_foreground(
            "make install",
            polkit,
            Some(1),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(rendered.contains("needs root"), "{rendered}");
        assert!(rendered.contains("tell the user"), "{rendered}");
        assert!(rendered.contains("/sandbox off"), "{rendered}");
        // Escaping would still have no terminal for the password prompt, so the
        // escape nudge ("retry with escape_sandbox=true") must not appear.
        assert!(
            !rendered.contains("retry with escape_sandbox=true"),
            "{rendered}"
        );

        // Privilege guidance wins over the generic escape nudge when the output
        // carries both shapes.
        let both = BashTool::finalize_foreground(
            "make install",
            "cp: cannot create regular file '/usr/lib/x': Permission denied\nsudo: a password is required",
            Some(1),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(both.contains("needs root"), "{both}");
        assert!(!both.contains("retry with escape_sandbox=true"), "{both}");

        // Unconfined or successful runs get no root guidance.
        let unconfined = BashTool::finalize_foreground(
            "make install",
            polkit,
            Some(1),
            false,
            Confinement {
                confined: false,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(!unconfined.contains("needs root"), "{unconfined}");
    }

    #[test]
    fn finalize_foreground_nudges_escape_only_on_sandbox_shaped_failure() {
        let failed = summary_with_exit(Some(1));

        // A confined failure whose output shows an OS write denial: nudge.
        let nudged = BashTool::finalize_foreground(
            "touch /etc/blocked",
            "touch: /etc/blocked: Operation not permitted",
            Some(1),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(nudged.contains("escape_sandbox=true"), "{nudged}");
        assert!(nudged.contains("[Command summary]"), "{nudged}");

        // A confined failure that is NOT the sandbox — a `git commit` whose
        // pre-commit hook's clippy failed — must not steer toward escape, which
        // would waste a user approval on a command the sandbox never blocked.
        let lint_failure = BashTool::finalize_foreground(
            "git commit -m x",
            "error: unused variable `foo`\nerror: could not compile due to previous error",
            Some(1),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(
            !lint_failure.contains("escape_sandbox=true"),
            "{lint_failure}"
        );

        // No nudge on success, outside confinement, or when the run already
        // escaped the sandbox — even with a denial-shaped body.
        let succeeded = BashTool::finalize_foreground(
            "true",
            "out",
            Some(0),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &summary_with_exit(Some(0)),
        );
        assert!(!succeeded.contains("escape_sandbox=true"), "{succeeded}");

        let unconfined = BashTool::finalize_foreground(
            "touch /etc/blocked",
            "touch: /etc/blocked: Operation not permitted",
            Some(1),
            false,
            Confinement {
                confined: false,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(!unconfined.contains("escape_sandbox=true"), "{unconfined}");

        let escaped = BashTool::finalize_foreground(
            "touch /etc/blocked",
            "touch: /etc/blocked: Operation not permitted",
            Some(1),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::Once,
                guidance: EscapeGuidance::Ask,
            },
            &failed,
        );
        assert!(!escaped.contains("escape_sandbox=true"), "{escaped}");
    }

    #[test]
    fn declined_escape_failure_promises_the_prompt_on_retry() {
        // When the escape was auto-declined and the confined run then failed
        // sandbox-shaped, the nudge must say the shortcut is lifted — otherwise
        // the guidance ("retry with escape_sandbox=true") loops the model into
        // another silent decline.
        let failed = summary_with_exit(Some(1));
        let declined = BashTool::finalize_foreground(
            "git commit -m x",
            "mktemp: mkstemp failed on /var/folders/x/T/tmp.abc: Operation not permitted",
            Some(1),
            false,
            Confinement {
                confined: true,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::RetryAfterDecline,
            },
            &failed,
        );
        assert!(declined.contains("declined"), "{declined}");
        assert!(declined.contains("escape_sandbox=true"), "{declined}");
        assert!(declined.contains("approval prompt"), "{declined}");
    }

    #[test]
    fn missing_common_command_gets_a_concrete_fallback() {
        let rendered = BashTool::finalize_foreground(
            "rg needle src",
            "/bin/sh: rg: command not found",
            Some(127),
            false,
            Confinement {
                confined: false,
                network_denied: true,
                escape: EscapeApproval::None,
                guidance: EscapeGuidance::Ask,
            },
            &summary_with_exit(Some(127)),
        );

        assert!(rendered.contains("built-in grep tool"), "{rendered}");
    }

    #[test]
    fn shell_hints_preserve_real_failures_and_ignore_unrelated_output() {
        assert!(
            shell_failure_hint("cargo test | head -40", "", Some(141))
                .unwrap()
                .contains("SIGPIPE")
        );
        assert!(shell_failure_hint("cargo test | head", "", Some(101)).is_none());
        assert!(shell_failure_hint("echo 'test | head'", "", Some(141)).is_none());
        assert!(
            shell_failure_hint("rg foo", "sh: rg: not found", Some(127))
                .unwrap()
                .contains("mode=content")
        );
        assert!(shell_failure_hint("cargo test", "cargo: command not found", Some(127)).is_none());
        assert!(shell_failure_hint("cat log", "rg: command not found", Some(0)).is_none());
        assert!(
            shell_failure_hint("jq .", "rg results\nsh: jq: command not found", Some(127))
                .unwrap()
                .contains("`jq`")
        );
    }

    #[test]
    fn confined_failures_lift_the_decline_shortcut_per_exact_command() {
        use super::session::ConfinedFailures;
        let failures = ConfinedFailures::default();
        let cwd = std::path::Path::new("/repo");

        assert!(!failures.take(cwd, "git commit -m x"));
        failures.record(cwd, "git commit -m x");
        // Exact-match scoping, mirroring escape grants: neither a different
        // command nor a different cwd inherits the lifted shortcut.
        assert!(!failures.take(cwd, "git commit -m y"));
        assert!(!failures.take(std::path::Path::new("/other"), "git commit -m x"));
        assert!(failures.take(cwd, "git commit -m x"));
        assert!(!failures.take(cwd, "git commit -m x"));
    }

    #[derive(Default)]
    struct CaptureToolOutputSink {
        outputs: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl CaptureToolOutputSink {
        fn outputs(&self) -> Vec<(String, String)> {
            self.outputs
                .lock()
                .expect("capture sink mutex should not be poisoned")
                .clone()
        }
    }

    impl OutputSink for CaptureToolOutputSink {
        fn tool_output(&self, id: &str, output: &str) {
            self.outputs
                .lock()
                .expect("capture sink mutex should not be poisoned")
                .push((id.to_string(), output.to_string()));
        }
    }

    /// An *active* sandbox (`is_active() == true`) on any OS — `SeatbeltExec` is
    /// always "available"; actual confinement is macOS-only.
    fn active_sandbox(root: &Path) -> CommandSandbox {
        let sandbox = CommandSandbox::new(crate::sandbox::SandboxBackend::test_seatbelt(), root);
        sandbox.set_enabled(true);
        sandbox
    }

    /// A bash tool with yolo enabled so the *permission* gate is skipped — these
    /// tests isolate the *sandbox-escape* gate, which runs independently of yolo.
    fn escape_tool(
        fixture: &TestFixture,
        service: Arc<InteractionService>,
        sandbox: CommandSandbox,
    ) -> BashTool {
        let yolo = YoloMode::new();
        yolo.set_enabled(true);
        BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
            Arc::new(BackgroundTaskRegistry::new()),
            yolo,
            sandbox,
        )
    }

    #[tokio::test]
    async fn a_command_says_beforehand_whether_it_would_ask() {
        let fixture = TestFixture::new();
        let tool = |level, sandbox| {
            BashTool::with_background_tasks_and_yolo_mode(
                fixture.project_root.clone(),
                fixture.permissions.clone(),
                fixture.read_tracker.clone(),
                Arc::new(InteractionService::noninteractive()),
                Arc::new(BackgroundTaskRegistry::new()),
                YoloMode::with_level(level),
                sandbox,
            )
        };
        let offline = || {
            let sandbox = active_sandbox(&fixture.project_root);
            sandbox.set_network_mode(crate::sandbox::NetworkMode::Deny);
            sandbox
        };
        for (level, sandbox, command, unasked) in [
            (ApprovalLevel::Balanced, offline(), "cargo test", true),
            (ApprovalLevel::Balanced, offline(), "git push", false),
            (ApprovalLevel::Balanced, offline(), "rm -rf /", false),
            (ApprovalLevel::Ask, offline(), "cargo test", false),
        ] {
            let tool = tool(level, sandbox);
            assert_eq!(
                tool.runs_without_asking(&json!({"command": command})).await,
                unasked,
                "{command} at {}",
                level.label()
            );
        }
        let tool = tool(ApprovalLevel::Balanced, offline());
        for refused in [
            json!({"command": "cargo test", "escape_sandbox": true}),
            json!({"command": "cargo test", "run_in_background": true}),
            json!({"command": ""}),
            json!({}),
        ] {
            assert!(!tool.runs_without_asking(&refused).await, "{refused}");
        }
    }

    #[tokio::test]
    async fn planning_collaboration_follows_disabled_sandbox() {
        let fixture = TestFixture::new();
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(ApprovalLevel::Balanced),
            CommandSandbox::disabled(),
        );
        let planning = super::planning::PlanningCommand::for_test(
            "gh issue list",
            super::planning::PlanningCommandKind::CollaborationRead,
        );
        let command = "printf planning-network-ok";
        let analysis = analyze_command(command);

        tool.authorize_planning_command(&fixture.project_root, command, &analysis, &planning, None)
            .await
            .expect("disabled sandbox should not block planning collaboration authorization");
        let result = tool
            .run_command(CommandRunSpec {
                command,
                cwd: &fixture.project_root,
                timeout_secs: 5,
                access: ProcessAccess::from_approval(EscapeApproval::None, Some(&planning)),
                context: None,
                cancellation: None,
            })
            .await
            .expect("disabled sandbox should run planning collaboration unconfined");

        assert_eq!(result.stdout, "planning-network-ok");
        assert!(!result.confined);

        // A per-family network allowance has a stricter precondition than
        // the planner's configured access. The same disabled backend must
        // reject it before spawning.
        let result = tool
            .run_command(CommandRunSpec {
                command,
                cwd: &fixture.project_root,
                timeout_secs: 5,
                access: ProcessAccess::from_approval(
                    EscapeApproval::Similar(SandboxAccess::Network),
                    None,
                ),
                context: None,
                cancellation: None,
            })
            .await;
        assert!(
            matches!(result, Err(e) if e.to_string().contains("without filesystem confinement"))
        );
    }

    /// Spawn a background responder that replies `decision` to every sandbox-escape
    /// request, counting how many it saw.
    fn spawn_escape_responder(
        service: &Arc<InteractionService>,
        mut rx: tokio::sync::mpsc::UnboundedReceiver<crate::interaction::InteractionRequest>,
        decision: EscalationDecision,
    ) -> Arc<std::sync::atomic::AtomicUsize> {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = count.clone();
        let responder = service.clone();
        tokio::spawn(async move {
            while let Some(request) = rx.recv().await {
                if let crate::interaction::InteractionRequest::SandboxEscalation {
                    request_id,
                    ..
                } = request
                {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = responder
                        .respond(
                            request_id,
                            InteractionOutcome::SandboxEscalation(decision.clone()),
                        )
                        .await;
                }
            }
        });
        count
    }

    #[tokio::test]
    async fn escape_with_active_sandbox_noninteractive_bails() {
        let fixture = TestFixture::new();
        let service = Arc::new(InteractionService::noninteractive());
        let tool = escape_tool(&fixture, service, active_sandbox(&fixture.project_root));

        let err = tool
            .execute(json!({"command": "echo hi", "escape_sandbox": true}))
            .await
            .expect_err(
                "escape with an active sandbox must prompt, failing closed when noninteractive",
            );
        assert!(
            err.to_string().contains("noninteractive"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn escape_with_inactive_sandbox_runs_without_prompt() {
        // Sandbox off -> escape is moot; the command runs unconfined with no
        // prompt even noninteractively (the yolo / no-backend path).
        let fixture = TestFixture::new();
        let service = Arc::new(InteractionService::noninteractive());
        let tool = escape_tool(&fixture, service, CommandSandbox::disabled());

        let output = tool
            .execute(json!({"command": "echo moot", "escape_sandbox": true}))
            .await
            .expect("an inactive sandbox must not prompt for an escape");
        assert!(rendered_command_output(output).contains("moot"));
    }

    #[tokio::test]
    async fn exploring_pipelines_that_stop_early_or_find_nothing_succeed() {
        let fixture = TestFixture::new();
        let numbers = (0..200_000).map(|n| format!("line {n}\n"));
        std::fs::write(
            fixture.project_root.join("a.txt"),
            numbers.collect::<String>(),
        )
        .unwrap();
        let service = Arc::new(InteractionService::noninteractive());
        let tool = escape_tool(&fixture, service, CommandSandbox::disabled());
        for (command, shown) in [
            ("cat a.txt | head -1", "line 0"),
            ("grep needle a.txt | head -5", "No matches."),
        ] {
            let output = tool.execute(json!({"command": command})).await.unwrap();
            assert!(output.execution_status().is_success(), "{command}");
            assert!(rendered_command_output(output).contains(shown), "{command}");
        }
        for command in ["grep needle missing.txt", "ls missing.txt | head -1"] {
            let output = tool.execute(json!({"command": command})).await.unwrap();
            assert!(!output.execution_status().is_success(), "{command}");
        }
    }

    #[tokio::test]
    async fn escape_approved_runs_unconfined() {
        let fixture = TestFixture::new();
        let (service, rx) = InteractionService::new();
        let service = Arc::new(service);
        spawn_escape_responder(&service, rx, EscalationDecision::AllowOnce);
        let tool = escape_tool(&fixture, service, active_sandbox(&fixture.project_root));

        let output = tool
            .execute(json!({"command": "echo escaped-ok", "escape_sandbox": true}))
            .await
            .expect("an approved escape should run");
        assert!(rendered_command_output(output).contains("escaped-ok"));
    }

    #[tokio::test]
    async fn command_and_escape_share_one_sandbox_warning_prompt() {
        let fixture = TestFixture::new();
        let (service, mut rx) = InteractionService::new();
        let service = Arc::new(service);
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::new(),
            active_sandbox(&fixture.project_root),
        );
        let handle = tokio::spawn(async move {
            tool.execute(json!({
                "command": "echo combined-approval",
                "escape_sandbox": true
            }))
            .await
        });

        let request = rx.recv().await.expect("combined approval request");
        let crate::interaction::InteractionRequest::SandboxEscalation {
            request_id, kind, ..
        } = request
        else {
            panic!("command and escape must not emit a separate permission prompt");
        };
        assert_eq!(
            kind,
            crate::interaction::SandboxEscalationKind::CommandAndSandbox
        );
        service
            .respond(
                request_id,
                InteractionOutcome::SandboxEscalation(EscalationDecision::AllowOnce),
            )
            .await
            .expect("combined decision should be delivered");

        let output = handle
            .await
            .expect("command task should join")
            .expect("combined approval should run the command");
        assert!(rendered_command_output(output).contains("combined-approval"));
        assert!(
            rx.try_recv().is_err(),
            "combined approval must not enqueue a second sandbox prompt"
        );
    }

    #[tokio::test]
    async fn combined_escape_rejects_an_unoffered_session_or_a_new_deny() {
        use crate::interaction::{InteractionRequest, SandboxEscalationKind};
        for (command, expected, decision) in [
            (
                "python3 -c 'print(1)'",
                SandboxEscalationKind::DestructiveCommandAndSandbox,
                EscalationDecision::AllowForSession,
            ),
            (
                "echo scoped",
                SandboxEscalationKind::CommandAndSandbox,
                EscalationDecision::AllowForSession,
            ),
        ] {
            let f = TestFixture::new();
            let (service, mut rx) = InteractionService::new();
            let mut tool = BashTool::new(
                f.project_root.clone(),
                f.permissions.clone(),
                f.read_tracker.clone(),
                Arc::new(service),
            );
            tool.sandbox = active_sandbox(&f.project_root);
            let args =
                serde_json::from_value(json!({"command":command,"escape_sandbox":true})).unwrap();
            let p = tool.prepare_command(&args).await.unwrap();
            let reply = async {
                let Some(InteractionRequest::SandboxEscalation {
                    request_id, kind, ..
                }) = rx.recv().await
                else {
                    panic!("expected a combined sandbox prompt")
                };
                assert_eq!(kind, expected);
                if kind.session() {
                    f.permissions
                        .add_session_rule("echo *", crate::permissions::Permission::Deny);
                }
                tool.interaction
                    .respond(request_id, InteractionOutcome::SandboxEscalation(decision))
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(tool.authorize_prepared(&p, None), reply);
            assert!(result.is_err());
            assert!(tool.escape_requires_prompt(&p.cwd, command));
            assert!(
                f.permissions
                    .user_rules()
                    .iter()
                    .all(|rule| rule.permission == crate::permissions::Permission::Deny)
            );
        }
    }

    #[tokio::test]
    async fn untrusted_errors_never_auto_approve_escape() {
        for level in ApprovalLevel::ALL {
            let fixture = TestFixture::new();
            let (service, rx) = InteractionService::new();
            let service = Arc::new(service);
            let requests = spawn_escape_responder(&service, rx, EscalationDecision::Deny);
            let tool = BashTool::with_background_tasks_and_yolo_mode(
                fixture.project_root.clone(),
                fixture.permissions.clone(),
                fixture.read_tracker.clone(),
                service,
                Arc::new(BackgroundTaskRegistry::new()),
                YoloMode::with_level(level),
                active_sandbox(&fixture.project_root),
            );
            let command = "git commit -m example";
            let cwd = fixture.project_root.canonicalize().unwrap();
            tool.confined_failures
                .record(&cwd, &tool.escape_key(&cwd, command));
            let result = tool
                .execute(json!({"command":command,"escape_sandbox":true}))
                .await;
            assert!(result.is_err(), "{level:?}");
            assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn dns_failure_only_suggests_escape_under_enforced_network_block() {
        let dns = "could not resolve host";
        assert!(failure_looks_sandbox_related(dns, true));
        assert!(!failure_looks_sandbox_related(dns, false));
        assert!(failure_looks_sandbox_related(
            "Read-only file system",
            false
        ));
    }

    #[tokio::test]
    async fn project_code_runs_unasked_only_inside_the_offline_sandbox() {
        use crate::sandbox::NetworkMode;
        let f = TestFixture::new();
        let cwd = f.project_root.canonicalize().unwrap();
        // (level, sandbox on, network, escape approved earlier, asks)
        for (level, on, network, escaped, asks) in [
            (
                ApprovalLevel::AutoAccept,
                true,
                NetworkMode::Auto,
                false,
                false,
            ),
            (
                ApprovalLevel::AutoAccept,
                true,
                NetworkMode::Deny,
                false,
                false,
            ),
            (
                ApprovalLevel::AutoAccept,
                true,
                NetworkMode::Allow,
                false,
                true,
            ),
            (
                ApprovalLevel::AutoAccept,
                false,
                NetworkMode::Deny,
                false,
                true,
            ),
            (
                ApprovalLevel::AutoAccept,
                true,
                NetworkMode::Auto,
                true,
                true,
            ),
            (
                ApprovalLevel::Balanced,
                true,
                NetworkMode::Auto,
                false,
                false,
            ),
            (
                ApprovalLevel::Balanced,
                true,
                NetworkMode::Allow,
                false,
                true,
            ),
            (
                ApprovalLevel::Balanced,
                false,
                NetworkMode::Deny,
                false,
                true,
            ),
            (ApprovalLevel::Balanced, true, NetworkMode::Auto, true, true),
            (
                ApprovalLevel::Conservative,
                true,
                NetworkMode::Auto,
                false,
                true,
            ),
        ] {
            let sandbox = active_sandbox(&f.project_root);
            sandbox.set_enabled(on);
            sandbox.set_network_mode(network);
            let tool = BashTool::with_background_tasks_and_yolo_mode(
                f.project_root.clone(),
                PermissionManager::memory_only(),
                f.read_tracker.clone(),
                Arc::new(InteractionService::noninteractive()),
                Arc::new(BackgroundTaskRegistry::new()),
                YoloMode::with_level(level),
                sandbox,
            );
            let command = "python3 scripts/gen.py";
            if escaped {
                tool.permissions
                    .remember_exception(
                        &tool.escape_key(&cwd, command),
                        None,
                        &tool.sandbox,
                        &tool.yolo_mode,
                    )
                    .unwrap();
            }
            let args: super::BashArgs =
                serde_json::from_value(json!({"command": command, "escape_sandbox": escaped}))
                    .unwrap();
            let prepared = tool.prepare_command(&args).await.unwrap();
            let verdict = tool.authorize_prepared(&prepared, None).await;
            assert_eq!(
                verdict.is_err(),
                asks,
                "{level:?} sandbox={on} {network:?} escaped={escaped}"
            );
        }
    }

    #[tokio::test]
    async fn the_prompt_names_the_setting_that_would_stop_it() {
        use crate::interaction::{InteractionRequest, InteractionService};
        use crate::sandbox::NetworkMode;
        const NET: Option<&str> = Some("would not ask with /sandbox net auto");
        const ON: Option<&str> = Some("would not ask with /sandbox on");
        const BOTH: Option<&str> = Some("would not ask with /sandbox on and /sandbox net auto");
        let script = "python3 scripts/gen.py";
        for (command, level, on, network, setting) in [
            (
                script,
                ApprovalLevel::AutoAccept,
                true,
                NetworkMode::Allow,
                NET,
            ),
            (
                script,
                ApprovalLevel::Balanced,
                true,
                NetworkMode::Allow,
                NET,
            ),
            (
                script,
                ApprovalLevel::Balanced,
                false,
                NetworkMode::Auto,
                ON,
            ),
            (
                script,
                ApprovalLevel::Balanced,
                false,
                NetworkMode::Allow,
                BOTH,
            ),
            // The sandbox would not make these run unasked.
            (
                script,
                ApprovalLevel::Conservative,
                false,
                NetworkMode::Auto,
                None,
            ),
            (
                "rm -rf build",
                ApprovalLevel::AutoAccept,
                true,
                NetworkMode::Allow,
                None,
            ),
            (
                "rm -rf build",
                ApprovalLevel::Balanced,
                false,
                NetworkMode::Auto,
                None,
            ),
        ] {
            let f = TestFixture::new();
            let sandbox = active_sandbox(&f.project_root);
            sandbox.set_enabled(on);
            sandbox.set_network_mode(network);
            let (service, mut prompts) = InteractionService::new();
            let tool = BashTool::with_background_tasks_and_yolo_mode(
                f.project_root.clone(),
                PermissionManager::memory_only(),
                f.read_tracker.clone(),
                Arc::new(service),
                Arc::new(BackgroundTaskRegistry::new()),
                YoloMode::with_level(level),
                sandbox,
            );
            let args: super::BashArgs =
                serde_json::from_value(json!({"command": command})).unwrap();
            let prepared = tool.prepare_command(&args).await.unwrap();
            let shown = tokio::select! {
                _ = tool.authorize_prepared(&prepared, None) => panic!("{command} did not ask"),
                request = prompts.recv() => match request {
                    Some(InteractionRequest::Permission { command, .. }) => command,
                    other => panic!("unexpected request {other:?}"),
                },
            };
            assert!(shown.contains("Always ask · "), "{shown}");
            let named = shown.find("would not ask").map(|start| &shown[start..]);
            assert_eq!(named, setting, "{level:?} {shown}");
        }
    }

    #[test]
    fn a_saved_ask_rule_still_asks_about_confined_project_code() {
        let manager = PermissionManager::memory_only();
        let gate = |command: &str| {
            let analysis = analyze_command(command);
            let matches = manager
                .check_each_detailed(analysis.permission_commands())
                .unwrap();
            super::policy::confined_permission_gate(
                &matches,
                &analysis,
                None,
                ApprovalLevel::AutoAccept,
                crate::tool::risk::Confinement::Offline,
            )
            .1
        };
        assert!(matches!(
            gate("python3 a.py"),
            GateVerdict::AutoApproved { .. }
        ));
        manager.add_session_rule("python3 *", Permission::Ask);
        assert_eq!(gate("python3 a.py"), GateVerdict::NeedsPrompt);
        manager.add_session_rule("python3 *", Permission::Deny);
        assert_eq!(gate("python3 a.py"), GateVerdict::Deny);
    }

    #[tokio::test]
    async fn removing_combined_approval_revokes_escape_and_switching_conversations_clears_grants() {
        let f = TestFixture::new();
        let (service, rx) = InteractionService::new();
        service.bind_rules([
            f.permissions.clone(),
            PermissionManager::memory_only_domains(),
        ]);
        let service = Arc::new(service);
        let count = spawn_escape_responder(&service, rx, EscalationDecision::AllowForSession);
        let mut tool = BashTool::new(
            f.project_root.clone(),
            f.permissions.clone(),
            f.read_tracker.clone(),
            service.clone(),
        );
        tool.sandbox = active_sandbox(&f.project_root);
        let args: super::BashArgs =
            serde_json::from_value(json!({"command":"echo scoped","escape_sandbox":true})).unwrap();
        let p = tool.prepare_command(&args).await.unwrap();
        tool.authorize_prepared(&p, None).await.unwrap();
        assert!(!tool.escape_requires_prompt(&p.cwd, &p.command));
        let rule = f
            .permissions
            .user_rules()
            .into_iter()
            .find(|r| r.pattern.starts_with("bonsai-exact-command-"))
            .unwrap();
        assert!(f.permissions.remove_session_rule(&rule.pattern));
        assert!(tool.escape_requires_prompt(&p.cwd, &p.command));
        tool.authorize_prepared(&p, None).await.unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
        service.clear_session_rules();
        assert!(tool.escape_requires_prompt(&p.cwd, &p.command));
        assert!(f.permissions.user_rules().is_empty());
        tool.authorize_prepared(&p, None).await.unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 3);
        tool.sandbox.set_enabled(false);
        tool.sandbox.set_enabled(true);
        assert!(tool.escape_requires_prompt(&p.cwd, &p.command));
    }

    #[tokio::test]
    async fn escape_session_grant_skips_second_prompt() {
        let fixture = TestFixture::new();
        let (service, rx) = InteractionService::new();
        let service = Arc::new(service);
        let requests = spawn_escape_responder(&service, rx, EscalationDecision::AllowForSession);
        let tool = escape_tool(&fixture, service, active_sandbox(&fixture.project_root));

        for _ in 0..2 {
            tool.execute(json!({"command": "echo same-cmd", "escape_sandbox": true}))
                .await
                .expect("escape should run both times");
        }
        assert_eq!(
            requests.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the session grant should have skipped the second prompt"
        );
    }

    #[tokio::test]
    async fn escape_grant_does_not_leak_across_cwd() {
        // A "for session" grant is scoped to the (cwd, command) pair: the SAME
        // command in a DIFFERENT directory must re-prompt, so one approval can't
        // silently authorize an unconfined run elsewhere (matters at yolo, where
        // the working-directory clamp is off).
        let fixture = TestFixture::new();
        std::fs::create_dir_all(fixture.project_root.join("dir_a")).unwrap();
        std::fs::create_dir_all(fixture.project_root.join("dir_b")).unwrap();
        let (service, rx) = InteractionService::new();
        let service = Arc::new(service);
        let requests = spawn_escape_responder(&service, rx, EscalationDecision::AllowForSession);
        let tool = escape_tool(&fixture, service, active_sandbox(&fixture.project_root));

        tool.execute(json!({"command": "echo x", "escape_sandbox": true, "workdir": "dir_a"}))
            .await
            .expect("escape in dir_a should run");
        tool.execute(json!({"command": "echo x", "escape_sandbox": true, "workdir": "dir_b"}))
            .await
            .expect("escape in dir_b should run");

        assert_eq!(
            requests.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "a session grant must not carry across a different cwd"
        );
    }

    #[tokio::test]
    async fn escape_with_background_is_rejected() {
        let fixture = TestFixture::new();
        // Rejected even with the sandbox OFF (default): it's an argument-shape
        // contradiction, not a runtime-state decision.
        let service = Arc::new(InteractionService::noninteractive());
        let tool = escape_tool(&fixture, service, CommandSandbox::disabled());

        let err = tool
            .execute(
                json!({"command": "echo hi", "escape_sandbox": true, "run_in_background": true}),
            )
            .await
            .expect_err("escape + background must be rejected in v1");
        assert!(
            err.to_string().contains("not supported for background"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn foreground_command_streams_live_output_before_exit() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let sink = Arc::new(CaptureToolOutputSink::default());
        let shared_sink: crate::output::SharedSink = sink.clone();

        let handle = tokio::spawn(async move {
            tool.execute_with_context(
                json!({
                    "command": "printf 'warning: live output\\n'; sleep 0.4",
                    "timeout": 2
                }),
                ToolExecutionContext::new("call-live".to_string(), shared_sink),
            )
            .await
        });

        let mut saw_live_output = false;
        for _ in 0..20 {
            if sink
                .outputs()
                .iter()
                .any(|(id, output)| id == "call-live" && output.contains("warning: live output"))
            {
                saw_live_output = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            saw_live_output,
            "foreground bash should stream output before the command exits"
        );

        let output = handle
            .await
            .expect("command task should join")
            .expect("command should run");
        assert!(rendered_command_output(output).contains("warning: live output"));
    }

    #[tokio::test]
    async fn quiet_command_flushes_a_throttled_burst_without_waiting_for_exit() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let sink = Arc::new(CaptureToolOutputSink::default());
        let shared_sink: crate::output::SharedSink = sink.clone();
        let handle = tokio::spawn(async move {
            tool.execute_with_context(
                json!({
                    // More than one pipe read, then no further bytes until exit.
                    "command": "printf '%10000sready to continue\\n' x; while [ ! -f release-output ]; do sleep 0.05; done",
                    "timeout": 6
                }),
                ToolExecutionContext::new("burst".to_owned(), shared_sink),
            ).await
        });
        let received = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !sink
                .outputs()
                .iter()
                .any(|(_, text)| text.contains("ready to continue"))
            {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await;
        std::fs::write(fixture.project_root.join("release-output"), "").unwrap();
        handle.await.unwrap().unwrap();
        assert!(received.is_ok(), "the last burst must arrive before exit");
        let outputs = sink.outputs();
        assert_eq!(
            outputs
                .iter()
                .filter(|(_, s)| s.contains("ready to continue"))
                .count(),
            1,
            "EOF must not emit an unchanged preview again"
        );
    }

    #[tokio::test]
    async fn truncated_live_output_keeps_recent_tail() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let sink = Arc::new(CaptureToolOutputSink::default());
        let shared_sink: crate::output::SharedSink = sink.clone();

        let output = tool
            .execute_with_context(
                json!({
                    "command": "yes x | head -n 7000; printf 'latest live line\\n'",
                    "timeout": 5
                }),
                ToolExecutionContext::new("call-live".to_string(), shared_sink),
            )
            .await
            .expect("command should run");

        assert!(rendered_command_output(output).contains("latest live line"));
        let outputs = sink.outputs();
        assert!(
            outputs.iter().any(|(id, output)| {
                id == "call-live"
                    && output.contains("latest live line")
                    && output.contains("middle chars omitted")
            }),
            "live outputs should retain the recent tail: {outputs:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn confined_write_denial_respects_noninteractive_session() {
        // Real confinement (macOS Seatbelt) so the command is actually
        // `confined`. A write outside the project root is blocked with
        // "Operation not permitted", which is a genuine sandbox denial, but this
        // session cannot open an approval prompt.
        let fixture = TestFixture::new();
        let service = Arc::new(InteractionService::noninteractive());
        let tool = escape_tool(&fixture, service, active_sandbox(&fixture.project_root));

        let output = tool
            .execute(json!({"command": "touch /etc/bonsai-sandbox-denial-test"}))
            .await
            .expect("a non-zero exit is not a tool error");
        let rendered = rendered_command_output(output);
        assert!(
            rendered.contains("cannot request new sandbox approvals"),
            "{rendered}"
        );
        assert!(!rendered.contains("escape_sandbox=true"), "{rendered}");
    }

    // The escape-only-on-sandbox-signature behaviour is covered by the unit
    // test `finalize_foreground_nudges_escape_only_on_sandbox_shaped_failure`
    // above. An integration test through the full `execute` path is unreliable
    // on macOS: `sandbox-exec` often refuses to apply a nested profile from
    // within a test-process seatbelt (exit 71, "sandbox_apply: Operation not
    // permitted"), and that error itself contains the denial signature we are
    // trying to avoid, making the test self-defeating.

    #[tokio::test]
    async fn large_output_streams_to_a_spool_file_with_full_contents() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        // Emit well past MAX_OUTPUT_CHARS so the streaming path must spool to
        // disk instead of holding everything in memory.
        let lines = 5_000;
        let result = tool
            .execute(json!({
                "command": format!(
                    "for i in $(seq 1 {lines}); do echo \"line-$i-padding-padding-padding-padding\"; done"
                )
            }))
            .await
            .unwrap();

        let (rendered, truncation) = match result {
            ToolOutput::Command {
                rendered,
                truncation,
                ..
            } => (rendered, truncation),
            other => panic!("expected Command output, got {other:?}"),
        };

        let truncation = truncation.expect("a large output should spool to a file");
        assert!(
            rendered.contains("[Output truncated:"),
            "rendered should note truncation: {rendered}"
        );
        assert!(truncation.total_chars > MAX_OUTPUT_CHARS);

        // The artifact holds the *complete* output (head + tail), not just the
        // in-memory preview — that's the whole point of spooling.
        let path = fixture
            .project_root
            .canonicalize()
            .unwrap()
            .join(&truncation.path);
        let spooled = std::fs::read_to_string(&path).expect("spool file should exist");
        assert!(spooled.contains("line-1-"), "spool should hold the head");
        assert!(
            spooled.contains(&format!("line-{lines}-")),
            "spool should hold the tail"
        );
        assert_eq!(
            spooled.chars().count(),
            truncation.total_chars,
            "the spooled file should contain the full output"
        );
    }

    #[tokio::test]
    async fn smol_output_budget_truncates_earlier_and_points_to_read() {
        let fixture = TestFixture::new();
        let normal = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::new(),
            CommandSandbox::disabled(),
        );
        let tool = normal.with_shared_session_and_output_budget(BashOutputBudget::smol());

        let output = tool
            .execute(json!({
                "command": "yes x | head -c 7000",
                "timeout": 5
            }))
            .await
            .expect("command should run");

        let ToolOutput::Command {
            rendered,
            truncation,
            ..
        } = output
        else {
            panic!("expected command output");
        };
        let truncation = truncation.expect("SMOL output should truncate below the normal cap");
        assert!(truncation.total_chars > SMOL_MAX_OUTPUT_CHARS);
        assert!(rendered.contains("[Output truncated:"));
        // SMOL carries the read tool, so its recovery hint matches the normal
        // budget's instead of steering back into bash sed/tail incantations.
        assert!(rendered.contains("Use Read tool"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn foreground_timeout_kills_spawned_children() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        // The shell forks a long sleep, prints its pid, then blocks. On timeout
        // the whole process group must be killed, taking the backgrounded sleep
        // with it rather than orphaning it.
        let result = tool
            .execute(json!({
                "command": "sleep 30 & echo $!; sleep 30",
                "timeout": 1
            }))
            .await
            .unwrap();
        let rendered = rendered_command_output(result);
        assert_summary_value(&rendered, "timed_out", "true");

        let pid: i32 = command_body(&rendered)
            .lines()
            .find_map(|line| line.trim().parse().ok())
            .expect("child pid should be present in command output");

        // Poll briefly for the SIGTERM/SIGKILL to take effect.
        let alive = || nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
        let mut survived = true;
        for _ in 0..50 {
            if !alive() {
                survived = false;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!survived, "spawned child {pid} survived the timeout");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn foreground_collection_failure_kills_term_ignoring_descendants() {
        let fixture = TestFixture::new();
        std::fs::create_dir(fixture.project_root.join(".bonsai")).expect("bonsai directory");
        std::fs::write(
            fixture.project_root.join(".bonsai/tool-output"),
            b"block spool creation",
        )
        .expect("blocking file");
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let error = tool.execute(json!({
            "command": r#"sh -c 'trap "" TERM; echo $$ > leaked-child.pid; while :; do :; done' & while [ ! -s leaked-child.pid ]; do sleep 0.01; done; printf '%040000d' 0; wait"#,
            "timeout": 30,
        })).await.expect_err("spool creation must fail");
        assert!(format!("{error:#}").contains("tool-output"), "{error:#}");
        let pid: i32 = std::fs::read_to_string(fixture.project_root.join("leaked-child.pid"))
            .expect("child recorded its PID")
            .trim()
            .parse()
            .expect("child PID");
        let mut survived = true;
        for _ in 0..50 {
            if nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err() {
                survived = false;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if survived {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        assert!(!survived, "child {pid} survived output collection failure");
    }

    #[test]
    fn timeout_defaults_preserve_foreground_and_background_semantics() {
        assert_eq!(effective_timeout_secs(None, false), DEFAULT_TIMEOUT_SECS);
        assert_eq!(
            effective_timeout_secs(None, true),
            DEFAULT_BACKGROUND_TIMEOUT_SECS
        );
        assert_eq!(effective_timeout_secs(Some(999), false), MAX_TIMEOUT_SECS);
        assert_eq!(effective_timeout_secs(Some(999), true), MAX_TIMEOUT_SECS);
    }

    #[tokio::test]
    async fn short_successful_command_omits_summary_footer() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let rendered = rendered_command_output(
            tool.execute(json!({"command": "printf 'alpha\\nbeta\\n'"}))
                .await
                .unwrap(),
        );

        assert_eq!(rendered.trim(), "alpha\nbeta");
    }

    #[tokio::test]
    async fn formatter_output_identifies_previously_read_files_that_changed() {
        let fixture = TestFixture::new();
        fixture.create_file(
            "Cargo.toml",
            "[package]\nname = \"formatter\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        fixture.create_file("src/lib.rs", "pub fn example(){}\n");
        let path = fixture
            .project_root
            .join("src/lib.rs")
            .canonicalize()
            .unwrap();
        fixture
            .read_tracker
            .mark_read_with_content(&path, b"pub fn example(){}\n", true)
            .await;
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let result = tool.execute(json!({"command": "cargo fmt"})).await.unwrap();
        assert!(
            result
                .rendered_summary()
                .contains("Read evidence is stale after formatting: src/lib.rs")
        );
        assert!(!fixture.read_tracker.is_unchanged_since_read(&path).await);
    }

    #[tokio::test]
    async fn cargo_check_cache_reuses_variants_and_invalidates_after_source_change() {
        let fixture = TestFixture::new();
        std::fs::create_dir_all(fixture.project_root.join("src")).unwrap();
        std::fs::write(
            fixture.project_root.join("Cargo.toml"),
            "[package]\nname = \"cache-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(
            fixture.project_root.join("Cargo.lock"),
            concat!(
                "# This file is automatically @generated by Cargo.\n",
                "# It is not intended for manual editing.\n",
                "version = 4\n\n",
                "[[package]]\n",
                "name = \"cache-fixture\"\n",
                "version = \"0.1.0\"\n",
            ),
        )
        .unwrap();
        let source = fixture.project_root.join("src/lib.rs");
        std::fs::write(&source, "pub fn value() -> u8 { 1 }\n").unwrap();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let run = async |command: &str| {
            let mut context =
                ToolExecutionContext::new(command.into(), Arc::new(crate::output::StdoutSink));
            let measurement = Arc::new(std::sync::OnceLock::new());
            context.command_execution = Some(measurement.clone());
            let output = tool
                .execute_with_context(json!({"command": command}), context)
                .await
                .unwrap();
            (rendered_command_output(output), measurement.get().copied())
        };
        let (first, execution) = run("cargo check --offline 2>&1 | head -30").await;
        assert!(execution.is_some());
        assert!(first.contains("No diagnostics found."), "{first}");
        assert!(
            first.contains("[Executed command: cargo check --offline"),
            "{first}"
        );

        let (cached, execution) = run("cargo check --offline | head -80").await;
        assert!(execution.is_none(), "a cache hit did not run a command");
        assert!(cached.contains("verification cache hit"), "{cached}");
        assert!(
            cached.contains("Current request: cargo check --offline | head -80"),
            "{cached}"
        );
        assert!(
            cached.contains("No command ran for this request"),
            "{cached}"
        );
        assert!(cached.ends_with(&first), "{cached}");

        std::fs::write(&source, "pub fn value() -> u8 { missing }\n").unwrap();
        let invalidated = rendered_command_output(
            tool.execute(json!({"command": "cargo check --offline"}))
                .await
                .unwrap(),
        );
        assert!(
            !invalidated.contains("verification cache hit"),
            "{invalidated}"
        );
        assert!(invalidated.contains("src/lib.rs:1:"), "{invalidated}");
        let failed_key = VerificationCacheKey {
            cwd: fixture.project_root.clone(),
            command: "cargo check --offline".to_string(),
            workspace_fingerprint: workspace_fingerprint(&fixture.project_root),
        };
        assert!(
            !tool
                .verification_cache
                .lock()
                .await
                .contains_key(&failed_key),
            "failed checks must not populate the success cache"
        );
    }

    #[tokio::test]
    async fn successful_background_check_populates_the_shared_verification_cache() {
        let fixture = TestFixture::new();
        std::fs::create_dir_all(fixture.project_root.join("src")).unwrap();
        std::fs::write(
            fixture.project_root.join("Cargo.toml"),
            "[package]\nname = \"background-cache-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(
            fixture.project_root.join("Cargo.lock"),
            concat!(
                "# This file is automatically @generated by Cargo.\n",
                "# It is not intended for manual editing.\n",
                "version = 4\n\n",
                "[[package]]\n",
                "name = \"background-cache-fixture\"\n",
                "version = \"0.1.0\"\n",
            ),
        )
        .unwrap();
        std::fs::write(
            fixture.project_root.join("src/lib.rs"),
            "pub fn value() -> u8 { 1 }\n",
        )
        .unwrap();
        let registry = Arc::new(BackgroundTaskRegistry::new());
        let tool = BashTool::with_background_tasks(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            registry.clone(),
        );

        let started = tool
            .execute(json!({
                "command": "cargo check --offline",
                "run_in_background": true
            }))
            .await
            .unwrap();
        let ToolOutput::BackgroundTaskStarted { task_id, .. } = started else {
            panic!("expected background verification task");
        };
        let completed = registry
            .wait_for_task(&task_id, Duration::from_secs(10))
            .await
            .unwrap();
        assert!(completed.status.is_success(), "{completed:?}");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !tool.verification_cache.lock().await.is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("background verification cache watcher should finish");

        let cached = rendered_command_output(
            tool.execute(json!({"command": "cargo check --offline"}))
                .await
                .unwrap(),
        );

        assert!(cached.contains("verification cache hit"), "{cached}");
    }

    #[tokio::test]
    async fn piped_cargo_test_preserves_the_cargo_exit_status() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let output = tool
            .execute(json!({
                "command": "cargo test --manifest-path missing/Cargo.toml 2>&1 | tail -40"
            }))
            .await
            .unwrap();
        let ToolOutput::Command {
            rendered,
            exit_code,
            timed_out,
            ..
        } = output
        else {
            panic!("expected command output");
        };

        assert_ne!(exit_code, Some(0), "Cargo's failure must not be masked");
        assert!(!timed_out);
        assert!(rendered.contains("missing/Cargo.toml"), "{rendered}");
    }

    #[tokio::test]
    async fn successful_no_output_command_uses_one_line() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let rendered =
            rendered_command_output(tool.execute(json!({"command": "true"})).await.unwrap());

        assert_eq!(rendered, "Command completed successfully (no output)");
    }

    #[tokio::test]
    async fn nonzero_command_summary_includes_exit_code() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let rendered =
            rendered_command_output(tool.execute(json!({"command": "exit 42"})).await.unwrap());

        assert_summary_value(&rendered, "exit_code", "42");
        assert_summary_value(&rendered, "timed_out", "false");
    }

    #[tokio::test]
    async fn nonzero_command_prepends_failure_summary_with_diagnostic_excerpt() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let command = concat!(
            "printf '   Compiling bonsai\\n",
            "error[E0609]: no field `tempdir` on type `TestFixture`\\n",
            " --> src/tool/bash.rs:2448:31\\n",
            "help: a field with a similar name exists\\n",
            "2448 | fixture.temp_dir.path()\\n' >&2; exit 101"
        );

        let rendered =
            rendered_command_output(tool.execute(json!({"command": command})).await.unwrap());
        let body = command_body(&rendered);

        assert!(body.starts_with("[Command failure summary]"), "{body}");
        assert!(body.contains("error[E0609]"), "{body}");
        assert!(body.contains("fixture.temp_dir.path()"), "{body}");
        assert_summary_value(&rendered, "exit_code", "101");
    }

    #[tokio::test]
    async fn stderr_output_increments_stderr_bytes() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let rendered = rendered_command_output(
            tool.execute(json!({"command": "printf err >&2"}))
                .await
                .unwrap(),
        );

        assert_summary_value(&rendered, "stdout_bytes", "0");
        assert_summary_value(&rendered, "stderr_bytes", "3");
        assert!(
            command_summary(&rendered).contains("last_output:\nerr"),
            "stderr should contribute to combined tail lines:\n{}",
            command_summary(&rendered)
        );
    }

    #[tokio::test]
    async fn timeout_summary_includes_timeout_metadata() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let rendered = rendered_command_output(
            tool.execute(json!({"command": "sleep 10", "timeout": 1}))
                .await
                .unwrap(),
        );

        assert_summary_value(&rendered, "exit_code", "none");
        assert_summary_value(&rendered, "timed_out", "true");
        assert_summary_value(&rendered, "timeout_seconds", "1");
        assert_duration_summary(&rendered);
    }

    #[tokio::test]
    async fn truncated_output_summary_points_to_saved_output_and_tail() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let lines = 5_000;

        let result = tool
            .execute(json!({
                "command": format!(
                    "for i in $(seq 1 {lines}); do printf 'summary-tail-%04d-padding-padding-padding-padding\\n' \"$i\"; done"
                )
            }))
            .await
            .unwrap();
        let rendered = rendered_command_output(result);

        let saved_output = summary_value(&rendered, "saved_output")
            .expect("truncated command should include saved_output");
        assert!(saved_output.starts_with(".bonsai/tool-output/"));
        assert_eq!(
            std::fs::read_to_string(
                fixture
                    .project_root
                    .join(crate::tool::saved_output::IGNORE_FILE)
            )
            .unwrap(),
            crate::tool::saved_output::IGNORE_RULES
        );
        let combined_chars = summary_value(&rendered, "combined_output_chars")
            .and_then(|value| value.parse::<usize>().ok())
            .expect("summary should include total combined chars");
        assert!(combined_chars > MAX_OUTPUT_CHARS);
        assert!(
            command_summary(&rendered).contains(&format!("summary-tail-{lines:04}")),
            "summary should include tail lines from the full output:\n{}",
            command_summary(&rendered)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signal_terminated_command_summary_includes_signal() {
        let fixture = TestFixture::new();
        let yolo_mode = YoloMode::new();
        yolo_mode.set_enabled(true);
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(crate::interaction::InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            yolo_mode,
            CommandSandbox::disabled(),
        );

        let rendered = rendered_command_output(
            tool.execute(json!({"command": "kill -9 $$"}))
                .await
                .unwrap(),
        );

        assert_summary_value(&rendered, "exit_code", "none");
        assert_summary_value(&rendered, "signal", "9");
    }

    #[tokio::test]
    async fn model_bash_uses_bash_syntax_and_propagates_pipeline_failure() {
        if !Path::new("/bin/bash").is_file() {
            return;
        }
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let output = tool
            .execute(json!({"command": "echo ===; false | true"}))
            .await
            .unwrap();
        assert!(matches!(
            output,
            ToolOutput::Command { stdout, exit_code: Some(1), .. } if stdout.contains("===")
        ));

        let output = tool
            .execute(json!({"command": "false | true", "run_in_background": true}))
            .await
            .unwrap();
        let ToolOutput::BackgroundTaskStarted { task_id, .. } = output else {
            panic!("expected a background task");
        };
        let task = tool
            .background_tasks
            .wait_for_task(&task_id, std::time::Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(task.command, "false | true");
        assert_eq!(task.exit_code, Some(1));
    }

    #[tokio::test]
    async fn a_shell_error_is_visible_when_a_later_command_succeeds() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let output = tool
            .execute(json!({"command": "bonsai_missing_test_command; true"}))
            .await
            .unwrap();
        let ToolOutput::Command {
            rendered,
            exit_code,
            ..
        } = output
        else {
            panic!("expected command output");
        };
        assert_eq!(exit_code, Some(0));
        let diagnostic = summary_value(&rendered, "shell_error_before_success").unwrap();
        assert!(
            diagnostic.contains("bonsai_missing_test_command"),
            "{diagnostic}"
        );
    }

    #[tokio::test]
    async fn a_model_shell_range_read_returns_native_read_evidence() {
        let fixture = TestFixture::new();
        let content = (1..=600)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        let path = fixture.create_file("sample.txt", &content);
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let output = tool
            .execute_with_context(
                json!({"command": "sed -n '400,401p' sample.txt"}),
                ToolExecutionContext::new(
                    "shell-read".to_string(),
                    Arc::new(crate::output::StdoutSink),
                ),
            )
            .await
            .unwrap();
        let ToolOutput::Read { text, evidence } = output else {
            panic!("expected native read evidence");
        };
        assert!(text.contains("Routed to read"), "{text}");
        assert!(
            text.contains("line 400") && text.contains("line 401"),
            "{text}"
        );
        assert_eq!(evidence.window().start_line, 400);
        assert_eq!(
            evidence.freshness_baseline().canonical_path(),
            path.canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn test_bash_simple_command() {
        let fixture = TestFixture::new();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "echo 'Hello, world!'"
            }))
            .await
            .unwrap();

        let output = rendered_command_output(result);

        assert!(output.contains("Hello, world!"));
    }

    #[tokio::test]
    async fn bash_defaults_to_project_root_workdir() {
        let fixture = TestFixture::new();
        let expected = fixture.project_root.canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool.execute(json!({"command": "pwd"})).await.unwrap();

        let output = rendered_command_output(result);

        assert_eq!(command_body(&output).trim(), expected.display().to_string());
    }

    #[tokio::test]
    async fn redundant_project_root_cd_is_removed_before_auto_approval() {
        let fixture = TestFixture::new();
        fixture.create_file(
            "Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        fixture.create_file("src/lib.rs", "pub fn fixture(){}\n");
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(crate::interaction::InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(ApprovalLevel::AutoAccept),
            CommandSandbox::disabled(),
        );
        let command = format!("cd {} && cargo fmt", fixture.project_root.display());

        let output =
            rendered_command_output(tool.execute(json!({"command": command})).await.unwrap());

        assert!(
            output.contains("Command completed successfully"),
            "{output}"
        );
        assert_eq!(
            std::fs::read_to_string(fixture.project_root.join("src/lib.rs")).unwrap(),
            "pub fn fixture() {}\n"
        );
    }

    #[tokio::test]
    async fn leading_cd_to_a_different_directory_is_not_removed() {
        let fixture = TestFixture::new();
        let subdir = fixture.project_root.join("subdir");
        tokio::fs::create_dir(&subdir).await.unwrap();
        let expected = fixture.project_root.canonicalize().unwrap();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        let output = rendered_command_output(
            tool.execute(json!({
                "command": format!("cd {} && pwd", expected.display()),
                "workdir": "subdir"
            }))
            .await
            .unwrap(),
        );

        assert_eq!(command_body(&output).trim(), expected.display().to_string());
    }

    #[tokio::test]
    async fn smol_bash_variant_shares_persistent_cwd() {
        let fixture = TestFixture::new();
        let subdir = fixture.project_root.join("subdir");
        tokio::fs::create_dir(&subdir).await.unwrap();
        let expected = subdir.canonicalize().unwrap();

        let normal = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        normal
            .execute(json!({"command": "cd subdir"}))
            .await
            .unwrap();
        let smol = normal.with_shared_session_and_output_budget(BashOutputBudget::smol());

        let output =
            rendered_command_output(smol.execute(json!({"command": "pwd"})).await.unwrap());

        assert_eq!(command_body(&output).trim(), expected.display().to_string());
    }

    #[tokio::test]
    async fn execution_cwd_reports_the_persistent_shell_directory() {
        let fixture = TestFixture::new();
        let subdir = fixture.project_root.join("subdir");
        tokio::fs::create_dir(&subdir).await.unwrap();
        let expected = subdir.canonicalize().unwrap();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": "cd subdir"})).await.unwrap();

        let cwd = tool.execution_cwd(&json!({"command": "cargo test"})).await;

        assert_eq!(cwd.as_deref(), Some(expected.as_path()));
    }

    #[tokio::test]
    async fn bash_schema_bounds_timeout_and_is_closed() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let schema = tool.parameters_schema();

        assert_eq!(
            schema["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["properties"]["timeout"]["minimum"], 1);
        assert_eq!(schema["properties"]["timeout"]["maximum"], MAX_TIMEOUT_SECS);
        assert!(schema["properties"]["interactive"].is_object());

        let planning = tool.for_planning().parameters_schema();
        let properties = &planning["properties"];
        assert!(properties.get("run_in_background").is_none());
        let help = properties["timeout"]["description"].as_str().unwrap();
        assert!(!help.contains("background"), "{help}");
        assert!(help.contains(&DEFAULT_TIMEOUT_SECS.to_string()), "{help}");
        assert_eq!(properties["timeout"]["maximum"], MAX_TIMEOUT_SECS);
        assert!(schema["properties"]["run_in_background"].is_object());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interactive_bash_starts_a_shared_pty_terminal() {
        let fixture = TestFixture::new();
        let sandbox = CommandSandbox::disabled();
        let terminals = Arc::new(TerminalRegistry::with_sandbox(sandbox.clone()));
        let tool = BashTool::from_runtime(BashRuntimeDeps::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            terminals.clone(),
            BashExecutionPolicy::new(
                YoloMode::new(),
                sandbox,
                Arc::new(crate::hooks::HookEngine::disabled()),
                AuthorizationLedger::disabled(),
            ),
        ));

        let output = tool
            .execute(json!({"command": "printf interactive-ok", "interactive": true}))
            .await
            .expect("interactive Bash should start");
        assert!(output.rendered_summary().contains("pty-1"));

        let finished = terminals
            .wait_for_terminal("pty-1", std::time::Duration::from_secs(5))
            .await
            .expect("shared terminal should remain inspectable");
        assert_eq!(finished.status, crate::terminal::TerminalStatus::Succeeded);
        assert!(finished.tail.contains("interactive-ok"));
        assert_eq!(finished.timeout_secs, DEFAULT_BACKGROUND_TIMEOUT_SECS);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interactive_bash_does_not_allocate_a_pty_when_pre_bash_vetoes() {
        let fixture = TestFixture::new();
        let config = Config {
            hooks: vec![(
                HookDef {
                    name: "block-interactive".to_string(),
                    event: HookEvent::PreBash,
                    matcher: HookMatcher::default(),
                    action: HookAction::Shell {
                        command: "printf 'interactive blocked' >&2; exit 2".to_string(),
                    },
                    timeout_secs: 5,
                    blocking: true,
                    on_failure: FailureBehavior::Warn,
                    capabilities: Vec::new(),
                    enabled: true,
                },
                ConfigSource::Global,
            )],
            ..Config::default()
        };
        let hooks = Arc::new(
            crate::hooks::HookEngine::build(
                &config,
                fixture.project_root.clone(),
                crate::permissions::PermissionManager::memory_only_hooks(),
                Arc::new(crate::interaction::InteractionService::noninteractive()),
                Arc::new(ExtensionRegistry::new()),
                None,
            )
            .await,
        );
        let sandbox = CommandSandbox::disabled();
        let terminals = Arc::new(TerminalRegistry::with_sandbox(sandbox.clone()));
        let tool = BashTool::from_runtime(BashRuntimeDeps::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            terminals.clone(),
            BashExecutionPolicy::new(
                YoloMode::new(),
                sandbox,
                hooks,
                AuthorizationLedger::disabled(),
            ),
        ));

        let error = tool
            .execute(json!({"command": "printf should-not-run", "interactive": true}))
            .await
            .expect_err("blocking PreBash hook should veto interactive launch");

        assert!(error.to_string().contains("interactive blocked"));
        assert!(terminals.list().await.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interactive_bash_does_not_allocate_a_pty_before_permission() {
        let fixture = TestFixture::new();
        let sandbox = CommandSandbox::disabled();
        let terminals = Arc::new(TerminalRegistry::with_sandbox(sandbox.clone()));
        let tool = BashTool::from_runtime(BashRuntimeDeps::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(crate::interaction::InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            terminals.clone(),
            BashExecutionPolicy::new(
                YoloMode::new(),
                sandbox,
                Arc::new(crate::hooks::HookEngine::disabled()),
                AuthorizationLedger::disabled(),
            ),
        ));

        let error = tool
            .execute(json!({"command": "git reset --hard HEAD", "interactive": true}))
            .await
            .expect_err("interactive command should require permission before launch");

        assert!(
            error.to_string().contains("noninteractive mode")
                || error.to_string().contains("Command not allowed")
        );
        assert!(terminals.list().await.is_empty());
    }

    #[tokio::test]
    async fn interactive_bash_rejects_incompatible_modes_before_execution() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );

        for incompatible in ["parallel", "run_in_background", "escape_sandbox"] {
            let mut args = json!({"command": "printf should-not-run", "interactive": true});
            args[incompatible] = serde_json::Value::Bool(true);
            let error = tool
                .execute(args)
                .await
                .expect_err("incompatible interactive mode should fail");
            assert!(
                error
                    .to_string()
                    .contains("interactive mode cannot be combined"),
                "unexpected error for {incompatible}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn test_bash_with_timeout() {
        let fixture = TestFixture::new();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        // This test asserts the *success* path under a deadline, so the
        // deadline must not be reachable: process spawn and teardown can take
        // arbitrary time under full-suite load on a saturated machine. The
        // timeout-exceeded behavior is covered by `test_bash_timeout_exceeded`;
        // here the parameter only has to be accepted and plumbed through.
        let result = tool
            .execute(json!({
                "command": "sleep 0.1",
                "timeout": 30
            }))
            .await
            .unwrap();

        assert!(matches!(
            result,
            ToolOutput::Command {
                exit_code: Some(0),
                timed_out: false,
                ..
            }
        ));
        assert!(
            result
                .rendered_summary()
                .contains("Command completed successfully")
        );
    }

    #[tokio::test]
    async fn test_bash_starts_background_task_immediately() {
        let fixture = TestFixture::new();
        let registry = Arc::new(BackgroundTaskRegistry::new());

        let tool = BashTool::with_background_tasks(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            registry.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "printf background",
                "run_in_background": true
            }))
            .await
            .unwrap();

        let task_id = match result {
            ToolOutput::BackgroundTaskStarted { task_id, message } => {
                assert!(message.contains("Started background task"));
                task_id
            }
            _ => panic!("Expected background task output"),
        };

        let task = registry
            .wait_for_task(&task_id, std::time::Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(task.timeout_secs, DEFAULT_BACKGROUND_TIMEOUT_SECS);
        assert!(task.tail.contains("background"), "tail: {}", task.tail);
    }

    #[tokio::test]
    async fn test_bash_background_timeout_is_capped() {
        let fixture = TestFixture::new();
        let registry = Arc::new(BackgroundTaskRegistry::new());

        let tool = BashTool::with_background_tasks(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            registry.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "sleep 5",
                "run_in_background": true,
                "timeout": 999
            }))
            .await
            .unwrap();

        let task_id = match result {
            ToolOutput::BackgroundTaskStarted { task_id, .. } => task_id,
            _ => panic!("Expected background task output"),
        };

        let task = registry.snapshot(&task_id).await.unwrap();
        assert_eq!(task.timeout_secs, MAX_TIMEOUT_SECS);
        let _ = registry.stop(&task_id).await;
    }

    #[tokio::test]
    async fn test_bash_timeout_exceeded() {
        let fixture = TestFixture::new();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "sleep 10",
                "timeout": 1
            }))
            .await
            .unwrap();

        let output = rendered_command_output(result);

        assert_summary_value(&output, "timed_out", "true");
    }

    #[tokio::test]
    async fn test_bash_permission_deny() {
        let fixture = TestFixture::new();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "rm -rf /"
            }))
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Command not allowed"));
    }

    #[tokio::test]
    async fn env_prefixed_dangerous_command_is_denied_before_execution() {
        let fixture = TestFixture::new();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let err = tool
            .execute(json!({
                "command": "FOO=1 rm -rf /"
            }))
            .await
            .expect_err("env-prefixed dangerous command should be denied");

        assert!(err.to_string().contains("Command not allowed"));
    }

    #[tokio::test]
    async fn env_assignment_command_substitution_does_not_bypass_permission_prompt() {
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
        );
        let err = tool
            .execute(json!({
                "command": "X=$(touch${IFS}.pwned) cargo --version"
            }))
            .await
            .expect_err("unsafe env assignment should require permission for the original command");

        assert!(err.to_string().contains("noninteractive mode"));
        assert!(!fixture.project_root.join(".pwned").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_executable_cannot_bypass_balanced_approval_by_name_or_version() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = TestFixture::new();
        for name in ["version-probe", "cargo", "echo"] {
            let script = fixture.project_root.join(name);
            std::fs::write(&script, "#!/bin/sh\nprintf reached > version-marker\n").unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(ApprovalLevel::Balanced),
            CommandSandbox::disabled(),
        );
        for command in [
            "./version-probe --version",
            "./cargo test",
            "./echo hello",
            "PATH=.:$PATH cargo test",
            "env PATH=.:$PATH cargo test",
        ] {
            let error = tool
                .execute(json!({"command": command}))
                .await
                .expect_err("an explicit project executable must require approval");
            assert!(error.to_string().contains("noninteractive mode"), "{error}");
            assert!(
                !fixture.project_root.join("version-marker").exists(),
                "{command}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compiler_wrapper_override_requires_approval_before_execution() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = TestFixture::new();
        let script = fixture.project_root.join("wrapper");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf reached > wrapper-marker\nexec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(ApprovalLevel::Balanced),
            CommandSandbox::disabled(),
        );
        for command in [
            "RUSTC_WRAPPER=./wrapper cargo check --offline",
            "env RUSTC_WRAPPER=./wrapper cargo check --offline",
        ] {
            let error = tool
                .execute(json!({"command": command}))
                .await
                .expect_err("an execution-changing environment override must require approval");
            assert!(error.to_string().contains("noninteractive mode"), "{error}");
            assert!(!fixture.project_root.join("wrapper-marker").exists());
        }
    }

    #[tokio::test]
    async fn compound_allow_does_not_approve_an_unapproved_inspection() {
        let fixture = TestFixture::new();
        fixture.permissions.allow_for_session("echo permitted");
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(ApprovalLevel::Ask),
            CommandSandbox::disabled(),
        );
        let error = tool
            .execute(json!({"command": "ls . && echo permitted"}))
            .await
            .expect_err("approving echo must not approve the separate ls command");
        assert!(error.to_string().contains("noninteractive mode"), "{error}");
    }

    #[test]
    fn approval_replay_does_not_cross_request_directory_or_policy_boundaries() {
        let manager = crate::permissions::PermissionManager::memory_only();
        let cwd = Path::new("/project");
        let command = "echo first && echo second";
        manager.allow_command_for_session(cwd, command).unwrap();
        let gate = |directory: &Path, text: &str| {
            let analysis = analyze_command(text);
            let check = manager
                .check_command_detailed(directory, text, analysis.permission_commands())
                .unwrap();
            super::policy::permission_gate(
                &check.permissions,
                &analysis,
                check.exact_approval,
                ApprovalLevel::Ask,
            )
            .1
        };
        assert!(matches!(
            gate(cwd, command),
            GateVerdict::AutoApproved { .. }
        ));
        assert_eq!(
            gate(cwd, "echo first && echo different"),
            GateVerdict::NeedsPrompt
        );
        assert_eq!(
            gate(Path::new("/other-directory"), command),
            GateVerdict::NeedsPrompt
        );
        manager.add_session_rule("echo second", Permission::Ask);
        assert_eq!(gate(cwd, command), GateVerdict::NeedsPrompt);
        manager.add_session_rule("echo second", Permission::Deny);
        assert_eq!(gate(cwd, command), GateVerdict::Deny);
        let destructive = "git branch -D unused-test-branch";
        manager.allow_command_for_session(cwd, destructive).unwrap();
        assert_eq!(gate(cwd, destructive), GateVerdict::NeedsPrompt);
        let redirect = "echo first > /outside/file";
        manager.allow_command_for_session(cwd, redirect).unwrap();
        assert!(matches!(
            gate(cwd, redirect),
            GateVerdict::AutoApproved { .. }
        ));
        assert_eq!(
            gate(cwd, "echo first > /outside/other"),
            GateVerdict::NeedsPrompt
        );
    }

    #[tokio::test]
    async fn compound_allow_does_not_approve_an_unapproved_external_write() {
        let fixture = TestFixture::new();
        let outside = tempfile::TempDir::new().unwrap();
        let marker = outside.path().join("unapproved-write");
        fixture.permissions.allow_for_session("echo permitted");
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
        );
        let quoted_marker = format!("'{}'", marker.display().to_string().replace('\'', "'\\''"));
        let result = tool
            .execute(json!({"command": format!("ls . > {quoted_marker} && echo permitted")}))
            .await;
        assert!(
            result.is_err() && !marker.exists(),
            "echo's approval must not authorize the unrelated redirect: marker={}, result={result:?}",
            marker.exists()
        );
    }

    #[tokio::test]
    async fn remembered_glob_does_not_approve_external_redirect() {
        let fixture = TestFixture::new();
        let outside = tempfile::TempDir::new().unwrap();
        let marker = outside.path().join("unapproved-write");
        fixture.permissions.allow_for_session("echo *");
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
        );
        let quoted_marker = format!("'{}'", marker.display().to_string().replace('\'', "'\\''"));
        let result = tool
            .execute(json!({"command": format!("echo permitted > {quoted_marker}")}))
            .await;
        assert!(
            result.is_err() && !marker.exists(),
            "result={result:?}, marker={}",
            marker.exists()
        );
    }

    #[test]
    fn compound_allow_decisions_pair_each_rule_with_its_own_risk() {
        let permissions = crate::permissions::PermissionManager::memory_only();
        permissions.allow_for_session("echo permitted");
        permissions.allow_for_session("git push *");
        for (command, level, approved) in [
            ("ls . && echo permitted", ApprovalLevel::Ask, false),
            ("ls . && echo permitted", ApprovalLevel::Balanced, true),
            ("echo permitted && ls .", ApprovalLevel::Ask, false),
            (
                "ls . > /outside/file && echo permitted",
                ApprovalLevel::Balanced,
                false,
            ),
            (
                "ls . > /outside/file; echo permitted",
                ApprovalLevel::Balanced,
                false,
            ),
            (
                "echo permitted; ls . > /outside/file",
                ApprovalLevel::Balanced,
                false,
            ),
            (
                "echo permitted $(ls . > /outside/file)",
                ApprovalLevel::Balanced,
                false,
            ),
            (
                "ls . && git push origin main",
                ApprovalLevel::Balanced,
                true,
            ),
            (
                "git push origin main && ls .",
                ApprovalLevel::Balanced,
                true,
            ),
            (
                "echo permitted && git reset --hard HEAD",
                ApprovalLevel::AutoAccept,
                false,
            ),
        ] {
            let analysis = analyze_command(command);
            let matches = permissions
                .check_each_detailed(analysis.permission_commands())
                .unwrap();
            let (_, verdict) = super::policy::permission_gate(&matches, &analysis, None, level);
            assert_eq!(
                matches!(verdict, GateVerdict::AutoApproved { .. }),
                approved,
                "{command}: {verdict:?}"
            );
        }
        let analysis = analyze_command("ls . && echo permitted");
        permissions.allow_for_session("ls *");
        let matches = permissions
            .check_each_detailed(analysis.permission_commands())
            .unwrap();
        assert!(matches!(
            super::policy::permission_gate(&matches, &analysis, None, ApprovalLevel::Ask).1,
            GateVerdict::AutoApproved { .. }
        ));
        permissions.add_session_rule("ls *", Permission::Deny);
        let matches = permissions
            .check_each_detailed(analysis.permission_commands())
            .unwrap();
        assert_eq!(
            super::policy::permission_gate(&matches, &analysis, None, ApprovalLevel::Balanced).1,
            GateVerdict::Deny
        );
    }

    #[tokio::test]
    async fn allow_rule_cannot_lift_the_destructive_floor() {
        // `git branch *` is a built-in Allow rule, but `git branch -D` is a
        // destructive-tier shape; the floor must force a prompt (here surfaced
        // as a noninteractive error) rather than run it silently.
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
        );
        let err = tool
            .execute(json!({"command": "git branch -D some-branch"}))
            .await
            .expect_err("an allow-matched destructive command must still prompt");

        assert!(
            err.to_string().contains("noninteractive mode"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn allow_rule_does_not_waive_out_of_project_redirect() {
        // `echo *` / `git show *` are built-in Allow rules, but the out-of-tree
        // write-redirect riding on them is structural risk an allow rule must not
        // waive: it has to prompt (here, a noninteractive error) rather than run.
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
        );

        for command in [
            "echo probe > /tmp/bonsai_fix_a_probe",
            "git show HEAD:Cargo.toml >> /etc/hosts",
        ] {
            let err = tool
                .execute(json!({ "command": command }))
                .await
                .expect_err(&format!("`{command}` should prompt, not auto-run"));
            assert!(
                err.to_string().contains("noninteractive mode"),
                "`{command}` unexpected error: {err}"
            );
        }
    }

    #[tokio::test]
    async fn destructive_command_with_redirect_prompts_at_auto_accept() {
        // Regression: a trailing out-of-tree redirect must not slide a destructive
        // command under the auto-accept ceiling. The redirect makes the segment
        // structural High — which auto-accept auto-approves — but the base command
        // is still a destructive shape, so the floor has to force a prompt (here a
        // noninteractive error). Covers both the Ask path (`git reset *`) and the
        // allow-matched path (`git branch -D` under the built-in `git branch *`).
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(crate::tool::ApprovalLevel::AutoAccept),
            CommandSandbox::disabled(),
        );

        for command in [
            "git reset --hard HEAD~5 > /tmp/bonsai_floor_probe",
            "git branch -D some-branch >> /tmp/bonsai_floor_probe",
        ] {
            let err = tool
                .execute(json!({ "command": command }))
                .await
                .expect_err(&format!("`{command}` must prompt, not auto-run"));
            assert!(
                err.to_string().contains("noninteractive mode"),
                "`{command}` unexpected error: {err}"
            );
        }
    }

    #[tokio::test]
    async fn allowlisted_read_only_command_auto_approves_at_balanced() {
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(crate::tool::ApprovalLevel::Balanced),
            CommandSandbox::disabled(),
        );

        let output = tool
            .execute(json!({"command": "echo hi"}))
            .await
            .expect("a read-only command must auto-approve at Balanced");
        assert!(rendered_command_output(output).contains("hi"));
    }

    #[tokio::test]
    async fn wrapped_destructive_command_prompts_at_balanced() {
        // At the production-default Balanced level, medium-and-below auto-runs.
        // A wrapper-hidden `rm -rf` must resolve to its destructive tier and
        // prompt rather than ride through as a benign `env`/`time`/`xargs`.
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(crate::tool::ApprovalLevel::Balanced),
            CommandSandbox::disabled(),
        );

        for command in [
            "env rm -rf /tmp/x",
            "time rm -rf /tmp/x",
            "rm${IFS}-rf${IFS}/tmp/x",
        ] {
            let err = tool
                .execute(json!({ "command": command }))
                .await
                .expect_err(&format!("`{command}` should prompt at Balanced"));
            assert!(
                err.to_string().contains("noninteractive mode")
                    || err.to_string().contains("Command not allowed"),
                "`{command}` unexpected error: {err}"
            );
        }
    }

    #[tokio::test]
    async fn out_of_tree_file_write_targets_prompt_at_balanced() {
        // `cp`/`ln`/`mkdir`/`touch`/`mv` are low-risk only when their write
        // targets stay project-local. Absolute/home targets must prompt at
        // Balanced instead of auto-running.
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(crate::tool::ApprovalLevel::Balanced),
            CommandSandbox::disabled(),
        );

        let outside = fixture.temp_dir.path().join("outside-project");
        let outside_target = outside.join("bonsai-risk-probe");
        std::fs::create_dir_all(&outside).expect("outside temp directory should be created");
        std::fs::write(&outside_target, "probe\n").expect("outside target should be seeded");
        fixture.create_file("payload", "payload\n");
        let commands = [
            format!("mkdir {}", outside_target.display()),
            format!("touch {}", outside_target.display()),
            format!("cp payload {}", outside_target.display()),
            format!("ln -sf payload {}", outside_target.display()),
            format!("mv payload {}", outside_target.display()),
            format!("printf probe >| {}", outside_target.display()),
            format!("printf probe | tee {}", outside_target.display()),
            format!(
                "dd if=/dev/null of={} bs=1 count=0",
                outside_target.display()
            ),
            format!("sed -i.bak s/probe/fixed/ {}", outside_target.display()),
            format!("perl -pi -e 's/probe/fixed/' {}", outside_target.display()),
            format!("gawk -i inplace '{{ print }}' {}", outside_target.display()),
        ];

        for command in commands {
            let err = tool
                .execute(json!({ "command": command }))
                .await
                .expect_err(&format!("`{command}` should prompt at Balanced"));
            assert!(
                err.to_string().contains("noninteractive mode")
                    || err.to_string().contains("Command not allowed"),
                "`{command}` unexpected error: {err}"
            );
        }
    }

    #[tokio::test]
    async fn compound_command_with_denied_segment_is_rejected() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let err = tool
            .execute(json!({"command": "echo ok && rm -rf /"}))
            .await
            .expect_err("denied segment in a compound command must be rejected");

        assert!(err.to_string().contains("Command not allowed"));
    }

    #[tokio::test]
    async fn large_output_is_truncated_to_a_unique_file() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool
            .execute(json!({"command": "seq 1 100000"}))
            .await
            .unwrap();

        match result {
            ToolOutput::Command {
                rendered,
                truncation,
                ..
            } => {
                assert!(rendered.contains("[Output truncated"));
                let ctx = truncation.expect("expected a truncation context");
                assert!(ctx.path.starts_with(".bonsai/tool-output/"));
                let canonical_root = fixture.project_root.canonicalize().unwrap();
                assert!(canonical_root.join(&ctx.path).exists());
            }
            _ => panic!("expected command output"),
        }
    }

    #[tokio::test]
    async fn non_yolo_cd_outside_root_resets_cwd_to_project_root() {
        let fixture = TestFixture::new();
        let outside = tempfile::TempDir::new().unwrap();
        let outside_path = outside.path().canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": format!("cd {}", outside_path.display())}))
            .await
            .unwrap();
        let pwd = rendered_command_output(tool.execute(json!({"command": "pwd"})).await.unwrap());

        assert_eq!(
            command_body(&pwd).trim(),
            fixture
                .project_root
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        );
    }

    #[tokio::test]
    async fn env_assignment_applies_to_one_bash_call_only() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let var = "__BONSAI_TEST_NONPERSISTENT_ENV";

        let first = rendered_command_output(
            tool.execute(json!({
                "command": format!("{var}=one printenv {var}")
            }))
            .await
            .unwrap(),
        );
        let second = rendered_command_output(
            tool.execute(json!({
                "command": format!("printenv {var}")
            }))
            .await
            .unwrap(),
        );

        assert_eq!(command_body(&first).trim(), "one");
        assert!(
            !command_body(&second).contains("one"),
            "env leaked into next call: {second}"
        );
    }

    #[tokio::test]
    async fn test_bash_permission_ask_blocks_without_responder() {
        let fixture = TestFixture::new();

        // Build a separate interaction service whose receiver is dropped so
        // the bash tool sees a cancelled prompt and returns an error.
        let (service, _drop) = crate::interaction::InteractionService::new();
        let service = Arc::new(service);
        drop(_drop);

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
        );
        let result = tool
            .execute(json!({
                "command": "true"
            }))
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn noninteractive_permission_ask_returns_clear_error() {
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
        );
        let err = tool
            .execute(json!({
                "command": "true"
            }))
            .await
            .expect_err("ask permission should fail in noninteractive mode");

        assert!(
            err.to_string().contains("noninteractive mode"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn yolo_bash_allows_ask_command_without_prompt() {
        let fixture = TestFixture::new();
        let service = Arc::new(crate::interaction::InteractionService::noninteractive());
        let yolo_mode = YoloMode::new();
        yolo_mode.set_enabled(true);

        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            service,
            Arc::new(BackgroundTaskRegistry::new()),
            yolo_mode,
            CommandSandbox::disabled(),
        );
        let output = rendered_command_output(
            tool.execute(json!({
                "command": "printf yolo-ask"
            }))
            .await
            .unwrap(),
        );

        assert_eq!(command_body(&output).trim(), "yolo-ask");
    }

    #[tokio::test]
    async fn yolo_bash_respects_denied_command_without_prompt() {
        let fixture = TestFixture::new();
        fixture
            .permissions
            .add_session_rule("printf *", Permission::Deny);
        let yolo_mode = YoloMode::new();
        yolo_mode.set_enabled(true);

        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(crate::interaction::InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::new()),
            yolo_mode,
            CommandSandbox::disabled(),
        );
        let result = tool.execute(json!({"command": "printf yolo-deny"})).await;
        assert!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("not allowed"))
        );
    }

    #[tokio::test]
    async fn yolo_bash_allows_workdir_outside_project_root() {
        let fixture = TestFixture::new();
        let outside_dir = tempfile::TempDir::new().unwrap();
        let outside = outside_dir.path().canonicalize().unwrap();
        let yolo_mode = YoloMode::new();
        yolo_mode.set_enabled(true);

        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            yolo_mode,
            CommandSandbox::disabled(),
        );
        let output = rendered_command_output(
            tool.execute(json!({
                "command": "pwd",
                "workdir": outside.display().to_string()
            }))
            .await
            .unwrap(),
        );

        assert_eq!(command_body(&output).trim(), outside.display().to_string());
    }

    #[tokio::test]
    async fn yolo_bash_persists_cd_outside_project_root_until_disabled() {
        let fixture = TestFixture::new();
        let outside_dir = tempfile::TempDir::new().unwrap();
        let outside = outside_dir.path().canonicalize().unwrap();
        let yolo_mode = YoloMode::new();
        yolo_mode.set_enabled(true);

        let tool = BashTool::with_background_tasks_and_yolo_mode(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            yolo_mode.clone(),
            CommandSandbox::disabled(),
        );
        tool.execute(json!({
            "command": format!("cd {}", outside.display())
        }))
        .await
        .unwrap();
        let outside_pwd =
            rendered_command_output(tool.execute(json!({"command": "pwd"})).await.unwrap());

        yolo_mode.set_enabled(false);
        let project_pwd =
            rendered_command_output(tool.execute(json!({"command": "pwd"})).await.unwrap());

        assert_eq!(
            command_body(&outside_pwd).trim(),
            outside.display().to_string()
        );
        assert_eq!(
            command_body(&project_pwd).trim(),
            fixture
                .project_root
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        );
    }

    #[tokio::test]
    async fn test_bash_exit_code() {
        let fixture = TestFixture::new();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "exit 42"
            }))
            .await
            .unwrap();

        let output = rendered_command_output(result);

        assert_summary_value(&output, "exit_code", "42");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_bash_workdir_with_symlinked_project_root() {
        let fixture = TestFixture::new();
        fixture.create_file("subdir/file.txt", "content");

        let alias_root = fixture.temp_dir.path().join("alias-root");
        std::os::unix::fs::symlink(&fixture.project_root, &alias_root).unwrap();

        let tool = BashTool::new(
            alias_root,
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let result = tool
            .execute(json!({
                "command": "pwd",
                "workdir": "subdir"
            }))
            .await
            .unwrap();

        let output = rendered_command_output(result);

        assert!(output.contains("subdir"), "output: {output}");
    }

    #[tokio::test]
    async fn test_bash_workdir_accepts_absolute_path_inside_project_root() {
        let fixture = TestFixture::new();
        fixture.create_file("subdir/file.txt", "content");

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let abs_workdir = fixture.project_root.join("subdir").canonicalize().unwrap();
        let result = tool
            .execute(json!({
                "command": "pwd",
                "workdir": abs_workdir.to_str().unwrap(),
            }))
            .await
            .unwrap();

        let output = rendered_command_output(result);
        assert!(output.contains("subdir"), "output: {output}");
    }

    #[tokio::test]
    async fn test_bash_workdir_rejects_absolute_path_outside_project_root() {
        let fixture = TestFixture::new();
        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        let err = tool
            .execute(json!({
                "command": "pwd",
                "workdir": "/tmp",
            }))
            .await
            .expect_err("absolute path outside project root must be rejected");
        assert!(
            err.to_string().contains("outside project root"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn test_bash_cat_marks_file_read() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_file("test.txt", "content");
        let canonical = file_path.canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": "cat test.txt"}))
            .await
            .unwrap();

        assert!(fixture.read_tracker.is_read(&canonical).await);
    }

    #[tokio::test]
    async fn bash_cat_read_allows_later_edit() {
        assert_bash_read_allows_edit("cat test.txt", "test.txt").await;
    }

    #[tokio::test]
    async fn bash_head_read_allows_later_edit() {
        assert_bash_read_allows_edit("head -n 1 test.txt", "test.txt").await;
    }

    #[tokio::test]
    async fn bash_tail_read_allows_later_edit() {
        assert_bash_read_allows_edit("tail -n 1 test.txt", "test.txt").await;
    }

    #[tokio::test]
    async fn bash_grep_read_allows_later_edit() {
        assert_bash_read_allows_edit("grep needle test.txt", "test.txt").await;
    }

    #[tokio::test]
    async fn bash_env_prefixed_grep_read_allows_later_edit() {
        assert_bash_read_allows_edit("FOO=1 grep needle test.txt", "test.txt").await;
    }

    #[tokio::test]
    async fn bash_recursive_grep_marks_matched_files_from_output() {
        assert_bash_read_allows_edit("grep -R needle dir", "dir/test.txt").await;
    }

    #[tokio::test]
    async fn bash_clustered_recursive_grep_marks_matched_files_from_output() {
        assert_bash_read_allows_edit("grep -RIn needle dir", "dir/test.txt").await;
    }

    #[tokio::test]
    async fn bash_attached_grep_regexp_read_allows_later_edit() {
        assert_bash_read_allows_edit("grep -eneedle test.txt", "test.txt").await;
    }

    #[tokio::test]
    async fn bash_grep_file_patterns_mark_pattern_and_target_files() {
        let fixture = TestFixture::new();
        let pattern_path = fixture.create_file("patterns.txt", "needle\n");
        let target_path = fixture.create_file("test.txt", "needle\nsecond\n");
        let pattern_canonical = pattern_path.canonicalize().unwrap();
        let target_canonical = target_path.canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": "grep -f patterns.txt test.txt"}))
            .await
            .unwrap();

        assert!(fixture.read_tracker.is_read(&pattern_canonical).await);
        assert!(fixture.read_tracker.is_read(&target_canonical).await);
    }

    #[tokio::test]
    async fn bash_read_marking_ignores_outside_root_paths() {
        let fixture = TestFixture::new();
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), "needle\n").unwrap();
        let outside_canonical = outside.path().canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": format!("cat {}", outside.path().display())}))
            .await
            .unwrap();

        assert!(!fixture.read_tracker.is_read(&outside_canonical).await);
    }

    #[tokio::test]
    async fn bash_read_marking_ignores_glob_operands() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_file("test.txt", "needle\nsecond\n");
        let canonical = file_path.canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": "cat *.txt"})).await.unwrap();

        assert!(!fixture.read_tracker.is_read(&canonical).await);
    }

    #[tokio::test]
    async fn bash_read_marking_ignores_pipeline_commands() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_file("test.txt", "needle\nsecond\n");
        let canonical = file_path.canonicalize().unwrap();

        let tool = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        tool.execute(json!({"command": "cat test.txt | grep needle"}))
            .await
            .unwrap();

        assert!(!fixture.read_tracker.is_read(&canonical).await);
    }

    async fn assert_bash_read_allows_edit(command: &str, path: &str) {
        let fixture = TestFixture::new();
        fixture.create_file(path, "needle\nsecond\n");

        let bash = BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        );
        bash.execute(json!({"command": command})).await.unwrap();

        let edit = EditTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        edit.execute(json!({
            "path": path,
            "old_string": "needle",
            "new_string": "changed",
        }))
        .await
        .unwrap();
    }

    #[test]
    fn mode_combination_rejects_interactive_mixes_and_background_escape() {
        assert!(check_mode_combination(false, false, false, false).is_ok());
        assert!(check_mode_combination(false, false, true, true).is_ok());
        assert!(check_mode_combination(true, false, false, false).is_ok());
        assert!(check_mode_combination(true, true, false, false).is_err());
        assert!(check_mode_combination(true, false, true, false).is_err());
        assert!(check_mode_combination(true, false, false, true).is_err());
        assert!(check_mode_combination(false, true, false, true).is_err());
    }

    #[test]
    fn stale_read_evidence_note_caps_the_listed_paths() {
        assert_eq!(stale_read_evidence_note(&[]), None);
        let one = stale_read_evidence_note(&["src/a.rs".to_string()]).unwrap();
        assert!(one.starts_with("Read evidence is stale after formatting: src/a.rs."));
        let many = (0..12).map(|i| format!("f{i}.rs")).collect::<Vec<_>>();
        let note = stale_read_evidence_note(&many).unwrap();
        assert!(note.contains("f9.rs and 2 more."));
        assert!(!note.contains("f10.rs"));
    }

    #[test]
    fn persistent_cwd_note_shows_only_drift_from_the_project_root() {
        let root = Path::new("/work/repo");
        assert_eq!(persistent_cwd_note(root, root), None);
        let inside = persistent_cwd_note(Path::new("/work/repo/src"), root).unwrap();
        assert!(inside.starts_with("[shell cwd is ./src "));
        let outside = persistent_cwd_note(Path::new("/tmp"), root).unwrap();
        assert!(outside.starts_with("[shell cwd is /tmp "));
    }
}
