//! A worktree of its own for each task of a batch that writes.
//!
//! The subagent runs inside the parent's call, so its budget, usage and
//! permission prompts work as for any other. Creating and settling its
//! worktree run as tasks of their own: a cancelled call is dropped at once,
//! and neither may stop halfway.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use futures::future::BoxFuture;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::runner::SubagentToolRegistryFactory;
use crate::background::BackgroundTaskRegistry;
use crate::config::{Config, VerificationConfig};
use crate::output::SharedSink;
use crate::recovery::{
    BatchBaseline, Checkout, CheckoutTask, Combination, SettledCheckout, StartingPoint,
};
use crate::resource::skill::SharedSkillRegistry;
use crate::sandbox::CommandSandbox;
use crate::storage::{
    CheckoutCheck, CheckoutOutcome, CheckoutUsage, RecoveryId, SetupState, Storage,
};
use crate::terminal::TerminalRegistry;
use crate::tool::write_scope::WriteScope;
use crate::tool::{
    ProjectInfoRuntime, ReadFolders, ReadTracker, SharedActiveSessionId, Tool,
    ToolExecutionContext, ToolOutput, ToolRegistry,
};
use crate::verification::{
    FinalResult, VerificationBinding, VerificationCheckRecord, VerificationCheckStatus,
    VerificationRunRecord, VerificationRunStatus, VerifyAfterEdit, final_results_by,
};
use crate::workspace_trust::{WorkspaceTrust, WorkspaceTrustGate};

/// Longest a setup command or check may take, the most the shell tool allows.
const COMMAND_TIMEOUT_SECS: u64 = 900;
/// The end of a failed command's output, for the report.
const TAIL_LINES: usize = 40;
/// How long background commands of a finished subagent get to stop.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Only ordinary delegation inherits the folders opened in the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadScope {
    Session,
    Checkout,
}

/// What the tools in a checkout may use.
#[derive(Debug)]
pub(crate) struct CheckoutAccess {
    pub(crate) reads: ReadScope,
    pub(crate) root: PathBuf,
    /// A writable folder outside the worktree.
    pub(crate) build: Option<PathBuf>,
    pub(crate) environment: BTreeMap<String, String>,
    /// The only files the task may write, or all of the checkout's.
    pub(crate) paths: Option<Arc<WriteScope>>,
}

/// Tools bound to one checkout, and the processes they start.
pub(crate) struct CheckoutTools {
    pub(crate) memory: Option<Arc<crate::memory::MemoryService>>,
    pub(crate) registry_factory: SubagentToolRegistryFactory,
    pub(crate) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(crate) terminals: Arc<TerminalRegistry>,
    pub(crate) sandbox: CommandSandbox,
}

pub(crate) type CheckoutToolsFactory = Arc<dyn Fn(CheckoutAccess) -> CheckoutTools + Send + Sync>;

/// What tasks get that work in another folder than the project. All of it
/// belongs to that folder.
pub(crate) struct Elsewhere {
    pub(crate) config: Arc<Config>,
    pub(crate) tools: CheckoutToolsFactory,
    pub(crate) context: FolderContext,
}

/// What a subagent knows in another folder.
#[derive(Clone)]
pub(crate) struct FolderContext {
    pub(crate) root: PathBuf,
    pub(crate) skills: SharedSkillRegistry,
    pub(crate) read_folders: ReadFolders,
}

pub(crate) type ElsewhereLoader =
    Arc<dyn Fn(PathBuf) -> BoxFuture<'static, Result<Elsewhere>> + Send + Sync>;

/// Gives tasks their worktrees in one session.
#[derive(Clone)]
pub(crate) struct CheckoutHost {
    pub(super) reads: ReadScope,
    storage: Storage,
    session: SharedActiveSessionId,
    config: Arc<Config>,
    /// `config` as a subagent sees it: the project's checks, but no automatic
    /// ones after an edit.
    child_config: Arc<Config>,
    tools: CheckoutToolsFactory,
    elsewhere: ElsewhereLoader,
    /// `None` for the project, whose runner knows its own.
    context: Option<FolderContext>,
}

impl std::fmt::Debug for CheckoutHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckoutHost").finish_non_exhaustive()
    }
}

/// A check that passed, as it can run again in another worktree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct PassedCheck {
    /// As the subagent wrote it, so never saved or shown as is.
    pub(super) command: String,
    /// Where in the project it ran.
    pub(super) folder: PathBuf,
}

/// Keep the relative directory in the report and in requests for repairs.
pub(super) fn check_label(command: &str, folder: Option<&Path>) -> String {
    let label = match folder.filter(|path| !path.as_os_str().is_empty()) {
        Some(folder) => format!("{command} (in {})", folder.display()),
        None => command.to_owned(),
    };
    let shown = label.replace(char::is_control, " ");
    crate::redact::redact(&shown).into_owned()
}

/// What a subagent's checks said about the files it ended with.
#[derive(Debug, Clone, Default)]
pub(super) struct FinalChecks {
    /// Display only. These attempts supply neither a result nor a replay target.
    pub(super) unconfirmed: usize,
    pub(super) results: Vec<CheckoutCheck>,
    pub(super) passed: Vec<PassedCheck>,
}

/// The checks a subagent ran, filled in when it ends.
#[derive(Debug, Clone, Default)]
pub(crate) struct ChildChecks(Arc<Mutex<FinalChecks>>);

impl ChildChecks {
    pub(super) fn record(&self, runs: &[VerificationRunRecord]) {
        fn key(check: &VerificationCheckRecord) -> (&str, Option<&Path>) {
            let folder = match &check.binding {
                Some(VerificationBinding::Bound { identity, .. }) => {
                    Path::new(&identity.command_cwd)
                        .strip_prefix(&identity.project_root)
                        .ok()
                }
                _ => None,
            };
            (check.command.as_str(), folder)
        }
        // Pending also covers checks that never ran. Count only observed exits,
        // once per command and folder, unless we can show a result for that key.
        let mut unconfirmed: BTreeSet<_> = runs
            .iter()
            .filter(|run| run.status == VerificationRunStatus::Incomplete)
            .flat_map(|run| &run.checks)
            .filter(|check| {
                check.status == VerificationCheckStatus::Pending && check.exit_code.is_some()
            })
            .map(key)
            .collect();
        let mut checks = FinalChecks::default();
        for ((command, folder), result) in final_results_by(runs, key) {
            unconfirmed.remove(&(command, folder));
            let shown = check_label(command, folder);
            if let Some(folder) = folder
                && result == FinalResult::Passed
            {
                checks.passed.push(PassedCheck {
                    command: command.to_owned(),
                    folder: folder.to_owned(),
                });
            }
            checks.results.push(CheckoutCheck {
                root_command: folder.is_some_and(|path| path.as_os_str().is_empty())
                    && command == shown,
                command: shown,
                result,
            });
        }
        checks.unconfirmed = unconfirmed.len();
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = checks;
    }

    fn take(&self) -> FinalChecks {
        std::mem::take(&mut self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

impl CheckoutHost {
    pub(crate) fn new(
        storage: Storage,
        session: SharedActiveSessionId,
        config: Arc<Config>,
        tools: CheckoutToolsFactory,
        elsewhere: ElsewhereLoader,
    ) -> Self {
        Self {
            storage,
            session,
            reads: ReadScope::Session,
            child_config: Arc::new(child_config(&config)),
            config,
            tools,
            elsewhere,
            context: None,
        }
    }

    /// The same for tasks that work in `folder`, which the user opened.
    ///
    /// # Errors
    ///
    /// Fails when the user has not trusted that folder by itself.
    pub(super) async fn for_folder(&self, folder: &Path) -> Result<Self> {
        let project = self.storage.ensure_project(folder).await?;
        let gate = WorkspaceTrustGate::load(self.storage.clone(), project).await?;
        ensure!(
            gate.state() == WorkspaceTrust::Trusted,
            "the user has not trusted {} yet. They can start `bonsai` there once and trust it",
            folder.display()
        );
        let Elsewhere {
            config,
            tools,
            context,
        } = (self.elsewhere)(folder.to_owned()).await?;
        Ok(Self {
            storage: self.storage.clone(),
            session: self.session.clone(),
            child_config: Arc::new(child_config(&config)),
            config,
            tools,
            elsewhere: self.elsewhere.clone(),
            reads: self.reads,
            context: Some(context),
        })
    }

    /// Record what every task of a batch starts from.
    ///
    /// # Errors
    ///
    /// Fails when tasks cannot get worktrees here, saying why.
    pub(super) async fn baseline(
        &self,
        project_root: &Path,
        trust: WorkspaceTrust,
        tasks: BTreeMap<String, Option<Vec<String>>>,
    ) -> Result<BatchBaseline> {
        ensure!(
            trust == WorkspaceTrust::Trusted,
            "this session does not trust the project. Trust given now applies after a restart"
        );
        let session = *self.session.lock().await;
        let session = session.context("this session is not saved")?;
        let batch =
            crate::tool::current_tool_call_id().unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let packages = crate::packages::PackageBatch::load(project_root, tasks).await?;
        BatchBaseline::record_scoped(
            self.storage.clone(),
            session,
            &batch,
            project_root,
            &self.config.worktree,
            packages,
        )
        .await
    }

    /// What to tell the user before the first task with these tools is set up,
    /// which can take minutes.
    pub(super) fn setup_notice(&self, registry: &ToolRegistry) -> Option<String> {
        self.needs_setup(registry).then(|| {
            let commands = self.config.worktree.setup.join("; ");
            format!(
                "Setting up worktrees for subagents: {}",
                crate::redact::redact(&commands)
            )
        })
    }

    /// The project's checks.
    pub(super) fn verification(&self) -> &VerificationConfig {
        &self.config.verification
    }

    /// Whether a task with these tools needs the project's setup commands.
    fn needs_setup(&self, registry: &ToolRegistry) -> bool {
        !self.config.worktree.setup.is_empty() && registry.get("bash").is_some()
    }
}

/// `config` as a subagent sees it.
fn child_config(config: &Config) -> Config {
    let mut child = Config {
        verification: config.verification.clone(),
        ..Config::default()
    };
    child.verification.after_edit = VerifyAfterEdit::Off;
    child
}

/// One subagent's worktree, with its tools. Whatever ends the run, the files
/// are captured: also when this is dropped.
pub(super) struct Workspace {
    reads: ReadScope,
    memory: Option<Arc<crate::memory::MemoryService>>,
    root: PathBuf,
    id: RecoveryId,
    registry_factory: SubagentToolRegistryFactory,
    config: Arc<Config>,
    context: Option<FolderContext>,
    sandbox: CommandSandbox,
    checks: ChildChecks,
    work: Option<Work>,
}

/// What happens to the files of a task that was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leftover {
    /// They are its work, and wait for the user.
    Keep,
    /// They are only made of what others left.
    Discard,
}

/// What must be settled in the end.
struct Work {
    storage: Storage,
    leftover: Leftover,
    task: String,
    /// Hears about changes that a stopped task leaves behind. The run that
    /// asked for the task no longer reports them.
    observer: Option<SharedSink>,
    checkout: Checkout,
    background_tasks: Arc<BackgroundTaskRegistry>,
    terminals: Arc<TerminalRegistry>,
    paths: Option<Arc<WriteScope>>,
}

impl Work {
    async fn settle(
        self,
        outcome: CheckoutOutcome,
        checks: Vec<CheckoutCheck>,
        usage: Option<CheckoutUsage>,
    ) -> Result<SettledCheckout> {
        // Nothing may change the files while they are captured.
        tokio::join!(
            self.background_tasks.stop_all_running(STOP_GRACE),
            self.terminals.stop_all_running(STOP_GRACE),
        );
        let mut settled = self
            .checkout
            .settle(outcome, &checks, usage, self.paths.as_deref())
            .await?;
        if outcome != CheckoutOutcome::Cancelled {
            return Ok(settled);
        }
        match (self.leftover, &settled.id, self.observer) {
            (Leftover::Discard, Some(id), _) => {
                crate::recovery::discard(&self.storage, id).await?;
                settled.id = None;
            }
            (Leftover::Keep, Some(id), Some(observer)) => observer.status(&format!(
                "Task '{}' was stopped. What it changed is kept: `bonsai recovery inspect {id}`",
                self.task
            )),
            _ => {}
        }
        Ok(settled)
    }
}

/// Which task gets a worktree, and what it may do there.
#[derive(Debug, Clone)]
pub(super) struct Placement {
    pub(super) task: String,
    pub(super) agent: String,
    /// Project-relative globs, already checked.
    pub(super) paths: Option<Vec<String>>,
    pub(super) leftover: Leftover,
}

/// The shell of one worktree, for commands that Bonsai runs there itself. The
/// permissions, sandbox, environment and hooks of a subagent's shell apply.
pub(super) struct Shell {
    sandbox: CommandSandbox,
    tool: Arc<dyn Tool>,
    context: ToolExecutionContext,
}

/// Only a command result can be evidence for a code repair.
#[derive(Debug, thiserror::Error)]
pub(super) enum ShellError {
    #[error("{0}")]
    Blocked(String),
    #[error("The command ran without a conclusive check result.")]
    Inconclusive,
    #[error("{0}")]
    Failed(String),
}

/// Use the same scoped command for a combined check and a file-only
/// worker's report. A custom profile has no safe automatic substitute.
pub(super) fn package_command(
    scope: &crate::packages::PackageScope,
    profile: &crate::verification::VerificationProfile,
) -> Result<String, &'static str> {
    use crate::verification::{VerificationKind, plain_cargo_test};

    let [test] = profile.checks(VerificationKind::Test) else {
        return Err("No single Cargo test profile could be narrowed.");
    };
    let mut command = plain_cargo_test(&test.command)
        .ok_or("The configured test command cannot be limited to these packages.")?;
    for package in &scope.tests {
        command.push_str(" -p ");
        command.push_str(package);
    }
    Ok(command)
}

impl Shell {
    /// Label the current command without changing its authorization or arguments.
    pub(super) fn set_check_position(&mut self, label: &str, position: usize, total: usize) {
        if total > 1 {
            self.context.origin = Some(format!("{label} {position}/{total}"));
        }
    }

    /// Never replace a custom verification profile with a guessed command,
    /// or retry a targeted failure by opening the rest of the repository.
    pub(super) async fn check_packages(
        &self,
        scope: &crate::packages::PackageScope,
        root: &Path,
        profile: &crate::verification::VerificationProfile,
    ) -> (Vec<CheckoutCheck>, String, Vec<usize>) {
        let mut note = format!(
            "Partial verification for {}. Full workspace checks were not run.",
            scope.tests.join(", ")
        );
        if let Err(error) = scope.validate_checkout(root).await {
            note.push_str(&format!(" Skipped package tests. {error:#}"));
            return (Vec::new(), note, Vec::new());
        }
        let command = match package_command(scope, profile) {
            Ok(command) => command,
            Err(reason) => {
                note.push(' ');
                note.push_str(reason);
                return (Vec::new(), note, Vec::new());
            }
        };
        let check = PassedCheck {
            command,
            folder: PathBuf::new(),
        };
        let mut inconclusive = Vec::new();
        let result = match self.check(&check).await {
            Ok(()) => FinalResult::Passed,
            Err(ShellError::Blocked(_)) => FinalResult::Blocked,
            Err(ShellError::Inconclusive) => {
                inconclusive.push(0);
                note.push_str(" Cargo did not confirm that any tests ran.");
                FinalResult::Blocked
            }
            Err(ShellError::Failed(error)) => {
                if error.contains("failed to load manifest")
                    || error.contains("failed to read") && error.contains("Cargo.toml")
                {
                    note.push_str(" Cargo needs a missing manifest. Run the full check in a separate, approved checkout.");
                }
                FinalResult::Failed
            }
        };
        (
            vec![CheckoutCheck {
                command: check.command,
                result,
                root_command: true,
            }],
            note,
            inconclusive,
        )
    }

    /// Use the foreground output parser for both replays and final checks.
    /// A runner can exit zero when it finds no tests in the combined tree.
    pub(super) async fn check(&self, check: &PassedCheck) -> Result<(), ShellError> {
        use crate::verification::VerificationCheckStatus;

        let output = self.run(&check.command, &check.folder).await?;
        let ToolOutput::Command { stdout, stderr, .. } = &output else {
            return Err(ShellError::Blocked("No command result.".into()));
        };
        match crate::agent::checkout_check_status(
            self.tool.as_ref(),
            &check.command,
            stdout,
            stderr,
            &self.sandbox,
        ) {
            VerificationCheckStatus::Passed => Ok(()),
            VerificationCheckStatus::Pending => Err(ShellError::Inconclusive),
            VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut => Err(
                ShellError::Failed(tail(&crate::redact::redact(output.rendered_summary()))),
            ),
        }
    }

    /// Run one command in `folder`. Distinguish an unsuccessful command
    /// from a missing result, including a refused permission.
    pub(super) async fn run(&self, command: &str, folder: &Path) -> Result<ToolOutput, ShellError> {
        let folder = match folder.to_string_lossy() {
            folder if folder.is_empty() => ".".into(),
            folder => folder,
        };
        let args = json!({
            "command": command,
            "workdir": folder,
            "timeout": COMMAND_TIMEOUT_SECS,
        });
        let output = self
            .tool
            .execute_with_context(args, self.context.clone())
            .await;
        let redacted = |text: String| crate::redact::redact(&text).into_owned();
        match output {
            Ok(
                output @ ToolOutput::Command {
                    exit_code: Some(0),
                    timed_out: false,
                    ..
                },
            ) => Ok(output),
            Ok(output @ ToolOutput::Command { .. }) => Err(ShellError::Failed(redacted(tail(
                output.rendered_summary(),
            )))),
            Ok(output) => Err(ShellError::Blocked(redacted(tail(
                output.rendered_summary(),
            )))),
            Err(error) => Err(ShellError::Blocked(redacted(format!("{error:#}")))),
        }
    }
}

impl Workspace {
    /// Create the worktree. Nothing in it has run yet.
    ///
    /// # Errors
    ///
    /// Fails, leaving nothing behind, when that is not possible.
    pub(super) async fn open(
        host: &Arc<CheckoutHost>,
        base: &Arc<BatchBaseline>,
        placement: Placement,
        start: StartingPoint,
        registry: &ToolRegistry,
        observer: Option<&SharedSink>,
    ) -> Result<Self> {
        let (host, base, observer) = (host.clone(), base.clone(), observer.cloned());
        let setup = if host.needs_setup(registry) {
            SetupState::Incomplete
        } else {
            SetupState::None
        };
        // If the caller goes away, this finishes and drops the workspace,
        // which settles it.
        tokio::spawn(async move {
            let task = CheckoutTask {
                id: &placement.task,
                agent: &placement.agent,
                setup,
                scope: match placement.leftover {
                    Leftover::Keep => base.packages.tasks.get(&placement.task),
                    Leftover::Discard => base.packages.combined.as_ref(),
                },
            };
            let checkout = base.open(task, start).await?;
            let paths = placement
                .paths
                .map(|paths| task_paths(checkout.root(), &paths))
                .transpose()?
                .map(Arc::new);
            let tools = (host.tools)(access(&checkout, paths.clone(), host.reads));
            Ok(Self {
                root: checkout.root().to_owned(),
                id: checkout.id().clone(),
                reads: host.reads,
                memory: tools.memory,
                registry_factory: tools.registry_factory,
                config: host.child_config.clone(),
                context: host.context.clone(),
                sandbox: tools.sandbox,
                checks: ChildChecks::default(),
                work: Some(Work {
                    storage: host.storage.clone(),
                    leftover: placement.leftover,
                    task: placement.task,
                    observer,
                    checkout,
                    background_tasks: tools.background_tasks,
                    terminals: tools.terminals,
                    paths,
                }),
            })
        })
        .await
        .context("Creating the worktree stopped")?
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn id(&self) -> &RecoveryId {
        &self.id
    }

    /// When commands here could write to the `project` folder, a rewind of it
    /// would miss that.
    pub(super) fn note_unconfined(&self, registry: &ToolRegistry, project: &Path) {
        #[cfg(unix)]
        if self.sandbox.may_write(project)
            && ["bash", "terminal"]
                .iter()
                .any(|name| registry.get(name).is_some())
        {
            crate::recovery::rewind::mark_unavailable(
                "a subagent ran commands that could write outside its worktree",
            );
        }
        #[cfg(not(unix))]
        let _ = (registry, self.sandbox.may_write(project));
    }

    /// The runner for the subagent that works here.
    pub(super) fn runner(&self, project: &super::SubagentRunner) -> super::SubagentRunner {
        let runner = project.in_checkout(
            self.root.clone(),
            self.context.as_ref().map(|folder| folder.root.as_path()),
            self.registry_factory.clone(),
            self.config.clone(),
            self.checks.clone(),
            self.memory.clone(),
        );
        let runner = runner.confined_by(self.sandbox.clone());
        let runner = match self.context.clone() {
            Some(context) => runner
                .skills(context.skills)
                .read_folders(context.read_folders),
            None => runner,
        };
        match self.reads {
            ReadScope::Session => runner,
            ReadScope::Checkout => runner.read_folders(ReadFolders::default()),
        }
    }

    /// The worktree itself, until it is settled.
    pub(super) fn checkout(&self) -> Result<&Checkout> {
        self.work
            .as_ref()
            .map(|work| &work.checkout)
            .context("The worktree is already settled")
    }

    /// A shell here, whose permission prompts name `origin`. `registry` has
    /// the shell tool.
    ///
    /// # Errors
    ///
    /// Fails when `registry` has none.
    pub(super) fn shell(
        &self,
        registry: &ToolRegistry,
        origin: &str,
        cancellation: &CancellationToken,
        observer: Option<&SharedSink>,
    ) -> Result<Shell> {
        let tools = (self.registry_factory)(
            &registry.filtered(|name| name == "bash"),
            Arc::new(ProjectInfoRuntime::new(None)),
            ReadTracker::new(),
        )?;
        let sink = observer
            .cloned()
            .unwrap_or_else(|| Arc::new(crate::agent::SilentSink));
        Ok(Shell {
            sandbox: self.sandbox.clone(),
            tool: tools.get("bash").context("The shell tool is missing")?,
            context: ToolExecutionContext::new(format!("shell-{}", self.id), sink)
                .with_cancellation_token(cancellation.child_token())
                .with_origin(origin),
        })
    }

    /// Stop what still runs here, then limit the next runner to `paths`.
    ///
    /// # Errors
    ///
    /// Fails when `paths` are not valid.
    pub(super) async fn set_paths(
        &mut self,
        host: &CheckoutHost,
        paths: Option<Arc<WriteScope>>,
    ) -> Result<()> {
        let work = self
            .work
            .as_mut()
            .context("The worktree is already settled")?;
        tokio::join!(
            work.background_tasks.stop_all_running(STOP_GRACE),
            work.terminals.stop_all_running(STOP_GRACE),
        );
        let tools = (host.tools)(access(&work.checkout, paths, host.reads));
        self.registry_factory = tools.registry_factory;
        self.sandbox = tools.sandbox;
        work.background_tasks = tools.background_tasks;
        work.terminals = tools.terminals;
        Ok(())
    }

    /// Run the project's setup commands. The inner error says which one
    /// failed.
    ///
    /// # Errors
    ///
    /// Fails when the result cannot be recorded.
    pub(super) async fn set_up(
        &mut self,
        host: &CheckoutHost,
        registry: &ToolRegistry,
        cancellation: &CancellationToken,
        observer: Option<&SharedSink>,
    ) -> Result<Result<(), String>> {
        if !host.needs_setup(registry) {
            return Ok(Ok(()));
        }
        let shell = self.shell(registry, "worktree setup", cancellation, observer)?;
        let mut result = Ok(());
        for command in &host.config.worktree.setup {
            if let Err(failure) = shell.run(command, Path::new("")).await {
                let shown = crate::redact::redact(command);
                result = Err(format!("`{shown}`:\n{failure}"));
                break;
            }
        }
        if let Some(work) = &mut self.work {
            let outcome = match &result {
                Ok(()) => Ok(()),
                Err(reason) => Err(reason.as_str()),
            };
            work.checkout.setup_ended(outcome).await?;
        }
        Ok(result)
    }

    /// Capture the files and record how the task ended. Runs to its end even
    /// when nobody waits for the returned handle.
    pub(super) fn settle(
        mut self,
        outcome: CheckoutOutcome,
        usage: CheckoutUsage,
    ) -> tokio::task::JoinHandle<Result<(SettledCheckout, FinalChecks)>> {
        let checks = self.checks.take();
        let work = self.work.take();
        tokio::spawn(async move {
            let work = work.context("The worktree is already settled")?;
            let settled = work
                .settle(outcome, checks.results.clone(), Some(usage))
                .await?;
            Ok((settled, checks))
        })
    }

    /// Settle a worktree in which results were combined. They become parts of
    /// what it holds. Runs to its end even when the caller goes away.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be captured or storage cannot be written.
    pub(super) async fn settle_combined(
        mut self,
        outcome: CheckoutOutcome,
        checks: Vec<CheckoutCheck>,
        usage: CheckoutUsage,
        combination: Combination,
    ) -> Result<SettledCheckout> {
        let work = self.work.take();
        tokio::spawn(async move {
            let work = work.context("The worktree is already settled")?;
            let storage = work.storage.clone();
            let settled = work.settle(outcome, checks, Some(usage)).await?;
            if let Some(id) = &settled.id {
                combination.absorb(&storage, id).await?;
            }
            Ok(settled)
        })
        .await
        .context("Saving the combined result stopped")?
    }

    /// Remove the worktree as if the task was stopped.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be captured.
    pub(super) async fn abandon(mut self) -> Result<()> {
        if let Some(work) = self.work.take() {
            work.settle(CheckoutOutcome::Cancelled, Vec::new(), None)
                .await?;
        }
        Ok(())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let Some(work) = self.work.take() else {
            return;
        };
        let (id, checks) = (self.id.clone(), self.checks.take());
        // Without a runtime the lease still ends, and `bonsai recovery`
        // captures the files when asked.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let settled = work.settle(CheckoutOutcome::Cancelled, checks.results, None);
                if let Err(error) = settled.await {
                    tracing::warn!(%error, %id, "failed to settle a dropped worktree");
                }
            });
        }
    }
}

/// What the tools in `checkout` may use, writing only `paths` there.
fn access(checkout: &Checkout, paths: Option<Arc<WriteScope>>, reads: ReadScope) -> CheckoutAccess {
    CheckoutAccess {
        reads,
        root: checkout.root().to_owned(),
        build: checkout.build().map(Path::to_owned),
        environment: checkout.environment().clone(),
        paths,
    }
}

/// The limit a task's `paths` set in the checkout at `root`.
pub(super) fn task_paths(root: &Path, paths: &[String]) -> Result<WriteScope> {
    use crate::tool::write_scope::ScopeOwner;
    Ok(WriteScope::owned_by(ScopeOwner::Task, root, paths)?)
}

fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.trim().lines().collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
}

/// `text` with every mention of a folder in `from` pointing into `to`.
pub(super) fn relocated(text: &str, from: &[&Path], to: &Path) -> String {
    // Windows ignores case in paths. Lowercasing ASCII keeps every position.
    let folded = |text: &str| {
        if cfg!(windows) {
            text.to_ascii_lowercase()
        } else {
            text.to_owned()
        }
    };
    let mut text = text.to_owned();
    for from in from {
        let names: Vec<(String, String)> = crate::util::paths::spellings(from)
            .into_iter()
            .zip(crate::util::paths::spellings(to))
            .filter(|(from, to)| from.len() >= 2 && from != to)
            .map(|(from, to)| (folded(&from), to))
            .collect();
        let searched = folded(&text);
        let mut moved = String::with_capacity(text.len());
        let mut done = 0;
        // One pass over all spellings, so that a new path is never moved again.
        while let Some((at, from, to)) = names
            .iter()
            .filter_map(|(from, to)| Some((done + searched[done..].find(from)?, from, to)))
            .min_by_key(|(at, from, _)| (*at, std::cmp::Reverse(from.len())))
        {
            let end = at + from.len();
            moved.push_str(&text[done..at]);
            // `/work/app-old` and `/work/app.bak` are other folders.
            let mut next = text[end..].chars();
            let ends = match next.next() {
                Some('.') => !next.next().is_some_and(char::is_alphanumeric),
                Some(ch) => !(ch.is_alphanumeric() || matches!(ch, '-' | '_')),
                None => true,
            };
            moved.push_str(if ends { to } else { &text[at..end] });
            done = end;
        }
        moved.push_str(&text[done..]);
        text = moved;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_task_moves_to_its_worktree_in_every_spelling_of_the_project() {
        let from = Path::new(r"\\?\C:\work\app");
        let to = Path::new(r"\\?\C:\work\app\trees\one");
        for (given, expected) in [
            ("C:/work/app/a.rs", "C:/work/app/trees/one/a.rs"),
            ("c:/Work/App/a.rs", "C:/work/app/trees/one/a.rs"),
            (r"C:\work\app\a.rs", r"C:\work\app\trees\one\a.rs"),
            (r"\\?\C:\work\app\a.rs", r"\\?\C:\work\app\trees\one\a.rs"),
            ("/c/work/app/a.rs", "/c/work/app/trees/one/a.rs"),
            ("C:/work/app-old/a.rs", "C:/work/app-old/a.rs"),
        ] {
            assert_eq!(relocated(given, &[from], to), expected, "{given}");
        }
    }

    #[test]
    fn batch_checks_replay_only_exact_commands_that_still_pass() {
        use crate::verification::test_utils::run;
        let checks = ChildChecks::default();
        let wanted = "test -e 'two  spaces'";
        checks.record(&[
            run(wanted, "passed", "now", "now"),
            run("test -e 'two spaces'", "failed", "now", "now"),
            run("test -e stale", "passed", "old", "now"),
            run("test -e retry", "passed", "now", "now"),
            run("test -e retry", "failed", "now", "now"),
        ]);
        let checks = checks.take();
        assert_eq!(checks.results.len(), 4);
        assert_eq!(checks.results[0].command, wanted);
        assert_eq!(
            check_label("check", Some(Path::new("one\ntwo"))),
            "check (in one two)"
        );
        assert_eq!(
            checks.passed,
            [PassedCheck {
                command: wanted.to_owned(),
                folder: PathBuf::new()
            }]
        );
    }

    #[test]
    fn mentions_of_the_project_move_to_the_checkout() {
        let project = Path::new("/work/app");
        let moved = |text: &str| relocated(text, &[project], Path::new("/own/tree"));
        assert_eq!(
            moved("Edit /work/app/src/a.rs."),
            "Edit /own/tree/src/a.rs."
        );
        assert_eq!(moved("in `/work/app`. Then"), "in `/own/tree`. Then");
        assert_eq!(moved("in /work/app."), "in /own/tree.");
        for other in ["/work/app-old/x", "/work/app.bak", "/work/apple"] {
            assert_eq!(moved(other), other);
        }
    }
}
