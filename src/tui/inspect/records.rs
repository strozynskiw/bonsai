//! Build a read-only index of retained evidence. Never resolve a recorded
//! path against the live filesystem or attribute a shell write to an edit.
use crate::diff::{DiffHunk, DiffLineKind, DiffStats, FileDiff};
use crate::tui::app::{AppState, ToolActivity, ToolStatus, TranscriptItem};
use crate::tui::transcript::FileRead;
use crate::tui::widgets::{sidebar, text::FileLabels};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Task,
    Patch,
    Result,
    Read { failed: bool, tool: FileRead },
    Failure,
    FailedEdit,
    FailedWrite,
    Message,
    Report,
    Check,
    Job,
    Agent,
    Queue,
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Tasks,
    Files,
    Checks,
    Results,
    Background,
    Queue,
}

impl Kind {
    pub(super) fn failed(self) -> bool {
        matches!(
            self,
            Self::Failure | Self::FailedEdit | Self::FailedWrite | Self::Read { failed: true, .. }
        )
    }

    pub(super) fn has_path(self) -> bool {
        self == Self::Patch || self.file_label().is_some()
    }

    pub(super) fn file_label(self) -> Option<&'static str> {
        match self {
            Self::Read { tool, .. } => Some(tool.label()),
            Self::FailedEdit => Some("Edit"),
            Self::FailedWrite => Some("Write"),
            _ => None,
        }
    }

    pub(super) fn section(self) -> Section {
        match self {
            Self::Task => Section::Tasks,
            Self::Patch => Section::Files,
            Self::Check => Section::Checks,
            Self::Agent | Self::Job => Section::Background,
            Self::Queue => Section::Queue,
            _ => Section::Results,
        }
    }
}

impl Section {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Tasks => "Tasks",
            Self::Files => "Files",
            Self::Checks => "Checks",
            Self::Results => "Results",
            Self::Background => "Jobs",
            Self::Queue => "Queue",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub text: String,
    pub kind: Option<DiffLineKind>,
    pub old: Option<u32>,
    pub new: Option<u32>,
}

impl Row {
    pub(super) fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            kind: None,
            old: None,
            new: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Document {
    pub kind: Kind,
    pub title: String,
    pub summary: String,
    pub compact: Option<String>,
    pub rows: Vec<Row>,
    pub hunks: Vec<usize>,
    /// Both panes map back to the original unified patch. A resize only
    /// changes this projection, never the source line used by copy or Ask.
    pub pairs: Vec<[Option<usize>; 2]>,
    pub pair_for_line: Vec<usize>,
    pub patch_width: usize,
    pub alternate: Option<usize>,
    pub request: Option<usize>,
    pub note: Option<String>,
}

impl Document {
    pub(super) fn matches_title(&self, needle: &str) -> bool {
        self.title.to_lowercase().contains(needle)
            // Match complete outcomes so a single letter does not pull in every failure.
            || (self.kind.failed() && self.summary == needle)
            || self.kind.file_label().is_some_and(|label| label.to_ascii_lowercase().contains(needle))
            || matches!(self.kind, Kind::Read { tool, .. } if tool.name().contains(needle)
                || self.compact.as_ref().is_some_and(|s| s.to_lowercase().contains(needle)))
    }

    pub(super) fn text(kind: Kind, title: &str, body: &str, summary: &str) -> Self {
        let body = clean(body);
        let mut rows: Vec<_> = body.lines().map(Row::plain).collect();
        if rows.is_empty() {
            rows.push(Row::plain("No output retained."));
        }
        Self {
            kind,
            title: single_line(title),
            summary: single_line(summary),
            compact: None,
            rows,
            hunks: Vec::new(),
            pairs: Vec::new(),
            pair_for_line: Vec::new(),
            patch_width: 0,
            alternate: None,
            request: None,
            note: None,
        }
    }

    fn patch(
        diff: &FileDiff,
        root: &std::path::Path,
        request: Option<usize>,
        tool: &ToolActivity,
        edit: usize,
    ) -> Self {
        let title = crate::tui::widgets::text::project_path(&diff.path, root);
        let mut doc = Self::patch_rows(
            title,
            &diff.hunks,
            diff.truncated,
            "No text hunk retained for this edit.",
        );
        doc.request = request;
        doc.note = change_note(tool);
        doc.compact = Some(format!(
            "#{edit} +{} -{}{}",
            diff.added_lines,
            diff.removed_lines,
            if diff.truncated { " partial" } else { "" }
        ));
        doc.summary = format!(
            "Edit {edit} · {}{} +{} -{}{}",
            match diff.status {
                crate::diff::DiffStatus::Created => "created",
                crate::diff::DiffStatus::Modified => "modified",
                crate::diff::DiffStatus::Deleted => "deleted",
            },
            if tool.diff.is_none() {
                " by a command"
            } else {
                ""
            },
            diff.added_lines,
            diff.removed_lines,
            if diff.truncated { " · partial" } else { "" }
        );
        doc
    }

    fn overall(title: &str, files: &[&FileDiff], stats: Option<DiffStats>) -> Self {
        let patch = stats.and_then(|total| crate::diff::overall_hunks(files, total));
        let empty = if patch.is_none() {
            "Overall patch unavailable. Press e to review individual edits."
        } else {
            "No net line changes."
        };
        let mut doc = Self::patch_rows(title, patch.as_deref().unwrap_or_default(), false, empty);
        let counts = match stats {
            Some(stats) => format!("+{} -{}", stats.added, stats.removed),
            None => "unavailable".into(),
        };
        doc.summary = format!("Overall · {} edits · {counts}", files.len());
        doc.compact = Some(format!("Overall {counts}"));
        doc
    }

    fn patch_rows(title: &str, patch: &[DiffHunk], truncated: bool, empty: &str) -> Self {
        let mut rows = Vec::new();
        let mut hunks = Vec::new();
        for hunk in patch {
            hunks.push(rows.len());
            rows.push(Row::plain(&format!(
                "@@ -{} +{} @@",
                hunk.old_start, hunk.new_start
            )));
            rows.extend(hunk.lines.iter().map(|line| {
                Row {
                    text: clean(&line.content)
                        .trim_end_matches(['\n', '\r'])
                        .replace('\n', "↵"),
                    kind: Some(line.kind),
                    old: line.old_line,
                    new: line.new_line,
                }
            }));
        }
        if rows.is_empty() {
            rows.push(Row::plain(empty));
        }
        if truncated {
            rows.push(Row::plain("… Patch truncated at capture."));
        }
        let pairs = aligned_rows(&rows);
        let mut pair_for_line = vec![0; rows.len()];
        for (index, pair) in pairs.iter().enumerate() {
            for &line in pair.iter().flatten() {
                pair_for_line[line] = index;
            }
        }
        Self {
            pairs,
            pair_for_line,
            alternate: None,
            patch_width: rows
                .iter()
                .map(|row| super::display_width(&row.text))
                .max()
                .unwrap_or(0),
            rows,
            hunks,
            kind: Kind::Patch,
            title: single_line(title),
            compact: None,
            summary: String::new(),
            request: None,
            note: None,
        }
    }
}

/// Pair deletions and additions within one contiguous change only.
/// Context and hunk headers are shared boundaries, even in partial diffs.
fn aligned_rows(rows: &[Row]) -> Vec<[Option<usize>; 2]> {
    use DiffLineKind::{Added, Removed};
    let mut pairs = Vec::new();
    let mut at = 0;
    while at < rows.len() {
        if !matches!(rows[at].kind, Some(Added | Removed)) {
            pairs.push([Some(at); 2]);
            at += 1;
            continue;
        }
        let start = at;
        while at < rows.len() && matches!(rows[at].kind, Some(Added | Removed)) {
            at += 1;
        }
        let mut old = (start..at).filter(|&i| rows[i].kind == Some(Removed));
        let mut new = (start..at).filter(|&i| rows[i].kind == Some(Added));
        loop {
            let pair = [old.next(), new.next()];
            if pair == [None, None] {
                break;
            }
            pairs.push(pair);
        }
    }
    pairs
}

fn clean(text: &str) -> String {
    let mut value = crate::redact::redact(text).into_owned();
    value.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    value
}

pub(super) fn single_line(text: &str) -> String {
    clean(text).replace(['\n', '\t'], " ")
}

/// A failed request identifies its intended path, never a changed file.
fn failed_mutation(tool: &ToolActivity, root: &std::path::Path) -> Option<(Kind, String)> {
    let kind = match tool.name.as_str() {
        "edit" => Kind::FailedEdit,
        "write" => Kind::FailedWrite,
        _ => return None,
    };
    let args: serde_json::Value = serde_json::from_str(&tool.arguments).ok()?;
    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))?
        .as_str()?;
    let path = single_line(crate::tui::widgets::text::project_path(path, root));
    (!path.trim().is_empty()).then_some((kind, path))
}

/// Optional, operation-wide annotation. No inference from command results,
/// model scratch work, nearby assistant text, or the current file.
pub(crate) fn change_note(tool: &ToolActivity) -> Option<String> {
    if !matches!(tool.name.as_str(), "edit" | "write")
        || !tool.accepted_edit()
        || !tool.arguments.contains("\"change_note\"")
    {
        return None;
    }
    #[derive(serde::Deserialize)]
    struct Note<'a> {
        #[serde(borrow)]
        change_note: std::borrow::Cow<'a, str>,
    }
    let note: Note<'_> = serde_json::from_str(&tool.arguments).ok()?;
    let text = note.change_note.trim();
    if text.is_empty() || text.len() > 600 {
        return None;
    }
    Some(single_line(text))
}

/// Session-local identities for rows whose contents, title or order can
/// change between inspections. Never use a display label to link a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Origin {
    Command(String, std::time::Instant),
    Check(i64, usize),
    Job(String, String),
    Agent(String, std::time::SystemTime),
    Queued(u64),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Catalog {
    pub origins: BTreeMap<usize, Origin>,
    pub docs: Vec<Document>,
    /// Individual receipts in chronological order, then the overall view for multi-edit files.
    pub files: BTreeMap<String, Vec<usize>>,
    pub labels: FileLabels,
    pub work: Vec<usize>,
    pub selected: Option<usize>,
    pub sections: Vec<(Section, usize)>,
    pub totals: BTreeMap<usize, String>,
    pub comparisons: BTreeMap<usize, super::checks::Comparison>,
    pub check_outputs: BTreeMap<usize, usize>,
    pub workspace: Option<usize>,
    pub edits: BTreeMap<usize, super::EditId>,
}

impl Catalog {
    pub fn from_session(app: &AppState, selected: Option<&ToolActivity>, search: bool) -> Self {
        let mut catalog = Self::default();
        for task in sidebar::viewed_todo_items(app).iter() {
            let status = match task.status {
                crate::todo::TodoStatus::InProgress => "active",
                crate::todo::TodoStatus::Completed => "done",
                crate::todo::TodoStatus::Pending => "pending",
                crate::todo::TodoStatus::Cancelled => "cancelled",
            };
            catalog.work.push(catalog.docs.len());
            catalog.docs.push(Document::text(
                Kind::Task,
                &task.content,
                &task.content,
                status,
            ));
        }
        let mut agents = Vec::new();
        let mut request = None;
        let mut results = Vec::new();
        let mut checks = Vec::new();
        let mut commands = BTreeMap::new();
        let mut history: BTreeMap<&str, Vec<&FileDiff>> = BTreeMap::new();
        let mut edit = 0;
        let mut seen = std::collections::HashSet::new();
        for item in app.transcript.as_slice() {
            let tools = match item {
                TranscriptItem::UserMessage { text }
                | TranscriptItem::UserImageMessage { text, .. }
                | TranscriptItem::ReviewMessage { text, .. } => {
                    seen.clear();
                    request = Some(catalog.docs.len());
                    catalog
                        .docs
                        .push(Document::text(Kind::Message, "You", text, ""));
                    continue;
                }
                TranscriptItem::FollowUpMessage(message)
                    if message.state == crate::protocol::FollowUpState::Delivered =>
                {
                    seen.clear();
                    request = Some(catalog.docs.len());
                    catalog
                        .docs
                        .push(Document::text(Kind::Message, "You", &message.text, ""));
                    continue;
                }
                TranscriptItem::AssistantMessage { text } if search && !item.is_suppressed() => {
                    catalog
                        .docs
                        .push(Document::text(Kind::Message, "Bonsai", text, ""));
                    continue;
                }
                TranscriptItem::CompletionReport(report) => {
                    if let Some(run) = &report.verification {
                        checks.push(run);
                    }
                    results.push(catalog.docs.len());
                    catalog.docs.push(Document::text(
                        Kind::Report,
                        "Completion report",
                        &report.render_compact(),
                        "recorded",
                    ));
                    continue;
                }
                TranscriptItem::CommandOutput { text, .. } if search && !item.is_suppressed() => {
                    catalog
                        .docs
                        .push(Document::text(Kind::Message, "Output", text, ""));
                    continue;
                }
                TranscriptItem::ToolActivity(tool) => std::slice::from_ref(tool),
                TranscriptItem::ExecutionGroup(group) => &group.tools[..],
                _ => continue,
            };
            for tool in tools {
                if let Some(diff) = tool.recorded_changes()
                    && (tool.id.is_empty() || seen.insert(tool.id.as_str()))
                {
                    let index = catalog.docs.len();
                    if selected.is_some_and(|t| std::ptr::eq(t, tool)) {
                        catalog.selected = Some(index);
                    }
                    edit += 1;
                    for (file_index, file) in diff.files().enumerate() {
                        history.entry(&file.path).or_default().push(file);
                        catalog.edits.insert(
                            catalog.docs.len(),
                            super::EditId {
                                tool: tool.id.clone(),
                                started: tool.started_at,
                                file_index,
                                overall: false,
                            },
                        );
                        catalog
                            .files
                            .entry(file.path.clone())
                            .or_default()
                            .push(catalog.docs.len());
                        catalog.docs.push(Document::patch(
                            file,
                            &app.workspace.project_root,
                            request,
                            tool,
                            edit,
                        ));
                    }
                }
                if !search && tool.name == "agent" {
                    agents.push(tool);
                    continue;
                }
                let failed = matches!(tool.status, ToolStatus::Failed | ToolStatus::Interrupted);
                if failed || ((search || tool.name == "bash") && tool.result.is_some()) {
                    let status = if let Some(label) = tool.failure_label() {
                        label
                    } else if let Some(crate::protocol::ToolResultContent::Command {
                        exit_code: Some(code),
                        ..
                    }) = tool.tool_result.as_ref().map(|r| &r.content)
                    {
                        format!("exit {code}")
                    } else {
                        tool.status.as_db_str().to_string()
                    };
                    let source = crate::tui::widgets::text::ReadTarget::from_tool(
                        tool,
                        &app.workspace.project_root,
                    );
                    let kind = if let Some(read) = &source {
                        Kind::Read {
                            failed,
                            tool: read.tool,
                        }
                    } else if failed {
                        Kind::Failure
                    } else {
                        Kind::Result
                    };
                    if failed || tool.name == "bash" {
                        results.push(catalog.docs.len());
                    }
                    catalog.origins.insert(
                        catalog.docs.len(),
                        Origin::Command(tool.id.clone(), tool.started_at),
                    );
                    let (body, summary) = match crate::tui::widgets::command::grep_result(tool) {
                        Some(matches) => (
                            crate::tui::widgets::command::clean_output(matches),
                            "Untrusted search results",
                        ),
                        None => (
                            crate::tui::widgets::command::retained_result(tool),
                            status.as_str(),
                        ),
                    };
                    let mut doc = Document::text(
                        kind,
                        source
                            .as_ref()
                            .map_or(tool.name.as_str(), |read| &read.path),
                        &body,
                        summary,
                    );
                    if let Some(read) = source {
                        doc.compact = Some(read.scope);
                    } else if failed
                        && let Some((kind, path)) =
                            failed_mutation(tool, &app.workspace.project_root)
                    {
                        doc.kind = kind;
                        doc.title = path;
                    }
                    if let Some(search) = crate::tui::widgets::text::SearchTarget::from_tool(tool) {
                        doc.title = format!("{} {}{}", tool.name, search.query, search.scope);
                    }
                    if tool.name == "bash"
                        && let Ok(args) = serde_json::from_str::<serde_json::Value>(&tool.arguments)
                        && let Some(command) = args.get("command").and_then(|v| v.as_str())
                    {
                        doc.title = format!("$ {}", single_line(command));
                        let success = tool.status == ToolStatus::Succeeded
                            && matches!(status.as_str(), "exit 0" | "succeeded");
                        let mut label = if success { "✓".to_owned() } else { status };
                        if let Some(elapsed) = crate::tui::widgets::transcript::tool_duration(tool)
                        {
                            label.push_str(if success { " " } else { " · " });
                            label.push_str(&elapsed);
                        }
                        catalog.totals.insert(catalog.docs.len(), label);
                        if !tool.id.is_empty() {
                            // Multiple candidates with the same wire ID must never
                            // send a check to an unrelated invocation.
                            commands
                                .entry(tool.id.as_str())
                                .and_modify(|entry| *entry = None)
                                .or_insert(Some((catalog.docs.len(), command.to_string())));
                        }
                    }
                    catalog.docs.push(doc);
                }
            }
        }
        catalog.labels = FileLabels::new(
            catalog
                .docs
                .iter()
                .filter(|doc| doc.kind.has_path())
                .map(|doc| doc.title.as_str()),
        );
        for (path, edits) in &mut catalog.files {
            if edits.len() > 1 {
                for (at, &doc) in edits.iter().enumerate() {
                    let summary = &mut catalog.docs[doc].summary;
                    if let Some((_, rest)) = summary.split_once(" · ") {
                        *summary = format!("Edit {} of {} · {rest}", at + 1, edits.len());
                    }
                }
            }
            let Some(&last) = edits.last() else { continue };
            let stats = app.transcript.changed_files().get(path).copied().flatten();
            let total = match stats {
                Some(stats) => format!("+{} -{}", stats.added, stats.removed),
                None => "net unavailable".into(),
            };
            let (doc, label) = if edits.len() > 1 {
                // Overall first in the picker. A derived view has its own draft
                // identity and becomes obsolete when another edit arrives.
                let doc = catalog.docs.len();
                let label = format!("{} edits · {total}", edits.len());
                catalog.docs.push(Document::overall(
                    &catalog.docs[last].title,
                    &history[path.as_str()],
                    stats,
                ));
                catalog.edits.insert(
                    doc,
                    super::EditId {
                        overall: true,
                        ..catalog.edits[&last].clone()
                    },
                );
                for &id in edits.iter() {
                    catalog.docs[id].alternate = Some(doc);
                }
                catalog.docs[doc].alternate = Some(last);
                edits.push(doc);
                (doc, label)
            } else {
                (last, total)
            };
            catalog.work.push(doc);
            catalog.totals.insert(doc, label);
        }
        // TUI runs retain the typed ledger separately from chat. Other
        // transcript sources can carry a report inline instead.
        let check_docs = if app.activity.checks.is_empty() {
            catalog.add_checks(
                checks.into_iter().rev().flat_map(super::checks::project),
                &commands,
            )
        } else {
            catalog.add_checks(app.activity.checks.iter().cloned(), &commands)
        };
        catalog.work.extend(check_docs);
        // Keep the command receipt for Find and linked checks, but don't
        // list the same launch twice when a job has the retained output.
        let launches: std::collections::BTreeSet<_> = app
            .background_tasks
            .iter()
            .filter_map(|job| {
                let (index, cmd) = commands.get(job.tool_call_id.as_deref()?)?.as_ref()?;
                (cmd == &job.command).then_some(*index)
            })
            .collect();
        catalog.work.extend(
            results
                .into_iter()
                .rev()
                .filter(|id| !launches.contains(id)),
        );
        catalog.add_agents(&agents, &app.delegation.subtasks);
        for job in &app.background_tasks {
            catalog.origins.insert(
                catalog.docs.len(),
                Origin::Job(job.id.clone(), job.incarnation.clone()),
            );
            catalog.work.push(catalog.docs.len());
            if job.exit_code.is_some() || job.timed_out {
                catalog.totals.insert(
                    catalog.docs.len(),
                    format!("{} · {}", job.status.label(), job.exit_or_timeout_label()),
                );
            }
            let detail = crate::util::ansi::strip_terminal_controls(&job.detail()).into_owned();
            catalog.docs.push(Document::text(
                Kind::Job,
                &format!(
                    "{} · {}",
                    job.id,
                    crate::tui::widgets::command::action(&job.command)
                ),
                &detail,
                job.status.label(),
            ));
        }
        for item in &app.queue.queued_inputs {
            catalog
                .origins
                .insert(catalog.docs.len(), Origin::Queued(item.id));
            catalog.work.push(catalog.docs.len());
            catalog.docs.push(Document::text(
                Kind::Queue,
                &format!("#{} · {}", item.id, item.text),
                &item.text,
                item.delivery.pending_label(),
            ));
        }
        for (offset, &id) in catalog.work.iter().enumerate() {
            let section = catalog.docs[id].kind.section();
            if catalog
                .sections
                .last()
                .is_none_or(|(last, _)| *last != section)
            {
                catalog.sections.push((section, offset));
            }
        }
        catalog
    }

    fn add_agents(&mut self, calls: &[&ToolActivity], runs: &[crate::subagent::SubagentSnapshot]) {
        if calls.is_empty() {
            return;
        }
        // The registry can outlive a session. Only link a run to an
        // unambiguous call in this transcript. One launch can have siblings.
        let mut counts = BTreeMap::new();
        for call in calls {
            *counts.entry(call.id.as_str()).or_insert(0usize) += 1;
        }
        let mut linked = std::collections::BTreeSet::new();
        for run in runs {
            let Some(id) = run.tool_call_id.as_deref() else {
                continue;
            };
            if id.is_empty() || counts.get(id) != Some(&1) {
                continue;
            }
            linked.insert(id);
            let index = self.docs.len();
            self.origins
                .insert(index, Origin::Agent(run.id.to_string(), run.started_at));
            self.work.push(index);
            self.docs.push(Document::text(
                Kind::Agent,
                &format!("{} · {}", run.id, run.agent),
                &crate::util::ansi::strip_terminal_controls(&run.result_first_detail()),
                run.status.label(),
            ));
        }
        // Resumed sessions retain tool receipts, not live registry handles.
        for (number, call) in calls.iter().enumerate().rev() {
            if linked.contains(call.id.as_str()) {
                continue;
            }
            let index = self.docs.len();
            self.origins
                .insert(index, Origin::Command(call.id.clone(), call.started_at));
            self.work.push(index);
            self.docs.push(Document::text(
                Kind::Agent,
                &format!("Recorded #{}", number + 1),
                &crate::tui::widgets::modal::recorded_agent_detail(call),
                call.status.as_db_str(),
            ));
        }
    }
}
