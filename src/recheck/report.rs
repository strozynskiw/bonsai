//! What a reviewer needs to accept or reject a delivered commit.

use serde::Serialize;

use super::{CheckOutcome, code_span, command_label, scoped_label, short_commit};
use crate::session_export::{ExportFormat, redact_value, sanitize};
use crate::verification::{FinalResult, one_line};

/// Files listed in Markdown; JSON has all of them.
const MAX_LISTED_FILES: usize = 50;
/// Characters of a command shown in the table.
const MAX_COMMAND_CHARS: usize = 60;

/// One delivered commit with both results of its checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Report {
    pub session_id: i64,
    pub title: String,
    pub branch: String,
    pub commit: String,
    /// The commit the change starts from.
    pub base: String,
    pub pull_request_url: Option<String>,
    pub usage: Usage,
    pub files: Vec<ChangedFile>,
    pub checks: Vec<ReportedCheck>,
    /// What this report cannot vouch for.
    pub open_points: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Usage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// Missing when part of the session has no known price.
    pub cost_micros: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ChangedFile {
    pub path: String,
    /// Missing for binary files.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ReportedCheck {
    pub command: String,
    /// Relative to the project. Omitted for the normal project check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// What it said when the agent finished, if it ran.
    pub when_finished: Option<FinalResult>,
    /// What it said on a clean copy, if it ran there.
    pub clean_copy: Option<CleanResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CleanResult {
    pub outcome: CheckOutcome,
    /// The copied commit. An older one says nothing about this report's.
    pub commit: String,
    /// Output of a failed check, or why it did not run.
    pub detail: Option<String>,
}

impl Report {
    /// The whole report, redacted.
    pub(crate) fn render(&self, format: ExportFormat) -> String {
        match format {
            ExportFormat::Markdown => sanitize(&self.markdown()),
            ExportFormat::Json => {
                let mut value = serde_json::json!(self);
                redact_value(&mut value);
                format!("{value:#}\n")
            }
        }
    }

    fn markdown(&self) -> String {
        let commit = short_commit(&self.commit);
        let mut out = format!("# {}\n\n", one_line(&self.title));
        out.push_str(&format!("- Session: {}\n", self.session_id));
        out.push_str(&format!(
            "- Commit: `{commit}` on {}, from `{}`\n",
            code_span(&self.branch),
            short_commit(&self.base)
        ));
        if let Some(url) = &self.pull_request_url {
            out.push_str(&format!("- Pull request: {url}\n"));
        }
        if let Some(cost) = self.usage.cost_micros {
            out.push_str(&format!("- Cost: ${:.4}\n", cost as f64 / 1_000_000.0));
        }
        out.push_str(&format!(
            "- Tokens: {} in, {} out\n",
            self.usage.prompt_tokens, self.usage.completion_tokens
        ));

        out.push_str("\n## Changed files\n\n");
        for file in self.files.iter().take(MAX_LISTED_FILES) {
            let size = match (file.added, file.removed) {
                (Some(added), Some(removed)) => format!("+{added} −{removed}"),
                _ => "binary".to_string(),
            };
            out.push_str(&format!("- {} {size}\n", code_span(&file.path)));
        }
        if let Some(more @ 1..) = self.files.len().checked_sub(MAX_LISTED_FILES) {
            out.push_str(&format!("- and {more} more\n"));
        }

        out.push_str("\n## Checks\n\n");
        if self.checks.is_empty() {
            out.push_str("None.\n");
        } else {
            self.markdown_checks(&mut out);
        }

        if !self.open_points.is_empty() {
            out.push_str("\n## Not certain\n\n");
            for point in &self.open_points {
                out.push_str(&format!("- {}\n", one_line(point)));
            }
        }
        out
    }

    fn markdown_checks(&self, out: &mut String) {
        let mut rows = vec![[
            "Check".to_string(),
            "When the agent finished".to_string(),
            format!("Clean copy of {}", short_commit(&self.commit)),
        ]];
        rows.extend(self.checks.iter().map(|check| {
            [
                // A pipe would end the cell, even inside a code span.
                code_span(&shortened(&scoped_label(
                    &check.command,
                    check.directory.as_deref(),
                )))
                .replace('|', "\\|"),
                match check.when_finished {
                    Some(FinalResult::Passed) => "passed",
                    Some(FinalResult::Failed) => "failed",
                    Some(FinalResult::Blocked) => "final files unverified",
                    Some(FinalResult::FilesChanged) => "out of date: files changed later",
                    None => "did not run",
                }
                .to_string(),
                match &check.clean_copy {
                    Some(clean) if clean.commit == self.commit => clean.outcome.label().to_string(),
                    Some(clean) => format!("out of date: ran on {}", short_commit(&clean.commit)),
                    None => "did not run".to_string(),
                },
            ]
        }));
        // Lined up, so it also reads well in a terminal.
        let widths = [0, 1, 2].map(|column| {
            rows.iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or_default()
        });
        for (index, row) in rows.iter().enumerate() {
            for (cell, width) in row.iter().zip(widths) {
                out.push_str(&format!("| {cell:<width$} "));
            }
            out.push_str("|\n");
            if index == 0 {
                for width in widths {
                    out.push_str(&format!("| {} ", "-".repeat(width)));
                }
                out.push_str("|\n");
            }
        }
        for check in &self.checks {
            let Some(clean) = &check.clean_copy else {
                continue;
            };
            let Some(detail) = clean.detail.as_deref().filter(|text| !text.is_empty()) else {
                continue;
            };
            // Longer than any fence the output holds.
            let longest = detail
                .split(|character| character != '`')
                .map(str::len)
                .max()
                .unwrap_or_default();
            let fence = "`".repeat(longest.max(2) + 1);
            out.push_str(&format!(
                "\n{} {} on the clean copy:\n\n{fence}text\n{detail}\n{fence}\n",
                code_span(&command_label(&check.command)),
                clean.outcome.label(),
            ));
        }
    }
}

fn shortened(command: &str) -> String {
    match command.char_indices().nth(MAX_COMMAND_CHARS) {
        Some((end, _)) => format!("{}…", &command[..end]),
        None => command.to_string(),
    }
}
