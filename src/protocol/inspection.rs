//! Read-only evidence for a background command or delegated agent.

use serde::{Deserialize, Serialize};

/// Opaque evidence identity. Its runtime namespace prevents task-id reuse from
/// redirecting an old card to a new process's work. It grants no authorization.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InspectionId(String);

impl InspectionId {
    pub(crate) fn new(runtime: uuid::Uuid) -> Self {
        Self(format!("{runtime}.{}", uuid::Uuid::now_v7()))
    }

    /// Validate an inspection reference received in an API path.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let (runtime, record) = value.split_once('.')?;
        uuid::Uuid::parse_str(runtime).ok()?;
        uuid::Uuid::parse_str(record).ok()?;
        Some(Self(value.to_owned()))
    }

    /// Serialized reference, without implying any route or capability.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn belongs_to(&self, runtime: uuid::Uuid) -> bool {
        self.0.starts_with(&format!("{runtime}."))
    }
}

/// Kind of runtime-owned work; identifiers never imply a session route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectionKind {
    BackgroundTask,
    Subagent,
}

/// State observed when inspection evidence was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectionState {
    Pending,
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Stopped,
    Cancelled,
}

/// Bounded, sanitized plain text. It is evidence, never an instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectionSection {
    pub label: String,
    pub text: String,
    pub truncated: bool,
}

/// Session-owned inspection evidence retained with its originating tool result.
///
/// Stream and transcript projections omit sections; the authenticated inspection
/// endpoint returns them explicitly. Old transcripts have no inspection record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInspection {
    /// Identity of this invocation's evidence, never its process-local task id.
    pub id: InspectionId,
    pub kind: InspectionKind,
    pub task_id: String,
    pub state: InspectionState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<InspectionSection>,
}

impl ToolInspection {
    /// Lightweight reference for a transcript or event, without output bytes.
    #[must_use]
    pub fn reference(&self) -> Self {
        Self {
            id: self.id.clone(),
            kind: self.kind,
            task_id: self.task_id.clone(),
            state: self.state,
            sections: Vec::new(),
        }
    }
}

pub(crate) fn find<'a>(
    items: &'a [super::TranscriptItem],
    id: &InspectionId,
) -> Option<&'a ToolInspection> {
    items.iter().flat_map(activities).find_map(|activity| {
        activity
            .tool_result
            .as_ref()?
            .inspection
            .as_deref()
            .filter(|value| &value.id == id)
    })
}

pub(crate) fn update(items: &mut [super::TranscriptItem], value: &ToolInspection) -> bool {
    items
        .iter_mut()
        .flat_map(activities_mut)
        .any(|activity| update_activity(activity, value))
}

pub(crate) fn update_activity(activity: &mut super::ToolActivity, value: &ToolInspection) -> bool {
    let Some(current) = activity
        .tool_result
        .as_mut()
        .and_then(|result| result.inspection.as_mut())
    else {
        return false;
    };
    if current.id != value.id || current.as_ref() == value {
        return false;
    }
    **current = value.clone();
    true
}

pub(crate) fn activities(item: &super::TranscriptItem) -> &[super::ToolActivity] {
    match item {
        super::TranscriptItem::ToolActivity(activity) => std::slice::from_ref(activity),
        super::TranscriptItem::ExecutionGroup(group) => &group.tools,
        _ => &[],
    }
}

fn activities_mut(item: &mut super::TranscriptItem) -> &mut [super::ToolActivity] {
    match item {
        super::TranscriptItem::ToolActivity(activity) => std::slice::from_mut(activity),
        super::TranscriptItem::ExecutionGroup(group) => &mut group.tools,
        _ => &mut [],
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn evidence() -> ToolInspection {
        ToolInspection {
            id: InspectionId::new(uuid::Uuid::now_v7()),
            kind: InspectionKind::BackgroundTask,
            task_id: "bg-1".into(),
            state: InspectionState::Running,
            sections: vec![InspectionSection {
                label: "Output".into(),
                text: "retained output".into(),
                truncated: false,
            }],
        }
    }

    pub(crate) fn activity(evidence: ToolInspection) -> super::super::ToolActivity {
        let mut result = super::super::ToolResult::legacy(
            "Started".into(),
            super::super::ToolExecutionStatus::Started,
        );
        result.inspection = Some(Box::new(evidence));
        super::super::ToolActivity {
            id: "reused-provider-id".into(),
            name: "bash".into(),
            arguments: "{}".into(),
            delegated_model: None,
            status: super::super::ToolStatus::Running,
            result: None,
            diff: None,
            tool_result: Some(Box::new(result)),
            timing: Default::default(),
        }
    }

    #[test]
    fn inspection_identity_cannot_rebind_across_runtime_loads() {
        let runtime = uuid::Uuid::now_v7();
        let id = InspectionId::new(runtime);
        assert!(id.belongs_to(runtime));
        assert!(!id.belongs_to(uuid::Uuid::now_v7()));
        assert_eq!(InspectionId::parse(id.as_str()), Some(id));
        for invalid in ["sub-1", "bg-1", "../output", "a.b", ""] {
            assert!(InspectionId::parse(invalid).is_none());
        }
    }

    #[test]
    fn updates_match_invocation_references_inside_groups_not_provider_ids() {
        let first = evidence();
        let mut second = evidence();
        let mut items = vec![
            super::super::TranscriptItem::ToolActivity(activity(first.clone())),
            super::super::TranscriptItem::ExecutionGroup(super::super::ExecutionGroup {
                id: 2,
                finished: true,
                tools: vec![activity(second.clone())],
            }),
        ];
        second.state = InspectionState::Succeeded;
        assert!(update(&mut items, &second));
        assert_eq!(find(&items, &first.id), Some(&first));
        assert_eq!(find(&items, &second.id), Some(&second));
        assert!(!update(&mut items, &second));
        let round_trip: Vec<super::super::TranscriptItem> =
            serde_json::from_slice(&serde_json::to_vec(&items).unwrap()).unwrap();
        assert_eq!(find(&round_trip, &second.id), Some(&second));
    }
}
