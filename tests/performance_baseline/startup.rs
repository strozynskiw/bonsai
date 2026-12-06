//! Short, separately runnable startup qualification; no long-session workload.
use super::*;
use tokio::io::AsyncWriteExt;

const WARM_STARTUP_BUDGET_MS: u64 = 500;
const CACHED_MCP_TOOLS: usize = 20;

#[derive(Serialize)]
struct StartupReport {
    schema_version: u32,
    identity: RunIdentity,
    budget_ms: Option<u64>,
    cached_mcp_tools: usize,
    mcp_process_starts: Vec<usize>,
    cold_tui_ms: Vec<u64>,
    cold_acp_session_new_ms: Vec<u64>,
    cold_tui: U64Distribution,
    cold_acp_session_new: U64Distribution,
    warm_tui_ms: Vec<u64>,
    acp_session_new_ms: Vec<u64>,
    warm_tui: U64Distribution,
    acp_session_new: U64Distribution,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "native release startup budget; uses the same binary/report env as the full performance harness"]
async fn warm_startup_budget() -> Result<()> {
    let binary = performance_binary()?;
    let count = sample_count()?;
    let identity = run_identity(&binary)?;
    let budget = startup_budget(
        std::env::var("BONSAI_PERF_STARTUP_BUDGET_MS")
            .ok()
            .as_deref(),
    )?;
    let mut cold_tui_ms = Vec::new();
    let mut cold_acp_session_new_ms = Vec::new();
    let mut warm_tui_ms = Vec::new();
    let mut mcp_process_starts = Vec::new();
    let mut acp_session_new_ms = Vec::new();
    for _ in 0..count {
        let home = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        prepare_headless_fixture(home.path(), project.path())?;
        let counter = prepare_mcp(home.path(), project.path())?;
        cold_tui_ms.push(
            run_tui_startup_measurement(&binary, home.path(), project.path(), false, true)?
                .startup_ms,
        );
        warm_tui_ms
            .push(run_tui_measurement(&binary, home.path(), project.path(), false)?.startup_ms);
        acp_session_new_ms.push(measure_acp(&binary, home.path(), project.path()).await?);
        let starts = fs::read_to_string(counter)?.lines().count();
        anyhow::ensure!(
            starts == 1,
            "warm startup spawned an MCP server again ({starts} starts)"
        );
        mcp_process_starts.push(starts);
        let cold_home = tempfile::tempdir()?;
        let cold_project = tempfile::tempdir()?;
        prepare_headless_fixture(cold_home.path(), cold_project.path())?;
        prepare_mcp(cold_home.path(), cold_project.path())?;
        cold_acp_session_new_ms
            .push(measure_acp(&binary, cold_home.path(), cold_project.path()).await?);
    }
    let report = StartupReport {
        schema_version: 2,
        cold_tui: u64_distribution(&cold_tui_ms)?,
        cold_acp_session_new: u64_distribution(&cold_acp_session_new_ms)?,
        cold_tui_ms,
        cold_acp_session_new_ms,
        identity,
        budget_ms: budget,
        cached_mcp_tools: CACHED_MCP_TOOLS,
        mcp_process_starts,
        warm_tui: u64_distribution(&warm_tui_ms)?,
        acp_session_new: u64_distribution(&acp_session_new_ms)?,
        warm_tui_ms,
        acp_session_new_ms,
    };
    let path = required_path("BONSAI_PERF_REPORT")?;
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("startup report filename")?;
    let stem = stem.strip_suffix(".performance").unwrap_or(stem);
    let path = path.with_file_name(format!("{stem}.startup.performance.json"));
    write_report_atomic(&path, &report)?;
    println!(
        "startup report: {} (warm TUI p95: {} ms, ACP session/new p95: {} ms)",
        path.display(),
        report.warm_tui.p95,
        report.acp_session_new.p95
    );
    println!(
        "cold startup (two-second MCP discovery): TUI p95 {} ms, ACP session/new p95 {} ms",
        report.cold_tui.p95, report.cold_acp_session_new.p95
    );
    if let Some(budget) = budget {
        anyhow::ensure!(
            report.cold_tui.p95 <= budget,
            "cold TUI startup exceeds {budget} ms"
        );
        anyhow::ensure!(
            report.cold_acp_session_new.p95 <= budget,
            "cold ACP session/new exceeds {budget} ms"
        );
        anyhow::ensure!(
            report.warm_tui.p95 <= budget,
            "warm TUI startup exceeds {budget} ms"
        );
        anyhow::ensure!(
            report.acp_session_new.p95 <= budget,
            "warm ACP session/new exceeds {budget} ms"
        );
    }
    Ok(())
}

fn startup_budget(value: Option<&str>) -> Result<Option<u64>> {
    match value {
        None => Ok(Some(WARM_STARTUP_BUDGET_MS)),
        Some("record") => Ok(None),
        Some(value) => {
            let budget = value
                .parse::<u64>()
                .context("startup budget must be milliseconds or 'record'")?;
            anyhow::ensure!(
                (1..=60_000).contains(&budget),
                "startup budget must be between 1 and 60000 ms"
            );
            Ok(Some(budget))
        }
    }
}

#[test]
fn recording_only_requires_an_explicit_budget_setting() {
    assert_eq!(startup_budget(None).unwrap(), Some(500));
    assert_eq!(startup_budget(Some("record")).unwrap(), None);
    assert!(startup_budget(Some("0")).is_err());
    assert!(startup_budget(Some("invalid")).is_err());
}

fn prepare_mcp(home: &Path, project: &Path) -> Result<PathBuf> {
    let script = project.join("startup-mcp.py");
    let counter = project.join("mcp-starts.txt");
    fs::write(
        &script,
        r#"import json,sys,time
with open(sys.argv[1], 'a') as counter:
    counter.write('start\n')
for line in sys.stdin:
    message=json.loads(line)
    if 'id' not in message: continue
    method=message['method']
    if method=='initialize':
        result={'protocolVersion':message['params']['protocolVersion'],'capabilities':{'tools':{}},'serverInfo':{'name':'startup-fixture','version':'1'}}
    elif method=='tools/list':
        time.sleep(2)
        result={'tools':[{'name':f'read_sample_{i:02}','description':'Deterministic startup fixture','inputSchema':{'type':'object','properties':{}}} for i in range(20)]}
    else:
        raise RuntimeError('Unexpected fixture method: '+method)
    print(json.dumps({'jsonrpc':'2.0','id':message['id'],'result':result}),flush=True)
"#,
    )?;
    fs::write(
        home.join("bonsai-home/config.toml"),
        format!(
            "[mcp.servers.startup]\ntransport = \"stdio\"\ncommand = \"python3\"\nargs = [{}, {}]\ncapabilities = [\"read\"]\n",
            serde_json::to_string(&script)?,
            serde_json::to_string(&counter)?,
        ),
    )?;
    Ok(counter)
}

async fn measure_acp(binary: &Path, home: &Path, project: &Path) -> Result<u64> {
    let mut command = tokio::process::Command::new(binary);
    command
        .current_dir(project)
        .env_clear()
        .env("HOME", home)
        .env("PATH", inherited_path())
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C")
        .env("BONSAI_HOME", home.join("bonsai-home"))
        .env("CODEX_HOME", home.join("codex"))
        .env("BONSAI_DOTENV", "0")
        .env("BONSAI_DISABLE_KEYRING", "1")
        .env("BONSAI_DISABLE_MODELS_FETCH", "1")
        .env("BONSAI_MEMORY_EMBEDDINGS", "off")
        .env("BONSAI_EPISODES", "0")
        .env("BONSAI_PROVIDER", "openai-compatible")
        .env(
            "OPENAI_COMPATIBLE_MODEL",
            "openai-compatible/performance-model",
        )
        .env("OPENAI_COMPATIBLE_API_KEY", "performance-test")
        .env("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1")
        .arg("acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().context("ACP stdin")?;
    let mut lines = BufReader::new(child.stdout.take().context("ACP stdout")?).lines();
    let mut stderr = child.stderr.take().context("ACP stderr")?;
    let drain =
        tokio::spawn(async move { tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await });
    request(&mut input, &mut lines, 1, "initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"performance-baseline","version":"1"}})).await?;
    request(
        &mut input,
        &mut lines,
        2,
        "session/new",
        json!({"cwd":project,"mcpServers":[]}),
    )
    .await?;
    let started = Instant::now();
    request(
        &mut input,
        &mut lines,
        3,
        "session/new",
        json!({"cwd":project,"mcpServers":[]}),
    )
    .await?;
    let elapsed = millis_u64(started.elapsed());
    drop(input);
    let status = tokio::time::timeout(HEADLESS_TIMEOUT, child.wait())
        .await
        .context("ACP shutdown timeout")??;
    drain.await??;
    anyhow::ensure!(status.success(), "ACP startup fixture exited with {status}");
    Ok(elapsed)
}

async fn request(
    input: &mut tokio::process::ChildStdin,
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<()> {
    input
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            )
            .as_bytes(),
        )
        .await?;
    input.flush().await?;
    tokio::time::timeout(HEADLESS_TIMEOUT, async {
        loop {
            let line = lines
                .next_line()
                .await?
                .context("ACP closed stdout during startup")?;
            let message: Value = serde_json::from_str(&line)?;
            if message.get("id") == Some(&json!(id)) {
                anyhow::ensure!(message.get("error").is_none(), "ACP {method} failed");
                anyhow::ensure!(
                    message.get("result").is_some(),
                    "ACP {method} omitted result"
                );
                return Ok(());
            }
            anyhow::ensure!(
                message.get("id").is_none(),
                "ACP startup requested an unexpected interaction"
            );
        }
    })
    .await
    .context("ACP startup request timeout")?
}
