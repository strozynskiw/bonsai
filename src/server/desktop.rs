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
    if let Some(app) = source_build(&current)? {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceProfile {
    Dev,
    Release,
    Fast,
}
impl SourceProfile {
    fn directory(self) -> &'static str {
        match self {
            Self::Dev => "debug",
            Self::Release => "release",
            Self::Fast => "fast",
        }
    }
    fn cargo_name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Release => "release",
            Self::Fast => "fast",
        }
    }
}

/// Only binaries in this checkout's build output bootstrap a matching GUI.
/// Installed copies retain the ordinary app-discovery path.
fn source_profile(current: &Path, target: &Path) -> Option<SourceProfile> {
    let relative = current.strip_prefix(target).ok()?;
    relative
        .components()
        .find_map(|part| match part.as_os_str().to_str()? {
            "debug" => Some(SourceProfile::Dev),
            "release" => Some(SourceProfile::Release),
            "fast" => Some(SourceProfile::Fast),
            _ => None,
        })
}

/// Source builds, including `cargo run --release ui`, build the desktop crate
/// with the same profile before launching it with this CLI.
fn source_build(current: &Path) -> Result<Option<PathBuf>> {
    if std::env::var_os("BONSAI_DESKTOP").is_some() {
        return Ok(None);
    }
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    let custom_target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                Ok(path)
            } else {
                std::env::current_dir().map(|cwd| cwd.join(path))
            }
        })
        .transpose()?;
    let target = custom_target
        .clone()
        .unwrap_or_else(|| checkout.join("target"));
    let target = target.canonicalize().unwrap_or(target);
    let Some(profile) = source_profile(current, &target) else {
        return Ok(None);
    };
    let manifest = checkout.join("desktop/Cargo.toml");
    if !manifest.is_file() {
        return Ok(None);
    }
    eprintln!(
        "Building the desktop app ({}) from {}",
        profile.cargo_name(),
        manifest.display()
    );
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args([
            "build",
            "--locked",
            "--profile",
            profile.cargo_name(),
            "--manifest-path",
        ])
        .arg(&manifest)
        .status()
        .context("Cannot run cargo to build the desktop app")?;
    ensure!(status.success(), "Building the desktop app failed");
    let desktop_target = custom_target.unwrap_or_else(|| checkout.join("desktop/target"));
    Ok(Some(desktop_target.join(profile.directory()).join(BINARY)))
}

/// Runs the development app in the foreground with its logs in this
/// terminal; Ctrl+C quits it and stops its servers.
fn run_dev(app: &Path, cli: &Path, root: &Path) -> Result<()> {
    let status = Command::new(app)
        .arg(root)
        .env("BONSAI_BIN", cli)
        .env("BONSAI_DESKTOP_DEV", "1")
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
    fn checkout_builds_select_the_matching_desktop_profile() {
        let target = Path::new("/repo/target");
        for (path, expected) in [
            ("debug/bonsai", SourceProfile::Dev),
            ("release/bonsai", SourceProfile::Release),
            ("fast/bonsai", SourceProfile::Fast),
            (
                "aarch64-apple-darwin/release/bonsai",
                SourceProfile::Release,
            ),
            ("debug/build/bonsai/hash/out/bonsai", SourceProfile::Dev),
        ] {
            assert_eq!(source_profile(&target.join(path), target), Some(expected));
        }
        assert_eq!(
            source_profile(Path::new("/home/user/.cargo/bin/bonsai"), target),
            None
        );
        assert_eq!(
            source_profile(Path::new("/repo/target/local-install/bin/bonsai"), target),
            None
        );
    }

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
