use super::common::*;
use super::common::{ModalCaches, ModalLines, ModalScrollView};
use super::*;
use crate::tui::side_question::{SideQuestionState, SideQuestionText};

pub(super) fn body_lines(text: &SideQuestionText, width: u16) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = text
        .question
        .lines()
        .map(|line| Line::styled(line.to_owned(), theme::label(theme::palette().user)))
        .collect();
    lines.push(Line::default());
    match &text.state {
        SideQuestionState::Waiting => lines.push(Line::styled(
            "Waiting for the answer. The chat does not change.",
            theme::dim(),
        )),
        SideQuestionState::Answered(answer) => {
            lines.extend(transcript::render_markdown(answer, usize::from(width)))
        }
        SideQuestionState::Failed(reason) => lines.push(Line::styled(
            reason.clone(),
            theme::label(theme::palette().error),
        )),
    }
    lines
}

pub(super) fn hints(text: &SideQuestionText) -> &'static [(&'static str, &'static str)] {
    match &text.state {
        SideQuestionState::Waiting => &[("Esc", "stop")],
        SideQuestionState::Answered(_) => &[
            ("Up/Down", "scroll"),
            ("c", "copy answer"),
            ("Esc", "close"),
        ],
        SideQuestionState::Failed(_) => SCROLL_CLOSE,
    }
}

fn modal_body(text: &SideQuestionText, area: Rect) -> Vec<Line<'static>> {
    body_lines(text, area.width.saturating_sub(MODAL_FRAME_COLUMNS))
}

pub(super) fn max_scroll(area: Rect, text: &SideQuestionText) -> u16 {
    scrollable_modal_max_scroll(
        area,
        &[],
        &[footer_hint_line(hints(text))],
        &modal_body(text, area),
    )
}

pub(super) fn render(f: &mut Frame, area: Rect, app: &AppState, text: &SideQuestionText) {
    render_scrollable_modal(
        f,
        area,
        "Side question",
        ModalLines {
            header: &[],
            body: &modal_body(text, area),
            footer: &[footer_hint_line(hints(text))],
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
