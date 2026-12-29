//! Preserve the provider's original single call and single result while
//! keeping each read and its provenance separately in the local history.
use crate::agent::Agent;
use crate::tool::ReadRegionTool;
use async_openai::types::chat::{
    ChatCompletionMessageToolCalls as Call, ChatCompletionRequestMessage as Message,
    ChatCompletionRequestToolMessageContent as Content,
};
use serde_json::{Value, json};

pub(super) fn project(
    agent: &Agent,
    messages: &mut Vec<Message>,
    sources: &mut Vec<Option<usize>>,
) {
    // Work back to front so a splice cannot move an earlier group.
    for index in (0..messages.len()).rev() {
        let Message::Assistant(assistant) = &messages[index] else {
            continue;
        };
        let Some(calls) = assistant.tool_calls.as_deref() else {
            continue;
        };
        let [Call::Function(first), rest @ ..] = calls else {
            continue;
        };
        if rest.is_empty() || first.function.name != "read_region" {
            continue;
        }
        let Some(group) = agent.tool_call_identities.read_group(&first.id) else {
            continue;
        };
        let start = index + 1;
        let end = start + calls.len();
        let Some(outputs) = messages.get(start..end) else {
            continue;
        };
        let Some((args, content)) = join(agent, calls, outputs, &group) else {
            continue;
        };
        let Message::Assistant(assistant) = &mut messages[index] else {
            continue;
        };
        let Some(calls) = &mut assistant.tool_calls else {
            continue;
        };
        let Call::Function(call) = &mut calls[0] else {
            continue;
        };
        call.function.name = "read_files".into();
        call.function.arguments = args;
        calls.truncate(1);
        let Message::Tool(result) = &mut messages[start] else {
            continue;
        };
        result.content = Content::Text(content);
        messages.drain(start + 1..end);
        sources.drain(start + 1..end);
    }
}

fn join(
    agent: &Agent,
    calls: &[Call],
    outputs: &[Message],
    group: &[String],
) -> Option<(String, String)> {
    if calls.len() != group.len() {
        return None;
    }
    let mut paths = Vec::with_capacity(group.len());
    let mut rows = Vec::with_capacity(group.len());
    for ((id, call), output) in group.iter().zip(calls).zip(outputs) {
        let Call::Function(call) = call else {
            return None;
        };
        let Message::Tool(result) = output else {
            return None;
        };
        let Content::Text(content) = &result.content else {
            return None;
        };
        if id != &call.id || id != &result.tool_call_id || call.function.name != "read_region" {
            return None;
        }
        let args: Value = serde_json::from_str(&call.function.arguments).ok()?;
        let path = args.get("path")?.as_str()?;
        paths.push(path.to_owned());
        let complete = agent
            .tool_context_details
            .get(id)
            .and_then(|detail| detail.read_evidence.as_ref())
            .filter(|read| {
                args["start_line"] == 1
                    && args["end_line"] == read.observation().window().requested_limit
            })
            .and_then(|read| ReadRegionTool::grouped_body(path, content, read));
        rows.push(match complete {
            Some((lines, total)) => json!({"path":path, "output":lines, "eof":total}),
            None => json!({"path":path, "output":content}),
        });
    }
    Some((
        json!({"paths": paths}).to_string(),
        Value::Array(rows).to_string(),
    ))
}
