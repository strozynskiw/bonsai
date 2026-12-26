//! The `/finish` form: what is committed, and where it would be pushed.

use super::picker_common::*;
use super::*;
use crate::tui::finish::{CommitDraft, FinishField, FinishForm, FinishStep, PublishDraft, SaveTo};
use crate::tui::widgets::text::{filter_field, path_suffix};

/// Files shown at once; the list follows the cursor.
const MAX_FILE_ROWS: usize = 10;
const LABEL_WIDTH: usize = 10;
const MAX_DESCRIPTION_ROWS: usize = 6;
const MIN_PATH_WIDTH: usize = 12;

const COMMIT_HINTS: &[(&str, &str)] = &[
    ("Enter", "commit"),
    ("p", "commit + PR"),
    ("Space", "include"),
    ("e", "message"),
    ("b", "branch"),
    ("n", "name branch"),
    ("Esc", "cancel"),
];
const WORKTREE_HINTS: &[(&str, &str)] = &[
    ("Enter", "commit"),
    ("p", "commit + PR"),
    ("e", "message"),
    ("b", "branch"),
    ("n", "name branch"),
    ("Esc", "cancel"),
];
const PUBLISH_HINTS: &[(&str, &str)] = &[
    ("Y", "push and open draft PR"),
    ("e", "title"),
    ("Esc", "not now"),
];
const UPDATE_HINTS: &[(&str, &str)] = &[("Y", "push to the open PR"), ("Esc", "not now")];
const REPAIR_HINTS: &[(&str, &str)] = &[
    ("f", "repair the failed check"),
    ("Y", "push to the open PR"),
    ("Esc", "not now"),
];
const EDIT_HINTS: &[(&str, &str)] = &[("Enter", "done"), ("Ctrl+U", "clear")];
const CLOSE_HINTS: &[(&str, &str)] = &[("Esc", "close")];

pub(super) fn finish_hints(form: &FinishForm) -> &'static [(&'static str, &'static str)] {
    if form.busy.is_some() {
        return &[];
    }
    if form.editing() {
        return EDIT_HINTS;
    }
    match &form.step {
        FinishStep::Commit(draft) if draft.preview.files.is_empty() => CLOSE_HINTS,
        FinishStep::Commit(draft) if draft.picks_files() => COMMIT_HINTS,
        FinishStep::Commit(_) => WORKTREE_HINTS,
        FinishStep::Publish(draft) if draft.problem().is_some() && !draft.title.text.is_empty() => {
            CLOSE_HINTS
        }
        FinishStep::Publish(draft) if draft.repairable().is_some() => REPAIR_HINTS,
        FinishStep::Publish(draft) if draft.preview.pull_request.is_some() => UPDATE_HINTS,
        FinishStep::Publish(_) => PUBLISH_HINTS,
        FinishStep::Loading(_) => CLOSE_HINTS,
    }
}

type Layout = (Vec<Line<'static>>, Vec<Line<'static>>, Vec<Line<'static>>);

pub(super) fn finish_layout(form: &FinishForm, inner_width: u16) -> Layout {
    let width = usize::from(inner_width);
    let (mut header, body) = match &form.step {
        FinishStep::Loading(what) => (Vec::new(), vec![dim_line(what)]),
        FinishStep::Commit(draft) => (
            vec![modal_subtitle(format!(
                "{} · {}",
                change_summary(draft),
                form.checks
            ))],
            commit_body(draft, width),
        ),
        FinishStep::Publish(draft) => (
            vec![modal_subtitle("Nothing is sent until you press Y.")],
            publish_body(draft, width),
        ),
    };
    let body = if form.error.is_some() && matches!(form.step, FinishStep::Loading(_)) {
        Vec::new()
    } else {
        body
    };
    if let Some(error) = &form.error {
        header.extend(error.lines().map(|line| {
            Line::from(Span::styled(
                line.to_string(),
                theme::body(theme::palette().error),
            ))
        }));
    }
    let footer = match form.busy {
        Some(busy) => vec![dim_line(busy)],
        None => vec![footer_hint_line(finish_hints(form))],
    };
    (header, body, footer)
}

fn dim_line(text: &str) -> Line<'static> {
    Line::from(Span::styled(text.to_string(), theme::dim()))
}

fn field_line(label: &str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<LABEL_WIDTH$}"), theme::dim()),
        Span::styled(value, theme::body(theme::palette().text)),
    ])
}

/// A field's text, with its caret while it is being edited.
fn field_text(field: &crate::tui::filter::Filter, editing: bool, width: usize) -> String {
    let room = width.saturating_sub(LABEL_WIDTH);
    if editing {
        filter_field(field.parts(), room)
    } else {
        truncate_ascii(&field.text, room)
    }
}

fn change_summary(draft: &CommitDraft) -> String {
    let (count, added, removed) = draft.included().fold((0, 0, 0), |(n, a, r), file| {
        (n + 1, a + file.added, r + file.removed)
    });
    format!(
        "{count} file{} +{added} −{removed}",
        if count == 1 { "" } else { "s" }
    )
}

fn commit_body(draft: &CommitDraft, width: usize) -> Vec<Line<'static>> {
    use crate::recovery::ChangeKind;
    let files = &draft.preview.files;
    if files.is_empty() {
        return vec![dim_line("Nothing to commit.")];
    }
    let mut lines = vec![
        field_line(
            "Message",
            field_text(
                &draft.message,
                draft.editing == Some(FinishField::Message),
                width,
            ),
        ),
        Line::from(""),
    ];

    let start = draft
        .cursor
        .saturating_sub(MAX_FILE_ROWS / 2)
        .min(files.len().saturating_sub(MAX_FILE_ROWS));
    let end = (start + MAX_FILE_ROWS).min(files.len());
    let shown = &files[start..end];
    let detail = |file: &crate::finish::FinishFile| {
        let kind = match file.kind {
            ChangeKind::Added => " new",
            ChangeKind::Deleted => " deleted",
            _ => "",
        };
        let whose = if file.owned { "" } else { " · your edit" };
        format!("+{} −{}{kind}{whose}", file.added, file.removed)
    };
    let picks = draft.picks_files();
    let prefix = if picks { 6 } else { 2 };
    let detail_width = shown
        .iter()
        .map(|file| detail(file).chars().count())
        .max()
        .unwrap_or(0);
    let room = width
        .saturating_sub(prefix + 2 + detail_width)
        .max(MIN_PATH_WIDTH);
    let path_width = shown
        .iter()
        .map(|file| unicode_width::UnicodeWidthStr::width(file.path.as_str()))
        .max()
        .unwrap_or(0)
        .min(room);
    if start > 0 {
        lines.push(dim_line(&format!("  … {start} above")));
    }
    for (offset, file) in shown.iter().enumerate() {
        let marker = if start + offset == draft.cursor {
            "> "
        } else {
            "  "
        };
        let mut spans = vec![Span::styled(marker, theme::muted())];
        if picks {
            let check = if draft.includes(file) { "[x] " } else { "[ ] " };
            spans.push(Span::styled(check, theme::body(theme::palette().text)));
        }
        spans.push(Span::styled(
            pad_ascii(&path_suffix(&file.path, path_width), path_width),
            theme::body(theme::palette().text),
        ));
        spans.push(Span::styled(format!("  {}", detail(file)), theme::dim()));
        lines.push(Line::from(spans));
    }
    if end < files.len() {
        lines.push(dim_line(&format!("  … {} more", files.len() - end)));
    }
    lines.push(Line::from(""));
    if !draft.preview.builds_on.is_empty() && draft.blocked().is_none() {
        lines.push(warning_line(format!(
            "You had uncommitted edits in {}. They stay out of this commit.",
            draft.preview.builds_on.join(", ")
        )));
        lines.push(Line::from(""));
    }
    let target = match (draft.save_to, &draft.preview.continues) {
        (SaveTo::Current, _) => format!(
            "current branch {}",
            draft.preview.branch.as_deref().unwrap_or_default()
        ),
        (SaveTo::Session, Some(session)) => {
            format!("this session's branch {}", session.branch)
        }
        _ => {
            let label = "new branch ";
            let editing = draft.editing == Some(FinishField::Branch);
            let room = width.saturating_sub(label.len());
            format!("{label}{}", field_text(&draft.branch, editing, room))
        }
    };
    lines.push(field_line("Save to", target));
    if let Some(problem) = draft.problem() {
        lines.push(Line::from(""));
        lines.push(warning_line(problem.to_string()));
    }
    lines
}

fn warning_line(text: String) -> Line<'static> {
    Line::from(Span::styled(text, theme::body(theme::palette().todo)))
}

fn publish_body(draft: &PublishDraft, width: usize) -> Vec<Line<'static>> {
    let preview = &draft.preview;
    let mut lines = vec![
        field_line("Push", format!("{} to {}", preview.branch, preview.remote)),
        field_line("", preview.url.clone()),
    ];
    match &preview.pull_request {
        Some(open) => {
            lines.push(field_line(
                "Updates",
                format!("#{} {}", open.number, open.title),
            ));
            lines.push(field_line("Checks", checks_text(&open.checks)));
        }
        None => {
            lines.push(field_line(
                "Opens",
                format!(
                    "draft pull request in {}, into {}",
                    preview.repository, preview.base
                ),
            ));
            lines.push(field_line(
                "Title",
                field_text(&draft.title, draft.editing, width),
            ));
            lines.extend(description_lines(&preview.body, width));
        }
    }
    lines.push(Line::from(""));
    lines.push(field_line(
        "Commits",
        format!("{} on top of {}", preview.commit_count, preview.base),
    ));
    lines.extend(
        preview
            .commits
            .iter()
            .take(MAX_FILE_ROWS)
            .map(|subject| dim_line(&format!("  {}", truncate_ascii(subject, width.max(4) - 2)))),
    );
    if let Some(problem) = draft.problem() {
        lines.push(Line::from(""));
        lines.push(warning_line(problem.to_string()));
    }
    lines
}

/// The start of a pull request's description, without its empty lines.
fn description_lines(body: &str, width: usize) -> Vec<Line<'static>> {
    let clean = crate::util::ansi::strip_terminal_controls(body);
    let text: Vec<&str> = clean
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let room = width.saturating_sub(LABEL_WIDTH);
    let mut lines: Vec<_> = text
        .iter()
        .take(MAX_DESCRIPTION_ROWS)
        .enumerate()
        .map(|(row, line)| {
            let label = if row == 0 { "Text" } else { "" };
            field_line(label, truncate_ascii(line, room))
        })
        .collect();
    if let Some(more) = text.len().checked_sub(MAX_DESCRIPTION_ROWS + 1) {
        let ending = if more == 0 { "" } else { "s" };
        lines.push(field_line("", format!("… {} more line{ending}", more + 1)));
    }
    lines
}

/// Check results of an open pull request, naming what failed.
fn checks_text(checks: &crate::finish::Checks) -> String {
    let mut parts = Vec::new();
    if checks.failed > 0 {
        parts.push(format!(
            "{} failed ({})",
            checks.failed,
            checks.failures.join(", ")
        ));
    }
    if checks.pending > 0 {
        parts.push(format!("{} running", checks.pending));
    }
    if checks.cancelled > 0 {
        parts.push(format!("{} cancelled", checks.cancelled));
    }
    if checks.passed > 0 {
        parts.push(format!("{} passed", checks.passed));
    }
    if parts.is_empty() {
        "none yet".into()
    } else {
        parts.join(", ")
    }
}

pub(super) fn render_finish(f: &mut Frame, area: Rect, app: &AppState, form: &FinishForm) {
    let title = match form.step {
        FinishStep::Publish(_) => "Push",
        _ => "Finish",
    };
    let layout = finish_layout(form, decision_inner_width(area));
    render_decision_popup(f, area, app, title, layout);
}

#[cfg(test)]
mod tests {
    use super::{checks_text, description_lines};
    use crate::finish::Checks;

    #[test]
    fn a_description_is_shown_before_it_is_sent() {
        let shown = |body: &str| -> Vec<String> {
            description_lines(body, 40)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert!(shown("").is_empty());
        assert_eq!(
            shown("Closes #30\n\nChecks:\n\n- `cargo test`: passed\n"),
            [
                "Text      Closes #30",
                "          Checks:",
                "          - `cargo test`: passed"
            ]
        );
        let long = shown(&"line\n".repeat(9));
        assert_eq!(long.len(), 7);
        assert_eq!(long[6], "          … 3 more lines");
    }

    #[test]
    fn cancelled_checks_are_not_called_failed() {
        assert_eq!(checks_text(&Checks::default()), "none yet");
        let checks = Checks {
            passed: 2,
            cancelled: 3,
            ..Checks::default()
        };
        assert_eq!(checks_text(&checks), "3 cancelled, 2 passed");
    }
}
