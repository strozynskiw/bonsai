//! Public transcript projection shared by events, snapshots and exports.
use super::{CommandOutputKind, TranscriptError, TranscriptItem};
use std::borrow::Cow;

pub(crate) const EXECUTION_FAILED_CODE: &str = "execution_failed";
pub(crate) const EXECUTION_FAILED_MESSAGE: &str = "Execution failed; inspect local diagnostics";

/// Display only. Never copy a failed task's prompt or local diagnostics.
pub(crate) const UNSAVED_RESULT_NOTICE: &str =
    "The latest run failed before its result was saved. Check your files before retrying.";

/// Keep internal diagnostics out of public transcript projections.
/// Other entries stay borrowed so exports retain their inspection evidence.
pub(crate) fn without_error_diagnostics(item: &TranscriptItem) -> Cow<'_, TranscriptItem> {
    match item {
        // Older servers saved a failed run as command output with this exact
        // fixed message. Other command errors are local terminal notices.
        TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Error,
            text,
        } if text != EXECUTION_FAILED_MESSAGE => Cow::Owned(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "A terminal command could not run.".into(),
        }),
        TranscriptItem::Error { .. }
        | TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Error,
            ..
        } => Cow::Owned(TranscriptItem::Error {
            error: TranscriptError {
                title: EXECUTION_FAILED_CODE.into(),
                detail: EXECUTION_FAILED_MESSAGE.into(),
            },
        }),
        _ => Cow::Borrowed(item),
    }
}
