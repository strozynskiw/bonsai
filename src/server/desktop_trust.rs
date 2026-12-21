//! One request and reply over the bundled child's private stdout and stdin.
//! Shared by the two executables. No workspace HTTP route accepts this type.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Decision {
    Trusted,
    Restricted,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prompt {
    pub root: PathBuf,
    /// Absent until the operator explicitly chooses a posture.
    pub saved: Option<Decision>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    pub root: PathBuf,
    /// Only a new choice may overwrite a saved decision.
    pub decision: Option<Decision>,
}
