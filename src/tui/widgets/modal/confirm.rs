//! Keep the scope, consequences and keys visible while the target scrolls.
use super::*;
use crate::tui::event::HistoryPicker;
use crate::tui::session_picker::session_title;

pub(super) struct Confirmation {
    title: &'static str,
    header: Vec<Line<'static>>,
    body: Vec<Line<'static>>,
    footer: Vec<Line<'static>>,
}

impl Confirmation {
    pub(super) fn new(item: &ConfirmModal) -> Self {
        let (title, header, body, consequence) = match item {
            ConfirmModal::Unauthorize { display_name, .. } => (
                "Unauthorize Provider",
                vec![],
                vec![modal_heading(format!(
                    "Clear Bonsai auth for {display_name}?"
                ))],
                "Removes stored credentials.",
            ),
            ConfirmModal::ProviderRemove {
                display_name,
                disable_builtin: true,
                ..
            } => (
                "Disable Provider",
                vec![],
                vec![modal_heading(format!("Disable {display_name}?"))],
                "Keeps credentials. Re-enable from /providers.",
            ),
            ConfirmModal::ProviderRemove { display_name, .. } => (
                "Remove Provider",
                vec![],
                vec![modal_heading(format!("Remove {display_name}?"))],
                "Deletes catalog files and stored credentials.",
            ),
            ConfirmModal::AgentDelete { name, path } => (
                "Delete Agent",
                vec![],
                vec![
                    modal_heading(format!("Delete {name}?")),
                    modal_subtitle(path.display().to_string()),
                ],
                "Permanently deletes the agent file.",
            ),
            ConfirmModal::PlanDelete { plan } => (
                "Delete Plan",
                vec![modal_heading(format!(
                    "Delete plan #{} from the library?",
                    plan.id
                ))],
                vec![Line::from(plan.title.clone())],
                "Session transcripts stay on disk.",
            ),
            ConfirmModal::SessionDelete { session } => (
                "Delete Session",
                vec![modal_heading(format!("Delete session #{}?", session.id))],
                vec![Line::from(session_title(session))],
                "Permanently deletes the transcript and session data.",
            ),
            ConfirmModal::PlanDiscard {
                saved_plan_id,
                title,
            } => (
                "Discard Plan",
                vec![modal_heading(format!(
                    "Discard saved plan #{saved_plan_id}?"
                ))],
                vec![Line::from(title.clone())],
                "Clears the canvas and deletes the saved plan.",
            ),
        };
        Self {
            title,
            header,
            body,
            footer: vec![modal_subtitle(consequence), confirm_footer_hint()],
        }
    }

    pub(super) fn history(state: &HistoryPicker) -> Self {
        let targets = state.targets();
        let mut body = Vec::new();
        let mut header = Vec::new();
        if let Some(first) = targets.first() {
            if state.selected_project().is_some() {
                header.push(modal_heading(format!(
                    "Delete session #{}?",
                    first.agent.id
                )));
                body.push(Line::from(if first.agent.title.is_empty() {
                    first.agent.model.clone()
                } else {
                    first.agent.title.clone()
                }));
            } else {
                header.push(modal_heading(if targets.len() == 1 {
                    "Delete the only session?".to_owned()
                } else {
                    format!("Delete all {} sessions?", targets.len())
                }));
            }
            body.push(modal_subtitle(first.path.clone()));
        }
        Self {
            title: if state.project.is_some() {
                "Delete Session"
            } else {
                "Delete Project History"
            },
            header,
            body,
            footer: vec![
                modal_subtitle("Project files stay on disk."),
                footer_hint_line(history_hints(state)),
            ],
        }
    }

    pub(super) fn area(&self, area: Rect) -> Rect {
        let rows = decision_rows(
            &self.header,
            &self.body,
            &self.footer,
            decision_inner_width(area),
        );
        ModalFootprint::Prompt.area(area, Some(rows))
    }

    // Only spend a row on scrolling when the target overflows. Apply the same
    // reservation when calculating the scroll limit and drawing the popup.
    fn with_hints(mut self, modal: Rect) -> Self {
        if self.max_scroll(modal) > 0 {
            self.footer.insert(0, footer_hint_line(CONFIRM_SCROLL));
        }
        self
    }

    fn max_scroll(&self, modal: Rect) -> u16 {
        scrollable_modal_max_scroll(modal, &self.header, &self.footer, &self.body)
    }

    pub(super) fn scroll_limit(self, modal: Rect) -> u16 {
        self.with_hints(modal).max_scroll(modal)
    }

    pub(super) fn render(self, f: &mut Frame, modal: Rect, app: &AppState) {
        let Self {
            title,
            header,
            body,
            footer,
        } = self.with_hints(modal);
        render_decision_popup(f, modal, app, title, (header, body, footer));
    }
}
