use super::common::*;
use super::common::{ModalCaches, ModalLines, ModalScrollView};
use super::*;
use crate::whats_new::ReleaseNotes;

/// Reading width: highlights are sentences, so the popup stays narrow enough
/// to scan on a wide terminal.
const MAX_WIDTH: u16 = 84;

/// Each release's highlights, newest first. The version leads its own section
/// only when several releases are listed; otherwise the title carries it.
fn whats_new_lines(releases: &[ReleaseNotes]) -> Vec<Line<'static>> {
    if releases.is_empty() {
        return vec![Line::from(Span::styled(
            "This build has no release notes.",
            theme::dim(),
        ))];
    }
    let mut lines = Vec::new();
    for release in releases {
        if releases.len() > 1 {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(section_header(&format!("Bonsai {}", release.version)));
        }
        for highlight in &release.highlights {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(
                highlight.title.clone(),
                theme::label(theme::palette().text),
            )));
            lines.push(Line::from(Span::styled(
                highlight.detail.clone(),
                theme::muted(),
            )));
        }
    }
    lines
}

fn whats_new_title(releases: &[ReleaseNotes]) -> String {
    match releases {
        [release] => format!("What's new in {}", release.version),
        _ => "What's new".to_string(),
    }
}

fn whats_new_footer() -> [Line<'static>; 1] {
    [footer_hint_line(SCROLL_CLOSE)]
}

/// Sized to the notes, so a short release gets a small popup.
pub(super) fn whats_new_area(area: Rect, releases: &[ReleaseNotes]) -> Rect {
    let footprint = ModalFootprint::Form;
    let width = footprint.width(area).min(MAX_WIDTH);
    let inner = usize::from(width.saturating_sub(MODAL_FRAME_COLUMNS).max(1));
    let rows = shell_modal_rows(
        0,
        saturating_u16(wrapped_lines_height(&whats_new_lines(releases), inner)),
        saturating_u16(wrapped_lines_height(&whats_new_footer(), inner)),
    );
    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        width,
        ..footprint.area(area, Some(rows))
    }
}

pub(super) fn whats_new_max_scroll(modal: Rect, releases: &[ReleaseNotes]) -> u16 {
    scrollable_modal_max_scroll(modal, &[], &whats_new_footer(), &whats_new_lines(releases))
}

pub(super) fn render_whats_new(
    f: &mut Frame,
    modal: Rect,
    app: &AppState,
    releases: &[ReleaseNotes],
) {
    render_scrollable_modal(
        f,
        modal,
        &whats_new_title(releases),
        ModalLines {
            header: &[],
            body: &whats_new_lines(releases),
            footer: &whats_new_footer(),
        },
        ModalScrollView {
            scroll: app.modal_ui.modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(width: u16, height: u16, versions: &[&str]) -> String {
        let mut app = AppState::new("codex", "m".into(), "w".into(), None);
        app.modal = Some(ModalKind::Detail(DetailModal::WhatsNew {
            releases: versions
                .iter()
                .map(|version| crate::whats_new::sample(version))
                .collect(),
        }));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(f, f.area(), &app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    #[test]
    fn one_release_names_itself_in_the_title() {
        let text = screen(120, 40, &["0.10.0"]);
        assert!(text.contains("What's new in 0.10.0"), "{text}");
        assert!(text.contains("Find text in tool output"), "{text}");
        assert!(text.contains("Press / in a tool tab"), "{text}");
        assert!(text.contains("Esc close"), "{text}");
        assert!(!text.contains("Bonsai 0.10.0"), "{text}");
    }

    #[test]
    fn skipped_releases_get_their_own_sections() {
        let text = screen(120, 40, &["0.11.0", "0.10.0"]);
        let newer = text.find("Bonsai 0.11.0").expect("newest section");
        let older = text.find("Bonsai 0.10.0").expect("older section");
        assert!(newer < older, "{text}");
    }

    #[test]
    fn a_build_without_notes_says_so() {
        assert!(screen(80, 24, &[]).contains("no release notes"));
    }
}
