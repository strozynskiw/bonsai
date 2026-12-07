//! Read-only projection of the owning runtime's background and child registries.

use std::sync::Arc;

use crate::background::{BackgroundTaskRegistry, BackgroundTaskStatus};
use crate::protocol::inspection::{
    InspectionKind, InspectionSection, InspectionState, ToolInspection,
};
use crate::subagent::{SubagentRegistry, SubagentStatus};

const OUTPUT_BYTES: usize = 16 * 1024;
const PROMPT_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct InspectionSources {
    background: Arc<BackgroundTaskRegistry>,
    subagents: Arc<SubagentRegistry>,
    capture_lock: Arc<tokio::sync::Mutex<()>>,
}

impl InspectionSources {
    pub(crate) fn new(core: &crate::runtime::RuntimeCore) -> Self {
        Self {
            background: core.background_tasks.clone(),
            subagents: core.subagents.clone(),
            capture_lock: Arc::default(),
        }
    }

    pub(crate) async fn refresh(&self, sink: &super::sink::SessionSink) {
        let _capture = self.capture_lock.lock().await;
        for reference in sink.inspection_references() {
            if let Some(captured) = self.capture(&reference).await {
                sink.inspection_updated(&captured);
            } else {
                sink.forget_inspection_source(&reference.id);
            }
        }
    }

    pub(crate) async fn read(
        &self,
        sink: &super::sink::SessionSink,
        id: &crate::protocol::inspection::InspectionId,
    ) -> Option<(ToolInspection, bool)> {
        let _capture = self.capture_lock.lock().await;
        let recorded = sink.inspection(id)?;
        if id.belongs_to(sink.generation())
            && let Some(captured) = self.capture(&recorded).await
        {
            sink.inspection_updated(&captured);
            return Some((captured, true));
        }
        Some((recorded, false))
    }

    /// The caller fences this source by the inspection's runtime namespace.
    async fn capture(&self, reference: &ToolInspection) -> Option<ToolInspection> {
        let mut captured = reference.reference();
        match reference.kind {
            InspectionKind::BackgroundTask => {
                let task = self.background.snapshot(&reference.task_id).await?;
                captured.state = match task.status {
                    BackgroundTaskStatus::Running => InspectionState::Running,
                    BackgroundTaskStatus::Succeeded => InspectionState::Succeeded,
                    BackgroundTaskStatus::Failed => InspectionState::Failed,
                    BackgroundTaskStatus::TimedOut => InspectionState::TimedOut,
                    BackgroundTaskStatus::Stopped => InspectionState::Stopped,
                };
                captured.sections = vec![
                    section("Command", &task.command, PROMPT_BYTES, false),
                    section(
                        "Working directory",
                        &task.cwd.to_string_lossy(),
                        PROMPT_BYTES,
                        false,
                    ),
                    section(
                        "Result",
                        &format!(
                            "{} · {}",
                            task.exit_or_timeout_label(),
                            task.duration_label()
                        ),
                        PROMPT_BYTES,
                        false,
                    ),
                    section("Output", &task.tail, OUTPUT_BYTES, task.tail_truncated),
                ];
            }
            InspectionKind::Subagent => {
                let child = self.subagents.snapshot(&reference.task_id)?;
                captured.state = match child.status {
                    SubagentStatus::Running => InspectionState::Running,
                    SubagentStatus::Succeeded => InspectionState::Succeeded,
                    SubagentStatus::Failed => InspectionState::Failed,
                    SubagentStatus::TimedOut => InspectionState::TimedOut,
                    SubagentStatus::Cancelled => InspectionState::Cancelled,
                };
                captured.sections = vec![
                    section("Agent", &child.agent, PROMPT_BYTES, false),
                    section("Prompt", &child.prompt, PROMPT_BYTES, false),
                    section("Recent activity", &child.activity, OUTPUT_BYTES, false),
                ];
                if let Some(model) = &child.model {
                    captured
                        .sections
                        .push(section("Model", model, PROMPT_BYTES, false));
                }
                if let Some(result) = &child.result {
                    captured
                        .sections
                        .push(section("Result", result, OUTPUT_BYTES, false));
                }
            }
        }
        Some(captured)
    }
}

fn section(
    label: &str,
    text: &str,
    max_bytes: usize,
    already_truncated: bool,
) -> InspectionSection {
    let mut text = text.to_owned();
    crate::util::ansi::strip_terminal_controls_in_place(&mut text);
    crate::redact::redact_in_place(&mut text);
    let truncated = already_truncated || text.len() > max_bytes;
    if text.len() > max_bytes {
        let mut start = text.len() - max_bytes;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text.drain(..start);
    }
    InspectionSection {
        label: label.to_owned(),
        text,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspection_text_is_sanitized_before_utf8_tail_bounding() {
        let value = section(
            "Output",
            "\u{1b}[31msecret=sk-123456789012345678901234567890\u{1b}[0m\n🪴🪴🪴tail",
            11,
            false,
        );
        assert!(value.truncated);
        assert!(value.text.len() <= 11);
        assert!(value.text.ends_with("tail"));
        assert!(!value.text.contains('\u{1b}'));
        let redacted = section(
            "Command",
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
            4096,
            false,
        );
        assert!(!redacted.text.contains("abcdefghijklmnopqrstuvwxyz"));
        assert!(section("Output", "short", 100, true).truncated);
    }
}
