//! Plan-canvas tools, available only to the planning agent. A complete first
//! draft is written atomically; granular tools handle later corrections.

use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;

use crate::episode::EpisodeAction;
use crate::plan::{
    Finding, InsertPosition, PlanDoc, PlanPhase, PlanTask, PlanTaskConfiguration, SectionPatch,
    Severity, SharedPlanStore,
};
use crate::storage::Storage;
use crate::tool::schema::{
    array_property, closed_object, integer_property, parse_args, string_enum_property,
    string_property,
};
use crate::tool::{SharedActiveSessionId, Tool, ToolOutput};

macro_rules! plan_tool {
    (
        $tool:ident,
        $args:ty,
        name: $name:literal,
        description: $description:expr,
        schema: $schema:expr,
        execute: |$store:ident, $parsed:ident| $body:block
    ) => {
        pub struct $tool {
            store: SharedPlanStore,
        }

        impl $tool {
            pub fn new(store: SharedPlanStore) -> Self {
                Self { store }
            }
        }

        #[async_trait]
        impl Tool for $tool {
            fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
                crate::tool::ToolEffectPolicy::LocalState
            }

            fn name(&self) -> &str {
                $name
            }

            fn description(&self) -> &str {
                $description
            }

            fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
                crate::tool::ParallelPolicy::Serialized
            }

            fn parameters_schema(&self) -> serde_json::Value {
                $schema
            }

            async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
                let $parsed: $args = parse_args($name, args)?;
                let $store = &self.store;
                $body
            }
        }
    };
}

#[cfg(test)]
#[derive(Deserialize)]
struct SetTitleArgs {
    title: String,
}

#[cfg(test)]
#[derive(Deserialize)]
struct SetSectionArgs {
    heading: String,
    body: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PatchSectionOperationArg {
    Replace,
    Append,
    Prepend,
    ReplaceText,
    Remove,
    Move,
}

#[derive(Deserialize)]
struct PatchSectionArgs {
    heading: String,
    operation: PatchSectionOperationArg,
    text: Option<String>,
    old_text: Option<String>,
    new_text: Option<String>,
    position: Option<InsertPositionArg>,
    target: Option<String>,
}

/// A validated `plan_patch_section` request.
enum SectionEdit {
    Patch(SectionPatch),
    Remove,
    Move {
        position: InsertPosition,
        target: Option<String>,
    },
}

impl PatchSectionArgs {
    /// Normalize the flat wire fields into a typed [`SectionEdit`], validating
    /// that the operands required by the chosen operation are present. This is
    /// the single boundary where illegal field combinations are rejected, so
    /// everything downstream works with a value that cannot be malformed.
    fn into_heading_and_edit(self) -> Result<(String, SectionEdit)> {
        let PatchSectionArgs {
            heading,
            operation,
            text,
            old_text,
            new_text,
            position,
            target,
        } = self;
        let edit = match operation {
            PatchSectionOperationArg::Replace => {
                SectionEdit::Patch(SectionPatch::Replace(require_operand(text, "text")?))
            }
            PatchSectionOperationArg::Append => {
                SectionEdit::Patch(SectionPatch::Append(require_operand(text, "text")?))
            }
            PatchSectionOperationArg::Prepend => {
                SectionEdit::Patch(SectionPatch::Prepend(require_operand(text, "text")?))
            }
            PatchSectionOperationArg::ReplaceText => {
                SectionEdit::Patch(SectionPatch::ReplaceText {
                    old: require_operand(old_text, "old_text")?,
                    new: new_text.unwrap_or_default(),
                })
            }
            PatchSectionOperationArg::Remove => SectionEdit::Remove,
            PatchSectionOperationArg::Move => SectionEdit::Move {
                position: position
                    .ok_or_else(|| anyhow::anyhow!("move requires position"))?
                    .into(),
                target,
            },
        };
        Ok((heading, edit))
    }
}

/// Trims a flat operand and rejects it when blank, mirroring the per-operation
/// required-field rules the patch wire schema cannot express on its own.
fn require_operand(value: Option<String>, field: &str) -> Result<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{field} must not be empty"))
}

#[cfg(test)]
#[derive(Deserialize)]
struct AddTaskArgs {
    text: String,
    /// When set, the task is appended to this phase's checklist instead of the
    /// flat top-level list. The phase must already exist.
    #[serde(default)]
    phase: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum InsertPositionArg {
    Start,
    End,
    Before,
    After,
}

impl From<InsertPositionArg> for InsertPosition {
    fn from(value: InsertPositionArg) -> Self {
        match value {
            InsertPositionArg::Start => Self::Start,
            InsertPositionArg::End => Self::End,
            InsertPositionArg::Before => Self::Before,
            InsertPositionArg::After => Self::After,
        }
    }
}

#[cfg(test)]
#[derive(Deserialize)]
struct AddPhaseArgs {
    name: String,
    #[serde(default)]
    tasks: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct DraftSectionArgs {
    heading: String,
    body: String,
}

#[derive(Deserialize)]
struct DraftPhaseArgs {
    name: String,
    tasks: Vec<DraftTaskArgs>,
}

enum DraftTaskArgs {
    Label(String),
    Detailed(PlanTask),
}

impl<'de> Deserialize<'de> for DraftTaskArgs {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(text) => Ok(Self::Label(text)),
            serde_json::Value::Object(_) => serde_json::from_value(value)
                .map(Self::Detailed)
                .map_err(serde::de::Error::custom),
            _ => Err(serde::de::Error::custom(
                "a task must be a label or a structured task object",
            )),
        }
    }
}

impl DraftTaskArgs {
    fn into_tasks(tasks: Vec<Self>) -> Result<Vec<PlanTask>> {
        let mut output: Vec<PlanTask> = Vec::new();
        for task in tasks {
            let task = match task {
                Self::Label(text) => {
                    if output.iter().any(|task| task.text == text.trim()) {
                        continue;
                    }
                    PlanTask::new(text.trim())
                }
                Self::Detailed(mut task) => {
                    anyhow::ensure!(task.id.is_some(), "structured tasks require a stable id");
                    task.text = task.text.trim().to_owned();
                    task
                }
            };
            anyhow::ensure!(!task.text.is_empty(), "task text must not be empty");
            output.push(task);
        }
        Ok(output)
    }
}

fn draft_task_schema() -> serde_json::Value {
    serde_json::json!({"anyOf":[string_property("Short verb-first action label"),closed_object([
        ("id", string_property("Stable unique task id: 1–64 ASCII letters, digits, hyphens or underscores")),
        ("text", string_property("Short verb-first action label")),
        ("status", string_enum_property("Task state", &["todo","in_progress","done"])),
        ("folder", string_property("Another repository opened with /add-dir. Omit for this project.")),
        ("files", array_property("Files this task touches (descriptive, not access grants)",string_property("File path"))),
        ("depends_on",array_property("IDs of prerequisite tasks in this plan",string_property("Task id")))
    ], &["id","text"])]})
}

#[derive(Deserialize)]
struct ReplaceDraftArgs {
    title: String,
    #[serde(default, rename = "episode_action")]
    _episode_action: EpisodeAction,
    #[serde(default)]
    sections: Vec<DraftSectionArgs>,
    #[serde(default)]
    tasks: Vec<DraftTaskArgs>,
    #[serde(default)]
    phases: Vec<DraftPhaseArgs>,
    #[serde(default)]
    questions: Vec<String>,
}

const IMPLEMENTATION_DETAILS_HEADING: &str = "Implementation details";

impl ReplaceDraftArgs {
    fn into_plan(self) -> Result<PlanDoc> {
        let ReplaceDraftArgs {
            title,
            _episode_action: _,
            sections,
            tasks,
            phases,
            questions,
        } = self;
        if title.trim().chars().count() > 80 {
            anyhow::bail!("title must be 80 characters or fewer");
        }
        if !tasks.is_empty() && !phases.is_empty() {
            anyhow::bail!("a plan must use either flat tasks or phases, not both");
        }
        if tasks.is_empty() && phases.is_empty() {
            anyhow::bail!("a plan must include at least one task or phase");
        }
        if !questions.is_empty() {
            anyhow::bail!(
                "plans cannot contain open questions; ask the user with the question tool first"
            );
        }
        let mut plan = PlanDoc::default();
        {
            let mut editor = plan.edit();
            editor.set_title_checked(&title)?;
            for section in sections {
                editor.set_section_checked(&section.heading, &section.body)?;
            }
        }
        plan.tasks = DraftTaskArgs::into_tasks(tasks)?;
        for phase in phases {
            let name = phase.name.trim();
            anyhow::ensure!(!name.is_empty(), "phase name must not be empty");
            anyhow::ensure!(
                !plan
                    .phases
                    .iter()
                    .any(|p| p.name.eq_ignore_ascii_case(name)),
                "a phase named '{name}' already exists"
            );
            plan.phases.push(PlanPhase {
                name: name.into(),
                tasks: DraftTaskArgs::into_tasks(phase.tasks)?,
            });
        }
        plan.validate_task_graph()?;
        let has_implementation_details = plan.sections.iter().any(|section| {
            section
                .heading
                .eq_ignore_ascii_case(IMPLEMENTATION_DETAILS_HEADING)
                && !section.body.trim().is_empty()
        });
        if !has_implementation_details {
            anyhow::bail!(
                "a plan must include a non-empty '{IMPLEMENTATION_DETAILS_HEADING}' section"
            );
        }
        Ok(plan)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaskOperationArg {
    Inspect,
    Configure,
    Insert,
    Update,
    Remove,
    Check,
    Uncheck,
    RemovePhase,
    MovePhase,
}

#[derive(Deserialize)]
struct TasksArgs {
    operation: TaskOperationArg,
    text: Option<String>,
    target: Option<String>,
    position: Option<InsertPositionArg>,
    phase: Option<String>,
    #[serde(flatten)]
    configuration: PlanTaskConfiguration,
}

/// Trims an optional selector and drops it when blank.
fn non_blank(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

impl TasksArgs {
    /// Apply one task or phase operation, validating its required fields.
    fn apply(self, doc: &mut PlanDoc) -> Result<String> {
        let TasksArgs {
            operation,
            text,
            target,
            position,
            phase,
            configuration,
        } = self;
        let phase = non_blank(phase);
        match operation {
            TaskOperationArg::Inspect => serde_json::to_string(&doc.all_tasks().map(|task| serde_json::json!({"id":task.id,"text":task.text,"status":task.status,"folder":task.folder,"files":task.files,"depends_on":task.depends_on})).collect::<Vec<_>>()).map_err(Into::into),
            TaskOperationArg::Configure => doc.edit().configure_task(&require_operand(target, "target")?, configuration),
            TaskOperationArg::Insert => {
                let text = require_operand(text, "text")?;
                let position = position.map_or(InsertPosition::End, Into::into);
                match phase {
                    None if doc.is_phased() => anyhow::bail!("insert requires phase for a phased plan"),
                    Some(phase) => {
                        doc.edit()
                            .insert_task_to_phase(&phase, &text, position, target.as_deref())
                    }
                    None => doc.edit().insert_task(&text, position, target.as_deref()),
                }
            }
            TaskOperationArg::Update => {
                let target = require_operand(target, "target")?;
                let text = require_operand(text, "text")?;
                doc.edit().update_task(&target, &text)
            }
            TaskOperationArg::Remove => {
                let target = require_operand(target, "target")?;
                doc.edit().remove_task(&target)
            }
            TaskOperationArg::Check => {
                let target = require_operand(target, "target")?;
                match doc.edit().check_task(&target) {
                    Some(text) => Ok(format!("Checked off: {text}")),
                    None => anyhow::bail!("No unchecked task matching '{target}' found."),
                }
            }
            TaskOperationArg::Uncheck => {
                let target = require_operand(target, "target")?;
                match doc.edit().uncheck_task(&target) {
                    Some(text) => Ok(format!("Unchecked: {text}")),
                    None => anyhow::bail!("No checked task matching '{target}' found."),
                }
            }
            TaskOperationArg::RemovePhase => {
                let phase = phase.ok_or_else(|| anyhow::anyhow!("remove_phase requires phase"))?;
                if doc.edit().remove_phase(&phase) {
                    Ok(format!("Plan phase '{phase}' removed."))
                } else {
                    anyhow::bail!("No plan phase named '{phase}' found.")
                }
            }
            TaskOperationArg::MovePhase => {
                let phase = phase.ok_or_else(|| anyhow::anyhow!("move_phase requires phase"))?;
                let position =
                    position.ok_or_else(|| anyhow::anyhow!("move_phase requires position"))?;
                doc.edit()
                    .move_phase(&phase, position.into(), target.as_deref())
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FindingOperationArg {
    Add,
    Associate,
    Resolve,
}

#[derive(Deserialize)]
struct FindingsArgs {
    operation: FindingOperationArg,
    severity: Option<String>,
    issue: Option<String>,
    required_fix: Option<String>,
    file: Option<String>,
    line: Option<u32>,
    acceptance_tests: Option<Vec<String>>,
    source_ids: Option<Vec<String>>,
    task: Option<String>,
    finding: Option<String>,
}

impl FindingsArgs {
    /// Apply one finding operation, validating its required fields.
    fn apply(self, doc: &mut PlanDoc) -> Result<String> {
        let FindingsArgs {
            operation,
            severity,
            issue,
            required_fix,
            file,
            line,
            acceptance_tests,
            source_ids,
            task,
            finding,
        } = self;
        match operation {
            FindingOperationArg::Add => {
                let severity_text = require_operand(severity, "severity")?;
                let severity = Severity::from_db_str(&severity_text).ok_or_else(|| {
                    anyhow::anyhow!(
                        "invalid severity {severity_text:?}; expected one of blocker|major|minor|nit"
                    )
                })?;
                let finding = Finding {
                    severity,
                    file: non_blank(file),
                    line,
                    issue: require_operand(issue, "issue")?,
                    required_fix: require_operand(required_fix, "required_fix")?,
                    acceptance_tests: acceptance_tests.unwrap_or_default(),
                    source_ids: source_ids.unwrap_or_default(),
                    task: non_blank(task),
                    resolved: false,
                };
                doc.edit().add_finding_checked(finding)?;
                let open = doc.findings.iter().filter(|f| !f.resolved).count();
                Ok(format!("Finding recorded ({open} open)."))
            }
            FindingOperationArg::Associate => {
                let finding = require_operand(finding, "finding")?;
                let task = require_operand(task, "task")?;
                doc.edit().associate_finding(&finding, &task)
            }
            FindingOperationArg::Resolve => {
                let finding = require_operand(finding, "finding")?;
                doc.edit().resolve_finding(&finding)
            }
        }
    }
}

/// Update the plan canvas title and mirror it to the active session so the
/// TUI header and session pickers stay in sync with the plan the user is
/// reviewing. The session update is a no-op when no persisted session is
/// active (e.g., during unit tests or eval), since the plan itself is what
/// matters there.
#[cfg(test)]
pub struct PlanSetTitleTool {
    store: SharedPlanStore,
    storage: Storage,
    active_session_id: SharedActiveSessionId,
}

#[derive(Clone, Copy)]
enum DraftSchema {
    Standard,
    Batch,
}

/// One specific replacement must still be on the canvas when the coordinator
/// offers review. Reading this token cannot approve or launch any task.
#[derive(Debug)]
pub(crate) struct DraftReview {
    store: SharedPlanStore,
    expected_revision: u64,
}

impl DraftReview {
    /// Check only after a successful write, and again after any finalization
    /// waits. Leave contended canvases and implicit phase ordering to the planner.
    pub(crate) fn ready_tasks(&self) -> Option<usize> {
        let plan = self.store.try_lock().ok()?;
        if plan.revision != self.expected_revision
            || !plan.questions.is_empty()
            || plan.findings.iter().any(|finding| !finding.resolved)
            || (!plan.tasks.is_empty() && !plan.phases.is_empty())
            || plan.all_tasks().any(|task| {
                // Only the launcher can resolve aliases of an opened repository.
                task.status != crate::plan::PlanTaskStatus::Todo
                    || task.folder.is_some()
                    || task.files.is_empty()
            })
        {
            return None;
        }
        let count = plan.validate_parallel_tasks().ok()?;
        // A later phase normally waits for the preceding one. Only offer
        // review when every such edge is explicit in the validated graph.
        for pair in plan.phases.windows(2) {
            let before = &pair[0].tasks;
            let after = &pair[1].tasks;
            if before.is_empty() || after.is_empty() {
                return None;
            }
            for task in before {
                let id = task.id.as_ref()?;
                if after.iter().any(|next| !next.depends_on.contains(id)) {
                    return None;
                }
            }
        }
        // A task scope can name a directory or a glob. Keep the shortcut
        // lexical and conservative, without inspecting anything on disk.
        let mut files = Vec::new();
        for (owner, file) in plan.parallel_paths_for_review() {
            if file.contains(['*', '?', '[', '\\', ':']) || file.chars().any(char::is_control) {
                return None;
            }
            let name = file.trim().trim_start_matches("./");
            let path = std::path::Path::new(name);
            if path.file_name().is_none() || !crate::tool::is_safe_relative_path(path) {
                return None;
            }
            // Case alone cannot establish that two paths are independent.
            files.push((std::path::PathBuf::from(name.to_lowercase()), owner));
        }
        // Component order keeps each subtree together. Check its broadest
        // scope against every descendant, even after a same-owner alias.
        files.sort_unstable_by(|a, b| Iterator::cmp(a.0.components(), b.0.components()));
        let mut files = files.into_iter().peekable();
        while let Some((root, owner)) = files.next() {
            while let Some((_, other)) = files.next_if(|(path, _)| path.starts_with(&root)) {
                if other != owner {
                    return None;
                }
            }
        }
        Some(count)
    }
}

/// Atomically replace the editable plan draft while preserving review findings.
#[derive(Clone)]
pub struct PlanReplaceDraftTool {
    schema: DraftSchema,
    store: SharedPlanStore,
    storage: Storage,
    active_session_id: SharedActiveSessionId,
}

impl PlanReplaceDraftTool {
    pub fn new(
        store: SharedPlanStore,
        storage: Storage,
        active_session_id: SharedActiveSessionId,
    ) -> Self {
        Self {
            schema: DraftSchema::Standard,
            store,
            storage,
            active_session_id,
        }
    }

    pub(super) fn begin_review(&self) -> Option<DraftReview> {
        let plan = self.store.try_lock().ok()?;
        if !plan.questions.is_empty() || plan.findings.iter().any(|finding| !finding.resolved) {
            return None;
        }
        // Canvas edits saturate. At the maximum a subsequent edit could
        // otherwise pass as the same replacement.
        let expected_revision = plan.revision.checked_add(1)?;
        (expected_revision < u64::MAX).then(|| DraftReview {
            store: self.store.clone(),
            expected_revision,
        })
    }
}

#[async_trait]
impl Tool for PlanReplaceDraftTool {
    fn batch_draft_schema(&self) -> Option<std::sync::Arc<Self>> {
        Some(std::sync::Arc::new(Self {
            schema: DraftSchema::Batch,
            ..self.clone()
        }))
    }

    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::LocalState
    }

    fn name(&self) -> &str {
        "plan_replace_draft"
    }

    fn description(&self) -> &str {
        if matches!(self.schema, DraftSchema::Batch) {
            // The fields already describe the mandatory handoff and topic choice.
            return "Replace the complete plan atomically with flat tasks or phases. Omit empty \
                    collections. Keeps review findings. Use granular plan tools only for later edits.";
        }
        "Write a complete plan draft atomically in one call: title, ordered sections including \
         a non-empty `Implementation details` handoff section, and \
         either flat tasks or phases. Use this for the initial canvas and \
         wholesale restructuring; it preserves structured review findings. Empty collection \
         fields may be omitted. Declare whether the plan starts a distinct user topic; \
         corrections and restructuring of the current request are same_topic. Use granular plan \
         tools only for later corrections."
    }

    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    fn parameters_schema(&self) -> serde_json::Value {
        let mut schema = closed_object(
            [
                (
                    "title",
                    string_property("Short plan title, at most 80 characters"),
                ),
                (
                    "episode_action",
                    string_enum_property(
                        "new_topic for a distinct user goal; same_topic when refining the current request",
                        EpisodeAction::WIRE_VALUES,
                    ),
                ),
                (
                    "sections",
                    array_property(
                        "Ordered concise plan sections; must include a non-empty `Implementation details` section for the coding-agent handoff",
                        closed_object(
                            [
                                ("heading", string_property("Section heading")),
                                ("body", string_property("Concise markdown section body")),
                            ],
                            &["heading", "body"],
                        ),
                    ),
                ),
                (
                    "tasks",
                    array_property(
                        "Ordered flat implementation tasks; use [] when phases are present",
                        draft_task_schema(),
                    ),
                ),
                (
                    "phases",
                    array_property(
                        "Ordered execution phases; use [] for a flat plan",
                        closed_object(
                            [
                                ("name", string_property("Short phase name")),
                                (
                                    "tasks",
                                    array_property(
                                        "Ordered tasks owned by this phase",
                                        draft_task_schema(),
                                    ),
                                ),
                            ],
                            &["name", "tasks"],
                        ),
                    ),
                ),
            ],
            &["title", "episode_action", "sections"],
        );
        if matches!(self.schema, DraftSchema::Batch) {
            // Keep every constraint inline for all providers. Flat tasks
            // already describe both accepted forms and every field.
            fn omit_repeated_help(schema: &mut serde_json::Value) {
                use serde_json::Value;
                match schema {
                    Value::Object(map) => {
                        if map.get("description").is_some_and(Value::is_string) {
                            map.remove("description");
                        }
                        map.values_mut().for_each(omit_repeated_help);
                    }
                    Value::Array(values) => values.iter_mut().for_each(omit_repeated_help),
                    _ => {}
                }
            }

            let phase = &mut schema["properties"]["phases"]["items"]["properties"]["tasks"];
            phase["description"] = "Ordered tasks for this phase. Same rules as flat tasks.".into();
            omit_repeated_help(&mut phase["items"]);
            schema["properties"]["request_review"] = crate::tool::schema::boolean_property(
                "For a complete parallel split, call alone with request_review=true and no prose. Bonsai asks for review. Only the user can start workers.",
            );
        }
        schema
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        let replacement: ReplaceDraftArgs = parse_args(self.name(), args)?;
        let mut replacement = replacement.into_plan()?;
        let section_count = replacement.sections.len();
        let phase_count = replacement.phases.len();
        let task_count = replacement.tasks.len()
            + replacement
                .phases
                .iter()
                .map(|phase| phase.tasks.len())
                .sum::<usize>();
        let question_count = replacement.questions.len();
        let title = replacement.title.clone();
        {
            let mut plan = self.store.lock().await;
            let findings = std::mem::take(&mut plan.findings);
            replacement.findings = findings;
            replacement.revision = plan.revision.saturating_add(1);
            *plan = replacement;
        }
        if let Some(session_id) = *self.active_session_id.lock().await {
            self.storage.set_session_summary(session_id, &title).await?;
        }
        Ok(ToolOutput::Text(format!(
            "Plan draft replaced: {section_count} sections, {task_count} tasks, {phase_count} phases, {question_count} questions."
        )))
    }
}

#[cfg(test)]
impl PlanSetTitleTool {
    pub fn new(
        store: SharedPlanStore,
        storage: Storage,
        active_session_id: SharedActiveSessionId,
    ) -> Self {
        Self {
            store,
            storage,
            active_session_id,
        }
    }
}

#[cfg(test)]
#[async_trait]
impl Tool for PlanSetTitleTool {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::LocalState
    }

    fn name(&self) -> &str {
        "plan_set_title"
    }

    fn description(&self) -> &str {
        "Set the title of the plan canvas the user is reviewing. The session \
         title is mirrored to match, so the conversation header and session \
         pickers stay in sync with the plan."
    }

    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    fn parameters_schema(&self) -> serde_json::Value {
        closed_object([("title", string_property("Short plan title"))], &["title"])
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        let args: SetTitleArgs = parse_args("plan_set_title", args)?;
        // Both checks upfront: the empty-title invariant is centralized in
        // `set_title_checked`; the 80-char cap mirrors `set_session_title` so
        // the mirrored session summary can't carry more than the column we
        // share with that tool.
        let trimmed = args.title.trim();
        if trimmed.chars().count() > 80 {
            anyhow::bail!("title must be 80 characters or fewer");
        }
        let title = {
            let mut doc = self.store.lock().await;
            doc.edit().set_title_checked(trimmed)?;
            doc.title.clone()
        };
        // Mirror to the active session. No-op without one — the plan update
        // already succeeded and we don't want to fail the tool just because
        // there's no persisted session (tests, eval, headless replays).
        if let Some(session_id) = *self.active_session_id.lock().await {
            self.storage.set_session_summary(session_id, &title).await?;
        }
        Ok(ToolOutput::Text(format!("Plan title set to: {title}")))
    }
}

#[cfg(test)]
plan_tool!(
    PlanSetSectionTool,
    SetSectionArgs,
    name: "plan_set_section",
    description: "Create or replace a section of the plan. The body is markdown — keep it \
         brief: the intended change plus any file or decision the coding agent could not \
         infer. Sections keep their order; writing an existing heading replaces that \
         section's body.",
    schema: closed_object(
        [
            (
                "heading",
                string_property("Section heading, e.g. 'Approach'"),
            ),
            (
                "body",
                string_property(
                    "Concise markdown: the intended change and the one or two load-bearing files/functions or decisions. Omit narration, edge-case dumps, and validation commands unless non-obvious",
                ),
            ),
        ],
        &["heading", "body"],
    ),
    execute: |store, args| {
        let mut doc = store.lock().await;
        doc.edit()
            .set_section_checked(&args.heading, &args.body)?;
        Ok(ToolOutput::Text(format!(
            "Plan section '{}' updated ({} sections total).",
            args.heading.trim(),
            doc.sections.len()
        )))
    }
);

plan_tool!(
    PlanPatchSectionTool,
    PatchSectionArgs,
    name: "plan_patch_section",
    description: "Edit one plan section by heading (matched case-insensitively). Operations: \
         replace, append, prepend (require text); replace_text (requires old_text, accepts \
         new_text); remove; move (requires position: start|end|before|after, plus target \
         heading for before/after). Use plan_replace_draft for wholesale rewrites.",
    schema: closed_object(
        [
            ("heading", string_property("Section heading to edit")),
            (
                "operation",
                string_enum_property(
                    "Section operation to apply",
                    &["replace", "append", "prepend", "replace_text", "remove", "move"],
                ),
            ),
            (
                "text",
                string_property("Markdown context for replace, append, or prepend"),
            ),
            (
                "old_text",
                string_property("Existing text to replace for replace_text"),
            ),
            (
                "new_text",
                string_property("Replacement text for replace_text"),
            ),
            (
                "position",
                string_enum_property(
                    "Where to move the section (move only)",
                    &["start", "end", "before", "after"],
                ),
            ),
            (
                "target",
                string_property("Section heading to move before/after (move only)"),
            ),
        ],
        &["heading", "operation"],
    ),
    execute: |store, args| {
        let (heading, edit) = args.into_heading_and_edit()?;
        let mut doc = store.lock().await;
        let message = match edit {
            SectionEdit::Patch(patch) => doc.edit().patch_section(&heading, patch)?,
            SectionEdit::Remove => {
                if doc.edit().remove_section(&heading) {
                    format!("Plan section '{}' removed.", heading.trim())
                } else {
                    anyhow::bail!("No plan section named '{}' found.", heading.trim())
                }
            }
            SectionEdit::Move { position, target } => {
                doc.edit().move_section(&heading, position, target.as_deref())?
            }
        };
        Ok(ToolOutput::Text(message))
    }
);

plan_tool!(
    PlanTasksTool,
    TasksArgs,
    name: "plan_tasks",
    description: "Edit the plan's task checklist and phases after the initial draft. Keep task \
         text a short verb-first todo label; detailed context lives in sections. Operations: \
         insert (text; position start|end|before|after, default end; target task for \
         before/after; phase to insert into that phase's checklist); update (target, text; \
         keeps done state); remove, check, uncheck (target); remove_phase (phase, removes its \
         tasks); move_phase (phase, position, target phase for before/after). A target \
         matches the first task whose text contains it. inspect lists IDs/status/files/edges. \
         configure (target: unique id or label; id to assign a legacy task; status, files, \
         depends_on) changes metadata, validating dependencies and rejecting cycles. IDs stay \
         fixed on rename/reorder; deleting a task removes incoming references.",
    schema: closed_object(
        [
            (
                "operation",
                string_enum_property(
                    "Task or phase operation to apply",
                    &[
                        "inspect",
                        "configure",
                        "insert",
                        "update",
                        "remove",
                        "check",
                        "uncheck",
                        "remove_phase",
                        "move_phase",
                    ],
                ),
            ),
            (
                "text",
                string_property(
                    "Task label for insert/update, anchored to its file or function when one exists",
                ),
            ),
            (
                "target",
                string_property(
                    "Existing task text to match (update/remove/check/uncheck, insert before/after) or phase name (move_phase before/after)",
                ),
            ),
            (
                "position",
                string_enum_property(
                    "Placement for insert and move_phase",
                    &["start", "end", "before", "after"],
                ),
            ),
            (
                "phase",
                string_property(
                    "Phase name, required for insert in a phased plan and for remove_phase/move_phase",
                ),
            ),
            ("id", string_property("Stable task id to assign; existing IDs cannot change")),
            ("status", string_enum_property("Task state for configure", &["todo","in_progress","done"])),
            ("folder", string_property("Opened repository for this task, empty for this project")),
            ("files", array_property("Replace descriptive file scope; [] clears",string_property("File path"))),
            ("depends_on",array_property("Replace prerequisite task IDs; [] clears",string_property("Existing task id"))),
        ],
        &["operation"],
    ),
    execute: |store, args| {
        let mut doc = store.lock().await;
        Ok(ToolOutput::Text(args.apply(&mut doc)?))
    }
);

plan_tool!(
    PlanFindingsTool,
    FindingsArgs,
    name: "plan_findings",
    description: "Record and track review findings as structured plan data, so they survive the \
         handoff to implementation and cannot be silently dropped; prefer this over only \
         describing an issue in prose. Operations: add (severity, issue, required_fix; \
         optional file, line, acceptance_tests, source_ids, task); associate (finding, task: \
         link a finding to the plan task that addresses it); resolve (finding: mark it \
         addressed; findings are kept, never deleted). `finding` matches the issue text or \
         unique ordered keywords.",
    schema: closed_object(
        [
            (
                "operation",
                string_enum_property("Finding operation to apply", &["add", "associate", "resolve"]),
            ),
            (
                "severity",
                string_enum_property(
                    "Finding severity, most-to-least urgent (add)",
                    &["blocker", "major", "minor", "nit"],
                ),
            ),
            (
                "issue",
                string_property("What is wrong — the problem and supporting evidence (add)"),
            ),
            (
                "required_fix",
                string_property("The concrete change required to address the finding (add)"),
            ),
            ("file", string_property("Path of the file the finding refers to (add)")),
            ("line", integer_property("Line number within `file` (add)")),
            (
                "acceptance_tests",
                array_property(
                    "How to confirm the finding is fixed (add)",
                    string_property("An acceptance check"),
                ),
            ),
            (
                "source_ids",
                array_property(
                    "Source tool-call or transcript ids that evidence this finding (add)",
                    string_property("A source id"),
                ),
            ),
            (
                "task",
                string_property("Text of the plan task that addresses the finding (add, associate)"),
            ),
            (
                "finding",
                string_property(
                    "Text or ordered keywords matching an existing finding's issue (associate, resolve)",
                ),
            ),
        ],
        &["operation"],
    ),
    execute: |store, args| {
        let mut doc = store.lock().await;
        Ok(ToolOutput::Text(args.apply(&mut doc)?))
    }
);

#[cfg(test)]
plan_tool!(
    PlanAddTaskTool,
    AddTaskArgs,
    name: "plan_add_task",
    description: "Append a short implementation todo label to the plan's task checklist. \
         Put detailed context in plan sections, not in the task text. Pass `phase` to add \
         the task to a specific phase (created with plan_add_phase) instead of the flat list.",
    schema: closed_object(
        [
            (
                "text",
                string_property(
                    "Short verb-first action label for the implementation todo, anchored to its file or function when one exists; rationale, edge cases, and validation details live in section bodies",
                ),
            ),
            (
                "phase",
                string_property(
                    "Optional phase name to append this task under; omit for a flat top-level task",
                ),
            ),
        ],
        &["text"],
    ),
    execute: |store, args| {
        let mut doc = store.lock().await;
        match args.phase.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(phase) => {
                let message = doc.edit().insert_task_to_phase(
                    phase,
                    &args.text,
                    InsertPosition::End,
                    None,
                )?;
                Ok(ToolOutput::Text(message))
            }
            None => {
                doc.edit().add_task_checked(&args.text)?;
                Ok(ToolOutput::Text(format!(
                    "Task added ({} tasks total).",
                    doc.tasks.len()
                )))
            }
        }
    }
);

#[cfg(test)]
plan_tool!(
    PlanAddPhaseTool,
    AddPhaseArgs,
    name: "plan_add_phase",
    description: "Add an execution phase to the plan. Use phases only for genuinely multi-stage \
         work: the implement flow runs phases one at a time and auto-advances on success, so each \
         phase's tasks must be independently runnable and ordered. Pass `tasks` to create the \
         phase and its checklist in one call; use plan_add_task with `phase` later only for \
         incremental additions. Simple fixes need no phases — keep one flat task list.",
    schema: closed_object(
        [
            (
                "name",
                string_property("Short phase name, e.g. 'Phase 1: storage' or 'Wire up handoff'"),
            ),
            (
                "tasks",
                array_property(
                    "Optional ordered checklist to create under this phase in the same call",
                    string_property(
                        "Short action label for one phase todo; put detailed context in sections",
                    ),
                ),
            ),
        ],
        &["name"],
    ),
    execute: |store, args| {
        let mut doc = store.lock().await;
        let tasks = args.tasks.unwrap_or_default();
        let task_count = doc
            .edit()
            .add_phase_with_tasks_checked(&args.name, &tasks)?;
        Ok(ToolOutput::Text(format!(
            "Phase added ({} phases total, {task_count} tasks).",
            doc.phases.len(),
        )))
    }
);

/// Restore only the help shared with flat tasks, so both registry tests can
/// still compare every advertised parameter with the original tool.
#[cfg(test)]
pub(super) fn restore_phase_task_help(batch: &mut serde_json::Value, full: &serde_json::Value) {
    let path = "/properties/phases/items/properties/tasks";
    let regular = full.pointer(path).unwrap();
    assert_eq!(regular["items"], full["properties"]["tasks"]["items"]);
    let mut expected = regular.clone();
    expected["description"] = "Ordered tasks for this phase. Same rules as flat tasks.".into();
    let choices = expected["items"]["anyOf"].as_array_mut().unwrap();
    choices[0].as_object_mut().unwrap().remove("description");
    for field in choices[1]["properties"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        field.as_object_mut().unwrap().remove("description");
        if let Some(item) = field.get_mut("items") {
            item.as_object_mut().unwrap().remove("description");
        }
    }
    let phase = batch.pointer_mut(path).unwrap();
    assert_eq!(*phase, expected);
    *phase = regular.clone();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::Mutex;

    use super::*;
    use crate::plan::PlanDoc;

    fn store() -> SharedPlanStore {
        Arc::new(Mutex::new(PlanDoc::default()))
    }

    /// Build a `PlanSetTitleTool` with an idle (no-active-session) handle.
    /// Tests that don't care about the session-title side effect can pass the
    /// returned tool straight to `.execute(...)`.
    async fn plan_title_tool(store: SharedPlanStore) -> PlanSetTitleTool {
        let temp = tempfile::TempDir::new().unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let active_session_id: SharedActiveSessionId = Arc::new(Mutex::new(None));
        PlanSetTitleTool::new(store, storage, active_session_id)
    }

    async fn plan_replace_tool(store: SharedPlanStore) -> PlanReplaceDraftTool {
        let temp = tempfile::TempDir::new().unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let active_session_id: SharedActiveSessionId = Arc::new(Mutex::new(None));
        PlanReplaceDraftTool::new(store, storage, active_session_id)
    }

    #[tokio::test]
    async fn set_section_and_title_update_store() {
        let store = store();
        plan_title_tool(store.clone())
            .await
            .execute(serde_json::json!({"title": "Feature"}))
            .await
            .unwrap();
        PlanSetSectionTool::new(store.clone())
            .execute(serde_json::json!({"heading": "Goal", "body": "Ship it"}))
            .await
            .unwrap();

        let doc = store.lock().await;
        assert_eq!(doc.title, "Feature");
        assert_eq!(doc.sections.len(), 1);
    }

    #[tokio::test]
    async fn task_graph_draft_configure_and_inspect_preserve_identity_and_reject_cycles() {
        let store = store();
        let replace = plan_replace_tool(store.clone()).await;
        replace.execute(serde_json::json!({"title":"Parser", "episode_action":"same_topic", "sections":[{"heading":"Implementation details","body":"Use src/parser.rs"}],"tasks":[
            {"id":"dto","text":"Build parser","files":["src/parser.rs"],"status":"in_progress"},
            {"id":"test","text":"Test parser","depends_on":["dto"]}
        ]})).await.unwrap();
        let tasks = PlanTasksTool::new(store.clone());
        let before = store.lock().await.clone();
        assert_eq!(
            before.tasks[0].status,
            crate::plan::PlanTaskStatus::InProgress
        );
        let inspected = tasks
            .execute(serde_json::json!({"operation":"inspect"}))
            .await
            .unwrap();
        let ToolOutput::Text(inspected) = inspected else {
            panic!("expected task inspection text")
        };
        assert!(inspected.contains("dto"));
        assert_eq!(*store.lock().await, before, "inspection is not a revision");
        let error = tasks
            .execute(
                serde_json::json!({"operation":"configure","target":"dto","depends_on":["test"]}),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cycle"));
        assert_eq!(*store.lock().await, before);
        tasks.execute(serde_json::json!({"operation":"configure","target":"dto","status":"done","files":["src/wire.rs"]})).await.unwrap();
        let changed = store.lock().await.clone();
        assert_eq!(changed.revision, before.revision + 1);
        assert!(changed.tasks[0].is_done());
        assert_eq!(changed.tasks[0].files, ["src/wire.rs"]);
        assert_eq!(changed.tasks[1].depends_on[0].as_str(), "dto");
    }

    #[tokio::test]
    async fn replace_draft_updates_core_atomically_and_preserves_findings() {
        let store = store();
        store
            .lock()
            .await
            .edit()
            .add_finding_checked(Finding {
                severity: Severity::Major,
                file: Some("src/main.rs".to_string()),
                line: Some(7),
                issue: "old issue".to_string(),
                required_fix: "fix it".to_string(),
                acceptance_tests: Vec::new(),
                source_ids: Vec::new(),
                task: None,
                resolved: false,
            })
            .unwrap();
        let tool = plan_replace_tool(store.clone()).await;
        assert!(tool.begin_review().is_none(), "unresolved finding");
        tool.execute(serde_json::json!({
            "title": "Fast plan",
            "episode_action": "new_topic",
            "sections": [{
                "heading": "Implementation details",
                "body": "Change the existing execution path once."
            }],
            "tasks": ["Implement change", "Run tests"],
            "phases": [],
            "questions": []
        }))
        .await
        .unwrap();

        let before_invalid = store.lock().await.clone();
        let invalid = tool
            .execute(serde_json::json!({
                "title": "Invalid",
                "sections": [],
                "tasks": ["Flat task"],
                "phases": [{"name": "Phase", "tasks": ["Phase task"]}],
                "questions": []
            }))
            .await;
        assert!(invalid.is_err());

        let plan = store.lock().await;
        assert_eq!(*plan, before_invalid, "invalid replacement must be atomic");
        assert_eq!(plan.title, "Fast plan");
        assert_eq!(plan.sections.len(), 1);
        assert_eq!(plan.tasks.len(), 2);
        assert!(plan.questions.is_empty());
        assert_eq!(plan.findings.len(), 1);
    }

    #[tokio::test]
    async fn batch_draft_review_changes_only_the_initial_advertised_schema() {
        use crate::tool::ToolRegistry;
        use crate::tool::discovery::{DiscoveryMode, ToolDiscovery};

        let store = store();
        let writer: Arc<dyn Tool> = Arc::new(plan_replace_tool(store.clone()).await);
        let schema = writer.parameters_schema();
        assert!(schema["properties"].get("request_review").is_none());
        for with_optional_tool in [false, true] {
            let mut registry = ToolRegistry::new();
            registry.register(writer.clone());
            if with_optional_tool {
                registry.register(Arc::new(PlanTasksTool::new(store.clone())));
            }
            let registry = Arc::new(registry);
            for mode in [
                DiscoveryMode::Standard,
                DiscoveryMode::BatchWriter,
                DiscoveryMode::BatchDraft,
            ] {
                let mut discovery = ToolDiscovery::new(mode);
                let (dispatch, advertised) = discovery.project(registry.clone()).unwrap();
                let original = dispatch.get(writer.name()).unwrap();
                assert!(Arc::ptr_eq(&original, &writer));
                assert_eq!(original.parameters_schema(), schema);
                let mut projected = advertised.get(writer.name()).unwrap().parameters_schema();
                if mode == DiscoveryMode::BatchDraft {
                    let flag = projected["properties"]
                        .as_object_mut()
                        .unwrap()
                        .remove("request_review");
                    let flag = flag.expect("BatchDraft must advertise request_review");
                    assert_eq!(flag["type"], "boolean");
                    let help = flag["description"].as_str().unwrap();
                    assert!(help.contains("request_review=true"));
                    assert!(help.contains("alone") && help.contains("no prose"));
                    assert!(help.contains("Only the user can start workers"));
                    restore_phase_task_help(&mut projected, &schema);
                }
                assert_eq!(projected, schema, "{mode:?}");
            }
        }
    }

    fn parallel_draft() -> serde_json::Value {
        serde_json::json!({
            "title": "Invoices", "episode_action": "new_topic",
            "sections": [{"heading":"Implementation details", "body":"Check both paths."}],
            "tasks": [
                {"id":"a","text":"Test refunds","files":["refund.rs"]},
                {"id":"b","text":"Test prorating","files":["prorate.rs"]}
            ]
        })
    }

    #[tokio::test]
    async fn batch_draft_review_consumes_only_explicit_builtin_booleans() {
        use crate::tool::ToolRegistry;
        use crate::tool::discovery::{DiscoveryMode, ToolDiscovery};

        let store = store();
        let writer = Arc::new(plan_replace_tool(store.clone()).await);
        let mut registry = ToolRegistry::new();
        registry.register(writer.clone());
        let registry = Arc::new(registry);
        let call = |arguments: &str| crate::provider::ToolCall {
            name: writer.name().into(),
            id: "call".into(),
            arguments: arguments.into(),
        };
        let mut draft = parallel_draft();
        draft["request_review"] = true.into();
        let original = draft.to_string();
        for mode in [DiscoveryMode::Standard, DiscoveryMode::BatchWriter] {
            let mut discovery = ToolDiscovery::new(mode);
            discovery.project(registry.clone()).unwrap();
            let mut request = call(&original);
            assert!(discovery.take_draft_review(&mut request).is_none());
            assert_eq!(request.arguments, original);
        }
        let mut discovery = ToolDiscovery::new(DiscoveryMode::BatchDraft);
        discovery.project(registry).unwrap();
        for raw in [
            r#"{"title":"unchanged"}"#,
            r#"{"request_review":"true"}"#,
            r#"{"request_review":null}"#,
            r#"{"request_review":1}"#,
            r#"{"request_review":false,"request_review":true}"#,
            r#"{"request_review":true"#,
        ] {
            let mut request = call(raw);
            assert!(discovery.take_draft_review(&mut request).is_none(), "{raw}");
            assert_eq!(request.arguments, raw);
        }
        let mut other = call(&original);
        other.name = "read".into();
        assert!(discovery.take_draft_review(&mut other).is_none());
        assert_eq!(other.arguments, original);

        let mut declined = call(r#"{"request_review":false,"unrecognized":42}"#);
        assert!(discovery.take_draft_review(&mut declined).is_none());
        assert_eq!(declined.arguments, r#"{"unrecognized":42}"#);

        let mut request = call(&original);
        let review = discovery.take_draft_review(&mut request).unwrap();
        let args: serde_json::Value = serde_json::from_str(&request.arguments).unwrap();
        assert_eq!(args, parallel_draft());
        assert_eq!(review.ready_tasks(), None);
        writer.execute(args).await.unwrap();
        assert_eq!(review.ready_tasks(), Some(2));
        let mut canvas = store.lock().await;
        assert_eq!(review.ready_tasks(), None);
        let mut contended = call(&original);
        assert!(discovery.take_draft_review(&mut contended).is_none());
        assert_eq!(contended.arguments, parallel_draft().to_string());
        canvas.edit().set_title_checked("Updated").unwrap();
        drop(canvas);
        assert_eq!(review.ready_tasks(), None);
    }

    #[tokio::test]
    async fn batch_draft_review_rejects_an_edit_while_the_writer_waits_for_the_session() {
        let store = store();
        let writer = plan_replace_tool(store.clone()).await;
        let review = writer.begin_review().unwrap();
        let session = writer.active_session_id.lock().await;
        let mut write = writer.execute(parallel_draft());
        // Poll once, through the canvas update and up to the held session lock.
        tokio::select! {
            biased;
            result = &mut write => panic!("write returned before the session unlocked: {result:?}"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(review.ready_tasks(), Some(2));
        store
            .lock()
            .await
            .edit()
            .set_title_checked("Changed")
            .unwrap();
        drop(session);
        write.await.unwrap();
        assert_eq!(review.ready_tasks(), None);
    }

    #[tokio::test]
    async fn batch_draft_review_requires_unambiguous_project_paths() {
        let store = store();
        let writer = plan_replace_tool(store.clone()).await;
        for (left, right, expected) in [
            ("src/", "src/lib.rs", None),
            ("./src/net/inner.rs", "src/./net", None),
            ("src/lib.rs", " ./src/lib.rs ", None),
            ("src/Lib.rs", "src/lib.rs", None),
            (r"src\lib.rs", "src/lib.rs", None),
            ("src/*.rs", "src/lib.rs", None),
            ("src/[ab].rs", "src/a.rs", None),
            ("../src/lib.rs", "docs/index.md", None),
            ("C:/src/lib.rs", "docs/index.md", None),
            ("src/lib.rs", "./src/main.rs", Some(2)),
            ("src", "src-extra/lib.rs", Some(2)),
        ] {
            let mut draft = parallel_draft();
            // A plain string sort could put src.rs between src and src/lib.rs.
            draft["tasks"][0]["files"] = serde_json::json!([left, "src.rs"]);
            draft["tasks"][1]["files"] = serde_json::json!([right]);
            let review = writer.begin_review().unwrap();
            writer.execute(draft).await.unwrap();
            assert_eq!(review.ready_tasks(), expected, "{left:?} and {right:?}");
        }

        // Only launch can resolve an opened folder name and its path.
        let mut draft = parallel_draft();
        draft["tasks"][0]["folder"] = "accounts".into();
        draft["tasks"][1]["folder"] = "../accounts".into();
        draft["tasks"][1]["files"] = serde_json::json!(["refund.rs"]);
        let review = writer.begin_review().unwrap();
        writer.execute(draft).await.unwrap();
        assert_eq!(review.ready_tasks(), None);
        let plan = store.lock().await;
        assert_eq!(plan.validate_parallel_tasks().unwrap(), 2);
        assert_eq!(plan.tasks[1].folder.as_deref(), Some("../accounts"));
    }

    #[tokio::test]
    async fn batch_draft_review_accounts_for_lockfiles_in_the_launch_scope() {
        let store = store();
        let writer = plan_replace_tool(store.clone()).await;
        for (left, right, shared) in [
            (
                "package.json",
                "package-lock.json",
                Some("package-lock.json"),
            ),
            ("api/go.mod", "api/go.sum", Some("api/go.sum")),
            ("a/package.json", "b/package.json", Some("yarn.lock")),
            ("pyproject.toml", "uv.lock", Some("uv.lock")),
            ("Cargo.toml", "Cargo.lock", Some("Cargo.lock")),
            ("package.json", "src/index.js", None),
        ] {
            let mut draft = parallel_draft();
            draft["tasks"][0]["files"] = serde_json::json!([left]);
            draft["tasks"][1]["files"] = serde_json::json!([right]);
            let review = writer.begin_review().unwrap();
            writer.execute(draft).await.unwrap();
            let tasks = store.lock().await.parallel_tasks().unwrap();
            if let Some(lock) = shared {
                assert!(
                    tasks.iter().all(|task| task
                        .paths
                        .as_ref()
                        .unwrap()
                        .iter()
                        .any(|file| file == lock))
                );
            }
            assert_eq!(
                review.ready_tasks(),
                shared.is_none().then_some(2),
                "{left}, {right}"
            );
        }
    }

    #[tokio::test]
    async fn batch_draft_review_distinguishes_owners_of_overlapping_paths() {
        let store = store();
        let writer = plan_replace_tool(store.clone()).await;
        for (left, right, expected) in [
            // A root manifest can add both lock and ./lock to the same worker.
            (vec!["./Cargo.toml"], "docs", Some(2)),
            (vec!["./package.json"], "src/index.js", Some(2)),
            (vec!["./go.mod"], "go.sum", None),
            (vec!["./pyproject.toml"], "./uv.lock", None),
            // Same-owner descendants must not hide a conflict with the parent.
            (vec!["src", "src/a.rs"], "src-extra/lib.rs", Some(2)),
            (vec!["src", "src/a.rs"], "src/b.rs", None),
            (vec!["src/b.rs", "src/a.rs"], "SRC", None),
        ] {
            let mut draft = parallel_draft();
            draft["tasks"][0]["files"] = serde_json::json!(left);
            draft["tasks"][1]["files"] = serde_json::json!([right]);
            let review = writer.begin_review().unwrap();
            writer.execute(draft).await.unwrap();
            assert_eq!(review.ready_tasks(), expected, "{left:?} and {right:?}");
        }
    }

    #[tokio::test]
    async fn batch_draft_review_accepts_one_phase_only_with_clear_task_scopes() {
        let store = store();
        let writer = plan_replace_tool(store.clone()).await;
        for case in [
            "independent",
            "started",
            "no scope",
            "shared file",
            "folder",
            "two phases",
        ] {
            let mut draft = parallel_draft();
            let mut tasks = draft["tasks"].take();
            draft["tasks"] = serde_json::json!([]);
            match case {
                "started" => tasks[1]["status"] = "in_progress".into(),
                "no scope" => tasks[1]["files"] = serde_json::json!([]),
                "shared file" => tasks[1]["files"] = tasks[0]["files"].clone(),
                "folder" => tasks[1]["folder"] = "client".into(),
                _ => {}
            }
            draft["phases"] = if case == "two phases" {
                serde_json::json!([
                    {"name":"API","tasks":[tasks[0]]},
                    {"name":"Client","tasks":[tasks[1]]}
                ])
            } else {
                serde_json::json!([{"name":"Tests","tasks":tasks}])
            };
            let review = writer.begin_review().unwrap();
            writer.execute(draft).await.unwrap();
            assert_eq!(
                review.ready_tasks(),
                (case == "independent").then_some(2),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn batch_draft_review_leaves_uncertain_canvases_to_the_planner() {
        let store = store();
        let writer = plan_replace_tool(store.clone()).await;
        for case in ["missing files", "started", "phase cycle", "explicit cycle"] {
            let mut draft = parallel_draft();
            let tasks = &mut draft["tasks"];
            match case {
                "missing files" => tasks[1]["files"] = serde_json::json!([]),
                "started" => tasks[0]["status"] = "in_progress".into(),
                "phase cycle" => {
                    // A waits for B explicitly. B waits for A via phase order.
                    tasks[0]["depends_on"] = serde_json::json!(["b"]);
                    let items = tasks.take();
                    *tasks = serde_json::json!([]);
                    draft["phases"] = serde_json::json!([
                        {"name":"First","tasks":[items[0]]},
                        {"name":"Next","tasks":[items[1]]}
                    ]);
                }
                "explicit cycle" => {
                    tasks[0]["depends_on"] = serde_json::json!(["b"]);
                    tasks[1]["depends_on"] = serde_json::json!(["a"]);
                }
                _ => unreachable!(),
            }
            let review = writer.begin_review().unwrap();
            assert_eq!(
                writer.execute(draft).await.is_err(),
                case == "explicit cycle",
                "{case}"
            );
            assert_eq!(review.ready_tasks(), None, "{case}");
        }
        store.lock().await.questions.push("Which currency?".into());
        assert!(writer.begin_review().is_none());
        let mut canvas = store.lock().await;
        canvas.questions.clear();
        canvas.revision = u64::MAX - 1;
        drop(canvas);
        assert!(writer.begin_review().is_none());
    }

    #[tokio::test]
    async fn replace_draft_schema_requires_explicit_episode_action() {
        let tool = plan_replace_tool(store()).await;
        let schema = tool.parameters_schema();

        assert_eq!(
            schema["properties"]["episode_action"]["enum"],
            serde_json::json!(["new_topic", "same_topic"])
        );
        assert!(
            schema["required"]
                .as_array()
                .is_some_and(|required| required.contains(&serde_json::json!("episode_action")))
        );
    }

    #[tokio::test]
    async fn replace_draft_requires_implementation_details_and_defaults_other_collections() {
        let store = store();
        let tool = plan_replace_tool(store.clone()).await;
        let schema = tool.parameters_schema();
        let required = schema["required"].as_array().unwrap();

        assert!(required.contains(&serde_json::json!("sections")));
        for optional in ["tasks", "phases"] {
            assert!(
                !required.contains(&serde_json::json!(optional)),
                "{optional} should default to an empty collection"
            );
        }

        let missing_handoff = tool
            .execute(serde_json::json!({
                "title": "Sparse plan",
                "episode_action": "same_topic",
                "sections": [{"heading": "Overview", "body": "Change it."}],
                "tasks": ["Implement the change"]
            }))
            .await
            .unwrap_err();
        assert!(
            missing_handoff
                .to_string()
                .contains("non-empty 'Implementation details' section")
        );

        let overwritten_handoff = tool
            .execute(serde_json::json!({
                "title": "Overwritten handoff",
                "episode_action": "same_topic",
                "sections": [
                    {"heading": "Implementation details", "body": "Useful detail."},
                    {"heading": "implementation DETAILS", "body": ""}
                ],
                "tasks": ["Implement the change"]
            }))
            .await
            .unwrap_err();
        assert!(
            overwritten_handoff
                .to_string()
                .contains("non-empty 'Implementation details' section")
        );

        tool.execute(serde_json::json!({
            "title": "Flat plan",
            "episode_action": "same_topic",
            "sections": [{
                "heading": "implementation DETAILS",
                "body": "Update the existing execution path."
            }],
            "tasks": ["Implement the change"]
        }))
        .await
        .unwrap();

        let plan = store.lock().await;
        assert_eq!(plan.tasks.len(), 1);
        assert_eq!(plan.sections.len(), 1);
        assert!(plan.phases.is_empty());
        assert!(plan.questions.is_empty());
    }

    #[tokio::test]
    async fn replace_draft_rejects_open_questions() {
        let store = store();
        let tool = plan_replace_tool(store).await;

        let error = tool
            .execute(serde_json::json!({
                "title": "Blocked plan",
                "episode_action": "same_topic",
                "tasks": ["Implement the change"],
                "questions": ["Which behavior?"]
            }))
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("ask the user with the question tool")
        );
        assert!(
            tool.parameters_schema()["properties"]
                .get("questions")
                .is_none()
        );
    }

    #[tokio::test]
    async fn add_and_check_task_round_trip() {
        let store = store();
        PlanAddTaskTool::new(store.clone())
            .execute(serde_json::json!({"text": "Write tests"}))
            .await
            .unwrap();
        let result = PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "check", "target": "tests"}))
            .await
            .unwrap();

        assert!(matches!(result, ToolOutput::Text(text) if text.contains("Write tests")));
        assert!(store.lock().await.tasks[0].is_done());
    }

    #[tokio::test]
    async fn patch_section_appends_and_replaces_text() {
        let store = store();
        PlanPatchSectionTool::new(store.clone())
            .execute(serde_json::json!({
                "heading": "Approach",
                "operation": "replace",
                "text": "First"
            }))
            .await
            .unwrap();
        PlanPatchSectionTool::new(store.clone())
            .execute(serde_json::json!({
                "heading": "Approach",
                "operation": "append",
                "text": "Second"
            }))
            .await
            .unwrap();
        let result = PlanPatchSectionTool::new(store.clone())
            .execute(serde_json::json!({
                "heading": "Approach",
                "operation": "replace_text",
                "old_text": "Second",
                "new_text": "Done"
            }))
            .await
            .unwrap();

        assert!(matches!(result, ToolOutput::Text(text) if text.contains("Patched")));
        assert_eq!(store.lock().await.sections[0].body, "First\n\nDone");
    }

    #[tokio::test]
    async fn patch_section_validates_required_text() {
        let store = store();
        let result = PlanPatchSectionTool::new(store)
            .execute(serde_json::json!({
                "heading": "Approach",
                "operation": "append"
            }))
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn insert_update_remove_and_uncheck_task_tools_mutate_store() {
        let store = store();
        PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "insert", "text": "B", "position": "end"}))
            .await
            .unwrap();
        PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "insert", "text": "A", "position": "before", "target": "B"}))
            .await
            .unwrap();
        PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "update", "target": "B", "text": "B revised"}))
            .await
            .unwrap();
        PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "check", "target": "revised"}))
            .await
            .unwrap();
        let unchecked = PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "uncheck", "target": "revised"}))
            .await
            .unwrap();
        let removed = PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "remove", "target": "A"}))
            .await
            .unwrap();

        assert!(matches!(unchecked, ToolOutput::Text(text) if text.contains("B revised")));
        assert!(matches!(removed, ToolOutput::Text(text) if text.contains("A")));
        let doc = store.lock().await;
        assert_eq!(doc.tasks.len(), 1);
        assert_eq!(doc.tasks[0].text, "B revised");
        assert!(!doc.tasks[0].is_done());
    }

    #[tokio::test]
    async fn insert_task_validates_relative_target() {
        let store = store();
        let result = PlanTasksTool::new(store)
            .execute(serde_json::json!({"operation": "insert", "text": "A", "position": "before"}))
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn add_phase_accepts_initial_tasks() {
        let store = store();
        let result = PlanAddPhaseTool::new(store.clone())
            .execute(serde_json::json!({
                "name": "Phase 1: storage",
                "tasks": ["add table", "wire repository"]
            }))
            .await
            .unwrap();

        assert!(matches!(result, ToolOutput::Text(text) if text.contains("2 tasks")));
        let doc = store.lock().await;
        assert_eq!(doc.phases.len(), 1);
        assert_eq!(doc.phases[0].name, "Phase 1: storage");
        let tasks: Vec<&str> = doc.phases[0]
            .tasks
            .iter()
            .map(|task| task.text.as_str())
            .collect();
        assert_eq!(tasks, ["add table", "wire repository"]);
    }

    #[test]
    fn add_phase_schema_exposes_tasks_array() {
        let schema = PlanAddPhaseTool::new(store()).parameters_schema();

        assert_eq!(
            schema
                .pointer("/properties/tasks/type")
                .and_then(serde_json::Value::as_str),
            Some("array")
        );
        assert_eq!(
            schema
                .pointer("/properties/tasks/items/type")
                .and_then(serde_json::Value::as_str),
            Some("string")
        );
    }

    #[tokio::test]
    async fn remove_section_errors_on_miss() {
        let store = store();
        let result = PlanPatchSectionTool::new(store)
            .execute(serde_json::json!({"operation": "remove", "heading": "Ghost"}))
            .await;
        let err = result.unwrap_err().to_string();
        assert!(err.contains("No plan section"), "got: {err}");
    }

    #[tokio::test]
    async fn task_tools_error_on_miss() {
        // A genuine miss (target absent) must be an unambiguous error for every
        // plan tool, not a success-looking no-op the model could misread.
        let store = store();

        let check = PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "check", "target": "ghost"}))
            .await;
        assert!(check.unwrap_err().to_string().contains("No unchecked task"));

        let update = PlanTasksTool::new(store.clone())
            .execute(
                serde_json::json!({"operation": "update", "target": "ghost", "text": "revised"}),
            )
            .await;
        assert!(update.unwrap_err().to_string().contains("No task matching"));

        let remove = PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "remove", "target": "ghost"}))
            .await;
        assert!(remove.unwrap_err().to_string().contains("No task matching"));

        let remove_section = PlanPatchSectionTool::new(store)
            .execute(serde_json::json!({"operation": "remove", "heading": "ghost"}))
            .await;
        assert!(
            remove_section
                .unwrap_err()
                .to_string()
                .contains("No plan section")
        );
    }

    #[tokio::test]
    async fn inserting_into_phased_plan_requires_a_phase_before_mutating() {
        let store = store();
        PlanAddPhaseTool::new(store.clone())
            .execute(serde_json::json!({"name":"Storage","tasks":["Create table"]}))
            .await
            .unwrap();
        let revision = store.lock().await.revision;
        let tool = PlanTasksTool::new(store.clone());
        for phase in [None, Some("  ")] {
            let err = tool
                .execute(serde_json::json!({
                    "operation":"insert","text":"Add index","phase":phase
                }))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("requires phase"), "{err}");
        }
        let doc = store.lock().await;
        assert_eq!(doc.revision, revision);
        assert!(doc.tasks.is_empty());
        assert_eq!(doc.phases[0].tasks.len(), 1);
    }

    #[tokio::test]
    async fn tasks_tool_moves_and_removes_phases() {
        let store = store();
        for name in ["Storage", "Wiring"] {
            PlanAddPhaseTool::new(store.clone())
                .execute(serde_json::json!({"name": name, "tasks": ["step"]}))
                .await
                .unwrap();
        }
        PlanTasksTool::new(store.clone())
            .execute(
                serde_json::json!({"operation": "insert", "text": "Add index", "phase": "Storage"}),
            )
            .await
            .unwrap();
        PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "move_phase", "phase": "Wiring", "position": "start"}))
            .await
            .unwrap();
        {
            let doc = store.lock().await;
            let names: Vec<&str> = doc.phases.iter().map(|phase| phase.name.as_str()).collect();
            assert_eq!(names, ["Wiring", "Storage"]);
            assert_eq!(doc.phases[1].tasks.len(), 2);
        }
        PlanTasksTool::new(store.clone())
            .execute(serde_json::json!({"operation": "remove_phase", "phase": "Wiring"}))
            .await
            .unwrap();
        assert_eq!(store.lock().await.phases.len(), 1);

        let miss = PlanTasksTool::new(store)
            .execute(serde_json::json!({"operation": "remove_phase", "phase": "Ghost"}))
            .await;
        assert!(miss.unwrap_err().to_string().contains("No plan phase"));
    }

    #[tokio::test]
    async fn consolidated_tools_name_missing_operands() {
        let store = store();
        let cases = [
            (
                PlanTasksTool::new(store.clone())
                    .execute(serde_json::json!({"operation": "update", "target": "x"}))
                    .await,
                "text must not be empty",
            ),
            (
                PlanTasksTool::new(store.clone())
                    .execute(serde_json::json!({"operation": "check"}))
                    .await,
                "target must not be empty",
            ),
            (
                PlanTasksTool::new(store.clone())
                    .execute(serde_json::json!({"operation": "move_phase", "phase": "P"}))
                    .await,
                "move_phase requires position",
            ),
            (
                PlanPatchSectionTool::new(store.clone())
                    .execute(serde_json::json!({"heading": "Goal", "operation": "move"}))
                    .await,
                "move requires position",
            ),
            (
                PlanFindingsTool::new(store.clone())
                    .execute(
                        serde_json::json!({"operation": "add", "severity": "major", "issue": "x"}),
                    )
                    .await,
                "required_fix must not be empty",
            ),
            (
                PlanFindingsTool::new(store)
                    .execute(serde_json::json!({"operation": "resolve"}))
                    .await,
                "finding must not be empty",
            ),
        ];
        for (result, expected) in cases {
            let err = result.expect_err(expected).to_string();
            assert!(err.contains(expected), "expected {expected:?}, got {err:?}");
        }
    }

    #[test]
    fn planning_surface_has_at_most_six_plan_tools() {
        let names: Vec<&str> = crate::tool::profile::descriptors_for(
            crate::tool::profile::ToolProfile::Planning,
            crate::tool::profile::RegistrationStage::Standard,
        )
        .into_iter()
        .map(|descriptor| descriptor.name)
        .filter(|name| name.starts_with("plan_"))
        .collect();
        assert_eq!(
            names,
            [
                "plan_replace_draft",
                "plan_patch_section",
                "plan_tasks",
                "plan_findings"
            ]
        );
    }

    #[tokio::test]
    async fn uncheck_task_errors_on_miss() {
        let store = store();
        let result = PlanTasksTool::new(store)
            .execute(serde_json::json!({"operation": "uncheck", "target": "ghost"}))
            .await;
        assert!(result.unwrap_err().to_string().contains("No checked task"));
    }

    #[test]
    fn plan_tools_use_serialized_parallel_policy() {
        // The plan tools mutate a single shared canvas, so the macro must keep
        // them Serialized rather than regressing to a path-scoped default.
        use crate::tool::ParallelPolicy;
        let store = store();
        assert_eq!(
            PlanAddTaskTool::new(store.clone()).parallel_policy(),
            ParallelPolicy::Serialized
        );
        assert_eq!(
            PlanPatchSectionTool::new(store).parallel_policy(),
            ParallelPolicy::Serialized
        );
    }

    #[tokio::test]
    async fn rejects_empty_title_and_task() {
        let store = store();
        assert!(
            plan_title_tool(store.clone())
                .await
                .execute(serde_json::json!({"title": "  "}))
                .await
                .is_err()
        );
        assert!(
            PlanAddTaskTool::new(store)
                .execute(serde_json::json!({"text": ""}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn plan_set_title_rejects_overlong_title() {
        // Mirrors `set_session_title`'s 80-char cap so the mirrored session
        // summary can't carry more than that tool allows.
        let tool = plan_title_tool(store()).await;
        let err = tool
            .execute(serde_json::json!({"title": "x".repeat(81)}))
            .await
            .expect_err("titles longer than 80 chars should be rejected");
        assert!(
            err.to_string().contains("80 characters or fewer"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn set_title_mirrors_to_active_session() {
        // Renaming the plan must update the session summary too so the TUI header
        // and session pickers don't drift out of sync.
        let temp = tempfile::TempDir::new().unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let session_id = storage
            .start_session(
                temp.path(),
                "codex",
                "test-model",
                crate::provider::ReasoningSelection::default(),
            )
            .await
            .unwrap();
        let active_session_id: SharedActiveSessionId = Arc::new(Mutex::new(Some(session_id)));
        let tool = PlanSetTitleTool::new(store(), storage.clone(), active_session_id);

        tool.execute(serde_json::json!({"title": "Refactor editor"}))
            .await
            .unwrap();

        let sessions = storage
            .recent_sessions_for_project(temp.path(), 10)
            .await
            .unwrap();
        assert_eq!(sessions[0].summary, "Refactor editor");
    }

    #[tokio::test]
    async fn set_title_with_no_active_session_just_updates_plan() {
        // No active persisted session must not fail the plan update — the plan is
        // the source of truth for tests/eval/headless replays.
        let tool = plan_title_tool(store()).await;
        tool.execute(serde_json::json!({"title": "Refactor editor"}))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn move_section_tool_reorders_store() {
        let store = store();
        for heading in ["Goal", "Approach", "Risks"] {
            PlanSetSectionTool::new(store.clone())
                .execute(serde_json::json!({"heading": heading, "body": "x"}))
                .await
                .unwrap();
        }

        PlanPatchSectionTool::new(store.clone())
            .execute(
                serde_json::json!({"operation": "move", "heading": "Risks", "position": "start"}),
            )
            .await
            .unwrap();

        let headings: Vec<String> = store
            .lock()
            .await
            .sections
            .iter()
            .map(|section| section.heading.clone())
            .collect();
        assert_eq!(headings, ["Risks", "Goal", "Approach"]);
    }

    #[tokio::test]
    async fn move_section_tool_errors_on_missing_target() {
        let store = store();
        PlanSetSectionTool::new(store.clone())
            .execute(serde_json::json!({"heading": "Goal", "body": "x"}))
            .await
            .unwrap();
        let result = PlanPatchSectionTool::new(store)
            .execute(
                serde_json::json!({"operation": "move", "heading": "Goal", "position": "before", "target": "Ghost"}),
            )
            .await;
        assert!(result.unwrap_err().to_string().contains("No plan section"));
    }

    #[tokio::test]
    async fn add_finding_records_structured_finding() {
        let store = store();
        PlanFindingsTool::new(store.clone())
            .execute(serde_json::json!({"operation": "add",
                "severity": "blocker",
                "file": "src/foo.rs",
                "line": 42,
                "issue": "null deref",
                "required_fix": "guard the option",
                "acceptance_tests": ["test_guard passes"],
                "source_ids": ["call-7"],
            }))
            .await
            .unwrap();
        let doc = store.lock().await;
        assert_eq!(doc.findings.len(), 1);
        let finding = &doc.findings[0];
        assert_eq!(finding.severity, Severity::Blocker);
        assert_eq!(finding.line, Some(42));
        assert_eq!(finding.source_ids, vec!["call-7".to_string()]);
    }

    #[tokio::test]
    async fn add_finding_rejects_invalid_severity() {
        let store = store();
        let err = PlanFindingsTool::new(store)
            .execute(serde_json::json!({"operation": "add",
                "severity": "catastrophic",
                "issue": "x",
                "required_fix": "y",
            }))
            .await;
        assert!(err.unwrap_err().to_string().contains("invalid severity"));
    }

    #[tokio::test]
    async fn associate_and_resolve_finding_round_trip() {
        let store = store();
        PlanAddTaskTool::new(store.clone())
            .execute(serde_json::json!({"text": "Patch the parser"}))
            .await
            .unwrap();
        PlanFindingsTool::new(store.clone())
            .execute(serde_json::json!({"operation": "add",
                "severity": "major",
                "issue": "parser regression",
                "required_fix": "restore the branch",
            }))
            .await
            .unwrap();
        PlanFindingsTool::new(store.clone())
            .execute(serde_json::json!({"operation": "associate", "finding": "regression", "task": "parser"}))
            .await
            .unwrap();
        assert_eq!(
            store.lock().await.findings[0].task.as_deref(),
            Some("Patch the parser")
        );

        PlanFindingsTool::new(store.clone())
            .execute(serde_json::json!({"operation": "resolve", "finding": "regression"}))
            .await
            .unwrap();
        let doc = store.lock().await;
        assert_eq!(doc.findings.len(), 1, "resolve keeps the record");
        assert!(doc.findings[0].resolved);
    }
}
