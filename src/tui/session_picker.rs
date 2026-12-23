//! Current-project session browser. Rendering and actions share the same row indices.

use super::filter::{Edit as FilterEdit, Filter};
use crate::storage::{SessionId, SessionListScope, SessionSummary, Storage};
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SessionView {
    #[default]
    Recent,
    Archived,
}

#[derive(Debug, Clone)]
pub(crate) enum BrowserAction {
    Move(i16),
    SwitchView,
    Edit,
    Change(FilterEdit),
    Apply,
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionPicker {
    sessions: Vec<SessionSummary>,
    matches: Vec<usize>,
    archived_count: usize,
    pub view: SessionView,
    pub cursor: usize,
    pub query: Filter,
    before_edit: Option<(Filter, usize)>,
    pub notice: String,
}

impl SessionPicker {
    pub fn new(sessions: Vec<SessionSummary>) -> Self {
        let mut picker = Self::default();
        picker.replace(sessions);
        picker
    }

    pub async fn load(
        storage: &Storage,
        root: &Path,
        current: SessionId,
    ) -> anyhow::Result<Vec<SessionSummary>> {
        let mut rows = storage
            .sessions_for_project(root, i64::MAX, SessionListScope::Tasks)
            .await?;
        rows.retain(|row| row.id != current);
        Ok(rows)
    }

    pub fn replace(&mut self, sessions: Vec<SessionSummary>) {
        self.archived_count = sessions
            .iter()
            .filter(|row| row.archived_at_ms.is_some())
            .count();
        self.sessions = sessions;
        self.filter();
    }

    /// Keep column widths stable while filtering or switching views.
    pub fn all_rows(&self) -> &[SessionSummary] {
        &self.sessions
    }

    pub fn counts(&self) -> (usize, usize) {
        (
            self.sessions.len() - self.archived_count,
            self.archived_count,
        )
    }

    pub fn editing(&self) -> bool {
        self.before_edit.is_some()
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &SessionSummary> {
        self.matches.iter().map(|&index| &self.sessions[index])
    }

    pub fn selected(&self) -> Option<&SessionSummary> {
        self.matches
            .get(self.cursor)
            .map(|&index| &self.sessions[index])
    }

    pub fn update(&mut self, action: BrowserAction) {
        use BrowserAction::*;
        self.notice.clear();
        match action {
            Move(delta) => {
                super::app::step_cursor(&mut self.cursor, delta, self.matches.len());
                return;
            }
            Edit => {
                self.before_edit = Some((self.query.clone(), self.cursor));
                self.query.edit(FilterEdit::End);
                return;
            }
            Apply => {
                self.before_edit = None;
                return;
            }
            Cancel => {
                if let Some((query, cursor)) = self.before_edit.take() {
                    self.query = query;
                    self.cursor = cursor;
                }
                self.filter();
                return;
            }
            SwitchView => {
                self.view = match self.view {
                    SessionView::Recent => SessionView::Archived,
                    SessionView::Archived => SessionView::Recent,
                };
            }
            Change(edit) => {
                if !self.editing() || !self.query.edit(edit) {
                    return;
                }
            }
        }
        self.cursor = 0;
        self.filter();
    }

    fn filter(&mut self) {
        let query = self.query.text.trim().to_lowercase();
        let archived = self.view == SessionView::Archived;
        self.matches.clear();
        self.matches
            .extend(self.sessions.iter().enumerate().filter_map(|(index, row)| {
                if row.archived_at_ms.is_some() != archived {
                    return None;
                }
                let matches = if let Some(id) = query.strip_prefix('#') {
                    id.is_empty() || row.id.to_string() == id
                } else {
                    query.is_empty()
                        || session_title(row).to_lowercase().contains(&query)
                        || row.model.to_lowercase().contains(&query)
                };
                matches.then_some(index)
            }));
        self.cursor = self.cursor.min(self.matches.len().saturating_sub(1));
    }
}

pub(crate) fn session_title(session: &SessionSummary) -> String {
    let summary = session.summary.trim();
    if summary.is_empty() {
        let name = session.name.trim();
        if name.is_empty() {
            format!("Untitled session #{}", session.id)
        } else {
            name.to_string()
        }
    } else {
        summary.to_string()
    }
}
