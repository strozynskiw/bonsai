//! Consent lives in a bundled local window. The project view can request
//! a review, but cannot select a folder, read this prompt or answer it.
use anyhow::{Context, Result};
use serde::Serialize;
use std::sync::mpsc;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::{Shell, desktop_trust::Decision, projects};

pub(super) const PREFIX: &str = "trust-";
const CLOSED: &str = "This folder is closed.";

#[derive(Debug)]
pub(super) enum Pending {
    Opening(mpsc::Sender<Decision>),
    Review,
}

#[derive(Debug, Serialize)]
pub(super) struct Details {
    folder: String,
    current: Option<Decision>,
    busy: bool,
}

pub(super) fn window_label(label: &str) -> String {
    format!("{PREFIX}{label}")
}

fn show(app: &AppHandle, label: &str) -> Result<()> {
    let name = window_label(label);
    if let Some(window) = app.get_webview_window(&name) {
        window.unminimize()?;
        window.set_focus()?;
    } else {
        WebviewWindowBuilder::new(app, name, WebviewUrl::App("trust.html".into()))
            .title("Bonsai — Workspace trust")
            .theme(Some(tauri::Theme::Dark))
            .background_color(crate::BACKGROUND)
            .inner_size(510., 470.)
            .min_inner_size(400., 400.)
            .center()
            .build()?;
    }
    Ok(())
}

pub(super) fn ask(app: &AppHandle, label: &str) -> Result<Decision> {
    let (answer, replies) = mpsc::channel();
    {
        let shell = app.state::<Shell>();
        let mut open = shell.open.lock().map_err(|_| anyhow::anyhow!(CLOSED))?;
        open.get_mut(label).context(CLOSED)?.trust_prompt = Some(Pending::Opening(answer));
    }
    let handle = app.clone();
    let label = label.to_owned();
    app.run_on_main_thread(move || {
        if let Err(error) = show(&handle, &label) {
            eprintln!("Could not open workspace trust: {error:#}");
            if let Ok(mut open) = handle.state::<Shell>().open.lock()
                && let Some(workspace) = open.get_mut(&label)
            {
                workspace.trust_prompt = None;
            }
        }
    })?;
    replies.recv().context("Workspace trust dialog closed")
}

pub(super) fn review(app: &AppHandle, label: &str) {
    let shell = app.state::<Shell>();
    {
        let Ok(mut open) = shell.open.lock() else {
            return;
        };
        let Some(workspace) = open.get_mut(label) else {
            return;
        };
        if !workspace.ready || workspace.server.is_none() {
            return;
        }
        workspace.trust_prompt = Some(Pending::Review);
    }
    if let Err(error) = show(app, label) {
        cancel(app, label);
        crate::report(app, &format!("Could not open workspace trust. {error}"));
    }
}

/// Closing an unanswered first-run prompt cancels opening that one folder.
/// Dismissing a review leaves the running server and saved choice untouched.
pub(super) fn cancel(app: &AppHandle, label: &str) {
    let shell = app.state::<Shell>();
    {
        let Ok(mut open) = shell.open.lock() else {
            return;
        };
        let pending = open.get_mut(label).and_then(|w| w.trust_prompt.take());
        if !matches!(pending, Some(Pending::Opening(_))) {
            return;
        }
        open.remove(label);
        shell.changed();
    }
    crate::remember_open(app);
    if !crate::has_projects(app) {
        app.exit(0);
    }
}

fn display_path(path: &std::path::Path) -> String {
    // Escape line breaks and directional controls in repository names.
    path.to_string_lossy()
        .chars()
        .flat_map(char::escape_debug)
        .collect()
}

#[tauri::command]
pub(super) async fn workspace_trust(
    window: WebviewWindow,
    decision: Option<Decision>,
) -> Result<Option<Details>, &'static str> {
    let label = window.label().strip_prefix(PREFIX).ok_or(CLOSED)?;
    let shell = window.state::<Shell>();
    let restart = {
        let mut open = shell.open.lock().map_err(|_| CLOSED)?;
        let workspace = open.get_mut(label).ok_or(CLOSED)?;
        let current = match workspace.trust_prompt.as_ref().ok_or(CLOSED)? {
            Pending::Opening(_) => None,
            Pending::Review => Some(workspace.server.as_ref().ok_or(CLOSED)?.trust),
        };
        let busy = projects::busy(workspace);
        let Some(choice) = decision else {
            return Ok(Some(Details {
                folder: display_path(&workspace.path),
                current,
                busy,
            }));
        };
        if busy && current.is_some() && current != Some(choice) {
            return Err("Finish running tasks and pending approvals before changing trust.");
        }
        match workspace.trust_prompt.take().ok_or(CLOSED)? {
            Pending::Opening(sender) => {
                sender.send(choice).map_err(|_| CLOSED)?;
                None
            }
            Pending::Review => (current != Some(choice)).then_some(choice),
        }
    };
    let handle = window.app_handle().clone();
    let label = label.to_owned();
    window
        .run_on_main_thread(move || {
            if let Some(dialog) = handle.get_webview_window(&window_label(&label)) {
                let _ = dialog.destroy();
            }
            if let Some(choice) = restart {
                reopen(&handle, &label, choice);
            }
        })
        .map_err(|_| CLOSED)?;
    Ok(None)
}

fn reopen(app: &AppHandle, label: &str, choice: Decision) {
    let shell = app.state::<Shell>();
    let Some(view) = app.get_webview(label) else {
        return;
    };
    let path = {
        let Ok(open) = shell.open.lock() else { return };
        let Some(workspace) = open.get(label) else {
            return;
        };
        workspace.path.clone()
    };
    if view.close().is_err() {
        crate::report(
            app,
            "Could not reopen the folder. Workspace trust has not changed.",
        );
        return;
    }
    if let Some(server) = shell.take_server(label) {
        crate::launch(
            app,
            path,
            projects::Destination::Resume,
            Some((server, choice)),
        );
        crate::tray::refresh(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_shows_control_characters_instead_of_reordering_the_prompt() {
        let path = std::path::Path::new("/tmp/a\nb\u{202e}c");
        assert_eq!(display_path(path), "/tmp/a\\nb\\u{202e}c");
    }
}
