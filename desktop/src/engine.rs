//! Resolve only the agent shipped with this copy of Desktop. An installed CLI
//! may have a different UI and protocol, even if it is first on PATH.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REPAIR: &str = "Reinstall Bonsai Desktop to restore its bundled agent.";

/// Development launchers pass an explicit checkout binary. A packaged app
/// ignores both variables, including when started by an older `bonsai ui`.
pub(super) fn development() -> bool {
    !cfg!(feature = "bundled-agent")
        && (cfg!(debug_assertions) || std::env::var_os("BONSAI_DESKTOP_DEV").is_some())
}

fn bundled_path(executable: &Path) -> Result<PathBuf> {
    let dir = executable
        .parent()
        .context("Missing application directory")?;
    if cfg!(target_os = "linux") {
        // The same layout works in a .deb, an AppImage and a user prefix.
        let prefix = dir.parent().context("Missing application prefix")?;
        Ok(prefix.join("lib/bonsai-desktop/bonsai-agent"))
    } else {
        Ok(dir.join("bonsai-agent"))
    }
}

fn verify(agent: &Path) -> Result<()> {
    let output = Command::new(agent)
        .arg("--version")
        .env("BONSAI_DOTENV", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .with_context(|| format!("Cannot start {}", agent.display()))?;
    let expected = concat!("bonsai ", env!("CARGO_PKG_VERSION"));
    ensure!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == expected,
        "Expected the bundled agent for Desktop {} at {}",
        env!("CARGO_PKG_VERSION"),
        agent.display()
    );
    Ok(())
}

/// Check the pair before each launch, including a new workspace opened after
/// the package manager replaced the files underneath a running Desktop.
pub(super) fn locate() -> Result<PathBuf> {
    if development()
        && let Some(path) = std::env::var_os("BONSAI_BIN")
    {
        return PathBuf::from(path)
            .canonicalize()
            .context("Invalid BONSAI_BIN");
    }
    let agent = bundled_path(&std::env::current_exe()?)?;
    verify(&agent).context(REPAIR)?;
    Ok(agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_path_follows_the_installation() {
        let (app, agent) = if cfg!(target_os = "linux") {
            (
                "/tmp/Home Dir/.local/bin/bonsai-desktop",
                "/tmp/Home Dir/.local/lib/bonsai-desktop/bonsai-agent",
            )
        } else {
            (
                "/tmp/My Apps/Bonsai.app/Contents/MacOS/bonsai-desktop",
                "/tmp/My Apps/Bonsai.app/Contents/MacOS/bonsai-agent",
            )
        };
        assert_eq!(bundled_path(Path::new(app)).unwrap(), Path::new(agent));
    }

    #[test]
    fn missing_or_incompatible_agents_fail_closed() {
        assert!(verify(Path::new("/definitely/not/bonsai-agent")).is_err());
        assert!(verify(Path::new("/usr/bin/true")).is_err());
    }
}
