//! Keep edit previews in execution order so each excerpt still opens its own call.
use super::*;
use crate::diff::{DiffLineKind, DiffStatus, FileDiff};
use crate::tui::widgets::text::{FileLabels, ReadTarget, excerpt, project_path};
use std::path::Path;

pub(super) struct Paths<'a> {
    root: &'a Path,
    labels: FileLabels,
    reads: Vec<Option<ReadTarget>>,
}

impl<'a> Paths<'a> {
    pub(super) fn new(tools: &[ToolActivity], root: &'a Path) -> Self {
        let paths = tools
            .iter()
            .filter(|tool| tool.accepted_edit())
            .filter_map(|tool| tool.diff.as_deref())
            .flat_map(|diff| diff.files())
            .map(|file| project_path(&file.path, root));
        let reads: Vec<_> = if tools.iter().any(|tool| tool.file_read().is_some()) {
            tools
                .iter()
                .map(|tool| ReadTarget::from_tool(tool, root))
                .collect()
        } else {
            Vec::new()
        };
        let labels =
            FileLabels::new(paths.chain(reads.iter().flatten().map(|read| read.path.as_str())));
        Self {
            root,
            labels,
            reads,
        }
    }

    pub(super) fn read(&self, index: usize) -> Option<(&FileLabels, &ReadTarget)> {
        Some((&self.labels, self.reads.get(index)?.as_ref()?))
    }
}

fn single_file(tool: &ToolActivity) -> Option<&FileDiff> {
    tool.diff
        .as_deref()
        .filter(|d| tool.accepted_edit() && d.file_count() == 1)
}

pub(super) fn rows(
    tools: &[ToolActivity],
    index: usize,
    paths: &Paths<'_>,
    width: usize,
    focused: bool,
) -> Vec<Line<'static>> {
    let tool = &tools[index];
    let Some(diff) = tool.diff.as_deref() else {
        return Vec::new();
    };
    let p = theme::palette();
    let mut rows = Vec::new();
    let marker = if focused { "> " } else { "  " };
    for file in diff.files() {
        let same = |other: &ToolActivity| {
            diff.file_count() == 1 && single_file(other).is_some_and(|d| d.path == file.path)
        };
        let continued = index > 0 && same(&tools[index - 1]);
        if !continued {
            let mut stats = file.own_stats();
            let mut count = 1;
            for next in tools[index + 1..]
                .iter()
                .take_while(|t| same(t))
                .filter_map(single_file)
            {
                count += 1;
                stats.added = stats.added.saturating_add(next.added_lines);
                stats.removed = stats.removed.saturating_add(next.removed_lines);
            }
            let verb = match (count, file.status) {
                (1, DiffStatus::Created) => "created",
                (1, DiffStatus::Deleted) => "deleted",
                _ => "edited",
            };
            let name = project_path(&file.path, paths.root);
            let name = crate::redact::redact(name);
            let label = format!("{marker}✓ {verb} ");
            let added = if stats.added == 0 {
                String::new()
            } else {
                format!("  +{}", stats.added)
            };
            let removed = if stats.removed == 0 {
                String::new()
            } else {
                format!(" -{}", stats.removed)
            };
            let mut room = width.saturating_sub(label.width() + added.len() + removed.len());
            let mut hint = String::new();
            if count > 1 && room >= 25 {
                hint = format!("  · {count} edits");
                room = room.saturating_sub(hint.width());
            }
            if index == 0 && rows.is_empty() && room >= 26 {
                let action = "   /changes";
                hint.push_str(action);
                room -= action.len();
            }
            let mut header = Line::from(vec![
                Span::styled(label, theme::label(p.added)),
                Span::styled(paths.labels.label(&name, room), theme::label(p.path)),
                Span::styled(added, theme::body(p.added)),
                Span::styled(removed, theme::body(p.removed)),
                Span::styled(hint, theme::muted()),
            ]);
            if header.width() > width {
                header = Line::styled(excerpt(&header.to_string(), 0, width), theme::body(p.path));
            }
            rows.push(header);
        }
        let start = rows.len();
        if width >= 26 {
            // Prefer a replacement pair from one hunk over two deletions.
            let hunk = file
                .hunks
                .iter()
                .find(|h| h.lines.iter().any(|l| l.kind != DiffLineKind::Context));
            if let Some(hunk) = hunk {
                for (kind, sign, color) in [
                    (DiffLineKind::Removed, "-", p.removed),
                    (DiffLineKind::Added, "+", p.added),
                ] {
                    let mut matches = hunk.lines.iter().filter(|l| l.kind == kind);
                    let Some(first) = matches.next() else {
                        continue;
                    };
                    let row = if first.content.trim().is_empty() {
                        matches
                            .find(|l| !l.content.trim().is_empty())
                            .unwrap_or(first)
                    } else {
                        first
                    };
                    let number = row.old_line.or(row.new_line).unwrap_or_default();
                    let lead = if continued && rows.len() == start {
                        marker
                    } else {
                        "  "
                    };
                    let gutter = format!("{lead}{number:>5} ");
                    let code = crate::redact::redact(&row.content);
                    let text = if code.trim().is_empty() {
                        "(blank line)"
                    } else {
                        code.as_ref()
                    };
                    rows.push(Line::from(vec![
                        Span::styled(gutter.clone(), theme::muted()),
                        Span::styled(format!("{sign} "), theme::label(color)),
                        Span::styled(
                            excerpt(text, 0, width.saturating_sub(gutter.len() + 2)),
                            theme::body(color),
                        ),
                    ]));
                }
            }
        }
        if continued && rows.len() == start {
            rows.push(Line::styled(
                excerpt(
                    &format!("{marker}    +{} -{}", file.added_lines, file.removed_lines),
                    0,
                    width,
                ),
                theme::muted(),
            ));
        }
    }
    if let Some(note) = crate::tui::inspect::change_note(tool) {
        rows.push(Line::from(vec![
            Span::styled("    Why  ", theme::label(p.assistant)),
            Span::raw(excerpt(&note, 0, width.saturating_sub(9))),
        ]));
    }
    rows
}
