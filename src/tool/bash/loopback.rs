//! Reads from a server on this computer, such as a development server.
//!
//! The sandbox that blocks the network blocks `localhost` as well. Bonsai then
//! makes the request itself and hands the answer to the command, so that no
//! process needs an exception.

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use reqwest::{Method, Url};

use super::BashTool;
use super::command::{ShellSeparator, analyze_command, first_shell_separator};
use crate::tool::risk::loopback_read;

const MAX_BYTES: usize = 5 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
/// What `curl` exits with when nobody listens, and for an HTTP error with `-f`.
const EXIT_NO_CONNECTION: u8 = 7;
const EXIT_HTTP_ERROR: u8 = 22;

/// What a `curl` command prints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Shown {
    headers: bool,
    /// `-o /dev/null` leaves the body out.
    no_body: bool,
    /// `-w '%{http_code}'`, with a line break when asked for one.
    status: Option<&'static str>,
}

/// One `curl` request that only reads from this computer. The grammar is
/// closed: any option it does not know leaves the command to the usual rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::tool) struct LoopbackRead {
    method: Method,
    url: Url,
    shown: Shown,
    fails_on_error: bool,
    timeout: Option<Duration>,
}

impl LoopbackRead {
    pub(in crate::tool) fn parse(arguments: &[&str]) -> Option<Self> {
        let mut shown = Shown::default();
        let mut method = Method::GET;
        let mut url = None;
        let mut fails_on_error = false;
        let mut timeout = None;
        let mut words = arguments.iter().copied();
        while let Some(word) = words.next() {
            match word {
                "--silent" | "--show-error" => {}
                "--fail" => fails_on_error = true,
                "--include" => shown.headers = true,
                "--head" => method = Method::HEAD,
                "-m" | "--max-time" | "--connect-timeout" => {
                    let seconds = words.next()?.parse::<u16>().ok()?;
                    timeout = Some(Duration::from_secs(seconds.into()));
                }
                "-o" | "--output" if words.next() == Some("/dev/null") => shown.no_body = true,
                "-w" | "--write-out" => {
                    shown.status = Some(match words.next()? {
                        "%{http_code}" | "%{response_code}" => "",
                        "%{http_code}\\n" | "%{response_code}\\n" | "%{http_code}\n" => "\n",
                        _ => return None,
                    });
                }
                "-X" | "--request" => match words.next()? {
                    "GET" => {}
                    "HEAD" => method = Method::HEAD,
                    _ => return None,
                },
                word if word.starts_with('-') => {
                    let flags = word.strip_prefix('-').filter(|flags| !flags.is_empty())?;
                    for flag in flags.chars() {
                        match flag {
                            's' | 'S' => {}
                            'f' => fails_on_error = true,
                            'i' => shown.headers = true,
                            'I' => method = Method::HEAD,
                            _ => return None,
                        }
                    }
                }
                word if url.is_none() => url = Some(loopback_url(word)?),
                _ => return None,
            }
        }
        Some(Self {
            method,
            url: url?,
            shown,
            fails_on_error,
            timeout,
        })
    }

    async fn fetch(&self) -> Result<Answer, reqwest::Error> {
        let port = self.url.port_or_known_default().unwrap_or(80);
        // `localhost` never depends on a name server or the hosts file.
        let addresses = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ];
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs("localhost", &addresses)
            .timeout(self.timeout.unwrap_or(TIMEOUT).min(TIMEOUT))
            .build()?
            .request(self.method.clone(), self.url.clone())
            .send()
            .await?;
        let status = response.status();
        let mut text = Vec::new();
        if self.shown.headers || self.method == Method::HEAD {
            let _ = write!(text, "{:?} {status}\r\n", response.version());
            for (name, value) in response.headers() {
                let _ = write!(text, "{name}: ");
                text.extend_from_slice(value.as_bytes());
                text.extend_from_slice(b"\r\n");
            }
            text.extend_from_slice(b"\r\n");
        }
        let failed = self.fails_on_error && (status.is_client_error() || status.is_server_error());
        let mut body = response.bytes_stream();
        let mut size = 0;
        while let Some(part) = body.next().await {
            let part = part?;
            let part = &part[..part.len().min(MAX_BYTES - size)];
            size += part.len();
            text.extend_from_slice(part);
            if size == MAX_BYTES {
                break;
            }
        }
        if failed || self.shown.no_body {
            text.clear();
        }
        if let Some(end) = self.shown.status {
            let _ = write!(text, "{}{end}", status.as_u16());
        }
        Ok(Answer {
            text,
            exit_code: if failed { EXIT_HTTP_ERROR } else { 0 },
            message: failed
                .then(|| format!("The requested URL returned error: {}", status.as_u16())),
        })
    }
}

/// What `curl` would have printed.
#[derive(Debug)]
struct Answer {
    text: Vec<u8>,
    exit_code: u8,
    message: Option<String>,
}

fn loopback_url(word: &str) -> Option<Url> {
    // `curl` adds the scheme itself. Characters it gives a meaning, such as
    // `{a,b}` and `user@host`, are left out.
    let rest = word.strip_prefix("http://").unwrap_or(word);
    let address = rest.strip_prefix("[::1]").unwrap_or(rest);
    if !address
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._~/:?=&%,+".contains(&byte))
        || rest.contains("://")
    {
        return None;
    }
    let url = Url::parse(&format!("http://{rest}")).ok()?;
    // As written, so that no other spelling of an address gets through.
    let host = if address.len() < rest.len() {
        "[::1]"
    } else {
        rest.split(['/', ':', '?']).next()?
    };
    (matches!(host, "localhost" | "127.0.0.1" | "[::1]") && url.host_str() == Some(host))
        .then_some(url)
}

/// A command that gets the answer from a file instead of a server. The file
/// lives as long as this value.
#[derive(Debug)]
pub(super) struct Replayed {
    pub(super) command: String,
    _answer: tempfile::NamedTempFile,
}

impl BashTool {
    /// For `curl localhost…`, alone or at the start of a pipe, make the
    /// request and return the command to run in the sandbox. The caller has
    /// authorized the command as it was written.
    pub(super) async fn replay_loopback_read(&self, command: &str) -> Result<Option<Replayed>> {
        let (stage, rest) = match first_shell_separator(command) {
            None => (command, ""),
            Some((end, ShellSeparator::Pipe)) => command.split_at(end),
            Some(_) => return Ok(None),
        };
        let stage = stage.trim();
        let stage = ["2>/dev/null", "2> /dev/null", "2>&1"]
            .iter()
            .find_map(|redirect| stage.strip_suffix(redirect))
            .filter(|stage| stage.ends_with(char::is_whitespace))
            .unwrap_or(stage);
        let Some(read) = loopback_read(&analyze_command(stage)) else {
            return Ok(None);
        };
        let answer = read.fetch().await.unwrap_or_else(|error| Answer {
            text: Vec::new(),
            exit_code: EXIT_NO_CONNECTION,
            message: Some(format!(
                "Failed to connect to {}: {}",
                read.url.host_str().unwrap_or_default(),
                if error.is_timeout() {
                    "timed out"
                } else {
                    "no answer"
                }
            )),
        });
        let mut file = match self.sandbox.temp_dir() {
            Some(folder) => tempfile::NamedTempFile::new_in(folder),
            None => tempfile::NamedTempFile::new(),
        }
        .context("could not store the answer of the local server")?;
        file.write_all(&answer.text)?;
        file.flush()?;
        let path = file.path().to_string_lossy().replace('\'', "'\\''");
        let mut command = format!("(cat '{path}'");
        if let Some(message) = &answer.message {
            command.push_str(&format!(
                "; echo 'curl: ({}) {message}' >&2; exit {}",
                answer.exit_code, answer.exit_code
            ));
        }
        command.push(')');
        command.push_str(rest);
        Ok(Some(Replayed {
            command,
            _answer: file,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::interaction::InteractionService;
    use crate::tool::test_utils::TestFixture;

    fn parse(command: &str) -> Option<LoopbackRead> {
        let words: Vec<&str> = command.split(' ').collect();
        LoopbackRead::parse(&words)
    }

    #[test]
    fn plain_reads_from_this_computer_are_recognized() {
        for command in [
            "localhost:3000",
            "-s http://localhost:3000/health",
            "-sS -f http://127.0.0.1:8080/api/items?limit=5&page=2",
            "-I http://[::1]:3000/",
            "-X GET http://localhost/",
            "-s -o /dev/null -w %{http_code} http://localhost:3000/",
            "--max-time 5 -i http://localhost:3000/a%20b",
        ] {
            assert!(parse(command).is_some(), "{command}");
        }
    }

    #[test]
    fn anything_that_sends_writes_or_leaves_is_not() {
        for command in [
            // Another computer.
            "https://example.org/",
            "http://localhost.example.org/",
            "http://localhost:80@example.org/",
            "http://127.0.0.1.example.org/",
            "http://example.org/localhost",
            "http://2130706433/",
            "http://0.0.0.0:3000/",
            "http://localhost:3000/ http://example.org/",
            "-L http://localhost:3000/",
            "-x example.org:80 http://localhost:3000/",
            "--resolve localhost:3000:10.0.0.1 http://localhost:3000/",
            "http://{localhost,example.org}/",
            // Data, files and settings.
            "-X POST http://localhost:3000/",
            "-X DELETE http://localhost:3000/items/1",
            "-d a=1 http://localhost:3000/",
            "-T file http://localhost:3000/",
            "-F a=@file http://localhost:3000/",
            "-H @file http://localhost:3000/",
            "-o out http://localhost:3000/",
            "-O http://localhost:3000/a",
            "-w @file http://localhost:3000/",
            "-w %output{out} http://localhost:3000/",
            "-K config http://localhost:3000/",
            "-so out http://localhost:3000/",
            "file:///etc/passwd",
            "",
            "-s",
        ] {
            assert_eq!(parse(command), None, "{command}");
        }
    }

    /// Answers every connection and returns its address and the first lines
    /// it got.
    async fn server(answer: &'static str) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0; 4096];
                let length = stream.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..length]).into_owned();
                let line = request.lines().next().unwrap_or_default().to_string();
                log.lock().unwrap().push(line);
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        (address, seen)
    }

    fn tool(fixture: &TestFixture) -> BashTool {
        BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            Arc::new(InteractionService::noninteractive()),
        )
    }

    /// What the shell prints and returns for the replayed command.
    async fn run(command: &str) -> Option<(String, Option<i32>)> {
        let fixture = TestFixture::new();
        let replayed = tool(&fixture)
            .replay_loopback_read(command)
            .await
            .unwrap()?;
        let output = std::process::Command::new(crate::util::shell::model_shell())
            .args(["-c", &replayed.command])
            .output()
            .unwrap();
        Some((
            String::from_utf8(output.stdout).unwrap(),
            output.status.code(),
        ))
    }

    const FOUND: &str = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\na\nb\n$x";
    const MISSING: &str =
        "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\ngone";
    const MOVED: &str = "HTTP/1.1 302 Found\r\nLocation: http://example.org/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    #[tokio::test]
    async fn the_command_gets_the_answer_of_the_server() {
        let (address, seen) = server(FOUND).await;
        let port = address.port();
        for (command, printed) in [
            (
                format!("curl -s 'http://localhost:{port}/a?b=1'"),
                "a\nb\n$x",
            ),
            (format!("curl -s http://127.0.0.1:{port}/ | head -1"), "a\n"),
            (
                format!("curl -s http://127.0.0.1:{port}/ 2>/dev/null | wc -c | tr -d ' '"),
                "6\n",
            ),
            (
                format!("curl -s -o /dev/null -w '%{{http_code}}' http://127.0.0.1:{port}/"),
                "200",
            ),
        ] {
            let (text, code) = run(&command).await.unwrap();
            assert_eq!((text.as_str(), code), (printed, Some(0)), "{command}");
        }
        assert_eq!(seen.lock().unwrap()[0], "GET /a?b=1 HTTP/1.1");
        let (text, _) = run(&format!("curl -sI http://127.0.0.1:{port}/"))
            .await
            .unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert_eq!(seen.lock().unwrap().last().unwrap(), "HEAD / HTTP/1.1");
    }

    #[tokio::test]
    async fn errors_look_like_those_of_curl_and_redirects_stop() {
        let (address, _) = server(MISSING).await;
        let url = format!("http://{address}/");
        assert_eq!(
            run(&format!("curl -s {url}")).await,
            Some(("gone".into(), Some(0)))
        );
        assert_eq!(
            run(&format!("curl -sf {url}")).await,
            Some((String::new(), Some(22)))
        );
        let (address, seen) = server(MOVED).await;
        let command = format!("curl -s http://{address}/");
        assert_eq!(run(&command).await, Some((String::new(), Some(0))));
        assert_eq!(seen.lock().unwrap().len(), 1);

        // Nobody listens on a port that was just given back.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .unwrap()
            .port();
        let command = format!("curl -s http://127.0.0.1:{port}/");
        assert_eq!(run(&command).await, Some((String::new(), Some(7))));
    }

    #[tokio::test]
    async fn other_commands_are_left_alone() {
        let (address, seen) = server(FOUND).await;
        for command in [
            format!("curl -d a=1 http://{address}/"),
            format!("curl -s http://{address}/ && ls"),
            format!("curl -s http://{address}/ > out"),
            format!("ls | curl -s http://{address}/"),
            format!("echo $(curl -s http://{address}/)"),
            format!("x=1 curl -s http://{address}/"),
            format!("curl -s http://{address}/$x"),
            format!("sudo curl -s http://{address}/"),
        ] {
            assert!(run(&command).await.is_none(), "{command}");
        }
        assert!(seen.lock().unwrap().is_empty());
    }
}
