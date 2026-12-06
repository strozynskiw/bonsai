//! Finding the installed `bonsai` CLI, which is the only engine the app uses.
//!
//! The desktop app never bundles its own engine: two engines of different
//! versions would migrate the same `~/.bonsai` database and fight over updates.
//! Apps started from Finder, a dock or a desktop launcher do not inherit the
//! login shell's `PATH`, so discovery asks the login shell first and then falls
//! back to the locations the official installers use.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Name of the CLI binary.
const ENGINE: &str = if cfg!(windows) {
    "bonsai.exe"
} else {
    "bonsai"
};

/// How to install the CLI, shown when no engine can be found.
pub const INSTALL_HINT: &str = "Install the bonsai CLI first, then reopen the app:\n\n  \
brew install strozynskiw/bonsai/bonsai\n\nor\n\n  \
curl -fsSL https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.sh | sh";

/// A located engine binary and the version it reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    pub path: PathBuf,
    pub version: String,
}

/// Locates the engine.
///
/// Order: `BONSAI_BIN` (set by `bonsai ui`, so the app always uses the CLI the
/// user just ran), the login shell's `PATH`, then the default install
/// locations of install.sh, Homebrew and cargo.
///
/// # Errors
/// Fails when no candidate exists or none answers `--version`.
pub fn locate() -> Result<Engine> {
    let explicit = std::env::var_os("BONSAI_BIN").map(PathBuf::from);
    if let Some(path) = &explicit {
        return probe(path).with_context(|| format!("BONSAI_BIN={} is not usable", path.display()));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let candidates = login_shell_lookup()
        .into_iter()
        .chain(search_path(std::env::var_os("PATH")))
        .chain(default_locations(home.as_deref()));
    for candidate in candidates {
        if let Ok(engine) = probe(&candidate) {
            return Ok(engine);
        }
    }
    bail!("The bonsai CLI was not found.\n\n{INSTALL_HINT}")
}

/// Runs `<path> --version` and parses `bonsai X.Y.Z`.
fn probe(path: &Path) -> Result<Engine> {
    if !path.is_file() {
        bail!("{} does not exist", path.display());
    }
    let output = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .with_context(|| format!("could not run {}", path.display()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version =
        parse_version(&text).with_context(|| format!("{} is not a bonsai CLI", path.display()))?;
    Ok(Engine {
        path: path.canonicalize().unwrap_or_else(|_| path.to_owned()),
        version,
    })
}

fn parse_version(output: &str) -> Option<String> {
    let version = output.trim().strip_prefix("bonsai ")?;
    let valid = !version.is_empty()
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    valid.then(|| version.to_owned())
}

/// Asks the user's login shell where `bonsai` is, which honours whatever the
/// shell profile adds to `PATH` (for example `~/.bonsai/env`).
fn login_shell_lookup() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| OsString::from("/bin/sh"));
    let output = Command::new(shell)
        .args(["-lc", "command -v bonsai"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout);
    let path = path.lines().last()?.trim();
    path.starts_with('/').then(|| PathBuf::from(path))
}

fn search_path(path: Option<OsString>) -> Vec<PathBuf> {
    path.map(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(ENGINE))
            .collect()
    })
    .unwrap_or_default()
}

/// Where install.sh (`~/.local/bin`), Homebrew and cargo put the CLI.
fn default_locations(home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = home {
        paths.push(home.join(".local/bin").join(ENGINE));
        paths.push(home.join(".cargo/bin").join(ENGINE));
    }
    paths.push(PathBuf::from("/opt/homebrew/bin").join(ENGINE));
    paths.push(PathBuf::from("/usr/local/bin").join(ENGINE));
    paths.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin").join(ENGINE));
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_output_is_parsed() {
        assert_eq!(parse_version("bonsai 0.7.4\n").as_deref(), Some("0.7.4"));
        assert_eq!(
            parse_version("bonsai 1.0.0-rc.1").as_deref(),
            Some("1.0.0-rc.1")
        );
        assert_eq!(parse_version("other 1.0.0"), None);
        assert_eq!(parse_version("bonsai "), None);
        assert_eq!(parse_version("bonsai 1.0; rm -rf"), None);
    }

    #[test]
    fn installer_locations_come_first_in_the_fallbacks() {
        let paths = default_locations(Some(Path::new("/home/u")));
        assert_eq!(paths[0], PathBuf::from("/home/u/.local/bin").join(ENGINE));
        assert!(paths.contains(&PathBuf::from("/opt/homebrew/bin").join(ENGINE)));
    }

    #[test]
    fn a_missing_explicit_engine_is_an_error() {
        assert!(probe(Path::new("/definitely/not/bonsai")).is_err());
    }
}
