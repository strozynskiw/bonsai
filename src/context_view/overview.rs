//! What fills the context window, in plain categories.
//!
//! Every surface shows this one summary, so the terminal and the GUI always
//! agree. Each ledger row belongs to exactly one category. Sizes are the
//! report's own estimates; anything the report cannot measure has no number.

use super::*;

/// Largest rows listed per category; the rest are summed.
const ITEM_LIMIT: usize = 40;
/// Labels are one line of a narrow panel.
const LABEL_CHARS: usize = 160;
/// How many rows a hint may point at.
const HINT_ITEMS: usize = 3;

/// One kind of content in the window, named for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ContextCategory {
    Files,
    ToolOutput,
    Messages,
    Summaries,
    Memories,
    Notes,
    SystemPrompt,
    Instructions,
    Skills,
    Subagents,
    RepoMap,
    BuiltInTools,
    McpTools,
    NextMessage,
    Overhead,
}

impl ContextCategory {
    /// Stable name used by clients.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::ToolOutput => "tool_output",
            Self::Messages => "messages",
            Self::Summaries => "summaries",
            Self::Memories => "memories",
            Self::Notes => "notes",
            Self::SystemPrompt => "system_prompt",
            Self::Instructions => "instructions",
            Self::Skills => "skills",
            Self::Subagents => "subagents",
            Self::RepoMap => "repo_map",
            Self::BuiltInTools => "tools",
            Self::McpTools => "mcp_tools",
            Self::NextMessage => "next_message",
            Self::Overhead => "overhead",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Files => "Files read",
            Self::ToolOutput => "Tool output",
            Self::Messages => "Messages",
            Self::Summaries => "Summaries",
            Self::Memories => "Memories",
            Self::Notes => "Notes from bonsai",
            Self::SystemPrompt => "System prompt",
            Self::Instructions => "Project instructions",
            Self::Skills => "Skills",
            Self::Subagents => "Subagents",
            Self::RepoMap => "Repository map",
            Self::BuiltInTools => "Built-in tools",
            Self::McpTools => "MCP tools",
            Self::NextMessage => "Next message",
            Self::Overhead => "Request format",
        }
    }

    /// One short line saying what the category holds.
    pub(crate) const fn describe(self) -> &'static str {
        match self {
            Self::Files => "Files the agent has read.",
            Self::ToolOutput => "Commands, searches, edits and their results.",
            Self::Messages => "What you and the agent wrote.",
            Self::Summaries => "Short versions of earlier parts of this chat.",
            Self::Memories => "Saved memories that matched your messages.",
            Self::Notes => "Project state, permissions and background updates.",
            Self::SystemPrompt => "Bonsai's own instructions. Sent with every request.",
            Self::Instructions => "AGENTS.md and similar files. Sent with every request.",
            Self::Skills => "Names of available skills. A skill loads when it is used.",
            Self::Subagents => "Names of helpers the agent can start.",
            Self::RepoMap => "An outline of the code in this project.",
            Self::BuiltInTools => "Descriptions of bonsai's tools. Sent with every request.",
            Self::McpTools => "Descriptions of tools from your MCP servers.",
            Self::NextMessage => "Your draft and queued messages, not sent yet.",
            Self::Overhead => "Markers around the content that the provider counts.",
        }
    }
}

/// What the user can do with one row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ContextRowControls {
    pub(crate) keep: bool,
    pub(crate) leave_out: bool,
    pub(crate) shorten: bool,
    pub(crate) restore: bool,
}

impl ContextRowControls {
    pub(crate) const fn allows(self, action: ContextControlAction) -> bool {
        match action {
            ContextControlAction::TogglePin => self.keep,
            ContextControlAction::ToggleDropNextTurn => self.leave_out,
            ContextControlAction::ToggleStub => self.shorten,
            ContextControlAction::RestoreSummarySource => self.restore,
        }
    }

    pub(crate) const fn any(self) -> bool {
        self.keep || self.leave_out || self.shorten || self.restore
    }
}

/// One change to one or more rows, stated as the wanted outcome so a repeated
/// request never flips it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextEdit {
    Pin(bool),
    Shorten(bool),
    LeaveOut(bool),
    /// Put the originals behind a summary back.
    Restore,
}

impl ContextEdit {
    pub(crate) const fn new(action: ContextControlAction, on: bool) -> Self {
        match action {
            ContextControlAction::TogglePin => Self::Pin(on),
            ContextControlAction::ToggleStub => Self::Shorten(on),
            ContextControlAction::ToggleDropNextTurn => Self::LeaveOut(on),
            ContextControlAction::RestoreSummarySource => Self::Restore,
        }
    }

    pub(crate) const fn action(self) -> ContextControlAction {
        match self {
            Self::Pin(_) => ContextControlAction::TogglePin,
            Self::Shorten(_) => ContextControlAction::ToggleStub,
            Self::LeaveOut(_) => ContextControlAction::ToggleDropNextTurn,
            Self::Restore => ContextControlAction::RestoreSummarySource,
        }
    }

    /// Whether a row already is as wanted.
    pub(crate) const fn holds(self, state: ContextControlState) -> bool {
        match self {
            Self::Pin(on) => state.pinned == on,
            Self::Shorten(on) => state.stubbed == on,
            Self::LeaveOut(on) => state.drop_next_turn == on,
            Self::Restore => false,
        }
    }

    /// The edit that takes this one back, if there is one.
    pub(crate) const fn inverse(self) -> Option<Self> {
        match self {
            Self::Pin(on) => Some(Self::Pin(!on)),
            Self::Shorten(on) => Some(Self::Shorten(!on)),
            Self::LeaveOut(on) => Some(Self::LeaveOut(!on)),
            Self::Restore => None,
        }
    }
}

/// One file, output, message or definition inside a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextItem {
    pub(crate) id: String,
    /// The tool's name, or who wrote the message. Empty when the label says it.
    pub(crate) kind: String,
    pub(crate) label: String,
    pub(crate) tokens: usize,
    pub(crate) state: ContextControlState,
    pub(crate) controls: ContextRowControls,
    pub(crate) preview: String,
}

impl ContextItem {
    /// Tokens this row adds to the next request.
    pub(crate) const fn counted_tokens(&self) -> usize {
        if self.state.drop_next_turn {
            0
        } else {
            self.tokens
        }
    }

    /// Whether shortening it would still free space.
    const fn can_free_space(&self) -> bool {
        self.controls.shorten
            && !self.state.pinned
            && !self.state.stubbed
            && !self.state.drop_next_turn
    }
}

/// Rows too small to list one by one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SmallerItems {
    pub(crate) count: usize,
    pub(crate) tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CategoryUsage {
    pub(crate) category: ContextCategory,
    pub(crate) tokens: usize,
    /// Largest first.
    pub(crate) items: Vec<ContextItem>,
    pub(crate) smaller: SmallerItems,
}

/// Something worth doing now. Absent when nothing applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContextHint {
    /// A few results hold a large part of what is used.
    LargeResults { ids: Vec<String>, tokens: usize },
    /// The next automatic compaction is close.
    CompactsSoon,
}

/// The summary both interfaces draw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ContextOverview {
    pub(crate) used: usize,
    pub(crate) limit: usize,
    pub(crate) compact_at: usize,
    /// Largest first, with the next message and request format last.
    pub(crate) categories: Vec<CategoryUsage>,
    /// Tools without a size: their definitions are sent only once needed.
    pub(crate) on_demand: Vec<String>,
    pub(crate) last_compacted_at_ms: Option<i64>,
    pub(crate) hint: Option<ContextHint>,
}

impl ContextOverview {
    pub(crate) fn from_report(report: &ContextReport) -> Self {
        let mut builder = Builder {
            report,
            categories: Vec::new(),
        };
        for root in &report.ledger {
            builder.add_root(root);
        }
        let mut overview = Self {
            used: report.used_tokens(),
            limit: report.budget_tokens,
            compact_at: report.auto_compaction_tokens,
            categories: builder.finish(),
            on_demand: report
                .on_demand_tools
                .iter()
                .map(|name| tool_display_name(name))
                .collect(),
            last_compacted_at_ms: report
                .compaction_events
                .last()
                .map(|event| event.occurred_at_ms)
                .filter(|at| *at > 0),
            hint: None,
        };
        overview.hint = overview.find_hint();
        overview
    }

    pub(crate) const fn free(&self) -> usize {
        self.limit.saturating_sub(self.used)
    }

    pub(crate) const fn until_compaction(&self) -> usize {
        self.compact_at.saturating_sub(self.used)
    }

    /// `tokens` as a share of the whole window: `12%`, or `<1%`.
    pub(crate) fn share(&self, tokens: usize) -> String {
        let limit = self.limit.max(1);
        let percent = tokens.saturating_mul(100).saturating_add(limit / 2) / limit;
        if tokens > 0 && tokens.saturating_mul(100) < limit {
            "<1%".to_string()
        } else {
            format!("{percent}%")
        }
    }

    pub(crate) fn items(&self) -> impl Iterator<Item = &ContextItem> {
        self.categories.iter().flat_map(|group| &group.items)
    }

    pub(crate) fn item(&self, id: &str) -> Option<&ContextItem> {
        self.items().find(|item| item.id == id)
    }

    pub(crate) fn hint_text(&self) -> Option<String> {
        Some(match self.hint.as_ref()? {
            ContextHint::LargeResults { ids, tokens } => format!(
                "{} {} {}, {}% of what is used.",
                ids.len(),
                if ids.len() == 1 {
                    "result holds"
                } else {
                    "results hold"
                },
                telemetry::compact_tokens(*tokens),
                tokens.saturating_mul(100) / self.used.max(1),
            ),
            ContextHint::CompactsSoon => {
                "Bonsai will compact this chat soon. Keep what must stay.".to_string()
            }
        })
    }

    fn find_hint(&self) -> Option<ContextHint> {
        // Below a fifth of the window there is nothing worth cleaning up.
        if self.limit == 0 || self.used.saturating_mul(5) < self.limit {
            return None;
        }
        let mut large = self
            .items()
            .filter(|item| item.can_free_space() && item.tokens.saturating_mul(50) >= self.limit)
            .collect::<Vec<_>>();
        large.sort_by_key(|item| std::cmp::Reverse(item.tokens));
        large.truncate(HINT_ITEMS);
        let tokens = large.iter().map(|item| item.tokens).sum::<usize>();
        if tokens.saturating_mul(4) >= self.used {
            return Some(ContextHint::LargeResults {
                ids: large.iter().map(|item| item.id.clone()).collect(),
                tokens,
            });
        }
        (self.compact_at > 0 && self.used.saturating_mul(10) >= self.compact_at.saturating_mul(9))
            .then_some(ContextHint::CompactsSoon)
    }
}

struct Builder<'a> {
    report: &'a ContextReport,
    categories: Vec<CategoryUsage>,
}

impl Builder<'_> {
    fn add_root(&mut self, root: &ContextNode) {
        match root.kind {
            ContextNodeKind::SystemRoot => {
                for node in &root.children {
                    if node.kind == ContextNodeKind::Persona {
                        self.add_system_prompt(node);
                    } else {
                        self.add_conversation_row(node);
                    }
                }
            }
            ContextNodeKind::ChatRoot => {
                for node in &root.children {
                    self.add_conversation_row(node);
                }
            }
            ContextNodeKind::ToolsRoot => {
                for node in &root.children {
                    self.add_tool_call(node);
                }
            }
            ContextNodeKind::ToolSchemasRoot => {
                for node in &root.children {
                    self.add_tool_definitions(node);
                }
            }
            ContextNodeKind::PendingRoot => {
                for node in &root.children {
                    let item = plain_item(node, one_line(&node.preview));
                    self.add(ContextCategory::NextMessage, node.tokens, item);
                }
            }
            ContextNodeKind::FramingAdjustment if root.tokens > 0 => {
                self.group(ContextCategory::Overhead).tokens += root.tokens;
            }
            _ => {}
        }
    }

    /// The first message mixes bonsai's prompt with sections the user owns.
    /// What no section claims is the prompt itself.
    fn add_system_prompt(&mut self, node: &ContextNode) {
        let mut rest = node.tokens;
        let sections = node.children.iter().flat_map(|child| child.children.iter());
        for section in sections {
            let category = match section.kind {
                ContextNodeKind::SteeringFile => ContextCategory::Instructions,
                ContextNodeKind::SkillsIndex => ContextCategory::Skills,
                ContextNodeKind::SubagentsIndex => ContextCategory::Subagents,
                ContextNodeKind::RepoMap => ContextCategory::RepoMap,
                _ => continue,
            };
            let tokens = section.tokens.min(rest);
            rest -= tokens;
            if section.children.is_empty() {
                let label = section
                    .sources
                    .first()
                    .filter(|_| category == ContextCategory::Instructions)
                    .map_or_else(|| section.label.clone(), |source| source.id.clone());
                self.add(category, tokens, plain_item(section, label));
                continue;
            }
            let group = self.group(category);
            group.tokens += tokens;
            group.items.extend(
                section
                    .children
                    .iter()
                    .map(|entry| plain_item(entry, entry.label.clone())),
            );
        }
        self.group(ContextCategory::SystemPrompt).tokens += rest;
    }

    fn add_conversation_row(&mut self, node: &ContextNode) {
        let id = node.id.as_str();
        let state = self.report.control_for(id);
        // Superseded state updates stay on record but are never sent.
        if node.inclusion == ContextInclusion::NotSent && !state.drop_next_turn {
            return;
        }
        let restore = self.report.summary_source_available(id);
        let (category, kind) = match node.kind {
            _ if restore => (ContextCategory::Summaries, ""),
            ContextNodeKind::Summary => (ContextCategory::Summaries, ""),
            ContextNodeKind::RecalledMemory => (ContextCategory::Memories, ""),
            ContextNodeKind::SteeringFile => (ContextCategory::Instructions, ""),
            ContextNodeKind::ToolImage => (ContextCategory::ToolOutput, "image"),
            ContextNodeKind::ChatMessage if node.role == Some(ContextRole::Assistant) => {
                (ContextCategory::Messages, "agent")
            }
            ContextNodeKind::ChatMessage => (ContextCategory::Messages, "you"),
            _ => (ContextCategory::Notes, ""),
        };
        let system = node.role == Some(ContextRole::System);
        let is_message = message_index_from_context_id(id).is_some();
        let label = match category {
            ContextCategory::Notes | ContextCategory::Memories => node.label.clone(),
            ContextCategory::Summaries if node.kind != ContextNodeKind::Summary => {
                "Summary of earlier messages".to_string()
            }
            ContextCategory::Summaries => "Summary of earlier work".to_string(),
            _ => Some(one_line(&node.preview))
                .filter(|line| !line.is_empty())
                .unwrap_or_else(|| node.label.clone()),
        };
        let item = ContextItem {
            id: id.to_string(),
            kind: kind.to_string(),
            label,
            tokens: node.tokens,
            state,
            controls: ContextRowControls {
                keep: is_message && (!system || category == ContextCategory::Summaries),
                leave_out: is_message && !system,
                shorten: false,
                restore,
            },
            preview: node.preview.clone(),
        };
        self.add(category, item.counted_tokens(), item);
    }

    fn add_tool_call(&mut self, node: &ContextNode) {
        let id = node.id.as_str();
        // The ledger labels a call `name · call_id`; reads add their freshness.
        let name = node.label.split(" · ").next().unwrap_or_default().trim();
        let target = node
            .children
            .iter()
            .flat_map(|child| &child.sources)
            .find(|source| source.kind == ContextSourceKind::ToolInput)
            .and_then(|source| source.detail.clone());
        // The label already says what was asked; the preview is the answer.
        let answer = node
            .children
            .iter()
            .filter(|child| child.kind != ContextNodeKind::ToolInput)
            .find(|child| !child.preview.trim().is_empty());
        let item = ContextItem {
            id: id.to_string(),
            kind: tool_display_name(name),
            label: target.unwrap_or_default(),
            tokens: node.tokens,
            state: self.report.control_for(id),
            controls: ContextRowControls {
                keep: true,
                leave_out: true,
                shorten: true,
                restore: self.report.summary_source_available(id),
            },
            preview: answer.unwrap_or(node).preview.clone(),
        };
        let category = if name == "read" {
            ContextCategory::Files
        } else {
            ContextCategory::ToolOutput
        };
        self.add(category, item.counted_tokens(), item);
    }

    /// The report measures all definitions together. Split that total by each
    /// definition's own size, so the rows add up to it.
    fn add_tool_definitions(&mut self, node: &ContextNode) {
        let sum = node.children.iter().map(|tool| tool.tokens).sum::<usize>();
        if sum == 0 {
            self.group(ContextCategory::BuiltInTools).tokens += node.tokens;
            return;
        }
        let mut running = 0usize;
        let mut assigned = 0usize;
        for tool in &node.children {
            running += tool.tokens;
            let end = running.saturating_mul(node.tokens) / sum;
            let category = if tool.label.starts_with("mcp__") {
                ContextCategory::McpTools
            } else {
                ContextCategory::BuiltInTools
            };
            let mut item = plain_item(tool, tool_display_name(&tool.label));
            item.tokens = end - assigned;
            assigned = end;
            self.add(category, item.tokens, item);
        }
    }

    fn add(&mut self, category: ContextCategory, tokens: usize, item: ContextItem) {
        let group = self.group(category);
        group.tokens += tokens;
        group.items.push(item);
    }

    fn group(&mut self, category: ContextCategory) -> &mut CategoryUsage {
        let index = self
            .categories
            .iter()
            .position(|group| group.category == category)
            .unwrap_or_else(|| {
                self.categories.push(CategoryUsage {
                    category,
                    tokens: 0,
                    items: Vec::new(),
                    smaller: SmallerItems::default(),
                });
                self.categories.len() - 1
            });
        &mut self.categories[index]
    }

    fn finish(mut self) -> Vec<CategoryUsage> {
        self.categories
            .retain(|group| group.tokens > 0 || !group.items.is_empty());
        for group in &mut self.categories {
            group
                .items
                .sort_by_key(|item| std::cmp::Reverse(item.tokens));
            let mut listed = 0usize;
            let smaller = &mut group.smaller;
            group.items.retain(|item| {
                listed += 1;
                // A row the user changed stays reachable however small it is.
                if listed <= ITEM_LIMIT || item.state.is_active() {
                    return true;
                }
                smaller.count += 1;
                smaller.tokens += item.tokens;
                false
            });
        }
        self.categories.sort_by_key(|group| {
            (
                matches!(
                    group.category,
                    ContextCategory::NextMessage | ContextCategory::Overhead
                ),
                std::cmp::Reverse(group.tokens),
            )
        });
        self.categories
    }
}

fn plain_item(node: &ContextNode, label: String) -> ContextItem {
    ContextItem {
        id: node.id.as_str().to_string(),
        kind: String::new(),
        label,
        tokens: node.tokens,
        state: ContextControlState::default(),
        controls: ContextRowControls::default(),
        preview: node.preview.clone(),
    }
}

/// `mcp__github__list_issues` reads as `github list_issues`.
fn tool_display_name(name: &str) -> String {
    name.strip_prefix("mcp__")
        .map_or_else(|| name.to_string(), |rest| rest.replacen("__", " ", 1))
}

/// How the sizes were found, for the technical details.
pub(crate) fn estimate_note(report: &ContextReport) -> String {
    let source = match report.estimate_source {
        TokenCounterKind::Tiktoken => "tiktoken",
        TokenCounterKind::Qwen3 => "the Qwen tokenizer",
        TokenCounterKind::AnthropicCountTokens => "Anthropic's counter",
        TokenCounterKind::ZaiTokenizer => "the Z.AI tokenizer",
        TokenCounterKind::Heuristic => "the length of the text",
    };
    let quality = match report.estimate_confidence {
        EstimateConfidence::High => "close",
        EstimateConfidence::Low => "rough",
    };
    format!("Sizes are {quality} estimates from {source}.")
}

/// The argument that tells one call from another.
pub(crate) fn call_target(arguments: &str) -> Option<String> {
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
