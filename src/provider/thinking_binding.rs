//! Keeps signed Claude thinking valid when a conversation changes.
//!
//! Current Claude models bind every thinking block to the system prompt, the
//! tools and the messages that came before it, and reject a request that sends
//! the block back after any of those changed. Bonsai rewrites history on
//! purpose (compaction, archived episodes, mode switches), so each response
//! stores a digest of the conversation it answered. A block is sent again only
//! while that digest still matches; otherwise the turn keeps its text and tool
//! calls and loses the thinking alone.

use std::collections::HashMap;

use serde_json::{Value, json};

/// Stands in for a turn that held nothing except dropped thinking. The API
/// rejects an assistant message without content.
const EMPTY_TURN_TEXT: &str = "(no visible reply)";

/// Digest of each thinking block's original conversation, by block key.
pub(crate) type ThinkingBindings = HashMap<String, String>;

/// Opaque identity of a thinking block: its signature or its redacted data.
pub(crate) fn thinking_key(block: &Value) -> Option<&str> {
    let field = match block.get("type").and_then(Value::as_str) {
        Some("thinking") => "signature",
        Some("redacted_thinking") => "data",
        _ => return None,
    };
    Some(block.get(field).and_then(Value::as_str).unwrap_or_default())
}

/// Digest of the whole conversation in `body`, for the response it produces.
pub(crate) fn conversation_digest(body: &Value) -> String {
    let mut prefix = PrefixHasher::new(body);
    let mut last_key = None;
    for message in messages(body) {
        prefix.push(message);
        last_key = last_thinking_key(message).or(last_key);
    }
    prefix.digest(last_key)
}

/// Remove thinking blocks whose conversation no longer matches `bindings`.
/// A block without a stored digest counts as changed. Returns how many blocks
/// were removed.
pub(crate) fn drop_unbound_thinking(body: &mut Value, bindings: &ThinkingBindings) -> usize {
    let mut prefix = PrefixHasher::new(body);
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut dropped = 0;
    // Each block also records the thinking sent before it, so a removed block
    // must not count as the predecessor of a later one.
    let mut last_key: Option<String> = None;
    for message in messages {
        if let Some(key) = last_thinking_key(message) {
            let expected = prefix.digest(last_key.as_deref());
            let bound = thinking_keys(message).all(|key| bindings.get(key) == Some(&expected));
            if bound {
                last_key = Some(key.to_string());
            } else {
                dropped += remove_thinking(message);
            }
        }
        prefix.push(message);
    }
    dropped
}

fn messages(body: &Value) -> impl Iterator<Item = &Value> {
    body.get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn blocks(message: &Value) -> impl DoubleEndedIterator<Item = &Value> {
    message
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
}

fn thinking_keys(message: &Value) -> impl DoubleEndedIterator<Item = &str> {
    blocks(message).filter_map(thinking_key)
}

fn last_thinking_key(message: &Value) -> Option<&str> {
    thinking_keys(message).next_back()
}

fn remove_thinking(message: &mut Value) -> usize {
    let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
        return 0;
    };
    let before = content.len();
    content.retain(|block| thinking_key(block).is_none());
    let removed = before - content.len();
    if content.is_empty() {
        content.push(json!({"type": "text", "text": EMPTY_TURN_TEXT}));
    }
    removed
}

/// Running hash over the parts the API compares. Cache markers and thinking
/// are left out because neither counts as an edit there.
struct PrefixHasher(blake3::Hasher);

impl PrefixHasher {
    fn new(body: &Value) -> Self {
        let mut hasher = blake3::Hasher::new();
        // The API joins system blocks before comparing, so a moved cache
        // breakpoint is not a change.
        match body.get("system") {
            Some(Value::String(text)) => {
                hasher.update(text.as_bytes());
            }
            Some(Value::Array(parts)) => {
                for text in parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                {
                    hasher.update(text.as_bytes());
                }
            }
            _ => {}
        }
        // Tool order does not matter to the API.
        let mut tools = body
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(without_cache_marker)
            .collect::<Vec<_>>();
        tools.sort_unstable();
        for tool in tools {
            hasher.update(b"\0tool\0");
            hasher.update(tool.as_bytes());
        }
        Self(hasher)
    }

    fn push(&mut self, message: &Value) {
        self.0.update(b"\0message\0");
        if let Some(role) = message.get("role").and_then(Value::as_str) {
            self.0.update(role.as_bytes());
        }
        for block in blocks(message).filter(|block| thinking_key(block).is_none()) {
            self.0.update(b"\0block\0");
            self.0.update(without_cache_marker(block).as_bytes());
        }
    }

    fn digest(&self, previous_thinking: Option<&str>) -> String {
        let mut hasher = self.0.clone();
        hasher.update(b"\0previous\0");
        hasher.update(previous_thinking.unwrap_or_default().as_bytes());
        hasher.finalize().to_hex().to_string()
    }
}

fn without_cache_marker(value: &Value) -> String {
    match value {
        Value::Object(fields) if fields.contains_key("cache_control") => {
            let mut fields = fields.clone();
            fields.remove("cache_control");
            Value::Object(fields).to_string()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": [{"type": "text", "text": text}]})
    }

    fn assistant(signature: &str, text: &str) -> Value {
        json!({"role": "assistant", "content": [
            {"type": "thinking", "thinking": "", "signature": signature},
            {"type": "text", "text": text},
        ]})
    }

    fn body(system: &str, tools: &[&str], messages: Vec<Value>) -> Value {
        let tools = tools
            .iter()
            .map(|name| json!({"name": name, "input_schema": {}}))
            .collect::<Vec<_>>();
        json!({"system": system, "tools": tools, "messages": messages})
    }

    /// Two answered turns plus a new question, with the digests the two
    /// answers were stored under.
    fn conversation() -> (Value, ThinkingBindings) {
        let first = body("rules", &["read", "edit"], vec![user("one")]);
        let second = body(
            "rules",
            &["read", "edit"],
            vec![user("one"), assistant("s1", "a"), user("two")],
        );
        let bindings = ThinkingBindings::from([
            ("s1".to_string(), conversation_digest(&first)),
            ("s2".to_string(), conversation_digest(&second)),
        ]);
        let third = body(
            "rules",
            &["read", "edit"],
            vec![
                user("one"),
                assistant("s1", "a"),
                user("two"),
                assistant("s2", "b"),
                user("three"),
            ],
        );
        (third, bindings)
    }

    fn kept(body: &Value) -> Vec<&str> {
        messages(body).flat_map(thinking_keys).collect()
    }

    #[test]
    fn a_growing_conversation_keeps_all_thinking() {
        let (mut body, bindings) = conversation();
        let original = body.clone();
        assert_eq!(drop_unbound_thinking(&mut body, &bindings), 0);
        assert_eq!(body, original);
    }

    #[test]
    fn cache_markers_and_tool_order_are_not_changes() {
        let (mut body, bindings) = conversation();
        body["system"] = json!([
            {"type": "text", "text": "ru", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "les"},
        ]);
        body["tools"].as_array_mut().unwrap().reverse();
        body["tools"][0]["cache_control"] = json!({"type": "ephemeral"});
        body["messages"][2]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
        assert_eq!(drop_unbound_thinking(&mut body, &bindings), 0);
    }

    #[test]
    fn a_changed_system_prompt_or_tool_list_drops_all_thinking_only() {
        for change in ["system", "tools"] {
            let (mut body, bindings) = conversation();
            if change == "system" {
                body["system"] = json!("other rules");
            } else {
                body["tools"].as_array_mut().unwrap().pop();
            }
            assert_eq!(drop_unbound_thinking(&mut body, &bindings), 2, "{change}");
            assert!(kept(&body).is_empty());
            assert_eq!(
                body["messages"][1]["content"],
                json!([{"type": "text", "text": "a"}])
            );
        }
    }

    #[test]
    fn an_edited_message_drops_only_later_thinking() {
        let (mut body, bindings) = conversation();
        body["messages"][2] = user("two, edited");
        assert_eq!(drop_unbound_thinking(&mut body, &bindings), 1);
        assert_eq!(kept(&body), ["s1"]);
    }

    /// Thinking that was left out of a request cannot come back in front of
    /// the answer to that request, even if the old text returns.
    #[test]
    fn restored_text_does_not_revive_thinking_before_a_newer_answer() {
        let (mut edited, mut bindings) = conversation();
        edited["messages"][0] = user("one, edited");
        drop_unbound_thinking(&mut edited, &bindings);
        bindings.insert("s3".to_string(), conversation_digest(&edited));

        let (mut restored, _) = conversation();
        let history = restored["messages"].as_array_mut().unwrap();
        history.push(assistant("s3", "c"));
        history.push(user("four"));
        drop_unbound_thinking(&mut restored, &bindings);
        assert_eq!(kept(&restored), ["s1", "s2"]);
    }

    #[test]
    fn thinking_without_a_digest_is_dropped_and_leaves_a_valid_turn() {
        let mut body = body(
            "rules",
            &[],
            vec![
                user("one"),
                json!({"role": "assistant", "content": [
                    {"type": "redacted_thinking", "data": "opaque"},
                ]}),
                user("two"),
            ],
        );
        assert_eq!(
            drop_unbound_thinking(&mut body, &ThinkingBindings::new()),
            1
        );
        assert_eq!(body["messages"][1]["content"][0]["text"], EMPTY_TURN_TEXT);
    }
}
