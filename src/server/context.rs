//! What fills a session's context window, shaped for clients.
//!
//! The engine's report carries previews of every message. Clients get names,
//! sizes and the controls each row accepts, never the content itself.
use serde::Serialize;

use crate::agent::ContextReport;
use crate::context_view::{ContextInclusion, ContextNode, ContextNodeKind};

/// A chat message at least this large gets its own row; smaller ones are
/// summed, so a long conversation stays one line.
const LARGE_MESSAGE_TOKENS: usize = 1_500;
/// Labels are one line of a narrow panel.
const LABEL_CHARS: usize = 160;

/// Context window use without the content that fills it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ContextView {
    /// Estimated tokens the next request sends.
    pub(crate) used: usize,
    /// The model's context window.
    pub(crate) limit: usize,
    /// Where the agent compacts by itself.
    pub(crate) compact_at: usize,
    /// Messages and replies without a row of their own.
    pub(crate) messages: MessageTotal,
    /// Sent with every request; not editable per session.
    pub(crate) always: Vec<AlwaysItem>,
    /// Conversation rows the operator can control, oldest first.
    pub(crate) items: Vec<ContextItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct MessageTotal {
    pub(crate) count: usize,
    pub(crate) tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AlwaysItem {
    pub(crate) label: String,
    pub(crate) tokens: usize,
}

/// One controllable row of the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ContextItem {
    pub(crate) id: String,
    /// The tool's name, or `message` / `summary`.
    pub(crate) kind: String,
    pub(crate) label: String,
    pub(crate) tokens: usize,
    pub(crate) pinned: bool,
    pub(crate) shortened: bool,
    pub(crate) left_out: bool,
    /// Only tool output can be shortened.
    pub(crate) can_shorten: bool,
    /// The originals behind this row can be put back.
    pub(crate) restorable: bool,
}

impl ContextView {
    pub(crate) fn from_report(report: &ContextReport) -> Self {
        let mut view = Self {
            used: report.used_tokens(),
            limit: report.budget_tokens,
            compact_at: report.auto_compaction_tokens,
            ..Self::default()
        };
        for root in &report.ledger {
            match root.kind {
                ContextNodeKind::SystemRoot => {
                    view.always.extend(root.children.iter().map(always_item));
                }
                ContextNodeKind::ToolSchemasRoot => view.always.push(AlwaysItem {
                    label: "Tool descriptions".to_owned(),
                    tokens: root.tokens,
                }),
                ContextNodeKind::ToolsRoot => view
                    .items
                    .extend(root.children.iter().map(|node| tool_item(report, node))),
                ContextNodeKind::ChatRoot => {
                    for node in &root.children {
                        view.chat_row(report, node);
                    }
                }
                _ => {}
            }
        }
        view.always.retain(|item| item.tokens > 0);
        view
    }

    fn chat_row(&mut self, report: &ContextReport, node: &ContextNode) {
        let control = report.control_for(node.id.as_str());
        let restorable = report.summary_source_available(node.id.as_str());
        if restorable || control.is_active() || node.tokens >= LARGE_MESSAGE_TOKENS {
            self.items.push(ContextItem {
                id: node.id.as_str().to_owned(),
                kind: if restorable { "summary" } else { "message" }.to_owned(),
                label: if restorable {
                    "Summary of earlier messages".to_owned()
                } else {
                    one_line(&node.preview)
                },
                tokens: node.tokens,
                pinned: control.pinned,
                shortened: control.stubbed,
                left_out: control.drop_next_turn,
                can_shorten: false,
                restorable,
            });
        } else if node.inclusion != ContextInclusion::NotSent {
            self.messages.count += 1;
            self.messages.tokens += node.tokens;
        }
    }
}

fn always_item(node: &ContextNode) -> AlwaysItem {
    AlwaysItem {
        label: match node.kind {
            ContextNodeKind::Persona => "Agent instructions".to_owned(),
            ContextNodeKind::ProjectEnvironment => "Project overview".to_owned(),
            ContextNodeKind::VolatileState => "Current state".to_owned(),
            ContextNodeKind::ProjectInstructions => "Project instructions".to_owned(),
            ContextNodeKind::MemoryIndex => "Memory".to_owned(),
            ContextNodeKind::Summary => "Chat summary".to_owned(),
            _ => one_line(&node.label),
        },
        tokens: node.tokens,
    }
}

fn tool_item(report: &ContextReport, node: &ContextNode) -> ContextItem {
    let id = node.id.as_str();
    let control = report.control_for(id);
    // The ledger labels a call `name · call_id`; reads add their freshness.
    let kind = node.label.split(" · ").next().unwrap_or_default().trim();
    let target = node
        .children
        .iter()
        .find(|child| child.kind == ContextNodeKind::ToolInput)
        .and_then(|input| call_target(&input.preview));
    ContextItem {
        id: id.to_owned(),
        kind: kind.to_owned(),
        label: target.unwrap_or_else(|| kind.to_owned()),
        tokens: node.tokens,
        pinned: control.pinned,
        shortened: control.stubbed,
        left_out: control.drop_next_turn,
        can_shorten: true,
        restorable: report.summary_source_available(id),
    }
}

/// The argument that tells one call from another. A preview cut in the middle
/// of a large argument is no longer JSON, so fall back to its text.
fn call_target(arguments: &str) -> Option<String> {
    const KEYS: [&str; 10] = [
        "path",
        "file_path",
        "command",
        "pattern",
        "query",
        "url",
        "symbol",
        "name",
        "agent",
        "description",
    ];
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    KEYS.iter()
        .find_map(|key| value.get(key).and_then(serde_json::Value::as_str))
        .map(one_line)
        .filter(|text| !text.is_empty())
}

fn one_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= LABEL_CHARS {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(LABEL_CHARS).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_named_by_the_argument_that_identifies_it() {
        assert_eq!(
            call_target(r#"{"limit":20,"path":"src/main.rs"}"#).as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            call_target("{\"command\":\"\\ncargo test\\nmore\"}").as_deref(),
            Some("cargo test")
        );
        assert_eq!(call_target(r#"{"limit":20}"#), None);
        assert_eq!(call_target("{\"content\": \"cut off"), None);
    }

    #[test]
    fn long_labels_stay_on_one_bounded_line() {
        let label = one_line(&"ą".repeat(LABEL_CHARS + 40));
        assert_eq!(label.chars().count(), LABEL_CHARS + 1);
        assert!(label.ends_with('…'));
    }
}
