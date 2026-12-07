//! `bonsai ui`: open the current folder in the installed desktop app.
//!
//! The desktop app is a separate, separately updated product (see
//! `docs/desktop.md`). This module only finds it and hands it the folder and
//! this very CLI, the way `code .` hands a folder to the editor. The app is
//! single-instance, so a running app opens the folder in a new window and the
//! launched copy exits.
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Executable name inside every desktop bundle.
const BINARY: &str = if cfg!(windows) {
    "bonsai-desktop.exe"
} else {
    "bonsai-desktop"
};
/// macOS bundle name, from `productName` in `desktop/tauri.conf.json`.
const MAC_BUNDLE: &str = "Bonsai.app";

const INSTALL_HINT: &str = "The bonsai desktop app is not installed.\n\
Install it from the latest release (https://github.com/strozynskiw/bonsai/releases)\n\
or with `brew install --cask strozynskiw/bonsai/bonsai-desktop`, then run `bonsai ui` again.\n\
Meanwhile `bonsai web` opens the same UI in your browser.";

/// Where an installed app can live, most specific first.
///
/// `BONSAI_DESKTOP` overrides everything; then a copy next to this binary (a
/// development checkout); then the platform install locations; then `PATH`.
fn candidates(
    explicit: Option<OsString>,
    current_exe: &Path,
    home: Option<&Path>,
    path: Option<OsString>,
) -> Vec<PathBuf> {
    if let Some(explicit) = explicit {
        return vec![PathBuf::from(explicit)];
    }
    let mut found = vec![current_exe.with_file_name(BINARY)];
    if cfg!(target_os = "macos") {
        let inner = Path::new(MAC_BUNDLE).join("Contents/MacOS").join(BINARY);
        found.push(Path::new("/Applications").join(&inner));
        if let Some(home) = home {
            found.push(home.join("Applications").join(&inner));
        }
    } else if let Some(home) = home {
        // Where the docs suggest linking the AppImage.
        found.push(home.join(".local/bin").join(BINARY));
    }
    if let Some(path) = path {
        found.extend(std::env::split_paths(&path).map(|dir| dir.join(BINARY)));
    }
    found
}

/// Starts the desktop app on `root` and returns without waiting for it.
///
/// # Errors
/// Fails with install instructions when no app is installed, or when the
/// app cannot be started.
pub(crate) fn open(root: &Path) -> Result<()> {
    let current = std::env::current_exe().context("Cannot locate the bonsai binary")?;
    if let Some(app) = dev_build()? {
        return run_dev(&app, &current, root);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let app = candidates(
        std::env::var_os("BONSAI_DESKTOP"),
        &current,
        home.as_deref(),
        std::env::var_os("PATH"),
    )
    .into_iter()
    .find(|candidate| candidate.is_file());
    let Some(app) = app else {
        bail!("{INSTALL_HINT}");
    };
    let mut command = Command::new(&app);
    command
        .arg(root)
        // The app uses the CLI the user just ran, not whichever is on PATH.
        .env("BONSAI_BIN", &current)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        // Own process group: closing this terminal must not take the app down.
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .spawn()
        .with_context(|| format!("Cannot start {}", app.display()))?;
    eprintln!("Opening {} in the bonsai desktop app", root.display());
    Ok(())
}

/// Debug builds of a source checkout: build `desktop/` incrementally and use
/// it, so `cargo run -- ui` is the whole development loop. Release builds and
/// an explicit `BONSAI_DESKTOP` never take this path.
fn dev_build() -> Result<Option<PathBuf>> {
    if !cfg!(debug_assertions) || std::env::var_os("BONSAI_DESKTOP").is_some() {
        return Ok(None);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("desktop/Cargo.toml");
    if !manifest.is_file() {
        return Ok(None);
    }
    eprintln!("Building the desktop app from {}", manifest.display());
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "--locked", "--manifest-path"])
        .arg(&manifest)
        .status()
        .context("Cannot run cargo to build the desktop app")?;
    ensure!(status.success(), "Building the desktop app failed");
    Ok(Some(manifest.with_file_name("target/debug").join(BINARY)))
}

/// Runs the development app in the foreground with its logs in this
/// terminal; Ctrl+C quits it and stops its servers.
fn run_dev(app: &Path, cli: &Path, root: &Path) -> Result<()> {
    let status = Command::new(app)
        .arg(root)
        .env("BONSAI_BIN", cli)
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("Cannot start {}", app.display()))?;
    ensure!(status.success(), "Desktop app exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_override_is_the_only_candidate() {
        let found = candidates(
            Some("/opt/x/bonsai-desktop".into()),
            Path::new("/bin/bonsai"),
            Some(Path::new("/home/u")),
            Some("/usr/bin".into()),
        );
        assert_eq!(found, vec![PathBuf::from("/opt/x/bonsai-desktop")]);
    }

    #[test]
    fn sibling_comes_first_and_path_last() {
        let found = candidates(
            None,
            Path::new("/dev/target/debug/bonsai"),
            Some(Path::new("/home/u")),
            Some("/usr/bin".into()),
        );
        assert_eq!(found[0], Path::new("/dev/target/debug").join(BINARY));
        assert_eq!(found.last(), Some(&Path::new("/usr/bin").join(BINARY)));
        if cfg!(target_os = "macos") {
            assert!(found.contains(&PathBuf::from(
                "/Applications/Bonsai.app/Contents/MacOS/bonsai-desktop"
            )));
            assert!(found.contains(&PathBuf::from(
                "/home/u/Applications/Bonsai.app/Contents/MacOS/bonsai-desktop"
            )));
        } else {
            assert!(found.contains(&Path::new("/home/u/.local/bin").join(BINARY)));
        }
    }

    #[test]
    fn the_bundle_name_matches_the_desktop_config() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../desktop/tauri.conf.json")).unwrap();
        assert_eq!(
            format!("{}.app", config["productName"].as_str().unwrap()),
            MAC_BUNDLE
        );
        assert_eq!(
            config["mainBinaryName"].as_str().unwrap(),
            BINARY.trim_end_matches(".exe")
        );
    }
}
