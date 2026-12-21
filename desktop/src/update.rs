//! Signed self-update for the desktop app.
//!
//! Releases ship the app's updater bundles and a `latest.json` next to the
//! CLI's signed manifest. Like `bonsai update`, the newest non-draft release
//! wins, including prereleases, so the app and the CLI follow one channel.
//! The updater verifies every bundle against the minisign public key baked
//! into official builds; builds without that key never update themselves.

use anyhow::{Context, Result};
use serde::Deserialize;
use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_updater::UpdaterExt;

const RELEASES_API: &str = "https://api.github.com/repos/strozynskiw/bonsai/releases?per_page=30";
const MANIFEST: &str = "latest.json";

/// Public key official release builds embed; `None` in source builds.
pub const PUBKEY: Option<&str> = option_env!("BONSAI_DESKTOP_UPDATER_PUBKEY");

#[derive(Debug, Deserialize)]
struct Release {
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// The `latest.json` of the newest published release that has one.
fn manifest_url(releases: &[Release]) -> Option<&str> {
    releases
        .iter()
        .filter(|release| !release.draft)
        .find_map(|release| {
            release
                .assets
                .iter()
                .find(|asset| asset.name == MANIFEST)
                .map(|asset| asset.browser_download_url.as_str())
        })
}

async fn newest_manifest() -> Result<Option<tauri::Url>> {
    // reqwest is built without a bundled TLS provider; use the same ring
    // provider tauri-plugin-updater installs, whichever of the two asks
    // first. rustls 0.23.48 deprecates it for lacking post-quantum key
    // exchange; switch both together once the updater moves off ring.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    }
    let releases: Vec<Release> = reqwest::Client::builder()
        .user_agent(concat!("bonsai-desktop/", env!("CARGO_PKG_VERSION")))
        .build()?
        .get(RELEASES_API)
        .header("accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    manifest_url(&releases)
        .map(|url| url.parse().context("release manifest URL is invalid"))
        .transpose()
}

/// Checks for a newer app in the background and offers to install it.
pub fn spawn_check(app: AppHandle) {
    // Linux native packages belong to the system package manager. The
    // generic Linux updater feed contains AppImages and cannot update a DEB.
    if PUBKEY.is_none()
        || (cfg!(target_os = "linux")
            && !matches!(
                tauri::utils::platform::bundle_type(),
                Some(tauri::utils::config::BundleType::AppImage)
            ))
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if let Err(error) = check(&app).await {
            eprintln!("bonsai-desktop: update check failed: {error:#}");
        }
    });
}

async fn check(app: &AppHandle) -> Result<()> {
    let Some(endpoint) = newest_manifest().await? else {
        return Ok(());
    };
    let Some(update) = app
        .updater_builder()
        .endpoints(vec![endpoint])?
        .build()?
        .check()
        .await?
    else {
        return Ok(());
    };
    let version = update.version.clone();
    let handle = app.clone();
    app.dialog()
        .message(format!(
            "Bonsai Desktop {version} is available (you have {}).\n\nRestarting can interrupt running tasks. Choose Later to finish your work first.\n\nThe app and its bundled agent will update together.",
            env!("CARGO_PKG_VERSION")
        ))
        .title("Update available")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Update and restart".into(),
            "Later".into(),
        ))
        .show(move |accepted| {
            if !accepted {
                return;
            }
            tauri::async_runtime::spawn(async move {
                match update.download_and_install(|_, _| {}, || {}).await {
                    Ok(()) => handle.restart(),
                    Err(error) => eprintln!("bonsai-desktop: update failed: {error:#}"),
                }
            });
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(draft: bool, assets: &[&str]) -> Release {
        Release {
            draft,
            assets: assets
                .iter()
                .map(|name| Asset {
                    name: (*name).to_owned(),
                    browser_download_url: format!("https://example.test/{name}"),
                })
                .collect(),
        }
    }

    #[test]
    fn newest_published_release_with_a_manifest_wins() {
        let releases = [
            release(true, &[MANIFEST]),
            release(false, &["bonsai.tar.gz"]),
            release(false, &[MANIFEST]),
        ];
        assert_eq!(
            manifest_url(&releases),
            Some("https://example.test/latest.json")
        );
        assert_eq!(manifest_url(&releases[..2]), None);
    }
}
