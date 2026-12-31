//! Start Bonsai again in the folder another session works in.
//!
//! Tools, configuration and the sandbox are bound to one folder per launch, so
//! moving to a session with a different checkout needs a fresh process.

use std::ffi::OsString;

use crate::storage::SessionId;
use crate::tui::accessibility::TuiAccessibility;

fn arguments(
    session: SessionId,
    accessibility: TuiAccessibility,
    add_dirs: &[String],
) -> Vec<OsString> {
    let mut args = vec!["--continue".into(), session.to_string().into()];
    if accessibility.screen_reader {
        args.push("--screen-reader".into());
    } else if accessibility.reduced_motion {
        args.push("--reduced-motion".into());
    }
    for folder in add_dirs {
        args.push("--add-dir".into());
        args.push(folder.into());
    }
    args
}

/// Replace this process with one that opens `session`. Call it once the
/// terminal is restored and storage is closed.
///
/// # Errors
///
/// Only returns when the new process could not start.
#[cfg(unix)]
pub(crate) fn reopen(
    session: SessionId,
    accessibility: TuiAccessibility,
    add_dirs: &[String],
) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;

    // An update can replace the running binary, which leaves `current_exe`
    // naming a deleted file. The name it was started with still works then.
    let started_as = std::env::args_os().next().map(std::path::PathBuf::from);
    let mut failure = std::io::Error::from(std::io::ErrorKind::NotFound);
    for program in std::env::current_exe().ok().into_iter().chain(started_as) {
        failure = std::process::Command::new(program)
            .args(arguments(session, accessibility, add_dirs))
            .exec();
    }
    Err(anyhow::Error::new(failure).context(format!(
        "Could not reopen Bonsai. Run `bonsai --continue {session}` from the project directory."
    )))
}

/// Name the command that opens `session`; there is no `exec` here.
///
/// # Errors
///
/// Never fails; the signature matches the Unix version.
#[cfg(not(unix))]
pub(crate) fn reopen(
    session: SessionId,
    accessibility: TuiAccessibility,
    add_dirs: &[String],
) -> anyhow::Result<()> {
    let args = arguments(session, accessibility, add_dirs);
    println!(
        "Open session #{session} with: bonsai {}",
        args.join(std::ffi::OsStr::new(" ")).to_string_lossy()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reopened_launch_keeps_the_session_and_accessibility() {
        let session = SessionId::from_raw(12);
        for (reduced_motion, screen_reader) in [(false, false), (true, false), (false, true)] {
            let accessibility = TuiAccessibility::new(reduced_motion, screen_reader);
            let folder = if cfg!(windows) {
                r"C:\srv\my shop"
            } else {
                "/srv/my shop"
            };
            let add_dirs = &[folder.to_string()];
            let args = std::iter::once("bonsai".to_string())
                .chain(
                    arguments(session, accessibility, add_dirs)
                        .into_iter()
                        .map(|arg| arg.into_string().unwrap()),
                )
                .collect::<Vec<_>>();
            let crate::cli::CliMode::Run {
                resume,
                accessibility: parsed,
                add_dirs: folders,
                ..
            } = crate::cli::parse_cli_args(&args).unwrap()
            else {
                panic!("expected an interactive launch");
            };
            assert_eq!(resume, Some(crate::cli::ResumeTarget::Session(12)));
            assert_eq!(parsed, accessibility);
            assert_eq!(folders, add_dirs);
        }
    }
}
