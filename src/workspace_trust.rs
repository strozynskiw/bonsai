//! Trust-on-first-use for project-owned configuration and instructions.
//!
//! A repository can carry MCP launch commands, lifecycle hooks, skills,
//! subagents, and steering files. Until its root is explicitly trusted, those
//! project-owned surfaces stay inert; only user-global configuration remains
//! active. The decision is stored in its own permission namespace so it cannot
//! accidentally authorize a shell command, domain, or extension tool.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use crate::interaction::{
    InteractionAnswer, InteractionOutcome, InteractionRequest, InteractionService, QuestionOption,
};
use crate::permissions::{Permission, PermissionManager};
use crate::storage::Storage;

/// Stable per-project key in the `workspace_trust` permission namespace.
pub(crate) const PROJECT_TRUST_PATTERN: &str = "workspace.trust.v1";

/// Whether project-owned executable/configuration surfaces may be activated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceTrust {
    Trusted,
    Restricted,
}

/// Persistent decision handle plus its resolved current state.
#[derive(Clone)]
pub(crate) struct WorkspaceTrustGate {
    permissions: PermissionManager,
}

impl WorkspaceTrustGate {
    /// Load the persisted decision for one project root.
    pub(crate) async fn load(storage: Storage, project_id: i64) -> Result<Self> {
        Ok(Self {
            permissions: PermissionManager::load_workspace_trust(storage, project_id).await?,
        })
    }

    /// A posture for files the user has made no decision about. Nothing is
    /// saved, and the project's own decision does not apply.
    pub(crate) fn restricted() -> Self {
        Self {
            permissions: PermissionManager::memory_only(),
        }
    }

    /// Current startup posture. Unknown and explicitly denied projects both
    /// remain restricted; [`Self::needs_prompt`] distinguishes the former so
    /// a recorded "keep restricted" decision does not ask again.
    pub(crate) fn state(&self) -> WorkspaceTrust {
        if self.permissions.check_one(PROJECT_TRUST_PATTERN) == Permission::Allow {
            WorkspaceTrust::Trusted
        } else {
            WorkspaceTrust::Restricted
        }
    }

    /// Admit project configuration only for an explicitly trusted workspace.
    pub(crate) fn admitted_project_root<'a>(&self, root: &'a Path) -> Option<&'a Path> {
        (self.state() == WorkspaceTrust::Trusted).then_some(root)
    }

    pub(crate) fn needs_prompt(&self) -> bool {
        self.permissions.check_one(PROJECT_TRUST_PATTERN) == Permission::Ask
    }

    /// Persist the user's explicit first-run trust posture.
    pub(crate) async fn set_state(&self, state: WorkspaceTrust) -> Result<()> {
        match state {
            WorkspaceTrust::Trusted => {
                self.permissions
                    .allow_for_project(PROJECT_TRUST_PATTERN)
                    .await
            }
            WorkspaceTrust::Restricted => {
                self.permissions
                    .deny_for_project(PROJECT_TRUST_PATTERN)
                    .await
            }
        }
    }

    /// Send only an explicit, saved decision to the TUI. A closed channel
    /// leaves the restricted runtime alone, without recording a dismissal.
    pub(crate) fn prompt_after_startup(
        &self,
        interaction: Arc<InteractionService>,
        project_root: &Path,
    ) -> tokio::sync::oneshot::Receiver<Result<WorkspaceTrust>> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        if !self.needs_prompt() {
            return receiver;
        }
        let gate = self.clone();
        let root = project_root.display().to_string();
        tokio::spawn(async move {
            let outcome = interaction
                .request(move |request_id| InteractionRequest::Question {
                    request_id,
                    header: Some("Workspace trust".to_string()),
                    prompt: format!(
                        "Project: {root}\n\nProject-owned configuration is disabled until trusted."
                    ),
                    options: vec![
                        QuestionOption {
                            label: "Trust this project".to_string(),
                            description:
                                "Use its .bonsai config, MCP, hooks, skills and subagents now."
                                    .to_string(),
                            preselected: false,
                        },
                        QuestionOption {
                            label: "Keep restricted".to_string(),
                            description: "Leave project-owned configuration disabled.".to_string(),
                            preselected: false,
                        },
                    ],
                    multiple: false,
                    allow_custom: false,
                    origin: None,
                })
                .await;

            let Ok(InteractionOutcome::Question(Some(InteractionAnswer::Choices(choices)))) =
                outcome
            else {
                return;
            };
            let decision = match choices.as_slice() {
                [0] => WorkspaceTrust::Trusted,
                [1] => WorkspaceTrust::Restricted,
                _ => return,
            };
            let _ = sender.send(gate.set_state(decision).await.map(|()| decision));
        });
        receiver
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn project_trust_and_restriction_persist_in_their_own_namespace() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let project_id = fixture
            .storage
            .ensure_project(fixture.project_path())
            .await
            .unwrap();
        let gate = WorkspaceTrustGate::load(fixture.storage.clone(), project_id)
            .await
            .unwrap();
        assert_eq!(gate.state(), WorkspaceTrust::Restricted);
        assert!(gate.needs_prompt());

        gate.set_state(WorkspaceTrust::Trusted).await.unwrap();
        let reloaded = WorkspaceTrustGate::load(fixture.storage.clone(), project_id)
            .await
            .unwrap();
        assert_eq!(reloaded.state(), WorkspaceTrust::Trusted);

        reloaded
            .set_state(WorkspaceTrust::Restricted)
            .await
            .unwrap();
        let denied = WorkspaceTrustGate::load(fixture.storage, project_id)
            .await
            .unwrap();
        assert_eq!(denied.state(), WorkspaceTrust::Restricted);
        assert!(!denied.needs_prompt());
    }

    /// Drive the one-time startup trust question end-to-end through the real
    /// [`InteractionService`], answering with `answer` (`None` models a
    /// dismissed/cancelled question). Returns the storage fixture + project id
    /// so callers can reload the gate and assert what was persisted.
    async fn prompt_and_answer(
        answer: Option<Vec<usize>>,
    ) -> (crate::storage::test_utils::TestStorage, i64) {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let project_id = fixture
            .storage
            .ensure_project(fixture.project_path())
            .await
            .unwrap();
        let gate = WorkspaceTrustGate::load(fixture.storage.clone(), project_id)
            .await
            .unwrap();
        assert!(gate.needs_prompt(), "fresh project must ask");

        let (service, mut rx) = InteractionService::new();
        let service = Arc::new(service);
        let decision = gate.prompt_after_startup(service.clone(), fixture.project_path());

        let request = rx.recv().await.expect("trust question reaches the UI");
        let InteractionRequest::Question { request_id, .. } = request else {
            panic!("unexpected interaction request kind");
        };
        service
            .respond(
                request_id,
                InteractionOutcome::Question(answer.map(InteractionAnswer::Choices)),
            )
            .await
            .expect("answer must be deliverable");
        let _ = decision.await;
        (fixture, project_id)
    }

    async fn reload(
        fixture: &crate::storage::test_utils::TestStorage,
        id: i64,
    ) -> WorkspaceTrustGate {
        WorkspaceTrustGate::load(fixture.storage.clone(), id)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn startup_prompt_trust_choice_persists_trusted() {
        let (fixture, id) = prompt_and_answer(Some(vec![0])).await;
        let gate = reload(&fixture, id).await;
        assert_eq!(gate.state(), WorkspaceTrust::Trusted);
        assert!(!gate.needs_prompt(), "decision must be durable");
    }

    #[tokio::test]
    async fn startup_prompt_restricted_choice_persists_and_never_asks_again() {
        let (fixture, id) = prompt_and_answer(Some(vec![1])).await;
        let gate = reload(&fixture, id).await;
        assert_eq!(gate.state(), WorkspaceTrust::Restricted);
        assert!(
            !gate.needs_prompt(),
            "an explicit 'keep restricted' must not re-ask on the next launch"
        );
    }

    #[tokio::test]
    async fn startup_prompt_ambiguous_choice_cannot_grant_trust() {
        let (fixture, id) = prompt_and_answer(Some(vec![0, 1])).await;
        assert!(reload(&fixture, id).await.needs_prompt());
    }

    /// The deliberate cancel-vs-deny distinction: dismissing the question
    /// persists nothing, so the next interactive launch asks again — while the
    /// posture stays restricted in the meantime.
    #[tokio::test]
    async fn startup_prompt_dismissal_persists_nothing_and_asks_again() {
        let (fixture, id) = prompt_and_answer(None).await;
        let gate = reload(&fixture, id).await;
        assert_eq!(gate.state(), WorkspaceTrust::Restricted);
        assert!(
            gate.needs_prompt(),
            "a dismissed question must ask again next launch"
        );
    }
}
