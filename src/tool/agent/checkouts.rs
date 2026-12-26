//! A worktree of its own for each task of a batch that writes.
//!
//! The subagent runs inside the parent's call, so its budget, usage and
//! permission prompts work as for any other. Creating and settling its
//! worktree run as tasks of their own: a cancelled call is dropped at once,
//! and neither may stop halfway.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::runner::SubagentToolRegistryFactory;
use crate::background::BackgroundTaskRegistry;
use crate::config::Config;
use crate::output::SharedSink;
use crate::recovery::{BatchBaseline, Checkout, CheckoutTask, SettledCheckout, StartingPoint};
use crate::sandbox::CommandSandbox;
use crate::storage::{
    CheckoutCheck, CheckoutOutcome, CheckoutUsage, RecoveryId, SetupState, Storage,
};
use crate::terminal::TerminalRegistry;
use crate::tool::write_scope::WriteScope;
use crate::tool::{
    ProjectInfoRuntime, ReadTracker, SharedActiveSessionId, ToolExecutionContext, ToolOutput,
    ToolRegistry,
};
use crate::verification::{VerificationRunRecord, VerifyAfterEdit, final_results};
use crate::workspace_trust::WorkspaceTrust;

/// Longest a setup command may take, the most the shell tool allows.
const SETUP_TIMEOUT_SECS: u64 = 900;
/// The end of a failed setup command's output, for the report.
const SETUP_TAIL_LINES: usize = 20;
/// How long background commands of a finished subagent get to stop.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// What the tools in a checkout may use.
#[derive(Debug)]
pub(crate) struct CheckoutAccess {
    pub(crate) root: PathBuf,
    /// A writable folder outside the worktree.
    pub(crate) build: Option<PathBuf>,
    pub(crate) environment: BTreeMap<String, String>,
    /// The only files the task may write, or all of the checkout's.
    pub(crate) paths: Option<Arc<WriteScope>>,
}

/// Tools bound to one checkout, and the processes they start.
pub(crate) struct CheckoutTools {
    pub(crate) registry_factory: SubagentToolRegistryFactory,
    pub(crate) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(crate) terminals: Arc<TerminalRegistry>,
    pub(crate) sandbox: CommandSandbox,
}

pub(crate) type CheckoutToolsFactory = Arc<dyn Fn(CheckoutAccess) -> CheckoutTools + Send + Sync>;

/// Gives tasks their worktrees in one session.
pub(crate) struct CheckoutHost {
    storage: Storage,
    session: SharedActiveSessionId,
    config: Arc<Config>,
    /// `config` as a subagent sees it: the project's checks, but no automatic
    /// ones after an edit.
    child_config: Arc<Config>,
    tools: CheckoutToolsFactory,
}

impl std::fmt::Debug for CheckoutHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckoutHost").finish_non_exhaustive()
    }
}

/// The checks a subagent ran, filled in when it ends.
#[derive(Debug, Clone, Default)]
pub(crate) struct ChildChecks(Arc<Mutex<Vec<CheckoutCheck>>>);

impl ChildChecks {
    pub(super) fn record(&self, runs: &[VerificationRunRecord]) {
        let checks = final_results(runs)
            .into_iter()
            .map(|(command, result)| CheckoutCheck {
                command: crate::redact::redact(&command).into_owned(),
                result,
            })
            .collect();
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = checks;
    }

    fn take(&self) -> Vec<CheckoutCheck> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

impl CheckoutHost {
    pub(crate) fn new(
        storage: Storage,
        session: SharedActiveSessionId,
        config: Arc<Config>,
        tools: CheckoutToolsFactory,
    ) -> Self {
        let mut child_config = Config {
            verification: config.verification.clone(),
            ..Config::default()
        };
        child_config.verification.after_edit = VerifyAfterEdit::Off;
        Self {
            storage,
            session,
            config,
            child_config: Arc::new(child_config),
            tools,
        }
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
    ) -> Result<BatchBaseline> {
        ensure!(
            trust == WorkspaceTrust::Trusted,
            "this session does not trust the project. Trust given now applies after a restart"
        );
        let session = *self.session.lock().await;
        let session = session.context("this session is not saved")?;
        let batch =
            crate::tool::current_tool_call_id().unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        BatchBaseline::record(
            self.storage.clone(),
            session,
            &batch,
            project_root,
            &self.config.worktree,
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

    /// Whether a task with these tools needs the project's setup commands.
    fn needs_setup(&self, registry: &ToolRegistry) -> bool {
        !self.config.worktree.setup.is_empty() && registry.get("bash").is_some()
    }
}

/// One subagent's worktree, with its tools. Whatever ends the run, the files
/// are captured: also when this is dropped.
pub(super) struct Workspace {
    root: PathBuf,
    id: RecoveryId,
    registry_factory: SubagentToolRegistryFactory,
    config: Arc<Config>,
    sandbox: CommandSandbox,
    checks: ChildChecks,
    work: Option<Work>,
}

/// What must be settled in the end.
struct Work {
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
        let settled = self
            .checkout
            .settle(outcome, &checks, usage, self.paths.as_deref())
            .await?;
        if outcome == CheckoutOutcome::Cancelled
            && let (Some(observer), Some(id)) = (self.observer, &settled.id)
        {
            observer.status(&format!(
                "Task '{}' was stopped. What it changed is kept: `bonsai recovery inspect {id}`",
                self.task
            ));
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
            };
            let checkout = base.open(task, start).await?;
            let paths = placement
                .paths
                .map(|paths| task_paths(checkout.root(), &paths))
                .transpose()?
                .map(Arc::new);
            let tools = (host.tools)(CheckoutAccess {
                root: checkout.root().to_owned(),
                build: checkout.build().map(Path::to_owned),
                environment: checkout.environment().clone(),
                paths: paths.clone(),
            });
            Ok(Self {
                root: checkout.root().to_owned(),
                id: checkout.id().clone(),
                registry_factory: tools.registry_factory,
                config: host.child_config.clone(),
                sandbox: tools.sandbox,
                checks: ChildChecks::default(),
                work: Some(Work {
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
        project.in_checkout(
            self.root.clone(),
            self.registry_factory.clone(),
            self.config.clone(),
            self.checks.clone(),
        )
    }

    /// Run the project's setup commands, through the same shell tool the
    /// subagent gets: its permissions, sandbox, environment and hooks apply.
    /// The inner error says which command failed.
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
        let shell = (self.registry_factory)(
            &registry.filtered(|name| name == "bash"),
            Arc::new(ProjectInfoRuntime::new(None)),
            ReadTracker::new(),
        )?;
        let shell = shell.get("bash").context("The shell tool is missing")?;
        let sink = observer
            .cloned()
            .unwrap_or_else(|| Arc::new(crate::agent::SilentSink));
        let mut result = Ok(());
        for command in &host.config.worktree.setup {
            let shown = crate::redact::redact(command);
            let context = ToolExecutionContext::new(format!("setup-{}", self.id), sink.clone())
                .with_cancellation_token(cancellation.child_token())
                .with_origin("worktree setup");
            let args = json!({ "command": command, "timeout": SETUP_TIMEOUT_SECS });
            let failure = match shell.execute_with_context(args, context).await {
                Ok(ToolOutput::Command {
                    exit_code: Some(0),
                    timed_out: false,
                    ..
                }) => continue,
                Ok(output) => tail(output.rendered_summary()),
                Err(error) => format!("{error:#}"),
            };
            result = Err(format!("`{shown}`: {}", crate::redact::redact(&failure)));
            break;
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
    ) -> tokio::task::JoinHandle<Result<(SettledCheckout, Vec<CheckoutCheck>)>> {
        let checks = self.checks.take();
        let work = self.work.take();
        tokio::spawn(async move {
            let work = work.context("The worktree is already settled")?;
            let settled = work.settle(outcome, checks.clone(), Some(usage)).await?;
            Ok((settled, checks))
        })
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
                if let Err(error) = work.settle(CheckoutOutcome::Cancelled, checks, None).await {
                    tracing::warn!(%error, %id, "failed to settle a dropped worktree");
                }
            });
        }
    }
}

/// The limit a task's `paths` set in the checkout at `root`.
pub(super) fn task_paths(root: &Path, paths: &[String]) -> Result<WriteScope> {
    use crate::tool::write_scope::ScopeOwner;
    Ok(WriteScope::owned_by(ScopeOwner::Task, root, paths)?)
}

fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.trim().lines().collect();
    lines[lines.len().saturating_sub(SETUP_TAIL_LINES)..].join("\n")
}

/// `text` with every mention of a folder in `from` pointing into `to`.
pub(super) fn relocated(text: &str, from: &[&Path], to: &Path) -> String {
    let to = to.to_string_lossy();
    let mut text = text.to_owned();
    for from in from {
        let from = from.to_string_lossy();
        if from.len() < 2 || from == to {
            continue;
        }
        let mut moved = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find(&*from) {
            let (before, found) = rest.split_at(at);
            let after = &found[from.len()..];
            moved.push_str(before);
            // `/work/app-old` and `/work/app.bak` are other folders.
            let mut next = after.chars();
            let ends = match next.next() {
                Some('.') => !next.next().is_some_and(char::is_alphanumeric),
                Some(ch) => !(ch.is_alphanumeric() || matches!(ch, '-' | '_')),
                None => true,
            };
            moved.push_str(if ends { &to } else { &from });
            rest = after;
        }
        moved.push_str(rest);
        text = moved;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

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
