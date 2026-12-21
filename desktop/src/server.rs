//! One `bonsai serve` child per open project.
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

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::desktop_trust::{Decision, Prompt, Reply};

const SETUP_PREFIX: &str = "Desktop provider setup ";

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
    pub(crate) trust: Decision,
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

// The first stdout frame is separate from all log and provider messages.
// A pending choice belongs to the exact canonical root the shell displayed.
fn choose_trust(
    prompt: &Prompt,
    workspace: &Path,
    change: Option<Decision>,
    ask: impl FnOnce() -> Result<Decision>,
) -> Result<(Reply, Decision)> {
    ensure!(
        prompt.root == workspace,
        "Workspace changed. Reopen this folder."
    );
    let decision = match (change, prompt.saved) {
        (None, None) => Some(ask()?),
        (value, _) => value,
    };
    let effective = decision
        .or(prompt.saved)
        .context("No workspace trust decision")?;
    Ok((
        Reply {
            root: workspace.into(),
            decision,
        },
        effective,
    ))
}

fn exchange_trust(
    child: &mut Child,
    workspace: &Path,
    change: Option<Decision>,
    ask: impl FnOnce() -> Result<Decision>,
) -> Result<Decision> {
    let output = child
        .stdout
        .take()
        .context("Missing workspace setup pipe")?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(output.take(32768)).read_line(&mut line);
        let _ = sender.send(result.map(|_| line));
    });
    let line = receiver
        .recv_timeout(STARTUP_TIMEOUT)
        .context("Workspace setup timed out")??;
    ensure!(line.ends_with('\n'), "Agent closed before workspace setup");
    let prompt = serde_json::from_str(&line).context("Invalid workspace trust request")?;
    let (reply, effective) = choose_trust(&prompt, workspace, change, ask)?;
    let input = child
        .stdin
        .as_mut()
        .context("Missing workspace input pipe")?;
    writeln!(input, "{}", serde_json::to_string(&reply)?)?;
    Ok(effective)
}

impl Server {
    /// Starts `bonsai serve` in `workspace` and waits until it can serve the UI.
    ///
    /// # Errors
    /// Fails when the engine cannot start, does not announce itself in time,
    /// exits early (its last stderr line is reported), or predates the
    /// built-in web UI.
    pub fn start(
        engine: &Path,
        workspace: &Path,
        change: Option<Decision>,
        ask_trust: impl FnOnce() -> Result<Decision>,
        mut prompt: impl FnMut(serde_json::Value) -> Result<serde_json::Value>,
    ) -> Result<Self> {
        let mut child = Command::new(engine)
            .args(["serve", "--desktop-setup"])
            .env("BONSAI_DOTENV", "0")
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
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
                if !line.starts_with(SETUP_PREFIX) {
                    eprintln!("[bonsai] {line}");
                }
                if !announced && let Some(announcement) = parse_announcement(&line) {
                    announced = true;
                    let _ = events.send(Ok(announcement));
                } else if !announced {
                    let _ = events.send(Err(line));
                }
            }
        });

        let trust = match exchange_trust(&mut child, workspace, change, ask_trust) {
            Ok(trust) => trust,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                // Preserve startup errors such as an existing workspace owner.
                if let Some(line) = ready.try_iter().filter_map(Result::err).last() {
                    return Err(error.context(line));
                }
                return Err(error);
            }
        };
        let mut deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut last_line = String::new();
        let announcement = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match ready.recv_timeout(left) {
                Ok(Ok(announcement)) => break announcement,
                Ok(Err(line)) => {
                    let Some(payload) = line.strip_prefix(SETUP_PREFIX) else {
                        last_line = line;
                        continue;
                    };
                    let result = (|| -> Result<()> {
                        let reply = prompt(serde_json::from_str(payload)?)?;
                        let stdin = child.stdin.as_mut().context("missing setup pipe")?;
                        writeln!(stdin, "{reply}")?;
                        Ok(())
                    })();
                    if let Err(error) = result {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                    // Operator input isn't part of the server startup timeout.
                    deadline = Instant::now() + STARTUP_TIMEOUT;
                    last_line.clear();
                }
                Err(_) => {
                    let _ = child.kill();
                    child.wait()?;
                    if last_line.is_empty() {
                        bail!("bonsai serve did not start");
                    }
                    bail!("bonsai serve did not start: {last_line}");
                }
            }
        };
        drop(child.stdin.take());
        let mut server = Self {
            child,
            origin: announcement.origin,
            token: String::new(),
            trust,
        };
        server.token = std::fs::read_to_string(&announcement.token_path)
            .with_context(|| format!("could not read {}", announcement.token_path.display()))?
            .trim()
            .to_owned();
        if server.token.is_empty() {
            bail!("token file {} is empty", announcement.token_path.display());
        }
        if !serves_ui(&server.origin) {
            bail!("The bundled agent could not serve the web UI. Reinstall Bonsai Desktop.");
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
    fn only_a_new_folder_prompts_and_review_overrides_a_saved_choice() {
        let root = Path::new("/work/project");
        let mut prompt = Prompt {
            root: root.into(),
            saved: None,
        };
        assert!(choose_trust(&prompt, root, None, || bail!("cancelled")).is_err());
        let (reply, state) =
            choose_trust(&prompt, root, None, || Ok(Decision::Restricted)).unwrap();
        assert_eq!(reply.decision, Some(Decision::Restricted));
        assert_eq!(state, Decision::Restricted);
        for saved in [Decision::Restricted, Decision::Trusted] {
            prompt.saved = Some(saved);
            let (reply, state) = choose_trust(&prompt, root, None, || panic!()).unwrap();
            assert!(reply.decision.is_none());
            assert_eq!(state, saved);
        }
        let (_, state) =
            choose_trust(&prompt, root, Some(Decision::Restricted), || panic!()).unwrap();
        assert_eq!(state, Decision::Restricted);
        assert!(
            choose_trust(
                &prompt,
                Path::new("/other"),
                Some(Decision::Trusted),
                || panic!()
            )
            .is_err()
        );
    }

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
