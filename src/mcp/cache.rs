//! Tool metadata only: credentials and transport configuration never enter the cache.
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};

use crate::config::{ConfigSource, McpServerConfig};

const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Inventory {
    pub(super) path: PathBuf,
    pub(super) tools: Vec<Tool>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    tools: Vec<Tool>,
}

pub(super) fn path(
    home: &Path,
    root: &Path,
    name: &str,
    config: &McpServerConfig,
    source: ConfigSource,
) -> PathBuf {
    // Hash the full config (including policy and allowlist) and workspace,
    // without persisting any of its possibly secret header/env values.
    let identity = format!("{root:?}\0{name}\0{source:?}\0{config:?}");
    home.join("mcp-tools").join(format!(
        "{}.json",
        blake3::hash(identity.as_bytes()).to_hex()
    ))
}

pub(super) fn load(path: PathBuf) -> Option<Inventory> {
    let file = std::fs::File::open(&path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let snapshot: Snapshot = serde_json::from_slice(&bytes).ok()?;
    (snapshot.version == 1).then_some(Inventory {
        path,
        tools: snapshot.tools,
    })
}

pub(super) fn save(path: &Path, tools: &[Tool]) -> Result<()> {
    let body = serde_json::to_string(&Snapshot {
        version: 1,
        tools: tools.to_vec(),
    })?;
    if body.len() as u64 > MAX_BYTES {
        anyhow::bail!("MCP tool inventory exceeds cache limit");
    }
    crate::resource::repository::write_text(
        path,
        &body,
        crate::resource::repository::WriteMode::Upsert,
    )?;
    Ok(())
}
