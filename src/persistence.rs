//! Shared conversation-snapshot capture, writing, restoration and flush ordering.
pub(crate) mod flush;
mod restore;
mod signatures;
mod snapshot;
mod writer;

pub(crate) use flush::{SnapshotStamp, SnapshotTicket};
pub(crate) use restore::restore_agent_state;
pub(crate) use signatures::{
    SessionSnapshotSignatures, plan_signature, todo_signature, transcript_signature,
};
pub(crate) use snapshot::{
    AgentStateSnapshot, SessionSnapshotData, UsageStateSnapshot, derive_chat_title,
    derive_session_title,
};
pub(crate) use writer::SnapshotWriteOutcome;

#[cfg(test)]
mod test_support;
#[cfg(test)]
pub(crate) use signatures::{AgentStateSignatures, agent_state_signatures};
#[cfg(test)]
pub(crate) use test_support::persist_agent_state;
#[cfg(test)]
pub(crate) use writer::{SessionSnapshotWriter, SnapshotGroup};

#[cfg(test)]
mod tests;
