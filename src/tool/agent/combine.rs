//! One result out of the results of a batch.
//!
//! They come together in a worktree of their own, each on top of the ones it
//! builds on. After each one the checks that passed so far run again. A result
//! that does not fit goes back to the agent that wrote it, a limited number of
//! times. If that fails it is left out, and waits for the user by itself.
//!
//! A task that builds on results in conflict cannot start before they are
//! combined, so results come in rounds.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use futures::FutureExt as _;
use tokio_util::sync::CancellationToken;

use super::batch::{Allowance, Grounds, TaskLimits, TaskWork, counted, named, recorded_usage};
use super::checkouts::{
    Leftover, PassedCheck, Placement, Shell, ShellError, Workspace, relocated, task_paths,
};
use super::runner::{SubagentRunSpec, SubagentRunner};
use crate::agent::{UsageTotals, UsageTurn};
use crate::output::SharedSink;
use crate::recovery::{Combination, StartingPoint};
use crate::run_budget::ChildBudget;
use crate::storage::{CheckoutCheck, CheckoutOutcome, RecoveryId};
use crate::tool::write_scope::WriteScope;
use crate::verification::{FinalResult, VerificationKind, VerificationProfile};

/// How often the agent that wrote a result may try to make it fit.
const MAX_REPAIRS: usize = 2;
/// The name of the combined result among the tasks.
const COMBINED: &str = "combined";

/// The result of one task, and what is needed to send it back.
pub(super) struct Part {
    pub(super) id: String,
    /// The task as its agent got it.
    pub(super) spec: SubagentRunSpec,
    pub(super) limits: TaskLimits,
    pub(super) paths: Option<Vec<String>>,
    pub(super) answer: String,
    pub(super) result: StartingPoint,
    pub(super) recovery: RecoveryId,
    pub(super) checks: Vec<PassedCheck>,
    /// Where its agent worked, which its answer and checks may name.
    pub(super) folder: PathBuf,
    /// The tasks whose changes its result holds too.
    pub(super) builds_on: Vec<String>,
    /// New files outside its paths, which its result does not hold.
    pub(super) left_behind: Vec<String>,
}

/// Combines the results of a batch as they come.
pub(super) struct Combiner<'a> {
    runner: &'a SubagentRunner,
    grounds: &'a Grounds,
    stop: &'a CancellationToken,
    observer: Option<&'a SharedSink>,
    /// `None` until the first results come, and after combining failed.
    assembly: Option<Assembly>,
    /// Respect refusals across candidates and avoid repeating blocked final checks.
    blocked: HashMap<PassedCheck, CheckBlock>,
    /// A rejected candidate still needs a warning even if a later one passes.
    inconclusive_replay: bool,
    left_out: Vec<LeftOut>,
    left_behind: BTreeSet<String>,
    /// What the repairs cost.
    pub(super) spent: Vec<UsageTotals>,
    pub(super) turns: Vec<UsageTurn>,
}

/// What is combined so far.
struct Assembly {
    workspace: Workspace,
    combination: Combination,
    accepted: Vec<String>,
    /// Checks that passed for the results in it.
    targets: Vec<PassedCheck>,
    known: Known,
}

/// A combined result that requires attention even if every task finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchWarning {
    NothingCombined,
    ChecksSkipped,
    ChecksBlocked,
    ChecksInconclusive,
    ChecksFailed,
    ChecksStale,
}

impl BatchWarning {
    pub(crate) const fn summary(self) -> &'static str {
        match self {
            Self::NothingCombined => "Nothing could be combined.",
            Self::ChecksSkipped => "Combined checks were skipped.",
            Self::ChecksBlocked => "Combined verification was blocked.",
            Self::ChecksInconclusive => "Combined verification is incomplete.",
            Self::ChecksFailed => "Combined checks failed.",
            Self::ChecksStale => "The combined checks are out of date.",
        }
    }
}

/// What came of combining.
pub(super) struct Combined {
    /// Replaces the worker count when it could suggest a verified result.
    pub(super) warning: Option<BatchWarning>,
    pub(super) text: String,
    /// Tasks whose changes made it into the saved result.
    pub(super) accepted: Vec<String>,
    /// Every result is in, and the project's checks passed on all of it.
    pub(super) complete: bool,
}

/// Only a conflict or an observed failure can start a repair.
enum Fit {
    Ready,
    Repair(Problem),
    Blocked(String, CheckBlock),
    /// A replay changed this candidate. Another combination may still pass.
    FilesChanged(String),
}

/// The stored result is blocked in both cases. Avoid describing a replay
/// with missing evidence as a command that never ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckBlock {
    NotRun,
    Inconclusive,
}

/// Why a result does not fit yet.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Problem {
    /// These files hold conflict markers.
    Conflicts(Vec<String>),
    /// This check fails, with the end of its output.
    Check { command: String, output: String },
    /// Its agent changed files it may not.
    Outside(Vec<String>),
}

impl Problem {
    /// What is wrong with a result, after its name.
    fn describe(&self) -> String {
        match self {
            Self::Conflicts(files) => format!(
                "conflicts with the others in {}",
                named(files.iter().map(String::as_str))
            ),
            Self::Check { command, .. } => {
                format!("makes `{command}` fail")
            }
            Self::Outside(files) => format!(
                "needed changes outside its paths, in {}",
                named(files.iter().map(String::as_str))
            ),
        }
    }

    /// What its agent has to do about it.
    fn task(&self) -> String {
        match self {
            Self::Conflicts(files) => format!(
                "These files hold conflict markers, where the other tasks changed the same \
lines as you: {}. Resolve every conflict so that both changes keep their purpose, and remove all \
the markers.",
                named(files.iter().map(String::as_str))
            ),
            Self::Check { command, output } => {
                let frame = crate::tool::wrap_untrusted_content(&format!("`{command}`"), output);
                format!(
                    "This check passed separately and fails on the combined changes.\n{frame}\n\
Find out why your changes do not work with the others, and fix that."
                )
            }
            Self::Outside(files) => format!(
                "You changed files outside the paths of your task: {}. Undo that and make your \
changes fit within your paths.",
                named(files.iter().map(String::as_str))
            ),
        }
    }
}

/// Checks known to pass on the files shown in the worktree.
#[derive(Debug, Clone, Default)]
struct Known(HashSet<PassedCheck>);

/// A result that is not in the combined one, and why.
struct LeftOut {
    id: String,
    recovery: RecoveryId,
    reason: String,
}

impl<'a> Combiner<'a> {
    pub(super) fn new(
        runner: &'a SubagentRunner,
        grounds: &'a Grounds,
        stop: &'a CancellationToken,
        observer: Option<&'a SharedSink>,
    ) -> Self {
        Self {
            runner,
            grounds,
            stop,
            observer,
            assembly: None,
            blocked: HashMap::new(),
            inconclusive_replay: false,
            left_out: Vec::new(),
            left_behind: BTreeSet::new(),
            spent: Vec::new(),
            turns: Vec::new(),
        }
    }

    /// Whether the result of the task `id` did not fit.
    pub(super) fn is_left_out(&self, id: &str) -> bool {
        self.left_out.iter().any(|left| left.id == id)
    }

    /// Where a task starts that builds on what is combined so far.
    pub(super) fn starting_point(&self) -> Option<StartingPoint> {
        let assembly = self.assembly.as_ref()?;
        Some(assembly.combination.starting_point())
    }

    /// Add `parts`, which are in the order they build on each other. `later`
    /// more tasks need a share of `allowance` afterwards.
    ///
    /// # Errors
    ///
    /// Fails, leaving every result as it was, when there is no worktree to
    /// combine them in or Git fails. Nothing is combined then.
    pub(super) async fn add(
        &mut self,
        parts: Vec<Part>,
        allowance: &mut Allowance,
        later: usize,
    ) -> Result<()> {
        self.say(&format!(
            "Combining the results of {}.",
            counted(parts.len(), "task")
        ));
        let mut assembly = match self.assembly.take() {
            Some(assembly) => assembly,
            None => self.open().await?,
        };
        let mut waiting = parts.len() + later;
        for part in parts {
            let missing = self
                .left_out
                .iter()
                .find(|left| part.builds_on.contains(&left.id))
                .map(|left| format!("builds on '{}'", left.id));
            let reason = match missing {
                Some(reason) => Some(reason),
                None => {
                    self.add_one(&mut assembly, &part, allowance, waiting)
                        .await?
                }
            };
            waiting -= 1;
            match reason {
                Some(reason) => self.left_out.push(LeftOut {
                    id: part.id,
                    recovery: part.recovery,
                    reason,
                }),
                None => {
                    assembly.accepted.push(part.id);
                    self.left_behind.extend(part.left_behind);
                }
            }
        }
        self.assembly = Some(assembly);
        Ok(())
    }

    /// Put one result on top of the others. Returns why it is left out, if it
    /// does not fit in the end.
    async fn add_one(
        &mut self,
        assembly: &mut Assembly,
        part: &Part,
        allowance: &mut Allowance,
        waiting: usize,
    ) -> Result<Option<String>> {
        let Assembly {
            workspace,
            combination,
            accepted,
            targets,
            known,
        } = assembly;
        let own = checks_in(&part.checks, &part.folder, workspace.root());
        let added = combination.add(workspace.checkout()?, &part.result).await?;
        let mut now = Known::default();
        // A sparse checkout can have the same Git tree but different
        // visible files. Only reuse checks or repair in the same scope.
        // The worker may also have tested files pruned before the merge.
        let packages = &self.grounds.base.packages;
        let same_scope = packages.tasks.get(&part.id).map(|scope| &scope.paths)
            == packages.combined.as_ref().map(|scope| &scope.paths);
        if added.unchanged && part.left_behind.is_empty() && same_scope {
            now.0.extend(own.iter().cloned());
        }
        let wanted = merged(targets, &own);
        let blocked = self.blocked_replay(&wanted, &now);
        if blocked.is_none() && combination.displaces_ignored(workspace.checkout()?).await? {
            combination.step_back(workspace.checkout()?).await?;
            return Ok(Some(
                "was kept separate to protect ignored files in the combined checkout".to_owned(),
            ));
        }
        // Count only results in this candidate. Earlier tasks may have
        // been left out, and a repair still covers the same set of tasks.
        let tasks = counted(accepted.len() + 1, "task");
        let mut fit = if !added.conflicts.is_empty() {
            Fit::Repair(Problem::Conflicts(added.conflicts.clone()))
        } else if wanted.iter().all(|check| now.0.contains(check)) {
            // Acceptance already installs the result. Avoid a full snapshot
            // and reset just to display files that no check needs to inspect.
            Fit::Ready
        } else if let Some(blocked) = blocked {
            // Installing even briefly can overwrite ignored setup files.
            // Nothing will inspect this candidate.
            blocked
        } else {
            combination.tidy(workspace.checkout()?).await?;
            self.first_failure(
                workspace,
                combination,
                &wanted,
                &mut now,
                &format!("batch merge · {tasks}"),
            )
            .await?
        };
        // Repairs run in the combined checkout. Never give a writer the
        // sources of another package by retrying it on a wider scope.
        if let Fit::Repair(found) = &fit
            && !same_scope
        {
            combination.step_back(workspace.checkout()?).await?;
            return Ok(Some(format!(
                "{}. Repair would require wider package access. Review its separate result",
                found.describe()
            )));
        }
        let mut gave_up = None;
        for attempt in 1..=MAX_REPAIRS {
            let Fit::Repair(found) = fit else {
                break;
            };
            // Repair invalidates every check. Even a successful fix would
            // have to replay anything already refused in this checkout.
            if let Some(blocked) = self.blocked_replay(&wanted, &Known::default()) {
                fit = blocked;
                break;
            }
            self.say(&format!(
                "'{}' {}. Sending it back to its agent ({attempt} of {MAX_REPAIRS}).",
                part.id,
                found.describe()
            ));
            combination.tidy(workspace.checkout()?).await?;
            let paths = part.scope(workspace.root())?;
            let task = part.repair_task(self.runner, workspace.root(), accepted, &found);
            let share = allowance.claim(waiting.max(1), &part.limits);
            let run = self.repair(workspace, part, task, paths.clone(), share);
            let (result, usage, turns) = run.boxed().await?;
            allowance.settle(share, &turns);
            self.spent.push(usage);
            self.turns.extend(turns);
            now = Known::default();
            let repaired = combination
                .record_repair(workspace.checkout()?, &added.conflicts, paths.as_deref())
                .await?;
            fit = if let Err(error) = result {
                gave_up = Some(format!("{error:#}"));
                Fit::Repair(found)
            } else if !repaired.open.is_empty() {
                Fit::Repair(Problem::Conflicts(repaired.open))
            } else if !repaired.outside.is_empty() {
                Fit::Repair(Problem::Outside(repaired.outside))
            } else {
                self.first_failure(
                    workspace,
                    combination,
                    &wanted,
                    &mut now,
                    &format!("batch repair · {tasks}"),
                )
                .await?
            };
            if gave_up.is_some() {
                break;
            }
        }
        let reason = match fit {
            Fit::Ready => {
                combination
                    .accept(workspace.checkout()?, &part.recovery)
                    .await?;
                *known = now;
                *targets = wanted;
                return Ok(None);
            }
            Fit::FilesChanged(command) => {
                format!(
                    "was kept separate because `{command}` changed project files during verification"
                )
            }
            Fit::Blocked(command, CheckBlock::NotRun) => {
                format!("was kept separate because `{command}` was blocked")
            }
            Fit::Blocked(command, CheckBlock::Inconclusive) => {
                format!("was kept separate because `{command}` ran without a clear result")
            }
            Fit::Repair(problem) => {
                let why = match gave_up {
                    Some(error) => format!(", and its agent did not finish: {error}"),
                    None => format!(" after {}", counted(MAX_REPAIRS, "repair")),
                };
                problem.describe() + &why
            }
        };
        combination.step_back(workspace.checkout()?).await?;
        Ok(Some(reason))
    }

    /// Keep a clean worker's checks without creating a result for it.
    pub(super) fn include_checks(&mut self, folder: &Path, checks: &[PassedCheck]) {
        if let Some(assembly) = &mut self.assembly {
            let extra = checks_in(checks, folder, assembly.workspace.root());
            assembly.targets = merged(&assembly.targets, &extra);
        }
    }

    /// Check what was combined and leave it for the user. `None` when there
    /// was nothing to combine.
    ///
    /// # Errors
    ///
    /// Fails, leaving every result as it was, when it cannot be captured.
    pub(super) async fn finish(&mut self) -> Result<Option<Combined>> {
        let Some(assembly) = self.assembly.take() else {
            return Ok(None);
        };
        let Assembly {
            workspace,
            mut combination,
            accepted,
            known,
            targets,
        } = assembly;
        if accepted.is_empty() {
            workspace.abandon().await?;
            let mut text = String::new();
            describe_left_out(&mut text, &self.left_out);
            return Ok(Some(Combined {
                warning: Some(BatchWarning::NothingCombined),
                text: text.trim_start().to_owned(),
                accepted,
                complete: false,
            }));
        }
        let (mut checks, mut note, inconclusive) = self
            .check_all(&workspace, &combination, &known, &targets)
            .await?;
        let checkout = workspace.checkout()?;
        if let (Some(note), [check]) = (&mut note, checks.as_mut_slice())
            && check.result == FinalResult::Passed
        {
            if !combination.finish_package_check(checkout).await? {
                check.result = FinalResult::FilesChanged;
                note.push_str(" The check changed project files. Its result does not cover the restored files.");
            }
        } else {
            combination.step_back(checkout).await?;
        }
        // An unsupported package profile produced no checks. Keep this
        // distinct from a project with no configured verification.
        let passed = (note.is_none() || !checks.is_empty())
            && checks
                .iter()
                .all(|check| check.result == FinalResult::Passed);
        let outcome = if passed {
            CheckoutOutcome::Succeeded
        } else {
            CheckoutOutcome::Failed
        };
        let usage = recorded_usage(crate::agent::combined_usage(self.spent.iter().copied()));
        let settled = workspace
            .settle_combined(outcome, checks.clone(), usage, combination)
            .await?;
        let work = TaskWork {
            settled,
            checks,
            unconfirmed: 0,
        };
        let mut text = format!("Combined the results of {}.", quoted(&accepted));
        let any = |result| work.checks.iter().any(|check| check.result == result);
        let warning = if any(FinalResult::Failed) {
            Some(BatchWarning::ChecksFailed)
        } else if self.inconclusive_replay || !inconclusive.is_empty() {
            Some(BatchWarning::ChecksInconclusive)
        } else if any(FinalResult::Blocked) || !self.blocked.is_empty() {
            Some(BatchWarning::ChecksBlocked)
        } else if passed {
            None
        } else if work.checks.is_empty() {
            Some(BatchWarning::ChecksSkipped)
        } else {
            Some(BatchWarning::ChecksStale)
        };
        text.push_str(&work.check_summary("No combined checks recorded.", &inconclusive));
        if let Some(note) = note {
            let _ = write!(text, " {note}");
        } else if any(FinalResult::FilesChanged) {
            text.push_str(
                " A check changed project files. Its result does not cover the restored files.",
            );
        }
        if !self.left_behind.is_empty() {
            let files = named(self.left_behind.iter().map(String::as_str));
            let _ = write!(
                text,
                "\n\nNew files that no task was meant to write are not in it: {files}."
            );
        }
        describe_left_out(&mut text, &self.left_out);
        match &work.settled.id {
            Some(id) => {
                // Keep the command for scripts and the full change list in
                // the tool report. The reply stops at the first heading.
                let _ = write!(
                    text,
                    "\n\nReview {} with `/finish`.\n\n## Combined change\n\n{}\n\n`bonsai recovery merge {id}`",
                    counted(work.settled.changes.len(), "file"),
                    work.change_summary()
                );
            }
            None => text.push_str("\n\nTogether they change nothing."),
        }
        Ok(Some(Combined {
            warning,
            text,
            accepted: if work.settled.id.is_some() {
                accepted
            } else {
                Vec::new()
            },
            complete: passed && self.left_out.is_empty(),
        }))
    }

    async fn open(&self) -> Result<Assembly> {
        let registry = self.runner.full_registry();
        let mut workspace = Workspace::open(
            &self.grounds.host,
            &self.grounds.base,
            Placement {
                task: COMBINED.to_owned(),
                agent: crate::subagent::BuiltinSubagentId::Batch
                    .as_str()
                    .to_owned(),
                paths: None,
                leftover: Leftover::Discard,
            },
            self.grounds
                .base
                .start_from(&[])
                .await?
                .map_err(|_| anyhow::anyhow!("the project conflicts with itself"))?,
            registry,
            self.observer,
        )
        .await?;
        let ready = workspace
            .set_up(&self.grounds.host, registry, self.stop, self.observer)
            .await?;
        if let Err(reason) = ready {
            workspace.abandon().await?;
            bail!("setting up a worktree for them failed at {reason}");
        }
        workspace.note_unconfined(registry, &self.runner.project_root);
        Ok(Assembly {
            combination: Combination::begin(workspace.checkout()?),
            workspace,
            accepted: Vec::new(),
            targets: Vec::new(),
            known: Known::default(),
        })
    }

    /// Avoid starting other checks for a candidate that cannot be accepted.
    fn blocked_replay(&self, wanted: &[PassedCheck], known: &Known) -> Option<Fit> {
        if self.blocked.is_empty() {
            return None;
        }
        wanted
            .iter()
            .filter(|check| !known.0.contains(*check))
            .find_map(|check| {
                let reason = *self.blocked.get(check)?;
                let label = super::checkouts::check_label(&check.command, Some(&check.folder));
                Some(Fit::Blocked(label, reason))
            })
    }

    /// Run the checks in `wanted` that are not `known` to pass yet, until one
    /// fails. Both callers rule out blocked replays before installing
    /// the candidate for checks or repairs.
    async fn first_failure(
        &mut self,
        workspace: &Workspace,
        combination: &Combination,
        wanted: &[PassedCheck],
        known: &mut Known,
        origin: &str,
    ) -> Result<Fit> {
        let mut shell = self.shell(workspace, origin)?;
        let stage = format!("{origin} · check");
        // Relocating commands into the same checkout can make them identical.
        // Count each command and directory once, in the requested order.
        let mut pending: HashSet<_> = wanted
            .iter()
            .filter(|check| !known.0.contains(*check))
            .collect();
        let total = pending.len();
        for check in wanted {
            if !pending.remove(check) {
                continue;
            }
            shell.set_check_position(&stage, total - pending.len(), total);
            let label = || super::checkouts::check_label(&check.command, Some(&check.folder));
            let result = shell.check(check).await;
            ensure!(!self.stop.is_cancelled(), "stopped");
            match result {
                Ok(()) => {
                    if combination
                        .restore_changed_check(workspace.checkout()?)
                        .await?
                    {
                        return Ok(Fit::FilesChanged(label()));
                    }
                    known.0.insert(check.clone())
                }
                Err(ShellError::Blocked(_)) => {
                    self.blocked.insert(check.clone(), CheckBlock::NotRun);
                    return Ok(Fit::Blocked(label(), CheckBlock::NotRun));
                }
                Err(ShellError::Inconclusive) => {
                    // The command ran. Its evidence belongs only to these files.
                    // Another candidate may discover tests that this one hid.
                    self.inconclusive_replay = true;
                    return Ok(Fit::Blocked(label(), CheckBlock::Inconclusive));
                }
                Err(ShellError::Failed(output)) => {
                    return Ok(Fit::Repair(Problem::Check {
                        command: label(),
                        output,
                    }));
                }
            };
        }
        Ok(Fit::Ready)
    }

    /// The project's own checks on the combined files.
    async fn check_all(
        &mut self,
        workspace: &Workspace,
        combination: &Combination,
        known: &Known,
        targets: &[PassedCheck],
    ) -> Result<(Vec<CheckoutCheck>, Option<String>, Vec<usize>)> {
        let profile =
            VerificationProfile::resolve(workspace.root(), self.grounds.host.verification());
        if let Some(scope) = &self.grounds.base.packages.combined {
            self.say(&format!(
                "Checking affected packages: {}",
                scope.tests.join(", ")
            ));
            let (checks, note, inconclusive) = self
                .shell(workspace, "final package check")?
                .check_packages(scope, workspace.root(), &profile)
                .await;
            return Ok((checks, Some(note), inconclusive));
        }
        let mut wanted = profile.checks(VerificationKind::Test);
        if wanted.is_empty() {
            wanted = profile.checks(VerificationKind::Build);
        }
        let mut final_checks: Vec<_> = wanted
            .iter()
            .map(|check| PassedCheck {
                command: check.command.clone(),
                folder: PathBuf::new(),
            })
            .collect();
        // Writer checks have already passed on the accepted tree. A
        // clean worker may have tested another directory or an earlier
        // revision. Repeat only checks not covered by the final suite.
        for check in targets {
            if !known.0.contains(check) && !final_checks.contains(check) {
                final_checks.push(check.clone());
            }
        }
        let stage = "final batch check";
        let mut shell = self.shell(workspace, stage)?;
        let total = final_checks
            .iter()
            .filter(|check| !known.0.contains(*check) && !self.blocked.contains_key(*check))
            .count();
        let mut position = 0;
        let mut checks = Vec::with_capacity(final_checks.len());
        // Keep only the positions of inconclusive commands for display.
        // Redacted command labels need not be unique.
        let mut inconclusive = Vec::new();
        for check in final_checks {
            let shown = super::checkouts::check_label(&check.command, Some(&check.folder));
            let root_command = check.folder.as_os_str().is_empty() && shown == check.command;
            let mut blocked_result = |reason| {
                if reason == CheckBlock::Inconclusive {
                    inconclusive.push(checks.len());
                }
                FinalResult::Blocked
            };
            let result = if known.0.contains(&check) {
                FinalResult::Passed
            } else if let Some(reason) = self.blocked.get(&check) {
                blocked_result(*reason)
            } else {
                self.say(&format!("Checking the combined result: {shown}"));
                position += 1;
                shell.set_check_position(stage, position, total);
                let outcome = shell.check(&check).await;
                let changed = combination
                    .restore_changed_check(workspace.checkout()?)
                    .await?;
                match outcome {
                    Ok(()) if changed => FinalResult::FilesChanged,
                    Ok(()) => FinalResult::Passed,
                    Err(ShellError::Blocked(_)) => {
                        self.blocked.insert(check, CheckBlock::NotRun);
                        blocked_result(CheckBlock::NotRun)
                    }
                    Err(ShellError::Inconclusive) => {
                        self.blocked.insert(check, CheckBlock::Inconclusive);
                        blocked_result(CheckBlock::Inconclusive)
                    }
                    Err(ShellError::Failed(_)) => FinalResult::Failed,
                }
            };
            checks.push(CheckoutCheck {
                command: shown,
                result,
                root_command,
            });
        }
        Ok((checks, None, inconclusive))
    }

    fn shell(&self, workspace: &Workspace, origin: &str) -> Result<Shell> {
        // The check reads its output even when no observer is attached.
        workspace.shell(self.runner.full_registry(), origin, self.stop, None)
    }

    /// Let the agent that wrote `part` change the combined files.
    async fn repair(
        &self,
        workspace: &mut Workspace,
        part: &Part,
        task: String,
        paths: Option<Arc<WriteScope>>,
        share: ChildBudget,
    ) -> Result<(Result<String>, UsageTotals, Vec<UsageTurn>)> {
        workspace.set_paths(&self.grounds.host, paths).await?;
        let spec = SubagentRunSpec {
            task,
            ..part.spec.clone()
        };
        let child = workspace.runner(self.runner);
        let run = child
            .run_new_with_budget(spec, self.stop.clone(), share, self.observer.cloned())
            .boxed();
        #[cfg(unix)]
        let run = crate::recovery::rewind::RewindJournal::outside_project(run);
        let (result, usage, turns, _) = run.await;
        // Whatever it left running ends here, before its files are read.
        workspace.set_paths(&self.grounds.host, None).await?;
        ensure!(!self.stop.is_cancelled(), "stopped");
        Ok((result, usage, turns))
    }

    fn say(&self, text: &str) {
        if let Some(observer) = self.observer {
            observer.status(text);
        }
    }
}

/// A worker's checks as they run on the combined tree.
fn checks_in(checks: &[PassedCheck], folder: &Path, root: &Path) -> Vec<PassedCheck> {
    checks
        .iter()
        .map(|check| PassedCheck {
            command: relocated(&check.command, &[folder], root),
            folder: check.folder.clone(),
        })
        .collect()
}

impl Part {
    /// The files its agent may write in the worktree at `root`.
    fn scope(&self, root: &Path) -> Result<Option<Arc<WriteScope>>> {
        let scope = self.paths.as_ref().map(|paths| task_paths(root, paths));
        Ok(scope.transpose()?.map(Arc::new))
    }

    /// The task again, now to solve `problem` in the worktree at `root`, which
    /// holds the changes of `others` too.
    fn repair_task(
        &self,
        runner: &SubagentRunner,
        root: &Path,
        others: &[String],
        problem: &Problem,
    ) -> String {
        let from = [runner.project_root.as_path(), self.folder.as_path()];
        let answer = crate::tool::wrap_untrusted_content(
            &format!("task {} ({})", self.id, self.spec.label),
            &self.answer,
        );
        let others = if others.is_empty() {
            "the project".to_owned()
        } else {
            format!("the project and the changes of {}", quoted(others))
        };
        format!(
            "{}\n\nYou have done this task already. Your answer was:\n{}\n\nNow the results of \
all the tasks are being combined. You work in {}, a worktree that holds {others}, with your own \
changes on top as uncommitted files. {}\n\nDo only that, keep what the other tasks did, and leave \
your changes uncommitted. Finish with one or two sentences on what you did.",
            relocated(&self.spec.task, &from, root),
            relocated(&answer, &from, root),
            root.display(),
            problem.task(),
        )
    }
}

/// `first` and then those of `second` that are new.
fn merged(first: &[PassedCheck], second: &[PassedCheck]) -> Vec<PassedCheck> {
    let new = second.iter().filter(|check| !first.contains(check));
    first.iter().chain(new).cloned().collect()
}

fn quoted(ids: &[String]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| format!("'{id}'")).collect();
    ids.join(", ")
}

fn describe_left_out(text: &mut String, left_out: &[LeftOut]) {
    if left_out.is_empty() {
        return;
    }
    text.push_str("\n\nReview separately");
    for LeftOut {
        id,
        recovery,
        reason,
    } in left_out
    {
        let _ = write!(text, "\n- '{id}' {reason}. Recovery `{recovery}`.");
    }
}
