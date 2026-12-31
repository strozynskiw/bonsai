//! Explicit trusted-backend publication only. No model/HTTP registration path.
use crate::storage::Storage;
use crate::storage::artifacts::{Artifact, ArtifactFiles};
use anyhow::{Context, Result, ensure};
#[cfg(all(test, unix))]
use nix::{
    fcntl::{OFlag, open, openat},
    sys::stat::Mode,
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};
const MAX: u64 = 64 * 1024 * 1024;
#[cfg(all(test, unix))]
use std::path::Component;
#[cfg(all(test, unix))]
const DIR: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);
#[cfg(all(test, unix))]
const READ: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_NONBLOCK)
    .union(OFlag::O_CLOEXEC);
#[derive(Clone, Debug)]
pub(crate) struct Artifacts {
    files: ArtifactFiles,
}
impl Artifacts {
    pub fn new(home: &Path) -> Result<Self> {
        Ok(Self {
            files: ArtifactFiles::new(home)?,
        })
    }
    /// Caller must explicitly qualify a generated deliverable under the existing
    /// read policy. This conservative adapter rejects config/secret names and
    /// unsupported outputs; a tool trace alone is never qualification.
    #[cfg(all(test, unix))]
    pub(crate) async fn register(
        &self,
        storage: &Storage,
        workspace: &Path,
        session: i64,
        relative: &Path,
    ) -> Result<Artifact> {
        let summary = storage
            .session_summary(crate::storage::SessionId::from_raw(session))
            .await?
            .context("Unknown session")?;
        let workspace = workspace.canonicalize()?;
        ensure!(
            Path::new(&summary.project_path) == workspace,
            "Wrong workspace"
        );
        for part in relative.components() {
            let Component::Normal(part) = part else {
                anyhow::bail!("Invalid artifact path")
            };
            let part = part.to_string_lossy().to_ascii_lowercase();
            ensure!(
                !part.starts_with('.')
                    && !["secret", "credential", "config", "token", "key", "password"]
                        .iter()
                        .any(|s| part.contains(s)),
                "Sensitive artifact name"
            );
        }
        ensure!(
            matches!(
                relative.extension().and_then(|e| e.to_str()),
                Some("txt" | "md" | "csv" | "pdf" | "png" | "jpg" | "svg" | "zip")
            ),
            "Unsupported artifact type"
        );
        let source = open_below(&workspace, relative)?;
        let (copy, size, digest) = copy_checked(source)?;
        let id = super::auth::random_id()?;
        let record = Artifact {
            id,
            size,
            digest,
            name: relative
                .file_name()
                .context("Missing filename")?
                .to_string_lossy()
                .into_owned(),
        };
        self.files
            .publish(storage, &workspace.to_string_lossy(), session, record, copy)
            .await
    }
    /// Publish only a backend-generated completion report, never model-selected
    /// workspace bytes. The report is already persisted as session evidence.
    pub(crate) async fn publish_completion(
        &self,
        storage: &Storage,
        session: i64,
        run: &str,
        report: &crate::completion_report::CompletionReport,
    ) -> Result<Artifact> {
        let summary = storage
            .session_summary(crate::storage::SessionId::from_raw(session))
            .await?
            .context("Unknown session")?;
        let bytes = completion_bytes(report)?;
        ensure!(
            bytes.len() as u64 <= MAX,
            "Completion report exceeds artifact limit"
        );
        let id = super::auth::random_id()?;
        let record = Artifact {
            id,
            size: bytes.len() as u64,
            digest: blake3::hash(&bytes).to_hex().to_string(),
            name: format!("completion-{run}.json"),
        };
        self.files
            .publish(
                storage,
                &summary.project_path,
                session,
                record,
                std::io::Cursor::new(bytes),
            )
            .await
    }

    pub async fn list(
        &self,
        storage: &Storage,
        workspace: &str,
        session: i64,
    ) -> Result<Vec<Artifact>> {
        storage.api_artifacts(workspace, session, None).await
    }
    pub async fn download(
        &self,
        storage: &Storage,
        workspace: &str,
        session: i64,
        id: &str,
    ) -> Result<(Artifact, File)> {
        ArtifactFiles::validate_id(id)?;
        let record = storage
            .api_artifacts(workspace, session, Some(id))
            .await?
            .into_iter()
            .next()
            .context("Unknown artifact")?;
        let source = self.files.open(id)?;
        // Return an anonymous validated private copy, never a live replaceable file.
        let (file, size, digest) = copy_checked(source)?;
        ensure!(
            record.size == size && record.digest == digest,
            "Artifact integrity failure"
        );
        Ok((record, file))
    }
}
/// Artifact scope does not grant transcript scope. Keep this DTO allowlisted:
/// no commands, paths, caveats, review text, bindings or tool-derived payloads.
#[derive(Debug, serde::Serialize)]
struct CompletionArtifact<'a> {
    status: crate::completion_report::CompletionStatus,
    authorization: &'a crate::completion_report::CompletionAuthorization,
    prompt_tokens: u64,
    completion_tokens: u64,
    cost_micros: Option<u64>,
    verification_status: Option<crate::verification::VerificationRunStatus>,
    review_status: Option<crate::self_review::SelfReviewRunStatus>,
}

fn completion_bytes(report: &crate::completion_report::CompletionReport) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(&CompletionArtifact {
        status: report.status,
        authorization: &report.authorization,
        prompt_tokens: report.usage.prompt_tokens,
        completion_tokens: report.usage.completion_tokens,
        cost_micros: report.usage.cost_micros,
        verification_status: report.verification.as_ref().map(|run| run.status),
        review_status: report.review.as_ref().map(|run| run.status),
    })?)
}

#[cfg(all(test, unix))]
fn open_below(root: &Path, relative: &Path) -> Result<File> {
    let mut directory = open(root, DIR, Mode::empty())?;
    let mut parts = relative.components().peekable();
    while let Some(component) = parts.next() {
        let Component::Normal(name) = component else {
            anyhow::bail!("Unsafe path")
        };
        let fd = openat(
            &directory,
            name,
            if parts.peek().is_none() { READ } else { DIR },
            Mode::empty(),
        )?;
        if parts.peek().is_none() {
            return Ok(File::from(fd));
        }
        directory = fd;
    }
    anyhow::bail!("Empty artifact path")
}
fn copy_checked(source: File) -> Result<(File, u64, String)> {
    copy_checked_with(source, || {})
}

fn copy_checked_with(mut source: File, after_copy: impl FnOnce()) -> Result<(File, u64, String)> {
    let before = source.metadata()?;
    ensure!(
        before.is_file() && is_only_name(&before) && before.len() <= MAX,
        "Artifact must be a bounded non-linked regular file"
    );
    let mut copy = tempfile::tempfile()?;
    let mut hasher = blake3::Hasher::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= MAX, "Artifact too large");
        hasher.update(&buffer[..n]);
        copy.write_all(&buffer[..n])?;
    }
    after_copy();
    let after = source.metadata()?;
    ensure!(
        before.len() == total
            && before.len() == after.len()
            && same_version(&before, &after)
            && is_only_name(&after),
        "Artifact changed during copy"
    );
    copy.seek(SeekFrom::Start(0))?;
    Ok((copy, total, hasher.finalize().to_hex().to_string()))
}

#[cfg(unix)]
fn is_only_name(meta: &std::fs::Metadata) -> bool {
    std::os::unix::fs::MetadataExt::nlink(meta) == 1
}

#[cfg(unix)]
fn same_version(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let version = |meta: &std::fs::Metadata| {
        (
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    };
    version(before) == version(after)
}

/// Windows has no stable link count here. The caller compares the digest of
/// the copy with the saved one.
#[cfg(windows)]
fn is_only_name(_: &std::fs::Metadata) -> bool {
    true
}

/// The store opens its files without sharing writes, so a change is refused
/// while the copy runs. The last write time covers any other source.
#[cfg(windows)]
fn same_version(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    before.last_write_time() == after.last_write_time()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn rejects_changed_linked_oversized_and_replaced_sources() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("report.txt");
        std::fs::write(&path, "original").unwrap();
        let source = open_below(root.path(), Path::new("report.txt")).unwrap();
        assert!(
            copy_checked_with(source, || std::fs::write(&path, "concurrent change")
                .unwrap())
            .is_err()
        );
        let source = open_below(root.path(), Path::new("report.txt")).unwrap();
        assert!(
            copy_checked_with(source, || {
                std::fs::remove_file(&path).unwrap();
                std::os::unix::fs::symlink("/etc/passwd", &path).unwrap();
            })
            .is_err()
        );
        assert!(open_below(root.path(), Path::new("report.txt")).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "original").unwrap();
        std::fs::hard_link(&path, root.path().join("linked.txt")).unwrap();
        assert!(copy_checked(open_below(root.path(), Path::new("report.txt")).unwrap()).is_err());
        let big = File::create(root.path().join("large.txt")).unwrap();
        big.set_len(MAX + 1).unwrap();
        assert!(copy_checked(open_below(root.path(), Path::new("large.txt")).unwrap()).is_err());
        assert!(open_below(root.path(), Path::new("missing.txt")).is_err());
    }
}
