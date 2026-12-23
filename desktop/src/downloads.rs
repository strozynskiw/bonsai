//! Files the page saves, such as transcript and plan exports.
//!
//! The webview writes them to the Downloads folder under a free name, without
//! any interface of its own. Tell the page where each file went, or that it
//! was not saved.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::Result;
use tauri::{Url, Webview, webview::DownloadEvent};

/// Handles the downloads of the project view on `origin`.
///
/// # Errors
///
/// Returns an error if `origin` is not a URL.
pub(crate) fn handler(
    origin: &str,
) -> Result<impl Fn(Webview, DownloadEvent<'_>) -> bool + Send + Sync + 'static> {
    let home = origin.parse::<Url>()?.origin();
    let origin = serde_json::to_string(origin)?;
    // macOS names the destination only when the download starts.
    let started = Mutex::new(HashMap::<Url, PathBuf>::new());
    Ok(move |view: Webview, event: DownloadEvent<'_>| {
        let tell = |path: Option<PathBuf>, saved: bool| {
            if let Ok(script) = report(&origin, path, saved) {
                let _ = view.eval(script);
            }
        };
        match event {
            DownloadEvent::Requested { url, destination } => {
                if let Ok(mut started) = started.lock() {
                    started.insert(url, destination.clone());
                }
                // Without its folder, WebKit neither finishes nor fails.
                if !folder_ready(destination) {
                    tell(Some(destination.clone()), false);
                    return false;
                }
            }
            DownloadEvent::Finished { url, path, success } => {
                let requested = started.lock().ok().and_then(|mut all| all.remove(&url));
                // WebKitGTK reports every project's downloads to every view.
                if url.origin() == home {
                    tell(path.or(requested), success);
                }
            }
            _ => {}
        }
        true
    })
}

/// Creates the folder for `file` when it is missing, as in a new account.
fn folder_ready(file: &Path) -> bool {
    file.parent()
        .is_some_and(|folder| std::fs::create_dir_all(folder).is_ok())
}

/// The call that shows the result, bound to the page's `origin` (a JSON string).
fn report(origin: &str, path: Option<PathBuf>, saved: bool) -> Result<String> {
    let path = serde_json::to_string(&path.map(|path| path.display().to_string()))?;
    Ok(format!(
        "if (location.origin === {origin}) window.__BONSAI_DESKTOP__?.downloaded?.({path}, {saved})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_are_origin_bound_and_escaped() -> Result<()> {
        let origin = r#""http://127.0.0.1:1""#;
        assert_eq!(
            report(origin, Some(PathBuf::from(r#"/a "b"/c.md"#)), true)?,
            r#"if (location.origin === "http://127.0.0.1:1") window.__BONSAI_DESKTOP__?.downloaded?.("/a \"b\"/c.md", true)"#
        );
        assert!(report(origin, None, false)?.ends_with("downloaded?.(null, false)"));
        Ok(())
    }

    #[test]
    fn a_missing_folder_is_created_and_an_unusable_one_is_refused() -> Result<()> {
        let home = tempfile::tempdir()?;
        assert!(folder_ready(&home.path().join("Downloads/a.md")));
        assert!(home.path().join("Downloads").is_dir());
        std::fs::write(home.path().join("file"), "")?;
        assert!(!folder_ready(&home.path().join("file/a.md")));
        Ok(())
    }
}
