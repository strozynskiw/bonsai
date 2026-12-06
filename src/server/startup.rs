//! One canonical workspace and one non-stealable OS owner through runtime drain.
use super::{
    config::{Command, Config, OpenUi},
    controller::{Controller, SessionRuntime},
    http::{Api, ApiState},
};
use crate::storage::{SessionRunSelection, Storage};
use anyhow::{Context, Result, ensure};
use std::{path::Path, sync::Arc, time::Duration};

pub(crate) async fn run(command: Command) -> Result<()> {
    let root = std::env::current_dir()?.canonicalize()?;
    if command == Command::Desktop {
        return open_desktop(&root);
    }
    let storage = Storage::open().await?;
    match command {
        Command::Mint {
            output,
            ttl,
            sessions,
            scopes,
        } => {
            let id = super::auth::mint(&storage, &root, &output, ttl, sessions, scopes).await?;
            println!("Token {id} saved to {}", output.display());
            Ok(())
        }
        Command::Revoke { id } => storage.api_revoke(&root.to_string_lossy(), &id).await,
        Command::Listen(config) => listen(&root, storage, config).await,
        Command::Desktop => open_desktop(&root),
    }
}

/// Name of the Tauri shell binary (`desktop/` in the repository).
const DESKTOP_BINARY: &str = if cfg!(windows) {
    "bonsai-desktop.exe"
} else {
    "bonsai-desktop"
};

/// Runs the desktop shell for `root`, pointing it at this very binary.
///
/// The shell is looked up next to the running executable first, then on
/// `PATH`.
fn open_desktop(root: &Path) -> Result<()> {
    let current = std::env::current_exe().context("Cannot locate the bonsai binary")?;
    let sibling = current.with_file_name(DESKTOP_BINARY);
    let shell = if sibling.is_file() {
        sibling
    } else {
        DESKTOP_BINARY.into()
    };
    let status = std::process::Command::new(&shell)
        .arg(root)
        .env("BONSAI_BIN", &current)
        .status()
        .with_context(|| {
            format!(
                "Cannot start {}; build it with `cargo build --release --manifest-path desktop/Cargo.toml` and put it next to bonsai or on PATH",
                shell.display()
            )
        })?;
    ensure!(status.success(), "Desktop shell exited with {status}");
    Ok(())
}

/// Opens `url` in the user's default browser without waiting for it.
fn open_browser(url: &str) -> Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        std::process::Command::new("xdg-open")
    };
    command
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Cannot open a browser")?;
    Ok(())
}
async fn listen(root: &Path, storage: Storage, config: Config) -> Result<()> {
    config.validate()?;
    let owner = workspace_owner(storage.home_dir(), root)?;
    let (factory, selection) = prepare_runtime(root, &storage).await?;
    let controller = Arc::new(Controller::new(root, storage.clone(), Arc::new(factory))?);
    let listener = std::net::TcpListener::bind(config.bind)?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        eprintln!(
            "Warning: remote server exposes sensitive session data; TLS and scoped authentication are required"
        );
    }
    let scheme = if config.cert.is_some() {
        "https"
    } else {
        "http"
    };
    let token_path = storage
        .home_dir()
        .join(format!("server-token-{}", super::auth::random_id()?));
    let id = super::auth::mint(
        &storage,
        root,
        &token_path,
        3600,
        Vec::new(),
        ["read", "control", "respond", "artifacts"]
            .map(String::from)
            .to_vec(),
    )
    .await?;
    eprintln!(
        "Experimental server {scheme}://{address}; token {id} in {}",
        token_path.display()
    );
    eprintln!("Browser UI {scheme}://{address}/ (paste the token from that file)");
    let launch = super::ui::launch::LaunchCodes::default();
    if config.open == OpenUi::Browser {
        let token = std::fs::read_to_string(&token_path)
            .with_context(|| format!("Cannot read {}", token_path.display()))?;
        let code = launch.issue(token.trim().to_owned())?;
        // The code rides in the fragment, which browsers never send to the
        // server; it is single-use and expires, unlike the token it unlocks.
        match open_browser(&format!("{scheme}://{address}/#launch={code}")) {
            Ok(()) => eprintln!("Opened the browser UI; the sign-in link works once"),
            Err(error) => eprintln!("{error:#}; open the Browser UI address and paste the token"),
        }
    }
    let api = Api::new(ApiState {
        controller: controller.clone(),
        storage: storage.clone(),
        root: root.to_string_lossy().into_owned(),
        selection,
        config: config.clone(),
        host: address.to_string(),
        epoch: super::auth::random_id()?,
        mutations: tokio::sync::Mutex::new(()),
        streams: Arc::new(tokio::sync::Semaphore::new(8)),
        requests: Arc::new(tokio::sync::Semaphore::new(32)),
        rate: std::sync::Mutex::new((std::time::Instant::now(), 0)),
        artifacts: super::artifacts::Artifacts::new(storage.home_dir())?,
        launch,
    });
    let handle = axum_server::Handle::new();
    let shutdown = handle.clone();
    let shutting_down = controller.clone();
    let signal = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        shutdown.graceful_shutdown(Some(Duration::from_secs(30)));
        shutting_down.shutdown(Duration::from_secs(30)).await
    });
    let router = api.router();
    let result = if let (Some(cert), Some(key)) = (config.cert, config.key) {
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
    };
    let drained = if signal.is_finished() {
        signal.await.context("Shutdown supervisor failed")?
    } else {
        signal.abort();
        controller.shutdown(Duration::from_secs(30)).await
    };
    // A failed drain keeps the workspace lock alongside the controller until
    // process exit; do not expose a false successful shutdown or unlock early.
    if let Err(error) = drained {
        std::mem::forget(owner);
        return Err(error);
    }
    drop(owner);
    result.context("Server listener failed")
}
/// Operator-owned session construction for one canonical workspace root: trust,
/// catalog, provider selection, budget and a fixed `Ask` autonomy level. Shared
/// by every out-of-process surface (`serve`, `acp`) so none can diverge on
/// authority. Nothing a client sends reaches these inputs.
pub(crate) async fn prepare_runtime(
    root: &Path,
    storage: &Storage,
) -> Result<(SessionRuntime, SessionRunSelection)> {
    let mut startup = crate::startup::StartupTimer::new("server-prepare");
    let project = storage.ensure_project(root).await?;
    let trust = crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project).await?;
    let trusted = matches!(
        trust.state(),
        crate::workspace_trust::WorkspaceTrust::Trusted
    );
    startup.record("workspace_trust");
    let catalog = Arc::new(crate::model_catalog::load_catalog_from_home_and_project(
        storage.home_dir(),
        trusted.then_some(root),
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
    crate::headless::select_provider(
        &registry,
        &mut session,
        std::env::var("BONSAI_PROVIDER").ok().as_deref(),
    )?;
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
        budget: storage.run_budget().await?,
        autonomy: crate::yolo::YoloMode::with_level(SURFACE_APPROVAL_LEVEL),
        trust,
    };
    startup.record("ready");
    Ok((factory, selection))
}

/// The only autonomy level an out-of-process surface runs at. Clients answer
/// prompts; they never choose how many prompts there are.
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
    use std::os::unix::fs::OpenOptionsExt;
    let key = blake3::hash(root.as_os_str().as_encoded_bytes()).to_hex();
    let path = home.join(format!("serve-{key}.lock"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Invalid workspace lock");
    file.try_lock()
        .context("Another server owns this workspace")?;
    Ok(WorkspaceOwner(file))
}

#[cfg(test)]
mod tests {
    use super::*;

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
