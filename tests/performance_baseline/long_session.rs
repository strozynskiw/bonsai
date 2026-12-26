//! Paired real-TUI workload: grow the transcript incrementally so a single
//! initial render cannot hide eviction savings behind its allocation peak.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

const ITEMS: usize = 2_000;
const CONNECTION_IDS: [&str; 8] = [
    "opencode",
    "codex",
    "anthropic",
    "openrouter",
    "openai",
    "openai-compatible",
    "anthropic-compatible",
    "deepseek",
];
const CONNECTION_COUNT: usize = CONNECTION_IDS.len();
const CONNECTION_NAME_BYTES: usize = 768;
const ROWS: u16 = 120;
const BATCH_SIZE: usize = 1;
/// Items between persistence checks. The TUI coalesces snapshots into one
/// in-flight write per 500 ms flush tick, so waiting for every item spent
/// most of each pair on that timer (about 0.5 s per item) without changing
/// what is measured. Checking periodically still bounds how far rendering
/// runs ahead of SQLite, and the last item is always checked.
const PERSIST_EVERY: usize = 50;
const READY: &str = "PERF_LONG_SESSION_READY";
/// Watchdog bound for a TUI that stops advancing the workload. Shared release
/// hosts differ in throughput by more than 2x, so this measures a stall, not
/// the total workload: a wall-clock cap turned a slow runner into a false
/// release failure while the process was still rendering items.
const STALL_TIMEOUT: Duration = Duration::from_secs(600);
const WATCHDOG_POLL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LongSessionSample {
    pub(super) bounded: MemorySample,
    pre_eviction: MemorySample,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemorySample {
    pub(super) peak_rss_bytes: u64,
    final_rss_bytes: u64,
    persisted_items: usize,
    min_item_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LongSessionFixture {
    sample_count: usize,
    items: usize,
    patched_connections: usize,
    connection_name_bytes: usize,
    label_pattern: String,
    terminal_rows: u16,
    terminal_cols: u16,
    batch_size: usize,
    persist_every: usize,
    control_identity: RunIdentity,
    bounded_peak_rss_bytes: U64Distribution,
    pre_eviction_peak_rss_bytes: U64Distribution,
    median_saving_bytes: u64,
    median_saving_percent: f64,
}

impl LongSessionFixture {
    pub(super) fn new(
        control_identity: RunIdentity,
        samples: &[LongSessionSample],
    ) -> Result<Self> {
        let bounded_peak_rss_bytes = u64_distribution(
            &samples
                .iter()
                .map(|sample| sample.bounded.peak_rss_bytes)
                .collect::<Vec<_>>(),
        )?;
        let pre_eviction_peak_rss_bytes = u64_distribution(
            &samples
                .iter()
                .map(|sample| sample.pre_eviction.peak_rss_bytes)
                .collect::<Vec<_>>(),
        )?;
        let median_saving_bytes = pre_eviction_peak_rss_bytes
            .median
            .saturating_sub(bounded_peak_rss_bytes.median);
        let median_saving_percent = saving_percent(
            bounded_peak_rss_bytes.median,
            pre_eviction_peak_rss_bytes.median,
        );
        Ok(Self {
            sample_count: samples.len(),
            items: ITEMS,
            patched_connections: CONNECTION_COUNT,
            connection_name_bytes: CONNECTION_NAME_BYTES,
            label_pattern: "markdown-emphasis".to_string(),
            terminal_rows: ROWS,
            terminal_cols: TUI_COLS,
            batch_size: BATCH_SIZE,
            persist_every: PERSIST_EVERY,
            control_identity,
            bounded_peak_rss_bytes,
            pre_eviction_peak_rss_bytes,
            median_saving_bytes,
            median_saving_percent,
        })
    }
}

pub(super) fn sample_count_for_run(default: usize) -> Result<usize> {
    let value = std::env::var("BONSAI_PERF_LONG_SESSION_SAMPLES").ok();
    parse_sample_count(value.as_deref(), default)
}

fn parse_sample_count(value: Option<&str>, default: usize) -> Result<usize> {
    let count = value
        .map(str::parse::<usize>)
        .transpose()
        .context("BONSAI_PERF_LONG_SESSION_SAMPLES must be an integer")?
        .unwrap_or(default);
    if !(1..=MAX_SAMPLE_COUNT).contains(&count) {
        bail!("BONSAI_PERF_LONG_SESSION_SAMPLES must be between 1 and {MAX_SAMPLE_COUNT}");
    }
    Ok(count)
}

fn saving_percent(bounded: u64, control: u64) -> f64 {
    if control == 0 {
        return 0.0;
    }
    (control as f64 - bounded as f64) / control as f64 * 100.0
}

pub(super) async fn measure_pair(
    binary: &Path,
    control: &Path,
    index: usize,
) -> Result<LongSessionSample> {
    // Alternate order so cache warmth and machine drift do not always favor
    // one variant. Each process gets a fresh state root and the same workload.
    let (bounded, pre_eviction) = if index.is_multiple_of(2) {
        (measure(binary).await?, measure(control).await?)
    } else {
        let pre_eviction = measure(control).await?;
        (measure(binary).await?, pre_eviction)
    };
    Ok(LongSessionSample {
        bounded,
        pre_eviction,
    })
}

async fn measure(binary: &Path) -> Result<MemorySample> {
    let server = MockServer::start().await;
    let body = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":READY}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":10}}),
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .expect(1)
        .mount(&server)
        .await;
    let sample = drive(binary, &server).await;
    if sample.is_err() {
        // Dropping the server would panic about the missing request and hide
        // what went wrong first.
        server.reset().await;
    }
    sample
}

async fn drive(binary: &Path, server: &MockServer) -> Result<MemorySample> {
    let home = tempfile::TempDir::new().context("create long-session home")?;
    let project = tempfile::TempDir::new().context("create long-session project")?;
    prepare_headless_fixture(home.path(), project.path())?;
    prepare_connections(home.path())?;
    let mut tui = Tui::spawn(binary, home.path(), project.path(), server)?;
    // The provider comes from the environment, so the first start only asks
    // about trust. The second answer keeps the project restricted.
    tui.wait_for("> Trust this workspace")?;
    tui.send(b"\x1b[B")?;
    tui.wait_for("> Keep restricted")?;
    tui.send(b"\r")?;
    tui.wait_for("Describe a task to start")?;
    tui.command("/model openai-compatible:performance-model")?;
    tui.wait_for("Coding · performance-model")?;
    tui.command("Complete the deterministic long-session bootstrap.")?;
    tui.wait_for(READY)?;
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(home.path().join("bonsai-home/bonsai.db"))
                .read_only(true),
        )
        .await?;

    // Local command output gives one durable transcript item per submission,
    // without thousands of provider requests or a growing model context. Long
    // wrapped bodies stress rendered-line retention, not provider latency.
    for batch_start in (1..=ITEMS).step_by(BATCH_SIZE) {
        let last = (batch_start + BATCH_SIZE - 1).min(ITEMS);
        for index in batch_start..=last {
            tui.command(&fixture_command(index))?;
        }
        tui.wait_for_transcript(&marker(last))?;
        // A painted command outcome can precede its asynchronous snapshot.
        // Snapshots coalesce on the flush tick rather than queueing, so a
        // periodic check keeps persistence in step without paying the tick
        // for every item.
        if last.is_multiple_of(PERSIST_EVERY) || last == ITEMS {
            tui.wait_for_persisted(&pool, &marker(last)).await?;
        }
    }
    // Prove evicted content can be re-materialized, then return to the tail.
    tui.send(b"\t\x1b[H")?;
    tui.wait_for_transcript(READY)?;
    tui.send(b"\x1b[1;5F")?;
    tui.wait_for_transcript(&marker(ITEMS))?;
    let final_rss_bytes = tui.sample()?;
    let peak_rss_bytes = tui.peak_rss_bytes;
    // Ctrl+Q is a global quit chord, independent of reading/input focus.
    tui.send(b"\x11")?;
    tui.finish()?;

    let (count, minimum): (i64, Option<i64>) = sqlx::query_as(
        "SELECT COUNT(*), MIN(length(body)) FROM transcript_blocks WHERE body LIKE ?",
    )
    .bind("Unknown provider 'perf-missing-%")
    .fetch_one(&pool)
    .await?;
    pool.close().await;
    let persisted_items =
        usize::try_from(count).context("negative long-session transcript count")?;
    if persisted_items != ITEMS {
        bail!("long-session fixture persisted {persisted_items} items; expected {ITEMS}");
    }
    let min_item_chars =
        usize::try_from(minimum.unwrap_or(0)).context("invalid transcript item length")?;
    if min_item_chars < CONNECTION_COUNT * CONNECTION_NAME_BYTES {
        bail!(
            "long-session catalog did not produce the expected large outputs ({min_item_chars} characters)"
        );
    }
    Ok(MemorySample {
        peak_rss_bytes,
        final_rss_bytes,
        persisted_items,
        min_item_chars,
    })
}

fn marker(index: usize) -> String {
    format!("PERFLONG{index:04}END")
}

/// Elapsed time and the last observed progress are both measured from spawn,
/// so a slow host keeps resetting the bound as long as items keep landing.
fn is_stalled(elapsed: Duration, progress: Duration, stall_timeout: Duration) -> bool {
    elapsed.saturating_sub(progress) >= stall_timeout
}

fn fixture_command(index: usize) -> String {
    // Rejection lists the fixed catalog without changing the model, theme
    // generation or cache fingerprint, and never sends a provider request.
    format!("/authorize perf-missing-{}", marker(index))
}

fn prepare_connections(home: &Path) -> Result<()> {
    let mut catalog = String::new();
    for (index, id) in CONNECTION_IDS.iter().enumerate() {
        let mut name = format!("perf-{index:02}-");
        let remaining = CONNECTION_NAME_BYTES - name.len();
        // Many short emphasis runs retain substantially more layout spans
        // than a plain paragraph of equal bytes. This separates the layout
        // cache signal from transient full-snapshot serialization peaks.
        name.push_str(&"**x** ".repeat(remaining / 6));
        name.push_str(&"x".repeat(remaining % 6));
        catalog.push_str(&format!(
            r#"
[[connections]]
id = "{id}"
display_name = "{name}"
"#
        ));
    }
    let providers = home.join("bonsai-home/providers");
    fs::create_dir_all(&providers)?;
    fs::write(providers.join("long-session.toml"), catalog)?;
    Ok(())
}

/// A bounded screen capture, with process cleanup on every error path. RSS
/// sampling never includes this test driver's parser or accumulated ANSI bytes.
struct Tui {
    _master: Box<dyn portable_pty::MasterPty + Send>,
    writer: SharedWriter,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    status: mpsc::Receiver<std::io::Result<portable_pty::ExitStatus>>,
    reader: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    screen: Arc<Mutex<vt100::Parser>>,
    pid: u32,
    peak_rss_bytes: u64,
    exited: bool,
    started: Instant,
    progress: Arc<AtomicU64>,
    stalled: Arc<AtomicBool>,
    _watchdog_cancel: mpsc::Sender<()>,
    #[cfg(target_os = "linux")]
    clock_ticks: u64,
}

#[derive(Debug, Clone, Copy)]
enum Surface {
    Whole,
    Transcript,
}

impl Surface {
    fn content(self, visible: &str) -> &str {
        match self {
            Self::Whole => visible,
            Self::Transcript => visible.split("╭Input").next().unwrap_or(""),
        }
    }
}

impl Tui {
    fn spawn(binary: &Path, home: &Path, project: &Path, server: &MockServer) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let clock_ticks = linux_clock_ticks_per_second()?;
        let pair = native_pty_system().openpty(PtySize {
            rows: ROWS,
            cols: TUI_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let mut command = CommandBuilder::new(binary);
        configure_tui_command(&mut command, home, project);
        command.env("BONSAI_DISABLE_KEYRING", "1");
        command.env("CODEX_HOME", home.join("codex"));
        command.env("XDG_CONFIG_HOME", home.join("xdg/config"));
        command.env("XDG_DATA_HOME", home.join("xdg/data"));
        command.env("OPENAI_COMPATIBLE_BASE_URL", format!("{}/v1", server.uri()));
        command.env("OPENAI_COMPATIBLE_API_KEY", "performance-test");
        command.arg("--reduced-motion");
        let mut reader = pair.master.try_clone_reader()?;
        let writer = SharedWriter::new(pair.master.take_writer()?);
        let mut query_writer = writer.clone();
        let mut child = pair.slave.spawn_command(command)?;
        let Some(pid) = child.process_id() else {
            let _ = child.kill();
            bail!("long-session child omitted pid");
        };
        let killer = child.clone_killer();
        let timeout_killer = child.clone_killer();
        let progress = Arc::new(AtomicU64::new(0));
        let stalled = Arc::new(AtomicBool::new(false));
        let watchdog_progress = Arc::clone(&progress);
        let watchdog_stalled = Arc::clone(&stalled);
        let (watchdog_cancel, cancel) = mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            let mut timeout_killer = timeout_killer;
            loop {
                match cancel.recv_timeout(WATCHDOG_POLL) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                let progress = Duration::from_millis(watchdog_progress.load(Ordering::Relaxed));
                if is_stalled(started.elapsed(), progress, STALL_TIMEOUT) {
                    watchdog_stalled.store(true, Ordering::Relaxed);
                    let _ = timeout_killer.kill();
                    return;
                }
            }
        });
        drop(pair.slave);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            NonZeroU16::new(ROWS).expect("nonzero rows"),
            NonZeroU16::new(TUI_COLS).expect("nonzero columns"),
            0,
        )));
        let capture = screen.clone();
        let reader = std::thread::spawn(move || {
            let mut queries = TerminalQueries::default();
            let mut chunk = [0; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => return Ok(()),
                    Ok(read) => {
                        queries.reply(&chunk[..read], &mut query_writer)?;
                        capture
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .process(&chunk[..read]);
                    }
                    Err(error) if error.raw_os_error() == Some(5) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        });
        let (sender, status) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait());
        });
        Ok(Self {
            _master: pair.master,
            writer,
            killer,
            status,
            reader: Some(reader),
            screen,
            pid,
            peak_rss_bytes: 0,
            exited: false,
            started,
            progress,
            stalled,
            _watchdog_cancel: watchdog_cancel,
            #[cfg(target_os = "linux")]
            clock_ticks,
        })
    }

    fn send(&mut self, keys: &[u8]) -> Result<()> {
        self.writer.write_all(keys)?;
        self.writer.flush()?;
        Ok(())
    }

    fn command(&mut self, text: &str) -> Result<()> {
        // Large output comes from the fixed provider catalog, not a paste chip
        // that could bypass local dispatch and reach the model.
        if text.chars().count() > 200 || text.lines().count() > 3 {
            bail!("performance fixture command would become a paste chip");
        }
        self.send(b"\x1b[200~")?;
        self.send(text.as_bytes())?;
        self.send(b"\x1b[201~\r")
    }

    fn sample(&mut self) -> Result<u64> {
        #[cfg(target_os = "linux")]
        let sample = sample_linux_process(self.pid, self.clock_ticks)?;
        #[cfg(not(target_os = "linux"))]
        let sample = sample_ps_process(self.pid)?;
        self.peak_rss_bytes = self.peak_rss_bytes.max(sample.rss_bytes);
        Ok(sample.rss_bytes)
    }

    async fn wait_for_persisted(&mut self, pool: &sqlx::SqlitePool, marker: &str) -> Result<()> {
        let deadline = Instant::now() + TUI_START_TIMEOUT;
        loop {
            let body: Option<String> = sqlx::query_scalar(
                "SELECT body FROM transcript_blocks WHERE session_id = (SELECT MAX(id) FROM sessions) ORDER BY seq DESC LIMIT 1",
            ).fetch_optional(pool).await?;
            self.sample()?;
            if body.is_some_and(|body| body.contains(marker)) {
                self.record_progress();
                return Ok(());
            }
            if Instant::now() >= deadline {
                if self.stalled.load(Ordering::Relaxed) {
                    bail!(
                        "long-session TUI stalled and was killed before persisting marker {marker:?}"
                    );
                }
                bail!("long-session snapshot did not persist marker {marker:?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn record_progress(&self) {
        let millis = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.progress.fetch_max(millis, Ordering::Relaxed);
    }

    fn wait_for(&mut self, marker: &str) -> Result<()> {
        self.wait_for_in(marker, Surface::Whole)
    }

    fn wait_for_transcript(&mut self, marker: &str) -> Result<()> {
        self.wait_for_in(marker, Surface::Transcript)
    }

    fn wait_for_in(&mut self, marker: &str, surface: Surface) -> Result<()> {
        let deadline = Instant::now() + TUI_START_TIMEOUT;
        loop {
            self.sample()?;
            let visible = self
                .screen
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .screen()
                .contents();
            // Seeing an echoed draft is not proof of a processed/rendered
            // transcript item. Without this split a fast writer can race far
            // ahead of the renderer and invalidate the memory comparison.
            let visible = surface.content(&visible);
            if visible.contains(marker) {
                self.record_progress();
                return Ok(());
            }
            if Instant::now() >= deadline {
                if self.stalled.load(Ordering::Relaxed) {
                    bail!(
                        "long-session TUI stalled and was killed before rendering marker {marker:?}"
                    );
                }
                bail!("long-session TUI did not render marker {marker:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn finish(mut self) -> Result<()> {
        let status = self
            .status
            .recv_timeout(TUI_EXIT_TIMEOUT)
            .context("long-session TUI did not exit")??;
        self.exited = true;
        if let Some(reader) = self.reader.take() {
            reader
                .join()
                .map_err(|_| anyhow::anyhow!("long-session PTY reader panicked"))??;
        }
        if !status.success() {
            bail!("long-session TUI exited with {status:?}");
        }
        Ok(())
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.killer.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_pair_count_is_explicit_and_bounded() {
        assert_eq!(parse_sample_count(None, 5).unwrap(), 5);
        assert_eq!(parse_sample_count(Some("1"), 5).unwrap(), 1);
        assert!(parse_sample_count(Some("0"), 5).is_err());
        assert!(parse_sample_count(Some("31"), 5).is_err());
    }

    #[test]
    fn a_slow_host_advances_past_the_bound_but_a_silent_process_does_not() {
        let stall = Duration::from_secs(600);
        assert!(!is_stalled(
            Duration::from_secs(7_200),
            Duration::from_secs(7_000),
            stall
        ));
        assert!(is_stalled(
            Duration::from_secs(7_200),
            Duration::from_secs(6_300),
            stall
        ));
        assert!(!is_stalled(Duration::from_secs(5), Duration::ZERO, stall));
    }

    #[test]
    fn a_missing_saving_or_regression_is_not_a_positive_result() {
        assert_eq!(saving_percent(100, 100), 0.0);
        assert_eq!(saving_percent(120, 100), -20.0);
        assert_eq!(saving_percent(75, 100), 25.0);
        assert_eq!(saving_percent(100, 0), 0.0);
    }

    #[test]
    fn an_echoed_draft_is_not_a_rendered_transcript_marker() {
        let draft = "╭Chat\nold output\n╭Input\nPERF_MARKER\n";
        assert!(Surface::Whole.content(draft).contains("PERF_MARKER"));
        assert!(!Surface::Transcript.content(draft).contains("PERF_MARKER"));
        assert!(
            Surface::Transcript
                .content("╭Chat\nPERF_MARKER\n╭Input\n")
                .contains("PERF_MARKER")
        );
    }
}
