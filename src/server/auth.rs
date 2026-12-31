//! Bearer material is generated locally, stored only in an exclusive file that
//! no other account can open.
use crate::storage::{Storage, server_api::ApiToken};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use std::path::Path;

pub(crate) fn digest(secret: &str) -> String {
    blake3::hash(secret.as_bytes()).to_hex().to_string()
}
pub(crate) fn random_id() -> Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}
pub(crate) async fn mint(
    storage: &Storage,
    root: &Path,
    output: &Path,
    ttl: u64,
    sessions: Vec<i64>,
    scopes: Vec<String>,
) -> Result<String> {
    ensure!(ttl > 0 && ttl <= 86400, "Invalid token TTL");
    ensure!(
        scopes.iter().all(|s| matches!(
            s.as_str(),
            "read" | "control" | "respond" | "artifacts" | "providers"
        )),
        "Invalid scopes"
    );
    ensure!(
        sessions.is_empty() || !scopes.iter().any(|scope| scope == "providers"),
        "Provider management requires an operator token"
    );
    let root = root.canonicalize()?;
    let output = token_path(&root, output)?;
    for id in &sessions {
        let summary = storage
            .session_summary(crate::storage::SessionId::from_raw(*id))
            .await?
            .context("Unknown session")?;
        ensure!(
            summary.project_path == root,
            "Session belongs to another workspace"
        );
    }
    let secret = random_id()?;
    let id = random_id()?;
    let token = ApiToken {
        id: id.clone(),
        workspace: root.to_string_lossy().into_owned(),
        sessions,
        scopes,
        expires_at_ms: crate::util::time::now_ms().saturating_add((ttl * 1000) as i64),
    };
    // Persist hash first: failure never leaves usable untracked bearer material.
    storage.api_insert_token(&token, &digest(&secret)).await?;
    let result = private_write(&output, secret.as_bytes());
    if result.is_err() {
        storage.api_revoke(&token.workspace, &id).await?;
    }
    result?;
    Ok(id)
}
fn token_path(root: &Path, output: &Path) -> Result<std::path::PathBuf> {
    let parent = output
        .parent()
        .context("Token output requires a parent directory")?
        .canonicalize()?;
    ensure!(
        !parent.starts_with(root),
        "Token file must be outside workspace"
    );
    Ok(parent.join(output.file_name().context("Missing token filename")?))
}
fn private_write(path: &Path, bytes: &[u8]) -> Result<std::fs::File> {
    use std::io::Write;
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?
    };
    #[cfg(windows)]
    let mut file = crate::util::windows_private::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(file)
}

/// Private launch credential. Its ID binds the generated name to the file
/// created by this server. Operator tokens always have an independent random ID.
#[derive(Debug)]
pub(super) struct StartupToken {
    pub(super) id: String,
    pub(super) path: std::path::PathBuf,
    workspace: String,
    _lock: std::fs::File,
}

impl StartupToken {
    /// Issue a server-owned file outside the canonical workspace.
    ///
    /// # Errors
    /// Fails if private file creation, locking, or activation fails.
    pub(super) async fn issue(
        storage: &Storage,
        root: &Path,
        ttl: std::time::Duration,
    ) -> Result<(Self, String)> {
        let path = token_path(
            root,
            &storage
                .home_dir()
                .join(format!("server-token-web-{}", random_id()?)),
        )?;
        let secret = random_id()?;
        // Until activation below, these bytes cannot authorize any request.
        let file = private_write(&path, secret.as_bytes())?;
        // On Windows a lock would also stop the launcher from reading the file.
        // The open handle marks the owner there.
        #[cfg(unix)]
        file.try_lock().context("Cannot lock startup token")?;
        let id = open_startup_id(&path, &file)?.context("Invalid startup file")?;
        let token = Self {
            id,
            path,
            workspace: root.to_string_lossy().into_owned(),
            _lock: file,
        };
        let row = ApiToken {
            id: token.id.clone(),
            workspace: token.workspace.clone(),
            sessions: Vec::new(),
            scopes: ["read", "control", "respond", "artifacts", "providers"]
                .map(String::from)
                .to_vec(),
            expires_at_ms: crate::util::time::now_ms().saturating_add(ttl.as_millis() as i64),
        };
        if let Err(error) = storage.api_insert_token(&row, &digest(&secret)).await {
            remove_if_owned(&token.path, &token.id)?;
            return Err(error);
        }
        Ok((token, secret))
    }

    /// Revoke this server's grant even if its file was replaced.
    ///
    /// # Errors
    /// Fails if storage cannot revoke the grant or the file cannot be removed.
    pub(super) async fn retire(self, storage: &Storage) -> Result<()> {
        storage.api_revoke(&self.workspace, &self.id).await?;
        remove_if_owned(&self.path, &self.id)
    }
}

fn startup_name(path: &Path) -> Option<&str> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_prefix("server-token-web-")?;
    (name.len() == 43
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(name)
}

// Bind the startup-only ID to an unchanged, single-link file. Neither reads
// nor access times affect it. No path, timestamp, or inode is stored in clear.
fn startup_id(name: &str, length: u64, identity: Option<String>) -> Option<String> {
    let identity = identity.filter(|_| length == 43)?;
    Some(format!("web1-{}", digest(&format!("{name}:{identity}"))))
}

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    (meta.is_file()
        && meta.nlink() == 1
        && meta.uid() == nix::unistd::geteuid().as_raw()
        && meta.mode() & 0o077 == 0)
        .then(|| {
            format!(
                "{}:{}:{}:{}:{}:{}",
                meta.dev(),
                meta.ino(),
                meta.ctime(),
                meta.ctime_nsec(),
                meta.mtime(),
                meta.mtime_nsec()
            )
        })
}

/// The ID of a startup file that is already open.
fn open_startup_id(path: &Path, file: &std::fs::File) -> Result<Option<String>> {
    let Some(name) = startup_name(path) else {
        return Ok(None);
    };
    let meta = file.metadata()?;
    #[cfg(unix)]
    let identity = file_identity(&meta);
    #[cfg(windows)]
    let identity = crate::util::windows_private::identity(file)?;
    Ok(startup_id(name, meta.len(), identity))
}

/// The ID of the startup file at `path`, without following a link.
fn startup_id_at(path: &Path) -> std::io::Result<Option<String>> {
    let Some(name) = startup_name(path) else {
        return Ok(None);
    };
    #[cfg(unix)]
    let (length, identity) = {
        let meta = path.symlink_metadata()?;
        (meta.len(), file_identity(&meta))
    };
    #[cfg(windows)]
    let (length, identity) = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        (
            file.metadata()?.len(),
            crate::util::windows_private::identity(&file)?,
        )
    };
    Ok(startup_id(name, length, identity))
}

fn remove_if_owned(path: &Path, id: &str) -> Result<()> {
    match startup_id_at(path) {
        Ok(found) if found.as_deref() == Some(id) => std::fs::remove_file(path)?,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Open a startup file that no running server still holds.
fn open_abandoned(path: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
        let file = options.open(path).ok()?;
        file.try_lock().ok()?;
        Some(file)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        // Refusing to share writes fails while the owner's handle is open.
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(path)
            .ok()
    }
}

/// Only called under this workspace's exclusive server lock. A second lock
/// on the particular file protects sleeping owners even past their TTL.
pub(super) async fn clean_expired_startups(storage: &Storage, root: &Path) -> Result<()> {
    let workspace = root.to_string_lossy();
    for entry in std::fs::read_dir(storage.home_dir())? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"server-token-web-")
        {
            continue;
        }
        let path = entry.path();
        let Ok(Some(id)) = startup_id_at(&path) else {
            continue;
        };
        if !storage.api_token_expired(&workspace, &id).await? {
            continue;
        }
        let Some(file) = open_abandoned(&path) else {
            continue;
        };
        if open_startup_id(&path, &file)?.as_deref() != Some(&id) {
            continue;
        }
        // The issuing server holds this lock until renewal has stopped.
        storage.api_revoke(&workspace, &id).await?;
        remove_if_owned(&path, &id)?;
    }
    Ok(())
}
