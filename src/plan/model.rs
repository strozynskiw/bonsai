//! Plain plan entities and domain-level read-only invariants.

use std::sync::Arc;

use serde::{Deserialize, Serialize, ser::SerializeMap};
use tokio::sync::Mutex;

/// A normalized section patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionPatch {
    Replace(String),
    Append(String),
    Prepend(String),
    ReplaceText { old: String, new: String },
}

/// Where to place an item when inserting or reordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertPosition {
    Start,
    End,
    Before,
    After,
}

/// A titled Markdown section in a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSection {
    pub heading: String,
    pub body: String,
}

/// A stable task identifier, independent of its label and position.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct PlanTaskId(String);

/// Invalid task identifiers are rejected before graph mutation.
#[derive(Debug, thiserror::Error)]
#[error("task id must contain 1–64 ASCII letters, digits, hyphens or underscores")]
pub struct InvalidPlanTaskId;

impl PlanTaskId {
    /// Returns the stable model and wire identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PlanTaskId {
    type Error = InvalidPlanTaskId;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty()
            || value.len() > 64
            || !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(InvalidPlanTaskId);
        }
        Ok(Self(value))
    }
}

impl<'de> Deserialize<'de> for PlanTaskId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// One source of truth for checklist and board state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanTaskStatus {
    #[default]
    Todo,
    InProgress,
    Done,
}

/// A checklist item with optional graph metadata. Older plans have no IDs or
/// edges, and their serialized `{text,done}` shape remains unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PlanTask {
    pub text: String,
    pub status: PlanTaskStatus,
    pub id: Option<PlanTaskId>,
    /// An opened repository. Paths in this task are relative to it.
    pub folder: Option<String>,
    pub files: Vec<String>,
    pub depends_on: Vec<PlanTaskId>,
}

impl PlanTask {
    /// Creates a plain, open checklist item without graph metadata.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
    /// Whether this task is complete.
    pub fn is_done(&self) -> bool {
        self.status == PlanTaskStatus::Done
    }
    /// The legacy checkbox operation keeps the richer state consistent.
    pub fn set_done(&mut self, done: bool) {
        self.status = if done {
            PlanTaskStatus::Done
        } else {
            PlanTaskStatus::Todo
        };
    }
}

impl Serialize for PlanTask {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("text", &self.text)?;
        map.serialize_entry("done", &self.is_done())?;
        if self.status == PlanTaskStatus::InProgress {
            map.serialize_entry("status", &self.status)?;
        }
        if let Some(id) = &self.id {
            map.serialize_entry("id", id)?;
        }
        if let Some(folder) = &self.folder {
            map.serialize_entry("folder", folder)?;
        }
        if !self.files.is_empty() {
            map.serialize_entry("files", &self.files)?;
        }
        if !self.depends_on.is_empty() {
            map.serialize_entry("depends_on", &self.depends_on)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for PlanTask {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            text: String,
            done: Option<bool>,
            status: Option<PlanTaskStatus>,
            id: Option<PlanTaskId>,
            folder: Option<String>,
            #[serde(default)]
            files: Vec<String>,
            #[serde(default)]
            depends_on: Vec<PlanTaskId>,
        }
        let wire = Wire::deserialize(deserializer)?;
        let status = wire.status.unwrap_or(if wire.done.unwrap_or(false) {
            PlanTaskStatus::Done
        } else {
            PlanTaskStatus::Todo
        });
        if wire
            .done
            .is_some_and(|done| done != (status == PlanTaskStatus::Done))
        {
            return Err(serde::de::Error::custom("task status and done disagree"));
        }
        Ok(Self {
            text: wire.text,
            status,
            id: wire.id,
            folder: wire.folder.filter(|value| !value.trim().is_empty()),
            files: wire.files,
            depends_on: wire.depends_on,
        })
    }
}

/// A named, ordered group that owns its checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanPhase {
    pub name: String,
    pub tasks: Vec<PlanTask>,
}

/// Severity of a review finding, ordered most-to-least urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Blocker,
    Major,
    Minor,
    Nit,
}

impl Severity {
    /// Returns the lowercase persisted and wire representation.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Major => "major",
            Self::Minor => "minor",
            Self::Nit => "nit",
        }
    }

    /// Parses the persisted and wire representation.
    pub fn from_db_str(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "blocker" => Some(Self::Blocker),
            "major" => Some(Self::Major),
            "minor" => Some(Self::Minor),
            "nit" => Some(Self::Nit),
            _ => None,
        }
    }

    /// Returns the uppercase canvas and handoff label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blocker => "BLOCKER",
            Self::Major => "MAJOR",
            Self::Minor => "MINOR",
            Self::Nit => "NIT",
        }
    }
}

/// A structured review finding recorded on a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub issue: String,
    pub required_fix: String,
    pub acceptance_tests: Vec<String>,
    pub source_ids: Vec<String>,
    pub task: Option<String>,
    pub resolved: bool,
}

impl Finding {
    /// Returns `file:line`, `file`, `line N`, or `None` without a location.
    pub fn location_label(&self) -> Option<String> {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => Some(format!("{file}:{line}")),
            (Some(file), None) => Some(file.clone()),
            (None, Some(line)) => Some(format!("line {line}")),
            (None, None) => None,
        }
    }
}

/// Persistent plan document state. Serialized as the immutable JSON snapshot
/// format of the saved-plan library (`saved_plans.doc_json`); `serde(default)`
/// keeps older snapshots loadable when fields are added.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanDoc {
    pub title: String,
    pub sections: Vec<PlanSection>,
    pub questions: Vec<String>,
    pub tasks: Vec<PlanTask>,
    pub phases: Vec<PlanPhase>,
    pub findings: Vec<Finding>,
    /// Monotonic content revision used by render and persistence consumers.
    pub revision: u64,
}

impl PlanDoc {
    /// Returns whether the document contains no user-visible plan content.
    pub fn is_empty(&self) -> bool {
        self.title.is_empty()
            && self.sections.is_empty()
            && self.questions.is_empty()
            && self.tasks.is_empty()
            && self.phases.is_empty()
            && self.findings.is_empty()
    }

    /// Returns whether work is grouped into phases.
    pub fn is_phased(&self) -> bool {
        !self.phases.is_empty()
    }
}

/// Shared mutable plan state used by the agent, tools, and TUI.
pub type SharedPlanStore = Arc<Mutex<PlanDoc>>;
