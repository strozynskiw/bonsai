//! What became of the questions the agent asked while it kept working. Their
//! own result only says that they were asked. The answer follows later in the
//! history as a receipt, which is also there after a restart.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

use super::{AppState, CommandOutputKind, ToolActivity, ToolStatus, TranscriptItem};
use crate::interaction::QuestionAnswerSource;

/// Starts the replaced result of a settled question. Never stored.
pub(super) const ENDED: &str = "Question ended: ";

/// How the asked questions of a transcript ended, by item and tool index.
#[derive(Debug, Default)]
pub(super) struct QuestionOutcomes(Vec<(usize, usize, &'static str)>);

impl QuestionOutcomes {
    pub(super) fn of(app: &AppState) -> Self {
        Self::resolve(app.transcript.iter(), app.task_state.is_busy())
    }

    fn resolve<'a>(items: impl Iterator<Item = &'a TranscriptItem>, running: bool) -> Self {
        let mut open: Vec<(usize, usize, String)> = Vec::new();
        let mut settled = Vec::new();
        for (index, item) in items.enumerate() {
            if let TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Status,
                text,
            } = item
            {
                // A question left open by an earlier process can be asked
                // again, so the receipt belongs to the latest one.
                let found = open
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(at, (.., question))| {
                        Some((at, QuestionAnswerSource::of_receipt(text, question)?))
                    });
                if let Some((at, source)) = found {
                    let (item, tool, _) = open.remove(at);
                    settled.push((item, tool, label(source)));
                }
                continue;
            }
            for (tool, activity) in tools(item).iter().enumerate() {
                if let Some(question) = asked(activity) {
                    open.push((index, tool, question));
                }
            }
        }
        if !running {
            settled.extend(
                open.into_iter()
                    .map(|(item, tool, _)| (item, tool, "not answered")),
            );
        }
        Self(settled)
    }

    /// Changes whenever the item has to be drawn again. 0 without an outcome.
    pub(super) fn stamp(&self, item: usize) -> u64 {
        let mut hasher = DefaultHasher::new();
        let mut any = false;
        for (_, tool, label) in self.0.iter().filter(|(index, ..)| *index == item) {
            (tool, label).hash(&mut hasher);
            any = true;
        }
        if any { hasher.finish() } else { 0 }
    }

    /// The item to draw, with each outcome in place of "asked".
    pub(super) fn apply<'a>(
        &self,
        index: usize,
        item: &'a TranscriptItem,
    ) -> Cow<'a, TranscriptItem> {
        let mut item = Cow::Borrowed(item);
        for (_, tool, label) in self.0.iter().filter(|(at, ..)| *at == index) {
            let activity = match item.to_mut() {
                TranscriptItem::ToolActivity(activity) => Some(activity),
                TranscriptItem::ExecutionGroup(group) => group.tools.get_mut(*tool),
                _ => None,
            };
            if let Some(activity) = activity {
                activity.result = Some(format!("{ENDED}{label}"));
            }
        }
        item
    }
}

/// Never repeats the answer. The receipt below the row has it.
fn label(source: QuestionAnswerSource) -> &'static str {
    match source {
        QuestionAnswerSource::User => "answered",
        QuestionAnswerSource::Recommendation => "timed out",
        QuestionAnswerSource::Cancelled => "cancelled",
        QuestionAnswerSource::Unavailable | QuestionAnswerSource::Unexpected => "not answered",
    }
}

fn tools(item: &TranscriptItem) -> &[ToolActivity] {
    match item {
        TranscriptItem::ToolActivity(activity) => std::slice::from_ref(activity),
        TranscriptItem::ExecutionGroup(group) => &group.tools,
        _ => &[],
    }
}

/// The text of a question that was asked without waiting for its answer.
fn asked(activity: &ToolActivity) -> Option<String> {
    let result = activity.result.as_deref()?;
    if activity.name != "question"
        || activity.status != ToolStatus::Succeeded
        || !result.lines().any(is_asked_line)
    {
        return None;
    }
    let arguments: serde_json::Value = serde_json::from_str(&activity.arguments).ok()?;
    Some(arguments.get("question")?.as_str()?.to_string())
}

pub(super) fn is_asked_line(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("Question #") && line.contains(" pending.")
}
