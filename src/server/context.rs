//! What fills a session's context window, shaped for clients.
//!
//! The engine's report carries previews of every message. Clients get names,
//! sizes and the controls each row accepts, never the content itself.
use serde::Serialize;

use crate::agent::ContextReport;
use crate::context_size::{ContextSizes, SizeChoice};
use crate::context_view::{
    CategoryUsage, ContextHint, ContextItem, ContextOverview, estimate_note,
};

/// Context window use without the content that fills it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ContextView {
    /// Estimated tokens the next request sends.
    pub(crate) used: usize,
    /// The model's context window.
    pub(crate) limit: usize,
    /// Where the agent compacts by itself.
    pub(crate) compact_at: usize,
    /// When the conversation was last compacted, in epoch milliseconds.
    pub(crate) compacted_at_ms: Option<i64>,
    /// What fills the window, in display order.
    pub(crate) categories: Vec<Category>,
    /// Tools whose definitions are sent only once needed. They have no size.
    pub(crate) on_demand: Vec<String>,
    /// Something worth doing now.
    pub(crate) hint: Option<Hint>,
    /// Technical facts, as short lines.
    pub(crate) details: Vec<String>,
    /// The sizes the model can be held to.
    pub(crate) sizes: Option<Sizes>,
}

/// The context sizes on offer for one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Sizes {
    /// The size in use, in tokens.
    pub(crate) window: u32,
    /// The range a typed size must be in.
    pub(crate) minimum: u32,
    pub(crate) maximum: Option<u32>,
    pub(crate) choices: Vec<SizeChoice>,
}

impl Sizes {
    pub(crate) fn new(sizes: ContextSizes) -> Self {
        Self {
            window: sizes.effective(),
            minimum: crate::context_size::SMALLEST,
            maximum: sizes.maximum,
            // The page adds the warning for the open chat from `compact_at`.
            choices: sizes.choices(None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Category {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    /// What the category holds, in one sentence.
    pub(crate) about: &'static str,
    pub(crate) tokens: usize,
    /// Largest first.
    pub(crate) items: Vec<Item>,
    /// Rows too small to list.
    pub(crate) smaller: Smaller,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Smaller {
    pub(crate) count: usize,
    pub(crate) tokens: usize,
}

/// One row of a category and what it accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Item {
    pub(crate) id: String,
    /// The tool's name, or who wrote the message.
    pub(crate) kind: String,
    pub(crate) label: String,
    pub(crate) tokens: usize,
    pub(crate) pinned: bool,
    pub(crate) shortened: bool,
    pub(crate) left_out: bool,
    pub(crate) can_pin: bool,
    pub(crate) can_shorten: bool,
    pub(crate) can_leave_out: bool,
    /// The originals behind this row can be put back.
    pub(crate) restorable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Hint {
    pub(crate) text: String,
    /// The rows the hint is about; empty when it is about the whole chat.
    pub(crate) items: Vec<String>,
}

impl ContextView {
    pub(crate) fn from_report(report: &ContextReport) -> Self {
        let overview = ContextOverview::from_report(report);
        let hint = overview.hint_text().map(|text| Hint {
            text,
            items: match &overview.hint {
                Some(ContextHint::LargeResults { ids, .. }) => ids.clone(),
                Some(ContextHint::CompactsSoon) | None => Vec::new(),
            },
        });
        Self {
            used: overview.used,
            limit: overview.limit,
            compact_at: overview.compact_at,
            compacted_at_ms: overview.last_compacted_at_ms,
            categories: overview.categories.into_iter().map(category).collect(),
            on_demand: overview.on_demand,
            hint,
            details: details(report),
            sizes: report.sizes.map(Sizes::new),
        }
    }
}

fn category(group: CategoryUsage) -> Category {
    Category {
        id: group.category.key(),
        label: group.category.label(),
        about: group.category.describe(),
        tokens: group.tokens,
        items: group.items.into_iter().map(item).collect(),
        smaller: Smaller {
            count: group.smaller.count,
            tokens: group.smaller.tokens,
        },
    }
}

/// Everything but the preview, which holds content.
fn item(item: ContextItem) -> Item {
    Item {
        id: item.id,
        kind: item.kind,
        label: item.label,
        tokens: item.tokens,
        pinned: item.state.pinned,
        shortened: item.state.stubbed,
        left_out: item.state.drop_next_turn,
        can_pin: item.controls.keep,
        can_shorten: item.controls.shorten,
        can_leave_out: item.controls.leave_out,
        restorable: item.controls.restore,
    }
}

fn details(report: &ContextReport) -> Vec<String> {
    use crate::context_view::cache_diagnosis::last_turn_verdict;
    use crate::util::format::format_tokens_k;
    let mut lines = vec![estimate_note(report)];
    if let Some(tokens) = report.last_input_tokens() {
        lines.push(format!(
            "The last request had {} tokens, counted by the provider.",
            format_tokens_k(tokens as usize)
        ));
    }
    lines.extend(last_turn_verdict(report));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_view::ContextOverview;

    #[test]
    fn an_empty_report_has_no_invented_rows() {
        let view = ContextView::from_report(&ContextReport::default());
        assert_eq!(view.used, 0);
        assert!(view.categories.is_empty());
        assert!(view.hint.is_none());
        assert_eq!(
            view.used,
            ContextOverview::from_report(&ContextReport::default()).used
        );
    }
}
