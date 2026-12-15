//! One pending prompt per local setup window. The remote workspace
//! webview never receives this capability or any provider credentials.
use std::sync::mpsc;

use anyhow::{Context, Result};
use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::Shell;

pub(super) const PREFIX: &str = "setup-";

pub(super) fn window_label(label: &str) -> String {
    format!("{PREFIX}{label}")
}

#[derive(Debug)]
pub(super) struct Pending {
    prompt: Value,
    answer: mpsc::Sender<Result<Value>>,
}

pub(super) fn ask(app: &AppHandle, label: &str, mut prompt: Value) -> Result<Value> {
    let (answer, replies) = mpsc::channel();
    {
        let shell = app.state::<Shell>();
        let mut open = shell
            .open
            .lock()
            .map_err(|_| anyhow::anyhow!("state poisoned"))?;
        let workspace = open.get_mut(label).context("Folder closed")?;
        prompt["folder"] = crate::folder_name(&workspace.path).into();
        workspace.setup = Some(Pending { prompt, answer });
    }
    let handle = app.clone();
    let label = label.to_owned();
    app.run_on_main_thread(move || {
        if let Err(error) = show(&handle, &label)
            && let Ok(mut open) = handle.state::<Shell>().open.lock()
            && let Some(pending) = open.get_mut(&label).and_then(|w| w.setup.take())
        {
            let _ = pending.answer.send(Err(error));
        }
    })?;
    replies.recv().context("Folder closed")?
}

fn show(app: &AppHandle, label: &str) -> Result<()> {
    let name = window_label(label);
    if let Some(window) = app.get_webview_window(&name) {
        window.eval("window.refreshSetup?.()")?;
    } else {
        WebviewWindowBuilder::new(app, name, WebviewUrl::App("setup.html".into()))
            .initialization_script(include_str!(
                "../../src/server/ui/assets/provider-fields.js"
            ))
            .title("Connect a provider")
            .theme(Some(tauri::Theme::Dark))
            .background_color(crate::BACKGROUND)
            .inner_size(464., 550.)
            .min_inner_size(380., 360.)
            .center()
            .build()?;
    }
    Ok(())
}

// Removing an unanswered prompt drops its sender and wakes the server worker.
// Closing a completed dialog must leave the new project intact.
pub(super) fn cancel(app: &AppHandle, label: &str) {
    let shell = app.state::<Shell>();
    {
        let Ok(mut open) = shell.open.lock() else {
            return;
        };
        if !open.get(label).is_some_and(|w| w.setup.is_some()) {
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

#[tauri::command]
pub(super) fn provider_setup(
    window: WebviewWindow,
    reply: Option<Value>,
) -> Result<Option<Value>, &'static str> {
    const CLOSED: &str = "This folder is closed.";
    let label = window.label().strip_prefix(PREFIX).ok_or(CLOSED)?;
    let shell = window.state::<Shell>();
    let mut open = shell.open.lock().map_err(|_| CLOSED)?;
    let workspace = open.get_mut(label).ok_or(CLOSED)?;
    if let Some(reply) = reply {
        let pending = workspace.setup.take().ok_or(CLOSED)?;
        pending.answer.send(Ok(reply)).map_err(|_| CLOSED)?;
        return Ok(None);
    }
    Ok(workspace.setup.as_ref().map(|setup| setup.prompt.clone()))
}
