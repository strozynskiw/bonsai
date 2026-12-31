use std::collections::BTreeSet;
#[cfg(test)]
use std::time::{Duration, Instant};

use crate::tui::app::{ExecutionGroup, ToolActivity, ToolStatus};

use super::{
    CommandWorkflow, bash_command_from_args, classify_command_workflow, format_command_duration,
    primary_arg_value,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutionPhase {
    Inspect,
    Plan,
    Run,
    Edit,
    Verify,
    Recover,
    Denied,
    Summarize,
    Ask,
}

impl ExecutionPhase {
    const fn label(self) -> &'static str {
        match self {
            Self::Inspect => "Inspect",
            Self::Plan => "Plan",
            Self::Run => "Run",
            Self::Edit => "Edit",
            Self::Verify => "Verify",
            Self::Recover => "Recover",
            Self::Denied => "Denied",
            Self::Summarize => "Summarize",
            Self::Ask => "Ask",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExecutionGroupSemantics {
    phase: ExecutionPhase,
    total: usize,
    succeeded: usize,
    failed: usize,
    denied: usize,
    running: usize,
    read_files: BTreeSet<String>,
    edited_files: BTreeSet<String>,
    command_labels: Vec<String>,
    added_lines: usize,
    removed_lines: usize,
    duration: Option<String>,
}

impl ExecutionGroupSemantics {
    pub(super) fn summary(&self, hidden_tools: usize) -> String {
        let mut parts = Vec::new();
        parts.push(self.phase.label().to_string());
        parts.push(format!(
            "{} tool{}",
            self.total,
            if self.total == 1 { "" } else { "s" }
        ));

        if self.running > 0 {
            parts.push(format!("{} running", self.running));
        }
        // "Denied · 1 tool" already says it all.
        let denied = if self.phase == ExecutionPhase::Denied {
            0
        } else {
            self.denied
        };
        if self.failed > 0 || denied > 0 {
            let mut outcomes = vec![format!("{} ok", self.succeeded)];
            if self.failed > 0 {
                outcomes.push(format!("{} failed", self.failed));
            }
            if denied > 0 {
                outcomes.push(format!("{denied} denied"));
            }
            parts.push(outcomes.join(" / "));
        }
        if !self.read_files.is_empty() {
            parts.push(file_summary("read", &self.read_files));
        }
        if !self.edited_files.is_empty() {
            parts.push(file_summary("edited", &self.edited_files));
        }
        if !self.command_labels.is_empty() {
            let commands = command_summary(&self.command_labels);
            parts.push(if hidden_tools == self.total {
                commands
            } else {
                format!("cmds: {commands}")
            });
        }
        if self.added_lines > 0 || self.removed_lines > 0 {
            parts.push(format!("+{} -{}", self.added_lines, self.removed_lines));
        }
        if hidden_tools > 0 && hidden_tools < self.total {
            parts.push(format!(
                "+{} more {}",
                hidden_tools,
                if hidden_tools == 1 { "tool" } else { "tools" }
            ));
        }
        if let Some(duration) = &self.duration {
            parts.push(duration.clone());
        }
        parts.join(" · ")
    }
}

pub(super) fn summarize_group(group: &ExecutionGroup) -> ExecutionGroupSemantics {
    let (succeeded, unsuccessful, running, total) = group.tool_counts();
    let denied = group.denied_count();
    let failed = unsuccessful.saturating_sub(denied);
    let mut read_files = BTreeSet::new();
    let mut edited_files = BTreeSet::new();
    let mut command_labels = Vec::new();
    let mut has_edit = false;
    let mut has_command = false;
    let mut has_verify = false;
    let mut has_plan = false;
    let mut all_summary = !group.tools.is_empty();
    let mut all_questions = !group.tools.is_empty();
    let mut changes = std::collections::BTreeMap::new();

    for activity in &group.tools {
        let class = classify_activity(activity);
        // A pending edit may be the current phase, but its arguments
        // alone are not evidence that the file has been changed.
        let succeeded_call = matches!(activity.status, ToolStatus::Succeeded);
        has_edit |=
            class.has_edit && (succeeded_call || matches!(activity.status, ToolStatus::Running));
        has_verify |= class.has_verify;
        has_plan |= super::plan_action(&activity.name, "").is_some();
        has_command |= class.has_command;
        all_summary &= class.is_summary;
        all_questions &= activity.name == "question";

        if succeeded_call
            && activity.file_read().is_some()
            && let Some(path) = path_arg(&activity.arguments)
        {
            read_files.insert(path);
        }
        if let Some(diff) = activity.recorded_changes() {
            for file in diff.files() {
                edited_files.insert(file.path.clone());
                changes
                    .entry(&file.path)
                    .or_insert_with(crate::diff::NetChange::default)
                    .push(file);
            }
        } else if succeeded_call
            && matches!(activity.name.as_str(), "edit" | "write")
            && let Some(path) = path_arg(&activity.arguments)
        {
            edited_files.insert(path);
        }

        if activity.name == "bash"
            && let Some(command) = bash_command_from_args(&activity.arguments)
        {
            // Workflow-aware names ("test", "lint") win; a plain shell call falls
            // back to the program it ran instead of the generic "bash".
            if let Some(workflow) = classify_command_workflow(&command) {
                push_unique(&mut command_labels, workflow.label().to_owned());
            } else {
                // A chain (`ls && git status`) lists every program it ran.
                for segment in command_segments(&command) {
                    push_unique(&mut command_labels, command_label(segment));
                }
            }
        }
    }

    // A group that only asked the user is neither inspection nor recovery,
    // even when the question was cancelled.
    let phase = if all_questions {
        ExecutionPhase::Ask
    } else if denied > 0 && denied == total {
        ExecutionPhase::Denied
    } else if has_edit {
        ExecutionPhase::Edit
    } else if has_verify {
        ExecutionPhase::Verify
    } else if failed > 0 {
        ExecutionPhase::Recover
    } else if has_command {
        ExecutionPhase::Run
    } else if has_plan {
        ExecutionPhase::Plan
    } else if all_summary {
        ExecutionPhase::Summarize
    } else {
        ExecutionPhase::Inspect
    };

    let totals = crate::diff::DiffStats::total(changes.values().map(crate::diff::NetChange::stats))
        .unwrap_or_default();
    ExecutionGroupSemantics {
        phase,
        total,
        succeeded,
        failed,
        denied,
        running,
        read_files,
        edited_files,
        command_labels,
        added_lines: totals.added,
        removed_lines: totals.removed,
        duration: group_duration(group),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActivityClass {
    has_command: bool,
    has_edit: bool,
    has_verify: bool,
    is_summary: bool,
}

fn classify_activity(activity: &ToolActivity) -> ActivityClass {
    let mut class = ActivityClass {
        has_command: activity.name == "bash",
        has_edit: matches!(activity.name.as_str(), "edit" | "write") || activity.diff.is_some(),
        has_verify: matches!(activity.name.as_str(), "diagnostics"),
        is_summary: activity.is_task_update() || activity.name == "set_session_title",
    };

    if activity.name == "bash"
        && let Some(command) = bash_command_from_args(&activity.arguments)
    {
        let analysis = crate::tool::analyze_bash_command(&command);
        class.has_edit |= crate::tool::bash_writes_files(&analysis);
        class.has_command =
            crate::tool::classify_bash(&analysis) != crate::tool::RiskTier::ReadOnly;
        let Some(workflow) = classify_command_workflow(&command) else {
            return class;
        };
        class.has_verify = matches!(
            workflow,
            CommandWorkflow::Lint
                | CommandWorkflow::Test
                | CommandWorkflow::Build
                | CommandWorkflow::Check
                | CommandWorkflow::Git
        );
        class.has_edit |=
            matches!(workflow, CommandWorkflow::Format) && !command.contains("--check");
    }

    class
}

fn path_arg(arguments: &str) -> Option<String> {
    for key in ["file_path", "path"] {
        if let Some((found_key, value)) = primary_arg_value(arguments)
            && found_key == key
            && !value.is_empty()
        {
            return Some(value);
        }
    }
    None
}

/// Wall spans include gaps and approval waits. A sum double-counts concurrent
/// commands. Count only the union of the recorded command intervals.
fn group_duration(group: &ExecutionGroup) -> Option<String> {
    let mut intervals = Vec::new();
    for tool in &group.tools {
        if tool.is_command() {
            intervals.push(tool.command_interval()?);
        }
    }
    if intervals.is_empty() {
        return None;
    }
    let mixed = intervals.len() != group.tools.len();
    intervals.sort_unstable_by_key(|interval| interval.start);
    let mut through = 0;
    let mut millis = 0;
    for interval in intervals {
        millis += interval.end.saturating_sub(interval.start.max(through));
        through = through.max(interval.end);
    }
    let duration = format_command_duration(millis);
    Some(if mixed {
        format!("commands {duration}")
    } else {
        duration
    })
}

/// The simple commands of a shell chain or pipeline, split on `&&`, `||`,
/// `;`, `|` and newlines (a lone `&`, as in `2>&1`, does not split). Quoting
/// is not parsed: this only feeds a display label.
fn command_segments(command: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let bytes = command.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let separator = match bytes[index] {
            b'&' if bytes.get(index + 1) == Some(&b'&') => 2,
            b'|' if bytes.get(index + 1) == Some(&b'|') => 2,
            b'|' | b';' | b'\n' => 1,
            _ => 0,
        };
        if separator > 0 {
            segments.push(&command[start..index]);
            index += separator;
            start = index;
        } else {
            index += 1;
        }
    }
    segments.push(&command[start..]);
    segments
        .into_iter()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// Short, human label for a shell command: the program, plus its subcommand
/// for the usual multiplexers (`cargo test`, `git status`).
fn command_label(command: &str) -> String {
    let mut tokens = command.split_whitespace();
    let Some(program) = tokens.next() else {
        return "bash".to_string();
    };
    let program = program.rsplit('/').next().unwrap_or(program);
    let multiplexer = matches!(
        program,
        "cargo" | "git" | "npm" | "pnpm" | "yarn" | "go" | "make" | "just" | "docker" | "gh"
    );
    match tokens.next() {
        Some(sub) if multiplexer && !sub.starts_with('-') => format!("{program} {sub}"),
        _ => program.to_string(),
    }
}

/// Render a path relative to the process working directory (the project root
/// in normal use); fall back to the original text.
fn project_relative(path: &str) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            std::path::Path::new(path)
                .strip_prefix(&cwd)
                .ok()
                .map(|relative| relative.display().to_string())
        })
        .filter(|relative| !relative.is_empty())
        .unwrap_or_else(|| path.to_string())
}

fn file_summary(verb: &str, files: &BTreeSet<String>) -> String {
    if files.len() == 1
        && let Some(path) = files.iter().next()
    {
        let path = project_relative(path);
        let path = crate::redact::redact(&path).replace(char::is_control, " ");
        return format!(
            "{verb} {}",
            crate::tui::widgets::text::path_heading(&path, 48)
        );
    }
    format!("{verb} {}", plural_count(files.len(), "file", "files"))
}

fn command_summary(labels: &[String]) -> String {
    let shown = labels.iter().take(2).cloned().collect::<Vec<_>>();
    let mut summary = shown.join(", ");
    let hidden = labels.len().saturating_sub(shown.len());
    if hidden > 0 {
        summary.push_str(&format!(" +{hidden}"));
    }
    summary
}

fn plural_count(count: usize, singular: &str, plural: &str) -> String {
    format!("{} {}", count, if count == 1 { singular } else { plural })
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_label_names_program_and_subcommand() {
        assert_eq!(command_label("ls -la && git status"), "ls");
        assert_eq!(command_label("cargo test --locked"), "cargo test");
        assert_eq!(command_label("/usr/bin/git -C x log"), "git");
        assert_eq!(command_label("   "), "bash");
    }

    fn activity(name: &str, arguments: &str, status: ToolStatus) -> ToolActivity {
        let started_at = Instant::now();
        ToolActivity {
            id: format!("call-{name}"),
            name: name.to_string(),
            arguments: arguments.to_string(),
            delegated_model: None,
            tool_result: None,
            status,
            result: Some("result".to_string()),
            diff: None,
            started_at,
            finished_at: Some(started_at),
            timing: Default::default(),
        }
    }

    fn group(tools: Vec<ToolActivity>) -> ExecutionGroup {
        ExecutionGroup {
            id: 1,
            finished_at: Some(Instant::now()),
            tools,
        }
    }

    #[test]
    fn shell_phase_describes_redirects_and_unknown_commands() {
        for (command, status, expected) in [
            ("echo hello", ToolStatus::Succeeded, ExecutionPhase::Inspect),
            (
                "cat src/info.txt",
                ToolStatus::Succeeded,
                ExecutionPhase::Inspect,
            ),
            (
                "echo wpis >> licznik.txt",
                ToolStatus::Succeeded,
                ExecutionPhase::Edit,
            ),
            (
                "echo wpis >> licznik.txt",
                ToolStatus::Failed,
                ExecutionPhase::Recover,
            ),
            ("custom-program", ToolStatus::Succeeded, ExecutionPhase::Run),
        ] {
            let args = serde_json::json!({"command":command}).to_string();
            assert_eq!(
                summarize_group(&group(vec![activity("bash", &args, status)])).phase,
                expected,
                "{command}"
            );
        }
    }

    #[test]
    fn chained_commands_list_every_program() {
        let summary = summarize_group(&group(vec![activity(
            "bash",
            r#"{"command":"ls -la && git status | head; cargo test 2>&1"}"#,
            ToolStatus::Succeeded,
        )]))
        .summary(0);
        assert!(summary.contains("cmds: ls, git status +2"), "{summary}");
    }

    #[test]
    fn only_completed_changes_are_summarized_as_edited() {
        let summary = summarize_group(&group(vec![
            activity("edit", r#"{"path":"pending.rs"}"#, ToolStatus::Running),
            activity("write", r#"{"path":"aborted.rs"}"#, ToolStatus::Interrupted),
            activity("edit", r#"{"path":"done.rs"}"#, ToolStatus::Succeeded),
        ]))
        .summary(0);
        assert!(summary.contains("edited done.rs"), "{summary}");
        assert!(
            !summary.contains("pending.rs") && !summary.contains("aborted.rs"),
            "{summary}"
        );
    }

    #[test]
    fn failed_or_denied_calls_are_not_reported_as_done_work() {
        let summary = summarize_group(&group(vec![
            activity("edit", r#"{"file_path":"src/nope.rs"}"#, ToolStatus::Failed),
            activity("read", r#"{"file_path":"src/gone.rs"}"#, ToolStatus::Failed),
        ]))
        .summary(0);
        assert!(!summary.contains("edited"), "{summary}");
        assert!(!summary.contains("read "), "{summary}");
        assert!(summary.starts_with("Recover"), "{summary}");
    }

    #[test]
    fn a_refused_call_is_denied_not_failed() {
        let denied = || {
            let mut call = activity("bash", r#"{"command":"python3 x.py"}"#, ToolStatus::Failed);
            let mut result = crate::protocol::ToolResult::legacy(
                "denied".into(),
                crate::protocol::ToolExecutionStatus::Failed,
            );
            result.denied_request_id = Some(1);
            call.tool_result = Some(Box::new(result));
            call
        };
        let read = |status| activity("read", r#"{"file_path":"a.rs"}"#, status);
        let summary = |tools| summarize_group(&group(tools)).summary(0);

        let alone = summary(vec![denied()]);
        assert!(alone.starts_with("Denied · 1 tool"), "{alone}");
        assert!(
            !alone.contains("ok") && !alone.contains("failed"),
            "{alone}"
        );

        let mixed = summary(vec![read(ToolStatus::Succeeded), denied()]);
        assert!(mixed.contains("1 ok / 1 denied"), "{mixed}");
        assert!(
            !mixed.contains("failed") && !mixed.contains("Recover"),
            "{mixed}"
        );

        let both = summary(vec![read(ToolStatus::Failed), denied()]);
        assert!(both.contains("0 ok / 1 failed / 1 denied"), "{both}");
        assert!(both.starts_with("Recover"), "{both}");
    }

    #[test]
    fn todowrite_counts_as_bookkeeping() {
        let summary = summarize_group(&group(vec![activity(
            "todowrite",
            r#"{"todos":[]}"#,
            ToolStatus::Succeeded,
        )]))
        .summary(0);
        assert!(summary.starts_with("Summarize"), "{summary}");
    }

    #[test]
    fn a_question_only_group_is_labelled_ask() {
        for status in [ToolStatus::Succeeded, ToolStatus::Failed] {
            let summary = summarize_group(&group(vec![activity(
                "question",
                r#"{"question":"Which?","options":[]}"#,
                status,
            )]))
            .summary(0);
            assert!(summary.starts_with("Ask"), "{status:?}: {summary}");
        }
    }

    #[test]
    fn command_execution_time_excludes_legacy_read_groups() {
        let started_at = Instant::now();
        let group = ExecutionGroup {
            id: 1,
            finished_at: Some(started_at + Duration::from_millis(250)),
            tools: vec![ToolActivity {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("ok".to_string()),
                diff: None,
                started_at,
                finished_at: Some(started_at + Duration::from_millis(250)),
                timing: Default::default(),
            }],
        };

        let summary = summarize_group(&group).summary(0);

        assert!(!summary.contains("250"), "{summary}");
    }

    #[test]
    fn keeps_short_group_duration_quiet() {
        let started_at = Instant::now();
        let group = ExecutionGroup {
            id: 1,
            finished_at: Some(started_at + Duration::from_millis(20)),
            tools: vec![ToolActivity {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("ok".to_string()),
                diff: None,
                started_at,
                finished_at: Some(started_at + Duration::from_millis(20)),
                timing: Default::default(),
            }],
        };

        let summary = summarize_group(&group).summary(0);

        assert!(!summary.contains("20"), "{summary}");
    }
}
