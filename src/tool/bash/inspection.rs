//! Route simple shell inspections through the native project tools.

use std::path::Path;

use anyhow::Result;
use serde_json::json;

use crate::tool::grep::GrepTool;
use crate::tool::{ProjectPathResolver, ReadTool, Tool, ToolExecutionContext, ToolOutput};

use super::{BashTool, command::tokenize_shell};

#[derive(Debug)]
struct Inspection {
    path: String,
    operation: InspectionOperation,
}

#[derive(Debug)]
enum InspectionOperation {
    File,
    Directory,
    Range { offset: usize, limit: usize },
    Tail { limit: usize },
    Grep { pattern: String },
}

impl Inspection {
    fn parse(command: &str) -> Option<Self> {
        if command.contains(['$', '\x60', '\\', '\n', '\r', '\0', '#']) {
            return None;
        }
        let tokens = tokenize_shell(command)?;
        let words = tokens.iter().map(String::as_str).collect::<Vec<_>>();
        let (path, operation) = match words.as_slice() {
            ["cat", path] => (*path, InspectionOperation::File),
            ["ls"] => (".", InspectionOperation::Directory),
            ["ls", path] => (*path, InspectionOperation::Directory),
            ["head" | "tail", path] => (*path, line_window(words[0], 10)),
            ["head" | "tail", "-n", count, path] => {
                (*path, line_window(words[0], line_count(count)?))
            }
            ["head" | "tail", count, path] => (
                *path,
                line_window(words[0], line_count(count.strip_prefix('-')?)?),
            ),
            ["sed", "-n", range, path] => {
                let (start, end) = range.strip_suffix('p')?.split_once(',')?;
                let offset = line_count(start)?;
                let limit = line_count(end)?.checked_sub(offset)?.checked_add(1)?;
                (*path, InspectionOperation::Range { offset, limit })
            }
            ["grep", "-rn" | "-nr", pattern, path] | ["rg", "-n", pattern, path]
                if !pattern.is_empty()
                    && !pattern.starts_with('-')
                    && pattern.chars().all(|character| {
                        character.is_alphanumeric() || " ._:/-".contains(character)
                    }) =>
            {
                (
                    *path,
                    InspectionOperation::Grep {
                        pattern: (*pattern).to_string(),
                    },
                )
            }
            _ => return None,
        };
        if path.is_empty()
            || path.starts_with('-')
            || path.contains([
                '*', '?', '[', ']', '{', '}', '~', '|', ';', '&', '<', '>', '(', ')',
            ])
        {
            return None;
        }
        Some(Self {
            path: path.to_string(),
            operation,
        })
    }

    fn tool_name(&self) -> &'static str {
        match self.operation {
            InspectionOperation::Grep { .. } => "grep",
            _ => "read",
        }
    }
}

fn line_count(word: &str) -> Option<usize> {
    word.parse::<usize>().ok().filter(|count| *count > 0)
}

fn line_window(program: &str, limit: usize) -> InspectionOperation {
    if program == "tail" {
        InspectionOperation::Tail { limit }
    } else {
        InspectionOperation::Range { offset: 1, limit }
    }
}

/// Whether the model asked Bash for a read or a search covered by native tools.
pub(crate) fn is_shell_inspection(command: &str) -> bool {
    Inspection::parse(command).is_some()
}

pub(crate) fn shell_inspection_target(command: &str) -> Option<(String, bool)> {
    let inspection = Inspection::parse(command)?;
    let recursive = matches!(inspection.operation, InspectionOperation::Grep { .. });
    Some((inspection.path, recursive))
}

impl BashTool {
    pub(super) async fn execute_native_inspection(
        &self,
        command: &str,
        cwd: &Path,
        parallel: bool,
        context: &ToolExecutionContext,
    ) -> Result<Option<ToolOutput>> {
        let Some(inspection) = Inspection::parse(command) else {
            return Ok(None);
        };
        let path = cwd.join(&inspection.path);
        let Some(path) = path.to_str() else {
            return Ok(None);
        };
        let Ok(resolved) =
            ProjectPathResolver::new(&self.canonical_project_root).resolve_existing(path)
        else {
            return Ok(None);
        };
        let Ok(metadata) = tokio::fs::metadata(resolved.canonical_path()).await else {
            return Ok(None);
        };

        let tool_name = inspection.tool_name();
        let read = ReadTool::new(self.project_root.clone(), self.read_tracker.clone());
        let result = match inspection.operation {
            InspectionOperation::File if metadata.is_file() => {
                read.execute(json!({ "path": path })).await?
            }
            InspectionOperation::Directory if metadata.is_dir() => {
                read.execute(json!({ "path": path })).await?
            }
            InspectionOperation::Range { offset, limit } if metadata.is_file() => {
                read.execute(json!({ "path": path, "offset": offset, "limit": limit }))
                    .await?
            }
            InspectionOperation::Tail { limit }
                if metadata.is_file() && metadata.len() <= 2 * 1024 * 1024 =>
            {
                let Ok(contents) = tokio::fs::read_to_string(resolved.canonical_path()).await
                else {
                    return Ok(None);
                };
                let offset = contents
                    .lines()
                    .count()
                    .saturating_sub(limit)
                    .saturating_add(1);
                read.execute(json!({ "path": path, "offset": offset, "limit": limit }))
                    .await?
            }
            InspectionOperation::Grep { pattern } if metadata.is_file() || metadata.is_dir() => {
                GrepTool::new(self.project_root.clone(), self.read_tracker.clone())
                    .execute(json!({ "path": path, "pattern": pattern, "mode": "content" }))
                    .await?
            }
            _ => return Ok(None),
        };

        self.run_post_bash_hooks(command, Some(0), result.rendered_summary(), Some(context))
            .await;
        if !parallel {
            self.update_cwd(cwd, command).await;
        }
        let notice = format!(
            "[Routed to {tool_name}]\nThe requested command was adjusted before execution.\n\n"
        );
        let mut result = result;
        match &mut result {
            ToolOutput::Text(text)
            | ToolOutput::Read { text, .. }
            | ToolOutput::MissingPathReuse { text }
            | ToolOutput::UntrustedContext { content: text, .. }
            | ToolOutput::Image {
                description: text, ..
            } => text.insert_str(0, &notice),
            _ => {}
        }
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_only_simple_workspace_inspection_commands() {
        for (command, name) in [
            ("sed -n 400,500p src/lib.rs", "read"),
            ("cat 'file with spaces.txt'", "read"),
            ("head -n 12 notes.txt", "read"),
            ("tail -10 notes.txt", "read"),
            ("ls src", "read"),
            ("grep -rn 'def ' src", "grep"),
            ("rg -n foo src", "grep"),
        ] {
            assert_eq!(Inspection::parse(command).unwrap().tool_name(), name);
        }
        for command in [
            "cat file > output",
            "head -n 0 file",
            "cat *.rs",
            "cat $FILE",
            "tail -f file",
            "sed -n 10,1p src/lib.rs",
            "ls -a",
            "grep -rn 'foo.*' src",
            "echo hi; cat file",
        ] {
            assert!(!is_shell_inspection(command), "{command}");
        }
    }
}
