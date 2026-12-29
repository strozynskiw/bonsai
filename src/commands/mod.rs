use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::agent::{Agent, CompactionReport, CompactionRequest, CompactionSummarySource};
use crate::provider::ProviderRegistry;
use crate::session::SessionStore;
pub(crate) mod inventory;
use inventory::ProviderOption;

mod handlers {
    pub(super) mod common;
    pub(super) mod headless;
}
pub(crate) mod actions;
mod add_dir;
mod authorize;
mod autonomy;
pub(crate) mod bug;
mod busy;
mod config_cmd;
mod hooks_cmd;
mod mcp_cmd;
mod mcp_import;
pub(crate) mod memory;
pub(crate) mod metadata;
pub(crate) mod model_switch;
pub(crate) mod permissions;
mod persistence_input;
pub(crate) use persistence_input::PersistenceCommand;
pub(crate) mod providers;
mod providers_manage;
mod pure;
pub(crate) mod registry;
pub(crate) mod retry;
mod sandbox;
mod self_review;
pub(crate) mod serenity;
mod smol;
#[cfg(test)]
mod tests;
mod yolo;

pub(crate) use add_dir::add_dir;
pub(crate) use authorize::{
    ProviderAuthorizationState, authorize_provider_with_input_as_current, unauthorize_provider,
};
pub(crate) use autonomy::{
    AutonomyCommandRequest, autonomy_status_message, parse_autonomy_command,
};
pub(crate) use handlers::common::handle_command_with_catalog;
pub(crate) use mcp_cmd::{McpCommandRequest, McpSurface, apply_mcp_command, format_mcp_view};
pub(crate) use memory::{
    MemoryCommandRequest, parse_memory_command, parse_remember_command,
    unknown_memory_entry_message,
};
pub use metadata::complete_command;
pub(crate) use metadata::{
    BusyCommandBehavior, COMMANDS, CommandMenu, CommandMetadata, busy_behavior_for,
    command_completion_preview, command_description, command_usage_hint, is_builtin_command,
};
pub(crate) use model_switch::rebuild_agent_provider;
pub(crate) use providers::{
    RefreshSourceState, RefreshSourceStatus, authorize_provider_choices,
    refresh_all_provider_models,
};
pub(crate) use pure::{
    PureCommandRequest, PureTarget, parse_pure_command, pure_set_message, pure_status_message,
};
pub(crate) use sandbox::{
    SandboxCommandRequest, parse_sandbox_command, sandbox_unavailable_message,
};
pub(crate) use self_review::{
    SelfReviewCommandRequest, parse_self_review_command, self_review_set_message,
    self_review_status_message,
};
pub(crate) use smol::{
    SmolCommandRequest, parse_smol_command, smol_set_message, smol_status_message,
};
pub(crate) use yolo::{YoloCommandRequest, parse_yolo_command};

/// Optional runtime resources used by slash commands that inspect persisted or
/// catalog state in addition to the live agent/session pair.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CommandRuntimeContext<'a> {
    /// A persisted TUI must reserve the next session before resetting the agent.
    pub(crate) defer_session_reset: bool,
    pub(crate) catalog: Option<&'a crate::model_catalog::ModelCatalog>,
    pub(crate) storage: Option<&'a crate::storage::Storage>,
    /// The built-in working mode active when the command was dispatched, so
    /// `/model` records the selection against that mode's per-mode entry.
    /// `None` (headless, custom personas) records nothing.
    pub(crate) active_mode: Option<crate::agent::AgentMode>,
}

/// Split a slash-command line into the whitespace-delimited argument tokens that
/// follow the command word, validating the leading token. Returns the args slice
/// on a match, or `Err(usage)` when `input` isn't `command`. Lets each command's
/// parser keep only its distinctive arms instead of repeating the token guard.
fn command_args<'a>(
    input: &'a str,
    command: &str,
    usage: &str,
) -> std::result::Result<Vec<&'a str>, String> {
    let mut parts = input.split_whitespace();
    if parts.next() != Some(command) {
        return Err(usage.to_string());
    }
    Ok(parts.collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandMessageKind {
    Status,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMessage {
    pub kind: CommandMessageKind,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct CommandOutcome {
    /// A remote prompt expansion for explicit review/submission by the user.
    pub mcp_prompt_draft: Option<String>,
    pub quit: bool,
    pub clear_transcript: bool,
    pub messages: Vec<CommandMessage>,
    /// The single modal a command asks the TUI to open, if any. These are
    /// mutually exclusive — a command opens at most one — so they are one enum
    /// rather than a bag of independent flags.
    pub modal: Option<CommandModalRequest>,
}

/// A modal surface a command asks the TUI to open. `bonsai -p` prints the same
/// facts as text (`src/headless/command.rs`).
#[derive(Debug)]
pub enum CommandModalRequest {
    /// `/help` — the command-help popup.
    CommandHelp,
    /// `/keys` — the keyboard-shortcut popup.
    Keys,
    /// `/ctx` — a snapshot of the context window to render as a modal.
    ContextReport(Box<crate::agent::ContextReport>),
    /// `/episodes` only needs the ledger, even before the first token estimate.
    Episodes(Vec<crate::context_view::EpisodeReport>),
    /// `/model` — the model picker.
    ModelPicker,
    /// `/authorize` (no argument) — the provider picker.
    AuthorizeProviderPicker { providers: Vec<ProviderOption> },
    /// `/unauthorize` (no argument) — pick from already-authorized providers.
    UnauthorizeProviderPicker { providers: Vec<ProviderOption> },
    /// `/authorize <provider>` for API-key providers — the key entry prompt.
    ApiKeyPrompt { provider_id: String },
    /// `/mcp` — inspect detected MCP servers and discovered tools.
    McpServers {
        servers: Vec<crate::extension::status::ExtensionStatus>,
    },
    /// `/sandbox status` — open the interactive sandbox modal.
    SandboxStatus,
    /// `/doctor` (text mode) — open the read-only diagnostics summary modal.
    /// `/doctor json` bypasses this and prints the machine-readable report.
    Doctor(Box<crate::doctor::DoctorReport>),
}

#[cfg(test)]
impl CommandOutcome {
    fn opens_command_help(&self) -> bool {
        matches!(self.modal, Some(CommandModalRequest::CommandHelp))
    }

    fn opens_context_report(&self) -> bool {
        matches!(self.modal, Some(CommandModalRequest::ContextReport(_)))
    }

    fn opens_episodes(&self) -> bool {
        matches!(self.modal, Some(CommandModalRequest::Episodes(_)))
    }

    fn opens_model_picker(&self) -> bool {
        matches!(self.modal, Some(CommandModalRequest::ModelPicker))
    }

    fn api_key_prompt_provider(&self) -> Option<&str> {
        match &self.modal {
            Some(CommandModalRequest::ApiKeyPrompt { provider_id }) => Some(provider_id),
            _ => None,
        }
    }

    fn authorize_provider_picker(&self) -> Option<&[ProviderOption]> {
        match &self.modal {
            Some(CommandModalRequest::AuthorizeProviderPicker { providers }) => Some(providers),
            _ => None,
        }
    }

    fn opens_sandbox_status(&self) -> bool {
        matches!(self.modal, Some(CommandModalRequest::SandboxStatus))
    }

    fn mcp_servers(&self) -> Option<&[crate::extension::status::ExtensionStatus]> {
        match &self.modal {
            Some(CommandModalRequest::McpServers { servers }) => Some(servers),
            _ => None,
        }
    }
}

fn status(text: impl Into<String>) -> CommandMessage {
    CommandMessage {
        kind: CommandMessageKind::Status,
        text: text.into(),
    }
}

fn error(text: impl Into<String>) -> CommandMessage {
    CommandMessage {
        kind: CommandMessageKind::Error,
        text: text.into(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::commands) struct ParsedCommand<'a> {
    pub(in crate::commands) parts: Vec<&'a str>,
    pub(in crate::commands) arg: Option<&'a str>,
}

pub(in crate::commands) fn parse_command(input: &str) -> ParsedCommand<'_> {
    ParsedCommand {
        parts: input.split_whitespace().collect(),
        arg: input
            .trim()
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim()),
    }
}
