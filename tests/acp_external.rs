//! Drive the outbound client through an actual process boundary and OS sandbox.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
    home: PathBuf,
    marker: String,
}

fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("/usr/bin/git")
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args([
                "-c",
                "user.name=Fake",
                "-c",
                "user.email=fake@example.invalid"
            ])
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    );
}

fn output(result: Output, success: bool) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.status.success(), success, "{text}");
    text
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let home = base.join("state");
        fs::create_dir(&repo).unwrap();
        fs::create_dir(&home).unwrap();
        let program = base.join("my reviewer");
        fs::write(&program, include_bytes!("fixtures/acp-reviewer.sh")).unwrap();
        fs::set_permissions(program, fs::Permissions::from_mode(0o700)).unwrap();
        git(&repo, &["init", "-q"]);
        fs::write(repo.join("counter.rs"), "old\n").unwrap();
        git(&repo, &["add", "counter.rs"]);
        git(&repo, &["commit", "-qm", "base"]);
        fs::write(
            repo.join("counter.rs"),
            "old\nnew\nghp_123456789012345678901234567890123456\n",
        )
        .unwrap();
        git(&repo, &["add", "counter.rs"]);
        fs::write(repo.join("counter.rs"), "unstaged\n").unwrap();
        fs::write(repo.join("untracked.txt"), "super-secret").unwrap();
        let marker = base.file_name().unwrap().to_string_lossy().to_string();
        Self {
            dir,
            repo,
            home,
            marker,
        }
    }

    fn configure(&self, mode: &str, seconds: u64) {
        let program = self.dir.path().canonicalize().unwrap().join("my reviewer");
        fs::write(self.home.join("reviewers.toml"), format!(
            "[reviewers.local]\nexecutable = {program:?}\nargs = [{mode:?}, {:?}, '$(touch pwned)', {:?}]\ntimeout_seconds = {seconds}\n",
            self.repo, self.marker)).unwrap();
    }

    fn command(&self, approval: Option<&str>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bonsai"));
        cmd.current_dir(&self.repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("BONSAI_HOME", &self.home)
            .env("HOME", self.dir.path())
            .env("OPENAI_API_KEY", "super-secret")
            .args(["review", "external", "local", "--scope", "staged"]);
        if let Some(code) = approval {
            cmd.args(["--approve", code]);
        }
        cmd.args(["--question", "Check boundary"]);
        cmd
    }

    fn preview(&self) -> String {
        let text = output(self.command(None).output().unwrap(), true);
        for expected in ["Nothing sent", "REDACTED", "Check boundary", "+new"] {
            assert!(text.contains(expected), "{text}");
        }
        for forbidden in ["super-secret", "untracked.txt", "unstaged", "ghp_"] {
            assert!(!text.contains(forbidden), "{text}");
        }
        text.split_once("--approve ")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    }

    fn run(&self, code: &str, success: bool) -> String {
        output(self.command(Some(code)).output().unwrap(), success)
    }

    fn scratch(&self) -> Option<PathBuf> {
        fs::read_dir("/tmp")
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("bonsai-review-")
                    && e.path()
                        .join(&self.marker)
                        .metadata()
                        .is_ok_and(|meta| meta.len() > 0)
            })
            .map(|e| e.path())
    }
}

fn sandbox_available() -> bool {
    // CI containers often explicitly disable user namespaces. In that case
    // verify refusal instead of relaxing isolation or executing unsandboxed.
    #[cfg(target_os = "linux")]
    if !Command::new("/usr/bin/bwrap")
        .args([
            "--unshare-all",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--",
            "/usr/bin/true",
        ])
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let fixture = Fixture::new();
        fixture.configure("normal", 5);
        let error = fixture.run(&fixture.preview(), false);
        assert!(
            error.contains("isolated reviewer")
                || error.contains("reviewer exited")
                || error.contains("Broken pipe"),
            "{error}"
        );
        return false;
    }
    true
}

#[test]
fn preview_is_required_and_bound_to_program_question_scope_and_diff() {
    let fixture = Fixture::new();
    fixture.configure("normal", 5);
    let code = fixture.preview();
    assert!(
        fixture
            .run("wrong", false)
            .contains("approval does not match")
    );
    fixture.configure("bad", 5);
    assert!(
        fixture
            .run(&code, false)
            .contains("approval does not match")
    );
    fixture.configure("normal", 5);
    let changed = output(
        fixture.command(Some(&code)).arg("again").output().unwrap(),
        false,
    );
    assert!(changed.contains("approval does not match"));
    fs::write(fixture.repo.join("counter.rs"), "different\n").unwrap();
    git(&fixture.repo, &["add", "counter.rs"]);
    assert!(
        fixture
            .run(&code, false)
            .contains("approval does not match")
    );
    fs::write(fixture.repo.join("counter.rs"), "a".repeat(60 * 1024)).unwrap();
    git(&fixture.repo, &["add", "counter.rs"]);
    assert!(output(fixture.command(None).output().unwrap(), false).contains("50 KiB"));
}

#[test]
fn runtime_assets_are_opt_in_and_read_only() {
    let fixture = Fixture::new();
    let runtime = fixture.home.join("reviewers").join("local");
    fs::create_dir_all(&runtime).unwrap();
    fs::write(runtime.join("model"), "offline").unwrap();
    let program = fixture
        .dir
        .path()
        .canonicalize()
        .unwrap()
        .join("my reviewer");
    let write_config = |folder: &Path| {
        fs::write(fixture.home.join("reviewers.toml"), format!(
            "[reviewers.local]\nexecutable={program:?}\nruntime_dir={folder:?}\nargs=['runtime', {:?}, '$(touch pwned)', {:?}, {runtime:?}]\n",
            fixture.repo, fixture.marker)).unwrap();
    };
    write_config(&fixture.repo);
    assert!(output(fixture.command(None).output().unwrap(), false).contains("dedicated directory"));
    if !sandbox_available() {
        return;
    }
    write_config(&runtime);
    assert!(fixture.run(&fixture.preview(), true).contains("[in diff]"));
    assert_eq!(
        fs::read_to_string(runtime.join("model")).unwrap(),
        "offline"
    );
}

#[tokio::test]
async fn hard_session_budgets_block_unmetered_external_work() {
    use sqlx::Connection;
    let fixture = Fixture::new();
    fixture.configure("normal", 5);
    let code = fixture.preview();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(fixture.home.join("bonsai.db"))
        .create_if_missing(true);
    let mut db = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE user_preferences(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        .execute(&mut db)
        .await
        .unwrap();
    for key in ["max_session_billed_tokens", "max_session_cost_micros"] {
        sqlx::query("INSERT OR REPLACE INTO user_preferences VALUES ('run_budget_json', ?)")
            .bind(serde_json::json!({key: 1000}).to_string())
            .execute(&mut db)
            .await
            .unwrap();
        let error = fixture.run(&code, false);
        assert!(error.contains("hard token or cost budget"), "{error}");
    }
}

#[test]
fn scope_selects_tracked_worktree_or_last_commit_and_binds_approval() {
    let fixture = Fixture::new();
    fixture.configure("normal", 5);
    let code = fixture.preview();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bonsai"));
        cmd.current_dir(&fixture.repo)
            .env_clear()
            .env("BONSAI_HOME", &fixture.home)
            .args(["review", "external", "local"]);
        cmd
    };
    let changes = output(command().output().unwrap(), true);
    assert!(
        changes.contains("+unstaged") && !changes.contains("untracked.txt"),
        "{changes}"
    );
    let last = output(command().args(["--scope", "last"]).output().unwrap(), true);
    assert!(
        last.contains("+old") && !last.contains("+unstaged"),
        "{last}"
    );
    let denied = output(
        command()
            .args(["--approve", &code, "--question", "Check boundary"])
            .output()
            .unwrap(),
        false,
    );
    assert!(denied.contains("approval does not match"), "{denied}");
}

#[test]
fn preview_never_runs_repository_clean_or_process_filters() {
    let fixture = Fixture::new();
    fixture.configure("normal", 5);
    fs::write(fixture.repo.join(".gitattributes"), "*.rs filter=probe\n").unwrap();
    for key in ["filter.probe.clean", "filter.probe.process"] {
        git(&fixture.repo, &["config", key, "touch filter-ran && cat"]);
        let mut command = Command::new(env!("CARGO_BIN_EXE_bonsai"));
        command
            .current_dir(&fixture.repo)
            .env_clear()
            .env("BONSAI_HOME", &fixture.home)
            .args(["review", "external", "local"]);
        let error = output(command.output().unwrap(), false);
        assert!(error.contains("Git filters"), "{error}");
        fixture.preview();
        output(command.args(["--scope", "last"]).output().unwrap(), true);
        assert!(!fixture.repo.join("filter-ran").exists());
        git(&fixture.repo, &["config", "--unset", key]);
    }
}

#[test]
fn project_cannot_supply_a_reviewer() {
    let fixture = Fixture::new();
    fs::write(
        fixture.repo.join(".env"),
        format!("BONSAI_HOME={}", fixture.repo.display()),
    )
    .unwrap();
    fs::write(
        fixture.repo.join("reviewers.toml"),
        "[reviewers.local]\nexecutable='/bin/sh'",
    )
    .unwrap();
    assert!(
        output(
            fixture
                .command(None)
                .env_remove("BONSAI_HOME")
                .output()
                .unwrap(),
            false
        )
        .contains("unknown reviewer")
    );
    fs::write(
        fixture.home.join("reviewers.toml"),
        format!(
            "[reviewers.local]\nexecutable={:?}",
            fixture.repo.join("counter.rs")
        ),
    )
    .unwrap();
    assert!(
        output(fixture.command(None).output().unwrap(), false).contains("outside the workspace")
    );
}

#[test]
fn isolated_review_checks_locations_denies_tools_and_preserves_checkout() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.configure("normal", 5);
    let index = fs::read(fixture.repo.join(".git/index")).unwrap();
    let result = fixture.run(&fixture.preview(), true);
    for expected in [
        "untrusted",
        "spend unknown",
        "[in diff] counter.rs:2: check the boundary",
        "[unmatched] counter.rs:999:",
        "[unlocated] Run bash",
    ] {
        assert!(result.contains(expected), "{result}");
    }
    assert!(!result.contains('\x1b'));
    assert!(!fixture.repo.join("pwned").exists());
    assert_eq!(
        fs::read_to_string(fixture.repo.join("counter.rs")).unwrap(),
        "unstaged\n"
    );
    assert_eq!(fs::read(fixture.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn protocol_failures_never_publish_partial_findings() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    for (mode, expected) in [
        ("bad", "invalid ACP JSON"),
        ("wrong", "unexpected ACP response ID"),
        ("version", "does not support ACP"),
        ("exit", "reviewer exited"),
        ("oversized", "output limit"),
        ("foreign", "unexpected ACP session"),
        ("too_much", "text limit"),
        ("partial", "incomplete external review"),
    ] {
        fixture.configure(mode, 5);
        let text = fixture.run(&fixture.preview(), false);
        assert!(
            text.contains(expected) && !text.contains("partial"),
            "{mode} — {text}"
        );
    }
}

#[test]
fn timeout_and_interrupt_cancel_then_reap_child_and_release_lock() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    use nix::sys::signal::Signal;
    for signal in [None, Some(Signal::SIGINT), Some(Signal::SIGTERM)] {
        // The reviewer timeout includes sandbox startup and the ACP handshake.
        let timeout = if signal.is_some() { 10 } else { 5 };
        fixture.configure("wait", timeout);
        let code = fixture.preview();
        let mut child = fixture
            .command(Some(&code))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let start = Instant::now();
        let scratch = loop {
            if let Some(dir) = fixture.scratch() {
                break dir;
            }
            if child.try_wait().unwrap().is_some() {
                let text = output(child.wait_with_output().unwrap(), false);
                panic!("reviewer exited before readiness ({signal:?}): {text}");
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "reviewer never started ({signal:?})"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&scratch.metadata().unwrap().permissions())
                & 0o077,
            0
        );
        // Bubblewrap uses its own PID namespace. Only sandbox-exec reports host PIDs.
        #[cfg(target_os = "macos")]
        let pid = {
            let text = fs::read_to_string(scratch.join(&fixture.marker)).unwrap();
            nix::unistd::Pid::from_raw(text.trim().parse().unwrap())
        };
        // The scratch tree is removed shortly after session/cancel. Keep the
        // peer's receipt open so checking it does not race that cleanup.
        let receipt = fs::File::open(scratch.join(format!("{}.cancel", fixture.marker))).unwrap();
        if let Some(signal) = signal {
            assert!(
                fixture
                    .run(&code, false)
                    .contains("another external review")
            );
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(child.id() as i32), signal).unwrap();
        }
        let finish = Instant::now();
        let limit = Duration::from_secs(if signal.is_some() { 4 } else { timeout + 2 });
        while child.try_wait().unwrap().is_none() {
            assert!(
                finish.elapsed() < limit,
                "reviewer did not exit ({signal:?})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let text = output(child.wait_with_output().unwrap(), false);
        assert!(
            text.contains(if signal.is_some() {
                "cancelled"
            } else {
                "timed out"
            }),
            "{text}"
        );
        assert!(!scratch.exists());
        assert_eq!(
            std::io::read_to_string(receipt).unwrap(),
            "cancelled\n",
            "missing session/cancel notification"
        );
        // launchd reaps the killed descendant, which can take a moment.
        #[cfg(target_os = "macos")]
        {
            let reaping = Instant::now();
            while nix::sys::signal::kill(pid, None).is_ok() {
                assert!(
                    reaping.elapsed() < Duration::from_secs(2),
                    "leaked reviewer descendant"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn edits_during_review_invalidate_locations() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.configure("pause", 5);
    let child = fixture
        .command(Some(&fixture.preview()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while fixture.scratch().is_none() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::sleep(Duration::from_millis(10));
    }
    git(&fixture.repo, &["add", "counter.rs"]);
    let text = output(child.wait_with_output().unwrap(), true);
    assert!(
        text.contains("[stale diff]") && !text.contains("[in diff]"),
        "{text}"
    );
}
