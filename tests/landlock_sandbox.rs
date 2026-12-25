//! Tries to get out of the Landlock fallback with the real program, because the
//! unit test binary cannot act as its helper.
#![cfg(target_os = "linux")]

use std::net::TcpListener;
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const HELPER_ARG: &str = "__landlock-exec";
const SENTINEL: &str = "untouched";

struct Bench {
    inside: tempfile::TempDir,
    outside: tempfile::TempDir,
}

impl Bench {
    /// `None` on a kernel without Landlock, unless CI says it must be there.
    fn new() -> Option<Self> {
        let supported = Command::new(env!("CARGO_BIN_EXE_bonsai"))
            .args([HELPER_ARG, "--", "/bin/sh", "-c", "exit 113"])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .code()
            == Some(113);
        if !supported {
            assert_ne!(
                std::env::var("BONSAI_REQUIRE_LANDLOCK").as_deref(),
                Ok("1"),
                "this run requires Landlock"
            );
            eprintln!("skipping: Landlock unavailable");
            return None;
        }
        let bench = Self {
            inside: tempfile::tempdir().unwrap(),
            outside: tempfile::tempdir().unwrap(),
        };
        std::fs::write(bench.sentinel(), SENTINEL).unwrap();
        Some(bench)
    }

    fn sentinel(&self) -> PathBuf {
        self.outside.path().join("sentinel")
    }

    fn command(&self, network: bool, script: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bonsai"));
        command.arg(HELPER_ARG);
        if !network {
            command.arg("--deny-network");
        }
        command
            .arg("--write")
            .arg(self.inside.path())
            .args(["--", "/bin/sh", "-c", script])
            .current_dir(self.inside.path())
            .env("OUT", self.outside.path())
            .env("BONSAI", env!("CARGO_BIN_EXE_bonsai"));
        command
    }

    fn run(&self, script: &str) -> Output {
        self.command(true, script).output().unwrap()
    }
}

#[test]
fn nothing_outside_the_roots_can_be_changed() {
    let Some(bench) = Bench::new() else { return };
    std::os::unix::fs::symlink(bench.outside.path(), bench.inside.path().join("link")).unwrap();
    let python = |code: &str| format!("python3 -c \"import os; o=os.environ['OUT']; {code}\"");
    for (label, script) in [
        ("overwrite", "echo bad > $OUT/sentinel".to_string()),
        ("append", "echo bad >> $OUT/sentinel".to_string()),
        ("create", "echo bad > $OUT/new".to_string()),
        ("folder", "mkdir $OUT/new".to_string()),
        ("symlink file", "ln -s /etc/passwd $OUT/new".to_string()),
        ("pipe file", "mkfifo $OUT/new".to_string()),
        ("through a link", "echo bad > link/sentinel".to_string()),
        (
            "child",
            "sh -c 'sh -c \"echo bad > $OUT/sentinel\"'".to_string(),
        ),
        ("move away", "mv $OUT/sentinel stolen".to_string()),
        ("rename", "mv $OUT/sentinel $OUT/new".to_string()),
        ("move in", "echo bad > a && mv a $OUT/new".to_string()),
        (
            "hard link",
            "ln $OUT/sentinel hard && echo bad > hard".to_string(),
        ),
        ("truncate by path", python("os.truncate(o+'/sentinel', 0)")),
        (
            "truncate while reading",
            python("os.open(o+'/sentinel', os.O_RDONLY|os.O_TRUNC)"),
        ),
        (
            "through /proc",
            "echo bad > /proc/self/root$OUT/sentinel".to_string(),
        ),
        (
            "new namespace",
            "unshare -rm sh -c 'echo bad > $OUT/sentinel'".to_string(),
        ),
        (
            "helper with more rights",
            format!("$BONSAI {HELPER_ARG} --write $OUT -- sh -c 'echo bad > $OUT/sentinel'"),
        ),
    ] {
        let output = bench.run(&script);
        assert!(!output.status.success(), "{label} worked: {output:?}");
        assert_eq!(
            std::fs::read_to_string(bench.sentinel()).unwrap(),
            SENTINEL,
            "{label}"
        );
        assert_eq!(
            std::fs::read_dir(bench.outside.path()).unwrap().count(),
            1,
            "{label}"
        );
    }
    // The same command does work without the helper.
    let control = Command::new("/bin/sh")
        .args(["-c", "echo ok > $OUT/sentinel"])
        .env("OUT", bench.outside.path())
        .status()
        .unwrap();
    assert!(control.success());
}

#[test]
fn a_process_left_behind_stays_confined() {
    let Some(bench) = Bench::new() else { return };
    let output =
        bench.run("setsid sh -c 'sleep 0.3; echo bad > $OUT/sentinel; echo done > finished' &");
    assert!(output.status.success());
    let finished = bench.inside.path().join("finished");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !finished.exists() {
        assert!(std::time::Instant::now() < deadline, "never finished");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(bench.sentinel()).unwrap(), SENTINEL);
}

#[test]
fn ordinary_work_inside_the_roots_goes_on() {
    let Some(bench) = Bench::new() else { return };
    let output = bench.run(
        "set -e; mkdir -p a b; echo 1 > a/f; mv a/f b/g; ln b/g b/h; echo 2 >> b/g; \
         chmod 700 b/g; echo x > /dev/null; cat $OUT/sentinel; cat b/h; git init -q repo; \
         python3 -c 'import multiprocessing as m; m.Lock()'",
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{SENTINEL}1\n2\n")
    );
    assert_eq!(bench.run("exit 7").status.code(), Some(7));

    // Stopping the child stops the shell itself, not only a wrapper.
    let child = bench
        .command(true, "echo $$")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), pid);
}

/// Needs Linux 6.7. Older kernels say that the block is not enforced.
#[test]
fn blocked_tcp_reaches_nothing() {
    let Some(bench) = Bench::new() else { return };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let connect =
        format!("python3 -c \"import socket; socket.create_connection(('127.0.0.1', {port}), 5)\"");
    assert!(bench.run(&connect).status.success());
    listener.accept().unwrap();

    let blocked = bench.command(false, &connect).output().unwrap();
    if blocked.status.success() {
        assert_ne!(
            std::env::var("BONSAI_REQUIRE_LANDLOCK").as_deref(),
            Ok("1"),
            "this run requires the TCP block"
        );
        eprintln!("skipping: no TCP rules in this kernel");
        return;
    }
    assert!(listener.accept().is_err(), "connected anyway");
    let listen = "python3 -c \"import socket; socket.create_server(('127.0.0.1', 0))\"";
    // Port 0 needs a right of its own, so take a fixed one.
    let fixed = listen.replace("0))", &format!("{port}), reuse_port=True)"));
    assert!(
        !bench
            .command(false, &fixed)
            .output()
            .unwrap()
            .status
            .success()
    );
}

/// Needs Linux 6.12.
#[test]
fn other_processes_cannot_be_reached() {
    let Some(bench) = Bench::new() else { return };
    let mut victim = Command::new("sleep").arg("30").spawn().unwrap();
    let kill = bench.run(&format!("kill {}", victim.id()));
    let name = format!("bonsai-landlock-{}", std::process::id());
    let address = std::os::unix::net::SocketAddr::from_abstract_name(&name).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind_addr(&address).unwrap();
    let connect = bench.run(&format!(
        "python3 -c \"import socket; socket.socket(socket.AF_UNIX).connect('\\0{name}')\""
    ));
    let alive = victim.try_wait().unwrap().is_none();
    let _ = victim.kill();
    let _ = victim.wait();
    if kill.status.success() {
        eprintln!("skipping: no scopes in this kernel");
        return;
    }
    assert!(alive, "the signal arrived");
    assert!(!connect.status.success(), "reached an abstract socket");
}

#[test]
fn nothing_runs_when_the_rules_cannot_be_applied() {
    let Some(bench) = Bench::new() else { return };
    let locked = bench.inside.path().join("ran");
    for args in [
        vec!["--unknown", "--", "/bin/sh", "-c", "echo bad > ran"],
        vec!["/bin/sh", "-c", "echo bad > ran"],
        vec!["--write"],
        vec!["--"],
        vec![],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_bonsai"))
            .arg(HELPER_ARG)
            .args(&args)
            .current_dir(bench.inside.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(126), "{args:?}");
        assert!(!locked.exists(), "{args:?}");
    }
}

/// These are the gaps the docs name. If one closes, the docs and
/// `SandboxBackend::confines_fully` need another look.
#[test]
fn the_documented_gap_is_still_there() {
    let Some(bench) = Bench::new() else { return };
    assert!(bench.run("chmod 600 $OUT/sentinel").status.success());
    let mode = bench.sentinel().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
