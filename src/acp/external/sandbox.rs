//! The general shell sandbox allows reading the checkout. A reviewer instead
//! gets runtime libraries, its own executable and one disposable directory.
use std::path::Path;
use std::process::Stdio;

use anyhow::{Result, bail, ensure};
use tokio::process::Command;

use super::Reviewer;

pub(super) fn command(reviewer: &Reviewer, scratch: &Path, root: &Path) -> Result<Command> {
    ensure!(
        !scratch.starts_with(root),
        "review scratch directory inside workspace"
    );
    let mut cmd = isolated(reviewer, scratch, root)?;
    cmd.args(&reviewer.args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", scratch)
        .env("TMPDIR", scratch)
        .env("LANG", "C.UTF-8")
        .current_dir(scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::process_group::configure(&mut cmd);
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn isolated(reviewer: &Reviewer, scratch: &Path, root: &Path) -> Result<Command> {
    // Parameter substitution keeps arbitrary paths out of the SBPL program.
    // Avoid granting /System/Volumes, /usr/local, home directories or /dev.
    const POLICY: &str = r#"
(version 1)
(deny default)
(allow process-exec process-fork sysctl-read file-read-metadata)
(allow file-read*
    (literal "/")
    (literal "/dev/urandom") (literal "/dev/random")
    (subpath "/bin") (subpath "/usr/bin") (subpath "/usr/lib")
    (subpath "/System/Library")
    (subpath "/opt/homebrew/Cellar") (subpath "/opt/homebrew/opt")
    (subpath (param "RUNTIME"))
    (literal (param "PROGRAM")))
(allow file-read* file-write* (literal "/dev/null") (subpath (param "SCRATCH")))
(deny file-read* file-write* (subpath (param "PROJECT")))
"#;
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    for (name, path) in [
        ("PROGRAM", reviewer.executable.as_path()),
        (
            "RUNTIME",
            reviewer.runtime_dir.as_deref().unwrap_or(scratch),
        ),
        ("SCRATCH", scratch),
        ("PROJECT", root),
    ] {
        let Some(value) = path.to_str() else {
            bail!("review isolation requires UTF-8 paths")
        };
        cmd.arg("-D").arg(format!("{name}={value}"));
    }
    cmd.args(["-p", POLICY, "--"]).arg(&reviewer.executable);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn isolated(reviewer: &Reviewer, scratch: &Path, root: &Path) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args([
        "--unshare-all",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]);
    for path in [
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/bin",
        "/lib",
        "/lib64",
        "/etc/ld.so.cache",
    ] {
        let path = Path::new(path);
        if path.exists() {
            let mount = path.canonicalize()?;
            if root.starts_with(&mount) || mount.starts_with(root) {
                bail!("workspace overlaps a review runtime mount");
            }
            cmd.arg("--ro-bind").arg(path).arg(path);
        }
    }
    let executable = &reviewer.executable;
    if let Some(path) = &reviewer.runtime_dir {
        cmd.arg("--ro-bind").arg(path).arg(path);
    }
    if !reviewer
        .runtime_dir
        .as_ref()
        .is_some_and(|dir| executable.starts_with(dir))
    {
        cmd.arg("--ro-bind").arg(executable).arg(executable);
    }
    cmd.arg("--bind")
        .arg(scratch)
        .arg(scratch)
        .arg("--chdir")
        .arg(scratch)
        .arg("--")
        .arg(executable);
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn isolated(_: &Reviewer, _: &Path, _: &Path) -> Result<Command> {
    bail!("external review isolation unavailable on this platform")
}
