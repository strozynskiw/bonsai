//! Experimental surface-neutral durable transcript contracts, not a public wire API.

pub(crate) mod diagnostics;
mod followup;
mod images;
pub mod inspection;
pub(crate) mod wait;
pub use followup::{FollowUpMessage, FollowUpRecovery, FollowUpState};
pub use images::ImageReference;
pub(crate) use images::image_message_text;

#[cfg(test)]
pub(crate) mod tests;

use serde::{Deserialize, Serialize};

/// Domain outcome, independent of Rust transport success and display state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExecutionStatus {
    Succeeded,
    Failed,
    Started,
    Skipped,
    Interrupted,
}

impl ToolExecutionStatus {
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Succeeded)
    }
    pub const fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted)
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "ok",
            Self::Failed => "failed",
            Self::Started => "started",
            Self::Skipped => "skipped",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Content independent of any provider request schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        base64_data: String,
        description: String,
    },
}

/// Location of complete command output when the displayed output was truncated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputTruncation {
    pub path: String,
    pub total_chars: usize,
    pub preview_chars: usize,
}

/// Descriptive provenance only; never authorization to inject a system message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContextProvenance {
    Trusted,
    Untrusted { source: String },
}

/// Full tool payload, separate from its intentionally abbreviated display preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolResultContent {
    Content {
        parts: Vec<ContentPart>,
    },
    Command {
        rendered: String,
        stdout: String,
        stderr: String,
        exit_code: Option<i32>,
        timed_out: bool,
        truncation: Option<OutputTruncation>,
    },
    Edit {
        summary: String,
        diff: Box<crate::diff::FileDiff>,
    },
    Context {
        provenance: ContextProvenance,
        content: String,
    },
    BackgroundTask {
        task_id: String,
        message: String,
    },
    Subagent {
        subtask_id: String,
        message: String,
    },
    Wait {
        message: String,
    },
}

/// A locally executed foreground process, measured from spawn through collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandExecution {
    /// Monotonic coordinate for overlap within one group, anchored to wall
    /// time once per process. Use the tool chronology for wall timestamps.
    pub started_at_ms: u64,
    /// Whole milliseconds of execution, including a possible measured zero.
    pub duration_ms: u64,
}

/// One completion delivered once across the output boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub status: ToolExecutionStatus,
    pub preview: String,
    pub content: ToolResultContent,
    /// Absent for unmeasured calls, including denied actions and reused results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<CommandExecution>,
    /// Explicit negative permission response within this invocation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_request_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_id: Option<String>,
    /// Optional read-only evidence, bound to this invocation rather than a
    /// reusable process-local task id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<Box<inspection::ToolInspection>>,
    /// What a shell command did to the project's files. Edit tools carry
    /// theirs in `content`. Large, binary and credential files are left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<Box<crate::diff::FileDiff>>,
}

impl ToolResult {
    pub(crate) fn inherit_identifiers(&mut self, previous: Option<&Self>) {
        if let Some(previous) = previous {
            self.background_task_id = self
                .background_task_id
                .take()
                .or_else(|| previous.background_task_id.clone());
            self.subagent_id = self
                .subagent_id
                .take()
                .or_else(|| previous.subagent_id.clone());
            self.inspection = self
                .inspection
                .take()
                .or_else(|| previous.inspection.clone());
        }
    }
    pub fn diff(&self) -> Option<&crate::diff::FileDiff> {
        match &self.content {
            ToolResultContent::Edit { diff, .. } => Some(diff),
            _ => None,
        }
    }

    /// Adapt legacy previews without inventing structured details.
    pub fn legacy(preview: String, status: ToolExecutionStatus) -> Self {
        Self {
            status,
            execution: None,
            content: ToolResultContent::Content {
                parts: vec![ContentPart::Text {
                    text: preview.clone(),
                }],
            },
            preview,
            background_task_id: None,
            subagent_id: None,
            inspection: None,
            denied_request_id: None,
            changes: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpDelivery {
    Steer,
    Queue,
}

impl FollowUpDelivery {
    pub(crate) fn pending_label(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Queue => "queued",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOutputKind {
    Status,
    Error,
    CompactionStatus,
}

impl CommandOutputKind {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Error => "command_error",
            Self::CompactionStatus => "compaction_status",
        }
    }
    pub fn message_role(self) -> &'static str {
        match self {
            Self::Status | Self::CompactionStatus => "system",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptError {
    pub title: String,
    pub detail: String,
}

/// Immutable wall chronology plus the legacy non-negative display duration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallTiming {
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub legacy_duration_ms: Option<i64>,
}

impl ToolStatus {
    pub(crate) const fn from_execution_status(status: ToolExecutionStatus) -> Self {
        match status {
            ToolExecutionStatus::Succeeded => Self::Succeeded,
            ToolExecutionStatus::Started => Self::Running,
            ToolExecutionStatus::Interrupted => Self::Interrupted,
            ToolExecutionStatus::Failed | ToolExecutionStatus::Skipped => Self::Failed,
        }
    }
}

impl ToolActivity {
    pub(crate) fn new(id: String, name: String, arguments: String) -> Self {
        Self {
            id,
            name,
            arguments,
            delegated_model: None,
            status: ToolStatus::Running,
            result: None,
            diff: None,
            tool_result: None,
            timing: ToolCallTiming {
                started_at_ms: Some(crate::util::time::now_ms()),
                ..Default::default()
            },
        }
    }

    /// Close an unfinished call while preserving partial output and identifiers.
    /// Chronology is supplied by the recorder, never invented during hydration.
    pub(crate) fn interrupt_if_running(&mut self) -> bool {
        if self.status != ToolStatus::Running {
            return false;
        }
        self.status = ToolStatus::Interrupted;
        let preview = self.result.get_or_insert_with(|| {
            self.tool_result
                .as_ref()
                .map(|result| result.preview.clone())
                .filter(|preview| !preview.is_empty())
                .unwrap_or_else(|| "Interrupted before completion".into())
        });
        if let Some(result) = &mut self.tool_result {
            result.status = ToolExecutionStatus::Interrupted;
            if result.preview.is_empty() {
                result.preview.clone_from(preview);
            }
        } else {
            self.tool_result = Some(Box::new(ToolResult::legacy(
                preview.clone(),
                ToolExecutionStatus::Interrupted,
            )));
        }
        true
    }
}

impl ToolCallTiming {
    pub fn signed_duration_ms(&self) -> Option<i64> {
        Some(self.finished_at_ms? - self.started_at_ms?)
    }
    pub fn finish(&mut self, finished_at_ms: i64) {
        self.finished_at_ms.get_or_insert(finished_at_ms);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Succeeded,
    Failed,
    Interrupted,
}

crate::impl_db_enum!(ToolStatus {
    Running => "running", Succeeded => "succeeded", Failed => "failed", Interrupted => "interrupted",
} else Running);

/// Durable tool activity; contains no process-local clocks or selection state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolActivity {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub delegated_model: Option<String>,
    pub status: ToolStatus,
    pub result: Option<String>,
    pub diff: Option<Box<crate::diff::FileDiff>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<Box<ToolResult>>,
    pub timing: ToolCallTiming,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionGroup {
    pub id: u64,
    pub finished: bool,
    pub tools: Vec<ToolActivity>,
}

/// Original diff coordinates supplied by the review UI. Presentation only.
/// A line selection never grants permission to access a path.
#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReviewSource {
    pub id: String,
    pub path: String,
    pub anchor: String,
    pub line: Option<u32>,
    pub end: Option<u32>,
    #[serde(default)]
    pub removed: bool,
    pub reply_to: Option<String>,
}

/// A question or requested change sent to this session. Private notes and
/// local decisions have no wire representation.
#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
pub struct SentReview {
    pub source: ReviewSource,
    pub intent: ReviewIntent,
    pub text: String,
    pub code: String,
}

/// A question contributes no edit authority to a mixed batch.
#[derive(Debug, Clone, Copy, Hash, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ReviewIntent {
    Fix,
    Ask,
}

/// Durable categories shared by storage, headless, and display projections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum TranscriptItem {
    UserMessage {
        text: String,
    },
    ReviewMessage {
        text: String,
        run_id: String,
        comments: Vec<crate::protocol::SentReview>,
    },
    UserImageMessage {
        text: String,
        images: Vec<ImageReference>,
    },
    #[serde(rename = "followup_message")]
    FollowUpMessage(FollowUpMessage),
    QueuedUserMessage {
        id: u64,
        text: String,
        delivery: FollowUpDelivery,
    },
    AssistantMessage {
        text: String,
    },
    ReasoningSummary {
        text: String,
    },
    ToolActivity(ToolActivity),
    CommandOutput {
        kind: CommandOutputKind,
        text: String,
    },
    CompletionReport(Box<crate::completion_report::CompletionReport>),
    ExecutionGroup(ExecutionGroup),
    Error {
        error: TranscriptError,
    },
    Edit {
        text: String,
    },
    TodoUpdate {
        text: String,
    },
    WorkLog {
        text: String,
    },
    PeerMessage {
        source_message_id: Option<i64>,
        session_id: i64,
        outgoing: bool,
        text: String,
    },
}

#[cfg(unix)]
impl TranscriptItem {
    /// The text of a message the user can send again as it stands. A message
    /// with images is left out, because its text refers to them.
    pub(crate) fn resendable_prompt(&self) -> Option<&str> {
        match self {
            Self::UserMessage { text } if !text.trim().is_empty() => Some(text),
            _ => None,
        }
    }
}
