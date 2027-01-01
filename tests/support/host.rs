//! What a test needs to know about the system it starts Bonsai on.
#![allow(dead_code, reason = "each test file uses a part of this")]

use std::ffi::OsString;
use std::path::Path;

/// The Python that tests and the commands in them start.
pub const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

/// The variables of a user whose home is `home`, for a cleared environment.
/// Windows programs also need to know where the system is.
pub fn user_env(home: &Path) -> Vec<(&'static str, OsString)> {
    let mut variables = vec![("HOME", home.as_os_str().to_owned())];
    if cfg!(windows) {
        variables
            .extend(["USERPROFILE", "APPDATA", "LOCALAPPDATA"].map(|name| (name, home.into())));
        for name in [
            "SystemRoot",
            "SystemDrive",
            "ComSpec",
            "PATHEXT",
            "ProgramFiles",
            "TEMP",
            "TMP",
        ] {
            variables.extend(std::env::var_os(name).map(|value| (name, value)));
        }
    }
    variables
}

/// How to ask a program to stop.
#[derive(Clone, Copy, Debug)]
pub enum Stop {
    /// Ctrl+C.
    Interrupt,
    /// From the system or a supervisor.
    Terminate,
}

/// Ask the program to stop. On Windows it must have been started with
/// [`own_group`], and both ways send Ctrl+Break, the only one that reaches a
/// single program there.
#[cfg(unix)]
pub fn stop(pid: u32, how: Stop) -> anyhow::Result<()> {
    use nix::sys::signal::{Signal, kill};
    let signal = match how {
        Stop::Interrupt => Signal::SIGINT,
        Stop::Terminate => Signal::SIGTERM,
    };
    kill(nix::unistd::Pid::from_raw(i32::try_from(pid)?), signal)?;
    Ok(())
}

/// See the Unix version.
#[cfg(windows)]
pub fn stop(pid: u32, _how: Stop) -> anyhow::Result<()> {
    let status = std::process::Command::new(PYTHON)
        .args([
            "-c",
            "import os, signal, sys; os.kill(int(sys.argv[1]), signal.CTRL_BREAK_EVENT)",
        ])
        .arg(pid.to_string())
        .status()?;
    anyhow::ensure!(status.success(), "could not stop {pid}: {status}");
    Ok(())
}

/// Let [`stop`] reach this program and nothing else.
pub fn own_group(command: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(windows)]
    command.creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP
    command
}
