//! Conditions under which a tool can release the foreground turn.
use crate::storage::SessionId;

/// Nonterminal reason an agent released its foreground task slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    Subagents(Vec<String>),
    /// Waiting for another live session to finish its current run.
    Peer(PeerWait),
    /// Waiting for one versioned process-local background task or PTY update.
    BackgroundWork(crate::background_wake::BackgroundWorkWait),
    /// The coding agent confirmed a fresh planning continuation. Before
    /// switching persona, the TUI protects any non-empty canvas in the saved
    /// plan library and clears the working canvas. Failure leaves the coding
    /// persona and canvas untouched.
    StartNewPlan,
}

/// Exact one-shot peer wait whose done notice may resume a parked turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerWait {
    pub session_id: SessionId,
    pub subscription_id: i64,
}
