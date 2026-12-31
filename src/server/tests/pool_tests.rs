//! Parallel agents: placement, isolation, the limit, and landing worktrees.
use super::*;
use crate::server::pool::{AgentPool, Landing, PoolError};
use crate::util::paths::shown;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Bonsai Test")
        .env("GIT_AUTHOR_EMAIL", "test@bonsai.local")
        .env("GIT_COMMITTER_NAME", "Bonsai Test")
        .env("GIT_COMMITTER_EMAIL", "test@bonsai.local")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A trusted Git workspace whose bonsai home lives outside it, as isolation
/// requires, served by a pool of `limit` agents on the blocking mock model.
struct PoolFixture {
    _dir: tempfile::TempDir,
    repo: std::path::PathBuf,
    storage: crate::storage::Storage,
    pool: Arc<AgentPool>,
    mock: Arc<Mock>,
    selection: SessionRunSelection,
    default_autonomy: crate::yolo::YoloMode,
}

impl PoolFixture {
    async fn new(limit: usize) -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().join("project");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet"]);
        std::fs::write(repo.join("tracked.txt"), "committed\n").unwrap();
        git(&repo, &["add", "tracked.txt"]);
        git(&repo, &["commit", "--quiet", "-m", "initial"]);
        let repo = repo.canonicalize().unwrap();
        let storage = crate::storage::Storage::open_at(dir.path().join("home/bonsai.db"))
            .await
            .unwrap();
        let project = storage.ensure_project(&repo).await.unwrap();
        crate::permissions::PermissionManager::load_workspace_trust(storage.clone(), project)
            .await
            .unwrap()
            .allow_for_project(crate::workspace_trust::PROJECT_TRUST_PATTERN)
            .await
            .unwrap();
        let trust = crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project)
            .await
            .unwrap();
        let mock = Arc::new(Mock::default());
        let mut session = crate::session::SessionStore::default();
        session.ensure_provider("opencode");
        session.session_mut("opencode").api_key = "mock-key".into();
        session.set_current_kind_id("opencode");
        let model = session.session_mut("opencode").model.clone();
        let factory = Arc::new(Factory {
            runtime: SessionRuntime {
                root: repo.clone(),
                storage: storage.clone(),
                catalog: fixture_catalog(),
                registry: Arc::new(crate::provider::ProviderRegistry::new(vec![Arc::new(
                    MockFactory(mock.clone()),
                )])),
                session,
                connections: None,
                budget: crate::run_budget::RunBudget::default(),
                autonomy: crate::yolo::YoloMode::new(),
                autonomy_scope: crate::server::controller::AutonomyScope::PerSession,
                trust,
            },
            builds: AtomicUsize::new(0),
            handles: Mutex::new(Handles::default()),
        });
        let default_autonomy = factory.runtime.autonomy.clone();
        let pool = Arc::new(AgentPool::new(&repo, storage.clone(), factory, limit).unwrap());
        Self {
            _dir: dir,
            repo,
            storage,
            pool,
            mock,
            selection: SessionRunSelection {
                provider_id: "opencode".into(),
                model,
                reasoning: Default::default(),
            },
            default_autonomy,
        }
    }

    async fn session(&self) -> SessionId {
        self.pool.create(&self.selection).await.unwrap()
    }

    async fn resume(&self, id: SessionId) -> Result<(), PoolError> {
        self.pool.resume(id, &self.selection).await
    }

    /// Starts a turn; the mock model holds it until [`Self::finish_all`].
    async fn start(&self, id: SessionId) {
        let before = self.mock.calls.load(Ordering::SeqCst);
        self.pool
            .get(id)
            .unwrap()
            .message(id, &format!("m-{}-{before}", id.as_i64()), "Work on it.")
            .await
            .unwrap();
        tokio::time::timeout(STATE_WAIT, async {
            while self.mock.calls.load(Ordering::SeqCst) <= before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn finish_all(&self, ids: &[SessionId]) {
        self.mock.immediate.store(true, Ordering::SeqCst);
        self.mock.release.notify_waiters();
        for id in ids {
            let controller = self.pool.get(*id).unwrap();
            tokio::time::timeout(STATE_WAIT, async {
                while controller.is_busy().await {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        self.mock.immediate.store(false, Ordering::SeqCst);
    }

    async fn worktree_of(&self, id: SessionId) -> Option<crate::storage::RecoveryPoint> {
        crate::recovery::RecoveryWorkspace::session_point(&self.storage, &self.repo, id)
            .await
            .unwrap()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn pull_request_checks_are_discarded_when_the_session_head_moves_during_lookup() {
    let f = PoolFixture::new(1).await;
    let id = f.session().await;
    let url = "https://github.com/ada/project/pull/4";
    git(&f.repo, &["switch", "--quiet", "-c", "feat/x"]);
    let commit = git(&f.repo, &["rev-parse", "HEAD"]);
    let commit = commit.trim();
    f.storage
        .record_session_pull_request(id, "feat/x", commit, url)
        .await
        .unwrap();

    let script = f.repo.join("gh");
    crate::util::git::write_test_script(
        &script,
        "#!/bin/sh\n: > asked\nwhile ! test -f answer; do sleep 0.02; done\ncat answer\n",
    );
    let publisher = crate::finish::Publisher::with_gh(&f.repo, &script);
    let lookup = f.pool.pull_request_from(id, &publisher);
    let change = async {
        while !f.repo.join("asked").is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        git(
            &f.repo,
            &["commit", "--quiet", "--allow-empty", "-m", "repair"],
        );
        let next = git(&f.repo, &["rev-parse", "HEAD"]);
        f.storage
            .record_session_commit(id, "feat/x", next.trim())
            .await
            .unwrap();
        let view = serde_json::json!({
            "number":4, "url":url, "title":"Feature", "state":"OPEN", "headRefOid":commit,
            "statusCheckRollup":[{"name":"Rust","conclusion":"SUCCESS"}]
        });
        std::fs::write(f.repo.join("ready"), view.to_string()).unwrap();
        std::fs::rename(f.repo.join("ready"), f.repo.join("answer")).unwrap();
    };
    let (result, ()) = tokio::time::timeout(STATE_WAIT, async { tokio::join!(lookup, change) })
        .await
        .unwrap();
    let pr = result.unwrap().unwrap();
    assert_eq!(pr.url, url);
    assert_eq!(pr.checks, crate::finish::Checks::default());
}

#[tokio::test]
async fn durable_queue_fills_a_freed_parallel_slot_without_a_client() {
    let f = PoolFixture::new(2).await;
    f.pool
        .start_queue(f.default_autonomy.clone())
        .await
        .unwrap();
    let one = f.session().await;
    let two = f.session().await;
    let three = f.session().await;
    f.resume(one).await.unwrap();
    f.start(one).await;
    f.resume(two).await.unwrap();
    f.start(two).await;
    let peers = f
        .storage
        .list_live_peer_sessions(&f.repo, one)
        .await
        .unwrap();
    assert_eq!(
        peers
            .iter()
            .find(|peer| peer.id == two)
            .unwrap()
            .execution_space,
        crate::storage::PeerExecutionSpace::Worktree
    );
    let peers = f
        .storage
        .list_live_peer_sessions(&f.repo, two)
        .await
        .unwrap();
    assert_eq!(
        peers
            .iter()
            .find(|peer| peer.id == one)
            .unwrap()
            .execution_space,
        crate::storage::PeerExecutionSpace::Project
    );
    let actor = crate::storage::server_api::ApiToken {
        id: "queue-test".into(),
        workspace: f.repo.to_string_lossy().into_owned(),
        sessions: vec![three.as_i64()],
        scopes: vec!["control".into()],
        expires_at_ms: i64::MAX,
    };
    f.storage
        .api_insert_token(&actor, "synthetic-digest")
        .await
        .unwrap();
    let spec = crate::server::queue::StartSpec {
        text: "Third agent".into(),
        images: Vec::new(),
        goal: false,
        mode: crate::server::controller::SessionMode::Coding,
        isolation: crate::server::pool::Isolation::Auto,
        max_autonomy: "ask".into(),
        selection: f.selection.clone(),
    };
    f.storage
        .insert_queued_start(
            &actor.workspace,
            &crate::storage::QueuedStartRecord {
                id: "third".into(),
                session_id: three,
                payload_json: serde_json::to_string(&spec).unwrap(),
                token_digest: "synthetic-digest".into(),
                queued_at_ms: 1,
                state: "queued".into(),
                reason: None,
                run_id: None,
            },
            &[],
        )
        .await
        .unwrap();
    f.pool.queue.wake.notify_one();
    assert!(f.pool.get(three).is_none());
    // The checkout continues working. Finishing the isolated agent frees one slot.
    f.pool.get(two).unwrap().interrupt(two).await.unwrap();
    tokio::time::timeout(STATE_WAIT, async {
        while f.mock.calls.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(f.worktree_of(three).await.is_some());
    assert_eq!(
        f.storage
            .queued_start(&actor.workspace, three)
            .await
            .unwrap()
            .unwrap()
            .state,
        "started"
    );
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn session_autonomy_is_independent_during_parallel_runs_and_survives_reload() {
    use crate::tool::ApprovalLevel;
    let f = PoolFixture::new(3).await;
    f.storage
        .set_approval_level(ApprovalLevel::AutoAccept)
        .await
        .unwrap();
    let first = f
        .pool
        .create_with_autonomy(&f.selection, ApprovalLevel::Ask)
        .await
        .unwrap();
    let second = f
        .pool
        .create_with_autonomy(&f.selection, ApprovalLevel::Balanced)
        .await
        .unwrap();
    f.resume(first).await.unwrap();
    f.start(first).await;
    f.resume(second).await.unwrap();
    f.start(second).await;
    let first_controller = f.pool.get(first).unwrap();
    let second_controller = f.pool.get(second).unwrap();
    assert_eq!(
        first_controller.autonomy_level().await,
        Some(ApprovalLevel::Ask)
    );
    assert_eq!(
        second_controller.autonomy_level().await,
        Some(ApprovalLevel::Balanced)
    );
    first_controller
        .set_autonomy(first, ApprovalLevel::Conservative)
        .await
        .unwrap();
    assert_eq!(
        second_controller.autonomy_level().await,
        Some(ApprovalLevel::Balanced)
    );
    f.default_autonomy.set_level(ApprovalLevel::Balanced);
    let legacy = f.session().await;
    f.resume(legacy).await.unwrap();
    assert_eq!(
        f.pool.get(legacy).unwrap().autonomy_level().await,
        Some(ApprovalLevel::Balanced)
    );
    f.pool
        .refresh_autonomy(ApprovalLevel::AutoAccept, ApprovalLevel::AutoAccept)
        .await
        .unwrap();
    assert_eq!(
        first_controller.autonomy_level().await,
        Some(ApprovalLevel::Conservative)
    );
    assert_eq!(
        second_controller.autonomy_level().await,
        Some(ApprovalLevel::Balanced)
    );
    assert_eq!(
        f.pool.get(legacy).unwrap().autonomy_level().await,
        Some(ApprovalLevel::AutoAccept)
    );
    // Lowered operator authority clamps every running agent and persists the
    // lower explicit policy, so a later cap increase does not raise it again.
    f.storage
        .set_approval_level(ApprovalLevel::Ask)
        .await
        .unwrap();
    f.pool
        .refresh_autonomy(ApprovalLevel::AutoAccept, ApprovalLevel::Ask)
        .await
        .unwrap();
    assert_eq!(
        first_controller.autonomy_level().await,
        Some(ApprovalLevel::Ask)
    );
    assert_eq!(
        second_controller.autonomy_level().await,
        Some(ApprovalLevel::Ask)
    );
    f.finish_all(&[first, second]).await;
    f.pool.release_idle(first).await.unwrap();
    f.storage
        .set_approval_level(ApprovalLevel::AutoAccept)
        .await
        .unwrap();
    f.resume(first).await.unwrap();
    assert_eq!(
        f.pool.get(first).unwrap().autonomy_level().await,
        Some(ApprovalLevel::Ask)
    );
    assert_eq!(
        f.storage.session_approval_level(first).await.unwrap(),
        Some(ApprovalLevel::Ask)
    );
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn agents_run_at_once_and_a_new_one_gets_its_own_worktree() {
    let f = PoolFixture::new(3).await;
    let (first, second) = (f.session().await, f.session().await);
    f.resume(first).await.unwrap();
    f.start(first).await;
    // The checkout is busy, so the fresh session is isolated, not refused.
    f.resume(second).await.unwrap();
    f.start(second).await;
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 2, "both run at once");
    assert!(f.pool.get(first).unwrap().is_busy().await);
    assert!(f.pool.get(second).unwrap().is_busy().await);
    assert_eq!(f.pool.worktree(first), None);
    let worktree = f.pool.worktree(second).unwrap();
    assert!(worktree.is_dir());
    assert!(!worktree.starts_with(&f.repo));
    assert_eq!(
        std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
        "committed\n"
    );
    // The second agent is told it works in the worktree, never the checkout.
    let requests = f.mock.requests.lock().unwrap().clone();
    let (repo, isolated) = (
        shown(&f.repo).to_string_lossy().into_owned(),
        shown(&worktree).to_string_lossy().into_owned(),
    );
    assert!(requests[0].contains(&repo) && !requests[0].contains(&isolated));
    assert!(requests[1].contains(&isolated));
    assert!(f.worktree_of(second).await.is_some());
    assert!(f.worktree_of(first).await.is_none());
    f.finish_all(&[first, second]).await;
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_session_that_ran_in_the_checkout_waits_instead_of_moving() {
    let f = PoolFixture::new(3).await;
    let (old, busy) = (f.session().await, f.session().await);
    f.resume(old).await.unwrap();
    f.start(old).await;
    f.finish_all(&[old]).await;
    f.pool.release_idle(old).await.unwrap();
    f.resume(busy).await.unwrap();
    f.start(busy).await;
    // It has history in the checkout: no silent move to a worktree.
    assert!(matches!(f.resume(old).await, Err(PoolError::CheckoutBusy)));
    assert!(f.worktree_of(old).await.is_none());
    f.finish_all(&[busy]).await;
    // Once the holder is idle the checkout changes hands.
    f.resume(old).await.unwrap();
    assert_eq!(f.pool.loaded_ids(), vec![old]);
    assert_eq!(f.pool.worktree(old), None);
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_waiting_session_continues_in_a_worktree_when_asked() {
    use crate::server::pool::Isolation;
    let f = PoolFixture::new(3).await;
    let (old, busy) = (f.session().await, f.session().await);
    f.resume(old).await.unwrap();
    f.start(old).await;
    f.finish_all(&[old]).await;
    f.pool.release_idle(old).await.unwrap();
    f.resume(busy).await.unwrap();
    f.start(busy).await;
    // Uncommitted work in the checkout goes with the session.
    std::fs::write(f.repo.join("tracked.txt"), "uncommitted\n").unwrap();
    assert!(matches!(f.resume(old).await, Err(PoolError::CheckoutBusy)));
    f.pool
        .resume_in(old, &f.selection, Isolation::Worktree)
        .await
        .unwrap();
    let worktree = f.pool.worktree(old).unwrap();
    assert!(!worktree.starts_with(&f.repo));
    assert_eq!(
        std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
        "uncommitted\n"
    );
    assert!(f.worktree_of(old).await.is_some());
    // It runs beside the holder, which keeps the checkout and its turn.
    f.start(old).await;
    assert!(f.pool.get(busy).unwrap().is_busy().await);
    assert!(f.pool.get(old).unwrap().is_busy().await);
    assert_eq!(f.pool.worktree(busy), None);
    assert!(f.worktree_of(busy).await.is_none());
    // It is told where it runs now, and how to read the checkout's paths.
    let last = f.mock.requests.lock().unwrap().last().cloned().unwrap();
    assert!(last.contains(&*shown(&worktree).to_string_lossy()));
    assert!(last.contains("in earlier messages name the same files here"));
    f.finish_all(&[old, busy]).await;
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_new_agent_can_force_a_worktree_or_the_checkout() {
    use crate::server::pool::Isolation;
    let f = PoolFixture::new(3).await;
    let (isolated, holder, waits) = (f.session().await, f.session().await, f.session().await);
    // A free checkout, and still its own worktree when asked.
    f.pool
        .resume_in(isolated, &f.selection, Isolation::Worktree)
        .await
        .unwrap();
    assert!(f.pool.worktree(isolated).is_some());
    assert!(f.worktree_of(isolated).await.is_some());
    // The checkout is still free for the next agent.
    f.resume(holder).await.unwrap();
    assert_eq!(f.pool.worktree(holder), None);
    f.start(holder).await;
    // A fresh agent that wants the checkout waits instead of isolating.
    assert!(matches!(
        f.pool
            .resume_in(waits, &f.selection, Isolation::Checkout)
            .await,
        Err(PoolError::CheckoutBusy)
    ));
    assert!(f.worktree_of(waits).await.is_none());
    f.finish_all(&[holder]).await;
    // Once the holder is idle it gets the checkout.
    f.pool
        .resume_in(waits, &f.selection, Isolation::Checkout)
        .await
        .unwrap();
    assert_eq!(f.pool.worktree(waits), None);
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn the_limit_holds_while_agents_work_and_idle_ones_make_room() {
    let f = PoolFixture::new(2).await;
    let (a, b, c) = (f.session().await, f.session().await, f.session().await);
    f.resume(a).await.unwrap();
    f.start(a).await;
    f.resume(b).await.unwrap();
    f.start(b).await;
    assert!(matches!(f.resume(c).await, Err(PoolError::Full)));
    // Refusing left nothing behind: no worktree was made for it.
    assert!(f.worktree_of(c).await.is_none());
    assert_eq!(f.pool.loaded_ids().len(), 2);
    f.finish_all(&[a, b]).await;
    f.resume(c).await.unwrap();
    let loaded = f.pool.loaded_ids();
    assert_eq!(loaded.len(), 2);
    assert!(loaded.contains(&c));
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn conflicts_are_settled_in_an_idle_worktree_and_then_merge() {
    use crate::recovery::{Choice, Choices, MergeOutlook};
    let f = PoolFixture::new(2).await;
    let (main, side) = (f.session().await, f.session().await);
    f.resume(main).await.unwrap();
    f.start(main).await;
    f.resume(side).await.unwrap();
    let side_tree = f.pool.worktree(side).unwrap();
    std::fs::write(side_tree.join("tracked.txt"), "from the worktree\n").unwrap();
    std::fs::write(f.repo.join("tracked.txt"), "from the checkout\n").unwrap();
    let shown = f.pool.conflicts(side).await.unwrap();
    assert_eq!(shown.conflicts.len(), 1);
    let choices = Choices::from([("tracked.txt".to_string(), vec![Choice::Both])]);

    f.start(side).await;
    assert!(matches!(
        f.pool
            .settle_conflicts(side, &shown.revision, &choices)
            .await,
        Err(PoolError::SessionBusy)
    ));
    f.finish_all(&[side, main]).await;
    let settled = f
        .pool
        .settle_conflicts(side, &shown.revision, &choices)
        .await
        .unwrap();
    assert_eq!(settled.request, None, "nothing is left for the agent");

    let read = |path: std::path::PathBuf| std::fs::read_to_string(path).unwrap();
    let merged = "from the checkout\nfrom the worktree\n";
    assert_eq!(read(side_tree.join("tracked.txt")), merged);
    assert_eq!(read(f.repo.join("tracked.txt")), "from the checkout\n");
    assert_eq!(
        f.pool.preview(side).await.unwrap().merge,
        MergeOutlook::Clean
    );
    // The session goes on in the same worktree, on top of what was settled.
    f.resume(side).await.unwrap();
    assert_eq!(f.pool.worktree(side).unwrap(), side_tree);
    f.pool.land(side, Landing::Merge).await.unwrap();
    assert_eq!(read(f.repo.join("tracked.txt")), merged);
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn worktree_work_survives_reloads_and_lands_only_when_safe() {
    let f = PoolFixture::new(3).await;
    let (main, side, scrap) = (f.session().await, f.session().await, f.session().await);
    f.resume(main).await.unwrap();
    f.start(main).await;
    f.resume(side).await.unwrap();
    f.resume(scrap).await.unwrap();
    let side_tree = f.pool.worktree(side).unwrap();
    std::fs::write(side_tree.join("feature.txt"), "from the side agent\n").unwrap();
    let scrap_tree = f.pool.worktree(scrap).unwrap();
    std::fs::write(scrap_tree.join("scrap.txt"), "throwaway\n").unwrap();
    f.start(side).await;
    assert!(matches!(
        f.pool.land(side, Landing::Merge).await,
        Err(PoolError::SessionBusy)
    ));
    // Releasing the mock model ends every held turn: start the main agent's
    // next one so the checkout stays busy.
    f.finish_all(&[side, main]).await;
    f.start(main).await;

    // Unloading keeps the worktree; the session comes back to it, even
    // though it would now be refused the busy checkout.
    f.pool.release_idle(side).await.unwrap();
    assert!(f.worktree_of(side).await.is_some());
    f.resume(side).await.unwrap();
    assert_eq!(f.pool.worktree(side).unwrap(), side_tree);

    // A merge writes into the checkout, so it waits for the agent there.
    assert!(matches!(
        f.pool.land(side, Landing::Merge).await,
        Err(PoolError::CheckoutBusy)
    ));
    assert!(!f.repo.join("feature.txt").exists());
    f.finish_all(&[main]).await;
    f.pool.land(side, Landing::Merge).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(f.repo.join("feature.txt")).unwrap(),
        "from the side agent\n"
    );
    assert!(!side_tree.exists());
    assert!(!f.pool.loaded_ids().contains(&side));
    assert!(matches!(
        f.pool.land(side, Landing::Merge).await,
        Err(PoolError::NoWorktree)
    ));

    f.pool.land(scrap, Landing::Discard).await.unwrap();
    assert!(!f.repo.join("scrap.txt").exists());
    assert!(!scrap_tree.exists());
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn preview_shows_the_change_and_conflicts_without_landing() {
    use crate::recovery::MergeOutlook;
    let f = PoolFixture::new(3).await;
    let (main, side) = (f.session().await, f.session().await);
    f.resume(main).await.unwrap();
    f.start(main).await;
    f.resume(side).await.unwrap();
    let side_tree = f.pool.worktree(side).unwrap();
    std::fs::write(side_tree.join("tracked.txt"), "from the side\n").unwrap();
    std::fs::write(side_tree.join("new.txt"), "added\n").unwrap();

    // While the agent could still be working: the diff, and a clean merge.
    let preview = f.pool.preview(side).await.unwrap();
    assert_eq!(preview.merge, MergeOutlook::Clean);
    let mut paths: Vec<_> = preview.files.iter().map(|d| d.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["new.txt", "tracked.txt"]);
    let tracked = preview
        .files
        .iter()
        .find(|d| d.path == "tracked.txt")
        .unwrap();
    assert_eq!((tracked.added_lines, tracked.removed_lines), (1, 1));
    assert!(preview.omitted.is_empty());

    // The checkout edits the same line: a merge would conflict there.
    std::fs::write(f.repo.join("tracked.txt"), "from the checkout\n").unwrap();
    // Two clients asking at once both get an answer.
    let (preview, again) = tokio::join!(f.pool.preview(side), f.pool.preview(side));
    let (preview, again) = (preview.unwrap(), again.unwrap());
    assert_eq!(
        preview.merge,
        MergeOutlook::Conflicts(vec!["tracked.txt".to_string()])
    );
    assert_eq!(again.merge, preview.merge);
    // Previewing changed nothing: the worktree is still live and unlanded.
    assert_eq!(f.pool.worktree(side).unwrap(), side_tree);
    assert!(side_tree.join("new.txt").exists());

    // The real merge still refuses and leaves the checkout as it was.
    f.finish_all(&[main]).await;
    assert!(matches!(
        f.pool.land(side, Landing::Merge).await,
        Err(PoolError::Failed(_))
    ));
    assert_eq!(
        std::fs::read_to_string(f.repo.join("tracked.txt")).unwrap(),
        "from the checkout\n"
    );
    assert!(!f.repo.join("new.txt").exists());

    // A session without a worktree has nothing to preview.
    assert!(matches!(
        f.pool.preview(main).await,
        Err(PoolError::NoWorktree)
    ));
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn finishing_commits_the_sessions_files_once_the_checkout_is_idle() {
    use crate::finish::{CommitRequest, Destination, FinishError};
    let f = PoolFixture::new(3).await;
    for (key, value) in [
        ("user.name", "Ada Example"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&f.repo, &["config", key, value]);
    }
    let (main, side) = (f.session().await, f.session().await);
    f.resume(main).await.unwrap();
    f.start(main).await;
    f.resume(side).await.unwrap();
    std::fs::write(f.repo.join("agent.txt"), "agent\n").unwrap();
    std::fs::write(f.repo.join("tracked.txt"), "my own edit\n").unwrap();
    f.storage
        .record_session_file_changes(main, &["agent.txt".to_string()])
        .await
        .unwrap();

    // Looking is fine while the agent works; committing waits for it.
    let shown = f.pool.finish_preview(main).await.unwrap();
    let files: Vec<_> = shown
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.owned))
        .collect();
    assert_eq!(files, [("agent.txt", true), ("tracked.txt", false)]);
    let mut request = CommitRequest {
        revision: shown.revision,
        files: vec!["agent.txt".into()],
        message: shown.message,
        destination: Destination::New(shown.suggested_branch),
    };
    assert!(matches!(
        f.pool.finish(main, &request).await,
        Err(PoolError::CheckoutBusy)
    ));
    // The other agent's worktree offers its own change, not these files.
    let other = f.pool.finish_preview(side).await.unwrap();
    assert_eq!(other.source, crate::finish::FinishSource::Worktree);
    assert!(other.files.is_empty());

    f.finish_all(&[main]).await;
    let receipt = f.pool.finish(main, &request).await.unwrap();
    assert_eq!(receipt.branch, "bonsai/add-agent-txt");
    git(&f.repo, &["cat-file", "-e", "HEAD:agent.txt"]);
    assert_eq!(
        std::fs::read_to_string(f.repo.join("tracked.txt")).unwrap(),
        "my own edit\n"
    );
    // The same decision cannot be carried out twice.
    request.destination = Destination::Current;
    assert!(matches!(
        f.pool.finish(main, &request).await,
        Err(PoolError::Finish(FinishError::Changed))
    ));
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

/// One file each from two agents of `session`, combined into one result.
async fn combined_result(
    f: &PoolFixture,
    session: SessionId,
    files: [&str; 2],
) -> crate::storage::RecoveryId {
    use crate::recovery::{BatchBaseline, CheckoutTask, Combination};
    use crate::storage::{CheckoutOutcome, SetupState};
    let config = crate::config::load(&f.repo, &f.repo.join("no-home")).worktree;
    let base = BatchBaseline::record(f.storage.clone(), session, "call-1", &f.repo, &config)
        .await
        .unwrap();
    let open = async |id| {
        let start = base.start_from(&[]).await.unwrap().unwrap();
        let task = CheckoutTask {
            id,
            agent: "batch",
            setup: SetupState::None,
            scope: None,
        };
        base.open(task, start).await.unwrap()
    };
    let combined = open("combined").await;
    let mut combination = Combination::begin(&combined);
    for name in files {
        let part = open(name).await;
        std::fs::write(part.root().join(format!("{name}.txt")), name).unwrap();
        let part = part
            .settle(CheckoutOutcome::Succeeded, &[], None, None)
            .await
            .unwrap();
        combination.add(&combined, &part.result).await.unwrap();
        combination
            .accept(&combined, &part.id.unwrap())
            .await
            .unwrap();
    }
    let settled = combined
        .settle(CheckoutOutcome::Succeeded, &[], None, None)
        .await
        .unwrap();
    let id = settled.id.unwrap();
    combination.absorb(&f.storage, &id).await.unwrap();
    id
}

#[tokio::test]
async fn a_combined_result_lands_like_a_worktree_and_its_session_stays_loaded() {
    use crate::finish::FinishSource;
    let f = PoolFixture::new(3).await;
    let main = f.session().await;
    f.resume(main).await.unwrap();
    combined_result(&f, main, ["one", "two"]).await;

    let preview = f.pool.preview(main).await.unwrap();
    let mut paths: Vec<_> = preview.files.iter().map(|d| d.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["one.txt", "two.txt"]);
    let finish = f.pool.finish_preview(main).await.unwrap();
    assert_eq!(finish.source, FinishSource::Worktree);
    // No agent works there, so nothing can be left to one.
    assert!(!f.pool.conflicts(main).await.unwrap().agent_here);

    // Its session writes in the checkout too.
    f.start(main).await;
    assert!(matches!(
        f.pool.land(main, Landing::Merge).await,
        Err(PoolError::SessionBusy)
    ));
    f.finish_all(&[main]).await;
    f.pool.land(main, Landing::Merge).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(f.repo.join("two.txt")).unwrap(),
        "two"
    );
    assert!(f.pool.loaded_ids().contains(&main));
    assert!(matches!(
        f.pool.preview(main).await,
        Err(PoolError::NoWorktree)
    ));

    // The session itself never moved into a result.
    let waiting = combined_result(&f, main, ["three", "four"]).await;
    f.pool.release_idle(main).await.unwrap();
    f.resume(main).await.unwrap();
    assert_eq!(f.pool.worktree(main), None);
    f.pool.land(main, Landing::Discard).await.unwrap();
    let point = f.storage.recovery_point(&waiting).await.unwrap();
    assert_eq!(point.state, crate::storage::RecoveryState::Discarded);
    assert_eq!(git(&f.repo, &["for-each-ref", "refs/bonsai"]), "");
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn keep_saves_a_worktree_as_a_branch() {
    let f = PoolFixture::new(3).await;
    let (main, side) = (f.session().await, f.session().await);
    f.resume(main).await.unwrap();
    f.start(main).await;
    f.resume(side).await.unwrap();
    std::fs::write(f.pool.worktree(side).unwrap().join("kept.txt"), "kept\n").unwrap();
    // Keeping never touches the checkout, so a busy one does not block it.
    let message = f.pool.land(side, Landing::Keep).await.unwrap();
    let branch = message.rsplit(' ').next().unwrap().trim_end_matches('.');
    git(&f.repo, &["rev-parse", "--verify", branch]);
    assert!(!f.repo.join("kept.txt").exists());
    f.finish_all(&[main]).await;
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_workspace_that_cannot_isolate_keeps_one_agent_at_a_time() {
    // The default fixture's workspace holds the bonsai home: never isolated.
    let f = Fixture::new().await;
    let pool = AgentPool::new(
        f.db.project_path(),
        f.db.storage.clone(),
        f.factory.clone(),
        3,
    )
    .unwrap();
    let other = pool.create(&f.selection).await.unwrap();
    pool.resume(f.id, &f.selection).await.unwrap();
    pool.get(f.id)
        .unwrap()
        .message(f.id, "m-1", "Work on it.")
        .await
        .unwrap();
    f.wait_calls(1).await;
    assert!(matches!(
        pool.resume(other, &f.selection).await,
        Err(PoolError::CheckoutBusy)
    ));
    f.mock.release.notify_waiters();
    pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn simultaneous_loads_never_double_book_a_session_or_the_checkout() {
    let f = PoolFixture::new(4).await;
    let (main, x, y) = (f.session().await, f.session().await, f.session().await);
    // Two callers race for the same idle checkout: one session gets it.
    let (first, second) = tokio::join!(f.resume(main), f.resume(main));
    first.unwrap();
    second.unwrap();
    assert_eq!(f.pool.loaded_ids(), vec![main]);
    f.start(main).await;
    // Fresh sessions racing while it works each get their own worktree.
    let (rx, ry, rx_again) = tokio::join!(f.resume(x), f.resume(y), f.resume(x));
    rx.unwrap();
    ry.unwrap();
    rx_again.unwrap();
    let (tx, ty) = (f.pool.worktree(x).unwrap(), f.pool.worktree(y).unwrap());
    assert_ne!(tx, ty);
    assert_eq!(f.pool.loaded_ids().len(), 3);
    let points = f.storage.list_recovery_points(50).await.unwrap();
    assert_eq!(
        points.iter().filter(|p| p.session_id == Some(x)).count(),
        1,
        "one worktree per session"
    );
    f.finish_all(&[main]).await;
    f.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}
