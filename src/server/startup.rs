//! One canonical workspace and one non-stealable OS owner through runtime drain.
use super::{
    config::{Command, Config, OpenUi},
    controller::SessionRuntime,
    http::{Api, ApiState},
};
use crate::storage::{SessionRunSelection, Storage};
use anyhow::{Context, Result, ensure};
use std::{path::Path, sync::Arc, time::Duration};

pub(crate) async fn run(command: Command) -> Result<()> {
    let root = std::env::current_dir()?.canonicalize()?;
    match command {
        Command::Desktop => super::desktop::open(&root),
        Command::ProjectHistory => {
            let paths = crate::storage::BonsaiPaths::discover()?;
            let history = Storage::desktop_history(paths.db_path()).await?;
            serde_json::to_writer(std::io::stdout().lock(), &history)?;
            Ok(())
        }
        Command::Mint {
            output,
            ttl,
            sessions,
            scopes,
        } => {
            let storage = Storage::open().await?;
            let id = super::auth::mint(&storage, &root, &output, ttl, sessions, scopes).await?;
            println!("Token {id} saved to {}", output.display());
            Ok(())
        }
        Command::Revoke { id } => {
            Storage::open()
                .await?
                .api_revoke(&root.to_string_lossy(), &id)
                .await
        }
        Command::Listen(config) => listen(&root, Storage::open().await?, config).await,
    }
}

/// Opens `url` in the user's default browser without waiting for it to close.
///
/// # Errors
/// Fails when no opener starts, or when it soon reports that it found no
/// browser, as `xdg-open` does over SSH.
async fn open_browser(url: &str) -> Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        tokio::process::Command::new("open")
    } else if cfg!(windows) {
        let mut command = tokio::process::Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        tokio::process::Command::new("xdg-open")
    };
    let mut opener = command
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Cannot open a browser")?;
    if let Ok(status) = tokio::time::timeout(Duration::from_secs(2), opener.wait()).await {
        anyhow::ensure!(status?.success(), "Cannot open a browser");
    }
    Ok(())
}

async fn listen(root: &Path, storage: Storage, config: Config) -> Result<()> {
    config.validate()?;
    let owner = workspace_owner(storage.home_dir(), root)?;
    let (mut factory, selection) = prepare_runtime_for(root, &storage, config.open).await?;
    factory.autonomy_scope = super::controller::AutonomyScope::PerSession;
    let autonomy = factory.autonomy.clone();
    let models = super::models::model_groups(&factory);
    let catalog = factory.catalog.clone();
    let connections = Arc::new(super::provider_setup::Connections {
        session: tokio::sync::Mutex::new(factory.session.clone()),
        registry: factory.registry.clone(),
        catalog: catalog.clone(),
    });
    factory.connections = Some(connections.clone());
    let pool = Arc::new(super::pool::AgentPool::new(
        root,
        storage.clone(),
        Arc::new(factory),
        config.agents,
    )?);
    pool.start_queue(autonomy.clone()).await?;
    let listener = std::net::TcpListener::bind(config.bind)?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        eprintln!(
            "Warning: remote server exposes sensitive session data; TLS and scoped authentication are required"
        );
    }
    // Register before publishing the startup file so an immediate stop
    // also runs the drain and revokes the grant.
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::unix::{SignalKind, signal};
        (
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        )
    };
    #[cfg(windows)]
    let (mut interrupt, mut terminate) = (
        tokio::signal::windows::ctrl_c()?,
        crate::util::windows_stop::StopRequests::listen()?,
    );
    let epoch = super::auth::random_id()?;
    let artifacts = super::artifacts::Artifacts::new(storage.home_dir())?;
    if let Err(error) = super::auth::clean_expired_startups(&storage, root).await {
        tracing::warn!(%error, "Could not clean up expired startup tokens");
    }
    let (startup, secret) =
        super::auth::StartupToken::issue(&storage, root, STARTUP_TOKEN_TTL).await?;
    let launch = match launch_browser_ui(&startup, secret, &config, address) {
        Ok(launch) => launch,
        Err(error) => {
            startup.retire(&storage).await?;
            return Err(error);
        }
    };
    let renewal = tokio::spawn(keep_signed_in(storage.clone(), startup.id.clone()));
    let cleanup = tokio::spawn(clean_up_daily(storage.clone()));
    let api = Api::new(ApiState {
        mentions: Default::default(),
        pool: pool.clone(),
        storage: storage.clone(),
        root: root.to_string_lossy().into_owned(),
        selection,
        config: config.clone(),
        host: address.to_string(),
        epoch,
        mutations: pool.commands.clone(),
        streams: Arc::new(tokio::sync::Semaphore::new(8)),
        requests: Arc::new(tokio::sync::Semaphore::new(32)),
        rate: std::sync::Mutex::new((std::time::Instant::now(), 0)),
        artifacts,
        launch,
        autonomy,
        models,
        registry: connections.registry.clone(),
        connections: Some(connections),
        catalog,
    });
    let handle = axum_server::Handle::new();
    let shutdown = handle.clone();
    let shutting_down = pool.clone();
    let signal = tokio::spawn(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
        shutdown.graceful_shutdown(Some(Duration::from_secs(30)));
        shutting_down.shutdown(Duration::from_secs(30)).await
    });
    let router = api.router();
    let result = async {
        if let (Some(cert), Some(key)) = (config.cert, config.key) {
            let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
            axum_server::from_tcp_rustls(listener, tls)?
                .handle(handle)
                .serve(router.into_make_service())
                .await
        } else {
            axum_server::from_tcp(listener)?
                .handle(handle)
                .serve(router.into_make_service())
                .await
        }
        .context("Server listener failed")
    }
    .await;
    renewal.abort();
    let _ = renewal.await;
    cleanup.abort();
    let drained = if signal.is_finished() {
        signal
            .await
            .context("Shutdown supervisor failed")
            .and_then(|result| result)
    } else {
        signal.abort();
        pool.shutdown(Duration::from_secs(30)).await
    };
    let retired = startup.retire(&storage).await;
    // A failed drain keeps the workspace lock alongside the sessions until
    // process exit; do not expose a false successful shutdown or unlock early.
    if let Err(error) = drained {
        std::mem::forget(owner);
        return Err(error);
    }
    drop(owner);
    result?;
    retired
}
fn launch_browser_ui(
    startup: &super::auth::StartupToken,
    secret: String,
    config: &Config,
    address: std::net::SocketAddr,
) -> Result<super::ui::launch::LaunchCodes> {
    let scheme = if config.cert.is_some() {
        "https"
    } else {
        "http"
    };
    eprintln!(
        "Experimental server {scheme}://{address}; token {} in {}",
        startup.id,
        startup.path.display()
    );
    eprintln!("Browser UI {scheme}://{address}/ (paste the token from that file)");
    let launch = super::ui::launch::LaunchCodes::default();
    if matches!(config.open, OpenUi::Browser | OpenUi::Link) {
        let code = launch.issue(secret)?;
        // The code rides in the fragment, which browsers never send to the
        // server; it is single-use and expires, unlike the token it unlocks.
        let link = format!("{scheme}://{address}/#launch={code}");
        if config.open == OpenUi::Link {
            print_sign_in_link(&link);
        } else {
            // The opener may take a while; the server must not wait for it.
            tokio::spawn(async move {
                match open_browser(&link).await {
                    Ok(()) => eprintln!("Opened the browser UI; the sign-in link works once"),
                    Err(error) => {
                        eprintln!("{error:#}");
                        print_sign_in_link(&link);
                    }
                }
            });
        }
    }
    Ok(launch)
}

fn print_sign_in_link(link: &str) {
    eprintln!(
        "Sign in with this link; it works once, within {} minutes:\n{link}",
        super::ui::launch::LAUNCH_TTL.as_secs() / 60
    );
}

const STARTUP_TOKEN_TTL: Duration = Duration::from_secs(3600);

/// Applies the operator's session cleanup now and once a day after that.
async fn clean_up_daily(storage: Storage) {
    loop {
        match storage.clean_up_history().await {
            Ok(0) => {}
            Ok(count) => tracing::info!(count, "removed old finished sessions"),
            Err(error) => tracing::debug!(%error, "session cleanup failed"),
        }
        tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    }
}

/// Keeps the startup token valid while its server runs, so a browser, desktop
/// window or API client never signs out by itself. Revoking it still ends it
/// at once. A crash leaves at most an hour of validity.
async fn keep_signed_in(storage: Storage, token: String) {
    let ttl_ms = STARTUP_TOKEN_TTL.as_millis() as i64;
    let mut renewed_at = crate::util::time::now_ms();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        // Compare wall clocks: a sleeping computer pauses this timer.
        let now = crate::util::time::now_ms();
        if now - renewed_at < ttl_ms / 4 {
            continue;
        }
        match storage.api_renew_token(&token, now + ttl_ms).await {
            Ok(()) => renewed_at = now,
            Err(error) => tracing::warn!("Could not renew the startup token: {error:#}"),
        }
    }
}
/// The workspace lock is held, and no project-owned settings have loaded.
/// Only the local Desktop child enters this exchange. Keep the trust prompt
/// separate from stderr diagnostics and the provider credential prompt.
async fn desktop_trust(
    root: &Path,
    gate: &crate::workspace_trust::WorkspaceTrustGate,
) -> Result<()> {
    use super::desktop_trust::{Decision, Prompt, Reply};
    use crate::workspace_trust::WorkspaceTrust;
    use std::io::Write;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

    let saved = (!gate.needs_prompt()).then(|| match gate.state() {
        WorkspaceTrust::Trusted => Decision::Trusted,
        WorkspaceTrust::Restricted => Decision::Restricted,
    });
    let prompt = Prompt {
        root: root.into(),
        saved,
    };
    {
        let mut output = std::io::stdout().lock();
        writeln!(output, "{}", serde_json::to_string(&prompt)?)?;
        output.flush()?;
    }
    let mut line = String::new();
    BufReader::new(tokio::io::stdin().take(32768))
        .read_line(&mut line)
        .await?;
    ensure!(
        line.ends_with('\n'),
        "Desktop closed during workspace trust setup"
    );
    let reply: Reply = serde_json::from_str(&line)
        .map_err(|_| anyhow::anyhow!("Invalid workspace trust reply"))?;
    ensure!(
        reply.root == root && std::env::current_dir()?.canonicalize()? == root,
        "Workspace changed during trust setup. Reopen the folder."
    );
    match reply.decision {
        Some(Decision::Trusted) => gate.set_state(WorkspaceTrust::Trusted).await?,
        Some(Decision::Restricted) => gate.set_state(WorkspaceTrust::Restricted).await?,
        None => ensure!(saved.is_some(), "Missing workspace trust decision"),
    }
    Ok(())
}

/// Operator-owned session construction for one canonical workspace root: trust,
/// catalog, provider selection, budget and a fixed `Ask` autonomy level. Shared
/// by every out-of-process surface (`serve`, `acp`) so none can diverge on
/// authority. Nothing a client sends reaches these inputs.
pub(crate) async fn prepare_runtime(
    root: &Path,
    storage: &Storage,
) -> Result<(SessionRuntime, SessionRunSelection)> {
    prepare_runtime_for(root, storage, OpenUi::Nothing).await
}

async fn prepare_runtime_for(
    root: &Path,
    storage: &Storage,
    ui: OpenUi,
) -> Result<(SessionRuntime, SessionRunSelection)> {
    let mut startup = crate::startup::StartupTimer::new("server-prepare");
    let project = storage.ensure_project(root).await?;
    let trust = crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project).await?;
    if ui == OpenUi::Desktop {
        desktop_trust(root, &trust).await?;
    }
    startup.record("workspace_trust");
    let catalog = Arc::new(crate::model_catalog::load_catalog_from_home_and_project(
        storage.home_dir(),
        trust.admitted_project_root(root),
    )?);
    crate::model_catalog::spawn_models_dev_refresh(
        storage.home_dir().to_path_buf(),
        catalog.clone(),
    );
    startup.record("catalog");
    let registry = Arc::new(crate::provider::ProviderRegistry::from_catalog(&catalog));
    let mut session =
        crate::session::SessionStore::load_with_storage_and_catalog(storage, Some(&catalog))
            .await?;
    let requested = std::env::var("BONSAI_PROVIDER").ok();
    if let Err(error) =
        crate::headless::select_provider(&registry, &mut session, requested.as_deref())
    {
        match ui {
            OpenUi::Desktop => {
                super::provider_setup::connect(storage, &catalog, &registry, &mut session).await?
            }
            OpenUi::Browser | OpenUi::Link => {}
            _ => return Err(error.into()),
        }
    }
    startup.record("provider_session");
    let selected = session.current_session();
    let selection = SessionRunSelection {
        provider_id: session.current_kind_id().into(),
        model: selected.model.clone(),
        reasoning: selected.reasoning,
    };
    let factory = SessionRuntime {
        root: root.into(),
        storage: storage.clone(),
        catalog,
        registry,
        session,
        connections: None,
        budget: storage.run_budget().await?,
        autonomy: crate::yolo::YoloMode::with_level(SURFACE_APPROVAL_LEVEL),
        autonomy_scope: super::controller::AutonomyScope::Shared,
        trust,
    };
    startup.record("ready");
    Ok((factory, selection))
}

/// Initial autonomy for out-of-process surfaces. HTTP and ACP can subsequently
/// select a level within the operator's saved ceiling; neither grants trust.
pub(crate) const SURFACE_APPROVAL_LEVEL: crate::tool::ApprovalLevel =
    crate::tool::ApprovalLevel::Ask;

struct WorkspaceOwner(std::fs::File);

impl Drop for WorkspaceOwner {
    fn drop(&mut self) {
        if let Err(error) = self.0.unlock() {
            tracing::warn!(%error, "failed to unlock server workspace owner");
        }
    }
}

fn workspace_owner(home: &Path, root: &Path) -> Result<WorkspaceOwner> {
    let key = blake3::hash(root.as_os_str().as_encoded_bytes()).to_hex();
    let path = home.join(format!("serve-{key}.lock"));
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(path)?
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        // Open the link itself for inspection. Allow competing owners to
        // try the OS lock, but keep the name in place while it is open.
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)?
    };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Invalid workspace lock");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        // Some reparse points appear as ordinary files.
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Invalid workspace lock"
        );
    }
    file.try_lock()
        .context("Another server owns this workspace")?;
    Ok(WorkspaceOwner(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_owner_preserves_the_existing_lock_file() {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let key = blake3::hash(root.path().as_os_str().as_encoded_bytes()).to_hex();
        let path = home.path().join(format!("serve-{key}.lock"));
        std::fs::write(&path, "existing").unwrap();

        let owner = workspace_owner(home.path(), root.path()).unwrap();
        #[cfg(windows)]
        assert!(std::fs::rename(&path, home.path().join("moved")).is_err());
        drop(owner);
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        let moved = home.path().join("released");
        std::fs::rename(&path, &moved).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            assert!(workspace_owner(home.path(), root.path()).is_err());
        }
    }

    #[test]
    fn released_workspace_owner_unlocks_with_duplicate_descriptor_open() {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let guard = workspace_owner(home.path(), root.path()).unwrap();
        let duplicate = guard.0.try_clone().unwrap();
        assert!(workspace_owner(home.path(), root.path()).is_err());
        drop(guard);
        let next = workspace_owner(home.path(), root.path()).unwrap();
        drop(next);
        drop(duplicate);
    }
}
