//! One `bonsai serve` child per open workspace window.
//!
//! The server prints `Experimental server {origin}; token {id} in {path}` on
//! stderr once it listens; the token itself is read from that 0600 file and
//! never travels through argv, environment or a URL.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

/// How long `bonsai serve` may take to prepare the runtime.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the server may drain running sessions after SIGINT.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(35);

/// Where a started server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub origin: String,
    pub token_path: PathBuf,
}

/// A running server for one workspace.
#[derive(Debug)]
pub struct Server {
    child: Child,
    pub origin: String,
    pub token: String,
}

/// Parses `Experimental server {origin}; token {id} in {path}`.
pub fn parse_announcement(line: &str) -> Option<Announcement> {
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

impl Server {
    /// Starts `bonsai serve` in `workspace` and waits until it can serve the UI.
    ///
    /// # Errors
    /// Fails when the engine cannot start, does not announce itself in time,
    /// exits early (its last stderr line is reported), or predates the
    /// built-in web UI.
    pub fn start(engine: &Path, workspace: &Path) -> Result<Self> {
        let mut child = Command::new(engine)
            .arg("serve")
            .current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("could not start {} serve", engine.display()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("serve stderr was not captured"))?;

        let (events, ready) = mpsc::channel();
        std::thread::spawn(move || {
            let mut announced = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[bonsai] {line}");
                if !announced && let Some(announcement) = parse_announcement(&line) {
                    announced = true;
                    let _ = events.send(Ok(announcement));
                } else if !announced {
                    let _ = events.send(Err(line));
                }
            }
        });

        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut last_line = String::new();
        let announcement = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match ready.recv_timeout(left) {
                Ok(Ok(announcement)) => break announcement,
                Ok(Err(line)) => last_line = line,
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if last_line.is_empty() {
                        bail!("bonsai serve did not start");
                    }
                    bail!("bonsai serve did not start: {last_line}");
                }
            }
        };
        let mut server = Self {
            child,
            origin: announcement.origin,
            token: String::new(),
        };
        server.token = std::fs::read_to_string(&announcement.token_path)
            .with_context(|| format!("could not read {}", announcement.token_path.display()))?
            .trim()
            .to_owned();
        if server.token.is_empty() {
            bail!("token file {} is empty", announcement.token_path.display());
        }
        if !serves_ui(&server.origin) {
            bail!(
                "This bonsai CLI predates the desktop app's web UI. Update it with `bonsai update` (or `brew upgrade bonsai`) and reopen the folder."
            );
        }
        Ok(server)
    }

    /// Asks the server to drain and stop, then kills it after a grace period.
    pub fn stop(mut self) {
        interrupt(&self.child);
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Checks that `GET /` answers 200: older engines serve only the API.
fn serves_ui(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("http://") else {
        // Loopback serve never uses TLS; trust a TLS origin as-is.
        return true;
    };
    let Ok(address) = authority.parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_secs(5)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let request = format!("HEAD / HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 16];
    let read = stream.read(&mut head).unwrap_or(0);
    head[..read].starts_with(b"HTTP/1.1 200")
}

/// SIGINT lets the server drain sessions and release the workspace lock.
#[cfg(unix)]
fn interrupt(child: &Child) {
    let _ = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
}

#[cfg(not(unix))]
fn interrupt(_child: &Child) {}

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
    fn an_unreachable_origin_does_not_serve_the_ui() {
        assert!(!serves_ui("http://127.0.0.1:1"));
        assert!(!serves_ui("http://not-an-address"));
    }
}
