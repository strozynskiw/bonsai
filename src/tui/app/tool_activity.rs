use std::time::Instant;

use super::*;
use crate::tui::event::{CommandOutputKind, DetailModal, Focus, ToolTab};

/// A prompt can cover a tool opened from chat or from Work. Keep only the
/// reader controls and any displaced preview from that invocation.
pub(super) struct SuspendedTool {
    session: Option<crate::storage::SessionId>,
    generation: u64,
    id: String,
    started_at: Instant,
    tab: ToolTab,
    positions: [state_groups::ToolTabPosition; ToolTab::ALL.len()],
    paused: bool,
    paused_output: Option<String>,
    find: Option<crate::tui::tool_find::ToolFind>,
}

impl AppState {
    pub(super) fn suspend_tool(&mut self, id: String) {
        let Some(tool) = self.tool_activity(&id) else {
            return;
        };
        let started_at = tool.started_at;
        let live = tool.name == "bash" && tool.status == ToolStatus::Running;
        let ui = &mut self.modal_ui;
        ui.remember_tool_position();
        if live && !ui.tool_paused {
            // Completion can arrive behind the prompt, even on another tab.
            ui.tool_positions[ToolTab::Results as usize].scroll = u16::MAX;
        }
        ui.suspended_tool = Some(Box::new(SuspendedTool {
            session: self.session.id,
            generation: self.command_generation,
            id,
            started_at,
            tab: ui.tool_tab,
            positions: ui.tool_positions,
            paused: ui.tool_paused,
            paused_output: ui.paused_output.take(),
            find: ui.tool_find.take(),
        }));
    }

    pub(super) fn resume_tool(&mut self) -> bool {
        let Some(saved) = self.modal_ui.suspended_tool.take() else {
            return false;
        };
        if saved.session != self.session.id
            || saved.generation != self.command_generation
            || self
                .tool_activity(&saved.id)
                .is_none_or(|tool| tool.started_at != saved.started_at)
        {
            return false;
        }
        self.open_modal(
            ModalKind::Detail(DetailModal::ToolDetail { tool_id: saved.id }),
            ModalReturn::Caller,
        );
        let ui = &mut self.modal_ui;
        ui.tool_tab = saved.tab;
        ui.tool_positions = saved.positions;
        ui.modal_scroll = saved.positions[saved.tab as usize].scroll;
        ui.tool_paused = saved.paused;
        ui.paused_output = saved.paused_output;
        ui.tool_find = saved.find;
        true
    }

    /// Locates the item index first and only then borrows it mutably via
    /// `get_mut`, so the transcript layout cache invalidates exactly the one
    /// item hosting this tool (an `iter_mut` search would pessimistically
    /// re-render the whole transcript on every tool status/output update).
    pub(super) fn tool_activity_mut(&mut self, tool_id: &str) -> Option<&mut ToolActivity> {
        let index = self.transcript.iter().position(|item| match item {
            TranscriptItem::ToolActivity(activity) => activity.id == tool_id,
            TranscriptItem::ExecutionGroup(group) => {
                group.tools.iter().any(|activity| activity.id == tool_id)
            }
            _ => false,
        })?;
        match self.transcript.get_mut(index)? {
            TranscriptItem::ToolActivity(activity) => Some(activity),
            TranscriptItem::ExecutionGroup(group) => group
                .tools
                .iter_mut()
                .find(|activity| activity.id == tool_id),
            _ => None,
        }
    }

    /// Walks with `iter_mut` (via `&mut self.transcript`), which bumps every
    /// item's layout-cache revision. Deliberate: this fires once per
    /// permission re-prompt, not per frame, and the matching tool's host item
    /// is not known up front.
    pub(super) fn reset_permission_tool_timer(&mut self, command: &str, started_at: Instant) {
        let waiting = self.transcript.iter_mut().find_map(|item| {
            let tools = match item {
                TranscriptItem::ToolActivity(activity) => std::slice::from_mut(activity),
                TranscriptItem::ExecutionGroup(group) => group.tools.as_mut_slice(),
                _ => return None,
            };
            tools
                .iter_mut()
                .find(|tool| tool_waits_for_permission_command(tool, command))
        });
        if let Some(activity) = waiting {
            // A re-prompt changes this call's start time, not its identity.
            if let Some(saved) = &mut self.modal_ui.suspended_tool
                && saved.id == activity.id
                && saved.started_at == activity.started_at
            {
                saved.started_at = started_at;
            }
            reset_tool_clock(activity, started_at);
            self.recompute_active_tools();
        }
    }

    pub(super) fn recompute_active_tools(&mut self) {
        self.activity.active_tools.clear();
        for item in &self.transcript {
            match item {
                TranscriptItem::ToolActivity(activity)
                    if matches!(activity.status, ToolStatus::Running) =>
                {
                    self.activity
                        .active_tools
                        .push((activity.name.clone(), activity.started_at));
                }
                TranscriptItem::ExecutionGroup(group) => {
                    for activity in &group.tools {
                        if matches!(activity.status, ToolStatus::Running) {
                            self.activity
                                .active_tools
                                .push((activity.name.clone(), activity.started_at));
                        }
                    }
                }
                _ => {}
            }
        }
        // Stable sort by started_at — `Vec::sort_by_key` is stable.
        self.activity
            .active_tools
            .sort_by_key(|(_, started_at)| *started_at);
    }

    /// Turn-end safety net: flip any tool still marked `Running` to a terminal
    /// state and stamp `finished_at`. A tool's `ToolFinished` event can go
    /// missing — most visibly the self-review reviewer, whose card is closed by
    /// a single direct `tool_finished` and, unlike detached subagents (which
    /// self-heal via `apply_completed_subagent_tool_calls`), has no
    /// reconciliation lane. When that event is lost the card's spinner animates
    /// forever and `group_duration` counts to `Instant::now()` every frame (the
    /// ever-growing "331.2s"). Once the run is truly over, nothing legitimate is
    /// still Running except background bash — which is deliberately kept alive
    /// past the turn, so it is excluded here. A lingering tool that already
    /// recorded a result is treated as succeeded (it produced output); one with
    /// no result was cut off, so it is marked failed. Borrow only changed rows
    /// mutably to preserve the layout cache for the rest of the transcript.
    pub(super) fn reconcile_orphaned_running_tools(&mut self, finished_at: Instant) {
        // One wall-clock stamp for the whole reconciliation pass; each orphaned
        // call gets its first (and only) terminal finish here.
        let wall_finished_at_ms = crate::util::time::now_ms();
        let orphan = |activity: &ToolActivity| {
            matches!(activity.status, ToolStatus::Running) && !is_background_bash_call(activity)
        };
        for index in 0..self.transcript.len() {
            let needs_update = match &self.transcript[index] {
                TranscriptItem::ToolActivity(activity) => orphan(activity),
                TranscriptItem::ExecutionGroup(group) => group.tools.iter().any(orphan),
                _ => false,
            };
            if !needs_update {
                continue;
            }
            let tools = match &mut self.transcript[index] {
                TranscriptItem::ToolActivity(activity) => std::slice::from_mut(activity),
                TranscriptItem::ExecutionGroup(group) => group.tools.as_mut_slice(),
                _ => continue,
            };
            for activity in tools {
                if !orphan(activity) {
                    continue;
                }
                activity.status = if activity.result.is_some() {
                    ToolStatus::Succeeded
                } else {
                    ToolStatus::Failed
                };
                activity.finished_at.get_or_insert(finished_at);
                activity.timing.finish(wall_finished_at_ms);
            }
        }
    }

    /// Adopt each subagent run's model, keyed by the `agent` tool call that
    /// launched it, so every transcript surface shows what the run actually
    /// uses (not the parent turn's model). Mutating through the transcript model
    /// also invalidates the matching item's cached layout.
    pub(crate) fn adopt_subagent_models(&mut self, assignments: &[(String, String)]) -> bool {
        let mut changed = false;
        for (tool_call_id, model) in assignments {
            self.delegation
                .delegated_models
                .insert(tool_call_id.clone(), model.clone());
            for item in &mut self.transcript {
                let tools = match item {
                    TranscriptItem::ToolActivity(activity) => std::slice::from_mut(activity),
                    TranscriptItem::ExecutionGroup(group) => group.tools.as_mut_slice(),
                    _ => continue,
                };
                for activity in tools {
                    if activity.id == *tool_call_id
                        && activity.name == "agent"
                        && activity.delegated_model.as_deref() != Some(model)
                    {
                        activity.delegated_model = Some(model.clone());
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub(super) fn adopt_pending_subagent_model(&self, activity: &mut ToolActivity) {
        if activity.name == "agent"
            && let Some(model) = self.delegation.delegated_models.get(&activity.id)
        {
            activity.delegated_model = Some(model.clone());
        }
    }

    /// The model the subagent run launched by this `agent` tool call uses,
    /// once adopted from the registry. `None` for every other tool.
    pub fn subagent_model_for(&self, tool_id: &str) -> Option<&str> {
        self.tool_activity(tool_id)?.delegated_model.as_deref()
    }

    pub fn tool_activity(&self, tool_id: &str) -> Option<&ToolActivity> {
        self.transcript.iter().find_map(|item| match item {
            TranscriptItem::ToolActivity(activity) if activity.id == tool_id => Some(activity),
            TranscriptItem::ExecutionGroup(group) => {
                group.tools.iter().find(|activity| activity.id == tool_id)
            }
            _ => None,
        })
    }

    pub fn latest_tool_id(&self) -> Option<String> {
        self.transcript.iter().rev().find_map(|item| match item {
            TranscriptItem::ToolActivity(activity) => Some(activity.id.clone()),
            TranscriptItem::ExecutionGroup(group) => group
                .tools
                .iter()
                .rev()
                .find(|_activity| true)
                .map(|activity| activity.id.clone()),
            _ => None,
        })
    }

    pub(super) fn inline_selection_matches_tool(&self, tool_id: &str) -> bool {
        self.selected_execution_group_tool()
            .is_some_and(|activity| activity.id == tool_id)
    }

    pub(super) fn focus_tool_for_activation(&mut self, tool_id: &str) -> bool {
        let target =
            self.transcript
                .iter()
                .enumerate()
                .find_map(|(index, item)| match item {
                    TranscriptItem::ToolActivity(activity) if activity.id == tool_id => {
                        Some((index, None))
                    }
                    TranscriptItem::ExecutionGroup(group) => group
                        .tool_indices()
                        .enumerate()
                        .find_map(|(selected_tool, tool_index)| {
                            group
                                .tools
                                .get(tool_index)
                                .is_some_and(|activity| activity.id == tool_id)
                                .then_some((index, Some((group.id, selected_tool))))
                        }),
                    _ => None,
                });

        let Some((index, group_selection)) = target else {
            return false;
        };

        self.focus = Focus::Transcript;
        match group_selection {
            Some((group_id, selected_tool)) => {
                self.set_execution_group_tool_selection(group_id, selected_tool);
            }
            None => {
                self.selection.group_tool = None;
                self.set_transcript_focus(index);
            }
        }
        true
    }

    /// The live preview is a fixed head and a rolling tail. A scroll offset
    /// alone would silently move to unrelated text when that tail rolls over
    /// or the final receipt replaces it. Ordinary appends stay searchable.
    fn keep_paused_output(&mut self, id: &str, incoming: &str) {
        let ui = &self.modal_ui;
        let suspended = ui.suspended_tool.as_ref().is_some_and(|reader| {
            reader.id == id && reader.paused && reader.paused_output.is_none()
        });
        let active = ui.tool_paused
            && ui.paused_output.is_none()
            && matches!(&self.modal, Some(ModalKind::Detail(
                DetailModal::ToolDetail { tool_id }
            )) if tool_id == id);
        if !(active || suspended) || incoming.starts_with("[authorization]") {
            return;
        }
        let Some(tool) = self
            .tool_activity(id)
            .filter(|tool| tool.name == "bash" && tool.status == ToolStatus::Running)
        else {
            return;
        };
        let Some(previous) = tool.result.as_deref() else {
            return;
        };
        let body = crate::tui::widgets::command::live_body(previous);
        if body.is_empty()
            || incoming.starts_with(body)
            || crate::tui::widgets::command::output(incoming, true).starts_with(body)
        {
            return;
        }
        let snapshot = Some(crate::tui::widgets::command::clean_output(body));
        if let Some(reader) = self
            .modal_ui
            .suspended_tool
            .as_mut()
            .filter(|reader| reader.id == id)
        {
            reader.paused_output = snapshot;
        } else {
            self.modal_ui.paused_output = snapshot;
        }
    }

    pub(super) fn finish_tool(
        &mut self,
        id: &str,
        result: Box<crate::protocol::ToolResult>,
        finished_at: Instant,
        finished_at_ms: i64,
    ) {
        let body = match &result.content {
            crate::protocol::ToolResultContent::Command { rendered, .. } => rendered.as_str(),
            _ => &result.preview,
        };
        self.keep_paused_output(id, body);
        if let Some(activity) = self.tool_activity_mut(id) {
            // The dispatch and the background completion can share a call
            // ID. Only a start may be superseded by a terminal result.
            if activity
                .tool_result
                .as_ref()
                .is_some_and(|prior| prior.status != crate::protocol::ToolExecutionStatus::Started)
            {
                return;
            }
            let live_bash = activity.name == "bash" && activity.status == ToolStatus::Running;
            activity.status = ToolStatus::from_execution_status(result.status);
            activity.result = Some(merge_authorization_output(
                activity.result.as_deref(),
                &result.preview,
            ));
            if let Some(diff) = result.diff() {
                activity.diff = Some(Box::new(diff.clone()));
            }
            activity.tool_result = Some(result);
            activity.finished_at.get_or_insert(finished_at);
            activity.timing.finish(finished_at_ms);
            self.activity.phase = Some(format!("Finished {}", activity.name));
            // The final result can include lines absent from the last stream
            // update. Honor live follow once, even if Results is offscreen.
            if live_bash
                && !self.modal_ui.tool_paused
                && matches!(&self.modal, Some(ModalKind::Detail(
                    DetailModal::ToolDetail { tool_id }
                )) if tool_id == id)
            {
                if self.modal_ui.tool_tab != ToolTab::Results {
                    self.modal_ui.tool_positions[ToolTab::Results as usize].scroll = u16::MAX;
                } else if self.modal_ui.modal_selection.is_none() {
                    self.modal_ui.modal_scroll = u16::MAX;
                }
            }
            return;
        }
        self.push_transcript_item(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text: result.preview,
        });
    }

    pub(super) fn update_tool_output(&mut self, id: &str, output: String, _updated_at: Instant) {
        self.keep_paused_output(id, &output);
        if let Some(activity) = self.tool_activity_mut(id) {
            if activity.status != ToolStatus::Running {
                return;
            }
            activity.result = Some(merge_authorization_output(
                activity.result.as_deref(),
                &output,
            ));
            self.activity.phase = Some(format!("Running {}", activity.name));
            return;
        }

        self.push_transcript_item(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text: output,
        });
    }
}

/// A permission re-prompt restarts a waiting call's clock: fresh monotonic and
/// wall-clock starts, no finish yet. The call never legitimately completed, so
/// any previously carried endpoints are discarded with the old clock.
fn reset_tool_clock(activity: &mut ToolActivity, started_at: Instant) {
    activity.started_at = started_at;
    activity.finished_at = None;
    activity.tool_result = None;
    activity.timing = crate::tui::transcript::ToolCallTiming {
        started_at_ms: Some(crate::util::time::now_ms()),
        ..crate::tui::transcript::ToolCallTiming::default()
    };
}

fn merge_authorization_output(existing: Option<&str>, incoming: &str) -> String {
    const MARKER: &str = "[authorization]";
    let existing_authorization = existing
        .into_iter()
        .flat_map(str::lines)
        .filter(|line| line.starts_with(MARKER))
        .collect::<Vec<_>>();

    if incoming.starts_with(MARKER) {
        let mut lines = existing_authorization;
        lines.extend(incoming.lines().filter(|line| line.starts_with(MARKER)));
        let authorization = lines.join("\n");
        let existing_body = existing
            .map(|value| {
                value
                    .lines()
                    .filter(|line| !line.starts_with(MARKER))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if existing_body.trim().is_empty() {
            authorization
        } else {
            format!("{authorization}\n\n{existing_body}")
        }
    } else if existing_authorization.is_empty() {
        incoming.to_string()
    } else {
        format!("{}\n\n{incoming}", existing_authorization.join("\n"))
    }
}

/// Whether this running call is the one held up by a prompt for `command`.
pub(in crate::tui) fn tool_waits_for_permission_command(
    activity: &ToolActivity,
    command: &str,
) -> bool {
    if !matches!(activity.status, ToolStatus::Running) {
        return false;
    }
    // The argument that carries the prompted-on value differs by tool: bash
    // prompts on `command`, WebFetch on `url`. WebSearch authorizes its configured
    // endpoint rather than a model argument, so any active domain prompt belongs
    // to its running call. On a cross-domain redirect the
    // prompt shows the redirect target, which won't match the activity's original
    // `url` — a harmless best-effort miss, like any other non-matching command.
    let arg_key = match activity.name.as_str() {
        "bash" => "command",
        "webfetch" => "url",
        "websearch" => return true,
        "write" | "edit" | "apply_patch" => "path",
        _ => return false,
    };
    let Ok(serde_json::Value::Object(map)) =
        serde_json::from_str::<serde_json::Value>(&activity.arguments)
    else {
        return false;
    };
    if arg_key == "path" {
        return file_prompt_names(command, &activity.name, map.get(arg_key));
    }
    map.get(arg_key).and_then(serde_json::Value::as_str) == Some(command)
}

/// File prompts read `edit: src/a.rs [workspace-write]`, then the diff. The
/// path separates parallel edits, which wait one at a time.
fn file_prompt_names(command: &str, tool: &str, path: Option<&serde_json::Value>) -> bool {
    let subject = command.lines().next().unwrap_or_default();
    let Some(target) = subject
        .strip_prefix(tool)
        .and_then(|rest| rest.strip_prefix(": "))
    else {
        return false;
    };
    path.and_then(serde_json::Value::as_str)
        .and_then(|path| std::path::Path::new(path).file_name()?.to_str())
        .is_none_or(|name| target.contains(name))
}

#[cfg(test)]
mod authorization_output_tests {
    use super::merge_authorization_output;

    #[test]
    fn authorization_lines_survive_streaming_and_final_output() {
        let authorization = "[authorization] allow · medium · workspace-write · fallback";
        let streaming = merge_authorization_output(Some(authorization), "building...");
        assert!(streaming.starts_with(authorization));
        assert!(streaming.ends_with("building..."));

        let final_output = merge_authorization_output(Some(&streaming), "done");
        assert!(final_output.starts_with(authorization));
        assert!(final_output.ends_with("done"));
        assert!(!final_output.contains("building..."));
    }
}

#[cfg(test)]
mod tool_timing_tests {
    use crate::tui::event::CoreAction;

    use super::*;
    use crate::output::ToolExecutionStatus;
    use std::time::Instant;

    fn app() -> AppState {
        AppState::new("opencode", "test-model".to_string(), ".".to_string(), None)
    }

    fn interrupt_tool(app: &mut AppState, paused: bool) {
        let tool = ToolActivity::new(
            "check".into(),
            "bash".into(),
            r#"{"command":"make test"}"#.into(),
            Instant::now(),
        );
        app.transcript.push(TranscriptItem::ToolActivity(tool));
        app.open_modal(
            ModalKind::Detail(DetailModal::ToolDetail {
                tool_id: "check".into(),
            }),
            ModalReturn::Input,
        );
        app.modal_ui.tool_paused = paused;
        app.modal_ui.modal_scroll = 15;
        app.reduce(AppAction::Transcript(
            crate::tui::event::TranscriptAction::SelectToolTab(ToolTab::Command),
        ));
        app.modal_ui.modal_scroll = 3;
        app.open_modal(
            ModalKind::Detail(DetailModal::QuestionPrompt {
                request_id: 1,
                prompt: "Continue?".into(),
                header: None,
                options: vec![],
                multiple: false,
                origin: None,
                cursor: 0,
                reveal_cursor: false,
                selected: vec![],
            }),
            ModalReturn::Caller,
        );
    }

    #[test]
    fn tool_reader_preserves_follow_or_pause_when_a_prompt_covers_completion() {
        for paused in [true, false] {
            let mut app = app();
            interrupt_tool(&mut app, paused);
            app.reset_permission_tool_timer("make test", Instant::now());
            app.finish_tool(
                "check",
                Box::new(crate::protocol::ToolResult::legacy(
                    "done".into(),
                    ToolExecutionStatus::Succeeded,
                )),
                Instant::now(),
                1,
            );
            app.dismiss_modal();
            assert_eq!(app.modal_ui.tool_tab, ToolTab::Command);
            assert_eq!(app.modal_ui.modal_scroll, 3);
            assert_eq!(app.modal_ui.tool_paused, paused);
            app.reduce(AppAction::Transcript(
                crate::tui::event::TranscriptAction::SelectToolTab(ToolTab::Results),
            ));
            assert_eq!(
                app.modal_ui.modal_scroll,
                if paused { 15 } else { u16::MAX }
            );
        }
    }

    #[test]
    fn tool_reader_does_not_resume_a_different_invocation_or_session() {
        for replace in [true, false] {
            let mut app = app();
            interrupt_tool(&mut app, true);
            if replace {
                app.tool_activity_mut("check").unwrap().started_at +=
                    std::time::Duration::from_secs(1);
            } else {
                app.invalidate_pending_commands();
            }
            app.dismiss_modal();
            assert!(app.modal.is_none());
            assert!(app.modal_ui.suspended_tool.is_none());
        }
    }

    #[test]
    fn outcomes_use_invocation_evidence_and_ignore_duplicate_results() {
        use crate::protocol::{ToolResult, ToolResultContent};
        use crate::tui::event::{AppAction, UiEvent};
        let now = Instant::now();
        let mut app = app();
        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::ToolCallsStarted {
                calls: ["denied", "ambiguous", "timeout", "exit"]
                    .map(|id| {
                        crate::output::ToolCallStart::new(
                            id,
                            "bash",
                            format!("{{\"command\":\"{id}\"}}"),
                        )
                    })
                    .to_vec(),
                started_at: now,
                started_at_ms: 1,
            },
        )));
        for (i, id) in ["denied", "ambiguous", "timeout", "exit"]
            .into_iter()
            .enumerate()
        {
            let mut r = ToolResult::legacy(
                "denied, timed out, exit 3".into(),
                ToolExecutionStatus::Failed,
            );
            if i == 0 {
                r.denied_request_id = Some(27);
            }
            if i >= 2 {
                r.content = ToolResultContent::Command {
                    rendered: String::new(),
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: Some(3),
                    timed_out: i == 2,
                    truncation: None,
                };
            }
            let saved = serde_json::to_string(&r).unwrap();
            if i != 0 {
                assert!(!saved.contains("denied_request_id"));
            }
            app.finish_tool(id, serde_json::from_str(&saved).unwrap(), now, 2);
        }
        app.finish_tool(
            "denied",
            Box::new(ToolResult::legacy(
                "ok".into(),
                ToolExecutionStatus::Succeeded,
            )),
            now,
            3,
        );
        app.update_tool_output("denied", "late output".into(), now);
        for (id, expected) in [
            ("denied", Some("denied")),
            ("ambiguous", None),
            ("timeout", Some("timed out")),
            ("exit", Some("exit 3")),
        ] {
            assert_eq!(
                app.tool_activity(id).unwrap().failure_label().as_deref(),
                expected
            );
        }
        assert!(app.transcript.changed_files().is_empty());
    }

    #[test]
    fn batched_calls_share_one_wall_start_and_finish_stamps_once() {
        let mut app = app();
        let now = Instant::now();
        let emitted_start_ms = 1_700_000_000_000;
        app.reduce(crate::tui::event::AppAction::Core(CoreAction::Agent(
            crate::tui::event::UiEvent::ToolCallsStarted {
                calls: vec![
                    crate::output::ToolCallStart::new("call-1", "read", "{}"),
                    crate::output::ToolCallStart::new("call-2", "read", "{}"),
                ],
                started_at: now,
                started_at_ms: emitted_start_ms,
            },
        )));

        // Batched calls share the batch's single wall-clock capture.
        let first = app.tool_activity("call-1").unwrap().timing;
        let second = app.tool_activity("call-2").unwrap().timing;
        let batch_start = first.started_at_ms.expect("wall start captured at entry");
        assert_eq!(first, second);
        assert_eq!(batch_start, emitted_start_ms);
        assert_eq!(second.finished_at_ms, None);

        // The first terminal transition stamps its carried wall finish...
        app.reduce(crate::tui::event::AppAction::Core(CoreAction::Agent(
            crate::tui::event::UiEvent::ToolResult {
                id: "call-1".to_string(),
                result: Box::new(crate::protocol::ToolResult::legacy(
                    "ok".to_string(),
                    ToolExecutionStatus::Succeeded,
                )),
                observed_at: now,
                observed_at_ms: batch_start + 75,
            },
        )));
        assert_eq!(
            app.tool_activity("call-1").unwrap().timing.finished_at_ms,
            Some(batch_start + 75)
        );

        // ...and a late duplicate completion cannot move it.
        app.reduce(crate::tui::event::AppAction::Core(CoreAction::Agent(
            crate::tui::event::UiEvent::ToolResult {
                id: "call-1".to_string(),
                result: Box::new(crate::protocol::ToolResult::legacy(
                    "late".to_string(),
                    ToolExecutionStatus::Succeeded,
                )),
                observed_at: now,
                observed_at_ms: 9_999_999,
            },
        )));
        let timing = app.tool_activity("call-1").unwrap().timing;
        assert_eq!(timing.started_at_ms, Some(batch_start));
        assert_eq!(timing.finished_at_ms, Some(batch_start + 75));
    }

    #[test]
    fn orphaned_running_tools_get_one_immutable_wall_finish() {
        let mut app = app();
        app.reduce(crate::tui::event::AppAction::Core(CoreAction::Agent(
            crate::tui::event::UiEvent::ToolStarted {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
                started_at: Instant::now(),
                started_at_ms: 1_700_000_000_000,
            },
        )));

        // Turn-end interruption reconciles the orphan with a wall finish.
        app.reduce(crate::tui::event::AppAction::Core(CoreAction::Agent(
            crate::tui::event::UiEvent::Interrupted,
        )));
        let timing = app.tool_activity("call-1").unwrap().timing;
        assert!(timing.finished_at_ms.is_some());

        // A second pass must not move the stamp or invalidate cached rows.
        let stamps = app.transcript.stamps().to_vec();
        app.reconcile_orphaned_running_tools(Instant::now());
        assert_eq!(app.transcript.stamps(), stamps);
        app.reduce(crate::tui::event::AppAction::Core(CoreAction::Agent(
            crate::tui::event::UiEvent::Interrupted,
        )));
        assert_eq!(app.tool_activity("call-1").unwrap().timing, timing);
    }
}
