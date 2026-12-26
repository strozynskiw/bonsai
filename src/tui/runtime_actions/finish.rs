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

    async fn files(
        &self,
        mut owned: std::collections::BTreeSet<String>,
    ) -> anyhow::Result<FinishFiles> {
        let title = match &self.repair {
            Some(repair) => repair.title.clone(),
            None => self
                .storage
                .session_summary(self.session)
                .await?
                .map(|summary| summary.summary)
                .unwrap_or_default(),
        };
        let waiting = self.waiting().await?;
        let checks = if let Some(Waiting::Combined(point)) = &waiting {
            let checkout = self.storage.subagent_checkout(&point.id).await?;
            let checks = checkout.map(|checkout| checkout.checks).unwrap_or_default();
            crate::tui::app::combined_checks_label(&checks).to_owned()
        } else {
            let runs = self.storage.load_verification_runs(self.session).await?;
            crate::tui::app::checks_label(runs.last())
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
                &title,
                session_branch.as_deref(),
            )
            .await?
        } else {
            owned.extend(self.storage.session_changed_paths(self.session).await?);
            crate::finish::preview(self.storage.home_dir(), &self.root, &owned, &title).await?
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
        // The commit is made; losing this record only costs a shortcut later.
        if let Err(error) = self
            .storage
            .record_session_commit(self.session, &receipt.branch, &receipt.commit)
            .await
        {
            tracing::warn!(error = %format!("{error:#}"), "commit not linked to its session");
        }
        Ok(receipt)
    }

    /// The branch this session committed to, else the one checked out.
    async fn branch(&self) -> anyhow::Result<String> {
        if let Some(saved) = self.storage.session_branch(self.session).await? {
            return Ok(saved.branch);
        }
        crate::util::git::optional_git_stdout(
            &self.root,
            &["symbolic-ref", "--short", "-q", "HEAD"],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("Commit this work first with /finish."))
    }

    /// The check that failed on the pull request at `url`, if this session's
    /// files started from the commit it ran on.
    async fn failed_check(&self, url: &str) -> anyhow::Result<FailedCheck> {
        let check = FailedCheck::read(&crate::util::gh::Gh::new(&self.root), url).await?;
        // A worktree's own first commit sits on top of the one it came from.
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
            here.as_deref() == Some(check.commit.as_str()),
            "The check ran on commit {}, which is not the one here. Push your commits or check out that branch, then try again.",
            crate::recheck::short_commit(&check.commit)
        );
        Ok(check)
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

    async fn destination(&self) {
        let result = async {
            let branch = self.branch().await?;
            let mut preview = Publisher::new(&self.root).preview(&branch).await?;
            preview
                .describe_session(&self.storage, self.session)
                .await?;
            Ok(preview)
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

fn work(app: &AppState, deps: &RuntimeActionDeps, session: SessionId, request_id: u64) -> Work {
    Work {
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

fn open(app: &mut AppState, what: &'static str) -> u64 {
    let request_id = app.next_local_model_wizard_request_id();
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        PickerModal::Finish(Box::new(FinishForm::loading(request_id, what))),
    ))));
    request_id
}

/// Paths this session changed that may not be saved yet.
fn unsaved_paths(app: &AppState) -> std::collections::BTreeSet<String> {
    let items: Vec<_> = app
        .transcript
        .iter()
        .filter(|item| {
            matches!(
                item,
                TranscriptItem::ToolActivity(_)
                    | TranscriptItem::ExecutionGroup(_)
                    | TranscriptItem::CompletionReport(_)
            )
        })
        .map(crate::protocol::TranscriptItem::from)
        .collect();
    crate::finish::changed_paths(&items)
}

/// `/finish`: opens the form and lists what can be committed.
pub(in crate::tui) fn open_finish(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    session: SessionId,
) {
    let owned = unsaved_paths(app);
    let request_id = open(app, "Checking for uncommitted files…");
    let work = work(app, deps, session, request_id);
    spawn_panicked(async move {
        let result = work.files(owned).await;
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
    let request_id = open(app, "Checking where to push…");
    let work = work(app, deps, session, request_id);
    spawn_panicked(async move { work.destination().await });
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
    let owned = unsaved_paths(app);
    let busy = app.task_state.is_busy();
    let has_draft = !app.composer.text.trim().is_empty();
    let Some(ModalKind::Picker(PickerModal::Finish(form))) = &mut app.modal else {
        return;
    };
    if has_draft && matches!(input, FinishInput::Repair | FinishInput::AskAgent) {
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
    if deps.project_root != deps.session_project_root && !agent.rewind_is_idle().await {
        return refuse(form, "Finish or stop background work in this copy first.");
    }
    let request_id = form.request_id;
    let work = work(app, deps, session, request_id);
    spawn_panicked(async move {
        let held = agent;
        match effect {
            FinishEffect::ReadFailedCheck { url, branch } => {
                // Reading changes nothing, and the form can be closed meanwhile.
                drop(held);
                let result = work.failed_check(&url).await;
                work.send(FinishUpdate::FailedCheck(Box::new(
                    result
                        .map(|check| CheckToRepair { check, branch })
                        .map_err(|error| reason(&error)),
                )));
            }
            FinishEffect::ReadConflicts => match work.conflicts().await {
                Ok(None) => {
                    let files = work.files(owned).await.map_err(|error| reason(&error));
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
                    let files = work.files(owned).await.map_err(|error| reason(&error));
                    work.send(FinishUpdate::Files(Box::new(files)));
                }
            }
            FinishEffect::Commit {
                request,
                then_publish,
            } => {
                let result = work.commit(&request).await;
                let moved = matches!(result, Err(FinishError::Changed));
                let done = result.is_ok();
                work.send(FinishUpdate::Committed {
                    result: result
                        .map(CommitDone)
                        .map_err(|error| reason(&error.into())),
                    then_publish,
                });
                if done && then_publish {
                    work.destination().await;
                } else if moved && let Ok(files) = work.files(owned).await {
                    // Show what is there now, under the reason.
                    work.send(FinishUpdate::Files(Box::new(Ok(files))));
                }
            }
            FinishEffect::Publish(request) => {
                let result = Publisher::new(&work.root)
                    .publish(&request, &work.storage, work.session)
                    .await;
                if let Ok(receipt) = &result
                    && let Err(error) = work
                        .storage
                        .record_session_pull_request(
                            work.session,
                            &receipt.branch,
                            &receipt.commit,
                            &receipt.url,
                        )
                        .await
                {
                    tracing::warn!(error = %format!("{error:#}"), "pull request not linked to its session");
                }
                let moved = matches!(result, Err(FinishError::Changed));
                work.send(FinishUpdate::Published(
                    result
                        .map(PublishDone)
                        .map_err(|error| reason(&error.into())),
                ));
                if moved {
                    work.destination().await;
                }
            }
        }
    });
}

fn refuse(form: &mut FinishForm, why: &str) {
    form.busy = None;
    form.error = Some(why.to_string());
}
