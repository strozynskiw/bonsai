pub(super) use super::super::{ReadApproval, tests::harness};
use super::*;
use crate::sandbox::NetworkMode;
use crate::tool::{ApprovalLevel, bash::BashArgs, test_utils::TestFixture};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;

const PR: &str = "gh pr view 42 -R org/repo --json number,title,state,headRefName";
const CONFIG: &str = "[core]\nrepositoryformatversion = 0\nbare = false\n[remote \"origin\"]\nurl = https://github.com/org/repo.git\nfetch = +refs/heads/*:refs/remotes/origin/*\n";

fn checkout(f: &TestFixture) -> std::path::PathBuf {
    let cwd = f.project_root.canonicalize().unwrap();
    std::fs::create_dir(cwd.join(".git")).unwrap();
    std::fs::write(cwd.join(".git/config"), CONFIG).unwrap();
    cwd
}

pub(super) async fn prepare(tool: &BashTool, command: &str) -> PreparedCommand {
    let args: BashArgs =
        serde_json::from_value(json!({"command":command,"escape_sandbox":true})).unwrap();
    tool.prepare_command(&args).await.unwrap()
}

#[tokio::test]
async fn metadata_limits_endpoints_and_projects_only_requested_fields() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    let lookup = github::View::parse(
        "pr",
        &[
            "42",
            "-R",
            "org/repo",
            "--json",
            "number,title,state,headRefName",
        ],
        &cwd,
    )
    .await
    .unwrap();
    for args in [
        vec!["42"],
        vec!["https://github.com/org/repo/pull/42"],
        vec!["--repo", "org/repo", "42"],
    ] {
        assert_eq!(
            github::View::parse("pr", &args, &cwd).await.unwrap().url,
            lookup.url
        );
    }
    assert_eq!(
        lookup.url.as_str(),
        "https://api.github.com/repos/org/repo/pulls/42"
    );
    let payload = json!({"number":42, "title":"Update", "html_url":"url", "merged":true, "head":{"ref":"fix"}, "body":"unrequested"});
    let out = lookup.render(payload.to_string().as_bytes()).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        json!({"number":42,"title":"Update","state":"MERGED","headRefName":"fix"})
    );
    assert!(lookup.render(b"{}").is_err());

    let npm = npm::package(&["react@19.0.0", "version", "--json"]).unwrap();
    assert_eq!(npm.url.as_str(), "https://registry.npmjs.org/react/19.0.0");
    let data = br#"{"name":"react","version":"19.0.0","repository":{"url":"https://example.com"}}"#;
    assert_eq!(npm.render(data).unwrap(), r#""19.0.0""#);
    let npm = npm::package(&["react", "repository.url"]).unwrap();
    assert_eq!(npm.url.as_str(), "https://registry.npmjs.org/react/latest");
    assert_eq!(npm.render(data).unwrap(), "https://example.com");
    std::fs::write(cwd.join(".npmrc"), "registry=https://private.example").unwrap();
    assert!(Operation::parse("npm view internal", &cwd).await.is_none());
}

#[tokio::test]
async fn rejects_shell_features_nonpublic_sources_and_side_effects() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    for command in [
        "gh pr view",
        "gh pr view HEAD",
        "gh pr view 42 --web",
        "gh pr view 42 --comments",
        "gh pr view 42 --jq .url",
        "gh pr view 42 --json files",
        "gh pr view 42 -R org/../repo",
        "gh pr view 42 -R internal.host/org/repo",
        "gh pr view https://github.com.fake/org/repo/pull/42",
        "gh issue view 1 -R org/repo --web",
        "gh issue view 1 -R org/repo --json headRefName",
        "gh issue view https://github.com/org/repo/pull/42",
        "gh issue view https://github.com/org/repo/issues/42 -R org/other",
        "gh repo view owner/repo --json viewerPermission",
        "gh repo view evil.example/org/repo",
        "gh repo view https://api.github.com/org/repo",
        "gh release view ../tag",
        "gh release view -R org/repo --json assets",
        "gh release download v2",
        "npm show @private/app",
        "npm v demo --registry https://evil.example",
        "npm show demo versions version",
        "npm view react@19.0.0 versions",
        "npm view @private/app",
        "npm view file:foo",
        "npm view ../repo",
        "npm view react@beta",
        "npm view react --registry https://evil.example",
        "npm view react | cat",
        "npm view react > out",
        "npm info $NAME",
        "npm view react\npwd",
        "npm install react",
        "npm view react && npm publish",
        "git ls-remote",
        "git ls-remote origin --upload-pack",
        "git ls-remote --upload-pack command origin",
        "git ls-remote --server-option command origin",
        "git ls-remote origin refs/../main",
        "git ls-remote origin main:other",
        "git ls-remote other",
        "git ls-remote file:///tmp/repo",
        "git ls-remote git@github.com:org/repo.git",
        "git ls-remote https://token@github.com/org/repo.git",
        "git ls-remote https://github.com.evil.example/org/repo",
        "git ls-remote https://github.com/org/repo/path",
        "git ls-remote https://github.com/org/repo && echo extra",
        "git fetch other",
        "git fetch --prune",
        "git fetch --all",
        "git fetch --tags",
        "git fetch origin main:master",
        "git fetch --upload-pack foo",
        "git fetch origin -x",
        "git fetch origin feature/../fix",
        "git fetch origin HEAD ; pwd",
        "git fetch https://github.com/org/repo",
        "cargo fetch --config reg",
        "cargo fetch --manifest-path other/Cargo.toml",
        "cargo fetch --offline",
        "cargo fetch --target wasm32-unknown-unknown",
        "cargo fetch && cargo build",
        "cargo install rg",
    ] {
        assert!(Operation::parse(command, &cwd).await.is_none(), "{command}");
    }
}

#[tokio::test]
async fn fetch_only_accepts_a_plain_single_origin() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    if Path::new("/usr/bin/git").is_file() {
        for command in [
            "git fetch",
            "git fetch origin",
            "git fetch --no-tags origin feature/fix",
            "git fetch --quiet --no-recurse-submodules",
        ] {
            let op = Operation::parse(command, &cwd).await.unwrap();
            assert_eq!(op.destination().as_str(), "https://github.com/org/repo.git");
        }
    }
    for url in [
        "git@github.com:org/repo.git",
        "https://u@github.com/org/repo",
        "https://github.com.fake/org/repo",
        "https://127.0.0.1/org/repo",
        "https://github.com/org/repo?secret",
        "file:///tmp/a",
        "ext::helper",
    ] {
        std::fs::write(
            cwd.join(".git/config"),
            CONFIG.replace("https://github.com/org/repo.git", url),
        )
        .unwrap();
        assert!(git::origin(&cwd).await.is_none(), "{url}");
    }
    for extra in [
        "[include]\npath = other",
        "[credential]\nhelper = helper",
        "[remote \"backup\"]\nurl = https://github.com/a/b",
        "[core]\nhooksPath = tools",
        "[url \"https://example.org\"]\ninsteadOf = https://github.com",
        "uploadpack = script",
    ] {
        std::fs::write(cwd.join(".git/config"), format!("{CONFIG}{extra}")).unwrap();
        assert!(git::origin(&cwd).await.is_none(), "{extra}");
    }
    std::fs::write(
        cwd.join(".git/config"),
        CONFIG.replace("github.com", "gitlab.com"),
    )
    .unwrap();
    assert_eq!(
        git::origin(&cwd).await.unwrap().domain(),
        Some("gitlab.com")
    );
    assert!(Operation::parse("gh pr view 42", &cwd).await.is_none());
    std::fs::write(cwd.join(".gitmodules"), "").unwrap();
    assert!(Operation::parse("git fetch", &cwd).await.is_none());
}

#[tokio::test]
async fn first_service_exception_respects_all_levels_network_and_context() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    let (tool, count, _) = harness(&f, PermissionDecision::Deny);
    let web = tool.scoped_http.as_ref().unwrap();
    let mut cases = vec![
        (PR, Operation::parse(PR, &cwd).await.unwrap()),
        (
            "npm view react version",
            Operation::Npm(npm::package(&["react", "version"]).unwrap()),
        ),
    ];
    for command in [
        "gh issue view 42",
        "gh repo view org/repo",
        "gh release view -R org/repo",
    ] {
        cases.push((command, Operation::parse(command, &cwd).await.unwrap()));
    }
    if Path::new("/usr/bin/git").is_file() {
        let command = "git ls-remote --tags origin";
        cases.push((command, Operation::parse(command, &cwd).await.unwrap()));
    }
    if let Some(fetch) = Operation::parse("git fetch origin", &cwd).await {
        cases.push(("git fetch origin", fetch));
    }
    for (command, op) in cases {
        let p = prepare(&tool, command).await;
        assert!(tool.automatic_context(&p, None));
        assert!(tool.sandbox.process_network_denied());
        for level in ApprovalLevel::ALL {
            tool.yolo_mode.set_level(level);
            for mode in [NetworkMode::Auto, NetworkMode::Deny, NetworkMode::Allow] {
                tool.sandbox.set_network_mode(mode);
                let policy = tool.public_policy(web, &p, &op);
                let automatic = mode == NetworkMode::Auto
                    && matches!(level, ApprovalLevel::AutoAccept | ApprovalLevel::Yolo);
                assert_eq!(
                    tool.public_allowed(&policy, &op, ReadApproval::Automatic),
                    automatic,
                    "{command} {mode:?} {level:?}"
                );
            }
            tool.sandbox.set_network_mode(NetworkMode::Auto);
        }
        let context = ToolExecutionContext::new("mock".into(), Arc::new(crate::output::StdoutSink))
            .with_origin("child");
        assert!(
            tool.try_public_command(web, &p, Some(&context))
                .await
                .unwrap()
                .is_none()
        );
        assert!(tool.escape_requires_prompt(&cwd, command));
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(!tool.sandbox.auto_https_host("api.github.com"));
    assert!(!tool.sandbox.auto_service_host("evil.github.com"));
}

#[tokio::test]
async fn explicit_rules_take_priority_even_on_yolo() {
    for level in [ApprovalLevel::AutoAccept, ApprovalLevel::Yolo] {
        for rule in ["gh *", "api.github.com", "github.com"] {
            let f = TestFixture::new();
            let (tool, count, domains) = harness(&f, PermissionDecision::Deny);
            tool.yolo_mode.set_level(level);
            tool.sandbox.set_network_mode(NetworkMode::Auto);
            let manager = if rule == "gh *" {
                &tool.permissions
            } else {
                &domains
            };
            let web = tool.scoped_http.as_ref().unwrap();
            let p = prepare(&tool, PR).await;
            manager.add_session_rule(rule, Permission::Ask);
            let err = tool.try_public_command(web, &p, None).await.unwrap_err();
            assert!(err.to_string().contains("declined"), "{err}");
            manager.add_session_rule(rule, Permission::Deny);
            let err = tool.try_public_command(web, &p, None).await.unwrap_err();
            assert!(err.to_string().contains("denied"), "{err}");
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert!(tool.sandbox.process_network_denied());
        }
    }
}

#[tokio::test]
async fn cancelled_or_failed_lookup_cannot_grant_network_to_a_cli() {
    let f = TestFixture::new();
    let (tool, count, _) = harness(&f, PermissionDecision::Deny);
    tool.yolo_mode.set_level(ApprovalLevel::AutoAccept);
    tool.sandbox.set_network_mode(NetworkMode::Auto);
    let p = prepare(&tool, PR).await;
    let web = tool.scoped_http.as_ref().unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let context = ToolExecutionContext::new("mock".into(), Arc::new(crate::output::StdoutSink))
        .with_cancellation_token(cancel);
    let error = tool
        .try_public_command(web, &p, Some(&context))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    let key = tool.exception_key(&p.cwd, &format!("public:{PR}"), "public developer service");
    tool.confined_failures.record(&p.cwd, &key);
    assert!(
        tool.try_public_command(web, &p, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(tool.escape_requires_prompt(&p.cwd, PR));
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(tool.sandbox.process_network_denied());
}

#[cfg(target_os = "macos")]
async fn live_query(f: &TestFixture, command: &str, want: &str) {
    use crate::tool::Tool;
    let (tool, count, _) = harness(f, PermissionDecision::Deny);
    tool.yolo_mode.set_level(ApprovalLevel::AutoAccept);
    tool.sandbox.set_network_mode(NetworkMode::Auto);
    let out = tool
        .execute(json!({"command":command,"escape_sandbox":true}))
        .await
        .unwrap();
    assert!(
        matches!(out, ToolOutput::UntrustedContext { ref content, .. } if content.contains(want)),
        "{command}: {out:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(tool.sandbox.process_network_denied());
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires the public npm registry"]
async fn live_public_npm() {
    live_query(
        &TestFixture::new(),
        "npm show is-number versions --json",
        "7.0.0",
    )
    .await;
    live_query(
        &TestFixture::new(),
        "npm v is-number version license --json",
        "MIT",
    )
    .await;
    live_query(
        &TestFixture::new(),
        "npm view react@19.0.0 version",
        "19.0.0",
    )
    .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires remaining anonymous GitHub API quota"]
async fn live_public_github() {
    for (command, want) in [
        (
            "gh repo view octocat/Hello-World --json nameWithOwner",
            "octocat/Hello-World",
        ),
        (
            "gh issue view 12003 -R octocat/Hello-World --json number",
            "12003",
        ),
        (
            "gh release view v2.60.0 -R cli/cli --json tagName",
            "v2.60.0",
        ),
    ] {
        live_query(&TestFixture::new(), command, want).await;
    }
    live_query(
        &TestFixture::new(),
        "gh pr view 12025 -R octocat/Hello-World --json number",
        "12025",
    )
    .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "uses public Git HTTPS and the real macOS sandbox"]
async fn live_staged_git() {
    let f = TestFixture::new();
    let cwd = f.project_root.canonicalize().unwrap();
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("/usr/bin/git")
                .current_dir(&cwd)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--template=", "--quiet", "-b", "main"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/octocat/Hello-World.git",
    ]);
    live_query(
        &f,
        "git ls-remote --heads origin master",
        "refs/heads/master",
    )
    .await;
    assert!(!cwd.join(".git/FETCH_HEAD").exists());
    assert!(!cwd.join(".git/refs/remotes/origin/master").exists());
    live_query(&f, "git fetch origin master", "Fetched origin").await;
    git(&["rev-parse", "--verify", "refs/remotes/origin/master"]);
}
#[tokio::test]
async fn github_views_select_a_single_resource_and_compatible_fields() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    let lookup = |command| Operation::parse(command, &cwd);
    for (command, path, data, expected) in [
        (
            "gh issue view https://github.com/org/repo/issues/13 --json number,state,labels,author",
            "/issues/13",
            json!({"title":"test","number":13,"state":"closed","labels":[{"name":"fix","id":13}],"user":{"login":"alice","extra":false}}),
            json!({"number":13,"state":"CLOSED","labels":[{"name":"fix"}],"author":{"login":"alice"}}),
        ),
        (
            "gh repo view --json nameWithOwner,defaultBranchRef,visibility",
            "",
            json!({"full_name":"org/repo","private":false,"default_branch":"main","visibility":"public"}),
            json!({"nameWithOwner":"org/repo","defaultBranchRef":{"name":"main"},"visibility":"PUBLIC"}),
        ),
        (
            "gh release view -R org/repo --json tagName,isPrerelease",
            "/releases/latest",
            json!({"tag_name":"v3","draft":false,"prerelease":false}),
            json!({"tagName":"v3","isPrerelease":false}),
        ),
        (
            "gh release view v2.3.4 -R org/repo --json tagName",
            "/releases/tags/v2.3.4",
            json!({"tag_name":"v2.3.4","draft":false}),
            json!({"tagName":"v2.3.4"}),
        ),
    ] {
        let Some(Operation::Github(view)) = lookup(command).await else {
            panic!("{command}")
        };
        assert_eq!(
            view.url.as_str(),
            format!("https://api.github.com/repos/org/repo{path}")
        );
        let selected = view.render(data.to_string().as_bytes()).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&selected).unwrap(),
            expected
        );
    }
    let Some(Operation::Github(issue)) = lookup("gh issue view 13").await else {
        panic!()
    };
    assert!(
        issue
            .render(br#"{"number":13,"title":"other","pull_request":{}}"#)
            .is_err()
    );
    assert!(
        issue
            .render(br#"{"number":12,"title":"different issue"}"#)
            .is_err()
    );
}

#[test]
fn npm_list_and_release_views_do_not_mix_resources() {
    let list = npm::package(&["demo", "versions", "dist-tags.latest", "--json"]).unwrap();
    assert_eq!(list.url.as_str(), "https://registry.npmjs.org/demo");
    let out = list.render(br#"{"name":"demo","versions":{"1.10.0":{},"1.2.0":{}},"dist-tags":{"latest":"1.10.0"}}"#).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        json!({"versions":["1.2.0","1.10.0"],"dist-tags.latest":"1.10.0"})
    );
    let release = npm::package(&["--json", "demo@1.2.0", "version", "license"]).unwrap();
    assert_eq!(
        release.url.as_str(),
        "https://registry.npmjs.org/demo/1.2.0"
    );
    assert!(
        release
            .render(br#"{"name":"other","version":"1.2.0"}"#)
            .is_err()
    );
    assert!(
        release
            .render(br#"{"name":"demo","version":"1.2.1"}"#)
            .is_err()
    );
    assert!(npm::package(&["demo", "versions", "description"]).is_none());
    assert!(npm::package(&["demo@1.0.0", "dist-tags"]).is_none());
}

#[tokio::test]
async fn npm_aliases_respect_both_the_original_and_canonical_rules() {
    for alias in ["view", "show", "v", "info"] {
        let f = TestFixture::new();
        let (tool, _, _) = harness(&f, PermissionDecision::Deny);
        let web = tool.scoped_http.as_ref().unwrap();
        tool.yolo_mode.set_level(ApprovalLevel::Yolo);
        tool.sandbox.set_network_mode(NetworkMode::Auto);
        let command = format!("npm {alias} demo version");
        let p = prepare(&tool, &command).await;
        let op = Operation::Npm(npm::package(&["demo", "version"]).unwrap());
        tool.permissions
            .add_session_rule("npm view *", Permission::Ask);
        let policy = tool.public_policy(web, &p, &op);
        assert!(policy.explicit_ask);
        assert!(!tool.public_allowed(&policy, &op, ReadApproval::Automatic));
        tool.permissions
            .add_session_rule("npm view *", Permission::Deny);
        assert_eq!(tool.public_policy(web, &p, &op).verdict, GateVerdict::Deny);
        tool.permissions
            .add_session_rule(&format!("npm {alias} *"), Permission::Deny);
        assert_eq!(tool.public_policy(web, &p, &op).verdict, GateVerdict::Deny);
    }
}

#[tokio::test]
async fn git_reference_lookup_only_uses_the_validated_remote() {
    if !Path::new("/usr/bin/git").is_file() {
        return;
    }
    let f = TestFixture::new();
    let cwd = checkout(&f);
    for command in [
        "git ls-remote --heads origin main",
        "git ls-remote --symref origin HEAD",
        "git ls-remote --refs --tags https://github.com/org/repo.git v1.2.3",
    ] {
        let Some(Operation::GitRefs(query)) = Operation::parse(command, &cwd).await else {
            panic!("{command}")
        };
        assert_eq!(query.url.as_str(), "https://github.com/org/repo.git");
    }
    std::fs::write(
        cwd.join(".git/config"),
        format!("{CONFIG}[include]\npath=other"),
    )
    .unwrap();
    assert!(
        Operation::parse("git ls-remote origin HEAD", &cwd)
            .await
            .is_none()
    );
    let command = "git ls-remote https://gitlab.com/group/project.git HEAD";
    let p = Operation::parse(command, &cwd).await.unwrap();
    let (tool, _, domains) = harness(&f, PermissionDecision::Deny);
    tool.yolo_mode.set_level(ApprovalLevel::AutoAccept);
    tool.sandbox.set_network_mode(NetworkMode::Auto);
    domains.add_session_rule("gitlab.com", Permission::Deny);
    let prepared = prepare(&tool, command).await;
    let web = tool.scoped_http.as_ref().unwrap();
    assert_eq!(
        tool.public_policy(web, &prepared, &p).verdict,
        GateVerdict::Deny
    );
    assert!(tool.try_public_command(web, &prepared, None).await.is_err());
    assert!(tool.sandbox.process_network_denied());
}

#[cfg(unix)]
#[tokio::test]
async fn read_pipeline_reuses_destination_and_stage_rules_across_all_levels() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    let (tool, count, _) = harness(&f, PermissionDecision::Deny);
    let web = tool.scoped_http.as_ref().unwrap();
    let mut sources = vec![
        "curl -s https://docs.rs/serde/",
        "wget -qO- https://docs.python.org/3/",
        "xh --body https://doc.rust-lang.org/book/",
        PR,
        "gh repo view org/repo",
    ];
    if Path::new("/usr/bin/git").is_file() {
        sources.push("git ls-remote --heads origin");
    }
    for source in sources {
        for filter in ["head -5", "grep -i title | sort -u | tail -n 2", "wc -l"] {
            let command = format!("{source}|{filter}");
            let (op, pipeline) = Operation::request(&command, &cwd).await.unwrap();
            assert!(pipeline.filtered());
            let prepared = prepare(&tool, &command).await;
            for level in ApprovalLevel::ALL {
                tool.yolo_mode.set_level(level);
                for mode in [NetworkMode::Auto, NetworkMode::Deny, NetworkMode::Allow] {
                    tool.sandbox.set_network_mode(mode);
                    let policy = tool.public_policy(web, &prepared, &op);
                    assert_eq!(
                        tool.public_allowed(&policy, &op, ReadApproval::Automatic),
                        level >= ApprovalLevel::AutoAccept && mode == NetworkMode::Auto,
                        "{command}: {level:?} {mode:?}"
                    );
                }
            }
        }
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(tool.permissions.user_rules().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn pipeline_asks_or_stops_before_io_even_for_middle_stages_aliases_and_domains() {
    for level in [ApprovalLevel::AutoAccept, ApprovalLevel::Yolo] {
        let command = "curl -s https://docs.rs/serde/ | grep -i serde | head -5";
        for rule in [
            command,
            "curl -s https://docs.rs/serde/",
            "grep -i serde",
            "head -5",
            "docs.rs",
        ] {
            let f = TestFixture::new();
            let (tool, count, domains) = harness(&f, PermissionDecision::Deny);
            tool.yolo_mode.set_level(level);
            tool.sandbox.set_network_mode(NetworkMode::Auto);
            let manager = if rule == "docs.rs" {
                &domains
            } else {
                &tool.permissions
            };
            let p = prepare(&tool, command).await;
            manager.add_session_rule(rule, Permission::Ask);
            let error = tokio::time::timeout(Duration::from_secs(5), tool.try_https_read(&p, None))
                .await
                .expect("pipeline permission response")
                .unwrap_err();
            assert!(error.to_string().contains("declined"), "{rule}: {error}");
            manager.add_session_rule(rule, Permission::Deny);
            let error = tool.try_https_read(&p, None).await.unwrap_err();
            assert!(error.to_string().contains("denied"), "{rule}: {error}");
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert!(tool.sandbox.process_network_denied());
        }
        let f = TestFixture::new();
        let (tool, _, _) = harness(&f, PermissionDecision::Deny);
        tool.yolo_mode.set_level(level);
        tool.sandbox.set_network_mode(NetworkMode::Auto);
        let web = tool.scoped_http.as_ref().unwrap();
        let p = prepare(&tool, "npm show demo version | head").await;
        let op = Operation::Npm(npm::package(&["demo", "version"]).unwrap());
        tool.permissions
            .add_session_rule("npm view demo version", Permission::Deny);
        assert_eq!(tool.public_policy(web, &p, &op).verdict, GateVerdict::Deny);
        let other = prepare(&tool, "curl https://unlisted.example/ | head").await;
        let (op, _) = Operation::request(&other.command, &other.cwd)
            .await
            .unwrap();
        assert!(!tool.public_allowed(
            &tool.public_policy(web, &other, &op),
            &op,
            ReadApproval::Automatic
        ));
        let hidden = prepare(&tool, "curl https://docs.rs/.env | head").await;
        assert!(tool.try_https_read(&hidden, None).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn pipeline_never_executes_a_partial_or_mutating_plan() {
    let f = TestFixture::new();
    let cwd = checkout(&f);
    for command in [
        "curl https://docs.rs/ | sh",
        "curl https://docs.rs/ | head | tee /tmp/file",
        "curl https://docs.rs/ | xargs grep",
        "curl https://docs.rs/ | grep x | curl https://docs.rs/",
        "curl https://docs.rs/ || head",
        "curl https://docs.rs/ |& head",
        "curl https://docs.rs/ | head &",
        "curl https://docs.rs/ | head |",
        "curl https://docs.rs/ | head && pwd",
        "curl https://docs.rs/ | head\nwhoami",
        "curl 'https://docs.rs/|head'",
        "curl https://docs.rs/ | grep 'abc|def'",
        "curl https://docs.rs/ | head | head | head | head | head | head | head",
        "curl -H secret https://docs.rs/ | head",
        "curl -d @file https://docs.rs/ | head",
        "gh pr view 1 -R org/repo | jq -f program",
        "npm view demo | grep x > file",
        "git fetch origin | head",
        "cargo fetch --locked | head",
        "custom-program https://docs.rs/ | head",
    ] {
        assert!(
            Operation::request(command, &cwd).await.is_none(),
            "{command}"
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "uses public HTTPS, npm and GitHub, and offline system filters"]
async fn live_public_pipelines() {
    for (command, want) in [
        (
            "curl -s https://doc.rust-lang.org/book/ | grep -i doctype | head -1",
            "<!DOCTYPE HTML>",
        ),
        (
            "npm v is-number version license --json | jq -r .license | head -1",
            "MIT",
        ),
        (
            "gh repo view octocat/Hello-World --json nameWithOwner | jq -r .nameWithOwner",
            "octocat/Hello-World",
        ),
        (
            "git ls-remote --heads https://github.com/octocat/Hello-World.git master | cut -f 2",
            "refs/heads/master",
        ),
    ] {
        live_query(&TestFixture::new(), command, want).await;
    }
}
