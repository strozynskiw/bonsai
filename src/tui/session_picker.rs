//! Current-project session browser. Rendering and actions share the same row indices.

use super::filter::{Edit as FilterEdit, Filter};
use crate::storage::{SessionId, SessionListScope, SessionSummary, Storage};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryProject {
    pub label: String,
    pub entries: Vec<crate::storage::HistoryEntry>,
}

/// Group once on load, preserving most recent activity order. Show only as
/// many parent directories as needed to distinguish equal project names.
pub(crate) fn history_projects(rows: Vec<crate::storage::HistoryEntry>) -> Vec<HistoryProject> {
    let mut groups = Vec::<Vec<crate::storage::HistoryEntry>>::new();
    let mut indexes = HashMap::new();
    for row in rows {
        let index = indexes.entry(row.project).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[*index].push(row);
    }
    let labels = project_labels(groups.iter().map(|group| group[0].path.as_str()));
    groups
        .into_iter()
        .zip(labels)
        .map(|(entries, label)| HistoryProject { label, entries })
        .collect()
}

fn project_labels<'a>(paths: impl Iterator<Item = &'a str> + Clone) -> Vec<String> {
    // All suffixes borrow the stored path. Count only once per project,
    // regardless of the number of sessions it contains.
    let suffixes = |path: &'a str| {
        path.rmatch_indices(std::path::is_separator)
            .map(move |(i, _)| &path[i + 1..])
            .filter(|name| !name.is_empty())
    };
    let mut counts = HashMap::new();
    for suffix in paths.clone().flat_map(suffixes) {
        *counts.entry(suffix).or_insert(0usize) += 1;
    }
    paths
        .map(|path| {
            suffixes(path)
                .find(|suffix| counts[suffix] == 1)
                .unwrap_or(path)
                .to_owned()
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionPosition {
    view: SessionView,
    query: Filter,
    cursor: usize,
    selected: Option<SessionId>,
}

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

    pub fn position(&self) -> SessionPosition {
        SessionPosition {
            view: self.view,
            query: self.query.clone(),
            cursor: self.cursor,
            selected: self.selected().map(|row| row.id),
        }
    }

    /// The history browser can delete rows and other sessions can move.
    /// Restore by ID when possible, otherwise clamp the old position.
    pub fn restore(rows: Vec<SessionSummary>, position: SessionPosition) -> Self {
        let mut picker = Self {
            view: position.view,
            query: position.query,
            cursor: position.cursor,
            ..Default::default()
        };
        picker.replace(rows);
        if let Some(id) = position.selected
            && let Some(index) = picker
                .matches
                .iter()
                .position(|&i| picker.sessions[i].id == id)
        {
            picker.cursor = index;
        }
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
    if let Some(parent) = session.forked_from {
        // A fork has no title of its own until its first prompt.
        return if summary.is_empty() {
            format!("Fork of #{parent}")
        } else {
            format!("{summary} · fork of #{parent}")
        };
    }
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
