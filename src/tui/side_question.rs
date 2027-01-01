//! The `/btw` popup: one question beside the chat and its answer.

use tokio_util::sync::CancellationToken;

use crate::agent::side_question::SideQuestionError;
use crate::storage::SessionId;
use crate::tui::app::{AppState, ModalReturn};
use crate::tui::event::{DetailModal, ModalKind};

/// The last side question. It outlives its popup, so an approval prompt that
/// takes the screen does not lose the answer.
#[derive(Debug)]
pub(crate) struct SideQuestionView {
    request_id: u64,
    session: Option<SessionId>,
    text: SideQuestionText,
    cancellation: CancellationToken,
}

/// What the popup shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SideQuestionText {
    pub(crate) question: String,
    pub(crate) state: SideQuestionState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SideQuestionState {
    Waiting,
    Answered(String),
    Failed(String),
}

impl Drop for SideQuestionView {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl AppState {
    /// Show the popup for a new question. Returns what the answer needs.
    pub(crate) fn open_side_question(&mut self, question: &str) -> (u64, CancellationToken) {
        let request_id = self.next_local_model_wizard_request_id();
        let cancellation = CancellationToken::new();
        self.modal_ui.side_question = Some(SideQuestionView {
            request_id,
            session: self.session.id,
            text: SideQuestionText {
                question: question.to_owned(),
                state: SideQuestionState::Waiting,
            },
            cancellation: cancellation.clone(),
        });
        self.reopen_side_question();
        (request_id, cancellation)
    }

    /// Show the last question of this session again.
    pub(crate) fn reopen_side_question(&mut self) -> bool {
        let session = self.session.id;
        let current = self
            .modal_ui
            .side_question
            .as_ref()
            .filter(|view| view.session == session);
        let Some(text) = current.map(|view| view.text.clone()) else {
            return false;
        };
        self.open_modal(
            ModalKind::Detail(DetailModal::SideQuestion(Box::new(text))),
            ModalReturn::Input,
        );
        true
    }

    pub(crate) fn apply_side_answer(
        &mut self,
        request_id: u64,
        result: Result<String, SideQuestionError>,
    ) {
        let Some(view) = self
            .modal_ui
            .side_question
            .as_mut()
            .filter(|view| view.request_id == request_id)
        else {
            return;
        };
        view.text.state = match result {
            Ok(answer) => SideQuestionState::Answered(answer),
            Err(error) => SideQuestionState::Failed(error.to_string()),
        };
        if let Some(ModalKind::Detail(DetailModal::SideQuestion(shown))) = &mut self.modal {
            shown.state.clone_from(&view.text.state);
        } else if view.session == self.session.id {
            self.set_session_toast("Your side question has an answer. Type /btw to read it.");
        }
    }

    /// Closing the popup gives up on an answer that is still on its way.
    pub(crate) fn side_question_closed(&mut self) {
        let waiting = self
            .modal_ui
            .side_question
            .as_ref()
            .is_some_and(|view| view.text.state == SideQuestionState::Waiting);
        if waiting {
            self.modal_ui.side_question = None;
        }
    }

    pub(crate) fn side_answer(&self) -> Option<&str> {
        match &self.modal_ui.side_question.as_ref()?.text.state {
            SideQuestionState::Answered(answer) => Some(answer),
            SideQuestionState::Waiting | SideQuestionState::Failed(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::event::{AppAction, ModalAction};

    fn shown(app: &AppState) -> Option<&SideQuestionState> {
        match &app.modal {
            Some(ModalKind::Detail(DetailModal::SideQuestion(text))) => Some(&text.state),
            _ => None,
        }
    }

    #[test]
    fn the_answer_fills_the_popup_and_can_be_opened_again() {
        let mut app = crate::tui::test_utils::app();
        assert!(!app.reopen_side_question(), "nothing was asked yet");
        let (id, cancellation) = app.open_side_question("Which port?");
        assert_eq!(shown(&app), Some(&SideQuestionState::Waiting));
        app.apply_side_answer(id + 1, Ok("Another question's answer".to_owned()));
        assert_eq!(shown(&app), Some(&SideQuestionState::Waiting));
        app.apply_side_answer(id, Ok("4096".to_owned()));
        let answered = SideQuestionState::Answered("4096".to_owned());
        assert_eq!(shown(&app), Some(&answered));
        assert_eq!(app.side_answer(), Some("4096"));

        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        assert!(app.modal.is_none());
        assert!(!cancellation.is_cancelled());
        assert!(app.reopen_side_question());
        assert_eq!(shown(&app), Some(&answered));
    }

    #[test]
    fn closing_early_stops_the_question_but_an_approval_does_not() {
        let mut app = crate::tui::test_utils::app();
        let (_, stopped) = app.open_side_question("Which port?");
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        assert!(stopped.is_cancelled());
        assert!(!app.reopen_side_question());

        // An approval prompt takes the screen. The answer waits for `/btw`.
        let (id, cancellation) = app.open_side_question("Which port?");
        app.modal = None;
        app.apply_side_answer(id, Err(SideQuestionError::NoAnswer));
        assert!(!cancellation.is_cancelled());
        assert!(app.modal.is_none(), "an answer never covers the screen");
        assert!(app.reopen_side_question());
        assert!(matches!(shown(&app), Some(SideQuestionState::Failed(_))));
        assert_eq!(app.side_answer(), None);
    }
}
