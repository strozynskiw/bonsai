//! Shared Git subprocesses: inspection commands and the runners behind
//! recovery and finishing.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use anyhow::{Context, Result};

const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Construct an inspection command without optional index writes or common
/// repository-configured helpers. Git clean filters are not disabled here.
pub(crate) fn inspection_command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "log.showSignature=false",
        ])
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    command
}

pub(crate) fn async_inspection_command(root: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::from(inspection_command(root));
    command.kill_on_drop(true);
    command
}

pub(crate) async fn optional_git_stdout(
    repository_path: &Path,
    args: &[&str],
) -> Result<Option<String>> {
    let output = git_output(repository_path, args.iter().map(OsString::from), &[], None).await?;
    if output.status.success() {
        Ok(Some(trimmed_stdout(&output)?))
    } else {
        Ok(None)
    }
}

/// Parse Git output containing one path, followed by its LF delimiter.
/// Other whitespace can distinguish it from a neighboring checkout.
///
/// # Errors
///
/// Returns an error for an empty, unterminated or non-UTF-8 path.
pub(crate) fn path_record(bytes: &[u8]) -> Result<&Path> {
    let output = std::str::from_utf8(bytes).context("Git returned a non-UTF-8 path")?;
    let name = output
        .strip_suffix('\n')
        .filter(|name| !name.is_empty())
        .context("Git returned an invalid path")?;
    Ok(Path::new(name))
}

async fn rev_parse_path(path: &Path, flag: &str) -> Result<PathBuf> {
    let bytes = run_git_bytes(path, ["rev-parse", flag].map(OsString::from), &[]).await?;
    path_record(&bytes).map(Path::to_owned)
}

/// The root of the checkout containing `path`.
///
/// # Errors
///
/// Fails outside a worktree or if Git cannot report a UTF-8 path.
pub(crate) async fn worktree_root(path: &Path) -> Result<PathBuf> {
    rev_parse_path(path, "--show-toplevel").await
}

/// The folder all worktrees of the repository around `path` share, or `None`
/// outside a repository.
pub(crate) async fn common_dir(path: &Path) -> Option<PathBuf> {
    let folder = rev_parse_path(path, "--git-common-dir").await.ok()?;
    // Git answers relative to `path` inside the main checkout.
    tokio::fs::canonicalize(path.join(folder)).await.ok()
}

pub(crate) async fn run_git_stdout(repository_path: &Path, args: &[&str]) -> Result<String> {
    run_git_stdout_os(repository_path, args.iter().map(OsString::from), &[]).await
}

pub(crate) async fn run_git_stdout_os<I>(
    repository_path: &Path,
    args: I,
    env: &[(&str, OsString)],
) -> Result<String>
where
    I: IntoIterator<Item = OsString>,
{
    let output = git_output(repository_path, args, env, None).await?;
    ensure_git_success(&output)?;
    trimmed_stdout(&output)
}

pub(crate) async fn run_git<I>(
    repository_path: &Path,
    args: I,
    env: &[(&str, OsString)],
) -> Result<()>
where
    I: IntoIterator<Item = OsString>,
{
    let output = git_output(repository_path, args, env, None).await?;
    ensure_git_success(&output)
}

pub(crate) async fn run_git_bytes<I>(
    repository_path: &Path,
    args: I,
    env: &[(&str, OsString)],
) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = OsString>,
{
    let output = git_output(repository_path, args, env, None).await?;
    ensure_git_success(&output)?;
    Ok(output.stdout)
}

pub(crate) async fn run_git_with_input(
    repository_path: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<()> {
    let output = git_output(
        repository_path,
        args.iter().map(OsString::from),
        &[],
        Some(input),
    )
    .await?;
    ensure_git_success(&output)
}

/// Runs Git with the usual deadline. A nonzero exit is not an error here.
pub(crate) async fn git_output<I>(
    repository_path: &Path,
    args: I,
    env: &[(&str, OsString)],
    input: Option<&[u8]>,
) -> Result<Output>
where
    I: IntoIterator<Item = OsString>,
{
    git_output_within(GIT_TIMEOUT, repository_path, args, env, input).await
}

/// [`git_output`] for commands that may run hooks and need longer.
pub(crate) async fn git_output_within<I>(
    deadline: Duration,
    repository_path: &Path,
    args: I,
    env: &[(&str, OsString)],
    input: Option<&[u8]>,
) -> Result<Output>
where
    I: IntoIterator<Item = OsString>,
{
    let mut command = tokio::process::Command::new("git");
    command
        .arg("-C")
        .arg(repository_path)
        .args(args)
        .kill_on_drop(true)
        .stdin(if input.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (key, value) in env {
        // Git cannot write an index below a resolved Windows path.
        command.env(key, crate::util::paths::plain(Path::new(value)));
    }
    let mut child = command.spawn().context("Failed to start git")?;
    // Git can fill stdout or stderr before reading all its input. Drain
    // both pipes concurrently and keep the whole exchange under one deadline.
    let stdin = child.stdin.take();
    let write = async move {
        use tokio::io::AsyncWriteExt;
        let Some(input) = input else {
            return Ok(());
        };
        let mut stdin = stdin.context("Failed to open git stdin")?;
        stdin
            .write_all(input)
            .await
            .context("Failed to write to git")
    };
    let read = async {
        child
            .wait_with_output()
            .await
            .context("Failed to wait for git")
    };
    tokio::time::timeout(deadline, async {
        let ((), output) = tokio::try_join!(write, read)?;
        Ok(output)
    })
    .await
    .context("Git operation timed out")?
}

pub(crate) fn ensure_git_success(output: &Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    anyhow::bail!(
        "Git exited with {}{}",
        output.status,
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        }
    )
}

pub(crate) fn trimmed_stdout(output: &Output) -> Result<String> {
    let stdout = std::str::from_utf8(&output.stdout).context("Git returned non-UTF-8 output")?;
    Ok(stdout.trim().to_string())
}

/// Writes an executable script that a test is about to run. Another process
/// writes it: a file this one held open for writing could still be open in a
/// child that a parallel test forks, and Linux refuses to run it ("Text file
/// busy").
#[cfg(all(test, unix))]
pub(crate) fn write_test_script(path: &Path, script: &str) {
    let source = path.with_extension("source");
    std::fs::write(&source, script).unwrap();
    let copied = Command::new("sh")
        .args(["-c", "cp \"$1\" \"$2\" && chmod 755 \"$2\"", "sh"])
        .args([&source, path])
        .status()
        .unwrap();
    assert!(copied.success());
    std::fs::remove_file(source).unwrap();
}

#[cfg(test)]
pub(crate) fn setup_test_fsmonitor(root: &Path) {
    std::fs::write(root.join("probe.sh"), "touch fsmonitor-ran\n").unwrap();
    std::fs::write(root.join("tracked.txt"), "tracked\n").unwrap();
    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["add", "tracked.txt"],
        vec!["commit", "-m", "initial"],
        vec!["config", "core.fsmonitor", "sh probe.sh"],
        vec!["status", "--porcelain"],
    ] {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    let marker = root.join("fsmonitor-ran");
    assert!(
        marker.exists(),
        "raw git status did not run the configured fsmonitor"
    );
    std::fs::remove_file(marker).unwrap();
}

#[cfg(test)]
pub(crate) fn setup_test_clean_filter(root: &Path) {
    std::fs::write(root.join(".gitattributes"), "*.txt filter=probe\n").unwrap();
    std::fs::write(root.join("tracked.txt"), "before\n").unwrap();
    std::fs::write(root.join("probe.sh"), "touch clean-filter-ran\ncat\n").unwrap();
    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["add", ".gitattributes", "tracked.txt"],
        vec!["commit", "-m", "initial"],
        vec!["config", "filter.probe.clean", "sh probe.sh"],
    ] {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    let tracked = root.join("tracked.txt");
    std::fs::write(&tracked, "after!\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&tracked)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)),
        )
        .unwrap();
    let output = Command::new("git")
        .current_dir(root)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let marker = root.join("clean-filter-ran");
    assert!(
        marker.exists(),
        "raw git status did not run the configured clean filter"
    );
    std::fs::remove_file(marker).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn git_output_drains_stdout_while_writing_stdin() {
        let root = tempfile::tempdir().unwrap();
        run_git_stdout(root.path(), &["init", "-q"]).await.unwrap();
        std::fs::write(root.path().join(".gitignore"), "*.ignored\n").unwrap();
        // Git echoes every matching path as it goes. Fill both pipes.
        let input = b"./generated.ignored\0".repeat(65_536);
        let args = ["check-ignore", "-z", "--stdin"].map(OsString::from);
        let operation = git_output(root.path(), args, &[], Some(&input));
        let output = tokio::time::timeout(Duration::from_secs(10), operation)
            .await
            .expect("Git blocked on a full pipe")
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), input.len());
        assert!(output.stdout == input);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_output_deadline_covers_blocked_stdin() {
        let root = tempfile::tempdir().unwrap();
        // No child of the script survives cancellation.
        write_test_script(&root.path().join("git"), "#!/bin/sh\nexec /bin/sleep 15\n");
        let env = [("PATH", root.path().as_os_str().to_owned())];
        let input = vec![b'x'; 2 * 1024 * 1024];
        let operation = git_output_within(
            Duration::from_millis(200),
            root.path(),
            [OsString::from("stalled")],
            &env,
            Some(&input),
        );
        let error = tokio::time::timeout(Duration::from_secs(5), operation)
            .await
            .expect("Git's own deadline did not interrupt the write")
            .unwrap_err();
        assert!(error.is::<tokio::time::error::Elapsed>(), "{error:#}");
    }
}
