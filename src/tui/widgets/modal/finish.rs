//! The `/finish` form: what is committed, and where it would be pushed.

use super::picker_common::*;
use super::*;
use crate::recovery::{Choice, ConflictBody, Part, Version};
use crate::tui::finish::{
    CommitDraft, ConflictDraft, ConflictRow, FinishField, FinishForm, FinishStep, PublishDraft,
    SaveTo, terminal_text,
};
use crate::tui::widgets::text::{filter_field, path_suffix};

/// Files shown at once; the list follows the cursor.
const MAX_FILE_ROWS: usize = 10;
const LABEL_WIDTH: usize = 10;
const MIN_PATH_WIDTH: usize = 12;
/// Conflicts listed at once, and lines shown of each side.
const MAX_CONFLICT_ROWS: usize = 5;
const MAX_SIDE_ROWS: usize = 8;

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
const CONFLICTED_HINTS: &[(&str, &str)] = &[
    ("c", "resolve conflicts"),
    ("b", "branch"),
    ("Esc", "cancel"),
];
const LINES_HINTS: &[(&str, &str)] = &[
    ("p", "project"),
    ("a", "agent"),
    ("b", "both"),
    ("e", "edit in file"),
    ("g", "ask agent"),
    ("Esc", "cancel"),
];
/// No agent works in a combined result, so every conflict is decided here.
const COMBINED_LINES_HINTS: &[(&str, &str)] = &[
    ("p", "project"),
    ("a", "agents"),
    ("b", "both"),
    ("Esc", "cancel"),
];
const COMBINED_VERSIONS_HINTS: &[(&str, &str)] =
    &[("p", "project"), ("a", "agents"), ("Esc", "cancel")];
const COMBINED_SETTLED_HINTS: &[(&str, &str)] = &[
    ("Enter", "apply to the combined result"),
    ("Up/Down", "change"),
    ("Esc", "cancel"),
];
const VERSIONS_HINTS: &[(&str, &str)] = &[
    ("p", "project"),
    ("a", "agent"),
    ("g", "ask agent"),
    ("Esc", "cancel"),
];
const SETTLED_HINTS: &[(&str, &str)] = &[
    ("Enter", "apply to this session's files"),
    ("Up/Down", "change"),
    ("Esc", "cancel"),
];
const PUBLISH_HINTS: &[(&str, &str)] = &[
    ("Y", "push and open draft PR"),
    ("e", "title"),
    ("Esc", "not now"),
];
const UPDATE_HINTS: &[(&str, &str)] = &[
    ("w", "watch & fix once"),
    ("Y", "push to PR"),
    ("Esc", "cancel"),
];
const REPAIR_HINTS: &[(&str, &str)] = &[
    ("f", "fix check"),
    ("w", "watch & fix once"),
    ("Y", "push to PR"),
    ("Esc", "cancel"),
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
        FinishStep::Commit(draft) if draft.resolvable() => CONFLICTED_HINTS,
        FinishStep::Commit(draft) if draft.picks_files() => COMMIT_HINTS,
        FinishStep::Commit(_) => WORKTREE_HINTS,
        FinishStep::Conflicts(draft) => {
            let settled = draft.decided() == draft.total();
            let rows = draft.rows();
            let whole_file = rows
                .get(draft.cursor)
                .is_some_and(|row| row.lines.is_none());
            match (draft.agent_here(), settled, whole_file) {
                (true, true, _) => SETTLED_HINTS,
                (true, false, true) => VERSIONS_HINTS,
                (true, false, false) => LINES_HINTS,
                (false, true, _) => COMBINED_SETTLED_HINTS,
                (false, false, true) => COMBINED_VERSIONS_HINTS,
                (false, false, false) => COMBINED_LINES_HINTS,
            }
        }
        FinishStep::Publish(draft) if draft.preview.blocked.is_some() => CLOSE_HINTS,
        FinishStep::Publish(draft) if draft.outgoing_title().is_empty() => {
            &[("e", "title"), ("Esc", "not now")]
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
                draft.preview.check_summary(draft.continues(), &form.checks)
            ))],
            commit_body(draft, width),
        ),
        FinishStep::Conflicts(draft) => (
            vec![modal_subtitle(format!(
                "{} of {} decided · the project itself is not changed",
                draft.decided(),
                draft.total()
            ))],
            conflicts_body(draft, width),
        ),
        // The title editor must be visible even from the last page of a
        // long draft. Leaving it restores the review, starting at the top.
        FinishStep::Publish(draft) if draft.editing => (
            vec![modal_subtitle("Edit the pull request title.")],
            vec![field_line("Title", field_text(&draft.title, true, width))],
        ),
        FinishStep::Publish(draft) => (
            vec![modal_subtitle(if draft.problem().is_some() {
                "Push unavailable."
            } else {
                "Nothing is sent until you press Y."
            })],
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
fn field_text<const BYTES: usize>(
    field: &crate::tui::filter::Filter<BYTES>,
    editing: bool,
    width: usize,
) -> String {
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

fn conflicts_body(draft: &ConflictDraft, width: usize) -> Vec<Line<'static>> {
    let rows = draft.rows();
    let start = draft
        .cursor
        .saturating_sub(MAX_CONFLICT_ROWS / 2)
        .min(rows.len().saturating_sub(MAX_CONFLICT_ROWS));
    let end = (start + MAX_CONFLICT_ROWS).min(rows.len());
    let name = |row: &ConflictRow<'_>| match row.file.choices() {
        1 => String::new(),
        count => format!(" ({} of {count})", row.index + 1),
    };
    let choice = |row: &ConflictRow<'_>| match row.choice {
        None => "not decided",
        Some(Choice::Project) => "project",
        Some(Choice::Agent) => "agent",
        Some(Choice::Both) => "both",
        Some(Choice::Open | Choice::Text(_)) => "edit in file",
    };
    let shown = &rows[start..end];
    let choice_width = shown.iter().map(|row| choice(row).len()).max().unwrap_or(0);
    let room = width.saturating_sub(4 + choice_width).max(MIN_PATH_WIDTH);
    let labels: Vec<String> = shown
        .iter()
        .map(|row| {
            let count = name(row);
            let path = path_suffix(&row.file.path, room.saturating_sub(count.len()));
            format!("{path}{count}")
        })
        .collect();
    let label_width = labels
        .iter()
        .map(|label| unicode_width::UnicodeWidthStr::width(label.as_str()))
        .max()
        .unwrap_or(0);

    let mut lines = Vec::new();
    if start > 0 {
        lines.push(dim_line(&format!("  … {start} above")));
    }
    for (offset, (row, label)) in shown.iter().zip(&labels).enumerate() {
        let marker = if start + offset == draft.cursor {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(vec![
            Span::styled(marker, theme::muted()),
            Span::styled(
                pad_ascii(label, label_width),
                theme::body(theme::palette().text),
            ),
            Span::styled(format!("  {}", choice(row)), theme::dim()),
        ]));
    }
    if end < rows.len() {
        lines.push(dim_line(&format!("  … {} more", rows.len() - end)));
    }
    let Some(row) = rows.get(draft.cursor) else {
        return lines;
    };
    let mut side = |label: &str, text: Vec<Line<'static>>| {
        lines.push(Line::from(""));
        lines.push(modal_heading(label));
        lines.extend(text);
    };
    match (row.lines, &row.file.body) {
        (
            Some(Part::Both {
                project,
                base,
                agent,
            }),
            _,
        ) => {
            side("Project", side_lines(project, "Lines removed", width));
            side("Agent", side_lines(agent, "Lines removed", width));
            if !base.is_empty() {
                side("Before", side_lines(base, "", width));
            }
        }
        (_, ConflictBody::Versions { project, agent }) => {
            side("Project", version_lines(project, width));
            side("Agent", version_lines(agent, width));
        }
        _ => {}
    }
    lines
}

/// The start of one side's text, as it can be shown in a terminal.
fn side_lines(text: &str, empty: &str, width: usize) -> Vec<Line<'static>> {
    if text.is_empty() {
        return vec![dim_line(&format!("  {empty}"))];
    }
    let clean = terminal_text(text);
    let count = clean.lines().count();
    // One line too many is shown instead of counted.
    let shown = if count > MAX_SIDE_ROWS + 1 {
        MAX_SIDE_ROWS
    } else {
        count
    };
    let mut lines: Vec<_> = clean
        .lines()
        .take(shown)
        .map(|line| {
            Line::from(Span::styled(
                format!("  {}", truncate_ascii(line, width.saturating_sub(2))),
                theme::body(theme::palette().text),
            ))
        })
        .collect();
    if shown < count {
        lines.push(dim_line(&format!("  … {} more lines", count - shown)));
    }
    lines
}

fn version_lines(versions: &[Version], width: usize) -> Vec<Line<'static>> {
    if versions.is_empty() {
        return vec![dim_line("  Deleted")];
    }
    versions
        .iter()
        .flat_map(|version| {
            let path = path_suffix(&version.path, width.saturating_sub(2));
            let mut lines = vec![dim_line(&format!("  {path}"))];
            match &version.text {
                Some(text) => lines.extend(side_lines(text, "Empty file", width)),
                None => lines.push(dim_line(&format!("  No preview, {} bytes", version.bytes))),
            }
            lines
        })
        .collect()
}

fn warning_line(text: String) -> Line<'static> {
    Line::from(Span::styled(text, theme::body(theme::palette().todo)))
}

fn publish_body(draft: &PublishDraft, width: usize) -> Vec<Line<'static>> {
    let preview = &draft.preview;
    let mut lines = vec![
        field_line("Push", format!("{} to {}", preview.branch, preview.remote)),
        field_line("", terminal_text(&preview.url)),
    ];
    match &preview.pull_request {
        Some(open) => {
            lines.push(field_line(
                "Updates",
                format!(
                    "{}#{} into {}",
                    preview.repository, open.number, preview.base
                ),
            ));
            lines.push(field_line("Title", terminal_text(&open.title)));
            lines.push(field_line(
                "Checks",
                terminal_text(&checks_text(&open.checks)),
            ));
        }
        None => {
            lines.push(field_line(
                "Opens",
                format!(
                    "draft pull request in {}, into {}",
                    preview.repository, preview.base
                ),
            ));
            // The shared modal wraps and scrolls these logical lines at
            // grapheme boundaries, including after a resize.
            lines.push(field_line("Title", draft.outgoing_title().to_string()));
            lines.extend(preview.body.lines().enumerate().map(|(index, line)| {
                let label = if index == 0 { "Text" } else { "" };
                field_line(label, terminal_text(line))
            }));
        }
    }
    lines.push(Line::from(""));
    lines.push(field_line("Commits", preview.commit_count.to_string()));
    lines.extend(preview.commits.iter().take(MAX_FILE_ROWS).map(|subject| {
        dim_line(&format!(
            "  {}",
            truncate_ascii(&terminal_text(subject), width.max(4) - 2)
        ))
    }));
    if let Some(problem) = draft.problem() {
        lines.push(Line::from(""));
        lines.push(warning_line(problem.to_string()));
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

/// Reserve navigation hints only when the review overflows. Apply the same
/// reservation to drawing and the scroll limit.
pub(super) fn visible_layout(form: &FinishForm, area: Rect) -> Layout {
    let (header, body, mut footer) =
        finish_layout(form, area.width.saturating_sub(MODAL_FRAME_COLUMNS));
    if form.reviewing_push() && scrollable_modal_max_scroll(area, &header, &footer, &body) > 0 {
        footer.insert(0, footer_hint_line(CONFIRM_SCROLL));
    }
    (header, body, footer)
}

pub(super) fn render_finish(f: &mut Frame, area: Rect, app: &AppState, form: &FinishForm) {
    let title = match form.step {
        FinishStep::Publish(_) => "Push",
        FinishStep::Conflicts(_) => "Resolve conflicts",
        _ => "Finish",
    };
    let layout = visible_layout(form, area);
    render_decision_popup(f, area, app, title, layout);
}

#[cfg(test)]
mod tests {
    use super::{checks_text, finish_layout};
    use crate::finish::Checks;
    use crate::tui::finish::{FinishInput, Side, tests::conflicted_form};

    #[tokio::test]
    async fn finish_scopes_checks_to_the_selected_branch() {
        use crate::recovery::{
            RecoveryMode, RecoveryWorkspace, preview_worktree, recovery_fixture,
        };
        use crate::util::git::run_git_stdout;

        let (_home, storage, root) = recovery_fixture().await;
        let workspace = RecoveryWorkspace::prepare(
            storage.clone(),
            &root,
            RecoveryMode::Worktree,
            crate::tool::ApprovalLevel::Ask,
        )
        .await
        .unwrap()
        .unwrap();
        std::fs::write(workspace.execution_path().join("feature.txt"), "added").unwrap();
        // A prior branch holds the same files as the initial workspace.
        // Saving against the project's HEAD drops the user's original edits.
        run_git_stdout(workspace.execution_path(), &["branch", "prior"])
            .await
            .unwrap();
        let preview = preview_worktree(&storage, workspace.id(), Default::default(), Some("prior"))
            .await
            .unwrap();
        let mut form = crate::tui::finish::tests::form(preview);
        for checks in [
            "1/1 checks passed",
            "0/1 passed · blocked",
            "0/1 passed · failed",
        ] {
            form.checks = checks.into();
            for differs in [false, true, true] {
                let (header, _, _) = finish_layout(&form, 36);
                let text = header[0].to_string();
                assert!(text.contains(checks), "{text}");
                assert_eq!(
                    text.contains("Commit unverified · Worktree only"),
                    differs,
                    "{text}"
                );
                form.input(FinishInput::SwitchBranch);
            }
        }
        form.input(FinishInput::SwitchBranch);
        assert!(form.input(FinishInput::Commit(false)).is_some());
    }

    #[test]
    fn an_update_identifies_the_target_repository_and_actual_base() {
        let mut to = crate::tui::finish::tests::destination();
        to.repository = "upstream/project".into();
        to.base = "release/2026.12".into();
        to.pull_request = Some(crate::finish::PullRequest {
            number: 7,
            url: "https://github.com/upstream/project/pull/7".into(),
            title: "Update the receipt".into(),
            state: "open".into(),
            draft: true,
            checks: Checks::default(),
        });
        let lines = super::publish_body(&super::PublishDraft::new(to), 72);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("upstream/project#7 into release/2026.12"),
            "{text}"
        );
        assert!(text.contains("Update the receipt"));
        assert_eq!(text.matches("release/2026.12").count(), 1);
    }

    #[test]
    fn draft_review_preserves_long_lines_and_blank_lines_without_terminal_controls() {
        let mut to = crate::tui::finish::tests::destination();
        let title = format!("{} title end", "字".repeat(240));
        to.title = format!("\x1b[32m{title}\x1b[0m");
        let body = format!(
            "{}\n\n{}Closes #380\n\tIntegration tests failed",
            "e\u{301}".repeat(120),
            "next\n".repeat(10)
        );
        to.body = format!("\x1b[2J{body}\x1b]0;hidden\x07");
        let draft = super::PublishDraft::new(to);

        for width in [36, 76, 116] {
            let lines = super::publish_body(&draft, width);
            let text: Vec<_> = lines.iter().map(ToString::to_string).collect();
            assert!(text.contains(&format!("Title     {title}")), "{text:?}");
            let shown = text
                .iter()
                .skip_while(|line| !line.starts_with("Text "))
                .take(body.lines().count())
                .map(|line| line.get(super::LABEL_WIDTH..).unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(shown, body.replace('\t', "    "));
            assert!(!text.iter().any(|line| line.chars().any(char::is_control)));
        }
    }

    #[test]
    fn a_conflict_shows_both_sides_and_only_choices_that_fit() {
        let mut form = conflicted_form();
        let shown = |form: &_| {
            let (header, body, footer) = finish_layout(form, 60);
            let text = |lines: Vec<ratatui::text::Line<'_>>| -> Vec<String> {
                lines
                    .iter()
                    .map(|line| line.to_string().trim_end().to_string())
                    .collect()
            };
            (text(header), text(body), text(footer).concat())
        };
        let (header, body, footer) = shown(&form);
        assert!(header[0].starts_with("0 of 3 decided"), "{header:?}");
        assert_eq!(
            body,
            [
                "> src/parser.rs (1 of 2)  not decided",
                "  src/parser.rs (2 of 2)  not decided",
                "  logo.png                not decided",
                "",
                "Project",
                "      ours();",
                "",
                "Agent",
                "      theirs();",
                "",
                "Before",
                "  before",
            ]
        );
        assert!(footer.contains("both"), "{footer}");

        form.input(FinishInput::Keep(Side::Both));
        let (_, body, _) = shown(&form);
        assert_eq!(body[0], "  src/parser.rs (1 of 2)  both");
        assert!(body.contains(&"  Lines removed".to_string()), "{body:?}");
        assert!(body.contains(&"  … 4 more lines".to_string()), "{body:?}");

        form.input(FinishInput::Keep(Side::Agent));
        let (_, body, footer) = shown(&form);
        assert!(body.contains(&"  Deleted".to_string()), "{body:?}");
        assert!(body.contains(&"  No preview, 2048 bytes".to_string()));
        assert!(!footer.contains("both"), "{footer}");

        form.input(FinishInput::Keep(Side::Project));
        let (_, _, footer) = shown(&form);
        assert!(footer.contains("apply"), "{footer}");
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
    #[test]
    fn finish_draft_uses_the_whole_inner_width_of_the_open_modal() {
        let mut preview = crate::tui::finish::tests::preview();
        let title = "Strip thousands separators before parsing values in parse_amount";
        preview.message = title.into();
        preview.suggested_branch = "bonsai/strip-thousands-separators-before-parsing-values".into();
        let form = crate::tui::finish::tests::form(preview);
        let (_, lines, _) = super::visible_layout(&form, super::Rect::new(0, 0, 86, 15));
        assert!(lines[0].to_string().contains(title));
        assert!(
            lines
                .last()
                .unwrap()
                .to_string()
                .ends_with("before-parsing-values")
        );
    }
}
