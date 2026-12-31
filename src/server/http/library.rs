//! What new chats are built from: agents, skills and MCP servers.
//!
//! These routes read and write the same files and settings as `/agents`,
//! `/skills` and `/mcp` in the terminal. They need the operator-only
//! `providers` scope: a library entry runs in every later chat, and an MCP
//! entry can start a program. Requests are never journaled, and secret values
//! are neither accepted nor returned.
use std::path::{Path, PathBuf};

use super::extract::ApiRequest;
use super::*;
use crate::util::paths::shown;

pub(super) mod agents;
pub(super) mod mcp;
pub(super) mod skills;

/// Where library entries live, and whether the project's own may load.
#[derive(Debug, Clone)]
struct Library {
    root: PathBuf,
    home: PathBuf,
    trusted: bool,
}

/// Which folder a new entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Project,
    Global,
}

impl Library {
    /// The operator's library, after checking they may touch it.
    async fn open(context: &ApiRequest) -> Result<Self> {
        let api = &context.api;
        authorize(api, &context.id, "providers", None).await?;
        let storage = &api.0.storage;
        let project = storage
            .api_workspace_summary(&api.0.root)
            .await
            .map_err(|_| Failure::internal())?
            .ok_or_else(Failure::internal)?;
        let trust =
            crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project.project_id)
                .await
                .map_err(|_| Failure::internal())?;
        Ok(Self {
            root: PathBuf::from(&api.0.root),
            home: storage.home_dir().to_path_buf(),
            trusted: trust.state() == crate::workspace_trust::WorkspaceTrust::Trusted,
        })
    }

    /// The folder holding `scope`'s entries. A restricted project's own files
    /// stay inert, so nothing new may be written there either.
    fn dir(&self, scope: Scope) -> Result<PathBuf> {
        match scope {
            Scope::Project if !self.trusted => {
                Err(Failure(StatusCode::CONFLICT, "project_not_trusted"))
            }
            Scope::Project => Ok(self.root.join(".bonsai")),
            Scope::Global => Ok(self.home.clone()),
        }
    }

    /// A file's place in words the operator knows, without their home path.
    fn place(&self, path: &Path) -> String {
        if let Ok(relative) = path.strip_prefix(&self.root) {
            return shown(relative).display().to_string();
        }
        if let Ok(relative) = path.strip_prefix(&self.home) {
            return format!("~/.bonsai/{}", shown(relative).display());
        }
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Run file work off the async runtime.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Failure::internal())
}

fn not_saved(error: std::io::Error) -> Failure {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        return Failure(StatusCode::CONFLICT, "library_name_taken");
    }
    tracing::warn!(%error, "library entry not saved");
    Failure(StatusCode::CONFLICT, "library_not_saved")
}

/// A single line of operator text within `max` characters.
fn line(text: &str, max: usize) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty() && text.chars().count() <= max && !text.contains(char::is_control))
        .then_some(text)
}
