//! Fetch only archives independently identified by the lockfile and the
//! local crates.io index. Cargo itself runs offline, inside the sandbox.
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{
    BashTool, PreparedCommand, ToolExecutionContext, WebFetchTool, no_config, project_text,
};
use crate::tool::bash::{CommandRunSpec, ProcessAccess};

const SPARSE: &str = "index.crates.io-1949cf8c6b5b557f";
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

#[derive(Deserialize)]
struct Lock {
    package: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct Archive {
    url: Url,
    checksum: String,
    target: PathBuf,
}

impl Archive {
    fn install(
        &self,
        bytes: &[u8],
        cache: &Path,
        validate: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ensure!(digest == self.checksum, "Crate checksum mismatch");
        validate()?;
        ensure!(
            self.target.parent() == Some(cache) && cache.canonicalize()? == cache,
            "Cargo cache changed"
        );
        let mut file = tempfile::NamedTempFile::new_in(cache)?;
        file.write_all(bytes)?;
        validate()?;
        file.persist_noclobber(&self.target)?;
        Ok(())
    }
}

fn index_path(name: &str) -> PathBuf {
    let name = name.to_ascii_lowercase();
    let prefix = match name.len() {
        1 | 2 => name.len().to_string(),
        3 => format!("3/{}", &name[..1]),
        _ => format!("{}/{}", &name[..2], &name[2..4]),
    };
    Path::new(&prefix).join(name)
}

fn default_registry(home: &Path, cwd: &Path) -> bool {
    let clean = |dir: &Path| no_config(&dir.join("config")) && no_config(&dir.join("config.toml"));
    clean(home)
        && cwd.ancestors().all(|dir| clean(&dir.join(".cargo")))
        && !std::env::vars_os().any(|(name, _)| {
            let name = name.to_string_lossy();
            name.starts_with("CARGO_REGISTR")
                || name.starts_with("CARGO_SOURCE_")
                || name == "CARGO_NET_OFFLINE"
        })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Fetch {
    pub registry: Url,
    cache: PathBuf,
    missing: Vec<Archive>,
}

impl Fetch {
    pub(super) async fn parse(args: &[&str], cwd: &Path) -> Option<Self> {
        if !args
            .iter()
            .all(|a| matches!(*a, "--locked" | "--quiet" | "-q"))
        {
            return None;
        }
        let home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cargo")))?;
        if !home.is_absolute() || !default_registry(&home, cwd) {
            return None;
        }
        Self::from_cache(&home.canonicalize().ok()?, cwd).await
    }

    async fn from_cache(home: &Path, cwd: &Path) -> Option<Self> {
        if home.starts_with(cwd) {
            return None;
        }
        project_text(&cwd.join("Cargo.toml"), 512 * 1024).await?;
        let text = project_text(&cwd.join("Cargo.lock"), 4 * 1024 * 1024).await?;
        let lock: Lock = toml::from_str(&text).ok()?;
        let registry = Url::parse("https://static.crates.io/crates/").ok()?;
        let cache = home.join("registry/cache").join(SPARSE);
        let index = home.join("registry/index").join(SPARSE).join(".cache");
        if !cache.is_dir() || cache.canonicalize().ok()? != cache {
            return None;
        }
        let mut missing = Vec::new();
        for package in lock.package {
            let Package {
                name,
                version,
                source,
                checksum,
            } = package;
            let Some(source) = source else { continue };
            let checksum = checksum?;
            if source != CRATES_IO
                || !(1..=64).contains(&name.len())
                || !name.as_bytes()[0].is_ascii_alphanumeric()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
                || version.len() > 96
                || semver::Version::parse(&version).is_err()
                || checksum.len() != 64
                || !checksum.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return None;
            }
            let filename = format!("{name}-{version}.crate");
            let target = cache.join(&filename);
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if !meta.is_file() {
                    return None;
                }
                continue;
            }
            if !no_config(&target) || missing.len() >= 32 {
                return None;
            }
            let entries = project_text(&index.join(index_path(&name)), 8 * 1024 * 1024).await?;
            // Cargo's local sparse cache has NUL-separated version/JSON pairs.
            if !entries
                .split('\0')
                .filter(|v| v.starts_with('{'))
                .any(|entry| {
                    serde_json::from_str::<serde_json::Value>(entry).is_ok_and(|v| {
                        v["name"] == name && v["vers"] == version && v["cksum"] == checksum
                    })
                })
            {
                return None;
            }
            let url = registry.join(&format!("{name}/{filename}")).ok()?;
            missing.push(Archive {
                url,
                checksum,
                target,
            });
        }
        Some(Self {
            registry,
            cache,
            missing,
        })
    }

    pub(super) async fn run(
        &self,
        tool: &BashTool,
        web: &WebFetchTool,
        prepared: &PreparedCommand,
        context: Option<&ToolExecutionContext>,
        validate: &impl Fn() -> Result<()>,
    ) -> Result<String> {
        ensure!(
            !self.cache.starts_with(&tool.canonical_project_root)
                && tool
                    .sandbox
                    .policy()
                    .writable_roots
                    .iter()
                    .any(|root| self.cache.starts_with(root)),
            "Cargo cache outside approved shared storage"
        );
        let mut total = 0;
        for archive in &self.missing {
            validate()?;
            let bytes = web.public_bytes(&archive.url, validate).await?;
            total += bytes.len();
            ensure!(total <= 32 * 1024 * 1024, "Crate download budget exceeded");
            archive.install(&bytes, &self.cache, validate)?;
        }
        validate()?;
        let result = tool
            .run_command(CommandRunSpec {
                command: "cargo fetch --locked --offline",
                cwd: &prepared.cwd,
                timeout_secs: prepared.timeout_secs,
                access: ProcessAccess::Offline,
                context: context.cloned(),
                cancellation: None,
            })
            .await?;
        ensure!(
            result.exit_code == Some(0) && !result.timed_out,
            "Offline Cargo verification failed"
        );
        Ok(format!(
            "Fetched {} from crates.io and verified checksums. cargo fetch --locked --offline succeeded.",
            match self.missing.len() {
                1 => "1 crate".to_owned(),
                count => format!("{count} crates"),
            }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Operation, PermissionDecision, ReadApproval,
        tests::{harness, prepare},
    };
    use super::*;
    use crate::sandbox::NetworkMode;
    use crate::tool::ApprovalLevel;
    use crate::tool::test_utils::TestFixture;
    use std::fs;

    #[tokio::test]
    async fn locked_public_archives_require_index_and_checksum_and_never_overwrite() {
        let f = TestFixture::new();
        let cwd = f.project_root.canonicalize().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let cache = home.join("registry/cache").join(SPARSE);
        let index = home
            .join("registry/index")
            .join(SPARSE)
            .join(".cache/se/rd");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&index).unwrap();
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        fs::write(
            cwd.join("Cargo.toml"),
            "[package]\nname=\"example\"\nversion=\"1.0.0\"",
        )
        .unwrap();
        let lock = format!(
            "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"{CRATES_IO}\"\nchecksum = \"{sum}\"\n"
        );
        let path = cwd.join("Cargo.lock");
        fs::write(&path, &lock).unwrap();
        assert!(Fetch::from_cache(&home, &cwd).await.is_none());
        let entry = serde_json::json!({"name":"serde","vers":"1.0.0","cksum":sum});
        fs::write(
            index.join("serde"),
            format!("\x03\x02\0\0\0etag\x001.0.0\0{entry}\0"),
        )
        .unwrap();
        let fetch = Fetch::from_cache(&home, &cwd).await.unwrap();
        assert_eq!(fetch.missing.len(), 1);
        let archive = &fetch.missing[0];
        assert_eq!(
            archive.url.as_str(),
            "https://static.crates.io/crates/serde/serde-1.0.0.crate"
        );
        assert!(archive.install(b"corrupt", &cache, &|| Ok(())).is_err());
        assert!(
            archive
                .install(b"abc", &cache, &|| anyhow::bail!("revoked"))
                .is_err()
        );
        assert!(!archive.target.exists());
        archive.install(b"abc", &cache, &|| Ok(())).unwrap();
        assert!(
            Fetch::from_cache(&home, &cwd)
                .await
                .unwrap()
                .missing
                .is_empty()
        );
        fs::write(&archive.target, "another process").unwrap();
        assert!(archive.install(b"abc", &cache, &|| Ok(())).is_err());
        assert_eq!(fs::read(&archive.target).unwrap(), b"another process");
        fs::remove_file(&archive.target).unwrap();
        for other in [
            lock.replace(CRATES_IO, "git+https://example.com/a"),
            lock.replace("serde", "../bad"),
            lock.replace(sum, &"0".repeat(64)),
            lock.replace(sum, "invalid"),
            format!(
                "{lock}{}",
                lock.replace(CRATES_IO, "registry+https://example.org")
            ),
        ] {
            fs::write(&path, other).unwrap();
            assert!(Fetch::from_cache(&home, &cwd).await.is_none());
        }
        let (tool, _, _) = harness(&f, PermissionDecision::Deny);
        tool.sandbox.set_network_mode(NetworkMode::Auto);
        let op = Operation::Cargo(fetch);
        let web = tool.scoped_http.as_ref().unwrap();
        for command in ["cargo fetch", "cargo fetch --locked", "cargo fetch -q"] {
            let p = prepare(&tool, command).await;
            for level in ApprovalLevel::ALL {
                tool.yolo_mode.set_level(level);
                let policy = tool.public_policy(web, &p, &op);
                assert_eq!(
                    tool.public_allowed(&policy, &op, ReadApproval::Automatic),
                    level.prefers_sandbox_variants()
                );
            }
        }
        fs::write(home.join("config.toml"), "[source.crates-io]").unwrap();
        assert!(!default_registry(&home, &cwd));
    }
}

#[cfg(all(test, target_os = "macos"))]
#[tokio::test]
#[ignore = "requires public crates.io and a disposable CARGO_HOME with the itoa index entry"]
async fn live_verified_crate_download() {
    use super::tests::harness;
    use crate::interaction::PermissionDecision;
    use crate::sandbox::NetworkMode;
    use crate::tool::{ApprovalLevel, Tool, ToolOutput, test_utils::TestFixture};
    let f = TestFixture::new();
    let home = PathBuf::from(std::env::var_os("CARGO_HOME").unwrap());
    assert!(home.join(".bonsai-disposable-cache").is_file());
    let archive = home
        .join("registry/cache")
        .join(SPARSE)
        .join("itoa-1.0.19.crate");
    assert!(!archive.exists());
    let cwd = &f.project_root;
    std::fs::create_dir(cwd.join("src")).unwrap();
    std::fs::write(cwd.join("src/lib.rs"), "").unwrap();
    std::fs::write(cwd.join("Cargo.toml"),"[package]\nname=\"example\"\nversion=\"1.0.0\"\nedition=\"2024\"\n[dependencies]\nitoa=\"=1.0.19\"\n").unwrap();
    std::fs::write(cwd.join("Cargo.lock"),format!("version = 4\n[[package]]\nname = \"example\"\nversion = \"1.0.0\"\ndependencies = [\"itoa\"]\n[[package]]\nname = \"itoa\"\nversion = \"1.0.19\"\nsource = \"{CRATES_IO}\"\nchecksum = \"3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4\"\n")).unwrap();
    let (tool, count, _) = harness(&f, PermissionDecision::Deny);
    tool.yolo_mode.set_level(ApprovalLevel::AutoAccept);
    tool.sandbox.set_network_mode(NetworkMode::Auto);
    for expected in ["Fetched 1 crate", "Fetched 0 crates"] {
        let out = tool
            .execute(serde_json::json!({"command":"cargo fetch --locked","escape_sandbox":true}))
            .await
            .unwrap();
        assert!(
            matches!(out,ToolOutput::UntrustedContext{ref content,..} if content.contains(expected)),
            "{out:?}"
        );
        assert!(tool.sandbox.process_network_denied());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(archive.is_file());
    }
}
