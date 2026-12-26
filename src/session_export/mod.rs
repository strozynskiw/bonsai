//! Session transcript export: `bonsai export`, `/export session` and the
//! server's `GET /sessions/{id}/export` all render through [`render`].
//!
//! The local surfaces load the persisted transcript from storage, so the TUI
//! and CLI produce identical bytes for the same session. Every export is
//! redacted, Markdown trims tool output, and commands are written inside
//! `text` fences or inline code so a viewer never offers to run them.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

use crate::storage::{SessionId, Storage};

mod render;

pub(crate) use render::{redact_value, render, sanitize};

/// Output encoding of an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportFormat {
    Markdown,
    Json,
}

impl ExportFormat {
    /// Parse a `--format` value.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "md" | "markdown" => Some(Self::Markdown),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    /// The format implied by a file extension; Markdown unless it is `.json`.
    pub(crate) fn from_path(path: &Path) -> Self {
        match path.extension().and_then(|ext| ext.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("json") => Self::Json,
            _ => Self::Markdown,
        }
    }

    const fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Json => "json",
        }
    }
}

/// Whether reasoning summaries are written to the export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ReasoningInclusion {
    #[default]
    Omit,
    Include,
}

/// Whether internal error detail is written as is or replaced by a generic
/// `execution_failed` entry. The browser surface omits it; the owner's local
/// exports keep it (redacted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiagnosticsInclusion {
    Include,
    Omit,
}

/// What to export and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExportOptions {
    pub(crate) format: ExportFormat,
    pub(crate) reasoning: ReasoningInclusion,
    pub(crate) diagnostics: DiagnosticsInclusion,
}

impl ExportOptions {
    /// Options for the owner's own export from the TUI or CLI.
    pub(crate) const fn local(format: ExportFormat, reasoning: ReasoningInclusion) -> Self {
        Self {
            format,
            reasoning,
            diagnostics: DiagnosticsInclusion::Include,
        }
    }
}

/// Load `session_id` from storage and render it.
///
/// # Errors
///
/// Fails when the session does not exist or its rows cannot be loaded.
pub(crate) async fn export_session(
    storage: &Storage,
    session_id: SessionId,
    options: ExportOptions,
) -> Result<String> {
    let (summary, transcript) = storage
        .load_session_export(session_id)
        .await?
        .with_context(|| format!("No session #{session_id}."))?;
    Ok(render(&summary, &transcript, options))
}

/// Default file name for an export written without an explicit path.
pub(crate) fn default_file_name(session_id: SessionId, format: ExportFormat) -> String {
    format!("bonsai-session-{session_id}.{}", format.extension())
}

/// `bonsai export <id> [--format md|json] [--reasoning] [--output <path>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportCommand {
    pub(crate) session_id: i64,
    pub(crate) format: Option<ExportFormat>,
    pub(crate) reasoning: ReasoningInclusion,
    pub(crate) output: Option<PathBuf>,
}

pub(crate) const CLI_USAGE: &str =
    "Usage: bonsai export <session-id> [--format md|json] [--reasoning] [--output <path>]";

impl ExportCommand {
    /// Parse the arguments after `bonsai export`.
    ///
    /// # Errors
    ///
    /// Returns the usage line for any malformed or repeated argument.
    pub(crate) fn parse(args: &[String]) -> Result<Self> {
        let mut session_id = None;
        let mut format = None;
        let mut reasoning = ReasoningInclusion::Omit;
        let mut output = None;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--format" if format.is_none() => {
                    format = Some(
                        iter.next()
                            .and_then(|value| ExportFormat::parse(value))
                            .with_context(|| CLI_USAGE.to_string())?,
                    );
                }
                "--reasoning" if reasoning == ReasoningInclusion::Omit => {
                    reasoning = ReasoningInclusion::Include;
                }
                "--output" | "-o" if output.is_none() => {
                    output = Some(PathBuf::from(
                        iter.next()
                            .filter(|value| !value.trim().is_empty())
                            .with_context(|| CLI_USAGE.to_string())?,
                    ));
                }
                value if session_id.is_none() && !value.starts_with('-') => {
                    session_id = Some(
                        value
                            .trim_start_matches('#')
                            .parse::<i64>()
                            .ok()
                            .filter(|id| *id > 0)
                            .with_context(|| CLI_USAGE.to_string())?,
                    );
                }
                _ => anyhow::bail!("{CLI_USAGE}"),
            }
        }
        Ok(Self {
            session_id: session_id.with_context(|| CLI_USAGE.to_string())?,
            format,
            reasoning,
            output,
        })
    }

    /// The format to write: `--format`, else the output extension, else Markdown.
    pub(crate) fn resolved_format(&self) -> ExportFormat {
        self.format.unwrap_or_else(|| {
            self.output
                .as_deref()
                .map_or(ExportFormat::Markdown, ExportFormat::from_path)
        })
    }
}

/// Where a CLI export went.
#[derive(Debug)]
pub(crate) enum CliOutput {
    /// No `--output`: the caller prints the document.
    Stdout(String),
    /// Written to this new file.
    File(PathBuf),
}

/// Run `bonsai export` against the user's database.
///
/// # Errors
///
/// Fails when storage cannot open, the session is missing, or the output file
/// already exists or cannot be written.
pub(crate) async fn run_cli(command: ExportCommand) -> Result<CliOutput> {
    let storage = Storage::open().await?;
    let options = ExportOptions::local(command.resolved_format(), command.reasoning);
    let text = export_session(&storage, SessionId::from_raw(command.session_id), options).await?;
    let Some(path) = command.output else {
        return Ok(CliOutput::Stdout(text));
    };
    write_new_file(&path, &text).await?;
    Ok(CliOutput::File(path))
}

/// Write `text` to `path`, refusing to replace an existing file.
pub(crate) async fn write_new_file(path: &Path, text: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .with_context(|| format!("Failed to create {}", path.display()))?;
    file.write_all(text.as_bytes())
        .await
        .with_context(|| format!("Failed to write {}", path.display()))?;
    file.flush().await?;
    Ok(())
}

/// `/export session [path] [--json] [--reasoning]` in the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TuiExportRequest {
    pub(crate) path: Option<String>,
    pub(crate) format: Option<ExportFormat>,
    pub(crate) reasoning: ReasoningInclusion,
}

pub(crate) const TUI_USAGE: &str = "Usage: /export session [path] [--json] [--reasoning]";

impl TuiExportRequest {
    /// Parse the text after `/export session`.
    ///
    /// # Errors
    ///
    /// Returns the usage line for an unknown flag or a second path.
    pub(crate) fn parse(args: &str) -> Result<Self> {
        let mut request = Self {
            path: None,
            format: None,
            reasoning: ReasoningInclusion::Omit,
        };
        for token in args.split_whitespace() {
            match token {
                "--json" if request.format.is_none() => request.format = Some(ExportFormat::Json),
                "--md" | "--markdown" if request.format.is_none() => {
                    request.format = Some(ExportFormat::Markdown);
                }
                "--reasoning" if request.reasoning == ReasoningInclusion::Omit => {
                    request.reasoning = ReasoningInclusion::Include;
                }
                path if request.path.is_none() && !path.starts_with('-') => {
                    request.path = Some(path.to_string());
                }
                _ => anyhow::bail!("{TUI_USAGE}"),
            }
        }
        Ok(request)
    }

    /// The format to write: the flag, else the path extension, else Markdown.
    pub(crate) fn resolved_format(&self) -> ExportFormat {
        self.format.unwrap_or_else(|| {
            self.path.as_deref().map_or(ExportFormat::Markdown, |path| {
                ExportFormat::from_path(Path::new(path))
            })
        })
    }
}

/// Resolve a TUI export path relative to `project_root`, refusing absolute
/// paths, `..`, existing files and anything that escapes the workdir.
///
/// # Errors
///
/// Fails for an unsafe path or an existing target.
pub(crate) async fn prepare_workdir_target(project_root: &Path, raw: &str) -> Result<PathBuf> {
    let path = Path::new(raw.trim());
    anyhow::ensure!(
        !path.is_absolute(),
        "Export path must be relative to the workdir."
    );
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => anyhow::bail!("Export path must stay inside the workdir."),
        }
    }
    anyhow::ensure!(clean.file_name().is_some(), "Export path must name a file.");
    let target = project_root.join(&clean);
    anyhow::ensure!(
        !target.exists(),
        "Export target already exists: {}",
        clean.display()
    );
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("Failed to create export directory: {}", parent.display()))?;
        let canonical_root = project_root.canonicalize().with_context(|| {
            format!("Failed to canonicalize workdir: {}", project_root.display())
        })?;
        let canonical_parent = parent.canonicalize().with_context(|| {
            format!(
                "Failed to canonicalize export directory: {}",
                parent.display()
            )
        })?;
        anyhow::ensure!(
            canonical_parent.starts_with(&canonical_root),
            "Export path must stay inside the workdir."
        );
    }
    Ok(target)
}

#[cfg(test)]
mod tests;
