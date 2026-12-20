//! Delivery evidence for accepted input, independent of execution admission.
use serde::{Deserialize, Serialize};

/// A follow-up accepted for one run. Its identity survives reconnects.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FollowUpMessage {
    pub run_id: String,
    pub request_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<super::ImageReference>,
    pub state: FollowUpState,
    /// Optional draft metadata. Older records have only the display text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<FollowUpRecovery>,
}

/// Recovery of a separate submission never changes the original receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpRecovery {
    Text,
    RequiresAttachments,
    Resent,
}

/// Whether the agent received an accepted follow-up. Unknown never means sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpState {
    Queued,
    Delivered,
    Interrupted,
    Unknown,
}

crate::impl_db_enum!(FollowUpState {
    Queued => "queued", Delivered => "delivered", Interrupted => "interrupted", Unknown => "unknown",
} else Unknown);

impl FollowUpState {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Delivered => "Delivered",
            Self::Interrupted => "Not delivered (run ended)",
            Self::Unknown => "Delivery unknown (run interrupted)",
        }
    }
}
