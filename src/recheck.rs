//! `bonsai recheck`: runs the checks of a finished change again on a clean
//! copy of its commit, and shows both results together.
//!
//! Only the checks of the trusted project can run. Commands a session
//! recorded are shown, never executed.

use std::collections::BTreeSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::background::BackgroundTaskRegistry;
use crate::hooks::HookEngine;
use crate::interaction::InteractionService;
use crate::permissions::PermissionManager;
use crate::sandbox::CommandSandbox;
use crate::session_export::{ExportFormat, write_new_file};
use crate::storage::{SessionBranch, SessionId, SessionSummary, Storage};
use crate::terminal::TerminalRegistry;
use crate::tool::exclusive::ExclusiveResources;
use crate::tool::{
    ApprovalLevel, AuthorizationLedger, BashExecutionPolicy, BashRuntimeDeps, BashTool,
    ReadTracker, Tool, ToolOutput,
};
use crate::util::git::{optional_git_stdout, run_git_bytes, run_git_stdout};
use crate::verification::{VerificationCheck, VerificationProfile, command_key};
use crate::workspace_trust::{WorkspaceTrust, WorkspaceTrustGate};
use crate::yolo::YoloMode;

mod copy;
mod report;

use copy::CleanCopy;
use report::{ChangedFile, CleanResult, Report, ReportedCheck, Usage};

const USAGE: &str = "Usage: bonsai recheck [session-id] [--all] [--check <name|command>]... [--format md|json] [--output <path>]";
/// The longest a shell command may take.
const CHECK_TIMEOUT_SECS: u64 = 900;
const MAX_DETAIL_LINES: usize = 40;
const NO_SANDBOX: &str = "There is no sandbox here, so checks can change files outside the copy. Run them anyway? [y/N] ";

/// What `bonsai recheck` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecheckCommand {
    /// The session that delivered the change; else the project's last one.
    session: Option<SessionId>,
    selection: Selection,
    format: Option<ExportFormat>,
    output: Option<PathBuf>,
}

/// Which of the project's checks run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Selection {
    /// Ask in a terminal; else run none.
    Ask,
    All,
    /// Names or commands.
    Named(Vec<String>),
}

/// How a check ended on a clean copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckOutcome {
    Passed,
    Failed,
    TimedOut,
    /// The command exited successfully but did not confirm the requested check.
    Inconclusive,
    /// A rule forbids it, or it could not start.
    Refused,
}

impl CheckOutcome {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed out",
            Self::Inconclusive => "inconclusive",
            Self::Refused => "was not allowed to run",
        }
    }
}

/// Results on clean copies of one commit, as saved with the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recheck {
    pub commit: String,
    pub checks: Vec<RecheckedCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecheckedCommand {
    pub command: String,
    pub result: CheckOutcome,
}

pub(crate) fn short_commit(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

/// Keep the relative directory visible even when a long command is shortened.
pub(crate) fn scoped_label(command: &str, directory: Option<&str>) -> String {
    match directory {
        Some(dir) => format!("(in {}) {}", command_label(dir), command_label(command)),
        None => command_label(command),
    }
}

/// Redact before shortening or escaping. Keep literal backslashes distinct
/// from the line breaks and tabs they represent in human-readable output.
pub(crate) fn command_label(command: &str) -> String {
    crate::session_export::sanitize(command)
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\u{2028}', "\\u{2028}")
        .replace('\u{2029}', "\\u{2029}")
}

/// `text` as Markdown code, also when it holds backticks itself.
pub(crate) fn code_span(text: &str) -> String {
    if text.contains('`') {
        format!("`` {text} ``")
    } else {
        format!("`{text}`")
    }
}

impl RecheckCommand {
    /// Parses the arguments after `bonsai recheck`.
    ///
    /// # Errors
    ///
    /// Returns the usage line for any other argument.
    pub(crate) fn parse(args: &[String]) -> anyhow::Result<Self> {
        let mut command = Self {
            session: None,
            selection: Selection::Ask,
            format: None,
            output: None,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .filter(|value| !value.trim().is_empty())
                    .context(USAGE)
            };
            match arg.as_str() {
                "--all" if command.selection == Selection::Ask => {
                    command.selection = Selection::All;
                }
                "--check" => {
                    let check = value()?.to_owned();
                    match &mut command.selection {
                        Selection::Named(checks) => checks.push(check),
                        Selection::Ask => command.selection = Selection::Named(vec![check]),
                        Selection::All => anyhow::bail!(USAGE),
                    }
                }
                "--format" if command.format.is_none() => {
                    command.format = Some(ExportFormat::parse(value()?).context(USAGE)?);
                }
                "--output" | "-o" if command.output.is_none() => {
                    command.output = Some(PathBuf::from(value()?));
                }
                id if command.session.is_none() && !id.starts_with('-') => {
                    let id = id.trim_start_matches('#').parse::<i64>().ok();
                    let id = id.filter(|id| *id > 0).context(USAGE)?;
                    command.session = Some(SessionId::from_raw(id));
                }
                _ => anyhow::bail!(USAGE),
            }
        }
        Ok(command)
    }

    /// Prints or writes the report, after running the chosen checks.
    ///
    /// # Errors
    ///
    /// Fails without a delivered commit, and when a chosen check did not pass.
    pub(crate) async fn run(self) -> anyhow::Result<()> {
        let storage = Storage::open().await?;
        let project = std::env::current_dir().context("Failed to read the current folder")?;
        let delivery = Delivery::load(storage, &project, self.session).await?;
        let mut report = delivery.report().await?;
        let chosen = self.choose(&delivery)?;
        let mut not_passed = 0;
        if !chosen.is_empty() {
            let copy = delivery.copy().await?;
            let sandbox = delivery.sandbox(copy.root());
            if !sandbox.is_active() {
                anyhow::ensure!(
                    is_terminal() && matches!(ask(NO_SANDBOX)?.as_str(), "y" | "yes"),
                    "The checks did not run, because there is no sandbox to keep them inside the copy."
                );
                report
                    .open_points
                    .push("The checks ran on the clean copy without a sandbox.".to_string());
            }
            not_passed = tokio::select! {
                result = delivery.rerun(&mut report, &chosen, &copy, sandbox) => result?,
                _ = tokio::signal::ctrl_c() => anyhow::bail!("Stopped. No results were saved."),
            };
        }
        let format = self.format.unwrap_or_else(|| {
            self.output
                .as_deref()
                .map_or(ExportFormat::Markdown, ExportFormat::from_path)
        });
        let text = report.render(format);
        match &self.output {
            Some(path) => {
                write_new_file(path, &text).await?;
                println!("Saved the report to {}", path.display());
            }
            None => print!("{text}"),
        }
        anyhow::ensure!(
            not_passed == 0,
            "{not_passed} of {} checks did not pass on the clean copy.",
            chosen.len()
        );
        Ok(())
    }

    /// The commands to run, from the arguments or the user's answer.
    fn choose(&self, delivery: &Delivery) -> anyhow::Result<Vec<String>> {
        let checks = &delivery.checks;
        let chosen: Vec<String> = match &self.selection {
            Selection::Named(names) => names
                .iter()
                .map(|name| delivery.find(name))
                .collect::<anyhow::Result<_>>()?,
            Selection::All => {
                anyhow::ensure!(!checks.is_empty(), "{}", delivery.no_checks());
                checks.iter().map(|check| check.command.clone()).collect()
            }
            Selection::Ask if checks.is_empty() => Vec::new(),
            Selection::Ask if is_terminal() => {
                eprintln!("Checks of this project:");
                for (index, check) in checks.iter().enumerate() {
                    eprintln!("  {}  {}", index + 1, command_label(&check.command));
                }
                let answer = ask(&format!(
                    "Run on a clean copy of {}? [numbers, all, Enter for none] ",
                    short_commit(&delivery.branch.commit)
                ))?;
                picked(&answer, checks)?
            }
            Selection::Ask => {
                eprintln!("No checks ran. Choose them with --all or --check.");
                Vec::new()
            }
        };
        let mut seen = BTreeSet::new();
        Ok(chosen
            .into_iter()
            .filter(|command| seen.insert(command_key(command)))
            .collect())
    }
}

fn is_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn ask(question: &str) -> anyhow::Result<String> {
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_lowercase())
}

/// Reads "all", or numbers from a list that starts at 1.
fn picked(answer: &str, checks: &[VerificationCheck]) -> anyhow::Result<Vec<String>> {
    if matches!(answer, "all" | "a") {
        return Ok(checks.iter().map(|check| check.command.clone()).collect());
    }
    if matches!(answer, "none" | "no" | "n") {
        return Ok(Vec::new());
    }
    answer
        .split([',', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<usize>()
                .ok()
                .and_then(|number| checks.get(number.checked_sub(1)?))
                .map(|check| check.command.clone())
                .with_context(|| format!("There is no check {part}."))
        })
        .collect()
}

/// A finished session's commit and what is known about it.
#[derive(Debug)]
struct Delivery {
    storage: Storage,
    session: SessionSummary,
    branch: SessionBranch,
    /// The project folder the session belongs to.
    project: PathBuf,
    repository: PathBuf,
    trust: WorkspaceTrust,
    /// The project's own checks. Empty unless the project is trusted.
    checks: Vec<VerificationCheck>,
    config: crate::config::Config,
}

impl Delivery {
    async fn load(
        storage: Storage,
        project: &Path,
        session: Option<SessionId>,
    ) -> anyhow::Result<Self> {
        let id = match session {
            Some(id) => id,
            None => {
                let project_id = storage.ensure_project(project).await?;
                storage.last_finished_session(project_id).await?.context(
                    "No session of this project has committed its work yet. Use /finish in one first.",
                )?
            }
        };
        let session = storage
            .session_summary(id)
            .await?
            .with_context(|| format!("There is no session {}.", id.as_i64()))?;
        let branch = storage.session_branch(id).await?.with_context(|| {
            format!(
                "Session {} has not committed its work. Use /finish in it first.",
                id.as_i64()
            )
        })?;
        let project = PathBuf::from(&session.project_path);
        let repository = run_git_stdout(&project, &["rev-parse", "--show-toplevel"])
            .await
            .map(PathBuf::from)?;
        run_git_stdout(
            &repository,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", branch.commit),
            ],
        )
        .await
        .with_context(|| {
            format!(
                "Commit {} is no longer in {}",
                short_commit(&branch.commit),
                repository.display()
            )
        })?;

        let project_id = storage.ensure_project(&project).await?;
        let trust = WorkspaceTrustGate::load(storage.clone(), project_id)
            .await?
            .state();
        let trusted = trust == WorkspaceTrust::Trusted;
        let config = if trusted {
            crate::config::load(&project, storage.home_dir())
        } else {
            crate::config::load_without_project_config(&project, storage.home_dir())
        };
        let checks = if trusted {
            let profile = VerificationProfile::for_recheck(&project, &config.verification);
            profile.builds.into_iter().chain(profile.tests).collect()
        } else {
            Vec::new()
        };
        Ok(Self {
            storage,
            session,
            branch,
            project,
            repository,
            trust,
            checks,
            config,
        })
    }

    fn no_checks(&self) -> &'static str {
        if self.trust == WorkspaceTrust::Trusted {
            "This project has no checks. Add commands to `[verification]` in .bonsai/config.toml."
        } else {
            "Checks run only in a trusted project. Start bonsai here once and answer the trust question."
        }
    }

    fn find(&self, name: &str) -> anyhow::Result<String> {
        let key = command_key(name);
        self.checks
            .iter()
            .find(|check| check.command == name || check.name == name)
            .or_else(|| {
                self.checks
                    .iter()
                    .find(|check| command_key(&check.command) == key)
            })
            .map(|check| check.command.clone())
            .with_context(|| {
                if self.checks.is_empty() {
                    return self.no_checks().to_string();
                }
                let known: Vec<_> = self
                    .checks
                    .iter()
                    .map(|check| command_label(&check.command))
                    .collect();
                let name = command_label(name);
                format!(
                    "`{name}` is not a check of this project. Its checks: {}",
                    known.join(", ")
                )
            })
    }

    /// The report with the results that are already known.
    async fn report(&self) -> anyhow::Result<Report> {
        let id = self.session.id;
        let commit = &self.branch.commit;
        let base = self.base().await?;
        let mut results = self.storage.finished_checks(id, commit).await?;
        let recheck = self.storage.session_recheck(id).await?;
        let clean = |key: &str| {
            let recheck = recheck.as_ref()?;
            let check = recheck
                .checks
                .iter()
                .find(|check| command_key(&check.command) == key)?;
            Some(CleanResult {
                outcome: check.result,
                commit: recheck.commit.clone(),
                detail: None,
            })
        };
        let mut seen = BTreeSet::new();
        let mut checks: Vec<ReportedCheck> = self
            .checks
            .iter()
            .filter_map(|check| {
                let key = command_key(&check.command);
                if !seen.insert(key.clone()) {
                    return None;
                }
                let known = results
                    .iter()
                    .position(|(entry, _)| entry.root_command && entry.command == key);
                Some(ReportedCheck {
                    directory: None,
                    when_finished: known.map(|index| results.remove(index).1),
                    clean_copy: clean(&key),
                    command: check.command.clone(),
                })
            })
            .collect();
        let foreign = results.len();
        checks.extend(results.into_iter().map(|(entry, result)| ReportedCheck {
            when_finished: Some(result),
            clean_copy: if entry.root_command {
                clean(&entry.command)
            } else {
                None
            },
            command: entry.command,
            directory: entry.directory,
        }));

        let mut open_points = Vec::new();
        if let Some(finished) = self.storage.latest_completion_report(id).await? {
            open_points.extend(finished.caveats);
        }
        let tip = format!("refs/heads/{}", self.branch.branch);
        let tip = optional_git_stdout(
            &self.repository,
            &["rev-parse", "--verify", "--quiet", &tip],
        )
        .await?;
        if let Some(tip) = tip.filter(|tip| tip != commit) {
            open_points.push(format!(
                "{} is at `{}` now. This report is about `{}`.",
                code_span(&self.branch.branch),
                short_commit(&tip),
                short_commit(commit)
            ));
        }
        let modules = format!("{commit}:.gitmodules");
        if optional_git_stdout(&self.repository, &["cat-file", "-e", &modules])
            .await?
            .is_some()
        {
            open_points.push("A clean copy has no submodules.".to_string());
        }
        if self.checks.is_empty() {
            open_points.push(self.no_checks().to_string());
        } else if foreign > 0 {
            open_points.push(
                "Commands that are not checks of this project can't run again here.".to_string(),
            );
        }
        Ok(Report {
            session_id: id.as_i64(),
            title: match self.session.summary.trim() {
                "" => format!("Session {}", id.as_i64()),
                title => title.to_string(),
            },
            branch: self.branch.branch.clone(),
            commit: commit.clone(),
            files: self.changed_files(&base).await?,
            base,
            pull_request_url: self.branch.pull_request_url.clone(),
            usage: Usage {
                prompt_tokens: self.session.prompt_token_count,
                completion_tokens: self.session.completion_token_count,
                cost_micros: crate::storage::decode_cost_micros(self.session.cost_micros),
            },
            checks,
            open_points,
        })
    }

    /// Where the change left the default branch, else the commit before it.
    async fn base(&self) -> anyhow::Result<String> {
        let commit = &self.branch.commit;
        for reference in [
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
            "refs/remotes/origin/master",
            "refs/heads/main",
            "refs/heads/master",
        ] {
            let base =
                optional_git_stdout(&self.repository, &["merge-base", reference, commit]).await?;
            // A merged commit is part of the default branch itself.
            if let Some(base) = base.filter(|base| base != commit) {
                return Ok(base);
            }
        }
        let parent = format!("{commit}^");
        let parent = optional_git_stdout(
            &self.repository,
            &["rev-parse", "--verify", "--quiet", &parent],
        )
        .await?;
        match parent {
            Some(parent) => Ok(parent),
            // The first commit is compared with nothing.
            None => {
                run_git_stdout(
                    &self.repository,
                    &["hash-object", "-t", "tree", "/dev/null"],
                )
                .await
            }
        }
    }

    async fn changed_files(&self, base: &str) -> anyhow::Result<Vec<ChangedFile>> {
        let args = [
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            base,
            &self.branch.commit,
        ];
        let output = run_git_bytes(&self.repository, args.map(Into::into), &[]).await?;
        Ok(String::from_utf8_lossy(&output)
            .split('\0')
            .filter_map(|line| {
                let mut parts = line.splitn(3, '\t');
                Some(ChangedFile {
                    added: parts.next()?.parse().ok(),
                    removed: parts.next()?.parse().ok(),
                    path: parts.next()?.to_string(),
                })
            })
            .collect())
    }

    /// The confinement checks run in: writes stay in the copy.
    fn sandbox(&self, root: &Path) -> CommandSandbox {
        let sandbox = CommandSandbox::from_config(
            crate::sandbox::detect_backend(),
            root,
            &self.config.sandbox,
        );
        sandbox.set_enabled(true);
        sandbox
    }

    async fn copy(&self) -> anyhow::Result<CleanCopy> {
        let parent = self.storage.home_dir().join("rechecks");
        CleanCopy::create(&self.repository, &self.branch.commit, &parent).await
    }

    /// Save this copy's results and count the chosen commands that did not pass.
    async fn rerun(
        &self,
        report: &mut Report,
        chosen: &[String],
        copy: &CleanCopy,
        sandbox: CommandSandbox,
    ) -> anyhow::Result<usize> {
        let commit = &self.branch.commit;
        let folder = self
            .project
            .canonicalize()?
            .strip_prefix(self.repository.canonicalize()?)
            .map(|inside| copy.root().join(inside))
            .context("The project is outside its repository")?;
        let project_id = self.storage.ensure_project(&self.project).await?;
        // The user chose these commands, so nothing asks again. Deny rules
        // still win, and a command cannot leave the sandbox.
        let tool = BashTool::for_recheck(BashRuntimeDeps::new(
            copy.root().to_path_buf(),
            PermissionManager::load(self.storage.clone(), project_id).await?,
            ReadTracker::new(),
            Arc::new(InteractionService::noninteractive()),
            Arc::new(BackgroundTaskRegistry::with_sandbox(sandbox.clone())),
            Arc::new(TerminalRegistry::with_sandbox(sandbox.clone())),
            BashExecutionPolicy::new(
                YoloMode::with_level(ApprovalLevel::Yolo),
                sandbox.clone(),
                Arc::new(HookEngine::disabled()),
                AuthorizationLedger::disabled(),
            )
            .with_exclusive(ExclusiveResources::new(
                self.storage.home_dir(),
                self.repository.clone(),
                &self.config.worktree,
            )),
        ));
        let mut not_passed = 0;
        for command in chosen {
            let key = command_key(command);
            let check = report
                .checks
                .iter_mut()
                .find(|check| check.directory.is_none() && command_key(&check.command) == key)
                .context("The chosen check is missing from the report")?;
            eprintln!("Running {}…", command_label(command));
            let started = std::time::Instant::now();
            let (outcome, detail) = run_check(&tool, command, &folder, &sandbox).await;
            eprintln!(
                "  {} after {}s",
                outcome.label(),
                started.elapsed().as_secs()
            );
            if outcome != CheckOutcome::Passed {
                not_passed += 1;
            }
            // A name can select a different spelling of the same plain command.
            check.command.clone_from(command);
            check.clean_copy = Some(CleanResult {
                outcome,
                commit: commit.clone(),
                detail,
            });
        }
        // Results for this commit from an earlier run stay valid.
        let checks = report
            .checks
            .iter()
            .filter_map(|check| {
                let clean = check.clean_copy.as_ref()?;
                (clean.commit == *commit).then(|| RecheckedCommand {
                    command: check.command.clone(),
                    result: clean.outcome,
                })
            })
            .collect();
        let recheck = Recheck {
            commit: commit.clone(),
            checks,
        };
        self.storage
            .record_session_recheck(self.session.id, &recheck)
            .await?;
        Ok(not_passed)
    }
}

async fn run_check(
    tool: &BashTool,
    command: &str,
    folder: &Path,
    sandbox: &CommandSandbox,
) -> (CheckOutcome, Option<String>) {
    use crate::verification::VerificationCheckStatus;

    let args = json!({
        "command": command,
        "timeout": CHECK_TIMEOUT_SECS,
        "workdir": folder,
    });
    match tool.execute(args).await {
        Ok(ToolOutput::Command {
            exit_code,
            timed_out,
            stdout,
            stderr,
            ..
        }) => {
            let outcome = match exit_code {
                _ if timed_out => CheckOutcome::TimedOut,
                Some(0) => match crate::agent::checkout_check_status(
                    tool, command, &stdout, &stderr, sandbox,
                ) {
                    VerificationCheckStatus::Passed => return (CheckOutcome::Passed, None),
                    VerificationCheckStatus::Pending => CheckOutcome::Inconclusive,
                    VerificationCheckStatus::Failed => CheckOutcome::Failed,
                    VerificationCheckStatus::TimedOut => CheckOutcome::TimedOut,
                },
                _ => CheckOutcome::Failed,
            };
            let output = format!("{}\n{}", stdout.trim_end(), stderr.trim_end());
            let lines: Vec<&str> = output.trim().lines().collect();
            let start = lines.len().saturating_sub(MAX_DETAIL_LINES);
            (outcome, Some(lines[start..].join("\n")))
        }
        Ok(_) => (
            CheckOutcome::Refused,
            Some("It gave no result.".to_string()),
        ),
        Err(error) => (CheckOutcome::Refused, Some(format!("{error:#}"))),
    }
}

/// Reload the saved report through the normal delivery path in batch tests.
#[cfg(test)]
pub(crate) async fn saved_results(
    storage: &Storage,
    session: SessionId,
) -> Vec<(String, Option<crate::verification::FinalResult>)> {
    let delivery = Delivery::load(storage.clone(), Path::new(""), Some(session))
        .await
        .unwrap();
    delivery
        .report()
        .await
        .unwrap()
        .checks
        .into_iter()
        .map(|check| (check.command, check.when_finished))
        .collect()
}

#[cfg(all(test, unix))]
mod tests;
