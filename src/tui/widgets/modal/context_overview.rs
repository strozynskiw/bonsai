//! The context inspector's first view: what fills the window, by category,
//! and what the user can do about it.

use super::common::*;
use super::context::ContextListRow;
use super::picker_common::{pad_ascii, truncate_ascii};
use super::*;
use crate::context_view::telemetry::compact_tokens;
use crate::context_view::{
    CategoryUsage, ContextCategory, ContextHint, ContextItem, ContextOverview,
};
use crate::tui::app::{ContextInspector, OverviewKey};

/// Preview lines shown under an open item.
const PREVIEW_LINES: usize = 8;
/// Width of the token and percent columns, with the gap before them.
const NUMBERS_WIDTH: usize = 15;

fn category_color(category: ContextCategory) -> Color {
    let p = theme::palette();
    match category {
        ContextCategory::Files => p.path,
        ContextCategory::ToolOutput => p.context_tool,
        ContextCategory::Messages => p.context_user,
        ContextCategory::Summaries => p.progress,
        ContextCategory::Memories => p.added,
        ContextCategory::Notes => p.muted,
        ContextCategory::SystemPrompt => p.context_system,
        ContextCategory::Instructions => p.todo,
        ContextCategory::Skills => p.success,
        ContextCategory::Subagents => theme::mix(p.context_system, p.panel, 0.4),
        ContextCategory::RepoMap => theme::mix(p.success, p.panel, 0.4),
        ContextCategory::BuiltInTools => theme::mix(p.context_tool_schema, p.panel, 0.4),
        ContextCategory::McpTools => p.context_tool_schema,
        ContextCategory::NextMessage => p.assistant,
        ContextCategory::Overhead => p.dim,
    }
}

/// `left` and `right` at the two ends of one line.
fn split_line(left: Vec<Span<'static>>, right: String, width: usize) -> Line<'static> {
    let mut line = Line::from(left);
    let right_width = Span::raw(right.as_str()).width();
    let gap = width.saturating_sub(line.width() + right_width);
    if gap >= 2 {
        line.push_span(Span::raw(" ".repeat(gap)));
        line.push_span(Span::styled(right, theme::dim()));
    }
    line
}

fn age(then_ms: i64, now_ms: i64) -> String {
    let minutes = now_ms.saturating_sub(then_ms).max(0) / 60_000;
    match minutes {
        0 => "just now".to_string(),
        1..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        1440..=2879 => "1 day ago".to_string(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

/// How full the window is. The metrics count each entry as one row, so every
/// line here fits `width`.
pub(super) fn header_lines(view: &ContextInspector, width: usize) -> Vec<Line<'static>> {
    let p = theme::palette();
    let overview = &view.overview;
    let mut lines = vec![
        split_line(
            vec![Span::styled(
                format!("{} used", overview.share(overview.used)),
                theme::body(p.text).add_modifier(Modifier::BOLD),
            )],
            format!(
                "~{} of {} tokens",
                compact_tokens(overview.used),
                compact_tokens(overview.limit)
            ),
            width,
        ),
        bar_line(overview, width),
        split_line(
            vec![Span::styled(
                truncate_ascii(&compaction_text(overview), width),
                theme::body(p.muted),
            )],
            overview
                .last_compacted_at_ms
                .map(|at| format!("compacted {}", age(at, crate::util::time::now_ms())))
                .unwrap_or_default(),
            width,
        ),
    ];
    if let Some(text) = overview.hint_text() {
        let action = match overview.hint {
            Some(ContextHint::LargeResults { .. }) => " Press t to tick them.",
            _ => "",
        };
        lines.push(Line::from(Span::styled(
            truncate_ascii(&format!("! {text}{action}"), width),
            theme::body(p.todo),
        )));
    }
    lines.push(Line::from(""));
    lines
}

fn compaction_text(overview: &ContextOverview) -> String {
    match overview.until_compaction() {
        0 => "Compacts automatically before the next message".to_string(),
        left => format!("{} left until automatic compaction", compact_tokens(left)),
    }
}

fn bar_line(overview: &ContextOverview, width: usize) -> Line<'static> {
    let limit = overview.limit.max(1);
    let cells_at = |tokens: usize| (tokens.saturating_mul(width) / limit).min(width);
    let mut spans = Vec::new();
    let mut tokens = 0usize;
    let mut drawn = 0usize;
    for group in &overview.categories {
        tokens += group.tokens;
        let end = cells_at(tokens);
        if end > drawn {
            spans.push(Span::styled(
                "█".repeat(end - drawn),
                theme::body(category_color(group.category)),
            ));
            drawn = end;
        }
    }
    spans.push(Span::styled(
        "░".repeat(width - drawn),
        theme::body(theme::palette().dim),
    ));
    Line::from(spans)
}

/// The list under the header, with the lines each selectable row covers.
pub(super) fn list_layout(
    view: &ContextInspector,
    width: usize,
) -> (Vec<Line<'static>>, Vec<ContextListRow>) {
    let mut list = List {
        view,
        width,
        lines: Vec::new(),
        rows: Vec::new(),
    };
    for group in &view.overview.categories {
        list.category(group);
    }
    if !view.overview.on_demand.is_empty() {
        list.on_demand();
    }
    list.free_space();
    (list.lines, list.rows)
}

struct List<'a> {
    view: &'a ContextInspector,
    width: usize,
    lines: Vec<Line<'static>>,
    rows: Vec<ContextListRow>,
}

impl List<'_> {
    /// Record the row that the lines since `start` belong to.
    fn finish_row(&mut self, start: usize, depth: usize) {
        self.rows.push(ContextListRow {
            index: self.rows.len(),
            depth: Some(depth),
            start,
            end: self.lines.len(),
        });
    }

    fn marker(&self) -> &'static str {
        if self.rows.len() == self.view.state.overview.cursor {
            "> "
        } else {
            "  "
        }
    }

    fn numbered(
        &mut self,
        mut spans: Vec<Span<'static>>,
        label: (&str, Style),
        note: &str,
        numbers: (String, String),
    ) {
        let used = spans.iter().map(Span::width).sum::<usize>();
        let note = if note.is_empty() {
            String::new()
        } else {
            format!("  {note}")
        };
        let label_width = self
            .width
            .saturating_sub(used + NUMBERS_WIDTH + Span::raw(note.as_str()).width())
            .max(4);
        spans.push(Span::styled(pad_ascii(label.0, label_width), label.1));
        spans.push(Span::styled(note, theme::body(theme::palette().todo)));
        spans.push(Span::styled(
            format!("{:>9}", numbers.0),
            theme::body(theme::palette().muted),
        ));
        spans.push(Span::styled(format!("{:>6}", numbers.1), theme::dim()));
        self.lines.push(Line::from(spans));
    }

    fn category(&mut self, group: &CategoryUsage) {
        let start = self.lines.len();
        let state = &self.view.state.overview;
        let open = state.open.contains(&OverviewKey::Category(group.category));
        let fold = match (group.items.is_empty(), open) {
            (true, _) => "  ",
            (false, true) => "- ",
            (false, false) => "+ ",
        };
        let ticked = group
            .items
            .iter()
            .filter(|item| state.ticked.contains(&item.id))
            .count();
        let note = if ticked > 0 && !open {
            format!("{ticked} ticked")
        } else {
            String::new()
        };
        let spans = vec![
            Span::styled(self.marker(), theme::body(theme::palette().text)),
            Span::styled(fold, theme::dim()),
            Span::styled("■ ", theme::body(category_color(group.category))),
        ];
        self.numbered(
            spans,
            (group.category.label(), theme::body(theme::palette().text)),
            &note,
            (
                compact_tokens(group.tokens),
                self.view.overview.share(group.tokens),
            ),
        );
        self.finish_row(start, 0);
        if !open {
            return;
        }
        for item in &group.items {
            self.item(item);
        }
        if group.smaller.count > 0 {
            self.numbered(
                vec![Span::raw("          ")],
                (
                    &format!("{} smaller items", group.smaller.count),
                    theme::dim(),
                ),
                "",
                (compact_tokens(group.smaller.tokens), String::new()),
            );
        }
    }

    fn item(&mut self, item: &ContextItem) {
        let p = theme::palette();
        let start = self.lines.len();
        let state = &self.view.state.overview;
        let tick = if !item.controls.any() {
            "    "
        } else if state.ticked.contains(&item.id) {
            "[x] "
        } else {
            "[ ] "
        };
        let label = match (item.kind.as_str(), item.label.as_str()) {
            // The category already says these are files.
            ("" | "read", label) if !label.is_empty() => label.to_string(),
            (kind, "") => kind.to_string(),
            (kind, label) => format!("{kind}: {label}"),
        };
        let mut notes = Vec::new();
        if item.state.pinned {
            notes.push("kept");
        }
        if item.state.stubbed {
            notes.push("shortened");
        }
        if item.state.drop_next_turn {
            notes.push("left out");
        }
        let label_color = if item.state.drop_next_turn {
            p.dim
        } else {
            p.muted
        };
        let spans = vec![
            Span::styled(self.marker(), theme::body(p.text)),
            Span::raw("    "),
            Span::styled(tick, theme::body(p.success)),
        ];
        let open = state.open.contains(&OverviewKey::Item(item.id.clone()));
        self.numbered(
            spans,
            (&label, theme::body(label_color)),
            &notes.join(", "),
            (compact_tokens(item.tokens), String::new()),
        );
        if open {
            self.preview(item);
        }
        self.finish_row(start, 1);
    }

    fn preview(&mut self, item: &ContextItem) {
        let mut lines = item
            .preview
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(PREVIEW_LINES)
            .peekable();
        if lines.peek().is_none() {
            self.indented("No preview.");
            return;
        }
        for line in lines {
            self.indented(line);
        }
    }

    fn indented(&mut self, text: &str) {
        let width = self.width.saturating_sub(12);
        self.lines.push(Line::from(Span::styled(
            format!("            {}", truncate_ascii(text, width)),
            theme::dim(),
        )));
    }

    /// Named without a number: nothing is sent for them yet.
    fn on_demand(&mut self) {
        let start = self.lines.len();
        let names = &self.view.overview.on_demand;
        let open = self
            .view
            .state
            .overview
            .open
            .contains(&OverviewKey::OnDemand);
        let spans = vec![
            Span::styled(self.marker(), theme::body(theme::palette().text)),
            Span::styled(if open { "- " } else { "+ " }, theme::dim()),
            Span::styled("□ ", theme::dim()),
        ];
        self.numbered(
            spans,
            (
                &format!("{} more tools, sent when needed", names.len()),
                theme::muted(),
            ),
            "",
            ("—".to_string(), String::new()),
        );
        if open {
            let names = names.join(", ");
            let width = self.width.saturating_sub(12).max(8);
            for line in wrap_line(&Line::from(Span::styled(names, theme::dim())), width) {
                let mut spans = vec![Span::raw("            ")];
                spans.extend(line.spans);
                self.lines.push(Line::from(spans));
            }
        }
        self.finish_row(start, 0);
    }

    fn free_space(&mut self) {
        let free = self.view.overview.free();
        self.numbered(
            vec![Span::raw("    "), Span::styled("□ ", theme::dim())],
            ("Free space", theme::muted()),
            "",
            (compact_tokens(free), self.view.overview.share(free)),
        );
    }
}

/// One line above the keys: what just happened, what the ticked rows would
/// free, or what the selected row is.
pub(super) fn info_line(view: &ContextInspector) -> Line<'static> {
    let p = theme::palette();
    let state = &view.state.overview;
    if let Some(notice) = &state.notice {
        return Line::from(Span::styled(notice.clone(), theme::body(p.todo)));
    }
    if !state.ticked.is_empty() {
        return Line::from(Span::styled(ticked_text(view), theme::body(p.text)));
    }
    let text = match view.selected_overview_row() {
        Some(OverviewKey::Category(category)) => category.describe(),
        Some(OverviewKey::OnDemand) => "Bonsai sends a tool's description once a task needs it.",
        Some(OverviewKey::Item(id)) => match view.overview.item(&id) {
            Some(item) if item.controls.restore => {
                "Restore puts the original messages back in place of this summary."
            }
            Some(item) if item.controls.shorten => {
                "Shorten leaves a short note. Leave out skips it once. Keep protects it."
            }
            Some(item) if item.controls.leave_out => {
                "Leave out skips it in the next request. Keep protects it from compaction."
            }
            _ => "Part of every request.",
        },
        None => "",
    };
    Line::from(Span::styled(text, theme::dim()))
}

fn ticked_text(view: &ContextInspector) -> String {
    let overview = &view.overview;
    let targets = view.overview_targets();
    let count = targets.len();
    let shorten = targets.iter().all(|item| item.controls.shorten);
    let freed = targets
        .iter()
        .filter(|item| !(shorten && item.state.stubbed))
        .map(|item| item.counted_tokens())
        .sum::<usize>();
    if freed == 0 {
        return format!("{count} ticked.");
    }
    format!(
        "{count} ticked. {} frees up to {}: {} becomes {}.",
        if shorten { "Shorten" } else { "Leave out" },
        compact_tokens(freed),
        overview.share(overview.used),
        overview.share(overview.used.saturating_sub(freed)),
    )
}

#[cfg(test)]
mod tests {
    use super::age;

    #[test]
    fn age_uses_the_largest_whole_unit() {
        let minute = 60_000;
        assert_eq!(age(0, 20_000), "just now");
        assert_eq!(age(0, 15 * minute), "15 min ago");
        assert_eq!(age(0, 125 * minute), "2 h ago");
        assert_eq!(age(0, 26 * 60 * minute), "1 day ago");
        assert_eq!(age(0, 72 * 60 * minute), "3 days ago");
        // A clock that went backwards never shows a negative age.
        assert_eq!(age(minute, 0), "just now");
    }
}
