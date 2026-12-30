//! Stable graph references and failure-atomic task configuration.

use super::{PlanDoc, PlanTask, PlanTaskId, PlanTaskStatus};
use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};

/// Omitted fields stay unchanged; an empty file/dependency array clears it.
#[derive(Debug, Default, Deserialize)]
pub struct PlanTaskConfiguration {
    pub id: Option<PlanTaskId>,
    /// An empty value selects the current project.
    pub folder: Option<String>,
    pub files: Option<Vec<String>>,
    pub depends_on: Option<Vec<PlanTaskId>>,
    pub status: Option<PlanTaskStatus>,
}

impl PlanDoc {
    /// Tasks in persisted order, including unphased legacy checklist items.
    pub fn all_tasks(&self) -> impl Iterator<Item = &PlanTask> {
        self.tasks
            .iter()
            .chain(self.phases.iter().flat_map(|phase| &phase.tasks))
    }

    /// Validate identities, bounded metadata and an acyclic dependency graph.
    ///
    /// # Errors
    /// Rejects duplicate IDs, unknown or repeated dependencies, self edges,
    /// cycles, and empty or oversized file metadata.
    pub fn validate_task_graph(&self) -> anyhow::Result<()> {
        let mut tasks = HashMap::new();
        for task in self.all_tasks() {
            if let Some(folder) = &task.folder {
                anyhow::ensure!(
                    !folder.trim().is_empty()
                        && folder.len() <= 4096
                        && !folder.chars().any(char::is_control),
                    "a task folder must be a single path of at most 4096 bytes"
                );
                anyhow::ensure!(
                    task.id.is_some() && !task.files.is_empty(),
                    "a task in another folder needs an id and its files"
                );
            }
            anyhow::ensure!(
                task.files.len() <= 64
                    && task
                        .files
                        .iter()
                        .all(|file| !file.trim().is_empty() && file.len() <= 4096),
                "task files must contain at most 64 non-empty paths of at most 4096 bytes"
            );
            anyhow::ensure!(
                task.depends_on.len() <= 256,
                "a task may have at most 256 dependencies"
            );
            if let Some(id) = &task.id {
                anyhow::ensure!(
                    tasks.insert(id, task.depends_on.as_slice()).is_none(),
                    "duplicate task id: {}",
                    id.as_str()
                );
            } else {
                anyhow::ensure!(
                    task.depends_on.is_empty(),
                    "a task with dependencies needs an id"
                );
            }
        }
        Self::validate_task_edges(&tasks)
    }

    /// Check either the declared prerequisites or the effective parallel ones.
    pub(super) fn validate_task_edges(
        tasks: &HashMap<&PlanTaskId, &[PlanTaskId]>,
    ) -> anyhow::Result<()> {
        let mut indegree = HashMap::new();
        let mut dependents: HashMap<&PlanTaskId, Vec<&PlanTaskId>> = HashMap::new();
        for (id, &after) in tasks {
            let mut seen = HashSet::new();
            for dependency in after {
                anyhow::ensure!(
                    dependency != *id,
                    "task {} cannot depend on itself",
                    id.as_str()
                );
                anyhow::ensure!(
                    tasks.contains_key(dependency),
                    "unknown dependency: {}",
                    dependency.as_str()
                );
                anyhow::ensure!(
                    seen.insert(dependency),
                    "repeated dependency: {}",
                    dependency.as_str()
                );
                dependents.entry(dependency).or_default().push(id);
            }
            indegree.insert(*id, after.len());
        }
        let mut ready: VecDeque<_> = indegree
            .iter()
            .filter_map(|(id, count)| (*count == 0).then_some(*id))
            .collect();
        let mut visited = 0;
        while let Some(id) = ready.pop_front() {
            visited += 1;
            for dependent in dependents.get(id).into_iter().flatten() {
                if let Some(count) = indegree.get_mut(dependent) {
                    *count -= 1;
                    if *count == 0 {
                        ready.push_back(*dependent);
                    }
                }
            }
        }
        anyhow::ensure!(visited == tasks.len(), "task dependencies contain a cycle");
        Ok(())
    }

    pub(super) fn prune_removed_task_dependencies(&mut self, before: &PlanDoc) {
        let now: HashSet<_> = self
            .all_tasks()
            .filter_map(|task| task.id.as_ref())
            .collect();
        let removed: HashSet<_> = before
            .all_tasks()
            .filter_map(|task| task.id.as_ref())
            .filter(|id| !now.contains(id))
            .cloned()
            .collect();
        for task in self
            .tasks
            .iter_mut()
            .chain(self.phases.iter_mut().flat_map(|phase| &mut phase.tasks))
        {
            task.depends_on.retain(|id| !removed.contains(id));
        }
    }

    pub(super) fn configure_task(
        &mut self,
        target: &str,
        config: PlanTaskConfiguration,
    ) -> anyhow::Result<String> {
        let mut positions = Vec::new();
        for (phase, tasks) in std::iter::once((None, &self.tasks)).chain(
            self.phases
                .iter()
                .enumerate()
                .map(|(index, phase)| (Some(index), &phase.tasks)),
        ) {
            for (index, task) in tasks.iter().enumerate() {
                positions.push((phase, index, task));
            }
        }
        let exact = positions
            .iter()
            .find(|(_, _, task)| task.id.as_ref().is_some_and(|id| id.as_str() == target));
        let position = if let Some((phase, index, _)) = exact {
            (*phase, *index)
        } else {
            let needle = target.trim().to_lowercase();
            anyhow::ensure!(!needle.is_empty(), "configure requires a task id or label");
            let matches: Vec<_> = positions
                .iter()
                .filter(|(_, _, task)| task.text.to_lowercase().contains(&needle))
                .collect();
            anyhow::ensure!(
                matches.len() == 1,
                "task selector must match exactly one task; use its id"
            );
            (matches[0].0, matches[0].1)
        };
        let task = match position {
            (Some(phase), index) => &mut self.phases[phase].tasks[index],
            (None, index) => &mut self.tasks[index],
        };
        if let Some(id) = config.id {
            anyhow::ensure!(
                task.id.as_ref().is_none_or(|current| *current == id),
                "a task id cannot change once assigned"
            );
            task.id = Some(id);
        }
        if let Some(folder) = config.folder {
            task.folder = (!folder.trim().is_empty()).then_some(folder);
        }
        if let Some(files) = config.files {
            task.files = files;
        }
        if let Some(dependencies) = config.depends_on {
            task.depends_on = dependencies;
        }
        if let Some(status) = config.status {
            task.status = status;
        }
        Ok(format!("Task configured: {}", task.text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn graph() -> PlanDoc {
        serde_json::from_value(json!({"title":"Parser", "revision":7,"phases":[
            {"name":"Wire", "tasks":[{"id":"dto","text":"Build parser","files":["src/parser.rs"],"status":"in_progress"}]},
            {"name":"Tests", "tasks":[{"id":"test","text":"Test parser","depends_on":["dto"]}]}
        ]})).unwrap()
    }

    #[test]
    fn task_graph_rejects_cycles_unknown_ids_and_self_edges_atomically() {
        for dependencies in [
            vec!["dto"],
            vec!["missing"],
            vec!["test"],
            vec!["test", "test"],
        ] {
            let mut plan = graph();
            let before = plan.clone();
            let result = plan.edit().configure_task(
                "dto",
                PlanTaskConfiguration {
                    depends_on: Some(
                        dependencies
                            .into_iter()
                            .map(|s| PlanTaskId::try_from(s.to_owned()).unwrap())
                            .collect(),
                    ),
                    ..Default::default()
                },
            );
            assert!(result.is_err());
            assert_eq!(plan, before);
        }
        let mut plan = graph();
        plan.phases[1].tasks[0].id = plan.phases[0].tasks[0].id.clone();
        assert!(plan.validate_task_graph().is_err());
    }

    #[test]
    fn task_graph_identity_survives_rename_and_reorder_and_deletion_cleans_edges() {
        let mut plan = graph();
        plan.edit()
            .update_task("Build parser", "Build wire parser")
            .unwrap();
        plan.edit()
            .move_phase("Tests", super::super::InsertPosition::Start, None)
            .unwrap();
        assert_eq!(plan.phases[0].tasks[0].depends_on[0].as_str(), "dto");
        assert_eq!(plan.phases[1].tasks[0].id.as_ref().unwrap().as_str(), "dto");
        plan.edit().remove_task("Build wire parser").unwrap();
        assert!(plan.phases[0].tasks[0].depends_on.is_empty());
        assert_eq!(plan.revision, 10);
        plan.validate_task_graph().unwrap();
    }

    #[test]
    fn task_graph_legacy_wire_shape_and_rich_status_roundtrip() {
        for done in [false, true] {
            let value = json!({"text":"Legacy", "done":done});
            let task: PlanTask = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(task.is_done(), done);
            assert_eq!(serde_json::to_value(task).unwrap(), value);
        }
        let plan = graph();
        let copy: PlanDoc = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
        assert_eq!(plan, copy);
        assert!(
            serde_json::from_value::<PlanTask>(
                json!({"text":"Conflicting","done":true,"status":"in_progress"})
            )
            .is_err()
        );
        for id in ["", "a/b", "with space", &"x".repeat(65)] {
            assert!(PlanTaskId::try_from(id.to_owned()).is_err());
        }
    }
}
