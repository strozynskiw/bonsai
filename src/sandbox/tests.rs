use std::path::Path;

use super::*;

async fn loopback_probe() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    // TCP connect alone is sufficient; no external host or listener thread needed.
    let script = format!(
        "curl -s --noproxy '*' --connect-timeout 1 --max-time 2 telnet://{address} </dev/null"
    );
    let connected = tokio::net::TcpStream::connect(address).await.unwrap();
    drop(connected);
    // Verify the exact command can establish a connection without confinement.
    listener.set_nonblocking(true).unwrap();
    while listener.accept().is_ok() {}
    let mut control = tokio::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if listener.accept().is_ok() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "unsandboxed loopback positive control failed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let _ = control.kill().await;
    control.wait().await.unwrap();
    (listener, script)
}

#[test]
fn disabled_sandbox_is_never_active() {
    let sb = CommandSandbox::disabled();
    assert!(!sb.is_active());
    assert_eq!(sb.backend(), SandboxBackend::Unavailable);
}

#[test]
fn disabled_command_runs_plain_shell() {
    let sb = CommandSandbox::disabled();
    let (cmd, decision) = sb.command("/bin/sh", "echo hi", Path::new("/"));
    assert_eq!(cmd.as_std().get_program(), "/bin/sh");
    assert!(!decision.confined);
}

#[test]
fn network_display_reports_the_active_command_and_web_limits() {
    let root = tempfile::tempdir().unwrap();
    for (backend, expected) in [
        (SandboxBackend::test_seatbelt(), "commands offline"),
        (SandboxBackend::test_bubblewrap(true), "commands offline"),
        (
            SandboxBackend::test_bubblewrap(false),
            "sandbox net unenforced",
        ),
        (SandboxBackend::test_landlock(true), "landlock TCP blocked"),
        (
            SandboxBackend::test_landlock(false),
            "landlock net unenforced",
        ),
    ] {
        let sandbox = CommandSandbox::new(backend, root.path());
        sandbox.set_enabled(true);
        for mode in [NetworkMode::Auto, NetworkMode::Deny] {
            sandbox.set_network_mode(mode);
            assert_eq!(sandbox.network_label(), expected);
            let summary = sandbox.network_summary();
            assert!(summary.contains("web tools blocked"));
            assert_eq!(
                summary.contains("eligible localhost"),
                sandbox.backend().supports_network_deny()
            );
            assert_eq!(
                summary.contains("selected HTTPS reads"),
                sandbox.backend().supports_network_deny() && mode == NetworkMode::Auto
            );
        }
        sandbox.set_network_mode(NetworkMode::Allow);
        assert!(sandbox.network_summary().contains("network allowed"));
        assert!(sandbox.network_summary().contains("web tools"));
        sandbox.set_enabled(false);
        sandbox.set_network_mode(NetworkMode::Deny);
        assert_eq!(
            sandbox.network_summary(),
            "sandbox off · network allowed for commands and web tools"
        );
    }
    let sandbox = CommandSandbox::disabled();
    sandbox.set_enabled(true);
    sandbox.set_network_mode(NetworkMode::Auto);
    assert_eq!(
        sandbox.network_summary(),
        "no sandbox · network allowed for commands and web tools"
    );
}

#[test]
fn unavailable_backend_reports_no_capabilities() {
    assert!(!SandboxBackend::Unavailable.is_available());
    assert!(!SandboxBackend::Unavailable.supports_network_deny());
    assert_eq!(SandboxBackend::Unavailable.label(), "none");
}

#[cfg(windows)]
#[test]
fn windows_never_counts_as_protected() {
    use crate::tool::ApprovalLevel;

    let project = tempfile::tempdir().unwrap();
    let sandbox = CommandSandbox::new(detect_backend(), project.path());
    // As `BONSAI_SANDBOX=1` or a saved setting would ask for.
    sandbox.set_enabled(true);
    sandbox.set_network_mode(NetworkMode::Auto);
    assert!(!sandbox.is_active());
    assert!(!sandbox.process_network_denied());
    assert!(!sandbox.auto_https_available());
    assert!(sandbox.offline_filter().is_none());
    assert!(sandbox.may_write(project.path()));
    assert_eq!(
        sandbox.bash_level(ApprovalLevel::AutoAccept),
        ApprovalLevel::Balanced
    );
    assert!(sandbox.network_summary().starts_with("no sandbox"));
}

#[cfg(target_os = "linux")]
#[test]
fn bubblewrap_backend_reports_capabilities() {
    let full = SandboxBackend::test_bubblewrap(true);
    let shared_net_only = SandboxBackend::test_bubblewrap(false);

    assert!(full.is_available());
    assert!(full.supports_network_deny());
    assert!(!shared_net_only.supports_network_deny());
    assert_eq!(full.label(), "bubblewrap");
    assert_eq!(shared_net_only.label(), "bubblewrap");
}

#[test]
fn landlock_confines_but_never_replaces_a_prompt() {
    use crate::tool::ApprovalLevel::{AutoAccept, Balanced, Yolo};

    let project = tempfile::tempdir().unwrap();
    for (backend, auto_accept) in [
        (SandboxBackend::test_seatbelt(), AutoAccept),
        (SandboxBackend::test_bubblewrap(true), AutoAccept),
        (SandboxBackend::test_landlock(true), Balanced),
        (SandboxBackend::test_landlock(false), Balanced),
        (SandboxBackend::Unavailable, Balanced),
    ] {
        let sandbox = CommandSandbox::new(backend.clone(), project.path());
        sandbox.set_enabled(true);
        assert_eq!(sandbox.bash_level(AutoAccept), auto_accept, "{backend:?}");
        assert_eq!(sandbox.bash_level(Yolo), Yolo, "{backend:?}");
    }

    let sandbox = CommandSandbox::new(SandboxBackend::test_landlock(true), project.path());
    sandbox.set_deny_network(true);
    assert!(sandbox.is_active());
    // A partial block must not open the ways that rely on a complete one.
    assert!(!sandbox.process_network_denied());
    assert!(!sandbox.auto_https_available());
    assert!(sandbox.offline_filter().is_none());
    assert!(sandbox.network_summary().contains("TCP blocked"));
    let old_kernel = SandboxBackend::test_landlock(false);
    assert_eq!(old_kernel.network_gap(), Some("unenforced"));
    assert_eq!(old_kernel.label(), "landlock");
}

#[cfg(target_os = "linux")]
#[test]
fn landlock_command_names_the_roots_and_reports_a_partial_block() {
    let policy = SandboxPolicy {
        writable_roots: vec!["/proj".into(), "/tmp/work".into()],
        deny_network: true,
    };
    for (tcp, reason) in [(true, "not all other"), (false, "needs Linux 6.7")] {
        let (cmd, decision) = super::landlock::wrap(
            "/bin/sh",
            "echo hi",
            Path::new("/proj"),
            SandboxBackend::test_landlock(tcp),
            &policy,
        );
        assert_eq!(cmd.as_std().get_program(), "/proc/self/exe");
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            [
                "__landlock-exec",
                "--deny-network",
                "--write",
                "/proj",
                "--write",
                "/tmp/work",
                "--",
                "/bin/sh",
                "-c",
                "echo hi"
            ]
        );
        assert!(decision.confined);
        assert_eq!(decision.network_denied, tcp);
        assert!(decision.degraded.unwrap().contains(reason));
    }
}

#[cfg(unix)]
#[test]
fn a_checkout_has_its_own_roots_but_shares_the_switches() {
    let folder = tempfile::tempdir().unwrap();
    let at = |name: &str| {
        let path = folder.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    };
    let (project, checkout, build, cache) = (at("project"), at("own"), at("build"), at("cache"));
    let config = crate::config::SandboxConfig {
        writable_roots: vec![cache.clone(), project.join("dist"), at(".")],
        ..Default::default()
    };
    let session =
        CommandSandbox::from_config(SandboxBackend::test_bubblewrap(true), &project, &config);
    let own = session.for_checkout(
        &checkout,
        Some(&build),
        [("PORT".to_owned(), "4100".to_owned())].into(),
    );

    let roots = own.policy().writable_roots;
    for root in [&checkout, &build, &cache] {
        assert!(roots.contains(root), "{root:?} missing from {roots:?}");
    }
    // Neither the project nor an extra root that would open it again.
    assert!(!roots.iter().any(|root| root.starts_with(&project)));
    assert!(!roots.contains(&at(".")));
    assert_ne!(own.temp_dir(), session.temp_dir());

    assert!(own.may_write(&checkout));
    assert!(!own.may_write(Path::new("/usr")));
    session.set_enabled(false);
    assert!(!own.is_active());
    assert!(own.may_write(Path::new("/usr")));
    session.set_enabled(true);
    session.set_network_mode(NetworkMode::Allow);
    assert_eq!(own.network_mode(), NetworkMode::Allow);
    assert_eq!(own.revision(), session.revision());

    let environment = |sandbox: &CommandSandbox| {
        let (command, _) = sandbox.command_unconfined("sh", "true", &checkout);
        command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == "PORT")
            .and_then(|(_, value)| value.map(|value| value.to_owned()))
    };
    assert_eq!(environment(&own), Some("4100".into()));
    assert_eq!(environment(&session), None);
}

#[test]
fn another_project_brings_its_own_folders_and_network_limit() {
    let base = tempfile::tempdir().unwrap();
    let at = |name: &str| {
        let folder = base.path().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder.canonicalize().unwrap()
    };
    let (project, api, checkout) = (at("project"), at("api"), at("checkout"));
    let config = |roots: Vec<std::path::PathBuf>, deny_network| crate::config::SandboxConfig {
        writable_roots: roots,
        deny_network,
        ..Default::default()
    };
    let session = CommandSandbox::from_config(
        SandboxBackend::test_bubblewrap(true),
        &project,
        &config(vec![at("app-cache")], None),
    );
    let own = |deny_network| {
        let config = config(vec![at("api-cache"), project.join("src")], deny_network);
        session
            .for_project(&api, &config)
            .for_checkout(&checkout, None, Default::default())
    };

    let roots = own(None).policy().writable_roots;
    assert!(roots.contains(&checkout) && roots.contains(&at("api-cache")));
    assert!(!roots.contains(&at("app-cache")));
    assert!(
        !roots
            .iter()
            .any(|root| root.starts_with(&project) || root.starts_with(&api))
    );

    session.set_network_mode(NetworkMode::Allow);
    assert_eq!(own(None).network_mode(), NetworkMode::Allow);
    assert_eq!(own(Some(true)).network_mode(), NetworkMode::Deny);
    // The session's limit holds there too.
    session.set_network_mode(NetworkMode::Deny);
    assert_eq!(own(Some(false)).network_mode(), NetworkMode::Deny);
}

#[test]
fn policy_includes_project_root() {
    let proj = tempfile::tempdir().unwrap();
    let sb = CommandSandbox::new(SandboxBackend::Unavailable, proj.path());
    let root = proj.path().canonicalize().unwrap();
    assert!(sb.policy().writable_roots.contains(&root));
}

#[cfg(unix)]
#[tokio::test]
async fn command_exports_private_session_temp_and_allows_the_shared_parent() {
    let proj = tempfile::tempdir().unwrap();
    let private_temp;
    {
        let sb = CommandSandbox::new(SandboxBackend::Unavailable, proj.path());
        private_temp = sb
            .temp_dir()
            .expect("configured sandboxes own a private temp directory")
            .to_path_buf();
        let canonical_temp = private_temp.canonicalize().unwrap();
        assert!(sb.policy().writable_roots.contains(&canonical_temp));

        // Contract change (deliberate): the shared OS temp parent IS writable —
        // macOS BSD tools (mktemp in git hooks) resolve temp via confstr and
        // ignore $TMPDIR, so confining them to the private dir is impossible.
        // The private TMPDIR export below still steers well-behaved tools.
        let shared_temp = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        assert!(
            sb.policy().writable_roots.contains(&shared_temp),
            "the OS temp dir must be writable for confstr-based tools"
        );

        let (mut command, _decision) = sb.command(
            "/bin/sh",
            "printf '%s\\n%s\\n%s' \"$TMPDIR\" \"$TMP\" \"$TEMP\"; touch \"$TMPDIR/probe\"",
            proj.path(),
        );
        let output = command.output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let exported = String::from_utf8(output.stdout).unwrap();
        assert!(
            exported
                .lines()
                .all(|line| line == private_temp.to_string_lossy())
        );
        assert!(private_temp.join("probe").exists());
    }
    assert!(
        !private_temp.exists(),
        "the private temp directory should be removed with the sandbox session"
    );
}

#[tokio::test]
async fn command_isolates_ephemeral_language_caches_per_session() {
    let project = tempfile::tempdir().unwrap();
    let sandbox = CommandSandbox::new(SandboxBackend::Unavailable, project.path());
    let private_temp = sandbox.temp_dir().unwrap().to_path_buf();
    let (mut command, _) = sandbox.command(
        &crate::util::shell::model_shell(),
        "printf '%s\n%s\n%s\n%s' \"$npm_config_cache\" \"$XDG_CACHE_HOME\" \"$PIP_CACHE_DIR\" \"$GOCACHE\"",
        project.path(),
    );
    let output = command.output().await.unwrap();
    assert!(output.status.success());
    let exported = String::from_utf8(output.stdout).unwrap();
    let expected = [
        private_temp.join("cache/npm"),
        private_temp.join("cache/xdg"),
        private_temp.join("cache/pip"),
        private_temp.join("cache/go-build"),
    ];
    assert_eq!(
        exported.lines().collect::<Vec<_>>(),
        expected
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    );
}

#[test]
fn activation_is_independent_of_autonomy() {
    // The sandbox is an enforcement floor: activation depends only on the toggle
    // and backend availability, never on the autonomy level — so it is NOT
    // bypassed at `yolo`. (Backend availability is platform-independent for
    // SeatbeltExec, so this is portable.)
    let proj = tempfile::tempdir().unwrap();
    let sb = CommandSandbox::new(SandboxBackend::test_seatbelt(), proj.path());
    assert!(
        sb.is_active(),
        "available backends are active by default, regardless of autonomy"
    );
    sb.set_enabled(false);
    assert!(!sb.is_active());
}

#[cfg(target_os = "linux")]
mod bubblewrap {
    use std::process::Stdio;

    use super::super::linux;
    use super::*;

    fn linux_backend(network_deny: bool) -> SandboxBackend {
        SandboxBackend::test_bubblewrap(network_deny)
    }

    fn linux_sandbox(root: &Path) -> CommandSandbox {
        let sb = CommandSandbox::new(linux_backend(true), root);
        sb.set_enabled(true);
        sb
    }

    fn args(cmd: &tokio::process::Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn arg_index(args: &[String], needle: &str) -> usize {
        args.iter()
            .position(|arg| arg == needle)
            .unwrap_or_else(|| panic!("missing argument {needle:?} in {args:?}"))
    }

    #[test]
    fn detect_backend_returns_bubblewrap_when_probe_succeeds() {
        if let Some(backend) = linux::detect_backend() {
            assert_eq!(detect_backend(), backend);
        } else {
            assert_eq!(detect_backend(), SandboxBackend::Unavailable);
        }
    }

    #[test]
    fn enabled_command_rewrites_to_bwrap() {
        let proj = tempfile::tempdir().unwrap();
        let sb = linux_sandbox(proj.path());
        let (cmd, decision) = sb.command("/bin/sh", "echo hi", proj.path());
        assert_eq!(
            cmd.as_std().get_program(),
            std::path::Path::new("/usr/bin/bwrap")
        );
        assert!(decision.confined);
        assert_eq!(decision.backend, linux_backend(true));
    }

    #[test]
    fn disabled_command_is_not_wrapped() {
        let proj = tempfile::tempdir().unwrap();
        let sb = CommandSandbox::new(linux_backend(true), proj.path());
        // An available backend is enabled by default, so disabling is explicit.
        sb.set_enabled(false);
        let (cmd, decision) = sb.command("/bin/sh", "echo hi", proj.path());
        assert_eq!(cmd.as_std().get_program(), "/bin/sh");
        assert!(!decision.confined);
    }

    #[test]
    fn command_binds_root_readonly_before_writable_roots() {
        let policy = SandboxPolicy {
            writable_roots: vec!["/proj".into(), "/tmp/work".into()],
            deny_network: true,
        };
        let (cmd, decision) = linux::wrap(
            "/bin/sh",
            "echo hi",
            Path::new("/proj"),
            linux_backend(true),
            &policy,
        );
        let args = args(&cmd);

        assert_eq!(decision.backend, linux_backend(true));
        assert!(decision.network_denied);
        assert!(
            args.windows(3)
                .any(|window| window == ["--ro-bind", "/", "/"])
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--bind-try", "/proj", "/proj"])
        );
        assert!(
            args.windows(3)
                .any(|window| window == ["--bind-try", "/tmp/work", "/tmp/work"])
        );
        assert!(
            arg_index(&args, "--ro-bind") < arg_index(&args, "--bind-try"),
            "read-only root bind must precede writable overrides: {args:?}"
        );
    }

    #[test]
    fn command_shares_network_only_when_allowed() {
        let allowed = SandboxPolicy {
            writable_roots: vec!["/proj".into()],
            deny_network: false,
        };
        let denied = SandboxPolicy {
            writable_roots: vec!["/proj".into()],
            deny_network: true,
        };

        let (cmd, allowed_decision) = linux::wrap(
            "/bin/sh",
            "echo hi",
            Path::new("/proj"),
            linux_backend(true),
            &allowed,
        );
        assert!(!allowed_decision.network_denied);
        assert!(args(&cmd).iter().any(|arg| arg == "--share-net"));

        let (cmd, denied_decision) = linux::wrap(
            "/bin/sh",
            "echo hi",
            Path::new("/proj"),
            linux_backend(true),
            &denied,
        );
        assert!(denied_decision.network_denied);
        assert!(!args(&cmd).iter().any(|arg| arg == "--share-net"));
    }

    #[test]
    fn command_degrades_network_deny_when_bubblewrap_cannot_isolate_network() {
        let policy = SandboxPolicy {
            writable_roots: vec!["/proj".into()],
            deny_network: true,
        };

        let (cmd, decision) = linux::wrap(
            "/bin/sh",
            "echo hi",
            Path::new("/proj"),
            linux_backend(false),
            &policy,
        );

        assert!(!decision.network_denied);
        assert!(
            decision
                .degraded
                .as_deref()
                .is_some_and(|reason| reason.contains("cannot isolate networking")),
            "missing network degradation reason: {decision:?}"
        );
        assert!(args(&cmd).iter().any(|arg| arg == "--share-net"));
    }

    #[test]
    fn production_policy_command_grants_project_root() {
        let proj = tempfile::tempdir().unwrap();
        let proj_root = proj.path().canonicalize().unwrap();
        let sb = CommandSandbox::new(linux_backend(true), proj.path());
        let (cmd, _) = linux::wrap(
            "/bin/sh",
            "echo hi",
            &proj_root,
            linux_backend(true),
            &sb.policy(),
        );
        let args = args(&cmd);
        let root = proj_root.to_string_lossy();
        assert!(
            args.windows(3)
                .any(|window| window[0] == "--bind-try" && window[1] == root && window[2] == root),
            "project root should be writable in production policy: {args:?}"
        );
    }

    #[tokio::test]
    async fn blocks_write_outside_project_root() {
        let Some(backend) = linux::detect_backend() else {
            assert_ne!(
                std::env::var("BONSAI_REQUIRE_NATIVE_SANDBOX").as_deref(),
                Ok("1"),
                "qualification requires effective Bubblewrap"
            );
            eprintln!("skipping Bubblewrap integration test: bwrap unavailable");
            return;
        };

        let proj = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let proj_root = proj.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            writable_roots: vec![proj_root.clone()],
            deny_network: false,
        };

        let in_path = proj_root.join("in.txt");
        let status = run(
            backend.clone(),
            &policy,
            &proj_root,
            &format!("echo ok > '{}'", in_path.display()),
        )
        .await;
        assert!(status.success(), "in-root write should succeed");
        assert!(in_path.exists());

        let escape = outside.path().canonicalize().unwrap().join("escape.txt");
        let status = run(
            backend.clone(),
            &policy,
            &proj_root,
            &format!("echo pwned > '{}'", escape.display()),
        )
        .await;
        assert!(!status.success(), "out-of-root write must be blocked");
        assert!(!escape.exists(), "write escaped the sandbox");

        let symlink = proj_root.join("outside-link");
        std::os::unix::fs::symlink(outside.path(), &symlink).unwrap();
        let through_symlink = outside.path().join("through-symlink.txt");
        let status = run(
            backend.clone(),
            &policy,
            &proj_root,
            &format!("echo pwned > '{}/through-symlink.txt'", symlink.display()),
        )
        .await;
        assert!(!status.success(), "symlink write escape must be blocked");
        assert!(!through_symlink.exists());

        let child_escape = outside.path().join("child-escape.txt");
        let status = run(
            backend,
            &policy,
            &proj_root,
            &format!("sh -c \"echo pwned > '{}'\"", child_escape.display()),
        )
        .await;
        assert!(
            !status.success(),
            "child-process write escape must be blocked"
        );
        assert!(!child_escape.exists());
    }

    #[tokio::test]
    async fn allows_configured_writable_root() {
        let Some(backend) = linux::detect_backend() else {
            assert_ne!(
                std::env::var("BONSAI_REQUIRE_NATIVE_SANDBOX").as_deref(),
                Ok("1"),
                "qualification requires effective Bubblewrap"
            );
            eprintln!("skipping Bubblewrap integration test: bwrap unavailable");
            return;
        };

        let proj = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let proj_root = proj.path().canonicalize().unwrap();
        let extra_root = extra.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            writable_roots: vec![proj_root.clone(), extra_root.clone()],
            deny_network: false,
        };

        let extra_file = extra_root.join("allowed.txt");
        let status = run(
            backend,
            &policy,
            &proj_root,
            &format!("echo ok > '{}'", extra_file.display()),
        )
        .await;
        assert!(status.success(), "configured writable root should work");
        assert!(extra_file.exists());
    }

    #[tokio::test]
    async fn denies_network_when_configured() {
        let Some(backend) =
            linux::detect_backend().filter(|backend| backend.supports_network_deny())
        else {
            assert_ne!(
                std::env::var("BONSAI_REQUIRE_NATIVE_SANDBOX").as_deref(),
                Ok("1"),
                "qualification requires native network isolation"
            );
            eprintln!("skipping Bubblewrap integration test: network isolation unavailable");
            return;
        };

        let proj = tempfile::tempdir().unwrap();
        let root = proj.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            writable_roots: vec![root.clone()],
            deny_network: true,
        };
        let (listener, script) = loopback_probe().await;
        let status = run(backend, &policy, &root, &script).await;
        assert!(
            listener.accept().is_err(),
            "sandbox connected to forbidden loopback listener"
        );
        assert!(!status.success(), "network egress must be denied");
    }

    async fn run(
        backend: SandboxBackend,
        policy: &SandboxPolicy,
        cwd: &Path,
        script: &str,
    ) -> std::process::ExitStatus {
        let (mut cmd, _) = linux::wrap("/bin/sh", script, cwd, backend, policy);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd.status().await.unwrap()
    }
}

#[cfg(target_os = "macos")]
mod seatbelt {
    use std::process::Stdio;

    use super::super::macos;
    use super::*;

    fn macos_sandbox(root: &Path) -> CommandSandbox {
        let sb = CommandSandbox::new(SandboxBackend::test_seatbelt(), root);
        sb.set_enabled(true);
        sb
    }

    #[test]
    fn enabled_command_rewrites_to_sandbox_exec() {
        let proj = tempfile::tempdir().unwrap();
        let sb = macos_sandbox(proj.path());
        let (cmd, decision) = sb.command("/bin/sh", "echo hi", proj.path());
        assert_eq!(
            cmd.as_std().get_program(),
            std::path::Path::new("/usr/bin/sandbox-exec")
        );
        assert!(decision.confined);
        assert_eq!(decision.backend, SandboxBackend::test_seatbelt());
    }

    #[test]
    fn disabled_command_is_not_wrapped() {
        let proj = tempfile::tempdir().unwrap();
        let sb = CommandSandbox::new(SandboxBackend::test_seatbelt(), proj.path());
        sb.set_enabled(false);
        let (cmd, decision) = sb.command("/bin/sh", "echo hi", proj.path());
        assert_eq!(cmd.as_std().get_program(), "/bin/sh");
        assert!(!decision.confined);
    }

    #[test]
    fn profile_lists_roots_devices_and_network_rule() {
        let policy = SandboxPolicy {
            writable_roots: vec!["/proj".into(), "/tmp/work".into()],
            deny_network: true,
        };
        let p = macos::generate_profile(&policy);
        assert!(p.contains("(subpath \"/proj\")"));
        assert!(p.contains("(subpath \"/tmp/work\")"));
        assert!(p.contains("(literal \"/dev/null\")"));
        assert!(p.contains("(regex #\"^/dev/ttys[0-9a-f]+$\")"));
        assert!(p.contains("(deny network*)"));
        // Last-match-wins ordering is load-bearing.
        let allow_default = p.find("(allow default)").unwrap();
        let deny_writes = p.find("(deny file-write*)").unwrap();
        let allow_writes = p.find("(allow file-write*").unwrap();
        assert!(allow_default < deny_writes && deny_writes < allow_writes);
    }

    #[test]
    fn profile_allows_only_hex_bsd_pty_slave_paths() {
        let policy = SandboxPolicy {
            writable_roots: vec!["/proj".into()],
            deny_network: false,
        };
        let profile = macos::generate_profile(&policy);
        let pty_pattern = r"^/dev/ttys[0-9a-f]+$";
        assert!(profile.contains(&format!("(regex #\"{pty_pattern}\")")));

        let matcher = regex::Regex::new(pty_pattern).unwrap();
        for path in ["/dev/ttys000", "/dev/ttys00a", "/dev/ttys0ff"] {
            assert!(
                matcher.is_match(path),
                "PTY slave path should match: {path}"
            );
        }
        for path in [
            "/dev/ttys",
            "/dev/ttys00g",
            "/dev/ttys00a/extra",
            "/dev/cu.Bluetooth-Incoming-Port",
            "/dev/null",
        ] {
            assert!(
                !matcher.is_match(path),
                "unrelated device path should not match: {path}"
            );
        }
    }

    #[test]
    fn profile_omits_network_rule_when_allowed() {
        let policy = SandboxPolicy {
            writable_roots: vec!["/proj".into()],
            deny_network: false,
        };
        let p = macos::generate_profile(&policy);
        assert!(!p.contains("network"));
    }

    #[test]
    fn profile_escapes_quotes_in_paths() {
        let policy = SandboxPolicy {
            writable_roots: vec!["/weird\"path".into()],
            deny_network: false,
        };
        let p = macos::generate_profile(&policy);
        assert!(p.contains("/weird\\\"path"));
    }

    /// The production policy (`CommandSandbox::policy()`) must round-trip through
    /// `generate_profile` to a profile that grants the project root — guarding the
    /// path the live spawn actually takes, not just hand-built policies.
    #[test]
    fn production_policy_profile_grants_project_root() {
        let proj = tempfile::tempdir().unwrap();
        let proj_root = proj.path().canonicalize().unwrap();
        let sb = CommandSandbox::new(SandboxBackend::test_seatbelt(), proj.path());
        let profile = macos::generate_profile(&sb.policy());
        assert!(profile.contains(&format!("(subpath \"{}\")", proj_root.display())));
    }

    /// Regression: macOS BSD `mktemp` resolves temp via confstr and ignores
    /// `$TMPDIR`, so the production policy must allowlist the OS temp dir —
    /// observed live as `git commit` failing confined when a pre-commit hook
    /// called bare `mktemp` ("mkstemp ... Operation not permitted").
    #[tokio::test]
    async fn production_policy_allows_bsd_mktemp_confined() {
        let proj = tempfile::tempdir().unwrap();
        let sb = macos_sandbox(proj.path());
        let (mut cmd, decision) = sb.command("/bin/sh", "mktemp && mktemp -d", proj.path());
        assert!(decision.confined, "test requires the confined path");
        let status = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .unwrap();
        assert!(
            status.success(),
            "bare mktemp must succeed under the production confined policy"
        );
    }

    /// The reported end-to-end scenario: a confined `git commit` in a repo whose
    /// pre-commit hook uses `mktemp` must succeed without a sandbox escape.
    #[tokio::test]
    async fn confined_git_commit_with_mktemp_hook_succeeds() {
        let proj = tempfile::tempdir().unwrap();
        let root = proj.path().canonicalize().unwrap();
        let git = |args: &str| {
            let root = root.clone();
            let args = args.to_string();
            async move {
                let status = tokio::process::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args([
                        "-c",
                        "user.email=t@t",
                        "-c",
                        "user.name=t",
                        "-c",
                        "commit.gpgsign=false",
                    ])
                    .args(args.split_whitespace())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await
                    .unwrap();
                assert!(status.success(), "git {args} failed");
            }
        };
        git("init --quiet").await;
        std::fs::create_dir_all(root.join("hooks")).unwrap();
        std::fs::write(
            root.join("hooks/pre-commit"),
            "#!/bin/sh\nset -e\nt=$(mktemp)\necho probe > \"$t\"\nrm -f \"$t\"\n",
        )
        .unwrap();
        std::fs::set_permissions(
            root.join("hooks/pre-commit"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        git("config core.hooksPath hooks").await;
        std::fs::write(root.join("file.txt"), "content").unwrap();
        git("add file.txt").await;

        let sb = macos_sandbox(&root);
        let (mut cmd, decision) = sb.command(
            "/bin/sh",
            "git -c user.email=t@t -c user.name=t -c commit.gpgsign=false commit --quiet -m confined",
            &root,
        );
        assert!(decision.confined);
        let output = cmd.output().await.unwrap();
        assert!(
            output.status.success(),
            "confined commit with a mktemp hook must succeed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The core enforcement proof: with only the project dir writable
    /// (deliberately excluding `$TMPDIR`), an in-root write succeeds and an
    /// out-of-root write is blocked by the kernel.
    #[tokio::test]
    async fn blocks_write_outside_project_root() {
        let proj = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let proj_root = proj.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            writable_roots: vec![proj_root.clone()],
            deny_network: false,
        };

        let in_path = proj_root.join("in.txt");
        let status = run(
            &policy,
            &proj_root,
            &format!("echo ok > '{}'", in_path.display()),
        )
        .await;
        assert!(status.success(), "in-root write should succeed");
        assert!(in_path.exists());

        let escape = outside.path().canonicalize().unwrap().join("escape.txt");
        let status = run(
            &policy,
            &proj_root,
            &format!("echo pwned > '{}'", escape.display()),
        )
        .await;
        assert!(!status.success(), "out-of-root write must be blocked");
        assert!(!escape.exists(), "write escaped the sandbox");

        let symlink = proj_root.join("outside-link");
        std::os::unix::fs::symlink(outside.path(), &symlink).unwrap();
        let through_symlink = outside.path().join("through-symlink.txt");
        let status = run(
            &policy,
            &proj_root,
            &format!("echo pwned > '{}/through-symlink.txt'", symlink.display()),
        )
        .await;
        assert!(!status.success(), "symlink write escape must be blocked");
        assert!(!through_symlink.exists());

        let child_escape = outside.path().join("child-escape.txt");
        let status = run(
            &policy,
            &proj_root,
            &format!("sh -c \"echo pwned > '{}'\"", child_escape.display()),
        )
        .await;
        assert!(
            !status.success(),
            "child-process write escape must be blocked"
        );
        assert!(!child_escape.exists());
    }

    /// The core M3.3 proof: a write the confined sandbox blocks succeeds when the
    /// *same* command is spawned via an approved escape (`command_unconfined`),
    /// while the shared sandbox stays active.
    #[tokio::test]
    async fn escape_runs_what_confinement_blocks() {
        let proj = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let proj_root = proj.path().canonicalize().unwrap();
        let escape_file = outside.path().canonicalize().unwrap().join("escape.txt");
        let script = format!("echo pwned > '{}'", escape_file.display());

        // Confined: writing outside the single allowed root is blocked.
        let policy = SandboxPolicy {
            writable_roots: vec![proj_root.clone()],
            deny_network: false,
        };
        let status = run(&policy, &proj_root, &script).await;
        assert!(
            !status.success(),
            "confined out-of-root write must be blocked"
        );
        assert!(!escape_file.exists());

        // Escaped: the same command, spawned unconfined, succeeds.
        let sb = CommandSandbox::new(SandboxBackend::test_seatbelt(), &proj_root);
        let (mut cmd, decision) = sb.command_unconfined("/bin/sh", &script, &proj_root);
        assert!(decision.escaped, "escape spawn must be flagged");
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        let status = cmd.status().await.unwrap();
        assert!(status.success(), "escaped out-of-root write should succeed");
        assert!(escape_file.exists(), "escaped write should land");
    }

    /// Opt-in network proof — needs real network, so it is ignored by default.
    #[tokio::test]
    async fn denies_network_when_configured() {
        let proj = tempfile::tempdir().unwrap();
        let root = proj.path().canonicalize().unwrap();
        let policy = SandboxPolicy {
            writable_roots: vec![root.clone()],
            deny_network: true,
        };
        let (listener, script) = loopback_probe().await;
        let status = run(&policy, &root, &script).await;
        assert!(
            listener.accept().is_err(),
            "sandbox connected to forbidden loopback listener"
        );
        assert!(!status.success(), "network egress must be denied");
    }

    async fn run(policy: &SandboxPolicy, cwd: &Path, script: &str) -> std::process::ExitStatus {
        let (mut cmd, _) = macos::wrap(
            "/bin/sh",
            script,
            cwd,
            SandboxBackend::test_seatbelt(),
            policy,
        );
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd.status().await.unwrap()
    }
}

#[test]
fn automatic_network_keeps_the_process_block_and_replaces_exact_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::config::SandboxConfig {
        auto_https_hosts: Some(vec!["docs.example.org".into()]),
        ..Default::default()
    };
    let sandbox = CommandSandbox::from_config(SandboxBackend::test_seatbelt(), dir.path(), &config);
    sandbox.set_enabled(true);
    sandbox.set_network_mode(NetworkMode::Auto);
    assert!(sandbox.policy().deny_network);
    assert!(sandbox.auto_https_host("docs.example.org"));
    assert!(!sandbox.auto_https_host("docs.rs"));
    assert!(!sandbox.auto_service_host("github.com"));
    assert!(!sandbox.auto_service_host("docs.example.org"));
    assert!(!sandbox.auto_https_host("foo.docs.example.org"));
    assert!(!sandbox.auto_https_host("docs.example.org.evil"));
    sandbox.set_enabled(false);
    assert!(!sandbox.auto_https_host("docs.example.org"));
    let unenforced = CommandSandbox::new(SandboxBackend::test_bubblewrap(false), dir.path());
    unenforced.set_enabled(true);
    unenforced.set_network_mode(NetworkMode::Auto);
    assert!(!unenforced.auto_https_host("docs.rs"));
    assert!(!unenforced.auto_service_host("registry.npmjs.org"));
}
