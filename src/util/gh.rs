//! Runs the GitHub CLI, which holds the user's GitHub sign-in.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::Context;

const TIMEOUT: Duration = Duration::from_secs(60);

/// `gh`, run in one folder and never waiting for an answer on a terminal.
#[derive(Debug, Clone)]
pub(crate) struct Gh {
    directory: PathBuf,
    program: OsString,
}

impl Gh {
    pub(crate) fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            program: OsString::from("gh"),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_program(directory: &Path, program: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            program: program.into(),
        }
    }

    /// Runs `gh` and reads its JSON output.
    ///
    /// # Errors
    ///
    /// As [`Self::run`], and when the output is not what was expected.
    pub(crate) async fn json<T: serde::de::DeserializeOwned>(
        &self,
        args: &[&str],
    ) -> anyhow::Result<T> {
        let output = self.run(args, None).await?;
        serde_json::from_slice(&output.stdout)
            .with_context(|| format!("gh {} returned unexpected output", command_name(args)))
    }

    /// Runs `gh` to the end, with `input` on its standard input.
    ///
    /// # Errors
    ///
    /// Fails when `gh` is missing, does not finish in time or reports an
    /// error, which is then quoted.
    pub(crate) async fn run(&self, args: &[&str], input: Option<&[u8]>) -> anyhow::Result<Output> {
        use tokio::io::AsyncWriteExt;
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(args)
            .current_dir(&self.directory)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .kill_on_drop(true)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                anyhow::bail!("Install the GitHub CLI (gh) to use GitHub from bonsai.")
            }
            Err(error) => return Err(error).context("Failed to start gh"),
        };
        if let Some(input) = input {
            let mut stdin = child.stdin.take().context("Failed to open gh stdin")?;
            stdin
                .write_all(input)
                .await
                .context("Failed to write to gh")?;
        }
        let output = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .context("GitHub did not answer in time")?
            .context("Failed to wait for gh")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("gh {}: {}", command_name(args), stderr.trim());
        }
        Ok(output)
    }
}

/// `pr view`, without the operands.
fn command_name(args: &[&str]) -> String {
    args.iter().take(2).copied().collect::<Vec<_>>().join(" ")
}
