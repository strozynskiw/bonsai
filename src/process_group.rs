//! Run shell children in their own process group and signal the whole group, so
//! a timed-out or stopped command takes its descendants down with it instead of
//! leaking them. Foreground bash and background tasks share this so neither can
//! orphan a process the shell forked. On non-unix there is no process group, so
//! signalling falls back to the direct child.

use tokio::process::{Child, Command};

/// Synchronous cancellation backstop for an asynchronously supervised child.
///
/// Owners should keep this armed from spawn until every child/pipe task has
/// completed. Dropping the supervising future then ends the child and what it
/// started, even though async cleanup can no longer run. Create the guard after
/// the child, so that it drops first: Windows finds descendants only through a
/// child that is still running.
#[derive(Debug)]
pub(crate) struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    /// Create an armed guard for the child process group identified by `pid`.
    #[must_use]
    pub(crate) fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    /// Keep the successfully supervised process group alive when this guard drops.
    pub(crate) fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(any(unix, windows))]
        if let Some(pid) = self.pid {
            force_kill_group(pid);
        }
    }
}

/// Put the spawned child in a new process group (its pid becomes the group id),
/// so a later `killpg` reaches every descendant it forks. Must be called before
/// `spawn`. No-op on non-unix.
#[cfg(unix)]
pub(crate) fn configure(command: &mut Command) {
    command.process_group(0);
}

#[cfg(not(unix))]
pub(crate) fn configure(_command: &mut Command) {}

/// Send `SIGTERM` to the child's whole process group, giving it a chance to exit
/// cleanly. No-op on non-unix (there is no group; callers escalate to
/// [`force_kill`], which kills the child directly).
#[cfg(unix)]
pub(crate) fn terminate_group(pid: u32) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGTERM);
}

#[cfg(not(unix))]
pub(crate) fn terminate_group(_pid: u32) {}

/// Send `SIGKILL` to a process group by id. Used as a synchronous drop backstop
/// when an async owner is aborted before it can run the normal graceful stop
/// path.
#[cfg(unix)]
pub(crate) fn force_kill_group(pid: u32) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
}

/// Windows has no process groups. `taskkill /T` ends the process and everything
/// it started, as long as the process itself is still running.
#[cfg(windows)]
pub(crate) fn force_kill_group(pid: u32) {
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let taskkill = std::path::Path::new(&system).join(r"System32\taskkill.exe");
    let result = std::process::Command::new(taskkill)
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if let Err(error) = result {
        tracing::warn!(%error, "failed to end the processes a command started");
    }
}

/// End the child and everything it started, or only the child as a fallback
/// when its pid is gone.
pub(crate) async fn force_kill(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        force_kill_group(pid);
        return;
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        // Waiting for taskkill must not hold up the other tasks.
        let _ = tokio::task::spawn_blocking(move || force_kill_group(pid)).await;
    }

    let _ = child.kill().await;
}
