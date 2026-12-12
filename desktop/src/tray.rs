//! Best-effort shell controls. A missing tray host or a shortcut conflict
//! must never prevent the workspace from opening.
use tauri::{
    AppHandle, Manager, Wry,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::{Shell, attention::focus};

const TRAY: &str = "bonsai-tray";
const SHOW: &str = "show-bonsai";
const WAITING: &str = "show-waiting";

struct Status(MenuItem<Wry>);
struct FolderItem(MenuItem<Wry>);

pub(super) fn folder_item(app: &AppHandle) -> tauri::Result<MenuItem<Wry>> {
    let item = MenuItem::with_id(
        app,
        WAITING,
        "Open Waiting Session",
        false,
        Some("CmdOrCtrl+Shift+J"),
    )?;
    app.manage(FolderItem(item.clone()));
    Ok(item)
}

pub(super) fn menu_event(app: &AppHandle, event: &tauri::menu::MenuEvent) {
    if event.id() == SHOW {
        activate(app, false);
    }
    if event.id() == WAITING {
        activate(app, true);
    }
}

pub(super) struct ShortcutRegistered;

fn shortcut(app: &AppHandle) -> anyhow::Result<()> {
    // The Linux backend registers through X11. Without a display its
    // worker can exit before registration and still report success.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_none_or(|display| display.is_empty()) {
        anyhow::bail!("the global shortcut needs an X11 display");
    }
    app.plugin(tauri_plugin_global_shortcut::Builder::new().build())?;
    app.global_shortcut()
        .on_shortcut("CommandOrControl+Alt+B", |app, _, event| {
            if event.state == ShortcutState::Pressed {
                activate(app, false);
            }
        })?;
    app.manage(ShortcutRegistered);
    Ok(())
}

pub(super) fn setup(app: &AppHandle) {
    let title = match shortcut(app) {
        Ok(()) if cfg!(target_os = "macos") => "Show Bonsai    ⌥⌘B",
        Ok(()) => "Show Bonsai    Ctrl+Alt+B",
        Err(error) => {
            eprintln!("bonsai-desktop: global shortcut unavailable: {error}");
            "Show Bonsai"
        }
    };
    if let Err(error) = install(app, title) {
        eprintln!("bonsai-desktop: tray unavailable: {error}");
    }
}

fn install(app: &AppHandle, title: &str) -> anyhow::Result<()> {
    let Some(icon) = app.default_window_icon() else {
        return Ok(());
    };
    let show = MenuItem::with_id(app, SHOW, title, true, None::<&str>)?;
    let waiting = MenuItem::with_id(app, WAITING, status(0), false, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &waiting])?;
    TrayIconBuilder::with_id(TRAY)
        .icon(icon.clone())
        .menu(&menu)
        .tooltip("Bonsai")
        .build(app)?;
    app.manage(Status(waiting));
    Ok(())
}

fn status(count: u64) -> String {
    match count {
        0 => "No sessions waiting".into(),
        1 => "Open waiting session".into(),
        n => format!("Open waiting session ({n} waiting)"),
    }
}

// Choose the last focused workspace, without changing its current session
// unless the user explicitly chose the waiting-session menu item.
fn activate(app: &AppHandle, waiting: bool) {
    let target = app.state::<Shell>().open.lock().ok().and_then(|open| {
        open.iter()
            .filter(|(_, w)| w.server.is_some() && (!waiting || w.waiting.1.is_some()))
            .max_by_key(|(_, w)| w.focused)
            .map(|(label, w)| (label.clone(), if waiting { w.waiting.1 } else { None }))
    });
    if let Some((label, id)) = target {
        focus(app, &label, id, None);
    }
}

pub(super) fn refresh(app: &AppHandle) {
    let Ok(count) = app
        .state::<Shell>()
        .open
        .lock()
        .map(|open| open.values().map(|w| u64::from(w.waiting.0)).sum::<u64>())
    else {
        return;
    };
    if let Some(item) = app.try_state::<FolderItem>() {
        let _ = item.0.set_enabled(count > 0);
    }
    let Some(item) = app.try_state::<Status>() else {
        return;
    };
    let text = status(count);
    let _ = item.0.set_text(&text);
    let _ = item.0.set_enabled(count > 0);
    if let Some(tray) = app.tray_by_id(TRAY) {
        let _ = tray.set_title((count > 0).then(|| count.to_string()));
        let _ = tray.set_tooltip(Some(format!("Bonsai — {text}")));
    }
}
