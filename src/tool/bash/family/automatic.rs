//! Exercise the recommended answer across the ordinary gate and the separate
//! sandbox gate. No external tools, credentials or network connections needed.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::interaction::{
    EscalationDecision, InteractionOutcome, InteractionRequest, InteractionService,
    PermissionDecision, SandboxEscalationKind,
};
use crate::sandbox::{CommandSandbox, SandboxBackend};
use crate::tool::ApprovalLevel;
use crate::tool::bash::{CommandDecision, EscapeApproval};
use crate::tool::test_utils::TestFixture;

fn fixture_tool(
    f: &TestFixture,
    level: ApprovalLevel,
    answer: Option<EscalationDecision>,
) -> (BashTool, Arc<AtomicUsize>) {
    let (service, mut rx) = InteractionService::new();
    service.bind_rules([
        f.permissions.clone(),
        crate::permissions::PermissionManager::memory_only_domains(),
    ]);
    let service = Arc::new(service);
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let weak = Arc::downgrade(&service);
    tokio::spawn(async move {
        while let Some(request) = rx.recv().await {
            seen.fetch_add(1, Ordering::SeqCst);
            let (id, result) = match request {
                InteractionRequest::Permission {
                    request_id, scope, ..
                } => {
                    let choice = if scope.recommends_reuse() && scope.family().is_some() {
                        PermissionDecision::AllowSimilar
                    } else {
                        PermissionDecision::AllowOnce
                    };
                    (request_id, InteractionOutcome::Permission(choice))
                }
                InteractionRequest::SandboxEscalation {
                    request_id, kind, ..
                } => {
                    let default = if matches!(kind, SandboxEscalationKind::Family { .. }) {
                        EscalationDecision::AllowSimilar
                    } else {
                        EscalationDecision::AllowOnce
                    };
                    (
                        request_id,
                        InteractionOutcome::SandboxEscalation(answer.clone().unwrap_or(default)),
                    )
                }
                _ => panic!("unexpected approval request"),
            };
            let Some(service) = weak.upgrade() else { break };
            service.respond(id, result).await.unwrap();
        }
    });
    let mut tool = BashTool::new(
        f.project_root.clone(),
        f.permissions.clone(),
        f.read_tracker.clone(),
        service,
    );
    tool.yolo_mode.set_level(level);
    tool.sandbox = CommandSandbox::new(SandboxBackend::test_seatbelt(), &f.project_root);
    tool.sandbox.set_enabled(true);
    tool.sandbox.set_deny_network(true);
    (tool, count)
}

async fn prepare_escape(tool: &BashTool, command: &str) -> PreparedCommand {
    let args = serde_json::from_value(json!({"command":command,"escape_sandbox":true})).unwrap();
    tool.prepare_command(&args).await.unwrap()
}

async fn confirm(tool: &BashTool, cmd: &str) -> anyhow::Result<EscapeApproval> {
    let p = prepare_escape(tool, cmd).await;
    let auth = tool.authorize_prepared(&p, None).await?;
    let CommandDecision::Standard(choice) = auth.decision else {
        panic!("ordinary grant leaked into sandbox gate");
    };
    if !auth.escape_needed || choice.escaped() {
        return Ok(choice);
    }
    let choice = tool.authorize_escape(&p, None).await?;
    if let EscapeApproval::Similar(access) = choice {
        tool.validate_sandbox_family(&p, access).await?;
    }
    Ok(choice)
}

#[tokio::test]
async fn default_command_and_sandbox_answers_follow_all_five_levels() {
    for level in ApprovalLevel::ALL {
        let f = TestFixture::new();
        let (tool, count) = fixture_tool(&f, level, None);
        tool.sandbox.set_deny_network(false);
        for command in [
            "gh pr diff 42 -R org/repo",
            "gh pr diff 42 --name-only -R org/repo",
        ] {
            let args = serde_json::from_value(json!({"command":command})).unwrap();
            let p = tool.prepare_command(&args).await.unwrap();
            let auth = tool.authorize_prepared(&p, None).await.unwrap();
            if let CommandDecision::Similar(key) = auth.decision {
                tool.validate_family(&p, &key).await.unwrap();
            }
        }
        let expected = match level {
            ApprovalLevel::Ask | ApprovalLevel::Conservative => 2,
            ApprovalLevel::Balanced => 1,
            _ => 0,
        };
        assert_eq!(count.swap(0, Ordering::SeqCst), expected, "{level:?}");
        tool.sandbox
            .set_network_mode(crate::sandbox::NetworkMode::Auto);
        for command in ["cargo test alpha", "cargo test beta"] {
            let choice = confirm(&tool, command).await.unwrap();
            if level >= ApprovalLevel::AutoAccept {
                assert_eq!(choice, EscapeApproval::Similar(SandboxAccess::Network));
                assert!(!choice.escaped());
            } else {
                assert_eq!(choice, EscapeApproval::Once);
            }
        }
        let expected = if level >= ApprovalLevel::AutoAccept {
            1
        } else {
            2
        };
        assert_eq!(count.load(Ordering::SeqCst), expected, "{level:?}");
        assert!(tool.sandbox.process_network_denied());
    }
}

#[tokio::test]
async fn only_named_variations_share_an_exception_even_when_concurrent() {
    for (a, b, other, access) in [
        (
            "cargo test -p api login",
            "cargo test -p api logout",
            "cargo test -p cli login",
            SandboxAccess::Network,
        ),
        (
            "npm run lint",
            "npm run lint --silent",
            "npm run build",
            SandboxAccess::Network,
        ),
        (
            "gh pr diff 42 -R org/repo",
            "gh pr diff 42 -R org/repo --name-only",
            "gh pr diff 43 -R org/repo",
            SandboxAccess::Network,
        ),
        (
            "docker logs --tail 10 api",
            "docker logs --tail 20 api",
            "docker logs --tail 20 worker",
            SandboxAccess::Outside,
        ),
    ] {
        let f = TestFixture::new();
        let (tool, count) = fixture_tool(&f, ApprovalLevel::AutoAccept, None);
        let (first, next) = tokio::join!(confirm(&tool, a), confirm(&tool, b));
        assert_eq!(first.unwrap(), EscapeApproval::Similar(access), "{a}");
        assert_eq!(next.unwrap(), EscapeApproval::Similar(access), "{b}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let p = prepare_escape(&tool, b).await;
        assert!(
            tool.escape_requires_prompt(&p.cwd, &p.command),
            "no general exact escape"
        );
        let wrong = if access == SandboxAccess::Network {
            SandboxAccess::Outside
        } else {
            SandboxAccess::Network
        };
        assert!(tool.validate_sandbox_family(&p, wrong).await.is_err());
        assert_eq!(
            confirm(&tool, other).await.unwrap(),
            EscapeApproval::Similar(access)
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
        tool.interaction.clear_session_rules();
        assert!(tool.validate_sandbox_family(&p, access).await.is_err());
    }
}

#[tokio::test]
async fn escape_once_and_exact_answers_do_not_seed_variants() {
    for answer in [
        EscalationDecision::AllowOnce,
        EscalationDecision::AllowForSession,
        EscalationDecision::Deny,
    ] {
        let f = TestFixture::new();
        let (tool, count) = fixture_tool(&f, ApprovalLevel::Yolo, Some(answer.clone()));
        for cmd in ["docker ps", "docker ps -a"] {
            let result = confirm(&tool, cmd).await;
            assert_eq!(result.is_err(), matches!(answer, EscalationDecision::Deny));
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn stale_or_expanded_sandbox_access_is_never_reused() {
    let f = TestFixture::new();
    let (tool, count) = fixture_tool(&f, ApprovalLevel::AutoAccept, None);
    let cmd = "cargo test alpha";
    let p = prepare_escape(&tool, cmd).await;
    confirm(&tool, cmd).await.unwrap();
    let key = f.permissions.user_rules()[0].pattern.clone();
    assert!(f.permissions.remove_session_rule(&key));
    assert!(
        tool.validate_sandbox_family(&p, SandboxAccess::Network)
            .await
            .is_err()
    );
    confirm(&tool, cmd).await.unwrap();
    tool.sandbox.set_deny_network(false);
    assert!(tool.sandbox_family(&p).await.is_none());
    tool.sandbox.set_deny_network(true);
    assert!(
        tool.validate_sandbox_family(&p, SandboxAccess::Network)
            .await
            .is_err()
    );
    confirm(&tool, cmd).await.unwrap();
    tool.confined_failures.record(
        &p.cwd,
        &format!("network-only:{}", tool.escape_key(&p.cwd, &p.command)),
    );
    assert_eq!(confirm(&tool, cmd).await.unwrap(), EscapeApproval::Once);
    assert_eq!(count.load(Ordering::SeqCst), 4);
    f.permissions
        .add_session_rule("cargo test beta", Permission::Ask);
    assert_eq!(
        confirm(&tool, "cargo test beta").await.unwrap(),
        EscapeApproval::Once
    );
    f.permissions
        .add_session_rule("cargo test gamma", Permission::Deny);
    assert!(confirm(&tool, "cargo test gamma").await.is_err());
    assert_eq!(count.load(Ordering::SeqCst), 5);
    for cmd in [
        "cargo run",
        "cargo test --config file",
        "docker run image",
        "docker logs --follow api",
        "cargo test alpha | head",
        "gh pr merge 1 -R org/repo",
        "python3 -c print",
        "npm install",
        "git push",
    ] {
        assert!(
            tool.sandbox_family(&prepare_escape(&tool, cmd).await)
                .await
                .is_none(),
            "{cmd}"
        );
    }
}

#[tokio::test]
async fn routine_inspection_stays_confined_and_failure_only_restores_a_prompt() {
    let f = TestFixture::new();
    let (tool, count) = fixture_tool(&f, ApprovalLevel::AutoAccept, None);
    let p = prepare_escape(&tool, "ls -la").await;
    assert_eq!(
        confirm(&tool, "ls -la").await.unwrap(),
        EscapeApproval::None
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    tool.confined_failures
        .record(&p.cwd, &tool.escape_key(&p.cwd, &p.command));
    assert_eq!(
        confirm(&tool, "ls -la").await.unwrap(),
        EscapeApproval::Once
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        confirm(&tool, "ls -la").await.unwrap(),
        EscapeApproval::None
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn network_variants_retain_real_filesystem_confinement() {
    let f = TestFixture::new();
    let (tool, count) = fixture_tool(&f, ApprovalLevel::AutoAccept, None);
    std::fs::write(f.project_root.join("Makefile"), "test:\n\t@echo done\n").unwrap();
    for cmd in ["make test", "make test -s"] {
        let p = prepare_escape(&tool, cmd).await;
        let choice = confirm(&tool, cmd).await.unwrap();
        let run = tool.run_foreground(&p, choice, None).await.unwrap();
        assert!(run.confined && !run.network_denied);
        assert!(tool.sandbox.process_network_denied());
        assert_eq!(run.exit_code, Some(0), "{:?}", run.stderr);
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn local_chains_remain_confined_only_when_every_stage_is_an_inspection() {
    for level in ApprovalLevel::ALL {
        let f = TestFixture::new();
        let (tool, count) = fixture_tool(&f, level, None);
        for command in [
            "pwd && ls -la",
            "git status --short && rg foo src | sort | uniq -c | head -10",
            "cat README.md|grep -i bonsai|wc -l",
        ] {
            let p = prepare_escape(&tool, command).await;
            assert_eq!(
                tool.confined_inspection(&p),
                level >= ApprovalLevel::AutoAccept,
                "{level:?} {command}"
            );
            if level >= ApprovalLevel::AutoAccept {
                assert_eq!(confirm(&tool, command).await.unwrap(), EscapeApproval::None);
            }
        }
        assert_eq!(count.load(Ordering::SeqCst), 0);
        for command in [
            "pwd && git ls-remote origin",
            "ls && gh pr view 1",
            "ls && cargo test",
            "pwd && cat .env",
            "ls | sort -o log",
            "ls | tail -f file",
            "ls | sh",
            "ls | grep $(pwd)",
            "ls | tee output",
            "ls || pwd",
            "ls &&",
            "ls && ./script",
        ] {
            assert!(
                !tool.confined_inspection(&prepare_escape(&tool, command).await),
                "{command}"
            );
        }
        tool.permissions.add_session_rule("wc *", Permission::Ask);
        let p = prepare_escape(&tool, "cat README.md | wc -l").await;
        assert!(!tool.confined_inspection(&p));
    }
}
