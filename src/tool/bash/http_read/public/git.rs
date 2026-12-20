//! Network Git runs against a fresh directory, never the working repository.
//! Import over a local-only transport after the network process has exited.
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::Url;

use super::{BashTool, PreparedCommand, ToolExecutionContext, no_config, project_text};
use crate::sandbox::CommandSandbox;

pub(super) fn repository(value: &str) -> Option<&str> {
    let (owner, name) = value.split_once('/')?;
    [owner, name]
        .iter()
        .all(|part| {
            (1..=100).contains(&part.len())
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && !part.contains("..")
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(&ch))
        })
        .then_some(value)
}

/// Only the conventional single HTTPS origin. Don't evaluate includes,
/// helpers, SSH aliases, URL rewrites or nonstandard tracking refspecs.
pub(super) async fn origin(cwd: &Path) -> Option<Url> {
    let dir = cwd.join(".git");
    for extra in [
        "commondir",
        "config.worktree",
        "modules",
        "shallow",
        "objects/info/alternates",
    ] {
        if !no_config(&dir.join(extra)) {
            return None;
        }
    }
    let config = project_text(&dir.join("config"), 64 * 1024).await?;
    parse_origin(&config)
}

fn parse_origin(config: &str) -> Option<Url> {
    let mut section = "";
    let mut url = None;
    let mut tracking = false;
    for line in config.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.contains('\\') {
            return None;
        }
        if line.starts_with('[') {
            section = match line {
                "[core]" => "core",
                "[remote \"origin\"]" => "origin",
                _ if line.starts_with("[branch \"") && line.ends_with("\"]") => "branch",
                _ => return None,
            };
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let value = value.trim();
        match (section, key.trim().to_ascii_lowercase().as_str()) {
            ("core", "repositoryformatversion") if value == "0" => {}
            (
                "core",
                "filemode" | "ignorecase" | "precomposeunicode" | "logallrefupdates" | "symlinks"
                | "autocrlf",
            ) if matches!(value, "false" | "true" | "input") => {}
            ("core", "bare") if value == "false" => {}
            ("branch", "remote") if value == "origin" => {}
            ("branch", "merge" | "vscode-merge-base") => {}
            ("origin", "url") if url.is_none() => {
                url = Some(public_url(value)?);
            }
            ("origin", "fetch") if !tracking && value == "+refs/heads/*:refs/remotes/origin/*" => {
                tracking = true
            }
            _ => return None,
        }
    }
    if !tracking {
        return None;
    }
    url
}

fn public_url(value: &str) -> Option<Url> {
    let (host, repo) = value.strip_prefix("https://")?.split_once('/')?;
    if !matches!(host, "github.com" | "gitlab.com") || crate::redact::first_secret(value).is_some()
    {
        return None;
    }
    repository(repo.strip_suffix(".git").unwrap_or(repo))?;
    Url::parse(value).ok()
}

pub(super) fn literal_ref(name: &str) -> bool {
    name.len() <= 120
        && name.split('/').all(|segment| {
            !segment.is_empty()
                && segment.as_bytes()[0].is_ascii_alphanumeric()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && !segment.ends_with(".lock")
                && !segment.ends_with('.')
                && !segment.contains("..")
        })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RemoteRefs {
    pub url: Url,
    options: Vec<String>,
    patterns: Vec<String>,
}

impl RemoteRefs {
    pub(super) async fn parse(args: &[&str], cwd: &Path) -> Option<Self> {
        if !Path::new("/usr/bin/git").is_file() {
            return None;
        }
        let end = args.iter().position(|arg| !arg.starts_with('-'))?;
        let (flags, tail) = args.split_at(end);
        let [remote, names @ ..] = tail else {
            return None;
        };
        if !flags.iter().all(|flag| {
            matches!(
                *flag,
                "--heads"
                    | "--branches"
                    | "--tags"
                    | "--refs"
                    | "--symref"
                    | "--quiet"
                    | "-h"
                    | "-b"
                    | "-t"
                    | "-q"
            )
        }) || !names.iter().all(|name| literal_ref(name))
        {
            return None;
        }
        let options = flags.iter().map(|arg| (*arg).to_owned()).collect();
        let patterns = names.iter().map(|arg| (*arg).to_owned()).collect();
        let url = match *remote {
            "origin" => origin(cwd).await?,
            url => public_url(url)?,
        };
        Some(Self {
            url,
            options,
            patterns,
        })
    }

    pub(super) async fn run(
        &self,
        tool: &BashTool,
        context: Option<&ToolExecutionContext>,
        validate: &impl Fn() -> Result<()>,
    ) -> Result<String> {
        validate()?;
        let (_dir, mut cmd) = staged_git(&tool.sandbox, &self.url).await?;
        cmd.arg("ls-remote")
            .args(&self.options)
            .arg("--")
            .arg(self.url.as_str())
            .args(&self.patterns)
            .stdout(Stdio::piped());
        validate()?;
        run_git(cmd, context)
            .await
            .context("Anonymous Git reference lookup failed")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Fetch {
    pub url: Url,
    branch: Option<String>,
    no_tags: bool,
}

impl Fetch {
    pub(super) async fn parse(args: &[&str], cwd: &Path) -> Option<Self> {
        let mut origin_seen = false;
        let mut branch = None;
        let mut no_tags = false;
        for &arg in args {
            match arg {
                "-q" | "--quiet" | "--no-recurse-submodules" => {}
                "--no-tags" => no_tags = true,
                "origin" if !origin_seen => origin_seen = true,
                name if origin_seen && branch.is_none() && literal_ref(name) => {
                    branch = Some(name.to_string())
                }
                _ => return None,
            }
        }
        if !Path::new("/usr/bin/git").is_file() || !no_config(&cwd.join(".gitmodules")) {
            return None;
        }
        Some(Self {
            url: origin(cwd).await?,
            branch,
            no_tags,
        })
    }

    pub(super) async fn run(
        &self,
        tool: &BashTool,
        prepared: &PreparedCommand,
        context: Option<&ToolExecutionContext>,
        validate: &impl Fn() -> Result<()>,
    ) -> Result<String> {
        validate()?;
        let (dir, mut clone) = staged_git(&tool.sandbox, &self.url).await?;
        let scratch = dir.path().canonicalize()?;
        let remote = scratch.join("remote.git");
        clone.args([
            "-c",
            "fetch.fsckObjects=true",
            "clone",
            "--bare",
            "--template=",
            "--quiet",
            "--no-recurse-submodules",
        ]);
        if self.no_tags {
            clone.arg("--no-tags");
        }
        if let Some(branch) = &self.branch {
            clone.args(["--single-branch", "--branch", branch]);
        }
        clone.arg("--").arg(self.url.as_str()).arg(&remote);
        validate()?;
        run_git(clone, context)
            .await
            .context("Anonymous isolated Git download failed")?;

        self.import(tool, &prepared.cwd, &scratch, context, validate)
            .await
    }

    async fn import(
        &self,
        tool: &BashTool,
        cwd: &Path,
        scratch: &Path,
        context: Option<&ToolExecutionContext>,
        validate: &impl Fn() -> Result<()>,
    ) -> Result<String> {
        ensure!(
            origin(cwd).await.as_ref() == Some(&self.url),
            "Git origin changed"
        );
        let mut cmd = git_command(&tool.sandbox, cwd, scratch, Transport::Local)?;
        let local = Url::from_file_path(scratch.join("remote.git"))
            .map_err(|_| anyhow::anyhow!("Invalid Git scratch path"))?;
        cmd.arg("-c")
            .arg(format!("url.{local}.insteadOf={}", self.url))
            .args([
                "fetch",
                "--no-auto-maintenance",
                "--no-recurse-submodules",
                "--no-write-commit-graph",
            ]);
        if self.no_tags {
            cmd.arg("--no-tags");
        }
        cmd.arg("origin");
        if let Some(branch) = &self.branch {
            cmd.arg(format!("refs/heads/{branch}"));
        }
        validate()?;
        run_git(cmd, context)
            .await
            .context("Offline Git import failed")?;
        Ok(format!(
            "Fetched origin {} through isolated public HTTPS. Local import completed with networking blocked.",
            self.branch.as_deref().unwrap_or("(tracking branches)")
        ))
    }
}

/// Keep the scratch directory alive until the network child exits.
/// Command arguments are fixed by the caller and all input is passed as argv.
async fn staged_git(
    sandbox: &CommandSandbox,
    url: &Url,
) -> Result<(tempfile::TempDir, tokio::process::Command)> {
    let dir = tempfile::tempdir_in(sandbox.temp_dir().context("No sandbox scratch directory")?)?;
    let scratch = dir.path().canonicalize()?;
    let host = url.domain().context("Expected a Git host")?;
    let addresses = crate::tool::webfetch::resolve_safe_http_addresses(
        host,
        443,
        Duration::from_secs(8),
        false,
    )
    .await?;
    let ip = addresses
        .iter()
        .find(|a| a.is_ipv4())
        .context("Git requires a validated IPv4 address")?
        .ip();
    let mut cmd = git_command(sandbox, &scratch, &scratch, Transport::Https)?;
    cmd.arg("-c")
        .arg(format!("http.curloptResolve={host}:443:{ip}"))
        .args(["-c", "http.followRedirects=false"]);
    Ok((dir, cmd))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transport {
    Local,
    Https,
}

fn git_command(
    sandbox: &CommandSandbox,
    cwd: &Path,
    scratch: &Path,
    transport: Transport,
) -> Result<tokio::process::Command> {
    let network = transport == Transport::Https;
    let script = if network {
        // Require DNS pinning support. Limit the size of any individual
        // staging file, in addition to the overall command deadline.
        r#"/usr/bin/git help --config | /usr/bin/grep -qi '^http.curloptResolve$' || exit 1
ulimit -f 131072 || exit 1
exec /usr/bin/git "$@""#
    } else {
        r#"exec /usr/bin/git "$@""#
    };
    let (mut cmd, decision) = if network {
        sandbox
            .staged_download(script, scratch)
            .context("Git staging sandbox unavailable")?
    } else {
        sandbox.command("/bin/sh", script, cwd)
    };
    cmd.env_clear();
    if network {
        cmd.env(
            "GIT_CEILING_DIRECTORIES",
            scratch.parent().context("Missing scratch parent")?,
        );
    }
    ensure!(
        decision.confined && decision.network_denied != network,
        "Git sandbox posture changed"
    );
    cmd.env("PATH", "/usr/bin:/bin")
        .env("HOME", scratch)
        .env("TMPDIR", scratch)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", if network { "https" } else { "file" })
        .arg("--")
        .args([
            "--no-pager",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "credential.helper=",
            "-c",
            "core.fsmonitor=false",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::process_group::configure(&mut cmd);
    Ok(cmd)
}

async fn run_git(
    mut cmd: tokio::process::Command,
    context: Option<&ToolExecutionContext>,
) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut child = cmd.spawn()?;
    let mut group = crate::process_group::ProcessGroupGuard::new(child.id());
    if let Some(context) = context {
        context.sink().command_spawned(context.tool_call_id());
    }
    // Fetch/import discard stdout. Bound ls-remote before buffering output
    // from a repository with an arbitrarily large number of references.
    let mut bytes = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        const LIMIT: u64 = 5 * 1024 * 1024;
        let size = stdout.take(LIMIT + 1).read_to_end(&mut bytes).await?;
        ensure!(
            size as u64 <= LIMIT,
            "Too many Git references. Select a branch or tag."
        );
    }
    let status = child.wait().await?;
    group.disarm();
    ensure!(status.success(), "Git exited with {status}");
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(all(test, target_os = "macos"))]
#[tokio::test]
async fn local_import_updates_tracking_refs_without_network_or_hooks() {
    use super::tests::harness;
    use crate::interaction::PermissionDecision;
    use crate::sandbox::NetworkMode;
    use crate::tool::test_utils::TestFixture;

    let f = TestFixture::new();
    let (tool, _, _) = harness(&f, PermissionDecision::Deny);
    tool.sandbox.set_network_mode(NetworkMode::Auto);
    let cwd = f.project_root.canonicalize().unwrap();
    let dir = tempfile::tempdir_in(tool.sandbox.temp_dir().unwrap()).unwrap();
    let scratch = dir.path().canonicalize().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("/usr/bin/git")
            .current_dir(&cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &scratch)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    git(&["init", "--template=", "--quiet", "-b", "main"]);
    git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ]);
    git(&[
        "clone",
        "--bare",
        "--template=",
        "--quiet",
        "--no-recurse-submodules",
        ".",
        scratch.join("remote.git").to_str().unwrap(),
    ]);
    git(&["remote", "add", "origin", "https://github.com/org/repo.git"]);
    let fetch = Fetch::parse(&["origin", "main"], &cwd).await.unwrap();
    let staged = git_command(&tool.sandbox, &scratch, &scratch, Transport::Https).unwrap();
    let args = staged.as_std().get_args().collect::<Vec<_>>();
    assert!(!args[1].to_string_lossy().contains(cwd.to_str().unwrap()));
    assert!(
        args[1]
            .to_string_lossy()
            .contains(scratch.to_str().unwrap())
    );
    fetch
        .import(&tool, &cwd, &scratch, None, &|| Ok(()))
        .await
        .unwrap();
    assert_eq!(
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "--verify", "refs/remotes/origin/main"])
    );
    assert!(tool.sandbox.process_network_denied());
}
