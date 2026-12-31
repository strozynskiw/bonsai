use crate::doctor::{DoctorCheck, DoctorReport, DoctorStatus};

use super::common::*;
use super::picker_common::*;
use super::*;

/// The `/doctor` view: a read-only release-diagnostics summary. A two-line
/// header carries the environment line and the aggregate pass/warn/fail counts;
/// the body lists one selectable row per check, with warnings and failures
/// expanding to show their remediation inline so problems are self-explanatory
/// without opening anything. View-only — arrows move, Esc/Enter/q close.
pub(super) fn render_doctor(f: &mut Frame, area: Rect, report: &DoctorReport, cursor: usize) {
    let header = doctor_header(report);
    let footer = doctor_footer();

    render_list_picker(f, area, "Doctor", &header, &footer, |body_area| {
        if report.checks.is_empty() {
            return vec![Line::from(Span::styled("No checks were run", theme::dim()))].into();
        }
        let cursor = cursor.min(report.checks.len().saturating_sub(1));
        let width = body_area.width as usize;
        // One display block per check (status line plus any wrapped remediation
        // lines); windowing counts lines, not rows, so a check whose action
        // wraps can't push the selected row below the fold.
        let groups: Vec<Vec<Line<'static>>> = report
            .checks
            .iter()
            .enumerate()
            .map(|(idx, check)| check_lines(check, idx == cursor, width))
            .collect();
        let heights: Vec<usize> = groups.iter().map(Vec::len).collect();
        let visible = body_area.height.max(1) as usize;
        let shown = visible_weighted_rows(&heights, cursor, visible);
        ListView::new(groups[shown.clone()].concat(), shown, groups.len())
    });
}

/// The environment line plus the aggregate pass/warn/fail counts.
fn doctor_header(report: &DoctorReport) -> Vec<Line<'static>> {
    let palette = theme::palette();
    let summary = &report.summary;
    vec![
        Line::from(Span::styled(
            format!(
                "bonsai {} · {} · {}",
                report.bonsai_version, report.os, report.arch
            ),
            theme::dim(),
        )),
        Line::from(vec![
            count_span("✓", summary.passed, "passed", palette.success),
            Span::styled("     ", theme::dim()),
            count_span("▲", summary.warnings, "warning", palette.todo),
            Span::styled("     ", theme::dim()),
            count_span("✗", summary.failed, "failed", palette.error),
        ]),
    ]
}

fn doctor_footer() -> Vec<Line<'static>> {
    vec![footer_hint_line(DOCTOR_HINTS)]
}

/// Rows the doctor popup needs. Each check is its own display block (status line
/// plus wrapped remediation), so the body is measured from `check_lines` rather
/// than assumed to be one row per check.
pub(super) fn doctor_rows(area: Rect, report: &DoctorReport, cursor: usize) -> u16 {
    let inner_width = ModalFootprint::Wide
        .width(area)
        .saturating_sub(MODAL_FRAME_COLUMNS);
    let width = inner_width.max(1) as usize;
    let header = doctor_header(report);
    let footer = doctor_footer();
    let body_rows = if report.checks.is_empty() {
        1
    } else {
        let cursor = cursor.min(report.checks.len().saturating_sub(1));
        let rows = report
            .checks
            .iter()
            .enumerate()
            .map(|(index, check)| check_lines(check, index == cursor, width).len())
            .sum::<usize>();
        rows.max(1) as u16
    };
    shell_modal_rows(
        wrapped_lines_height(&header, width) as u16,
        body_rows,
        wrapped_lines_height(&footer, width) as u16,
    )
}

/// `✓ 11 passed`, colored by status when the count is non-zero and dimmed when
/// it is zero — so a clean run reads as green/neutral, not an alarming red 0.
fn count_span(
    glyph: &str,
    count: usize,
    noun: &str,
    color: ratatui::style::Color,
) -> Span<'static> {
    let plural = if count == 1 || noun != "warning" {
        ""
    } else {
        "s"
    };
    let text = format!("{glyph} {count} {noun}{plural}");
    let style = if count == 0 {
        theme::dim()
    } else {
        theme::label(color)
    };
    Span::styled(text, style)
}

/// The status glyph and accent color for one severity.
fn status_glyph(status: DoctorStatus) -> (&'static str, ratatui::style::Color) {
    let palette = theme::palette();
    match status {
        DoctorStatus::Pass => ("✓", palette.success),
        DoctorStatus::Warning => ("▲", palette.todo),
        DoctorStatus::Fail => ("✗", palette.error),
    }
}

/// The display block for one check: a single status line (`> ✓ Label — summary`,
/// the summary truncated to fit) followed, for warnings and failures, by the
/// wrapped remediation line so the fix is visible without extra keystrokes.
fn check_lines(check: &DoctorCheck, selected: bool, width: usize) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthStr;

    let palette = theme::palette();
    let (glyph, color) = status_glyph(check.status);
    let marker = if selected { "> " } else { "  " };

    // Fixed lead: marker + glyph + space + label + " — "; the summary takes
    // whatever cells remain and is dropped entirely on a very narrow modal.
    let separator = " — ";
    let lead_width = UnicodeWidthStr::width(marker)
        + UnicodeWidthStr::width(glyph)
        + 1
        + UnicodeWidthStr::width(check.label)
        + UnicodeWidthStr::width(separator);
    let summary_budget = width.saturating_sub(lead_width);

    let mut spans = vec![
        Span::styled(marker, theme::muted()),
        Span::styled(glyph, theme::label(color)),
        Span::styled(" ", theme::dim()),
        Span::styled(check.label, theme::body(palette.text)),
    ];
    // Keep the overview compact. Moving to a successful check reveals
    // its full details, including model declarations on narrow screens.
    let wraps = (selected || check.status != DoctorStatus::Pass)
        && UnicodeWidthStr::width(check.summary.as_str()) > summary_budget;
    if summary_budget >= 8 && !wraps {
        spans.push(Span::styled(separator, theme::dim()));
        spans.push(Span::styled(
            truncate_ascii(&check.summary, summary_budget),
            theme::dim(),
        ));
    }
    let mut lines = vec![Line::from(spans)];
    if wraps {
        lines.extend(hanging_lines("    ", &check.summary, theme::dim(), width));
    }
    if let Some(action) = &check.next_action {
        let style = theme::body(palette.muted);
        lines.extend(hanging_lines("    ↳ ", action, style, width));
    }
    lines
}

/// `text` wrapped after `lead`, with later rows aligned to the first.
fn hanging_lines(
    lead: &'static str,
    text: &str,
    style: ratatui::style::Style,
    width: usize,
) -> Vec<Line<'static>> {
    let indent = unicode_width::UnicodeWidthStr::width(lead);
    let body = Line::from(Span::styled(text.to_owned(), style));
    wrap_line(&body, width.saturating_sub(indent).max(1))
        .into_iter()
        .enumerate()
        .map(|(row, line)| {
            let lead = if row == 0 {
                Span::styled(lead, theme::dim())
            } else {
                Span::raw(" ".repeat(indent))
            };
            Line::from([vec![lead], line.spans].concat())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::{DoctorReport, DoctorSummary};
    use ratatui::{Terminal, backend::TestBackend};

    fn check(
        id: &'static str,
        label: &'static str,
        status: DoctorStatus,
        summary: &str,
        next_action: Option<&str>,
    ) -> DoctorCheck {
        DoctorCheck {
            id,
            label,
            status,
            summary: summary.to_string(),
            next_action: next_action.map(str::to_string),
        }
    }

    fn report() -> DoctorReport {
        let checks = vec![
            check(
                "database",
                "Database",
                DoctorStatus::Pass,
                "Migrations, integrity check, and write probe passed.",
                None,
            ),
            check(
                "config",
                "Configuration",
                DoctorStatus::Warning,
                "1 configuration entry was skipped.",
                Some("Run `/config validate` and fix every reported field."),
            ),
            check(
                "provider_auth",
                "Provider",
                DoctorStatus::Fail,
                "OpenCode Go is selected but not authorized.",
                Some("Run `/authorize opencode` and complete the provider login."),
            ),
        ];
        DoctorReport {
            schema_version: 1,
            bonsai_version: "1.2.3",
            os: "macos",
            arch: "aarch64",
            summary: DoctorSummary {
                passed: 1,
                warnings: 1,
                failed: 1,
            },
            checks,
        }
    }

    fn render_to_text(cursor: usize) -> String {
        let area = Rect::new(0, 0, 96, 24);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        terminal
            .draw(|frame| render_doctor(frame, area, &report(), cursor))
            .expect("doctor modal should render");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    }

    #[test]
    fn summary_header_and_every_check_render() {
        let text = render_to_text(0);
        // Environment line and colored aggregate counts.
        assert!(text.contains("bonsai 1.2.3 · macos · aarch64"), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        assert!(text.contains("1 warning"), "{text}");
        assert!(text.contains("1 failed"), "{text}");
        // Each check's label and status, with remediation shown inline for the
        // problems.
        assert!(text.contains("Database"), "{text}");
        assert!(text.contains("Configuration"), "{text}");
        assert!(text.contains("Provider"), "{text}");
        assert!(text.contains("/config validate"), "{text}");
        assert!(text.contains("/authorize opencode"), "{text}");
    }

    #[test]
    fn the_selected_model_report_reveals_every_declaration() {
        let mut check = report().checks.remove(0);
        check.id = "model_capabilities";
        check.label = "Model declarations";
        check.summary =
            "vision (catalog), structured output (catalog), tool streaming (unknown)".into();
        assert_eq!(check_lines(&check, false, 50).len(), 1);
        let selected = check_lines(&check, true, 50);
        assert!(
            selected
                .iter()
                .any(|line| line.to_string().contains("(unknown)"))
        );
    }

    #[test]
    fn a_long_problem_wraps_instead_of_being_cut() {
        let mut check = report().checks.remove(2);
        assert_ne!(check.status, DoctorStatus::Pass);
        check.summary = "no temporary location outside the writable roots ".repeat(3) + "END";
        let lines = check_lines(&check, false, 60);
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        assert!(text.join(" ").contains("END"), "{text:#?}");
        assert!(
            text.iter().skip(1).all(|line| line.starts_with("    ")),
            "{text:#?}"
        );
    }
}
