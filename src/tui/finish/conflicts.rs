//! The conflicts step of the `/finish` form: one choice per conflict between
//! this session's worktree and the project.

use super::CommitDraft;
use crate::recovery::{Choice, Choices, Conflict, ConflictBody, ConflictSet, Part};

/// The choices while the user makes them. Nothing changes until they apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConflictDraft {
    /// The commit form to go back to, with what was typed there.
    pub(super) commit: Box<CommitDraft>,
    set: ConflictSet,
    /// One per conflict, in the order of [`Self::rows`].
    choices: Vec<Option<Choice>>,
    pub(crate) cursor: usize,
}

/// One conflict to decide.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConflictRow<'a> {
    pub(crate) file: &'a Conflict,
    /// The lines in question, or None when the whole file is.
    pub(crate) lines: Option<&'a Part>,
    /// Which of the file's conflicts this is, from zero.
    pub(crate) index: usize,
    pub(crate) choice: Option<&'a Choice>,
}

impl ConflictDraft {
    pub(super) fn new(commit: Box<CommitDraft>, set: ConflictSet) -> Self {
        let count = set.conflicts.iter().map(Conflict::choices).sum();
        Self {
            commit,
            set,
            choices: vec![None; count],
            cursor: 0,
        }
    }

    /// Whether an agent can go on with what is left open.
    pub(crate) fn agent_here(&self) -> bool {
        self.set.agent_here
    }

    pub(crate) fn rows(&self) -> Vec<ConflictRow<'_>> {
        let mut choices = self.choices.iter();
        let mut rows = Vec::with_capacity(self.choices.len());
        for file in &self.set.conflicts {
            let mut push = |index, lines| {
                rows.push(ConflictRow {
                    file,
                    lines,
                    index,
                    choice: choices.next().and_then(Option::as_ref),
                });
            };
            match &file.body {
                ConflictBody::Lines(parts) => parts
                    .iter()
                    .filter(|part| matches!(part, Part::Both { .. }))
                    .enumerate()
                    .for_each(|(index, part)| push(index, Some(part))),
                ConflictBody::Versions { .. } => push(0, None),
            }
        }
        rows
    }

    pub(crate) fn decided(&self) -> usize {
        self.choices.iter().flatten().count()
    }

    pub(crate) fn total(&self) -> usize {
        self.choices.len()
    }

    pub(super) fn move_by(&mut self, delta: i16) {
        self.cursor = self
            .cursor
            .saturating_add_signed(isize::from(delta))
            .min(self.total().saturating_sub(1));
    }

    /// Decides the selected conflict and goes on to the next open one.
    pub(super) fn choose(&mut self, choice: Choice) {
        let whole = self
            .rows()
            .get(self.cursor)
            .is_some_and(|row| row.lines.is_none());
        if whole && !matches!(choice, Choice::Project | Choice::Agent) {
            return;
        }
        if let Some(slot) = self.choices.get_mut(self.cursor) {
            *slot = Some(choice);
        }
        let after = self.cursor + 1..self.total();
        if let Some(next) = after
            .chain(0..self.cursor)
            .find(|&index| self.choices[index].is_none())
        {
            self.cursor = next;
        }
    }

    /// What was compared, and the choices as they are applied.
    pub(super) fn request(&self) -> (String, Choices) {
        let mut choices = Choices::new();
        for row in self.rows() {
            choices
                .entry(row.file.path.clone())
                .or_default()
                .push(row.choice.cloned().unwrap_or(Choice::Open));
        }
        (self.set.revision.clone(), choices)
    }
}
