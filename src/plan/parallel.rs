//! A plan as tasks that several agents carry out at the same time.

use super::{PlanDoc, PlanTask, PlanTaskId};
use crate::verification::Focus;

/// The most tasks one parallel run takes, as many as one batch of subagents.
pub(crate) const MAX_PARALLEL_TASKS: usize = 16;

/// Files that tools change together with a manifest, next to it or at the top
/// of the project.
const LOCK_FILES: &[(&str, &[&str])] = &[
    ("Cargo.toml", &["Cargo.lock"]),
    (
        "package.json",
        &[
            "package-lock.json",
            "yarn.lock",
            "pnpm-lock.yaml",
            "bun.lock",
        ],
    ),
    ("go.mod", &["go.sum"]),
    ("pyproject.toml", &["uv.lock", "poetry.lock"]),
];

/// Why a plan cannot run in parallel, for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum NotParallel {
    #[error("The plan has {open} open task{}. Running in parallel needs at least two.", if *open == 1 { "" } else { "s" })]
    TooFew { open: usize },
    #[error("The plan has {open} open tasks, and at most {MAX_PARALLEL_TASKS} can run in one go.")]
    TooMany { open: usize },
    #[error(
        "The task \"{text}\" has no ID. Ask the plan agent to give every task an ID, its files and the tasks it depends on."
    )]
    NoId { text: String },
    #[error("The plan's tasks do not fit together: {0}.")]
    Graph(String),
}

/// One task of a plan, for an agent of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParallelTask {
    pub(crate) id: PlanTaskId,
    /// Everything its agent needs to know.
    pub(crate) prompt: String,
    /// The opened repository chosen by the user for this task.
    pub(crate) folder: Option<String>,
    /// The only files it may write. `None` allows every file.
    pub(crate) paths: Option<Vec<String>>,
    /// The tasks that have to be done first.
    pub(crate) after: Vec<PlanTaskId>,
}

fn parallel_id(task: &PlanTask) -> Result<&PlanTaskId, NotParallel> {
    task.id.as_ref().ok_or_else(|| NotParallel::NoId {
        text: task.text.clone(),
    })
}

/// The prerequisites the scheduler will actually receive, before building prompts.
#[derive(Debug)]
struct ScheduledTask<'a> {
    task: &'a PlanTask,
    id: &'a PlanTaskId,
    phase: Option<&'a str>,
    after: Vec<PlanTaskId>,
}

impl PlanDoc {
    /// Whether a pending task targets a repository outside the project.
    pub(crate) fn has_folder_tasks(&self) -> bool {
        self.all_tasks()
            .any(|task| !task.is_done() && task.folder.is_some())
    }

    /// Check the plan without building the handoff prompts on every redraw.
    ///
    /// # Errors
    ///
    /// Returns the reason the plan cannot run in parallel.
    pub(crate) fn validate_parallel_tasks(&self) -> Result<usize, NotParallel> {
        Ok(self.parallel_schedule()?.len())
    }

    fn parallel_schedule(&self) -> Result<Vec<ScheduledTask<'_>>, NotParallel> {
        self.validate_task_graph()
            .map_err(|error| NotParallel::Graph(error.to_string()))?;
        let open = self.all_tasks().filter(|task| !task.is_done()).count();
        if open < 2 {
            return Err(NotParallel::TooFew { open });
        }
        if open > MAX_PARALLEL_TASKS {
            return Err(NotParallel::TooMany { open });
        }
        let open_ids: Vec<_> = self
            .all_tasks()
            .filter(|task| !task.is_done())
            .filter_map(|task| task.id.as_ref())
            .collect();
        let phases = std::iter::once((None, &self.tasks)).chain(
            self.phases
                .iter()
                .map(|phase| (Some(phase.name.as_str()), &phase.tasks)),
        );
        let mut schedule = Vec::with_capacity(open);
        let mut before: Vec<PlanTaskId> = Vec::new();
        let mut inherited = false;
        for (phase, tasks) in phases {
            let mut here = Vec::new();
            for task in tasks.iter().filter(|task| !task.is_done()) {
                let id = parallel_id(task)?;
                let after = if task.depends_on.is_empty() {
                    inherited |= !before.is_empty();
                    before.clone()
                } else {
                    // A declared dependency overrides the phase barrier even if done.
                    task.depends_on
                        .iter()
                        .filter(|id| open_ids.contains(id))
                        .cloned()
                        .collect()
                };
                here.push(id.clone());
                schedule.push(ScheduledTask {
                    task,
                    id,
                    phase,
                    after,
                });
            }
            if !here.is_empty() {
                before = here;
            }
        }
        // The saved graph has only explicit edges. A later phase waiting
        // on an earlier one can close a cycle that was absent on the canvas.
        if inherited {
            let edges = schedule
                .iter()
                .map(|s| (s.id, s.after.as_slice()))
                .collect();
            Self::validate_task_edges(&edges)
                .map_err(|error| NotParallel::Graph(format!("{error} when phases run in order")))?;
        }
        Ok(schedule)
    }

    /// Pair each path with its task index. Before launch we do not yet
    /// know the package focus, so include all implicit shared lockfiles
    /// without building prompts or granting any paths to a worker.
    pub(crate) fn parallel_paths_for_review(&self) -> impl Iterator<Item = (usize, String)> + '_ {
        self.all_tasks()
            .filter(|task| !task.is_done())
            .enumerate()
            .flat_map(|(owner, task)| {
                paths(task, false)
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |path| (owner, path))
            })
    }

    /// The open tasks, each ready for an agent of its own.
    ///
    /// Without dependencies of its own, a task of a later phase waits for the
    /// phase before it.
    ///
    /// # Errors
    ///
    /// Says why these tasks cannot run in parallel.
    #[cfg(test)]
    pub(crate) fn parallel_tasks(&self) -> Result<Vec<ParallelTask>, NotParallel> {
        self.parallel_tasks_in(None, None)
    }

    /// The same for a workspace of several packages: each agent learns which of
    /// them its files reach, and checks only those. `request` is what the user
    /// asked for, in their own words.
    ///
    /// # Errors
    ///
    /// Says why these tasks cannot run in parallel.
    pub(crate) fn parallel_tasks_in(
        &self,
        focus: Option<&Focus>,
        request: Option<&str>,
    ) -> Result<Vec<ParallelTask>, NotParallel> {
        let schedule = self.parallel_schedule()?;
        let across = self.has_folder_tasks();
        // For package or multi-root plans each writer gets only the files
        // of its task. Prerequisite answers arrive through the scheduler.
        let scoped = across || focus.is_some();
        let (mut plan, findings) = if scoped {
            // Generated sections, open questions and findings may include
            // data from unrelated packages. Send the task itself, the
            // user's own request and any explicit prerequisite answers.
            (String::new(), String::new())
        } else {
            (self.overview_markdown(true), self.findings_handoff_block())
        };
        let mut tasks = Vec::with_capacity(schedule.len());
        // Reuse the common text and replace just the current phase heading.
        let overview_len = plan.len();
        for assignment in schedule {
            let task = assignment.task;
            plan.truncate(overview_len);
            if !scoped && let Some(name) = assignment.phase {
                plan.push_str("## ");
                plan.push_str(name);
            }
            tasks.push(ParallelTask {
                folder: task.folder.clone(),
                prompt: prompt(
                    task,
                    assignment.id,
                    focus
                        .filter(|_| !across)
                        .and_then(|focus| focus.batch_reference(&task.files)),
                    request,
                    plan.trim_end(),
                    &findings,
                ),
                paths: paths(task, scoped),
                id: assignment.id.clone(),
                after: assignment.after,
            });
        }
        Ok(tasks)
    }

    /// The files that the open tasks change, of `phase` or of the whole plan.
    /// `None` when a task does not name its files.
    pub(crate) fn open_task_files(&self, phase: Option<usize>) -> Option<Vec<String>> {
        let tasks: Vec<&PlanTask> = match phase {
            Some(phase) => self.phases.get(phase)?.tasks.iter().collect(),
            None => self.all_tasks().collect(),
        };
        let mut files = Vec::new();
        for task in tasks.into_iter().filter(|task| !task.is_done()) {
            if task.folder.is_some() || task.files.is_empty() {
                return None;
            }
            files.extend(task.files.iter().cloned());
        }
        Some(files)
    }
}

const BEFORE_GOAL: &str = "Plan this goal as separate tasks for several agents that work at the \
same time, each in its own copy of the project:\n\n";
const AFTER_GOAL: &str = "\n\nLook into the code first, then draft the plan.";

/// The goal in a message that [`split_goal_prompt`] wrote.
pub(crate) fn goal_to_split(message: &str) -> Option<&str> {
    // A plan comment can quote another split prompt as an example.
    let goal = message.strip_prefix(BEFORE_GOAL)?;
    Some(goal.rsplit_once(AFTER_GOAL)?.0)
}

/// Ask the planning agent for a plan several agents can carry out at once.
pub(crate) fn split_goal_prompt(goal: &str) -> String {
    format!(
        "{BEFORE_GOAL}{goal}{AFTER_GOAL} The user reviews it and starts it; nothing runs \
before that.

- For a small change, inspect a few files yourself in one turn. Delegate only broad research.
- Split by package or independent files. Use `project_info` only for missing facts that affect \
the split, such as package boundaries. Balance by work and group tiny edits \
with shared setup. For small jobs prefer two balanced tasks unless asked otherwise. Add workers \
for substantial independent work (maximum {MAX_PARALLEL_TASKS}). If the goal cannot split, \
explain why and draft an ordinary plan.
- For equally balanced splits within one scope, group changes that can share one test \
invocation. Merges can replay each check. When implementations must agree, share an example \
and expected result where runtime defaults differ.
- Give each task an `id` and list every file it may change in `files`, including tests. For another \
opened repository set `folder` and use paths relative to it. Review repositories separately.
- Use `depends_on` for true prerequisites such as a package API. Order edits to the same file.
- For a routine split, aim for a one-sentence overview, 2–3 short bullets in `Implementation details` \
and about 25 words per task. Expand as needed for decisions, risks, assumptions or verification.
- Put the common contract, shared discoveries and combined check in those bullets. Use `text` for \
the action and each task's own constraints and targeted checks. Say how to select \
independent cases in mixed suites. Give each new cross-task test one owner. Avoid \
repeating file lists in prose.
- Every agent gets the goal. Package and repository tasks get no other plan sections. Include the \
relevant contract in each such task. Name shared Cargo files explicitly. Package-only workers have \
file tools and Bonsai attempts targeted tests.
- In one repository Bonsai runs configured project tests on the combined result. A test that needs \
several independent parts does not make those tasks depend on each other. Avoid temporary implementations and extra tasks to run those same checks."
    )
}

const SHARED_REQUEST: &str = "\nWhat the user asked for, in their own words. Your part of it is your task; where the \
plan decides otherwise, the plan counts.\n\n";

impl ParallelTask {
    /// The generated shared block follows all task-specific instructions.
    /// Ambiguous boundaries, including quoted copies, stay verbatim.
    pub(crate) fn split_handoff(prompt: &str) -> Option<(&str, &str)> {
        // Never elide or extract text inside an untrusted-content frame.
        if prompt.contains("<<<") {
            return None;
        }
        let (own, shared) = prompt.split_once(SHARED_REQUEST)?;
        (!shared.is_empty() && !shared.contains(SHARED_REQUEST)).then_some((own, shared))
    }
}

fn prompt(
    task: &PlanTask,
    id: &PlanTaskId,
    check: Option<String>,
    request: Option<&str>,
    plan: &str,
    findings: &str,
) -> String {
    let mut text = format!(
        "The user approved this plan. Your task is '{}': {}\n",
        id.as_str(),
        task.text.trim()
    );
    if !task.files.is_empty() {
        text.push_str(&format!(
            "You may change only these files and folders: {}. If that is not enough, do what you \
can and say what is missing.\n",
            task.files.join(", ")
        ));
    }
    if let Some(check) = check {
        text.push_str(&check);
        text.push('\n');
    }
    if let Some(request) = request {
        text.push_str(SHARED_REQUEST);
        text.push_str(request);
        text.push('\n');
    }
    if !plan.is_empty() {
        text.push_str("\nThe plan for this repository:\n\n");
        text.push_str(plan);
    }
    if !findings.is_empty() {
        text.push_str("\n\n");
        text.push_str(findings);
    }
    text
}

/// The task's files, and the lock files that change with them.
fn paths(task: &PlanTask, scoped: bool) -> Option<Vec<String>> {
    if task.files.is_empty() {
        return None;
    }
    let mut paths = task.files.clone();
    for file in &task.files {
        let (folder, name) = file.rsplit_once('/').unwrap_or(("", file));
        let locks = LOCK_FILES
            .iter()
            .filter(|(manifest, _)| *manifest == name)
            .flat_map(|(_, locks)| *locks);
        for lock in locks {
            // A synthetic root Cargo.lock would turn a package manifest
            // into a declaration that all packages are affected. Shared
            // lock changes need to be named in the approved plan.
            if scoped && name == "Cargo.toml" && !folder.is_empty() {
                continue;
            }
            for path in [(*lock).to_owned(), format!("{folder}/{lock}")] {
                let path = path.trim_start_matches('/').to_owned();
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    Some(paths)
}

#[cfg(test)]
mod tests {
    use super::super::{PlanPhase, PlanTaskStatus};
    use super::*;

    fn id(name: &str) -> PlanTaskId {
        PlanTaskId::try_from(name.to_owned()).unwrap()
    }

    fn task(name: &str, files: &[&str], after: &[&str]) -> PlanTask {
        PlanTask {
            id: Some(id(name)),
            files: files.iter().map(|file| (*file).to_owned()).collect(),
            depends_on: after.iter().map(|name| id(name)).collect(),
            ..PlanTask::new(format!("Do {name}"))
        }
    }

    fn done(mut task: PlanTask) -> PlanTask {
        task.status = PlanTaskStatus::Done;
        task
    }

    fn after(tasks: &[ParallelTask], name: &str) -> Vec<String> {
        let task = tasks.iter().find(|task| task.id == id(name)).unwrap();
        task.after.iter().map(|id| id.as_str().to_owned()).collect()
    }

    #[test]
    fn batch_history_keeps_ambiguous_or_framed_handoffs_verbatim() {
        let prompt = format!("Own work{SHARED_REQUEST}Reject blank rows.");
        let framed = crate::tool::wrap_untrusted_content("test", &prompt);
        for text in [framed, prompt.repeat(2), "No shared handoff".to_owned()] {
            assert_eq!(ParallelTask::split_handoff(&text), None);
        }
    }

    #[test]
    fn parallel_workers_get_the_shared_contract_and_only_their_own_assignment() {
        let plan = PlanDoc {
            title: "Decode partner feeds".to_owned(),
            sections: vec![crate::plan::PlanSection {
                heading: "Contract".into(),
                body: "Reject rows with empty ids.".into(),
            }],
            questions: vec!["Support a BOM?".to_owned()],
            findings: vec![crate::plan::Finding {
                severity: crate::plan::Severity::Blocker,
                file: Some("common.py".to_owned()),
                line: Some(12),
                issue: "Input must be validated".to_owned(),
                required_fix: "Check the header".to_owned(),
                acceptance_tests: vec!["Reject empty rows".to_owned()],
                task: None,
                source_ids: Vec::new(),
                resolved: false,
            }],
            tasks: vec![done(task("audit", &["old_notes"], &[]))],
            phases: vec![PlanPhase {
                name: "Decoders".into(),
                tasks: (0..8)
                    .map(|i| {
                        let path = format!("formats/vendor_{i}.py");
                        let mut worker = task(&format!("decoder_{i}"), &[&path], &[]);
                        worker.text = format!(
                            "Implement partner {i} using the documented delimiter and escaping rules. Test invalid ids."
                        );
                        worker
                    })
                    .collect(),
            }],
            ..Default::default()
        };
        let request = "Keep the public Python signatures.";
        let workers = plan.parallel_tasks_in(None, Some(request)).unwrap();
        assert_eq!(workers.len(), 8);
        for (i, worker) in workers.iter().enumerate() {
            let text = &worker.prompt;
            assert!(text.contains("Decode partner feeds"));
            assert!(text.contains("Reject rows with empty ids."));
            assert!(text.contains(request));
            assert!(text.contains("Decoders"));
            assert!(text.contains("Support a BOM?"));
            assert_eq!(text.matches("Input must be validated").count(), 1);
            assert!(text.contains("Acceptance: Reject empty rows"));
            assert_eq!(text.matches(&format!("Implement partner {i} ")).count(), 1);
            assert!(text.contains(&format!("formats/vendor_{i}.py")));
            assert!(!text.contains("old_notes"));
            assert_eq!(text.matches("formats/vendor_").count(), 1);
        }
        let full = plan.to_markdown_for_handoff();
        assert!(full.contains("old_notes"));
        assert_eq!(full.matches("formats/vendor_").count(), 8);

        // Adding more independent tasks must not increase a writer's input.
        let mut smaller = plan;
        smaller.phases[0].tasks.truncate(2);
        let pair = smaller.parallel_tasks_in(None, Some(request)).unwrap();
        assert_eq!(workers[0].prompt, pair[0].prompt);
        assert_eq!(workers[1].prompt, pair[1].prompt);
    }

    #[test]
    fn open_tasks_keep_their_order_files_and_what_they_wait_for() {
        let plan = PlanDoc {
            title: "Two parts".into(),
            tasks: vec![
                done(task("base", &[], &[])),
                task("api", &["api/Cargo.toml", "api/src"], &["base"]),
                task("docs", &[], &["api"]),
            ],
            ..PlanDoc::default()
        };
        let tasks = plan.parallel_tasks().unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(after(&tasks, "api"), Vec::<String>::new());
        assert_eq!(after(&tasks, "docs"), ["api"]);
        assert_eq!(
            tasks[0].paths.as_deref().unwrap(),
            ["api/Cargo.toml", "api/src", "Cargo.lock", "api/Cargo.lock"]
        );
        assert_eq!(tasks[1].paths, None);
        assert!(tasks[0].prompt.contains("Your task is 'api': Do api"));
        assert!(tasks[0].prompt.contains("# Two parts"));
    }

    #[test]
    fn repository_scopes_survive_save_and_filter_the_handoff() {
        let mut api = task("server", &["wire.rs"], &[]);
        api.folder = Some("../api".into());
        let plan = PlanDoc {
            phases: vec![PlanPhase {
                name: "Other repository details".into(),
                tasks: vec![api, task("page", &["page.ts"], &["server"])],
            }],
            ..PlanDoc::default()
        };
        let saved = serde_json::to_string(&plan).unwrap();
        let restored: PlanDoc = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored, plan);
        assert!(restored.to_markdown().contains("Repository: ../api"));
        let tasks = restored.parallel_tasks().unwrap();
        assert_eq!(tasks[0].folder.as_deref(), Some("../api"));
        assert!(tasks[1].folder.is_none());
        assert_eq!(after(&tasks, "page"), ["server"]);
        assert!(!tasks[0].prompt.contains("page.ts"));
        assert!(!tasks[1].prompt.contains("wire.rs"));
        assert!(
            tasks
                .iter()
                .all(|task| !task.prompt.contains("Other repository details"))
        );
        let mut invalid = restored;
        invalid.phases[0].tasks[0].files.clear();
        assert!(invalid.validate_task_graph().is_err());
    }

    #[test]
    fn batch_setup_separates_task_checks_from_checks_that_need_all_parts() {
        let prompt = split_goal_prompt("Implement the missing modules and run the smoke test");
        assert!(prompt.contains("inspect a few files yourself"));
        assert!(prompt.contains("targeted checks"));
        assert!(prompt.contains("select independent cases in mixed suites"));
        assert!(prompt.contains("each new cross-task test one owner"));
        assert!(prompt.contains("combined result"));
        assert!(prompt.contains("temporary implementations"));
        assert!(!prompt.contains("Every task leaves the project building and its tests passing"));
    }

    #[test]
    fn batch_setup_reserves_orientation_for_missing_information() {
        let goal = "Change the parser and the API without running commands.";
        let prompt = split_goal_prompt(goal);
        let (_, instructions) = prompt.rsplit_once(AFTER_GOAL).unwrap();
        assert_eq!(goal_to_split(&prompt), Some(goal));
        assert!(instructions.contains("Split by package or independent files"));
        assert!(
            instructions
                .contains("Use `project_info` only for missing facts that affect the split")
        );
        assert!(instructions.contains("package boundaries"));
    }

    #[test]
    fn batch_setup_balances_work_without_repeating_the_contract() {
        let prompt = split_goal_prompt("Update the parser and the API");
        for instruction in [
            "Balance by work",
            "For equally balanced splits within one scope",
            "group changes that can share one test invocation",
            "When implementations must agree",
            "example and expected result where runtime defaults differ",
            "For small jobs prefer two balanced tasks unless asked otherwise",
            "For a routine split, aim for a one-sentence overview",
            "2–3 short bullets in `Implementation details`",
            "about 25 words per task",
            "Expand as needed for decisions, risks, assumptions or verification",
            "Avoid repeating file lists",
            "common contract",
            "each task's own constraints and targeted checks",
            "Package and repository tasks get no other plan sections",
            "relevant contract in each such task",
        ] {
            assert!(prompt.contains(instruction), "{instruction}: {prompt}");
        }
        assert_eq!(
            goal_to_split(&prompt),
            Some("Update the parser and the API")
        );
    }

    #[test]
    fn every_agent_reads_what_the_user_asked_for() {
        let plan = PlanDoc {
            tasks: vec![task("api", &["api"], &[]), task("docs", &["docs"], &[])],
            ..PlanDoc::default()
        };
        let goal = "Rename it.\n\nKeep the old name in the docs.";
        let message = split_goal_prompt(goal);
        assert_eq!(goal_to_split(&message), Some(goal));
        assert_eq!(goal_to_split(goal), None);
        for task in plan.parallel_tasks_in(None, Some(goal)).unwrap() {
            assert!(task.prompt.contains(goal), "{}", task.prompt);
        }
    }

    #[test]
    fn a_later_phase_waits_for_the_one_before_unless_it_says_otherwise() {
        let phase = |name: &str, tasks| PlanPhase {
            name: name.into(),
            tasks,
        };
        let plan = PlanDoc {
            phases: vec![
                phase("One", vec![task("a", &[], &[]), task("b", &[], &[])]),
                phase("Done", vec![done(task("c", &[], &[]))]),
                phase("Two", vec![task("d", &[], &[]), task("e", &[], &["a"])]),
            ],
            ..PlanDoc::default()
        };
        let tasks = plan.parallel_tasks().unwrap();
        assert_eq!(after(&tasks, "d"), ["a", "b"]);
        assert_eq!(after(&tasks, "e"), ["a"]);
        assert!(tasks[2].prompt.contains("## Two"));
        assert!(!tasks[2].prompt.contains("## One"));
        assert!(!tasks[2].prompt.contains("## Done"));
    }

    #[test]
    fn parallel_launch_rejects_cycles_created_by_phase_order() {
        let phase = |name: &str, tasks| PlanPhase {
            name: name.into(),
            tasks,
        };
        let mut plan = PlanDoc {
            phases: vec![
                phase("Export", vec![task("export", &["export.py"], &["report"])]),
                phase("Done", vec![done(task("spec", &["spec.md"], &[]))]),
                phase("Report", vec![task("report", &["report.js"], &[])]),
            ],
            ..PlanDoc::default()
        };
        // Valid for ordinary planning. The cycle exists only when scheduled.
        plan.validate_task_graph().unwrap();
        let error = plan.validate_parallel_tasks().unwrap_err();
        assert!(matches!(error, NotParallel::Graph(_)));
        assert_eq!(plan.parallel_tasks().unwrap_err(), error);

        // A declared prerequisite overrides the phase barrier even if it is done.
        plan.phases[2].tasks[0].depends_on.push(id("spec"));
        assert_eq!(plan.validate_parallel_tasks(), Ok(2));
        let tasks = plan.parallel_tasks().unwrap();
        assert_eq!(after(&tasks, "export"), ["report"]);
        assert!(after(&tasks, "report").is_empty());
    }

    #[test]
    fn package_batch_keeps_other_tasks_and_implicit_workspace_locks_out_of_scope() {
        let root = crate::packages::test_utils::shop();
        let packages = crate::packages::PackageMap::read(root.path()).unwrap();
        let profile = crate::verification::VerificationProfile::resolve(
            root.path(),
            &crate::config::VerificationConfig::default(),
        );
        let focus = Focus::new(packages, &profile);
        let plan = PlanDoc {
            sections: vec![crate::plan::PlanSection {
                heading: "Implementation details".into(),
                body: "crates/docs-tool/hidden.rs depends on private-docs".into(),
            }],
            questions: vec!["Refer to the other package's config?".into()],
            tasks: vec![
                task("web", &["crates/web/Cargo.toml"], &[]),
                task("private-docs", &["crates/docs-tool/private.rs"], &[]),
            ],
            ..PlanDoc::default()
        };
        let tasks = plan
            .parallel_tasks_in(Some(&focus), Some("Keep public API behavior"))
            .unwrap();
        let web = &tasks[0];
        let files = web.paths.as_deref().unwrap();
        assert!(files.iter().any(|file| file == "crates/web/Cargo.toml"));
        assert!(!files.iter().any(|file| file == "Cargo.lock"), "{files:?}");
        assert!(
            !web.prompt.contains("private-docs") && !web.prompt.contains("private.rs"),
            "{}",
            web.prompt
        );
        assert!(
            !web.prompt.contains("hidden.rs") && !web.prompt.contains("other package's config")
        );
        assert!(web.prompt.contains("Keep public API behavior"));
        assert!(web.prompt.contains("shop-web"));
    }

    #[test]
    fn in_a_workspace_each_agent_learns_what_its_files_reach() {
        let root = crate::packages::test_utils::shop();
        let packages = crate::packages::PackageMap::read(root.path()).unwrap();
        let checks = crate::verification::VerificationProfile::resolve(
            root.path(),
            &crate::config::VerificationConfig::default(),
        );
        let focus = Focus::new(packages, &checks);
        let plan = PlanDoc {
            tasks: vec![
                task("web", &["crates/web/src/lib.rs"], &[]),
                task("anything", &[], &[]),
            ],
            ..PlanDoc::default()
        };
        let tasks = plan.parallel_tasks_in(Some(&focus), None).unwrap();
        assert!(
            tasks[0].prompt.contains(
                "Files in shop-web. The targeted check is `cargo test -p shop-web` (reference only)."
            ),
            "{}",
            tasks[0].prompt
        );
        assert!(!tasks[1].prompt.contains("cargo test"));
        // One task without files could change anything.
        assert_eq!(plan.open_task_files(None), None);
        let plan = PlanDoc {
            tasks: vec![
                task("web", &["crates/web/src/lib.rs"], &[]),
                done(task("anything", &[], &[])),
            ],
            ..PlanDoc::default()
        };
        assert_eq!(
            plan.open_task_files(None).unwrap(),
            ["crates/web/src/lib.rs"]
        );
    }

    #[test]
    fn a_plan_that_does_not_fit_says_why() {
        let with = |tasks| PlanDoc {
            tasks,
            ..PlanDoc::default()
        };
        let one = with(vec![task("a", &[], &[]), done(task("b", &[], &[]))]);
        assert_eq!(
            one.parallel_tasks().unwrap_err().to_string(),
            "The plan has 1 open task. Running in parallel needs at least two."
        );
        let unnamed = with(vec![task("a", &[], &[]), PlanTask::new("Tidy up")]);
        assert!(matches!(
            unnamed.parallel_tasks(),
            Err(NotParallel::NoId { text }) if text == "Tidy up"
        ));
        let many = (0..17).map(|n| task(&format!("t{n}"), &[], &[])).collect();
        assert_eq!(
            with(many).parallel_tasks(),
            Err(NotParallel::TooMany { open: 17 })
        );
    }
}
