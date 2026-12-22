//! Public transcript projection shared by events, snapshots and exports.
use super::{CommandOutputKind, TranscriptError, TranscriptItem};
use std::borrow::Cow;

pub(crate) const EXECUTION_FAILED_CODE: &str = "execution_failed";
pub(crate) const EXECUTION_FAILED_MESSAGE: &str = "Execution failed; inspect local diagnostics";

/// Keep internal diagnostics out of public transcript projections.
/// Other entries stay borrowed so exports retain their inspection evidence.
pub(crate) fn without_error_diagnostics(item: &TranscriptItem) -> Cow<'_, TranscriptItem> {
    match item {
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
