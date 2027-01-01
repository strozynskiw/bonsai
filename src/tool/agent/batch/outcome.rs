//! What the parent and the user read once a batch has ended.

use super::super::combine::Combined;
use super::*;

impl Batch<'_> {
    /// `unfit` is why the results could not be combined.
    pub(super) async fn into_report(
        self,
        combined: Option<Combined>,
        unfit: Option<anyhow::Error>,
    ) -> BatchReport {
        let results = self.call.results;
        let (heading, tasks, mut status) = report(&self.labels, &self.outcomes, &self.work);
        // Task success does not imply the combined checkout passed.
        let batch_warning = combined.as_ref().and_then(|result| result.warning);
        let mut text = self.summary(heading, status, combined.as_ref());
        if results == Results::AcrossRepositories
            || (results == Results::Separate
                && self
                    .call
                    .sites
                    .values()
                    .any(|site| !site.base.packages.tasks.is_empty()))
        {
            self.list_for_review(&mut text);
        }
        if results == Results::Combined
            && combined.is_none()
            && let Some(scope) = self
                .call
                .sites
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
            self.describe_outlook(&mut text).await;
        }
        if results == Results::Combined && unfit.is_none() && !self.call.cancellation.is_cancelled()
        {
            self.complete_tasks_without_edits(&mut completed_plan_tasks);
        }
        BatchReport {
            text,
            status,
            workspace_effect: self.workspace_effect(),
            usage: crate::agent::combined_usage(self.spent),
            usage_turns: self.turns,
            evidence: self.evidence,
            completed_plan_tasks,
            batch_warning,
        }
    }

    /// The first lines: how the batch went, its checks and what is missing.
    fn summary(
        &self,
        heading: String,
        status: ToolExecutionStatus,
        combined: Option<&Combined>,
    ) -> String {
        let results = self.call.results;
        let warning = combined.and_then(|result| result.warning);
        let task_checks = if results != Results::Separate && warning.is_none() {
            task_check_notes(&self.outcomes, &self.work)
        } else {
            Vec::new()
        };
        let mut text = match warning {
            Some(warning) => warning.summary().to_owned(),
            // All workers can finish even when only a subset fits together.
            None if status.is_success() && combined.is_some_and(|result| !result.complete) => {
                "Only some changes were combined.".to_owned()
            }
            None if status.is_success() && !task_checks.is_empty() => {
                format!("{} finished.", counted(self.labels.len(), "task"))
            }
            None => heading,
        };
        if results != Results::Separate {
            if !task_checks.is_empty() {
                let _ = write!(text, " Task checks · {}.", task_checks.join(", "));
            }
            text.push_str(&not_done(&self.labels, &self.outcomes));
        }
        text
    }

    /// Name each change that the user reviews by itself.
    fn list_for_review(&self, text: &mut String) {
        text.push_str("\n\nReview each change separately. Nothing has been applied.");
        for index in in_order(&self.after) {
            let Some(id) = self.work[index]
                .as_ref()
                .and_then(|w| w.settled.id.as_ref())
            else {
                continue;
            };
            let task = &self.labels[index].0;
            let site = &self.call.sites[&self.homes[index]];
            let name = site.name(self.call.runner);
            let _ = write!(
                text,
                "\n- {task} in {name} · `bonsai recovery inspect {id}`"
            );
            if let Some(scope) = site.base.packages.tasks.get(task) {
                let _ = write!(
                    text,
                    " · Package checks pending for {}. No full workspace tests ran here.",
                    scope.tests.join(", ")
                );
            }
        }
    }

    /// Say for each repository whether its results fit together and how to
    /// apply them.
    async fn describe_outlook(&self, text: &mut String) {
        let BatchCall {
            runner,
            sites,
            cancellation,
            ..
        } = self.call;
        for (home, grounds) in sites.iter().filter(|_| !cancellation.is_cancelled()) {
            let here = in_order(&self.after)
                .into_iter()
                .filter(|&index| self.homes[index] == *home)
                .collect();
            let name = grounds.name(runner);
            let outlook = outlook(
                &grounds.base,
                &name,
                here,
                &self.labels,
                &self.outcomes,
                &self.work,
            );
            text.push_str(&outlook.await);
        }
    }

    /// A task that needed no edits leaves no recovery point. It still
    /// finished if the work it relied on made it into the combined result.
    /// In dependency order, that also covers chains of clean worktrees.
    fn complete_tasks_without_edits(&self, completed: &mut Vec<String>) {
        for index in in_order(&self.after) {
            if self.succeeded_without_edits(index)
                && self.after[index]
                    .iter()
                    .all(|&before| completed.contains(&self.labels[before].0))
            {
                completed.push(self.labels[index].0.clone());
            }
        }
    }

    fn workspace_effect(&self) -> ToolWorkspaceEffect {
        let finished = |(outcome, work): (&Option<Outcome>, &Option<TaskWork>)| {
            matches!(outcome, Some(Outcome::Succeeded(_)))
                && work.as_ref().is_some_and(|work| work.settled.id.is_some())
        };
        if self.outcomes.iter().zip(&self.work).any(finished) {
            ToolWorkspaceEffect::AwaitsMerge
        } else {
            ToolWorkspaceEffect::NoMutation
        }
    }
}
