//! bonsai desktop: a native window per workspace around the built-in web UI.
//!
//! The app owns no agent logic. For each opened folder it starts
//! `bonsai serve` with the installed CLI ([`engine`]), reads the scoped token
//! from the file the server names ([`server`]), and opens a window on the
//! server's own origin with the token handed over by an origin-bound native
//! initialization script. The page consumes and deletes
//! `window.__BONSAI_SHELL_TOKEN__`, so the token never reaches a URL, storage
//! or a paste dialog.
//!
//! Launch: `bonsai ui` (opens the current folder), the app icon (reopens the
//! last folder or asks for one), or `bonsai-desktop [FOLDER]`. A second launch
//! hands its folder to the running app instead of starting another one.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod attention;
mod engine;
mod recent;
mod server;
mod tray;
mod update;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::window::Color;
use tauri::{
    AppHandle, Manager, RunEvent, Theme, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use engine::Engine;
use recent::Recent;
use server::Server;

const OPEN_FOLDER: &str = "open-folder";
const WORKSPACE_PREFIX: &str = "workspace-";

/// Open workspaces by window label, plus the engine resolved once per run.
#[derive(Debug, Default)]
struct Shell {
    engine: Mutex<Option<Engine>>,
    open: Mutex<HashMap<String, Workspace>>,
    stopping: Mutex<Vec<std::thread::JoinHandle<()>>>,
    next: AtomicU64,
}

#[derive(Debug)]
struct Workspace {
    path: PathBuf,
    server: Option<Server>,
    focused: u64,
    waiting: (u32, Option<u64>),
    alerts: attention::Preferences,
}

impl Shell {
    fn engine(&self) -> Result<Engine> {
        let mut slot = self
            .engine
            .lock()
            .map_err(|_| anyhow::anyhow!("state poisoned"))?;
        if let Some(engine) = slot.as_ref() {
            return Ok(engine.clone());
        }
        let engine = engine::locate()?;
        *slot = Some(engine.clone());
        Ok(engine)
    }

    fn label_for(&self, path: &Path) -> Option<String> {
        self.open
            .lock()
            .ok()?
            .iter()
            .find_map(|(label, workspace)| (workspace.path == path).then(|| label.clone()))
    }

    fn take_server(&self, label: &str) -> Option<Server> {
        self.open.lock().ok()?.remove(label)?.server
    }

    fn stopping(&self) -> std::sync::MutexGuard<'_, Vec<std::thread::JoinHandle<()>>> {
        self.stopping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Window destruction can immediately precede application exit. Keep the
    // worker until it has interrupted and reaped its server, even on the last
    // window. Other workspaces remain responsive during the grace period.
    fn stop(&self, server: Server) {
        let mut stopping = self.stopping();
        stopping.retain(|worker| !worker.is_finished());
        stopping.push(std::thread::spawn(move || server.stop()));
    }

    fn shutdown(&self) {
        let open = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .filter_map(|(_, w)| w.server)
            .collect::<Vec<_>>();
        for server in open {
            self.stop(server);
        }
        let workers = std::mem::take(&mut *self.stopping());
        for worker in workers {
            let _ = worker.join();
        }
    }
}

/// The folder named on a command line, resolved against that launch's cwd.
/// Ignores flags such as the `-psn_…` macOS may pass.
fn workspace_arg(args: &[String], cwd: &Path) -> Option<PathBuf> {
    args.iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .map(|arg| cwd.join(arg))
}

/// A script that hands the token to the page only on the server's origin.
fn initialization_script(origin: &str, token: &str, shortcut: bool) -> Result<String> {
    let origin = serde_json::to_string(origin)?;
    let token = serde_json::to_string(token)?;
    Ok(format!(
        "if (window.location.origin === {origin}) {{
            window.__BONSAI_SHELL_TOKEN__ = {token};
            window.__BONSAI_DESKTOP__ = {{
                shortcut: {shortcut},
                promptTargets: true,
                testAlert: true,
                send: event => window.__TAURI_INTERNALS__.invoke('attention', {{event}})
            }};
        }}"
    ))
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Opens `path` in its own window, or focuses the window that has it.
fn open_workspace(app: &AppHandle, path: &Path) {
    let path = match path.canonicalize() {
        Ok(path) if path.is_dir() => path,
        _ => {
            report(app, &format!("{} is not a folder.", path.display()));
            return;
        }
    };
    let shell = app.state::<Shell>();
    if let Some(label) = shell.label_for(&path)
        && let Some(window) = app.get_webview_window(&label)
    {
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
    let n = shell.next.fetch_add(1, Ordering::Relaxed);
    let label = format!("{WORKSPACE_PREFIX}{n}");
    let loading = format!("loading-{n}");
    let alerts = app
        .path()
        .app_config_dir()
        .ok()
        .map(|dir| attention::load(&dir, &path))
        .unwrap_or_default();
    if let Ok(mut open) = shell.open.lock() {
        open.insert(
            label.clone(),
            Workspace {
                path: path.clone(),
                server: None,
                focused: n,
                waiting: (0, None),
                alerts,
            },
        );
    }
    let _ = chrome(WebviewWindowBuilder::new(
        app,
        &loading,
        WebviewUrl::App("index.html".into()),
    ))
    .title(format!("bonsai — opening {}", folder_name(&path)))
    .inner_size(380.0, 240.0)
    .resizable(false)
    .center()
    .build();

    let app = app.clone();
    std::thread::spawn(move || {
        let started = app
            .state::<Shell>()
            .engine()
            .and_then(|engine| Server::start(&engine.path, &path));
        let opener = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(window) = opener.get_webview_window(&loading) {
                let _ = window.close();
            }
            let shell = opener.state::<Shell>();
            let result = started.and_then(|server| {
                if let Err(error) = build_window(&opener, &label, &path, &server) {
                    shell.stop(server);
                    return Err(error);
                }
                let unclaimed = match shell.open.lock() {
                    Ok(mut open) => match open.get_mut(&label) {
                        Some(slot) => {
                            slot.server = Some(server);
                            None
                        }
                        None => Some(server),
                    },
                    Err(_) => Some(server),
                };
                if let Some(server) = unclaimed {
                    shell.stop(server);
                }
                Ok(())
            });
            match result {
                Ok(()) => {
                    if let Ok(dir) = opener.path().app_config_dir() {
                        Recent::remember(&dir, &path);
                    }
                }
                Err(error) => {
                    if let Some(server) = shell.take_server(&label) {
                        shell.stop(server);
                    }
                    report(
                        &opener,
                        &format!("Could not open {}.\n\n{error:#}", path.display()),
                    );
                }
            }
        });
    });
}

/// The UI's background, so windows never flash white while loading.
const BACKGROUND: Color = Color(14, 17, 14, 255);

/// Dark native chrome that blends into the UI: on macOS the title bar takes
/// the window's own background instead of the system grey.
fn chrome<'a, M: Manager<Wry>>(
    builder: WebviewWindowBuilder<'a, Wry, M>,
) -> WebviewWindowBuilder<'a, Wry, M> {
    let builder = builder
        .theme(Some(Theme::Dark))
        .background_color(BACKGROUND);
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Transparent);
    builder
}

fn build_window(app: &AppHandle, label: &str, path: &Path, server: &Server) -> Result<()> {
    // No wildcard loopback permissions: each server has its own ephemeral
    // port, unique window label and a single app command.
    app.add_capability(
        tauri::ipc::CapabilityBuilder::new(format!("attention-{label}"))
            .local(false)
            .window(label)
            .remote(format!("{}/*", server.origin))
            .permission("allow-attention"),
    )?;
    let url = format!("{}/", server.origin).parse()?;
    chrome(WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::External(url),
    ))
    .title(format!("bonsai — {}", folder_name(path)))
    .inner_size(1360.0, 860.0)
    .min_inner_size(720.0, 480.0)
    .initialization_script(initialization_script(
        &server.origin,
        &server.token,
        app.try_state::<tray::ShortcutRegistered>().is_some(),
    )?)
    .build()
    .context("could not open the window")?;
    Ok(())
}

/// Shows an error; quits afterwards when no workspace window is left.
fn report(app: &AppHandle, message: &str) {
    eprintln!("bonsai-desktop: {message}");
    let handle = app.clone();
    app.dialog()
        .message(message)
        .title("bonsai")
        .kind(MessageDialogKind::Error)
        .show(move |_| {
            if !has_workspace_window(&handle) {
                handle.exit(1);
            }
        });
}

fn has_workspace_window(app: &AppHandle) -> bool {
    app.webview_windows()
        .keys()
        .any(|label| label.starts_with(WORKSPACE_PREFIX) || label.starts_with("loading-"))
}

/// Asks for a folder; quitting when cancelled with nothing else open.
fn pick_folder(app: &AppHandle) {
    let handle = app.clone();
    app.dialog()
        .file()
        .set_title("Open a folder in bonsai")
        .pick_folder(
            move |folder| match folder.and_then(|folder| folder.into_path().ok()) {
                Some(path) => open_workspace(&handle, &path),
                None if !has_workspace_window(&handle) => handle.exit(0),
                None => {}
            },
        );
}

fn menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::default(app)?;
    let open = MenuItem::with_id(app, OPEN_FOLDER, "Open Folder…", true, Some("CmdOrCtrl+O"))?;
    let waiting = tray::folder_item(app)?;
    let file = Submenu::with_items(app, "Folder", true, &[&open, &waiting])?;
    let position = if cfg!(target_os = "macos") { 1 } else { 0 };
    menu.insert(&file, position)?;
    Ok(menu)
}

fn main() -> Result<()> {
    let mut builder = tauri::Builder::default();
    // Must be first: a second launch forwards its folder and exits. Debug
    // builds and BONSAI_DESKTOP_DEV runs skip it. They share the installed
    // app's identifier, so a running installed app would otherwise take
    // over the launch and open the folder with its own, older CLI.
    if !cfg!(debug_assertions) && std::env::var_os("BONSAI_DESKTOP_DEV").is_none() {
        builder =
            builder.plugin(tauri_plugin_single_instance::init(
                |app, args, cwd| match workspace_arg(&args, Path::new(&cwd)) {
                    Some(path) => open_workspace(app, &path),
                    None => pick_folder(app),
                },
            ));
    }
    builder = builder.plugin(tauri_plugin_dialog::init());
    if let Some(pubkey) = update::PUBKEY {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().pubkey(pubkey).build());
    }

    let app = builder
        .manage(Shell::default())
        .invoke_handler(tauri::generate_handler![attention::attention])
        .menu(menu)
        .on_menu_event(|app, event| {
            if event.id() == OPEN_FOLDER {
                pick_folder(app);
            } else {
                tray::menu_event(app, &event);
            }
        })
        .on_window_event(|window, event| {
            if !window.label().starts_with(WORKSPACE_PREFIX) {
                return;
            }
            let shell = window.state::<Shell>();
            if let WindowEvent::Focused(true) = event
                && let Ok(mut open) = shell.open.lock()
                && let Some(workspace) = open.get_mut(window.label())
            {
                workspace.focused = shell.next.fetch_add(1, Ordering::Relaxed);
            }
            if let WindowEvent::Destroyed = event {
                if let Some(server) = shell.take_server(window.label()) {
                    shell.stop(server);
                }
                tray::refresh(window.app_handle());
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();
            tray::setup(&handle);
            let args: Vec<String> = std::env::args().collect();
            let cwd = std::env::current_dir().unwrap_or_default();
            let last = handle
                .path()
                .app_config_dir()
                .ok()
                .and_then(|dir| Recent::load(&dir).last_existing().map(Path::to_owned));
            match workspace_arg(&args, &cwd).or(last) {
                Some(path) => open_workspace(&handle, &path),
                None => pick_folder(&handle),
            }
            update::spawn_check(handle);
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("could not start bonsai desktop")?;

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            handle.state::<Shell>().shutdown();
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_non_flag_argument_is_the_folder() {
        let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let cwd = Path::new("/work");
        assert_eq!(
            workspace_arg(&args(&["app", "-psn_0_1", "repo"]), cwd),
            Some(PathBuf::from("/work/repo"))
        );
        assert_eq!(
            workspace_arg(&args(&["app", "/abs"]), cwd),
            Some(PathBuf::from("/abs"))
        );
        assert_eq!(workspace_arg(&args(&["app"]), cwd), None);
    }

    #[test]
    fn initialization_script_is_origin_bound_and_escaped() {
        let script = initialization_script("http://127.0.0.1:1", "a\"b</script>", true).unwrap();
        assert!(script.starts_with("if (window.location.origin === \"http://127.0.0.1:1\")"));
        assert!(script.contains(r#""a\"b</script>""#));
    }

    #[test]
    fn folder_names_title_windows() {
        assert_eq!(folder_name(Path::new("/code/bonsai")), "bonsai");
    }
}
