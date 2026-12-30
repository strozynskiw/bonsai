//! Experimental transport projections, independent of provider/TUI wire formats.
use crate::protocol::diagnostics::{
    EXECUTION_FAILED_CODE, EXECUTION_FAILED_MESSAGE, without_error_diagnostics,
};
#[cfg(test)]
use std::borrow::Cow;

use super::sink::SessionEvent;
use crate::interaction::{
    EscalationDecision as E, InteractionAnswer, InteractionOutcome as O, InteractionRequest as R,
    PermissionDecision as P,
};
#[cfg(test)]
use crate::protocol::TranscriptError;
use crate::protocol::{CommandOutputKind, TranscriptItem};
use serde::Deserialize;
use serde_json::{Value, json};

/// Negotiable preview schemas and behaviors. A capability describes the
/// protocol, never the caller's authority to perform an operation.
pub(super) const SCHEMAS: &[&str] = &["requests@0", "events@0", "snapshot@0"];
pub(super) const CAPABILITIES: &[&str] = &[
    "permission",
    "interrupt",
    "resume",
    "diff",
    "replay",
    "request-id",
];

pub(crate) fn interaction(request: &R) -> Value {
    let permissions = [
        "allow_once",
        "allow_matching",
        "allow_for_project",
        "deny_for_project",
        "deny",
    ];
    match request {
        R::Permission {
            scope,
            request_id,
            command,
            origin,
        } => {
            let permissions: &[&str] = if scope.family().is_some() {
                &[
                    "allow_once",
                    "allow_matching",
                    "allow_similar",
                    "allow_for_project",
                    "deny_for_project",
                    "deny",
                ]
            } else if scope.project() {
                &permissions
            } else if scope.session() {
                &["allow_once", "allow_matching", "deny"]
            } else if matches!(scope, crate::interaction::ApprovalScope::Group(_)) {
                &["allow_once", "ask_separately", "deny"]
            } else {
                &["allow_once", "deny"]
            };
            let mut request = json!({"kind":"permission","request_id":request_id,"command":command,"origin":origin,"decisions":permissions});
            use crate::interaction::ApprovalScope;
            match scope {
                ApprovalScope::HttpsRead | ApprovalScope::SuggestedHttpsRead => {
                    request["scope"] = json!("https_read")
                }
                ApprovalScope::Files => request["scope"] = json!("files"),
                ApprovalScope::FileRead => request["scope"] = json!("file_read"),
                ApprovalScope::Once => request["scope"] = json!("once"),
                ApprovalScope::Group(count) => {
                    request["scope"] = json!("group");
                    request["count"] = json!(count);
                }
                ApprovalScope::CommandFamily(detail) | ApprovalScope::SuggestedFamily(detail) => {
                    request["scope"] = json!("command_family");
                    request["family"] = json!(detail);
                }
                ApprovalScope::ExactCommand => {}
            }
            if scope.recommends_reuse() {
                request["recommended_decision"] = json!(if scope.family().is_some() {
                    "allow_similar"
                } else {
                    "allow_matching"
                });
            }
            request
        }
        R::SandboxEscalation {
            request_id,
            command,
            origin,
            kind,
        } => {
            use crate::interaction::{SandboxAccess, SandboxEscalationKind};
            if let SandboxEscalationKind::Family { access, detail } = kind {
                let access = match access {
                    SandboxAccess::Network => "network",
                    SandboxAccess::Outside => "outside",
                };
                return json!({"kind":"sandbox","request_id":request_id,"command":command,"origin":origin,
                    "command_and_sandbox":false, "family": detail, "similar_access":access,
                    "recommended_decision":"allow_similar",
                    "decisions":["allow_once","allow_for_session","allow_similar","deny"]});
            }
            let decisions: &[&str] = if kind.session() {
                &["allow_once", "allow_for_session", "deny"]
            } else {
                &["allow_once", "deny"]
            };
            json!({"kind":"sandbox","request_id":request_id,"command":command,"origin":origin,"command_and_sandbox":kind.combined(),"decisions":decisions})
        }
        R::WebDomain {
            request_id,
            url,
            host,
            redirected_from,
            origin,
        } => {
            json!({"kind":"web_domain","request_id":request_id,"url":url,"host":host,"redirected_from":redirected_from,"origin":origin,"decisions":permissions})
        }
        R::Question {
            request_id,
            prompt,
            header,
            options,
            multiple,
            allow_custom,
            origin,
        } => {
            let mut question = json!({"kind":"question","request_id":request_id,"prompt":prompt,"header":header,"multiple":multiple,"origin":origin,"options":options.iter().map(|o|json!({"label":o.label,"description":o.description,"preselected":o.preselected})).collect::<Vec<_>>() });
            if *allow_custom {
                question["allow_custom"] = json!(true);
            }
            question
        }
        R::ExtensionTool {
            request_id,
            id,
            server,
            capabilities,
            args_preview,
        } => {
            json!({"kind":"extension","request_id":request_id,"id":id,"server":server,"capabilities":capabilities,"args_preview":args_preview,"decisions":permissions})
        }
        R::HookTrust {
            request_id,
            name,
            event,
            action_kind,
            action_preview,
        } => {
            json!({"kind":"hook_trust","request_id":request_id,"name":name,"event":event,"action_kind":action_kind,"action_preview":action_preview,"decisions":permissions})
        }
    }
}
#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Answer {
    DenyAndExplain {
        text: String,
    },
    Permission {
        decision: String,
    },
    Sandbox {
        decision: String,
    },
    Question {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choices: Option<Vec<usize>>,
        /// An optional note on the chosen indices, never a choice itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// The answer to a question without options or a typed alternative.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}
impl Answer {
    pub(crate) fn outcome(self) -> anyhow::Result<O> {
        Ok(match self {
            Self::DenyAndExplain { text } => {
                anyhow::ensure!(
                    crate::interaction::valid_single_line_reply(&text),
                    "Invalid denial explanation"
                );
                O::DenyAndExplain(text)
            }
            Self::Permission { decision } => O::Permission(match decision.as_str() {
                "allow_once" => P::AllowOnce,
                "allow_matching" => P::AllowMatching,
                "allow_similar" => P::AllowSimilar,
                "allow_for_project" => P::AllowForProject,
                "deny_for_project" => P::DenyForProject,
                "ask_separately" => P::AskSeparately,
                "deny" => P::Deny,
                _ => anyhow::bail!("Invalid decision"),
            }),
            Self::Sandbox { decision } => O::SandboxEscalation(match decision.as_str() {
                "allow_once" => E::AllowOnce,
                "allow_for_session" => E::AllowForSession,
                "allow_similar" => E::AllowSimilar,
                "deny" => E::Deny,
                _ => anyhow::bail!("Invalid decision"),
            }),
            Self::Question {
                choices,
                text,
                note,
            } => O::Question(match (choices, text, note) {
                (Some(choices), None, Some(note)) => {
                    Some(InteractionAnswer::Annotated { choices, note })
                }
                (Some(choices), None, None) => Some(InteractionAnswer::Choices(choices)),
                (None, Some(text), None) => Some(InteractionAnswer::Text(text)),
                (None, None, None) => None,
                _ => anyhow::bail!("Send choices with an optional note or a text answer"),
            }),
        })
    }
}
/// Wire name for one event kind.
///
/// Deliberately exhaustive over `SessionEvent`: adding a variant does not
/// compile until it is named here, and `docs/server.md` plus
/// `docs/server-contract.json` then have to publish the same set (enforced by
/// `published_event_kinds_cover_every_variant_and_are_documented`).
pub(crate) fn event_kind(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::ResyncRequired => "reset",
        SessionEvent::UserMessage(_)
        | SessionEvent::ReviewMessage { .. }
        | SessionEvent::UserImageMessage { .. } => "user_message",
        SessionEvent::FollowUpMessage(_) => "followup_message",
        SessionEvent::FollowUpDelivered(_) => "user_message",
        SessionEvent::MessageDelivery { .. } => "message_delivery",
        SessionEvent::AssistantDelta(_) => "assistant_delta",
        SessionEvent::AssistantDone => "assistant_done",
        SessionEvent::AssistantDraft(_) => "assistant_draft",
        SessionEvent::AssistantDraftWithdrawn => "assistant_draft_withdrawn",
        SessionEvent::ReasoningDelta(_) => "reasoning_delta",
        SessionEvent::AttemptStarted => "attempt_started",
        SessionEvent::AttemptDiscarded => "attempt_discarded",
        SessionEvent::ToolStarted { .. } => "tool_started",
        SessionEvent::ToolOutput { .. } => "tool_output",
        SessionEvent::ToolResult { .. } => "tool_result",
        SessionEvent::InspectionUpdated(_) => "inspection",
        SessionEvent::Usage { .. } => "usage",
        SessionEvent::Plan(_) => "plan",
        SessionEvent::Todos(_) => "todos",
        SessionEvent::Goal(_) => "goal",
        SessionEvent::Completion(_) => "completion",
        SessionEvent::Status(_) => "status",
        SessionEvent::Notice(_) => "notice",
        SessionEvent::Error(_) => "error",
        SessionEvent::Interaction(_) => "interaction",
        SessionEvent::InteractionResolved(_) => "interaction_resolved",
        SessionEvent::Lifecycle { .. } => "lifecycle",
    }
}

pub(crate) fn event(event: &SessionEvent) -> Value {
    let mut payload = match event {
        SessionEvent::ResyncRequired => json!({"resync_required":true}),
        SessionEvent::UserMessage(text) => json!({"text":text}),
        SessionEvent::ReviewMessage {
            text,
            run_id,
            comments,
        } => review_data(text, run_id, comments),
        SessionEvent::UserImageMessage { text, images } => json!({"text":text,"images":images}),
        SessionEvent::FollowUpMessage(message) => json!({"message":message}),
        SessionEvent::FollowUpDelivered(message) => {
            let mut value = json!({"text":message.text,"run_id":message.run_id,"request_id":message.request_id,"delivery":message.state});
            if !message.images.is_empty() {
                value["images"] = json!(message.images);
            }
            value
        }
        SessionEvent::MessageDelivery {
            run_id,
            request_id,
            state,
        } => {
            json!({"run_id":run_id,"request_id":request_id,"state":state})
        }
        SessionEvent::AssistantDelta(text) => json!({"text":text}),
        SessionEvent::AssistantDone => json!({}),
        SessionEvent::AssistantDraft(text) => json!({"text":text}),
        SessionEvent::AssistantDraftWithdrawn => json!({}),
        SessionEvent::ReasoningDelta(text) => json!({"text":text}),
        SessionEvent::AttemptStarted => json!({}),
        SessionEvent::AttemptDiscarded => json!({}),
        SessionEvent::ToolStarted { call, timing } => {
            json!({"id":call.id,"name":call.name,"arguments":call.arguments,"timing":timing})
        }
        SessionEvent::ToolOutput { id, text } => json!({"id":id,"text":text}),
        SessionEvent::ToolResult { id, result, timing } => {
            json!({"id":id,"result":tool_result(result),"timing":timing})
        }
        SessionEvent::InspectionUpdated(inspection) => json!({"inspection":inspection.reference()}),
        SessionEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cost_micros,
            context,
        } => {
            json!({"prompt_tokens":prompt_tokens,"completion_tokens":completion_tokens,"cost_micros":cost_micros,
                "context_tokens":context.used,"context_limit":context.limit})
        }
        SessionEvent::Plan(plan) => json!({"plan":plan}),
        SessionEvent::Todos(todos) => json!({"todos":todos}),
        SessionEvent::Goal(goal) => json!({"goal":goal}),
        SessionEvent::Completion(report) => json!({"report":report}),
        SessionEvent::Status(text) | SessionEvent::Notice(text) => json!({"text":text}),
        // Internal errors may contain paths, provider diagnostics, or credentials.
        SessionEvent::Error(_) => {
            json!({"code":EXECUTION_FAILED_CODE,"message":EXECUTION_FAILED_MESSAGE})
        }
        SessionEvent::Interaction(r) => json!({"request":interaction(r)}),
        SessionEvent::InteractionResolved(id) => json!({"request_id":id}),
        SessionEvent::Lifecycle { run_id, state } => {
            json!({"run_id":run_id,"state":state})
        }
    };
    if let Some(object) = payload.as_object_mut() {
        object.insert("kind".into(), Value::String(event_kind(event).into()));
    }
    payload
}
pub(crate) fn snapshot(
    s: &super::controller::SessionSnapshot,
    offset: usize,
    limit: usize,
) -> Value {
    let includes_notice = s.unsaved_result
        && (offset..offset.saturating_add(limit)).contains(&s.transcript_total.saturating_sub(1));
    json!({"session_id":s.control.session_id.as_i64(),"unsaved_result":includes_notice,"run_id":s.control.run_id,"state":s.control.state,"mode":s.control.mode.as_str(),"supports_images":s.control.supports_images,
        "sandbox":s.sandbox,
        "failure":s.control.failure.as_ref().map(|_|"execution_failed"),"pending":s.control.pending.iter().map(interaction).collect::<Vec<_>>(),
        "watermark":s.watermark,"transcript":s.transcript.iter().skip(offset.saturating_sub(s.transcript_offset)).take(limit).map(transcript_item).collect::<Vec<_>>(),"total":s.transcript_total,"offset":offset,"attempt_start":s.attempt_start,"status":s.status,"draft":s.draft,"queued_followups":s.queued_followups,
        "plan":s.plan,"todos":s.todos,"goal":s.goal,"goal_elapsed_ms":s.goal_elapsed_ms,"budget":s.budget,"usage":{"prompt_tokens":s.usage.0,"completion_tokens":s.usage.1,"cost_micros":s.usage.2,"context_tokens":s.context.used,"context_limit":s.context.limit}})
}

/// A restore notice is separate from the previous answer. An error item
/// would attach the failure to that answer and suggest retrying it.
pub(crate) fn unsaved_result_notice() -> TranscriptItem {
    TranscriptItem::CommandOutput {
        kind: CommandOutputKind::Status,
        text: crate::protocol::diagnostics::UNSAVED_RESULT_NOTICE.to_owned(),
    }
}

/// Inspection sections are fetched separately, keeping snapshots and SSE small.
pub(crate) fn transcript_item(item: &crate::protocol::TranscriptItem) -> Value {
    if let crate::protocol::TranscriptItem::ReviewMessage {
        text,
        run_id,
        comments,
    } = item
    {
        return json!({"type":"user_message","data":review_data(text, run_id, comments)});
    }
    let mut value = serde_json::to_value(without_error_diagnostics(item)).unwrap_or(Value::Null);
    match item {
        crate::protocol::TranscriptItem::ToolActivity(activity) => {
            project_activity(&mut value["data"], activity);
        }
        crate::protocol::TranscriptItem::ExecutionGroup(group) => {
            for (entry, activity) in value["data"]["tools"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .zip(&group.tools)
            {
                project_activity(entry, activity);
            }
        }
        _ => {}
    }
    value
}

// Preserve the plain user message for older readers. Supply only the sent
// selection, never local notes, unsent edits or acceptance decisions.
fn review_data(text: &str, run_id: &str, comments: &[crate::protocol::SentReview]) -> Value {
    let read_only = comments
        .iter()
        .all(|c| c.intent == crate::protocol::ReviewIntent::Ask);
    let review: Vec<_> = comments
        .iter()
        .map(|c| {
            let mut value = json!(c.source);
            value["text"] = json!(c.text);
            value["code"] = json!(c.code);
            value["intent"] = json!(c.intent);
            value["batch"] = json!(run_id);
            value["runId"] = json!(run_id);
            value["state"] = json!("sent");
            value["readOnly"] = json!(read_only);
            value["scoped"] = json!(!read_only);
            value
        })
        .collect();
    json!({"text": text, "review": review})
}

fn project_activity(value: &mut Value, activity: &crate::protocol::ToolActivity) {
    if let Some(result) = &activity.tool_result {
        value["tool_result"] = tool_result(result);
    }
    if let Some(diff) = &activity.diff {
        project_net(&mut value["diff"], diff);
        // Saved activities may repeat this diff in the structured result.
        // Only the canonical activity diff was replayed on restore.
        if activity
            .tool_result
            .as_ref()
            .and_then(|r| r.diff())
            .is_some_and(|d| d.path == diff.path)
        {
            project_net(&mut value["tool_result"]["content"]["diff"], diff);
        }
    }
}

fn project_net(value: &mut Value, file: &crate::diff::FileDiff) {
    if let Some(net) = file.net {
        value["net"] = json!(net);
    }
    if let Some(extras) = value
        .get_mut("additional_files")
        .and_then(Value::as_array_mut)
    {
        for (entry, extra) in extras.iter_mut().zip(&file.additional_files) {
            project_net(entry, extra);
        }
    }
}

fn tool_result(result: &crate::protocol::ToolResult) -> Value {
    let mut value = serde_json::to_value(result).unwrap_or(Value::Null);
    if let Some(diff) = result.diff() {
        project_net(&mut value["content"]["diff"], diff);
    }
    if let Some(diff) = &result.changes {
        project_net(&mut value["changes"], diff);
    }
    if let Some(inspection) = &result.inspection {
        value["inspection"] = serde_json::to_value(inspection.reference()).unwrap_or(Value::Null);
    }
    value
}

/// Newest transcript entries a stream snapshot carries.
pub(crate) const SNAPSHOT_ENTRIES: usize = 100;
/// Serialized bytes of transcript a stream snapshot carries: well under the
/// 8 MiB SSE payload bound, and quick to build even in a debug server.
pub(crate) const SNAPSHOT_BYTES: usize = 1024 * 1024;
/// A single newest entry is still sent when it is at most this large.
const SNAPSHOT_SINGLE_BYTES: usize = 6 * 1024 * 1024;

/// Where a stream snapshot's transcript page starts: the newest entries
/// that fit in `budget` serialized bytes, at most `max` of them. Older
/// entries are paged in with `GET /sessions/{id}?offset=&limit=`. Sending
/// whole transcripts made long sessions exceed the SSE payload bound, and
/// the stream reset and reconnected forever.
pub(crate) fn tail_offset<T: serde::Serialize>(
    transcript: &[T],
    max: usize,
    budget: usize,
) -> usize {
    let mut used = 0usize;
    let mut start = transcript.len();
    for (index, entry) in transcript.iter().enumerate().rev() {
        if transcript.len() - index > max {
            break;
        }
        let size = serde_json::to_vec(entry).map_or(usize::MAX, |bytes| bytes.len());
        let first = start == transcript.len();
        if used.saturating_add(size) > budget && !(first && size <= SNAPSHOT_SINGLE_BYTES) {
            break;
        }
        used = used.saturating_add(size);
        start = index;
    }
    start
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn terminal_command_errors_are_private_status_not_execution_failures() {
        for text in [
            "Usage: /search <query>",
            "Execution failed; inspect local diagnostics: private-diagnostic-marker",
        ] {
            let item = TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Error,
                text: text.into(),
            };
            assert_eq!(
                transcript_item(&item),
                json!({"type":"command_output","data":{"kind":"status","text":"A terminal command could not run."}})
            );
            assert_eq!(serde_json::to_value(item).unwrap()["data"]["text"], text);
        }
    }

    #[test]
    fn error_transcripts_use_the_same_sanitized_class_as_live_events() {
        use crate::output::OutputSink;
        let detail = "private-diagnostic-marker Authorization: Bearer abcdefghijklmnopqrstuvwxyz";
        let expected = json!({"type":"error","data":{"error":{"title":EXECUTION_FAILED_CODE,"detail":EXECUTION_FAILED_MESSAGE}}});
        let local = TranscriptItem::Error {
            error: TranscriptError {
                title: detail.into(),
                detail: detail.into(),
            },
        };
        assert_eq!(transcript_item(&local), expected);
        assert!(
            serde_json::to_string(&local)
                .unwrap()
                .contains("private-diagnostic-marker")
        );
        let sink = crate::server::sink::SessionSink::new(Vec::new());
        sink.error(detail);
        let saved = sink.transcript();
        assert!(
            matches!(saved.as_slice(), [TranscriptItem::Error { error }] if error.detail == detail)
        );
        assert_eq!(transcript_item(&saved[0]), expected);
        let legacy = TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Error,
            text: EXECUTION_FAILED_MESSAGE.into(),
        };
        assert_eq!(transcript_item(&legacy), expected);
        assert_eq!(
            event(&SessionEvent::Error(detail.into())),
            json!({"kind":"error","code":EXECUTION_FAILED_CODE,"message":EXECUTION_FAILED_MESSAGE})
        );
        let status = TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "Building".into(),
        };
        assert!(matches!(
            without_error_diagnostics(&status),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn transcript_and_events_omit_recorded_inspection_sections() {
        use crate::protocol::inspection::tests::{activity, evidence};
        let inspection = evidence();
        let activity = activity(inspection.clone());
        let result = activity.tool_result.as_ref().unwrap().as_ref().clone();
        let item = crate::protocol::TranscriptItem::ToolActivity(activity.clone());
        let group =
            crate::protocol::TranscriptItem::ExecutionGroup(crate::protocol::ExecutionGroup {
                id: 1,
                finished: true,
                tools: vec![activity],
            });
        for value in [
            transcript_item(&item),
            transcript_item(&group),
            event(&SessionEvent::ToolResult {
                id: "call".into(),
                result: Box::new(result),
                timing: Default::default(),
            }),
            event(&SessionEvent::InspectionUpdated(inspection)),
        ] {
            let serialized = value.to_string();
            assert!(!serialized.contains("retained output"));
            assert!(!serialized.contains("sections"));
            assert!(serialized.contains("bg-1"));
        }
        let legacy = crate::protocol::ToolResult::legacy(
            "old".into(),
            crate::protocol::ToolExecutionStatus::Succeeded,
        );
        assert!(
            serde_json::to_value(&legacy)
                .unwrap()
                .get("inspection")
                .is_none()
        );
        assert!(
            serde_json::from_value::<crate::protocol::ToolResult>(
                serde_json::to_value(legacy).unwrap()
            )
            .unwrap()
            .inspection
            .is_none()
        );
    }

    #[test]
    fn stream_snapshots_carry_only_the_newest_entries_that_fit() {
        let small: Vec<String> = (0..500).map(|i| format!("entry {i}")).collect();
        assert_eq!(tail_offset(&small, SNAPSHOT_ENTRIES, SNAPSHOT_BYTES), 400);
        assert_eq!(
            tail_offset(&small[..10], SNAPSHOT_ENTRIES, SNAPSHOT_BYTES),
            0
        );
        let empty: Vec<String> = Vec::new();
        assert_eq!(tail_offset(&empty, SNAPSHOT_ENTRIES, SNAPSHOT_BYTES), 0);

        // Bulky tool output: only what fits in the byte budget.
        let bulky: Vec<String> = (0..40).map(|_| "x".repeat(100 * 1024)).collect();
        let start = tail_offset(&bulky, SNAPSHOT_ENTRIES, SNAPSHOT_BYTES);
        assert_eq!(bulky.len() - start, 10);

        // One huge newest entry is still shown when it fits the hard bound...
        let mut huge = small.clone();
        huge.push("y".repeat(3 * 1024 * 1024));
        assert_eq!(
            tail_offset(&huge, SNAPSHOT_ENTRIES, SNAPSHOT_BYTES),
            huge.len() - 1
        );
        // ...and left to paging when it does not.
        huge.push("z".repeat(7 * 1024 * 1024));
        assert_eq!(
            tail_offset(&huge, SNAPSHOT_ENTRIES, SNAPSHOT_BYTES),
            huge.len()
        );
    }

    #[test]
    fn published_contract_fixtures_match_real_projections_and_decisions() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../docs/server-contract.json")).unwrap();
        assert_eq!(fixture["version"], "experimental-v0");
        for answer in fixture["answers"].as_array().unwrap() {
            let decoded: Answer = serde_json::from_value(answer.clone()).unwrap();
            assert_eq!(serde_json::to_value(&decoded).unwrap(), *answer);
            decoded.outcome().unwrap();
        }
        let both = json!({"kind":"question","choices":[0],"text":"main"});
        assert!(
            serde_json::from_value::<Answer>(both)
                .unwrap()
                .outcome()
                .is_err()
        );
        let prompt_id = 8;
        let diff = crate::diff::build_file_diff("report.txt".into(), None, "report-ready\n");
        let worker_prompt = R::Permission {
            scope: crate::interaction::ApprovalScope::Files,
            request_id: prompt_id,
            command: format!(
                "write: \"report.txt\" [workspace-write]\n\n[Diff preview] +1 -0\n{}",
                diff.render_for_hook()
            ),
            origin: Some("task 'report', subagent batch (sub-2)".into()),
        };
        let mut reply = fixture["requests"]["answer"]["answer"].clone();
        let answer: Answer = serde_json::from_value(reply.clone()).unwrap();
        assert!(matches!(answer.outcome().unwrap(), O::Permission(P::Deny)));
        reply["origin"] = interaction(&worker_prompt)["origin"].clone();
        assert!(serde_json::from_value::<Answer>(reply).is_err());

        let events = [
            SessionEvent::UserMessage("Hello".into()),
            SessionEvent::FollowUpMessage(followup(crate::protocol::FollowUpState::Queued)),
            SessionEvent::FollowUpDelivered(followup(crate::protocol::FollowUpState::Delivered)),
            SessionEvent::AssistantDelta("Hi".into()),
            SessionEvent::AssistantDone,
            SessionEvent::Lifecycle {
                run_id: Some("run-1".into()),
                state: "running".into(),
            },
            SessionEvent::Interaction(worker_prompt),
            SessionEvent::InteractionResolved(prompt_id),
            SessionEvent::Error("private diagnostic must not cross wire".into()),
            SessionEvent::Notice("Verification skipped: no checks configured.".into()),
            SessionEvent::ResyncRequired,
            SessionEvent::ToolResult {
                id: "call-1".into(),
                result: Box::new(edit_result()),
                timing: crate::protocol::ToolCallTiming {
                    started_at_ms: Some(1_700_000_000_000),
                    finished_at_ms: Some(1_700_000_001_250),
                    legacy_duration_ms: Some(1250),
                },
            },
        ];
        assert_eq!(
            json!(events.iter().map(event).collect::<Vec<_>>()),
            fixture["events"]
        );
        assert_eq!(
            interaction(&R::Permission {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 7,
                command: "echo fixture".into(),
                origin: None
            }),
            fixture["permission_prompt"]
        );
        assert!(
            serde_json::from_value::<Answer>(
                json!({"kind":"permission","decision":"deny","approve_all":true})
            )
            .is_err()
        );
    }

    #[test]
    fn family_prompts_preserve_exact_scopes_and_advertise_variation() {
        use crate::interaction::ApprovalScope;
        let request = R::Permission {
            request_id: 8,
            command: "git log".into(),
            origin: None,
            scope: ApprovalScope::CommandFamily("Git log limits"),
        };
        let wire = interaction(&request);
        assert_eq!(wire["family"], "Git log limits");
        assert_eq!(wire["scope"], "command_family");
        assert_eq!(
            wire["decisions"],
            json!([
                "allow_once",
                "allow_matching",
                "allow_similar",
                "allow_for_project",
                "deny_for_project",
                "deny"
            ])
        );
        let answer = Answer::Permission {
            decision: "allow_similar".into(),
        }
        .outcome()
        .unwrap();
        assert!(matches!(answer, O::Permission(P::AllowSimilar)));
        for scope in [
            ApprovalScope::ExactCommand,
            ApprovalScope::Files,
            ApprovalScope::FileRead,
            ApprovalScope::Once,
            ApprovalScope::HttpsRead,
        ] {
            assert!(!scope.accepts(&P::AllowSimilar));
        }
    }

    #[test]
    fn a_group_advertises_no_lasting_decision() {
        use crate::interaction::ApprovalScope;
        let fixture: Value =
            serde_json::from_str(include_str!("../../docs/server-contract.json")).unwrap();
        let scope = ApprovalScope::Group(2);
        let wire = interaction(&R::Permission {
            scope,
            request_id: 9,
            command: "1. git push origin main\n2. rm -r old\n\nIf one fails, the rest ask again."
                .into(),
            origin: None,
        });
        assert_eq!(wire, fixture["group_prompt"]);
        for decision in wire["decisions"].as_array().unwrap() {
            let answer = Answer::Permission {
                decision: decision.as_str().unwrap().into(),
            };
            let O::Permission(answer) = answer.outcome().unwrap() else {
                panic!("not a permission answer");
            };
            assert!(scope.accepts(&answer));
        }
        for answer in [P::AllowMatching, P::AllowForProject, P::DenyForProject] {
            assert!(!scope.accepts(&answer));
        }
        assert!(!ApprovalScope::Once.accepts(&P::AskSeparately));
    }

    #[test]
    fn recommendations_advertise_the_actual_scope_and_do_not_change_once() {
        use crate::interaction::{ApprovalScope, SandboxAccess, SandboxEscalationKind};
        for (scope, expected) in [
            (ApprovalScope::SuggestedFamily("Git"), "allow_similar"),
            (ApprovalScope::SuggestedHttpsRead, "allow_matching"),
        ] {
            let wire = interaction(&R::Permission {
                scope,
                request_id: 1,
                command: "cmd".into(),
                origin: None,
            });
            assert_eq!(wire["recommended_decision"], expected);
        }
        for (access, label) in [
            (SandboxAccess::Network, "network"),
            (SandboxAccess::Outside, "outside"),
        ] {
            let kind = SandboxEscalationKind::Family {
                access,
                detail: "same target",
            };
            let wire = interaction(&R::SandboxEscalation {
                kind,
                request_id: 2,
                command: "cmd".into(),
                origin: None,
            });
            assert_eq!(wire["similar_access"], label);
            assert_eq!(wire["recommended_decision"], "allow_similar");
            assert_eq!(wire["command_and_sandbox"], false);
            let answer = Answer::Sandbox {
                decision: "allow_similar".into(),
            }
            .outcome()
            .unwrap();
            assert!(matches!(answer, O::SandboxEscalation(E::AllowSimilar)));
            assert!(kind.accepts(&E::AllowSimilar));
        }
        for kind in [
            SandboxEscalationKind::SandboxOnly,
            SandboxEscalationKind::CommandAndSandbox,
            SandboxEscalationKind::DestructiveCommandAndSandbox,
        ] {
            assert!(!kind.accepts(&E::AllowSimilar));
        }
    }

    #[test]
    fn scoped_read_never_offers_a_persistent_decision() {
        let request = R::Permission {
            request_id: 2,
            command: "read".into(),
            origin: None,
            scope: crate::interaction::ApprovalScope::HttpsRead,
        };
        assert_eq!(
            interaction(&request)["decisions"],
            json!(["allow_once", "allow_matching", "deny"])
        );
        assert_eq!(interaction(&request)["scope"], "https_read");
    }

    /// One representative event per `SessionEvent` variant. This list, plus the
    /// exhaustive `event_kind` match, is what makes the published-kind check
    /// cover the whole enum rather than the convenient half of it.
    pub(crate) fn representative_events() -> Vec<SessionEvent> {
        vec![
            SessionEvent::ResyncRequired,
            SessionEvent::UserMessage("Hello".into()),
            SessionEvent::FollowUpMessage(followup(crate::protocol::FollowUpState::Queued)),
            SessionEvent::FollowUpDelivered(followup(crate::protocol::FollowUpState::Delivered)),
            SessionEvent::MessageDelivery {
                run_id: "run-1".into(),
                request_id: "request-2".into(),
                state: "delivered".into(),
            },
            SessionEvent::AssistantDelta("Hi".into()),
            SessionEvent::AssistantDone,
            SessionEvent::AssistantDraft("H".into()),
            SessionEvent::AssistantDraftWithdrawn,
            SessionEvent::ReasoningDelta("thinking".into()),
            SessionEvent::AttemptStarted,
            SessionEvent::AttemptDiscarded,
            SessionEvent::ToolStarted {
                call: crate::output::ToolCallStart {
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                },
                timing: Default::default(),
            },
            SessionEvent::ToolOutput {
                id: "call-1".into(),
                text: "partial".into(),
            },
            SessionEvent::ToolResult {
                id: "call-1".into(),
                result: Box::new(edit_result()),
                timing: Default::default(),
            },
            SessionEvent::Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                cost_micros: None,
                context: Default::default(),
            },
            SessionEvent::InspectionUpdated(crate::protocol::inspection::ToolInspection {
                id: crate::protocol::inspection::InspectionId::new(uuid::Uuid::now_v7()),
                kind: crate::protocol::inspection::InspectionKind::BackgroundTask,
                task_id: "bg-1".into(),
                state: crate::protocol::inspection::InspectionState::Running,
                sections: Vec::new(),
            }),
            SessionEvent::Plan(Box::default()),
            SessionEvent::Todos(vec![crate::todo::TodoItem {
                content: "Ship it".into(),
                status: crate::todo::TodoStatus::Pending,
            }]),
            SessionEvent::Goal(Some(crate::goal::GoalRecord {
                id: "goal-1".into(),
                objective: "Ship it".into(),
                state: crate::goal::GoalState::Active,
                reason: None,
                question_timeout_seconds: 0,
                created_at_ms: 1,
                updated_at_ms: 2,
            })),
            SessionEvent::Completion(Box::new(completion_report())),
            SessionEvent::Status("working".into()),
            SessionEvent::Notice(
                "Post-edit verification skipped: no checks are configured or detected.".into(),
            ),
            SessionEvent::Error("private diagnostic must not cross wire".into()),
            SessionEvent::Interaction(R::Permission {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 7,
                command: "echo fixture".into(),
                origin: None,
            }),
            SessionEvent::InteractionResolved(7),
            SessionEvent::Lifecycle {
                run_id: Some("run-1".into()),
                state: "running".into(),
            },
        ]
    }

    fn followup(state: crate::protocol::FollowUpState) -> crate::protocol::FollowUpMessage {
        crate::protocol::FollowUpMessage {
            recovery: None,
            run_id: "run-1".into(),
            request_id: "request-2".into(),
            text: "Include edge cases".into(),
            images: Vec::new(),
            state,
        }
    }

    /// A successful mutation result, so the published diff shape stays pinned.
    pub(crate) fn edit_result() -> crate::protocol::ToolResult {
        let diff = crate::diff::FileDiff {
            path: "src/main.rs".into(),
            status: crate::diff::DiffStatus::Modified,
            hunks: vec![crate::diff::DiffHunk {
                old_start: 1,
                new_start: 1,
                lines: vec![
                    crate::diff::DiffLine {
                        kind: crate::diff::DiffLineKind::Removed,
                        content: "fn old() {}".into(),
                        old_line: Some(1),
                        new_line: None,
                    },
                    crate::diff::DiffLine {
                        kind: crate::diff::DiffLineKind::Added,
                        content: "fn new() {}".into(),
                        old_line: None,
                        new_line: Some(1),
                    },
                ],
            }],
            truncated: false,
            old_size: Some(12),
            new_size: 12,
            added_lines: 1,
            removed_lines: 1,
            additional_files: Box::default(),
            net: None,
        };
        let mut result = crate::protocol::ToolResult::legacy(
            "Edited src/main.rs".into(),
            crate::protocol::ToolExecutionStatus::Succeeded,
        );
        result.content = crate::protocol::ToolResultContent::Edit {
            summary: "Edited src/main.rs".into(),
            diff: Box::new(diff),
        };
        result
    }

    fn completion_report() -> crate::completion_report::CompletionReport {
        crate::completion_report::CompletionReport {
            status: crate::completion_report::CompletionStatus::Completed,
            completion_guard: None,
            changed_files: Vec::new(),
            verification: None,
            verification_evidence: None,
            review: None,
            authorization: Default::default(),
            usage: crate::completion_report::CompletionUsage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                cost_micros: None,
                session_budget: Default::default(),
                budget_exhaustion: None,
            },
            caveats: Vec::new(),
        }
    }

    /// Every emitted kind is published in the fixture and documented in the
    /// reader-facing event table, so neither can drift behind the server.
    #[test]
    fn published_event_kinds_cover_every_variant_and_are_documented() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../docs/server-contract.json")).unwrap();
        let published = fixture["event_kinds"]
            .as_array()
            .expect("the fixture publishes an event_kinds list")
            .iter()
            .map(|kind| {
                kind.as_str()
                    .expect("a published event kind is a string")
                    .to_string()
            })
            .collect::<std::collections::BTreeSet<_>>();
        let samples = representative_events();
        for sample in &samples {
            assert_eq!(
                event(sample)["kind"],
                json!(event_kind(sample)),
                "the projection and the published kind must agree"
            );
        }
        let emitted = samples
            .iter()
            .map(|sample| event_kind(sample).to_string())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            emitted, published,
            "publish every SessionEvent kind in docs/server-contract.json"
        );
        assert_eq!(
            documented_event_kinds(),
            published,
            "the docs/server.md event table must list every published kind"
        );
    }

    /// Kinds listed in the `## Event stream` table of the published docs.
    fn documented_event_kinds() -> std::collections::BTreeSet<String> {
        let docs = include_str!("../../docs/server.md");
        let section = docs
            .split("## Event stream")
            .nth(1)
            .expect("docs/server.md has an event stream section");
        let table = section.split("\n## ").next().unwrap_or_default();
        table
            .lines()
            .filter_map(|line| {
                let cell = line.strip_prefix('|')?.split('|').next()?.trim();
                let kind = cell.strip_prefix('`')?.strip_suffix('`')?;
                (kind != "kind").then(|| kind.to_string())
            })
            .collect()
    }
}
