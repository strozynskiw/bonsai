//! Thin desktop shell for the bonsai built-in web UI.
//!
//! The shell owns no agent logic. It starts `bonsai serve` in a workspace,
//! waits for the server's announcement line on stderr, reads the scoped token
//! from the file the server names, and opens a window on the server's own
//! origin with the token handed over through a native initialization script.
//! The page consumes and deletes `window.__BONSAI_SHELL_TOKEN__` on load, so
//! the token never appears in a URL, in storage, or in a paste dialog.
//!
//! Usage: `bonsai-desktop [WORKSPACE]`. `BONSAI_BIN` overrides the `bonsai`
//! binary found on `PATH`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

/// How long `bonsai serve` may take to prepare the runtime before the shell
/// gives up on it.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the server may drain running sessions after SIGINT.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(35);

/// Where the started server listens and how to authenticate to it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Announcement {
    origin: String,
    token_path: PathBuf,
}

/// Parses `Experimental server {origin}; token {id} in {path}`.
fn parse_announcement(line: &str) -> Option<Announcement> {
    let rest = line.strip_prefix("Experimental server ")?;
    let (origin, rest) = rest.split_once("; token ")?;
    let (_id, path) = rest.split_once(" in ")?;
    if !(origin.starts_with("http://") || origin.starts_with("https://")) || path.is_empty() {
        return None;
    }
    Some(Announcement {
        origin: origin.to_owned(),
        token_path: PathBuf::from(path),
    })
}

/// A script that hands the token to the page only on the server's origin.
fn initialization_script(origin: &str, token: &str) -> Result<String> {
    let origin = serde_json::to_string(origin)?;
    let token = serde_json::to_string(token)?;
    Ok(format!(
        "if (window.location.origin === {origin}) {{ window.__BONSAI_SHELL_TOKEN__ = {token}; }}"
    ))
}

/// The running `bonsai serve` child, stopped when the app exits.
#[derive(Debug, Default)]
struct Sidecar(Mutex<Option<Child>>);

impl Sidecar {
    fn stop(&self) {
        let Ok(mut slot) = self.0.lock() else { return };
        let Some(mut child) = slot.take() else { return };
        interrupt(&child);
        let deadline = std::time::Instant::now() + SHUTDOWN_GRACE;
        while std::time::Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Asks the server for a graceful shutdown: it drains sessions on SIGINT.
#[cfg(unix)]
fn interrupt(child: &Child) {
    let _ = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
}

#[cfg(not(unix))]
fn interrupt(_child: &Child) {}

fn bonsai_binary() -> PathBuf {
    std::env::var_os("BONSAI_BIN").map_or_else(|| PathBuf::from("bonsai"), PathBuf::from)
}

fn workspace() -> Result<PathBuf> {
    let dir = match std::env::args_os().nth(1) {
        Some(arg) => PathBuf::from(arg),
        None => std::env::current_dir()?,
    };
    dir.canonicalize()
        .with_context(|| format!("workspace {} is not accessible", dir.display()))
}

/// Starts `bonsai serve`, waits for its announcement and reads the token.
///
/// Stderr keeps being forwarded after the announcement so the pipe never
/// fills and the server's own diagnostics stay visible.
fn launch(binary: &Path, workspace: &Path) -> Result<(Child, Announcement, String)> {
    let mut child = Command::new(binary)
        .arg("serve")
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start {} serve", binary.display()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("serve stderr was not captured"))?;

    let (found, ready) = mpsc::channel();
    std::thread::spawn(move || {
        let mut found = Some(found);
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[bonsai] {line}");
            if let Some(announcement) = parse_announcement(&line)
                && let Some(sender) = found.take()
            {
                let _ = sender.send(announcement);
            }
        }
    });

    let announcement = match ready.recv_timeout(STARTUP_TIMEOUT) {
        Ok(announcement) => announcement,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("bonsai serve did not become ready: {error}");
        }
    };
    let token = std::fs::read_to_string(&announcement.token_path)
        .with_context(|| format!("could not read {}", announcement.token_path.display()))?
        .trim()
        .to_owned();
    if token.is_empty() {
        bail!("token file {} is empty", announcement.token_path.display());
    }
    Ok((child, announcement, token))
}

fn open_console(app: &tauri::AppHandle, announcement: &Announcement, token: &str) -> Result<()> {
    let url = format!("{}/", announcement.origin).parse()?;
    WebviewWindowBuilder::new(app, "console", WebviewUrl::External(url))
        .title("bonsai")
        .inner_size(1360.0, 860.0)
        .min_inner_size(720.0, 480.0)
        .initialization_script(initialization_script(&announcement.origin, token)?)
        .build()?;
    if let Some(loading) = app.get_webview_window("loading") {
        let _ = loading.close();
    }
    Ok(())
}

fn main() -> Result<()> {
    let workspace = workspace()?;
    let binary = bonsai_binary();

    let app = tauri::Builder::default()
        .manage(Sidecar::default())
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "loading", WebviewUrl::App("index.html".into()))
                .title("bonsai")
                .inner_size(420.0, 200.0)
                .resizable(false)
                .build()?;
            let handle = app.handle().clone();
            std::thread::spawn(move || match launch(&binary, &workspace) {
                Ok((child, announcement, token)) => {
                    if let Ok(mut slot) = handle.state::<Sidecar>().0.lock() {
                        *slot = Some(child);
                    }
                    let opener = handle.clone();
                    let opened = handle.run_on_main_thread(move || {
                        if let Err(error) = open_console(&opener, &announcement, &token) {
                            eprintln!("bonsai-desktop: {error:#}");
                            opener.exit(1);
                        }
                    });
                    if let Err(error) = opened {
                        eprintln!("bonsai-desktop: {error:#}");
                        handle.exit(1);
                    }
                }
                Err(error) => {
                    eprintln!("bonsai-desktop: {error:#}");
                    handle.exit(1);
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("could not build the desktop shell")?;

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            handle.state::<Sidecar>().stop();
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcement_line_is_parsed() {
        let line = "Experimental server http://127.0.0.1:51234; token tok_abc in /home/u/.bonsai/server-token-xyz";
        assert_eq!(
            parse_announcement(line),
            Some(Announcement {
                origin: "http://127.0.0.1:51234".into(),
                token_path: PathBuf::from("/home/u/.bonsai/server-token-xyz"),
            })
        );
    }

    #[test]
    fn unrelated_lines_are_ignored() {
        assert_eq!(parse_announcement("Browser UI http://127.0.0.1:1/"), None);
        assert_eq!(
            parse_announcement("Experimental server ftp://x; token a in /p"),
            None
        );
        assert_eq!(
            parse_announcement("Experimental server http://x; token a in "),
            None
        );
    }

    #[test]
    fn initialization_script_is_origin_bound_and_escaped() {
        let script = initialization_script("http://127.0.0.1:1", "a\"b</script>").unwrap();
        assert!(script.starts_with("if (window.location.origin === \"http://127.0.0.1:1\")"));
        assert!(script.contains(r#""a\"b</script>""#));
    }
}
