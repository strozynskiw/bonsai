use super::*;
use crate::interaction::{
    InteractionOutcome, InteractionRequest, InteractionService, PermissionDecision,
};
use crate::sandbox::{CommandSandbox, SandboxBackend};
use crate::tool::bash::{BashArgs, CommandDecision};
use crate::tool::test_utils::TestFixture;
use crate::tool::{ApprovalLevel, Tool};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const PAIRS: &[(&str, &str)] = &[
    ("git status", "git status -sb"),
    (
        "git log -3 --oneline",
        "git --no-pager log --max-count=10 --stat",
    ),
    ("git diff --stat", "git diff --name-only"),
    ("git diff --cached --stat", "git diff --staged -U2"),
    ("git show --stat HEAD", "git show HEAD --name-only"),
    ("git log -2 | head -5", "git log -8 | head -n 10"),
    ("git worktree list", "git worktree list --porcelain"),
    ("git ls-tree HEAD", "git ls-tree -r --name-only HEAD"),
    ("git rev-list --count HEAD", "git rev-list -2 HEAD"),
    ("git branch", "git branch -vv"),
    ("git ls-files", "git ls-files --stage"),
    ("rg -n TODO src", "rg -i -C 4 'new term' ./src"),
    ("grep -rn alpha src", "grep -inr beta src"),
    ("cat src/a.rs", "sed -n '30,60p' src/a.rs"),
    ("head -20 src/a.rs", "tail -n 5 src/a.rs"),
    ("wc -l src/a.rs", "nl src/a.rs"),
    ("ls -l src", "ls -lah ./src"),
    ("du -sh src", "du -k src"),
    ("find src -type f", "find src -maxdepth 2 -name main.rs"),
    ("find src -name '*.rs'", "find src -iname '*.toml'"),
    ("rg -g '*.rs' alpha src", "rg -n --glob '*.rs' beta src"),
    ("fd foo src", "fd -i bar src"),
    ("jq . src/data.json", "jq -r .items src/data.json"),
    (
        "cargo test -p core foo",
        "cargo test --package core bar -- --nocapture",
    ),
    ("cargo check --locked", "cargo check --locked -v"),
    ("cargo build -p api", "cargo build --package api -q"),
    ("cargo clippy --workspace", "cargo clippy --workspace -q"),
    ("cargo fmt --all -- --check", "cargo fmt --all --check -v"),
    ("pytest -q src", "pytest -k alpha -vv src"),
    (
        "python3 -m pytest src -k alpha",
        "python3 -m pytest -q src -k beta",
    ),
    ("go test ./... -run TestA", "go test -v -run=TestB ./..."),
    (
        "node --test --test-name-pattern foo",
        "node --test --test-name-pattern=bar",
    ),
    ("make test", "make test -s"),
    ("gradle check", "gradle check --console=plain"),
    ("mvn verify", "mvn verify --no-transfer-progress"),
    ("npm run lint", "npm run lint --silent"),
    ("npm ls --depth=0", "npm ls --json"),
    ("pnpm test", "pnpm test --verbose"),
    ("yarn run build", "yarn run build --silent"),
    ("bun test", "bun test --verbose"),
    ("ruff check src", "ruff check -q src"),
    ("eslint src", "eslint --quiet src"),
    ("mypy src", "mypy --no-pretty src"),
    ("black --check src", "black --check -q src"),
    ("prettier --check src", "prettier --check --no-color src"),
    (
        "gh pr diff 42 -R org/repo",
        "gh pr diff 42 --name-only --repo org/repo",
    ),
    (
        "gh pr checks 42 -R org/repo",
        "gh pr checks 42 --required -R org/repo",
    ),
    (
        "gh issue view 3 -R org/repo",
        "gh issue view 3 -c -R org/repo",
    ),
    (
        "glab mr diff 42 -R org/repo",
        "glab mr diff 42 --repo org/repo --raw",
    ),
    ("docker ps", "docker ps -aq"),
    ("docker logs --tail 20 api", "docker logs --tail 30 api"),
];

#[test]
fn paired_commands_share_only_known_variable_arguments() {
    for &(left, right) in PAIRS {
        let first = Recipe::parse(left).unwrap_or_else(|| panic!("missing recipe for {left}"));
        assert_eq!(Recipe::parse(right), Some(first), "{left} vs {right}");
    }
    for (a, b) in [
        ("git diff", "git diff --cached"),
        ("git diff", "git status"),
        ("git log HEAD", "git log other"),
        ("git show HEAD", "git show main"),
        ("git log -1", "git log -1 | head"),
        ("gh pr diff 1 -R org/repo", "gh pr diff 2 -R org/repo"),
        ("gh pr diff 1 -R org/repo", "gh pr diff 1 -R org/other"),
        ("gh pr diff 1 -R org/repo", "gh pr checks 1 -R org/repo"),
        ("grep x src", "grep -r x src"),
        ("rg -g '*.rs' x src", "rg -g '*.md' x src"),
        ("make test", "make check"),
        ("rg foo src", "rg foo docs"),
        ("rg --files src", "rg foo src"),
        ("cat a", "cat b"),
        ("cargo test --locked", "cargo test"),
        ("cargo test --lib", "cargo test --workspace"),
        ("cargo test -p api", "cargo test -p cli"),
        ("cargo check", "cargo build"),
        ("npm run build", "npm run lint"),
        ("npm run test", "pnpm run test"),
        ("pytest src", "python3 -m pytest src"),
        ("docker logs api", "docker logs other"),
        ("go test ./...", "go test ./pkg"),
    ] {
        assert_ne!(Recipe::parse(a), Recipe::parse(b), "{a} vs {b}");
    }
}

#[test]
fn unknown_flags_shell_effects_and_external_paths_never_form_a_family() {
    for text in [
        "git -c core.pager=custom log",
        "git -C other status",
        "git log --output=out",
        "git diff --ext-diff",
        "git branch -D old",
        "git worktree remove dir",
        "git push",
        "gh pr merge 42 -R org/repo",
        "gh pr diff 42",
        "gh pr diff 42 -R host/org/repo",
        "gh pr diff 42 -R org/repo -R org/other",
        "gh pr view 42 -R org/repo --web",
        "glab mr diff 42 -R https://host/org/repo",
        "make test SHELL=tool",
        "gradle check --init-script helper",
        "mvn verify -f other",
        "rg -g *.rs x src",
        "rg -g '*.rs'*.md x src",
        "rg -g '**/key.pem' x src",
        "find src -name *.rs",
        "find src -name '*.rs' -exec tool",
        "git add -- file",
        "git log | head -2 extra",
        "git status | sh",
        "git diff > file",
        "ls && pwd",
        "ls || ls",
        "git status\nls",
        "cat $(echo a)",
        "cat $HOME/data",
        "cat ../secret",
        "cat /tmp/file",
        "cat .env",
        "head -n 5 src/key.pem",
        "ls ~/.ssh",
        "sed -i 's/a/b/' src/a.rs",
        "find . -delete",
        "find . -exec echo",
        "rg --pre tool x src",
        "rg --hidden abc .",
        "rg -L secret .",
        "fd -x tool a src",
        "jq -f script data",
        "jq env src/data",
        "env rg x src",
        "PATH=x git status",
        "cargo test --config file",
        "cargo fmt",
        "cargo run",
        "cargo build --target-dir x",
        "cargo test -- --ignored",
        "go test -exec helper",
        "pytest -p plugin",
        "pytest --collect-only",
        "python3 -c print",
        "npm run deploy",
        "npm test -- --update",
        "npm install",
        "node --test --require plugin",
        "ruff check --fix src",
        "prettier --write src",
        "docker run image",
        "docker logs --follow api",
        "ssh host",
        "curl https://example.org",
    ] {
        assert!(Recipe::parse(text).is_none(), "{text}");
    }
}

fn harness(f: &TestFixture, answer: PermissionDecision) -> (BashTool, Arc<AtomicUsize>) {
    let (interaction, mut rx) = InteractionService::new();
    let service = Arc::new(interaction);
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let responder = Arc::downgrade(&service);
    tokio::spawn(async move {
        while let Some(InteractionRequest::Permission {
            request_id, scope, ..
        }) = rx.recv().await
        {
            seen.fetch_add(1, Ordering::SeqCst);
            let decision = if scope.family().is_some() {
                answer.clone()
            } else {
                PermissionDecision::Deny
            };
            let Some(service) = responder.upgrade() else {
                break;
            };
            service
                .respond(request_id, InteractionOutcome::Permission(decision))
                .await
                .unwrap();
        }
    });
    let mut tool = BashTool::new(
        f.project_root.clone(),
        f.permissions.clone(),
        f.read_tracker.clone(),
        service,
    );
    tool.sandbox = CommandSandbox::new(SandboxBackend::test_seatbelt(), &f.project_root);
    tool.sandbox.set_enabled(true);
    tool.sandbox.set_deny_network(true);
    (tool, count)
}

async fn prepare(tool: &BashTool, command: &str) -> PreparedCommand {
    let args: BashArgs = serde_json::from_value(json!({"command":command})).unwrap();
    tool.prepare_command(&args).await.unwrap()
}

async fn approve(tool: &BashTool, command: &str) -> anyhow::Result<()> {
    let prepared = prepare(tool, command).await;
    let choice = tool.authorize_prepared(&prepared, None).await?;
    if let CommandDecision::Similar(key) = choice.decision {
        tool.validate_family(&prepared, &key).await?;
    }
    Ok(())
}

#[tokio::test]
async fn each_family_prompts_once_across_real_preparation_and_policy() {
    let f = TestFixture::new();
    std::fs::create_dir_all(f.project_root.join("src")).unwrap();
    for file in ["src/a.rs", "src/data.json"] {
        std::fs::write(f.project_root.join(file), "data").unwrap();
    }
    for &(first, second) in PAIRS {
        let (tool, count) = harness(&f, PermissionDecision::AllowSimilar);
        f.permissions.clear_session();
        if first.starts_with("gh ") || first.starts_with("glab ") {
            tool.sandbox.set_deny_network(false);
        }
        for cmd in [first, second] {
            approve(&tool, cmd)
                .await
                .unwrap_or_else(|e| panic!("{cmd}: {e}"));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1, "{first} vs {second}");
        assert_eq!(f.permissions.user_rules().len(), 1);
    }
}

#[tokio::test]
async fn forge_variants_require_open_network_and_never_raise_the_level() {
    for level in ApprovalLevel::ALL {
        let f = TestFixture::new();
        let (tool, count) = harness(&f, PermissionDecision::AllowSimilar);
        tool.yolo_mode.set_level(level);
        let cmd = "gh pr diff 42 -R org/repo";
        let prepared = prepare(&tool, cmd).await;
        assert!(tool.command_family(&prepared).await.is_none());
        tool.sandbox.set_deny_network(false);
        approve(&tool, cmd).await.unwrap();
        approve(&tool, "gh pr diff 42 -R org/repo --name-only")
            .await
            .unwrap();
        approve(&tool, "gh pr diff 42 -R org/other --name-only")
            .await
            .unwrap();
        // Reading a pull request asks at the strictest level only.
        let prompts = if level == ApprovalLevel::Ask { 2 } else { 0 };
        assert_eq!(count.load(Ordering::SeqCst), prompts, "{level:?}");
        tool.sandbox.set_enabled(false);
        assert!(tool.command_family(&prepared).await.is_none());
    }
}

#[tokio::test]
async fn all_five_levels_keep_their_thresholds_and_exact_answers_do_not_expand() {
    for level in ApprovalLevel::ALL {
        for (decision, expected) in [
            (PermissionDecision::AllowSimilar, 1),
            (PermissionDecision::AllowMatching, 2),
            (PermissionDecision::AllowOnce, 2),
        ] {
            let f = TestFixture::new();
            let (tool, count) = harness(&f, decision);
            tool.yolo_mode.set_level(level);
            let (a, b) = tokio::join!(
                approve(&tool, "cargo test first"),
                approve(&tool, "cargo test second")
            );
            a.unwrap();
            b.unwrap();
            let prompts = if level >= ApprovalLevel::Balanced {
                0
            } else {
                expected
            };
            assert_eq!(count.load(Ordering::SeqCst), prompts, "{level:?}");
        }
    }
}

#[tokio::test]
async fn family_is_revocable_and_cannot_override_command_or_sandbox_policy() {
    let f = TestFixture::new();
    let (tool, count) = harness(&f, PermissionDecision::AllowSimilar);
    approve(&tool, "git log -2").await.unwrap();
    let key = f.permissions.user_rules()[0].pattern.clone();
    let candidate = prepare(&tool, "git log -10").await;
    tool.validate_family(&candidate, &key).await.unwrap();
    assert!(f.permissions.remove_session_rule(&key));
    assert!(tool.validate_family(&candidate, &key).await.is_err());
    approve(&tool, "git log -5").await.unwrap();
    tool.sandbox.set_deny_network(false);
    tool.sandbox.set_deny_network(true);
    approve(&tool, "git log -10").await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
    f.permissions
        .add_session_rule("git log -1", Permission::Deny);
    assert!(approve(&tool, "git log -1").await.is_err());
    assert_eq!(count.load(Ordering::SeqCst), 3);
    f.permissions
        .add_session_rule("git log -4", Permission::Ask);
    assert!(approve(&tool, "git log -4").await.is_err());
    assert_eq!(count.load(Ordering::SeqCst), 4);
    for mode in ["escape_sandbox", "interactive", "run_in_background"] {
        let args = serde_json::from_value(json!({"command":"git log -8", (mode):true})).unwrap();
        let prepared = tool.prepare_command(&args).await.unwrap();
        assert!(tool.command_family(&prepared).await.is_none());
    }
    tool.sandbox.set_enabled(false);
    assert!(
        tool.command_family(&prepare(&tool, "cargo test smoke").await)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn changing_directories_or_leaving_the_level_invalidates_reuse() {
    let f = TestFixture::new();
    let (tool, count) = harness(&f, PermissionDecision::AllowSimilar);
    std::fs::create_dir(f.project_root.join("other")).unwrap();
    approve(&tool, "git log -2").await.unwrap();
    let args = serde_json::from_value(json!({"command":"git log -3", "workdir":"other"})).unwrap();
    let other = tool.prepare_command(&args).await.unwrap();
    assert_ne!(other.cwd, f.project_root);
    tool.authorize_prepared(&other, None).await.unwrap();
    approve(&tool, "git log -4").await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    tool.yolo_mode.set_level(ApprovalLevel::Conservative);
    tool.yolo_mode.set_level(ApprovalLevel::Ask);
    approve(&tool, "git log -5").await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn real_file_reads_reuse_only_the_selected_target() {
    let f = TestFixture::new();
    let (tool, count) = harness(&f, PermissionDecision::AllowSimilar);
    tool.sandbox.set_enabled(false);
    for path in ["one", "two"] {
        std::fs::write(f.project_root.join(path), "first\nsecond\n").unwrap();
    }
    for cmd in ["head -1 one", "tail -1 one", "wc -l one", "cat two"] {
        tool.execute(json!({"command":cmd})).await.unwrap();
    }
    assert_eq!(count.load(Ordering::SeqCst), 2);
    #[cfg(unix)]
    {
        std::fs::remove_file(f.project_root.join("one")).unwrap();
        std::os::unix::fs::symlink("two", f.project_root.join("one")).unwrap();
        assert!(
            tool.execute(json!({"command":"head -2 one"}))
                .await
                .is_err()
        );
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }
}
