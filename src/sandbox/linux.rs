//! Linux Bubblewrap backend. Bubblewrap gives bonsai the same wrapper shape as
//! macOS `sandbox-exec`: configure the child sandbox, then run `shell -c`.

use std::path::Path;
use std::process::{Command as StdCommand, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use tokio::process::Command;

use super::policy::SandboxPolicy;
use super::{SandboxBackend, SpawnDecision};

/// Sockets through which WSL starts Windows programs. Such a program runs
/// outside the sandbox, with all rights of the user and the network.
const WSL_SOCKETS: &str = "/run/WSL";

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug)]
enum NetworkMode {
    Shared,
    Isolated,
}

/// Detect the Bubblewrap capabilities available on this host.
pub(super) fn detect_backend() -> Option<SandboxBackend> {
    let executable = super::resolve_executable("bwrap")?;
    if !probe_bubblewrap(&executable, NetworkMode::Shared) {
        return None;
    }

    Some(SandboxBackend::Bubblewrap {
        network_deny_supported: probe_bubblewrap(&executable, NetworkMode::Isolated),
        executable,
    })
}

fn probe_bubblewrap(executable: &Path, network: NetworkMode) -> bool {
    let mut command = StdCommand::new(executable);
    command.arg("--unshare-all");
    if matches!(network, NetworkMode::Shared) {
        command.arg("--share-net");
    }
    command
        .arg("--die-with-parent")
        .arg("--ro-bind")
        .arg("/")
        .arg("/")
        .arg("--dev")
        .arg("/dev")
        .arg("--proc")
        .arg("/proc")
        .arg("--chdir")
        .arg("/")
        .arg("--")
        .arg("/bin/sh")
        .arg("-c")
        .arg("true");
    probe(&mut command).is_some_and(|status| status.success())
}

/// Run a probe without input or output. `None` when it cannot start or does
/// not finish in time.
pub(super) fn probe(command: &mut StdCommand) -> Option<ExitStatus> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if started.elapsed() < PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                if let Err(err) = child.kill() {
                    tracing::debug!(%err, "sandbox probe child already dead (kill)");
                }
                if let Err(err) = child.wait() {
                    tracing::debug!(%err, "sandbox probe child already reaped (wait)");
                }
                return None;
            }
        }
    }
}

/// Build a Bubblewrap command running `shell -c <script>` under `policy`.
pub(super) fn wrap(
    shell: &str,
    script: &str,
    cwd: &Path,
    backend: SandboxBackend,
    policy: &SandboxPolicy,
) -> (Command, SpawnDecision) {
    let SandboxBackend::Bubblewrap { executable, .. } = &backend else {
        unreachable!("Bubblewrap wrapper requires a Bubblewrap backend");
    };
    let mut cmd = Command::new(executable);
    cmd.arg("--unshare-all")
        .arg("--die-with-parent")
        .arg("--ro-bind")
        .arg("/")
        .arg("/");

    for root in &policy.writable_roots {
        cmd.arg("--bind-try").arg(root).arg(root);
    }

    // Last, so that no writable root brings the sockets back.
    hide_folder(&mut cmd, Path::new(WSL_SOCKETS));

    let network_denied = policy.deny_network && backend.supports_network_deny();
    if !network_denied {
        cmd.arg("--share-net");
    }

    cmd.arg("--dev")
        .arg("/dev")
        .arg("--proc")
        .arg("/proc")
        .arg("--chdir")
        .arg(cwd)
        .arg("--")
        .arg(shell)
        .arg("-c")
        .arg(script)
        .current_dir(cwd);

    (
        cmd,
        SpawnDecision {
            confined: true,
            backend: backend.clone(),
            network_denied,
            degraded: network_degradation(policy, backend),
            escaped: false,
        },
    )
}

/// Cover `folder` with an empty one. Bubblewrap cannot create a missing folder
/// on the read-only root, so a folder that does not exist is left alone.
fn hide_folder(command: &mut Command, folder: &Path) {
    if folder.is_dir() {
        command.arg("--tmpfs").arg(folder);
    }
}

fn network_degradation(policy: &SandboxPolicy, backend: SandboxBackend) -> Option<String> {
    if policy.deny_network && !backend.supports_network_deny() {
        Some("network deny requested but Bubblewrap cannot isolate networking on this host".into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_folder_covers_its_sockets() {
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join("WSL");
        let arguments = |folder: &Path| {
            let mut command = Command::new("bwrap");
            hide_folder(&mut command, folder);
            command
                .as_std()
                .get_args()
                .map(std::ffi::OsStr::to_owned)
                .collect::<Vec<_>>()
        };
        assert!(arguments(&folder).is_empty());

        std::fs::create_dir(&folder).unwrap();
        let socket = folder.join("1_interop");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let hidden = arguments(&folder);
        assert_eq!(hidden, ["--tmpfs".into(), folder.clone().into_os_string()]);

        let Some(SandboxBackend::Bubblewrap { executable, .. }) = detect_backend() else {
            return;
        };
        let sees_socket = |hidden: &[std::ffi::OsString]| {
            let status = StdCommand::new(&executable)
                .args(["--unshare-all", "--ro-bind", "/", "/"])
                .args(hidden)
                .args(["--", "/bin/sh", "-c", r#"test -S "$0""#])
                .arg(&socket)
                .status();
            status.unwrap().success()
        };
        assert!(sees_socket(&[]));
        assert!(!sees_socket(&hidden));
    }
}
