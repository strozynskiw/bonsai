//! Git and GitHub work behind the `/finish` form.

use super::*;
use crate::finish::{FinishError, Publisher};
use crate::forge::checks::FailedCheck;
use crate::recovery::{RecoveryWorkspace, Waiting, WorktreeAfter};
use crate::storage::SessionId;
use crate::tui::event::{EffectAction, ModalAction, ModalEvent, PickerModal};
use crate::tui::finish::{
    CheckToRepair, CommitDone, ConflictsFound, ConflictsSettled, FinishEffect, FinishFiles,
    FinishForm, FinishInput, FinishUpdate, PublishDone, PublishTarget, Repair,
};
use crate::tui::transcript::TranscriptItem;

/// What the background work needs, detached from the event loop.
#[derive(Clone)]
struct Work {
    storage: Storage,
    verification: crate::config::VerificationConfig,
    /// Where this session's files are: the checkout or its own copy.
    root: std::path::PathBuf,
    /// The project the session belongs to.
    project: std::path::PathBuf,
    session: SessionId,
    repair: Option<Repair>,
    request_id: u64,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
}

impl Work {
    fn send(&self, update: FinishUpdate) {
        let _ = self.sender.send(RuntimeEvent::Modal(ModalEvent::Finish {
            request_id: self.request_id,
            update,
        }));
    }

    async fn waiting(&self) -> anyhow::Result<Option<Waiting>> {
        RecoveryWorkspace::waiting(&self.storage, &self.project, self.session).await
    }

    async fn files(&self, live: crate::finish::SessionChanges) -> anyhow::Result<FinishFiles> {
        let waiting = self.waiting().await?;
        let mut changes = if matches!(waiting, Some(Waiting::Combined(_))) {
            // Parent-session edits do not describe the combined checkout.
            crate::finish::SessionChanges::default()
        } else {
            self.storage.session_changes(self.session, live).await?
        };
        changes.repair = self.repair.as_ref().map(|repair| repair.title.clone());
        let checks = if let Some(Waiting::Combined(point)) = &waiting {
            let checkout = self.storage.subagent_checkout(&point.id).await?;
            let checks = checkout.map(|checkout| checkout.checks).unwrap_or_default();
            crate::tui::app::combined_checks_label(&checks).to_owned()
        } else {
            let runs = self.storage.load_verification_runs(self.session).await?;
            crate::finish::checks_label(&self.root, &self.verification, &runs).await
        };
        let session_branch = match &self.repair {
            Some(repair) => Some(repair.branch.clone()),
            None => self
                .storage
                .session_branch(self.session)
                .await?
                .map(|saved| saved.branch),
        };
        let preview = if let Some(waiting) = &waiting {
            crate::recovery::preview_worktree(
                &self.storage,
                &waiting.point().id,
                changes,
                session_branch.as_deref(),
            )
            .await?
        } else {
            crate::finish::preview(self.storage.home_dir(), &self.root, changes).await?
        };
        Ok(FinishFiles {
            preview,
            checks,
            session_branch,
        })
    }

    async fn commit(
        &self,
        request: &crate::finish::CommitRequest,
    ) -> Result<crate::finish::CommitReceipt, FinishError> {
        let receipt = match self.waiting().await? {
            Some(waiting) => {
                let after = match &waiting {
                    Waiting::Session(_) => WorktreeAfter::KeepWorking,
                    Waiting::Combined(_) => WorktreeAfter::Remove,
                };
                crate::recovery::commit_worktree(&self.storage, &waiting.point().id, request, after)
                    .await?
            }
            None => crate::finish::commit(self.storage.home_dir(), &self.root, request).await?,
        };
        // The commit is real even if the shortcut to its preview cannot be saved.
        if let Err(error) = self.storage.record_finish(self.session, &receipt).await {
            tracing::warn!(error = %format!("{error:#}"), "commit not linked to its session");
        }
        Ok(receipt)
    }

    /// Never mix a repair with local changes, including changes made while
    /// the watch was waiting for a review.
    async fn ensure_checkout(&self, commit: &str) -> anyhow::Result<()> {
        // The baseline of a session worktree sits on top of the pushed commit.
        let start = match self.waiting().await? {
            Some(Waiting::Session(_)) => "HEAD^",
            Some(Waiting::Combined(_)) | None => "HEAD",
        };
        let here = crate::util::git::optional_git_stdout(
            &self.root,
            &["rev-parse", "--verify", "--quiet", start],
        )
        .await?;
        anyhow::ensure!(
            here.as_deref() == Some(commit),
            "This pull request is on another commit. Push or check out that revision first."
        );
        let changes = crate::util::git::run_git_stdout(
            &self.root,
            &["status", "--porcelain", "--untracked-files=normal"],
        )
        .await?;
        anyhow::ensure!(
            changes.is_empty(),
            "Save your changes before starting a repair."
        );
        Ok(())
    }

    async fn watch(
        &self,
        url: &str,
        commit: &str,
        form: &std::sync::Weak<()>,
    ) -> anyhow::Result<crate::forge::watch::Candidate> {
        use std::time::Duration;
        self.ensure_checkout(commit).await?;
        let gh = crate::util::gh::Gh::new(&self.root);
        // No service in the background. Only an open /pr form may check
        // again, at most once per minute and never after ten minutes.
        let timeout = tokio::time::timeout(Duration::from_secs(600), async {
            loop {
                anyhow::ensure!(form.strong_count() > 0, "Watch stopped.");
                if let Some(found) = crate::forge::watch::read(&gh, url, commit).await? {
                    return Ok(found);
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        })
        .await;
        timeout.unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "No repair started in ten minutes. Press Esc to return."
            ))
        })
    }

    async fn failed_check(&self, url: &str) -> anyhow::Result<crate::forge::watch::Candidate> {
        let gh = crate::util::gh::Gh::new(&self.root);
        let check = FailedCheck::read(&gh, url).await?;
        let paths = crate::forge::watch::current(&gh, url, &check).await?;
        Ok(crate::forge::watch::Candidate {
            cause: check.cause(),
            check,
            paths,
        })
    }

    async fn repair_request(
        &self,
        branch: String,
        found: crate::forge::watch::Candidate,
        form: &std::sync::Weak<()>,
    ) -> anyhow::Result<CheckToRepair> {
        let crate::forge::watch::Candidate {
            check,
            paths,
            cause,
        } = found;
        self.ensure_checkout(&check.commit).await?;
        anyhow::ensure!(form.strong_count() > 0, "Repair cancelled.");
        self.storage
            .claim_repair(
                self.session,
                &check.pull_request.url(),
                &check.commit,
                &cause,
                crate::util::time::now_ms(),
            )
            .await?;
        Ok(CheckToRepair {
            check,
            branch,
            paths,
        })
    }

    /// What conflicts with the project, or None when nothing does and the
    /// project's changes simply came in.
    async fn conflicts(&self) -> anyhow::Result<Option<crate::recovery::ConflictSet>> {
        let waiting = self.waiting().await?;
        let waiting =
            waiting.ok_or_else(|| anyhow::anyhow!("This session works in the project."))?;
        let set = crate::recovery::conflicts(&self.storage, &waiting.point().id).await?;
        if !set.conflicts.is_empty() {
            return Ok(Some(set));
        }
        self.settle(&set.revision, &Default::default()).await?;
        Ok(None)
    }

    async fn settle(
        &self,
        revision: &str,
        choices: &crate::recovery::Choices,
    ) -> Result<crate::recovery::Settled, FinishError> {
        let waiting = self.waiting().await?;
        let waiting = waiting
            .ok_or_else(|| FinishError::Invalid("This session works in the project.".into()))?;
        crate::recovery::settle_conflicts(&self.storage, &waiting.point().id, revision, choices)
            .await
    }

    async fn destination(&self, expected: Option<&crate::finish::CommitReceipt>) {
        let result = async {
            let publisher = Publisher::new(&self.root);
            if expected.is_some() || self.storage.session_branch(self.session).await?.is_some() {
                return Ok(publisher
                    .session_preview(&self.storage, self.session, expected)
                    .await?);
            }
            // A manual /pr may review an existing branch. It has no recorded
            // commit from this session, so do not claim its checks or issue.
            let branch = crate::util::git::optional_git_stdout(
                &self.root,
                &["symbolic-ref", "--short", "-q", "HEAD"],
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("Commit this work first with /finish."))?;
            Ok(publisher.preview(&branch).await?)
        }
        .await
        .map(PublishTarget)
        .map_err(|error: anyhow::Error| reason(&error));
        self.send(FinishUpdate::Destination(Box::new(result)));
    }
}

/// An error as it may be shown.
fn reason(error: &anyhow::Error) -> String {
    crate::redact::redact(&format!("{error:#}")).into_owned()
}

fn work(
    app: &AppState,
    deps: &RuntimeActionDeps,
    session: SessionId,
    request_id: u64,
    verification: &crate::config::VerificationConfig,
) -> Work {
    Work {
        verification: verification.clone(),
        repair: app
            .repair
            .clone()
            .filter(|repair| repair.session == session),
        storage: deps.storage.clone(),
        root: deps.project_root.clone(),
        project: deps.session_project_root.clone(),
        session,
        request_id,
        sender: deps.runtime_sender.clone(),
    }
}

/// Even a preview can run Git filters or contact the forge. Check the
/// active runtime, not just a stored decision or UI mirror.
fn open(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    session: SessionId,
    what: &'static str,
) -> Option<Work> {
    let request_id = app.next_local_model_wizard_request_id();
    let mut form = FinishForm::loading(request_id, what);
    let preview = match deps.agent.try_lock() {
        Ok(agent) if agent.workspace_trust() == crate::workspace_trust::WorkspaceTrust::Trusted => {
            Some(work(
                app,
                deps,
                session,
                request_id,
                agent.verification_config(),
            ))
        }
        Ok(_) => {
            let message = if app.notices.project_reload_pending {
                format!(
                    "Workspace trusted. To reload project settings, quit and run bonsai -c {session}."
                )
            } else {
                format!(
                    "Restricted workspace. To enable project settings, quit, run bonsai trust here, then bonsai -c {session}."
                )
            };
            refuse(&mut form, &message);
            None
        }
        Err(_) => {
            refuse(&mut form, "Wait for the agent to finish.");
            None
        }
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        PickerModal::Finish(Box::new(form)),
    ))));
    preview
}

/// Paths this session changed that may not be saved yet.
fn unsaved_changes(app: &AppState) -> crate::finish::SessionChanges {
    let items: Vec<_> = app
        .transcript
        .iter()
        .filter(|item| {
            matches!(
                item,
                TranscriptItem::UserMessage { .. }
                    | TranscriptItem::UserImageMessage { .. }
                    | TranscriptItem::ReviewMessage { .. }
                    | TranscriptItem::QueuedUserMessage { .. }
                    | TranscriptItem::FollowUpMessage(_)
                    | TranscriptItem::PeerMessage { .. }
                    | TranscriptItem::Error { .. }
                    | TranscriptItem::ToolActivity(_)
                    | TranscriptItem::ExecutionGroup(_)
                    | TranscriptItem::CompletionReport(_)
            )
        })
        .map(crate::protocol::TranscriptItem::from)
        .collect();
    let mut changes = crate::finish::SessionChanges::default();
    changes.observe(&items);
    changes
}

/// `/finish`: opens the form and lists what can be committed.
pub(in crate::tui) fn open_finish(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    session: SessionId,
) {
    let Some(work) = open(app, deps, session, "Checking for uncommitted files…") else {
        return;
    };
    let live = unsaved_changes(app);
    spawn_panicked(async move {
        let result = work.files(live).await;
        work.send(FinishUpdate::Files(Box::new(
            result.map_err(|error| reason(&error)),
        )));
    });
}

/// `/pr`: shows where the session's branch would be pushed.
pub(in crate::tui) fn open_publish(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    session: SessionId,
) {
    let Some(work) = open(app, deps, session, "Checking where to push…") else {
        return;
    };
    spawn_panicked(async move { work.destination(None).await });
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let AppAction::Effect(EffectAction::Finish(input)) = action else {
        return ControlFlow::Continue(action);
    };
    let session = *context.state.current_session_id;
    apply(context.app, &context.deps, session, input).await;
    ControlFlow::Break(())
}

async fn apply(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    session: SessionId,
    input: FinishInput,
) {
    let busy = app.task_state.is_busy();
    let has_draft = !app.composer.text.trim().is_empty();
    let coding = app.active_mode() == crate::agent::AgentMode::Coding;
    let Some(ModalKind::Picker(PickerModal::Finish(form))) = &mut app.modal else {
        return;
    };
    if !coding && matches!(input, FinishInput::Repair | FinishInput::Watch) {
        return refuse(form, "Switch to Coding to repair this pull request.");
    }
    if has_draft
        && matches!(
            input,
            FinishInput::Repair | FinishInput::Watch | FinishInput::AskAgent
        )
    {
        return refuse(form, "Send or clear the message you started first.");
    }
    let Some(effect) = form.input(input) else {
        return;
    };
    // Held until the work is done, so no run can start on moving files.
    let agent = match deps.agent.clone().try_lock_owned() {
        Ok(agent) if !busy => agent,
        _ => return refuse(form, "Wait for the agent to finish."),
    };
    // Hooks are the repository's own programs.
    if agent.workspace_trust() != crate::workspace_trust::WorkspaceTrust::Trusted {
        return refuse(
            form,
            "Trust this project first: committing runs its Git hooks.",
        );
    }
    if deps.project_root != deps.session_project_root && !agent.is_idle_in_background().await {
        return refuse(form, "Finish or stop background work in this copy first.");
    }
    let request_id = form.request_id;
    let lifetime = Arc::downgrade(&form.lifetime);
    let live = unsaved_changes(app);
    let work = work(app, deps, session, request_id, agent.verification_config());
    spawn_panicked(async move {
        let held = agent;
        match effect {
            FinishEffect::ReadFeedback {
                url,
                branch,
                watch_commit,
            } => {
                drop(held);
                let result = async {
                    let found = match watch_commit {
                        Some(commit) => work.watch(&url, &commit, &lifetime).await?,
                        None => work.failed_check(&url).await?,
                    };
                    work.repair_request(branch, found, &lifetime).await
                }
                .await;
                work.send(FinishUpdate::FailedCheck(Box::new(
                    result.map_err(|error| reason(&error)),
                )));
            }
            FinishEffect::ReadConflicts => match work.conflicts().await {
                Ok(None) => {
                    let files = work.files(live).await.map_err(|error| reason(&error));
                    work.send(FinishUpdate::Files(Box::new(files)));
                }
                Ok(Some(set)) => {
                    work.send(FinishUpdate::Conflicts(Box::new(Ok(ConflictsFound(set)))));
                }
                Err(error) => {
                    work.send(FinishUpdate::Conflicts(Box::new(Err(reason(&error)))));
                }
            },
            FinishEffect::SettleConflicts {
                revision,
                choices,
                ask,
            } => {
                let result = work.settle(&revision, &choices).await;
                let moved = matches!(result, Err(FinishError::Changed));
                let done = result.is_ok();
                work.send(FinishUpdate::Settled(
                    result
                        .map(|settled| ConflictsSettled { settled, ask })
                        .map_err(|error| reason(&error.into())),
                ));
                if moved && let Ok(Some(set)) = work.conflicts().await {
                    // Show what is there now, under the reason.
                    work.send(FinishUpdate::Conflicts(Box::new(Ok(ConflictsFound(set)))));
                } else if (done && !ask) || moved {
                    let files = work.files(live).await.map_err(|error| reason(&error));
                    work.send(FinishUpdate::Files(Box::new(files)));
                }
            }
            FinishEffect::Commit {
                request,
                then_publish,
            } => {
                let result = work.commit(&request).await;
                let moved = matches!(result, Err(FinishError::Changed));
                let expected = result.as_ref().ok().filter(|_| then_publish).cloned();
                work.send(FinishUpdate::Committed {
                    result: result
                        .map(CommitDone)
                        .map_err(|error| reason(&error.into())),
                    then_publish,
                });
                if let Some(expected) = expected {
                    work.destination(Some(&expected)).await;
                } else if moved && let Ok(files) = work.files(live).await {
                    // Show what is there now, under the reason.
                    work.send(FinishUpdate::Files(Box::new(Ok(files))));
                }
            }
            FinishEffect::Publish(request) => {
                let result = Publisher::new(&work.root)
                    .publish(&request, &work.storage, work.session)
                    .await;
                let moved = matches!(result, Err(FinishError::Changed));
                work.send(FinishUpdate::Published(
                    result
                        .map(PublishDone)
                        .map_err(|error| reason(&error.into())),
                ));
                if moved {
                    work.destination(None).await;
                }
            }
        }
    });
}

fn refuse(form: &mut FinishForm, why: &str) {
    form.busy = None;
    form.error = Some(why.to_string());
}
