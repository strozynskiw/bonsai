//! State of the `/finish` form: choose files and commit them, then decide
//! whether the branch is pushed and a draft pull request opened.
//!
//! Input is applied here without side effects. Anything that touches Git or
//! GitHub comes back as a [`FinishEffect`] for the runtime to carry out, and
//! its result returns as a [`FinishUpdate`].

use std::collections::BTreeMap;

use crate::finish::{
    CommitReceipt, CommitRequest, Continuation, Destination, FinishFile, FinishPreview,
    FinishSource, PublishPreview, PublishReceipt, PublishRequest,
};
use crate::forge::checks::FailedCheck;
use crate::recovery::{Choice, Choices, ConflictSet, Settled};
use crate::storage::SessionId;
use crate::tui::filter::{Edit, Filter};

mod conflicts;
pub(crate) use conflicts::{ConflictDraft, ConflictRow};

/// Which branch gets the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveTo {
    New,
    /// The one this session committed to before.
    Session,
    /// The one checked out in the project.
    Current,
}

/// The commit form while the user decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitDraft {
    pub(crate) preview: FinishPreview,
    /// Files the user switched; the rest follow whose change they are.
    choices: BTreeMap<String, bool>,
    edited_message: bool,
    edited_branch: bool,
    pub(crate) cursor: usize,
    pub(crate) message: Filter,
    pub(crate) branch: Filter,
    pub(crate) save_to: SaveTo,
    pub(crate) editing: Option<FinishField>,
}

/// The destination while the user decides whether anything is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublishDraft {
    pub(crate) preview: PublishPreview,
    /// Allow all 256 title characters even at four UTF-8 bytes apiece.
    pub(crate) title: Filter<{ 256 * 4 }>,
    pub(crate) editing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FinishStep {
    /// Reading Git or GitHub before there is anything to show.
    Loading(&'static str),
    Commit(Box<CommitDraft>),
    Conflicts(Box<ConflictDraft>),
    Publish(Box<PublishDraft>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishForm {
    /// Results of an older form are ignored.
    pub(crate) request_id: u64,
    /// Only a live form owns the watch. Its worker keeps a weak reference.
    pub(crate) lifetime: std::sync::Arc<()>,
    pub(crate) step: FinishStep,
    /// What is running now. The form is locked until it is done.
    pub(crate) busy: Option<&'static str>,
    pub(crate) error: Option<String>,
    /// The last result of the project's checks.
    pub(crate) checks: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishField {
    Message,
    Branch,
}

/// One keypress in the form.
#[derive(Debug, Clone)]
pub enum FinishInput {
    Move(i16),
    Toggle,
    /// Commit, and with `true` ask about a pull request next.
    Commit(bool),
    Edit(FinishField),
    SwitchBranch,
    /// Look at what conflicts with the project.
    Resolve,
    /// Decide the selected conflict.
    Keep(Side),
    /// Apply the choices made about conflicts.
    Apply,
    /// Apply them and leave the rest to the agent.
    AskAgent,
    /// Yes to pushing exactly what is on screen.
    Publish,
    /// Ask the agent to repair the check that failed on the pull request.
    Repair,
    /// Wait for one repair on the open pull request.
    Watch,
    Text(TextInput),
    EndEdit,
}

/// What to keep of a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Project,
    Agent,
    Both,
    /// Both stay in the file, for the user's own editor.
    Markers,
}

/// Wraps the crate-private filter edit for the public action enum.
#[derive(Debug, Clone)]
pub struct TextInput(pub(crate) Edit);

/// Work for the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FinishEffect {
    Commit {
        request: CommitRequest,
        then_publish: bool,
    },
    Publish(PublishRequest),
    ReadConflicts,
    SettleConflicts {
        revision: String,
        choices: Choices,
        /// Send the agent whatever is still open.
        ask: bool,
    },
    /// Repair a failed check now, or watch for feedback on this revision.
    ReadFeedback {
        url: String,
        branch: String,
        watch_commit: Option<String>,
    },
}

/// A finished piece of background work.
#[derive(Debug, Clone)]
pub enum FinishUpdate {
    Files(Box<Result<FinishFiles, String>>),
    Committed {
        result: Result<CommitDone, String>,
        then_publish: bool,
    },
    Destination(Box<Result<PublishTarget, String>>),
    Published(Result<PublishDone, String>),
    FailedCheck(Box<Result<CheckToRepair, String>>),
    Conflicts(Box<Result<ConflictsFound, String>>),
    Settled(Result<ConflictsSettled, String>),
}

/// Wrappers keep the crate-private Git types out of the public event enum.
#[derive(Debug, Clone)]
pub struct FinishFiles {
    pub(crate) preview: FinishPreview,
    /// The project's check coverage, or the combined checkout's own results.
    pub(crate) checks: String,
    /// The branch this session committed to before, or was asked to repair.
    pub(crate) session_branch: Option<String>,
}
#[derive(Debug, Clone)]
pub struct ConflictsFound(pub(crate) ConflictSet);
#[derive(Debug, Clone)]
pub struct ConflictsSettled {
    pub(crate) settled: Settled,
    /// The request goes to the agent now.
    pub(crate) ask: bool,
}
#[derive(Debug, Clone)]
pub struct CommitDone(pub(crate) CommitReceipt);
#[derive(Debug, Clone)]
pub struct PublishTarget(pub(crate) PublishPreview);
#[derive(Debug, Clone)]
pub struct PublishDone(pub(crate) PublishReceipt);
#[derive(Debug, Clone)]
pub struct CheckToRepair {
    pub(crate) check: FailedCheck,
    pub(crate) paths: Vec<String>,
    /// The branch it ran on.
    pub(crate) branch: String,
}

/// A repair a session was asked for and has not committed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repair {
    pub(crate) session: SessionId,
    pub(crate) branch: String,
    /// Held until this repair is committed. A continuation inherits the scope.
    pub(crate) paths: std::sync::Arc<Vec<String>>,
    /// What the commit is called.
    pub(crate) title: String,
}

fn text<const BYTES: usize>(value: &str) -> Filter<BYTES> {
    let mut field = Filter::default();
    field.insert(value);
    field
}

impl CommitDraft {
    /// More work goes where the session's last commit went.
    pub(crate) fn new(preview: FinishPreview, session_branch: Option<&str>) -> Self {
        let save_to = if preview.continues.is_some() {
            SaveTo::Session
        } else if session_branch.is_some() && session_branch == preview.branch.as_deref() {
            SaveTo::Current
        } else {
            SaveTo::New
        };
        Self {
            message: text(&preview.message),
            branch: text(&preview.suggested_branch),
            preview,
            choices: BTreeMap::new(),
            edited_message: false,
            edited_branch: false,
            cursor: 0,
            save_to,
            editing: None,
        }
    }

    /// Shows a newer list and keeps what the user already decided.
    fn refresh(&mut self, preview: FinishPreview) {
        self.cursor = self.cursor.min(preview.files.len().saturating_sub(1));
        self.preview = preview;
        self.suggest();
        if !self.can_save_to(self.save_to) {
            self.save_to = SaveTo::New;
        }
    }

    /// Only fields the user left alone follow a new file selection.
    fn suggest(&mut self) {
        let preview = &self.preview;
        let alternative = preview.alternatives.as_ref().and_then(|options| {
            if preview
                .files
                .iter()
                .all(|file| self.includes(file) == file.owned)
            {
                return None;
            }
            let mut selected = preview
                .files
                .iter()
                .zip(&options.files)
                .filter_map(|(file, subject)| self.includes(file).then_some(subject));
            let first = selected.next()?;
            Some(if selected.all(|other| other == first) {
                first
            } else {
                &options.mixed
            })
        });
        if !self.edited_message {
            self.message = text(alternative.map_or(&preview.message, |draft| &draft.message));
        }
        if !self.edited_branch {
            self.branch = text(
                alternative.map_or(&preview.suggested_branch, |draft| &draft.suggested_branch),
            );
        }
    }

    fn can_save_to(&self, target: SaveTo) -> bool {
        match target {
            SaveTo::New => true,
            SaveTo::Session => self.preview.continues.is_some(),
            SaveTo::Current => self.preview.branch.is_some(),
        }
    }

    fn switch_branch(&mut self) {
        let next = |target| match target {
            SaveTo::New => SaveTo::Current,
            SaveTo::Current => SaveTo::Session,
            SaveTo::Session => SaveTo::New,
        };
        self.save_to = next(self.save_to);
        while !self.can_save_to(self.save_to) {
            self.save_to = next(self.save_to);
        }
    }

    /// The session's own branch, when that is where the commit goes.
    pub(crate) fn continues(&self) -> Option<&Continuation> {
        self.preview
            .continues
            .as_ref()
            .filter(|_| self.save_to == SaveTo::Session)
    }

    /// Why the chosen branch cannot take the change.
    pub(crate) fn blocked(&self) -> Option<&str> {
        match self.continues() {
            Some(branch) => branch.blocked.as_deref(),
            None => self.preview.blocked.as_deref(),
        }
    }

    /// The chosen branch can take the change once conflicts are settled.
    pub(crate) fn resolvable(&self) -> bool {
        self.blocked().is_some() && !self.preview.conflicts.is_empty()
    }

    /// A worktree is committed whole, so its files cannot be left out.
    pub(crate) fn picks_files(&self) -> bool {
        self.preview.source == FinishSource::Checkout
    }

    pub(crate) fn includes(&self, file: &FinishFile) -> bool {
        !self.picks_files() || self.choices.get(&file.path).copied().unwrap_or(file.owned)
    }

    pub(crate) fn included(&self) -> impl Iterator<Item = &FinishFile> {
        self.preview.files.iter().filter(|file| self.includes(file))
    }

    /// Why it cannot be committed as it is.
    pub(crate) fn problem(&self) -> Option<&str> {
        if let Some(reason) = self.blocked() {
            return Some(reason);
        }
        if self.included().next().is_none() {
            return Some("Choose at least one file.");
        }
        if self.message.text.trim().is_empty() {
            return Some("Write a commit message.");
        }
        if self.save_to == SaveTo::New && self.branch.text.trim().is_empty() {
            return Some("Name the new branch.");
        }
        None
    }

    fn request(&self) -> CommitRequest {
        let (revision, destination) = match (self.save_to, self.continues()) {
            (_, Some(session)) => (
                &session.revision,
                Destination::Existing(session.branch.clone()),
            ),
            (SaveTo::Current, _) => (&self.preview.revision, Destination::Current),
            _ => (
                &self.preview.revision,
                Destination::New(self.branch.text.trim().to_string()),
            ),
        };
        CommitRequest {
            revision: revision.clone(),
            files: self.included().map(|file| file.path.clone()).collect(),
            message: self.message.text.trim().to_string(),
            destination,
        }
    }
}

/// Keep terminal controls out of the preview and expand tabs consistently.
pub(crate) fn terminal_text(value: &str) -> String {
    crate::util::ansi::strip_terminal_controls(value).replace('\t', "    ")
}

impl PublishDraft {
    pub(crate) fn new(preview: PublishPreview) -> Self {
        Self {
            // A filter stops at the first control character. Preserve the
            // printable part of the subject on both sides of any escapes.
            title: text(&terminal_text(&preview.title)),
            preview,
            editing: false,
        }
    }

    pub(crate) fn outgoing_title(&self) -> &str {
        self.title.text.trim()
    }

    pub(crate) fn problem(&self) -> Option<&str> {
        match &self.preview.blocked {
            Some(reason) => Some(reason),
            None if self.outgoing_title().is_empty() => Some("Write a title."),
            None => None,
        }
    }

    /// The open pull request's address when one of its checks failed.
    pub(crate) fn repairable(&self) -> Option<&str> {
        let open = self.preview.pull_request.as_ref()?;
        (open.checks.failed > 0 && !self.editing).then_some(&open.url)
    }

    fn request(&self) -> PublishRequest {
        PublishRequest {
            revision: self.preview.revision.clone(),
            branch: self.preview.branch.clone(),
            title: self.outgoing_title().to_string(),
            body: self.preview.body.clone(),
        }
    }
}

impl FinishForm {
    pub(crate) fn loading(request_id: u64, what: &'static str) -> Self {
        Self {
            request_id,
            lifetime: std::sync::Arc::new(()),
            step: FinishStep::Loading(what),
            busy: None,
            error: None,
            checks: String::new(),
        }
    }

    /// Whether typed characters belong to a field instead of shortcuts.
    pub(crate) fn editing(&self) -> bool {
        self.busy.is_none()
            && match &self.step {
                FinishStep::Loading(_) | FinishStep::Conflicts(_) => false,
                FinishStep::Commit(draft) => draft.editing.is_some(),
                FinishStep::Publish(draft) => draft.editing,
            }
    }

    /// Navigation scrolls the preview only while the user is reviewing it.
    pub(crate) fn reviewing_push(&self) -> bool {
        self.busy.is_none() && matches!(&self.step, FinishStep::Publish(draft) if !draft.editing)
    }

    /// Applies one input. Work it asks for is returned, and the form is then
    /// locked until [`Self::update`] brings the result.
    pub(crate) fn input(&mut self, input: FinishInput) -> Option<FinishEffect> {
        if self.busy.is_some() {
            return None;
        }
        match &mut self.step {
            FinishStep::Loading(_) => None,
            FinishStep::Commit(draft) if matches!(input, FinishInput::Resolve) => {
                if !draft.resolvable() {
                    return None;
                }
                self.busy = Some("Reading both versions…");
                self.error = None;
                Some(FinishEffect::ReadConflicts)
            }
            FinishStep::Conflicts(draft) => {
                let effect = conflict_input(draft, input)?;
                self.busy = Some("Bringing the project's changes into this session's files…");
                self.error = None;
                Some(effect)
            }
            FinishStep::Commit(draft) => {
                let effect = commit_input(draft, input)?;
                self.busy = Some("Committing… Commit hooks may take a while.");
                self.error = None;
                Some(effect)
            }
            FinishStep::Publish(draft) if matches!(input, FinishInput::Watch) => {
                if draft.editing || draft.problem().is_some() {
                    return None;
                }
                let effect = FinishEffect::ReadFeedback {
                    url: draft.preview.pull_request.as_ref()?.url.clone(),
                    branch: draft.preview.branch.clone(),
                    watch_commit: Some(draft.preview.commit.clone()),
                };
                self.error = None;
                self.step = FinishStep::Loading("Watching PR · one fix · 10 min limit");
                Some(effect)
            }
            FinishStep::Publish(draft) if matches!(input, FinishInput::Repair) => {
                let effect = FinishEffect::ReadFeedback {
                    watch_commit: None,
                    url: draft.repairable()?.to_string(),
                    branch: draft.preview.branch.clone(),
                };
                self.error = None;
                // Nothing is changed by reading, so this can be closed.
                self.step = FinishStep::Loading("Reading the failed check…");
                Some(effect)
            }
            FinishStep::Publish(draft) => {
                let effect = publish_input(draft, input)?;
                self.busy = Some("Pushing…");
                self.error = None;
                Some(effect)
            }
        }
    }

    /// Goes back from the conflicts to the commit form behind them.
    fn leave_conflicts(&mut self) {
        if let FinishStep::Conflicts(draft) = &self.step {
            self.step = FinishStep::Commit(draft.commit.clone());
        }
    }

    /// Shows a result. Returns false when the form has nothing left to do.
    pub(crate) fn update(&mut self, update: FinishUpdate) -> bool {
        match update {
            FinishUpdate::Files(result) => {
                self.busy = None;
                match *result {
                    Ok(FinishFiles {
                        preview,
                        checks,
                        session_branch,
                    }) => {
                        self.checks = checks;
                        self.leave_conflicts();
                        match &mut self.step {
                            FinishStep::Commit(draft) => draft.refresh(preview),
                            _ => {
                                self.step = FinishStep::Commit(Box::new(CommitDraft::new(
                                    preview,
                                    session_branch.as_deref(),
                                )));
                            }
                        }
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            FinishUpdate::Committed {
                result: Ok(_),
                then_publish,
            } => {
                self.busy = None;
                self.step = FinishStep::Loading("Checking where to push…");
                return then_publish;
            }
            FinishUpdate::Destination(result) => {
                self.busy = None;
                match *result {
                    Ok(PublishTarget(preview)) => {
                        self.step = FinishStep::Publish(Box::new(PublishDraft::new(preview)));
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            FinishUpdate::Conflicts(result) => {
                self.busy = None;
                match *result {
                    Ok(ConflictsFound(set)) => {
                        self.leave_conflicts();
                        if let FinishStep::Commit(draft) = &self.step {
                            let draft = ConflictDraft::new(draft.clone(), set);
                            self.step = FinishStep::Conflicts(Box::new(draft));
                        }
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            FinishUpdate::Settled(Ok(done)) => {
                // Until the files come, what the form shows is out of date.
                self.busy = Some("Checking the files…");
                self.leave_conflicts();
                return !done.ask;
            }
            FinishUpdate::Settled(Err(error)) => {
                self.busy = None;
                self.error = Some(error);
            }
            FinishUpdate::FailedCheck(result) => match *result {
                Ok(_) => return false,
                Err(error) => self.error = Some(error),
            },
            FinishUpdate::Published(Ok(_)) => return false,
            FinishUpdate::Committed {
                result: Err(error), ..
            }
            | FinishUpdate::Published(Err(error)) => {
                self.busy = None;
                self.error = Some(error);
            }
        }
        true
    }
}

fn commit_input(draft: &mut CommitDraft, input: FinishInput) -> Option<FinishEffect> {
    match input {
        FinishInput::Move(delta) => {
            draft.cursor = draft
                .cursor
                .saturating_add_signed(isize::from(delta))
                .min(draft.preview.files.len().saturating_sub(1));
        }
        FinishInput::Toggle if draft.picks_files() => {
            if let Some(file) = draft.preview.files.get(draft.cursor) {
                let included = draft.includes(file);
                draft.choices.insert(file.path.clone(), !included);
                draft.suggest();
            }
        }
        FinishInput::Edit(field) => {
            if field == FinishField::Branch {
                draft.save_to = SaveTo::New;
            }
            draft.editing = Some(field);
        }
        FinishInput::SwitchBranch => draft.switch_branch(),
        FinishInput::Text(TextInput(edit)) => match draft.editing {
            Some(FinishField::Message) => {
                draft.edited_message |= draft.message.edit(edit);
            }
            Some(FinishField::Branch) => {
                draft.edited_branch |= draft.branch.edit(edit);
            }
            None => {}
        },
        FinishInput::EndEdit => draft.editing = None,
        FinishInput::Commit(then_publish)
            if draft.editing.is_none() && draft.problem().is_none() =>
        {
            return Some(FinishEffect::Commit {
                request: draft.request(),
                then_publish,
            });
        }
        FinishInput::Commit(_)
        | FinishInput::Publish
        | FinishInput::Repair
        | FinishInput::Watch
        | FinishInput::Resolve
        | FinishInput::Keep(_)
        | FinishInput::Apply
        | FinishInput::AskAgent
        | FinishInput::Toggle => {}
    }
    None
}

fn conflict_input(draft: &mut ConflictDraft, input: FinishInput) -> Option<FinishEffect> {
    let ask = match input {
        FinishInput::Move(delta) => {
            draft.move_by(delta);
            return None;
        }
        FinishInput::Keep(side) => {
            draft.choose(match side {
                Side::Project => Choice::Project,
                Side::Agent => Choice::Agent,
                Side::Both => Choice::Both,
                // Nobody goes on in a combined result.
                Side::Markers if !draft.agent_here() => return None,
                Side::Markers => Choice::Open,
            });
            return None;
        }
        FinishInput::Apply if draft.decided() == draft.total() => false,
        FinishInput::AskAgent if draft.agent_here() && draft.decided() < draft.total() => true,
        _ => return None,
    };
    let (revision, choices) = draft.request();
    Some(FinishEffect::SettleConflicts {
        revision,
        choices,
        ask,
    })
}

fn publish_input(draft: &mut PublishDraft, input: FinishInput) -> Option<FinishEffect> {
    match input {
        FinishInput::Edit(_) if draft.preview.pull_request.is_none() => draft.editing = true,
        FinishInput::Text(TextInput(edit)) if draft.editing => {
            draft.title.edit(edit);
        }
        FinishInput::EndEdit => draft.editing = false,
        FinishInput::Publish if !draft.editing && draft.problem().is_none() => {
            return Some(FinishEffect::Publish(draft.request()));
        }
        _ => {}
    }
    None
}

/// The transcript line for a commit.
pub(crate) fn commit_text(receipt: &CommitReceipt) -> String {
    format!(
        "Committed {} file{} to {} · {}",
        receipt.files,
        if receipt.files == 1 { "" } else { "s" },
        receipt.branch,
        &receipt.commit[..receipt.commit.len().min(8)]
    )
}

/// The transcript line for settled conflicts, except when the agent goes on.
pub(crate) fn settled_text(done: &ConflictsSettled) -> Option<String> {
    let open = &done.settled.open;
    if done.ask && !open.is_empty() {
        return None;
    }
    Some(if open.is_empty() {
        "The project's changes came in without conflicts.".into()
    } else {
        format!(
            "The project's changes are in this session's files. Still open: {}. Edit there, then use /finish again.",
            open.join(", ")
        )
    })
}

/// The transcript line for a push.
pub(crate) fn publish_text(receipt: &PublishReceipt) -> String {
    let mut text = if receipt.created {
        format!(
            "Pushed {} and opened a draft pull request: {}",
            receipt.branch, receipt.url
        )
    } else {
        format!(
            "Pushed {} to its open pull request: {}",
            receipt.branch, receipt.url
        )
    };
    if !receipt.linked {
        text.push_str("\nBonsai could not save the link in this session. Keep the URL. No further push is needed.");
    }
    text
}

#[cfg(test)]
pub(crate) mod tests;
