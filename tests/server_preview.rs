use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

#[path = "support/host.rs"]
mod host;
use host::{PYTHON, Stop, own_group, stop, user_env};

/// Decode the server fixture's single-line JSON frames. A transport chunk
/// may contain several events or split a line, even in the middle of UTF-8.
#[derive(Default)]
struct PreviewFrames {
    partial: Vec<u8>,
    events: Vec<Value>,
}

impl PreviewFrames {
    fn push(&mut self, chunk: &[u8]) -> Result<()> {
        for &byte in chunk {
            if byte == b'\r' {
                continue;
            }
            self.partial.push(byte);
            if !self.partial.ends_with(b"\n\n") {
                continue;
            }
            let frame = std::str::from_utf8(&self.partial)?;
            let field = |key: &str| frame.lines().find_map(|line| line.strip_prefix(key));
            if let Some(data) = field("data: ") {
                self.events.push(json!({
                    "event":field("event: ").context("SSE event")?,
                    "id":field("id: "),
                    "data":serde_json::from_str::<Value>(data)?
                }));
            }
            self.partial.clear();
        }
        Ok(())
    }
}

async fn first_frames(response: &mut reqwest::Response, count: usize) -> Result<Vec<Value>> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut frames = PreviewFrames::default();
        while frames.events.len() < count {
            frames.push(&response.chunk().await?.context("SSE ended early")?)?;
        }
        Ok(frames.events)
    })
    .await?
}

#[test]
fn preview_stream_handles_any_split_between_or_inside_frames() -> Result<()> {
    let stream = concat!(
        ": keep-alive\r\n\r\n",
        "event: reset\ndata: {}\n\n",
        "event: snapshot\r\nid: fresh\r\ndata: {\"title\":\"工具\"}\r\n\r\n",
    )
    .as_bytes();
    for split in 0..=stream.len() {
        let mut frames = PreviewFrames::default();
        frames.push(&stream[..split])?;
        frames.push(&stream[split..])?;
        assert_eq!(
            frames.events,
            [
                json!({"event":"reset","id":null,"data":{}}),
                json!({"event":"snapshot","id":"fresh","data":{"title":"工具"}}),
            ],
            "split {split}"
        );
    }
    Ok(())
}
fn binary() -> PathBuf {
    std::env::var_os("BONSAI_SURFACE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_bonsai")))
}
fn command(home: &Path, workspace: &Path, provider: &str) -> Command {
    let mut cmd = Command::new(binary());
    own_group(&mut cmd)
        .current_dir(workspace)
        .env_clear()
        .kill_on_drop(true)
        .envs(user_env(home))
        .env("BONSAI_HOME", home.join("state"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("BONSAI_DOTENV", "0")
        .env("BONSAI_DISABLE_KEYRING", "1")
        .env("BONSAI_DISABLE_MODELS_FETCH", "1")
        .env("BONSAI_MEMORY_EMBEDDINGS", "off")
        .env("BONSAI_EPISODES", "0")
        .env("BONSAI_PROVIDER", "openai-compatible")
        .env("OPENAI_COMPATIBLE_MODEL", "acceptance-model")
        .env("OPENAI_COMPATIBLE_API_KEY", "qualification-synthetic")
        .env("OPENAI_COMPATIBLE_BASE_URL", format!("{provider}/v1"));
    cmd
}
struct Server {
    child: Child,
    url: String,
    token: String,
    client: reqwest::Client,
}
impl Server {
    async fn start(home: &Path, workspace: &Path, provider: &str) -> Result<Self> {
        Self::launch(command(home, workspace, provider).arg("serve"), &[]).await
    }

    async fn launch(cmd: &mut Command, replies: &[Value]) -> Result<Self> {
        Self::launch_with_trust(cmd, replies, None).await
    }

    async fn launch_with_trust(
        cmd: &mut Command,
        replies: &[Value],
        trust: Option<(Value, Value)>,
    ) -> Result<Self> {
        let desktop = cmd.as_std().get_args().any(|arg| arg == "--desktop-setup");
        let mut replies = replies.iter();
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(if desktop {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped())
            .spawn()?;
        if desktop {
            let root = cmd
                .as_std()
                .get_current_dir()
                .context("workspace")?
                .canonicalize()?;
            let stdout = child.stdout.take().context("missing trust pipe")?;
            let line = tokio::time::timeout(
                Duration::from_secs(30),
                BufReader::new(stdout).lines().next_line(),
            )
            .await??
            .context("no workspace trust prompt")?;
            let prompt: Value = serde_json::from_str(&line)?;
            assert_eq!(prompt["root"], json!(root));
            let decision = match trust {
                Some((saved, decision)) => {
                    assert_eq!(prompt["saved"], saved);
                    decision
                }
                None if prompt["saved"].is_null() => json!("restricted"),
                None => Value::Null,
            };
            let reply = json!({"root": root, "decision": decision});
            child
                .stdin
                .as_mut()
                .context("trust reply")?
                .write_all(format!("{reply}\n").as_bytes())
                .await?;
        }
        let stderr = child.stderr.take().context("missing stderr")?;
        let mut lines = BufReader::new(stderr).lines();
        let (url, token) = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(line) = lines.next_line().await? {
                anyhow::ensure!(
                    !line.contains("synthetic-desktop-secret"),
                    "key in diagnostics"
                );
                if let Some(prompt) = line.strip_prefix("Desktop provider setup ") {
                    let prompt: Value = serde_json::from_str(prompt)?;
                    let reply = replies.next().context("unexpected provider prompt")?;
                    let providers = prompt["providers"].as_array().context("providers")?;
                    for (id, method) in [
                        ("deepseek", "key"),
                        ("openai-compatible", "ready"),
                        ("mimo-coding-plan", "endpoint_key"),
                    ] {
                        assert!(
                            providers
                                .iter()
                                .any(|p| p["id"] == id && p["method"] == method)
                        );
                    }
                    assert!(!line.contains("qualification-synthetic"));
                    child
                        .stdin
                        .as_mut()
                        .context("setup pipe")?
                        .write_all(format!("{reply}\n").as_bytes())
                        .await?;
                }
                if let Some(line) = line.strip_prefix("Experimental server ") {
                    anyhow::ensure!(replies.next().is_none(), "skipped provider setup");
                    let (url, rest) = line.split_once("; token ").context("startup URL")?;
                    let (_, file) = rest.split_once(" in ").context("startup token path")?;
                    return Ok::<_, anyhow::Error>((
                        format!("{url}/api/experimental/v0"),
                        tokio::fs::read_to_string(file).await?,
                    ));
                }
            }
            anyhow::bail!("server exited before readiness")
        })
        .await
        .context("server readiness timeout")??;
        // Drain diagnostics without retaining sensitive session content.
        tokio::spawn(async move { while lines.next_line().await.ok().flatten().is_some() {} });
        Ok(Self {
            child,
            url,
            token,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(45))
                .build()?,
        })
    }
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let r = self
            .client
            .post(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await?;
        let status = r.status();
        let body: Value = r.json().await?;
        anyhow::ensure!(status.is_success(), "POST {path}: {status} {body}");
        Ok(body)
    }
    async fn get(&self, path: &str) -> Result<Value> {
        Ok(self
            .client
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn python(&self, args: &[&str]) -> Result<Value> {
        use std::io::Write;
        let mut token = tempfile::NamedTempFile::new()?;
        token.write_all(self.token.as_bytes())?;
        let output = Command::new(PYTHON)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/server_client.py"))
            .args(["--url", &self.url, "--token-file"])
            .arg(token.path())
            .args(args)
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success(),
            "Python client: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    async fn stop(&mut self) -> Result<()> {
        stop_server(&mut self.child, Stop::Interrupt).await
    }
}

async fn stop_server(child: &mut Child, how: Stop) -> Result<()> {
    let pid = child.id().context("server PID")?;
    stop(pid, how)?;
    anyhow::ensure!(
        tokio::time::timeout(Duration::from_secs(35), child.wait())
            .await??
            .success(),
        "server shutdown failed"
    );
    Ok(())
}

#[tokio::test]
async fn startup_token_cleanup_requires_an_expired_owned_file_or_shutdown() -> Result<()> {
    use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};

    // Keep this test independent of the bearer value. A response proves that
    // startup reached the listener before we interrupt the child.
    async fn start(home: &Path, root: &Path) -> Result<(Child, PathBuf)> {
        let mut child = command(home, root, "http://127.0.0.1:9")
            .arg("serve")
            .stderr(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stderr.take().context("stderr")?).lines();
        let (origin, path) = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(line) = lines.next_line().await? {
                if let Some(line) = line.strip_prefix("Experimental server ") {
                    let (origin, rest) = line.split_once("; token ").context("origin")?;
                    let (_, path) = rest.split_once(" in ").context("startup file")?;
                    return Ok::<_, anyhow::Error>((origin.to_owned(), PathBuf::from(path)));
                }
            }
            anyhow::bail!("no startup announcement")
        })
        .await??;
        tokio::spawn(async move { while lines.next_line().await.ok().flatten().is_some() {} });
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()?
            .head(origin)
            .send()
            .await?;
        Ok((child, path))
    }

    let home = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let state = home.path().join("state");
    let (mut child, startup) = start(home.path(), root.path()).await?;
    assert!(startup.is_file());
    stop_server(&mut child, Stop::Interrupt).await?;
    assert!(!startup.try_exists()?);
    let mut db = SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(state.join("bonsai.db")),
    )
    .await?;
    let revoked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_tokens WHERE revoked=1")
        .fetch_one(&mut db)
        .await?;
    assert_eq!(revoked, 1);

    let (mut child, startup) = start(home.path(), root.path()).await?;
    stop_server(&mut child, Stop::Terminate).await?;
    assert!(!startup.try_exists()?);

    let (mut child, orphan) = start(home.path(), root.path()).await?;
    child.kill().await?;
    let (mut child, replaced) = start(home.path(), root.path()).await?;
    assert!(orphan.is_file(), "not yet expired");
    child.kill().await?;
    std::fs::rename(&replaced, state.join("moved"))?;
    std::fs::write(&replaced, [0; 43])?;
    let minted = state.join(format!("server-token-web-{}", "z".repeat(43)));
    let status = command(home.path(), root.path(), "http://127.0.0.1:9")
        .args(["serve", "token", "mint", "--output"])
        .arg(&minted)
        .stdout(Stdio::null())
        .status()
        .await?;
    assert!(status.success());
    sqlx::query("UPDATE server_tokens SET expires_at_ms=0")
        .execute(&mut db)
        .await?;

    let (mut child, startup) = start(home.path(), root.path()).await?;
    assert!(!orphan.try_exists()?, "expired crash file");
    assert!(replaced.is_file() && minted.is_file());
    std::fs::rename(&startup, state.join("displaced"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&minted, &startup)?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&minted, &startup)?;
    stop_server(&mut child, Stop::Interrupt).await?;
    assert!(startup.is_symlink() && minted.is_file());
    let revoked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_tokens WHERE revoked=1")
        .fetch_one(&mut db)
        .await?;
    assert_eq!(revoked, 4, "three normal stops and the expired crash");
    Ok(())
}

/// Over SSH there is no browser to open, so the terminal shows the link.
#[cfg(unix)]
#[tokio::test]
async fn the_terminal_shows_a_sign_in_link_when_no_browser_opens() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let shim = home.path().join("shim");
    std::fs::create_dir(&shim)?;
    for name in ["open", "xdg-open"] {
        let path = shim.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 3\n")?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = std::env::join_paths(std::iter::once(shim).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))?;
    for args in [&["web", "--no-open"][..], &["web"]] {
        let mut child = command(home.path(), workspace.path(), "http://127.0.0.1:9")
            .args(args)
            .env("PATH", &path)
            .env_remove("BONSAI_PROVIDER")
            .env_remove("OPENAI_COMPATIBLE_API_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stderr.take().context("stderr")?).lines();
        let link = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(line) = lines.next_line().await? {
                assert!(!line.starts_with("Opened"), "{line}");
                if line.contains("/#launch=") {
                    return Ok(line);
                }
            }
            anyhow::bail!("{args:?} printed no link")
        })
        .await??;
        let (origin, code) = link.split_once("/#launch=").context("link")?;
        let redeem = || {
            reqwest::Client::new()
                .post(format!("{origin}/ui/launch"))
                .header("origin", origin)
                .json(&json!({ "code": code }))
                .send()
        };
        let first = redeem().await?;
        assert_eq!(first.status(), reqwest::StatusCode::OK);
        assert!(first.json::<Value>().await?["token"].is_string());
        assert_eq!(redeem().await?.status(), reqwest::StatusCode::FORBIDDEN);
        child.kill().await?;
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn browser_provider_setup_starts_without_credentials_and_persists_connections() -> Result<()>
{
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let shim = home.path().join("shim");
    std::fs::create_dir(&shim)?;
    for name in ["open", "xdg-open"] {
        let path = shim.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n")?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = std::env::join_paths(std::iter::once(shim).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))?;
    let mut cmd = command(home.path(), workspace.path(), "http://127.0.0.1:9");
    cmd.arg("web")
        .env("PATH", path)
        .env_remove("BONSAI_PROVIDER")
        .env_remove("OPENAI_COMPATIBLE_MODEL")
        .env_remove("OPENAI_COMPATIBLE_API_KEY")
        .env_remove("OPENAI_COMPATIBLE_BASE_URL");
    let mut server = Server::launch(&mut cmd, &[]).await?;
    assert!(
        server.get("/models").await?["groups"]
            .as_array()
            .context("model groups")?
            .is_empty()
    );
    let response = server
        .client
        .post(format!("{}/providers", server.url))
        .bearer_auth(&server.token)
        .json(&json!({"id":"deepseek","key":"synthetic-desktop-secret"}))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(!response.text().await?.contains("synthetic-desktop-secret"));
    let models = server.get("/models").await?;
    assert_eq!(models["default"]["provider_id"], "deepseek");
    let created = server
        .client
        .post(format!("{}/sessions", server.url))
        .bearer_auth(&server.token)
        .json(&json!({"request_id":"new-provider-default"}))
        .send()
        .await?;
    assert_eq!(created.status(), reqwest::StatusCode::CREATED);
    assert!(
        !server
            .get("/providers")
            .await?
            .to_string()
            .contains("synthetic-desktop-secret")
    );
    server.stop().await?;
    // The local desktop/serve surface sees the same protected credential on reopen.
    let mut reopened = Server::launch(
        command(home.path(), workspace.path(), "http://127.0.0.1:9")
            .arg("serve")
            .env("BONSAI_PROVIDER", "deepseek"),
        &[],
    )
    .await?;
    assert_eq!(
        reopened.get("/models").await?["default"]["provider_id"],
        "deepseek"
    );
    reopened.stop().await?;
    Ok(())
}

#[tokio::test]
async fn desktop_workspace_trust_is_per_project_and_reversible() -> Result<()> {
    let home = tempfile::tempdir()?;
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let provider = "http://127.0.0.1:9";
    let desktop = |root: &Path| {
        let mut cmd = command(home.path(), root, provider);
        cmd.args(["serve", "--desktop-setup"]);
        cmd
    };

    // Cancellation, missing choices, unknown values and stale roots must
    // all leave the project undecided, before the server starts listening.
    let root = first.path().canonicalize()?;
    for input in [
        None,
        Some(json!({"root":root,"decision":null})),
        Some(json!({"root":root,"decision":"allow"})),
        Some(json!({"root":second.path(),"decision":"trusted"})),
    ] {
        let mut child = desktop(first.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(reply) = input {
            child
                .stdin
                .take()
                .context("trust reply")?
                .write_all(format!("{reply}\n").as_bytes())
                .await?;
        }
        let output =
            tokio::time::timeout(Duration::from_secs(30), child.wait_with_output()).await??;
        assert!(!output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout)?,
            json!({"root":root,"saved":null})
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Experimental server "));
    }

    for (folder, saved, choice, effective) in [
        (first.path(), json!(null), json!("restricted"), "restricted"),
        (
            first.path(),
            json!("restricted"),
            json!("trusted"),
            "trusted",
        ),
        (
            second.path(),
            json!(null),
            json!("restricted"),
            "restricted",
        ),
        (first.path(), json!("trusted"), json!(null), "trusted"),
        (
            first.path(),
            json!("trusted"),
            json!("restricted"),
            "restricted",
        ),
    ] {
        let mut app =
            Server::launch_with_trust(&mut desktop(folder), &[], Some((saved, choice))).await?;
        assert_eq!(app.get("/about").await?["workspace"]["trust"], effective);
        app.stop().await?;

        // Independently started CLI servers use the same project decision.
        let mut cli = Server::start(home.path(), folder, provider).await?;
        assert_eq!(cli.get("/about").await?["workspace"]["trust"], effective);
        cli.stop().await?;
    }
    Ok(())
}

#[tokio::test]
async fn desktop_provider_setup_reuses_global_authorization_across_folders() -> Result<()> {
    let home = tempfile::tempdir()?;
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let desktop = |root: &Path| {
        let mut cmd = command(home.path(), root, "http://127.0.0.1:9");
        cmd.args(["serve", "--desktop-setup"])
            .env_remove("BONSAI_PROVIDER");
        cmd
    };

    // Plain serve remains non-interactive and cannot accept credentials.
    let plain = tokio::time::timeout(
        Duration::from_secs(30),
        command(home.path(), first.path(), "http://127.0.0.1:9")
            .arg("serve")
            .env("BONSAI_PROVIDER", "deepseek")
            .stdin(Stdio::null())
            .output(),
    )
    .await??;
    assert!(!plain.status.success());
    let diagnostics = String::from_utf8_lossy(&plain.stderr);
    assert!(diagnostics.contains("not authorized"));
    assert!(!diagnostics.contains("Desktop provider setup"));

    let mut alternate = Server::launch(
        desktop(first.path()).env("BONSAI_PROVIDER", "deepseek"),
        &[json!({"id":"openai-compatible"})],
    )
    .await?;
    assert_eq!(
        alternate.get("/models").await?["default"]["provider_id"],
        "openai-compatible"
    );
    alternate.stop().await?;

    // One connected provider is enough to open without asking.
    let mut only = Server::launch(&mut desktop(first.path()), &[]).await?;
    assert_eq!(
        only.get("/models").await?["default"]["provider_id"],
        "openai-compatible"
    );
    only.stop().await?;

    let mut connected = Server::launch(
        desktop(first.path()).env("BONSAI_PROVIDER", "deepseek"),
        &[
            json!({"id":"deepseek","key":"  "}),
            json!({"id":"deepseek","key":"synthetic-desktop-secret"}),
        ],
    )
    .await?;
    assert_eq!(
        connected.get("/models").await?["default"]["provider_id"],
        "deepseek"
    );
    connected.stop().await?;

    let mut reopened = Server::launch(&mut desktop(second.path()), &[]).await?;
    let models = reopened.get("/models").await?;
    assert_eq!(models["default"]["provider_id"], "deepseek");
    assert!(!models.to_string().contains("synthetic-desktop-secret"));
    assert!(
        !models["groups"]
            .as_array()
            .context("missing model groups")?
            .iter()
            .any(|group| group["provider_id"] == "mimo-coding-plan")
    );
    reopened.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hard_restart_never_replays_pending_approval_or_accepted_run() -> Result<()> {
    let mock = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &Request| {
            c.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(tool("bash", json!({"command":"touch must-not-exist"}), 0))
        })
        .mount(&mock)
        .await;
    let home = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let mut server = Server::start(home.path(), workspace.path(), &mock.uri()).await?;
    let id = server
        .post("/sessions", json!({"request_id":"create"}))
        .await?["session_id"]
        .as_i64()
        .context("session")?;
    server
        .post(
            &format!("/sessions/{id}/resume"),
            json!({"request_id":"resume"}),
        )
        .await?;
    server
        .post(
            &format!("/sessions/{id}/messages"),
            json!({"request_id":"accepted","text":"Run the fixture"}),
        )
        .await?;
    let pending = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let s = server.get(&format!("/sessions/{id}")).await?;
            if s["pending"].as_array().is_some_and(|p| !p.is_empty()) {
                return Ok::<_, anyhow::Error>(s);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let request = pending["pending"][0]["request_id"]
        .as_u64()
        .context("prompt id")?;
    server.child.kill().await?;
    server.child.wait().await?;
    assert!(!workspace.path().join("must-not-exist").exists());
    let mut restarted = Server::start(home.path(), workspace.path(), &mock.uri()).await?;
    // Legacy TUI/headless claims also use the conservative 15-second heartbeat
    // fence. A dead server must recover once that fence expires, never autorun.
    tokio::time::timeout(Duration::from_secs(22), async {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let response = restarted
                .client
                .post(format!("{}/sessions/{id}/resume", restarted.url))
                .bearer_auth(&restarted.token)
                .json(&json!({"request_id":format!("explicit-recovery-{attempt}")}))
                .send()
                .await?;
            if response.status().is_success() {
                break Ok::<_, anyhow::Error>(());
            }
            anyhow::ensure!(
                response.status() == reqwest::StatusCode::CONFLICT,
                "unexpected recovery status: {}",
                response.status()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("dead owner recovery timed out")??;
    let snapshot = restarted.get(&format!("/sessions/{id}")).await?;
    assert_eq!(snapshot["state"], "idle");
    assert_eq!(snapshot["pending"], json!([]));
    let retried = restarted
        .post(
            &format!("/sessions/{id}/messages"),
            json!({"request_id":"accepted","text":"Run the fixture"}),
        )
        .await?;
    assert_eq!(retried["state"], "interrupted");
    let stale=restarted.client.post(format!("{}/sessions/{id}/interactions/{request}/responses",restarted.url)).bearer_auth(&restarted.token).json(&json!({"request_id":"stale","run_id":pending["run_id"],"answer":{"kind":"permission","decision":"allow_once"}})).send().await?;
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!workspace.path().join("must-not-exist").exists());
    restarted.stop().await?;
    Ok(())
}

fn fixture_response(n: usize) -> ResponseTemplate {
    let body = match n {
        0 => tool("bash", json!({"command":"printf original > report.txt"}), n),
        1 => tool("read", json!({"path":"report.txt"}), n),
        2 => tool(
            "edit",
            json!({"path":"report.txt","old_string":"original","new_string":"qualified"}),
            n,
        ),
        3 => DONE.into(),
        _ => {
            return ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(DONE)
                .set_delay(Duration::from_secs(20));
        }
    };
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

fn tool(name: &str, args: Value, id: usize) -> String {
    let delta = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":format!("call-{id}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]});
    format!(
        "data: {delta}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    )
}
const DONE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"fixture complete\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

async fn settle(server: &Server, session: i64, approve_run: Option<&str>) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(40), async {
        let mut approved = false;
        loop {
            let s = server.get(&format!("/sessions/{session}")).await?;
            for pending in s["pending"].as_array().into_iter().flatten() {
                let run = approve_run.with_context(|| format!("unexpected prompt: {pending}"))?;
                anyhow::ensure!(s["run_id"] == run, "prompt belongs to another run");
                anyhow::ensure!(
                    matches!(pending["kind"].as_str(), Some("sandbox" | "permission")),
                    "unexpected approval type"
                );
                let kind = if pending["kind"] == "sandbox" {
                    "sandbox"
                } else {
                    "permission"
                };
                let session_arg = session.to_string();
                let request_arg = pending["request_id"].to_string();
                let answer = json!({"kind":kind,"decision":"allow_once"}).to_string();
                server
                    .python(&["answer", &session_arg, run, &request_arg, &answer])
                    .await?;
                approved = true;
            }
            if s["state"] != "running" {
                anyhow::ensure!(approve_run.is_none() || approved, "no approval requested");
                return Ok::<_, anyhow::Error>(s);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .context("run settlement timeout")?
}

fn has_user_approval(snapshot: &Value) -> bool {
    let Some(items) = snapshot["transcript"].as_array() else {
        return false;
    };
    items
        .iter()
        .rfind(|item| item["type"] == "completion_report")
        .and_then(|item| item["data"]["authorization"]["user_approved"].as_u64())
        .is_some_and(|count| count > 0)
}

#[test]
fn preview_requires_positive_user_approval_in_latest_report() {
    let report = |count: Value| {
        json!({
            "type": "completion_report",
            "data": {"authorization": {"user_approved": count}}
        })
    };
    let approved = report(json!(1));
    assert!(has_user_approval(&json!({"transcript":[approved]})));
    for count in [json!(0), json!("1"), Value::Null] {
        let current = report(count);
        assert!(!has_user_approval(&json!({"transcript":[current]})));
        assert!(!has_user_approval(
            &json!({"transcript":[approved, current]})
        ));
    }
}

fn assert_saved_edit(snapshot: &Value, saved: &str) -> Result<()> {
    let edit = snapshot["transcript"]
        .as_array()
        .context("transcript")?
        .iter()
        .map(|item| &item["data"]["tool_result"])
        .find(|result| result["content"]["type"] == "edit" && result["status"] == "succeeded")
        .context("missing successful edit")?;
    let diff = &edit["content"]["diff"];
    assert_eq!(diff["path"], "report.txt");
    assert_eq!(diff["truncated"], false);
    let lines = diff["hunks"][0]["lines"].as_array().context("edit lines")?;
    let added: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "added")
        .map(|line| line["content"].as_str())
        .collect();
    assert_eq!(added, [Some(saved)]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_server_approval_diff_interrupt_restart_and_python_client() -> Result<()> {
    let mock = MockServer::start().await;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &Request| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            fixture_response(n)
        })
        .mount(&mock)
        .await;
    let home = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let mut server = Server::start(home.path(), workspace.path(), &mock.uri()).await?;
    let about = server.python(&["about"]).await?;
    assert_eq!(about["api_version"], "experimental-v0");
    assert!(
        about["protocol"]["schemas"]
            .as_array()
            .is_some_and(|schemas| schemas.contains(&json!("events@0")))
    );
    let create = ["--request-id", "create", "create"];
    let created = server.python(&create).await?;
    // An empty shell variable on a retry must not mint a new mutation ID.
    let rejected = server
        .python(&["--request-id", "", "create"])
        .await
        .expect_err("empty retry ID must not create another session");
    assert!(
        rejected
            .to_string()
            .contains("--request-id must not be empty"),
        "{rejected}"
    );
    let retried = server.python(&create).await?;
    assert_eq!(retried["session_id"], created["session_id"]);
    let id = created["session_id"].as_i64().context("session ID")?;
    server
        .post(
            &format!("/sessions/{id}/resume"),
            json!({"request_id":"resume"}),
        )
        .await?;
    assert_eq!(
        count.load(Ordering::SeqCst),
        0,
        "create/resume must not run model"
    );
    let session_arg = id.to_string();
    server
        .python(&["goal", &session_arg, "set", "Inspect README.md"])
        .await?;
    let goal = server.python(&["goal", &session_arg, "get"]).await?;
    assert_eq!(goal["goal"]["objective"], "Inspect README.md");
    assert_eq!(goal["goal"]["state"], "active");
    server.python(&["goal", &session_arg, "pause"]).await?;
    assert_eq!(
        server.python(&["goal", &session_arg, "get"]).await?["goal"]["state"],
        "paused"
    );
    server.python(&["goal", &session_arg, "resume"]).await?;
    assert_eq!(
        server.python(&["goal", &session_arg, "get"]).await?["goal"]["state"],
        "active"
    );
    server.python(&["goal", &session_arg, "clear"]).await?;
    assert!(server.python(&["goal", &session_arg, "get"]).await?["goal"].is_null());
    assert_eq!(
        count.load(Ordering::SeqCst),
        0,
        "goal controls must not run model"
    );
    // Local CLI can delegate read without control, and revoke it immediately.
    let delegated_file = home.path().join("delegated-token");
    let minted = command(home.path(), workspace.path(), &mock.uri())
        .args(["serve", "token", "mint", "--output"])
        .arg(&delegated_file)
        .args(["--scope", "read", "--session", &id.to_string()])
        .output()
        .await?;
    anyhow::ensure!(
        minted.status.success(),
        "mint: {}",
        String::from_utf8_lossy(&minted.stderr)
    );
    let delegated = tokio::fs::read_to_string(&delegated_file).await?;
    assert!(!String::from_utf8_lossy(&minted.stdout).contains(delegated.trim()));
    let token_id = String::from_utf8_lossy(&minted.stdout)
        .split_whitespace()
        .nth(1)
        .context("minted token ID")?
        .to_owned();
    assert!(
        server
            .client
            .get(format!("{}/sessions/{id}", server.url))
            .bearer_auth(delegated.trim())
            .send()
            .await?
            .status()
            .is_success()
    );
    assert_eq!(
        server
            .client
            .post(format!("{}/sessions/{id}/interrupt", server.url))
            .bearer_auth(delegated.trim())
            .json(&json!({"request_id":"forbidden"}))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let revoked = command(home.path(), workspace.path(), &mock.uri())
        .args(["serve", "token", "revoke", &token_id])
        .output()
        .await?;
    anyhow::ensure!(revoked.status.success(), "revoke failed");
    assert_eq!(
        server
            .client
            .get(format!("{}/sessions/{id}", server.url))
            .bearer_auth(delegated.trim())
            .send()
            .await?
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    // Run the example's actual fetch-stream path; reading a frame cannot approve.
    let mut python_token = tempfile::NamedTempFile::new()?;
    std::io::Write::write_all(&mut python_token, server.token.as_bytes())?;
    let mut python_events = Command::new(PYTHON)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/server_client.py"))
        .args(["--url", &server.url, "--token-file"])
        .arg(python_token.path())
        .args(["events", &id.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(python_events.stdout.take().context("Python stream")?).lines();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(line) = lines.next_line().await? {
            if line == "event: snapshot" {
                return Ok::<_, anyhow::Error>(());
            }
        }
        anyhow::bail!("Python stream ended before snapshot")
    })
    .await??;
    python_events.kill().await?;
    let events_path = format!("/sessions/{id}/events");
    let mut stream = server
        .client
        .get(format!("{}{events_path}", server.url))
        .bearer_auth(&server.token)
        .send()
        .await?
        .error_for_status()?;
    let initial = first_frames(&mut stream, 1).await?;
    assert_eq!(initial[0]["event"], "snapshot");
    let cursor = initial[0]["id"]
        .as_str()
        .context("snapshot cursor")?
        .to_owned();
    drop(stream);
    let admitted = server
        .post(
            &format!("/sessions/{id}/messages"),
            json!({"request_id":"chat","text":"Create the fixture, read it and edit it."}),
        )
        .await?;
    let first_run = admitted["run_id"].as_str().context("first run")?;
    let snapshot = settle(&server, id, Some(first_run)).await?;
    let saved_line = tokio::fs::read_to_string(workspace.path().join("report.txt"))
        .await
        .with_context(|| format!("fixture output missing; snapshot: {snapshot}"))?;
    assert_eq!(saved_line, "qualified");
    let serialized = serde_json::to_string(&snapshot)?;
    assert!(serialized.contains("fixture complete"), "{serialized}");
    assert_saved_edit(&snapshot, &saved_line)?;
    assert!(has_user_approval(&snapshot));
    assert_eq!(count.load(Ordering::SeqCst), 4);
    let requests = mock.received_requests().await.context("mock requests")?;
    assert!(
        requests
            .iter()
            .any(|r| String::from_utf8_lossy(&r.body).contains("original")),
        "tool result reaches provider"
    );
    // Only the backend-generated report is published, not arbitrary tool files.
    let artifacts = server.get(&format!("/sessions/{id}/artifacts")).await?;
    let records = artifacts["artifacts"].as_array().context("artifact list")?;
    assert_eq!(records.len(), 1);
    assert!(
        records[0]["name"]
            .as_str()
            .unwrap()
            .starts_with("completion-")
    );
    let download = server
        .client
        .get(format!(
            "{}/sessions/{id}/artifacts/{}",
            server.url,
            records[0]["id"].as_str().unwrap()
        ))
        .bearer_auth(&server.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(download.headers()["x-content-type-options"], "nosniff");
    assert!(
        download.headers()["content-disposition"]
            .to_str()?
            .starts_with("attachment;")
    );
    let bytes = download.bytes().await?;
    assert_eq!(bytes.len() as u64, records[0]["size"].as_u64().unwrap());
    let report: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(report["status"], "completed");
    let python_list = server.python(&["list"]).await?;
    assert!(python_list.to_string().contains(&id.to_string()));
    let token_file = home.path().join("client-token");
    std::fs::write(&token_file, &server.token)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600))?;
    }
    let client = Command::new(PYTHON)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/server_client.py"))
        .args(["--url", &server.url, "--token-file"])
        .arg(&token_file)
        .args(["get", &id.to_string()])
        .output()
        .await?;
    anyhow::ensure!(
        client.status.success(),
        "Python client: {}",
        String::from_utf8_lossy(&client.stderr)
    );
    let from_python: Value = serde_json::from_slice(&client.stdout)?;
    assert_eq!(from_python["session_id"], id);
    assert_saved_edit(&from_python, &saved_line)?;
    let slow = server
        .post(
            &format!("/sessions/{id}/messages"),
            json!({"request_id":"interrupt-me","text":"Wait."}),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while count.load(Ordering::SeqCst) < 5 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    // A stale Stop, its exact retry and conflicting reuse of the ID all
    // return 409. The client must tell them apart and leave this run alone.
    let slow_run = slow["run_id"].as_str().context("slow run")?;
    for (run, code) in [
        (first_run, "interrupt_conflict"),
        (first_run, "interrupted_acceptance"),
        (slow_run, "request_conflict"),
    ] {
        let rejected = server
            .python(&[
                "--request-id",
                "stop-first",
                "interrupt",
                &session_arg,
                "--run-id",
                run,
            ])
            .await
            .expect_err("stop must be rejected");
        assert!(
            rejected
                .to_string()
                .contains(&format!("HTTP Error 409: {code}")),
            "{rejected}"
        );
    }
    let stop = server
        .python(&["interrupt", &session_arg, "--run-id", slow_run])
        .await?;
    assert_eq!(stop["state"], "cancellation_requested");
    let interrupted = settle(&server, id, None).await?;
    assert!(
        interrupted["transcript"]
            .as_array()
            .context("transcript")?
            .iter()
            .any(|item| item["type"] == "completion_report"
                && item["data"]["status"] == "interrupted")
    );
    server.stop().await?;
    let before = count.load(Ordering::SeqCst);
    let mut restarted = Server::start(home.path(), workspace.path(), &mock.uri()).await?;
    let saved = restarted.get(&format!("/sessions/{id}")).await?;
    assert_eq!(saved["state"], "unloaded");
    restarted
        .post(
            &format!("/sessions/{id}/resume"),
            json!({"request_id":"restart-resume"}),
        )
        .await?;
    assert_eq!(
        count.load(Ordering::SeqCst),
        before,
        "restart must not replay accepted work"
    );
    assert!(
        restarted
            .get(&format!("/sessions/{id}"))
            .await?
            .to_string()
            .contains("fixture complete")
    );
    let mut replay = restarted
        .client
        .get(format!("{}{events_path}", restarted.url))
        .bearer_auth(&restarted.token)
        .header("last-event-id", &cursor)
        .send()
        .await?;
    let frames = first_frames(&mut replay, 2).await?;
    let contract: Value = serde_json::from_str(include_str!("../docs/server-contract.json"))?;
    let restart = &contract["restart"];
    assert_eq!(frames[0], restart["reset"]);
    let next = &frames[1];
    assert_eq!(next["event"], restart["snapshot"]["event"]);
    let fresh = next["id"].as_str().context("missing new cursor")?;
    assert!(!fresh.is_empty() && fresh != cursor);
    let data = &next["data"];
    for field in restart["snapshot"]["required"]
        .as_array()
        .context("required fields")?
    {
        let field = field.as_str().context("field name")?;
        assert!(data.get(field).is_some(), "missing snapshot field {field}");
    }
    assert_eq!(data["session_id"], id);
    assert_eq!(data["pending"], json!([]));
    assert!(data["transcript"].to_string().contains("fixture complete"));
    assert_saved_edit(data, &saved_line)?;
    drop(replay);
    restarted.stop().await?;
    // Same model/tool script through headless. Its noninteractive surface must
    // receive explicit operator autonomy; server used correlated allow-once.
    let headless_mock = MockServer::start().await;
    let headless_calls = Arc::new(AtomicUsize::new(0));
    let c = headless_calls.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_: &Request| fixture_response(c.fetch_add(1, Ordering::SeqCst)))
        .mount(&headless_mock)
        .await;
    let headless_home = tempfile::tempdir()?;
    let headless_workspace = tempfile::tempdir()?;
    let output = tokio::time::timeout(
        Duration::from_secs(40),
        command(
            headless_home.path(),
            headless_workspace.path(),
            &headless_mock.uri(),
        )
        .args([
            "-p",
            "Create the fixture, read it and edit it.",
            "--output-format",
            "json",
            "--autonomy",
            "yolo",
            "--isolation",
            "off",
            "--max-turns",
            "6",
        ])
        .output(),
    )
    .await??;
    anyhow::ensure!(
        output.status.success(),
        "headless comparison: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let headless: Value = serde_json::from_slice(&output.stdout)?;
    assert!(headless.to_string().contains("fixture complete"));
    assert_eq!(
        tokio::fs::read_to_string(headless_workspace.path().join("report.txt")).await?,
        "qualified"
    );
    assert_eq!(headless_calls.load(Ordering::SeqCst), 4);
    Ok(())
}

#[tokio::test]
async fn delete_reviewed_history_releases_idle_agents_and_rejects_stale_lists() -> Result<()> {
    let home = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let mut server = Server::start(home.path(), workspace.path(), "http://127.0.0.1:9").await?;
    let mut ids = Vec::new();
    for request in ["first", "second"] {
        let session = server
            .post("/sessions", json!({"request_id":request}))
            .await?;
        ids.push(session["session_id"].as_i64().context("missing session")?);
    }
    server
        .post(
            &format!("/sessions/{}/resume", ids[0]),
            json!({"request_id":"load"}),
        )
        .await?;
    let remove = |request: &str, sessions: &[i64], project: bool| {
        server
            .client
            .delete(format!("{}/sessions", server.url))
            .bearer_auth(&server.token)
            .json(&json!({"request_id":request,"sessions":sessions,"project":project}))
            .send()
    };
    assert_eq!(remove("stale", &ids[..1], true).await?.status(), 409);
    assert_eq!(remove("single", &ids[..1], false).await?.status(), 200);
    assert_eq!(server.get("/sessions").await?["sessions"][0]["id"], ids[1]);
    for _ in 0..2 {
        assert_eq!(remove("all", &ids[1..], true).await?.status(), 200);
    }
    assert_eq!(server.get("/sessions").await?["sessions"], json!([]));
    server.stop().await
}
