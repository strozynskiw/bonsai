//! Which task of a batch starts next, and what the finished ones left.

use futures::future::BoxFuture;

use super::*;

/// What every task of one call shares.
#[derive(Clone, Copy)]
pub(super) struct BatchCall<'a> {
    pub(super) runner: &'a SubagentRunner,
    pub(super) sites: &'a Sites,
    pub(super) results: Results,
    pub(super) cancellation: &'a CancellationToken,
    pub(super) observer: Option<&'a SharedSink>,
}

/// The tasks of one call. Every list has one entry per declared task.
pub(super) struct Batch<'a> {
    pub(super) call: BatchCall<'a>,
    /// The id and the agent of each task.
    pub(super) labels: Vec<(String, String)>,
    /// The tasks each one builds on.
    pub(super) after: Vec<Vec<usize>>,
    /// The folder each task belongs to, `None` for the project.
    pub(super) homes: Vec<Option<PathBuf>>,
    limits: Vec<TaskLimits>,
    order: Vec<usize>,
    waiting: Vec<Option<PlannedTask>>,
    /// Tasks that build on results in conflict. They start once those are
    /// combined.
    held: Vec<bool>,
    begins: Vec<Option<StartingPoint>>,
    allowance: Allowance,
    pub(super) outcomes: Vec<Option<Outcome>>,
    pub(super) work: Vec<Option<TaskWork>>,
    /// Where each task worked.
    folders: Vec<Option<PathBuf>>,
    passed: Vec<Vec<PassedCheck>>,
    /// What it takes to send a result back to the agent that wrote it.
    again: Vec<Option<(SubagentRunSpec, Option<Vec<String>>)>>,
    pub(super) spent: Vec<UsageTotals>,
    pub(super) turns: Vec<UsageTurn>,
    pub(super) evidence: Vec<DelegatedReadEvidence>,
}

/// A task that ended: its position, its share and where it worked.
struct Finished {
    index: usize,
    share: ChildBudget,
    end: TaskEnd,
    folder: Option<PathBuf>,
}

/// Whether a task can start on the results it builds on.
enum Start {
    Ready(Option<StartingPoint>),
    /// They conflict, and combining them comes first.
    Held,
    Never(Outcome),
}

impl<'a> Batch<'a> {
    pub(super) fn new(call: BatchCall<'a>, tasks: Vec<PlannedTask>, budget: ChildBudget) -> Self {
        let count = tasks.len();
        let after: Vec<Vec<usize>> = tasks.iter().map(|task| task.after.clone()).collect();
        Self {
            call,
            labels: tasks
                .iter()
                .map(|task| (task.id.clone(), task.spec.label.clone()))
                .collect(),
            order: launch_order(&after, budget),
            after,
            homes: tasks.iter().map(|task| task.folder.clone()).collect(),
            limits: tasks.iter().map(|task| task.limits).collect(),
            waiting: tasks.into_iter().map(Some).collect(),
            held: vec![false; count],
            begins: vec![None; count],
            allowance: Allowance(budget),
            outcomes: vec![None; count],
            work: std::iter::repeat_with(|| None).take(count).collect(),
            folders: vec![None; count],
            passed: vec![Vec::new(); count],
            again: vec![None; count],
            spent: Vec::with_capacity(count),
            turns: Vec::new(),
            evidence: Vec::new(),
        }
    }

    /// Run tasks until none is left that can start. With `combining`, a task
    /// waits when the results it builds on conflict.
    pub(super) async fn run_ready(&mut self, combining: bool) {
        let mut running = FuturesUnordered::new();
        loop {
            self.drop_unreachable();
            while running.len() < self.allowance.width()
                && let Some((index, task)) = self.next_ready()
            {
                match self.start_of(index, &task, combining).await {
                    Start::Ready(start) => running.push(self.launch(index, task, start)),
                    Start::Held => {
                        self.held[index] = true;
                        self.waiting[index] = Some(task);
                    }
                    Start::Never(outcome) => {
                        self.outcomes[index] = Some(outcome);
                        self.drop_unreachable();
                    }
                }
            }
            let Some(finished) = running.next().await else {
                return;
            };
            self.record(finished);
        }
    }

    /// The first ready task in launch order, except those held back by conflicts.
    fn next_ready(&mut self) -> Option<(usize, PlannedTask)> {
        let index = self.order.iter().copied().find(|&index| {
            !self.held[index]
                && self.waiting[index].as_ref().is_some_and(|task| {
                    task.after
                        .iter()
                        .all(|&after| matches!(self.outcomes[after], Some(Outcome::Succeeded(_))))
                })
        })?;
        self.waiting[index].take().map(|task| (index, task))
    }

    fn grounds(&self, task: &PlannedTask) -> Option<&'a Grounds> {
        self.call
            .sites
            .get(&task.folder)
            .filter(|_| task.in_checkout)
    }

    /// Where the worktree of `task` starts. A task in the project needs none.
    async fn start_of(&mut self, index: usize, task: &PlannedTask, combining: bool) -> Start {
        let begin = self.begins[index].take();
        let (Some(grounds), None) = (self.grounds(task), &begin) else {
            return Start::Ready(begin);
        };
        let results: Vec<&StartingPoint> = task
            .after
            .iter()
            .filter(|&&after| self.homes[after] == task.folder)
            .filter_map(|&after| Some(&self.work[after].as_ref()?.settled.result))
            .collect();
        match grounds.base.start_from(&results).await {
            Ok(Ok(start)) => Start::Ready(Some(start)),
            Ok(Err(_)) if combining => Start::Held,
            Ok(Err(files)) => Start::Never(Outcome::Skipped(format!(
                "Not started: the results it builds on conflict in {}.",
                named(files.iter().map(String::as_str))
            ))),
            Err(error) => Start::Never(Outcome::Failed(format!("Not started: {error:#}."))),
        }
    }

    /// Give a task its share of the allowance and the answers it builds on.
    fn launch(
        &mut self,
        index: usize,
        task: PlannedTask,
        start: Option<StartingPoint>,
    ) -> BoxFuture<'a, Finished> {
        let BatchCall {
            runner,
            sites,
            results,
            cancellation,
            observer,
        } = self.call;
        let grounds = self.grounds(&task).cloned();
        let unclaimed = self.waiting.iter().flatten().count() + 1;
        let share = self.allowance.claim(unclaimed, &task.limits);
        let mut spec = task.spec;
        let mut findings = findings(&task.after, &self.labels, &self.outcomes);
        for &after in &task.after {
            // The worktree of a task in another repository is gone, and
            // this one does not hold its files.
            if self.homes[after] != task.folder
                && let (Some(site), Some(worktree)) =
                    (sites.get(&self.homes[after]), &self.folders[after])
            {
                findings = relocated(&findings, &[worktree], &site.root);
            }
        }
        spec.task.push_str(&findings);
        if results == Results::Combined {
            self.again[index] = Some((spec.clone(), task.paths.clone()));
        }
        let (stop, observer) = (cancellation.clone(), observer.cloned());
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
                    .filter(|&&after| self.homes[after] == self.homes[index])
                    .filter_map(|&after| self.folders[after].clone())
                    .collect(),
            };
            (grounds, task)
        });
        async move {
            let (end, folder) = match placed {
                Some((grounds, task)) => {
                    run_in_checkout(runner, grounds, task, spec, stop, share, observer)
                        .boxed()
                        .await
                }
                None => {
                    let run = run_in_project(runner, spec, stop, share, observer);
                    (run.boxed().await, None)
                }
            };
            Finished {
                index,
                share,
                end,
                folder,
            }
        }
        .boxed()
    }

    fn record(&mut self, finished: Finished) {
        let Finished {
            index,
            share,
            end,
            folder,
        } = finished;
        self.allowance.settle(share, &end.turns);
        self.outcomes[index] = Some(end.outcome);
        self.spent.push(end.usage);
        self.turns.extend(end.turns);
        self.evidence.extend(end.evidence);
        self.work[index] = end.work;
        self.folders[index] = folder;
        self.passed[index] = end.passed;
    }

    /// Settle the waiting tasks that can no longer start: all of them once the
    /// batch is stopped, otherwise those behind a task that did not succeed.
    pub(super) fn drop_unreachable(&mut self) {
        let stopped = self.call.cancellation.is_cancelled();
        // Skipping one task can cut off another that was declared before it.
        loop {
            let mut changed = false;
            for index in 0..self.waiting.len() {
                let Some(task) = &self.waiting[index] else {
                    continue;
                };
                let blocker = task
                    .after
                    .iter()
                    .find_map(|&after| match &self.outcomes[after] {
                        Some(Outcome::Succeeded(_)) | None => None,
                        Some(outcome) => Some((&self.labels[after].0, outcome.label())),
                    });
                let outcome = if stopped {
                    Outcome::Cancelled("Stopped before it started.".to_owned())
                } else if let Some((id, label)) = blocker {
                    Outcome::Skipped(format!("Not started: '{id}' {}.", did(label)))
                } else {
                    continue;
                };
                self.outcomes[index] = Some(outcome);
                self.waiting[index] = None;
                changed = true;
            }
            if !changed {
                return;
            }
        }
    }

    /// Combine the results that came since the last round. `None` when there
    /// are none.
    pub(super) async fn combine_finished(
        &mut self,
        combiner: &mut Combiner<'_>,
    ) -> Option<Result<()>> {
        let parts: Vec<Part> = in_order(&self.after)
            .into_iter()
            .filter_map(|index| self.part(index))
            .collect();
        if parts.is_empty() {
            return None;
        }
        let later = self.waiting.iter().flatten().count();
        let adding = combiner.add(parts, &mut self.allowance, later);
        Some(adding.boxed().await)
    }

    /// The result of one task for the combiner, once.
    fn part(&mut self, index: usize) -> Option<Part> {
        let (Some(Outcome::Succeeded(answer)), Some(work), Some(folder)) = (
            &self.outcomes[index],
            &self.work[index],
            &self.folders[index],
        ) else {
            return None;
        };
        let recovery = work.settled.id.clone()?;
        // Taken by the round that combined it before.
        let (spec, paths) = self.again[index].take()?;
        Some(Part {
            id: self.labels[index].0.clone(),
            spec,
            limits: self.limits[index],
            paths,
            answer: answer.clone(),
            result: work.settled.result.clone(),
            recovery,
            checks: std::mem::take(&mut self.passed[index]),
            folder: folder.clone(),
            builds_on: ancestors(&self.after, index)
                .into_iter()
                .map(|index| self.labels[index].0.clone())
                .collect(),
            left_behind: work.settled.left_behind.clone(),
        })
    }

    /// Let the held tasks start on the combined results. Returns whether one
    /// can. Those that build on a result that was left out never start.
    pub(super) fn release_held(&mut self, combiner: &Combiner<'_>) -> bool {
        let mut released = false;
        for index in 0..self.waiting.len() {
            if self.waiting[index].is_none() {
                continue;
            }
            let missing = ancestors(&self.after, index)
                .into_iter()
                .map(|before| &self.labels[before].0)
                .find(|id| combiner.is_left_out(id));
            let reason = match missing {
                Some(id) => format!("the result of '{id}' does not fit the others"),
                None if !std::mem::take(&mut self.held[index]) => continue,
                None => match combiner.starting_point() {
                    Some(start) => {
                        self.begins[index] = Some(start);
                        released = true;
                        continue;
                    }
                    None => "the results it builds on could not be combined".to_owned(),
                },
            };
            self.waiting[index] = None;
            self.outcomes[index] = Some(Outcome::Skipped(format!("Not started: {reason}.")));
        }
        released
    }

    /// A successful task with no edits has no recovery point and hence no
    /// `Part`. Its checks still apply to the final checkout if the results it
    /// was inspecting made it into the assembly.
    pub(super) fn include_checks_without_edits(&self, combiner: &mut Combiner<'_>) {
        for (index, checks) in self.passed.iter().enumerate() {
            if !checks.is_empty()
                && self.succeeded_without_edits(index)
                && let Some(folder) = &self.folders[index]
                && ancestors(&self.after, index)
                    .into_iter()
                    .all(|before| !combiner.is_left_out(&self.labels[before].0))
            {
                combiner.include_checks(folder, checks);
            }
        }
    }

    pub(super) fn succeeded_without_edits(&self, index: usize) -> bool {
        matches!(self.outcomes[index], Some(Outcome::Succeeded(_)))
            && self.work[index]
                .as_ref()
                .is_some_and(|work| work.settled.id.is_none())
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
