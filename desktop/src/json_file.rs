//! Small desktop state files. Only a genuinely absent file may start empty.

use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};

pub(crate) fn load<T: Default + DeserializeOwned>(dir: &Path, name: &str) -> Result<T> {
    match std::fs::read(dir.join(name)) {
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("invalid {name}")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("could not read {name}")),
    }
}

/// Startup may continue with an empty view. Updates always reload through [`load`].
pub(crate) fn display<T: Default + DeserializeOwned>(dir: &Path, name: &str) -> T {
    load(dir, name).unwrap_or_else(|error| {
        eprintln!("bonsai-desktop: {error:#}");
        T::default()
    })
}

pub(crate) fn replace(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&bytes)?;
    tmp.persist(dir.join(name))
        .with_context(|| format!("could not replace {name}"))?;
    Ok(())
}
