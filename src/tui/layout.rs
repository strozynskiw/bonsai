use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::agent::PersonaView;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppLayout {
    pub header: Rect,
    /// Transcript area: the full conversation in the agent view, the
    /// narrower chat column in the plan view.
    pub main: Rect,
    /// Plan canvas, present only in the plan view.
    pub plan: Option<Rect>,
    pub sidebar: Option<Rect>,
    /// Fixed-height bordered composer.
    pub input: Rect,
    /// Status and contextual key hints below the composer border.
    pub input_footer: Rect,
    pub show_input: bool,
}

/// Shortest terminal that still draws the composer.
const MIN_COMPOSER_HEIGHT: u16 = 10;

/// Whether the frame fits the composer and at least one wide character. Key and paste
/// handling use the same decision, so a draft is never edited or sent while
/// the user cannot see it.
pub(crate) fn composer_visible(area: Rect) -> bool {
    // Two frame edges, two padding cells, the prompt and a wide glyph.
    area.height >= MIN_COMPOSER_HEIGHT
        && area.width >= 4 + crate::tui::widgets::input::PROMPT_WIDTH + 2
}

/// One geometry decision for drawing, scroll reconciliation and hit testing.
pub(crate) fn for_app(area: Rect, app: &crate::tui::app::AppState) -> AppLayout {
    use crate::tui::event::Focus;
    let surface = app.surface();
    if matches!(surface, PersonaView::Todo)
        && area.width >= 104
        && (!crate::tui::widgets::sidebar::has_content(app)
            || (crate::tui::widgets::sidebar::sidebar_bonsai_active(app)
                && area.height < crate::tui::widgets::bonsai::MIN_AREA.1 + 9))
    {
        return split(area, PersonaView::Chat);
    }
    if matches!(surface, PersonaView::Canvas) && area.width < 96 {
        let mut layout = split(area, PersonaView::Chat);
        let focus = if app.focus == Focus::Modal {
            app.modal_ui.modal_return_focus.unwrap_or(Focus::Input)
        } else {
            app.focus
        };
        if focus != Focus::Transcript {
            layout.plan = Some(std::mem::take(&mut layout.main));
        }
        return layout;
    }
    split(area, surface)
}

pub fn split(area: Rect, surface: PersonaView) -> AppLayout {
    const FOOTER_HEIGHT: u16 = 1;
    // Full composer (border + two input rows) on normal terminals; a one-row
    // composer on short ones so the user can always type; hidden only when
    // there is no room left for the transcript as well.
    let composer_height: u16 = if area.height >= 18 { 4 } else { 3 };
    let input_height = composer_height + FOOTER_HEIGHT;
    let show_input = composer_visible(area);
    // The header is a single status/brand row; the agent/plan switch lives in
    // the composer footer, so there is no second tab row to account for.
    let header_height = 1;

    let vertical_constraints = if show_input {
        vec![
            Constraint::Length(header_height),
            Constraint::Min(1),
            Constraint::Length(input_height),
        ]
    } else {
        vec![Constraint::Length(header_height), Constraint::Min(1)]
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(vertical_constraints)
        .split(area);

    let mut cursor = 0;
    let header = chunks[cursor];
    cursor += 1;
    let main = chunks[cursor];
    cursor += 1;
    let (input, input_footer) = if show_input {
        let input_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(composer_height),
                Constraint::Length(FOOTER_HEIGHT),
            ])
            .split(chunks[cursor]);
        (input_chunks[0], input_chunks[1])
    } else {
        // Mouse hit-testing uses these rectangles even on short terminals.
        (Rect::default(), Rect::default())
    };

    let (main, plan, sidebar) = split_body(main, area.width, surface);
    AppLayout {
        header,
        main,
        plan,
        sidebar,
        input,
        input_footer,
        show_input,
    }
}
fn split_body(main: Rect, width: u16, surface: PersonaView) -> (Rect, Option<Rect>, Option<Rect>) {
    // Canvas surface: chat keeps the left column, the canvas takes the larger
    // right pane, and the sidebar yields its space to the canvas.
    if matches!(surface, PersonaView::Canvas) {
        // The chat column is read-only while planning — the planner researches
        // and drafts on the canvas — so the canvas earns the larger share (2/3).
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Fill(1), Constraint::Fill(2)])
            .split(main);
        return (body[0], Some(body[1]), None);
    }
    // The TODO sidebar belongs only to the `todo` surface; `chat` is bare.
    let sidebar_visible = matches!(surface, PersonaView::Todo) && width >= 104 && main.width >= 72;
    let (main, sidebar) = if sidebar_visible {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(52), Constraint::Length(40)])
            .split(main);
        (body[0], Some(body[1]))
    } else {
        (main, None)
    };

    (main, None, sidebar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_sidebar_in_narrow_terminals() {
        let layout = split(Rect::new(0, 0, 80, 24), PersonaView::Todo);

        assert!(layout.sidebar.is_none());
        assert_eq!(layout.main.width, 80);
    }

    #[test]
    fn shows_sidebar_when_space_allows() {
        let layout = split(Rect::new(0, 0, 120, 32), PersonaView::Todo);

        assert!(layout.sidebar.is_some());
        assert_eq!(layout.sidebar.unwrap().width, 40);
    }

    #[test]
    fn hides_input_on_short_terminals() {
        let layout = split(Rect::new(0, 0, 100, 8), PersonaView::Todo);
        assert!(!layout.show_input);
        assert!(layout.input.is_empty());
        assert!(!split(Rect::new(0, 0, 7, 24), PersonaView::Todo).show_input);
    }

    #[test]
    fn keeps_a_one_row_composer_on_short_terminals() {
        let layout = split(Rect::new(0, 0, 100, 14), PersonaView::Todo);
        assert!(layout.show_input);
        assert_eq!(layout.input.height, 3);
    }

    #[test]
    fn shows_input_on_medium_terminals() {
        let layout = split(Rect::new(0, 0, 100, 20), PersonaView::Todo);
        assert!(layout.show_input);
    }

    #[test]
    fn input_and_footer_have_fixed_two_row_geometry() {
        let small = split(Rect::new(0, 0, 100, 20), PersonaView::Todo);
        let medium = split(Rect::new(0, 0, 100, 28), PersonaView::Todo);
        let large = split(Rect::new(0, 0, 100, 40), PersonaView::Todo);
        for layout in [small, medium, large] {
            assert_eq!(layout.input.height, 4);
            assert_eq!(layout.input_footer.height, 1);
            assert_eq!(layout.input_footer.y, layout.input.bottom());
            assert_eq!(layout.main.bottom(), layout.input.y);
        }
    }

    #[test]
    fn plan_view_splits_chat_and_canvas_without_sidebar() {
        let layout = split(Rect::new(0, 0, 120, 32), PersonaView::Canvas);

        let plan = layout.plan.expect("plan view should have a canvas");
        assert!(layout.sidebar.is_none());
        assert!(
            plan.width > layout.main.width,
            "canvas should be the bigger pane: chat={} canvas={}",
            layout.main.width,
            plan.width
        );
        assert_eq!(plan.width + layout.main.width, 120);
    }

    #[test]
    fn agent_view_has_no_plan_pane() {
        let layout = split(Rect::new(0, 0, 120, 32), PersonaView::Todo);
        assert!(layout.plan.is_none());
    }

    #[test]
    fn chat_surface_has_neither_sidebar_nor_canvas() {
        // `chat` is bare even on a wide terminal that would otherwise fit the
        // TODO sidebar.
        let layout = split(Rect::new(0, 0, 120, 32), PersonaView::Chat);
        assert!(layout.sidebar.is_none());
        assert!(layout.plan.is_none());
    }
}
