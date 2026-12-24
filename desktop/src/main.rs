//! bonsai desktop: one window with a webview per workspace around the built-in web UI.
//!
//! The app owns no agent logic. For each opened folder it starts
//! `bonsai serve` with the bundled agent ([`engine`]), reads the scoped token
//! from the file the server names ([`server`]), and opens a view on the
//! server's own origin with the token handed over by an origin-bound native
//! initialization script. The page consumes and deletes
//! `window.__BONSAI_SHELL_TOKEN__`, so the token never reaches a URL, storage
//! or a paste dialog.
//!
//! Launch: `bonsai ui` (opens the current folder), the app icon (reopens the
//! open projects or asks for a folder), or `bonsai-desktop [FOLDER]`. A second launch
//! hands its folder to the running app instead of starting another one.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod attention;
#[path = "../../src/server/desktop_trust.rs"]
mod desktop_trust;
mod downloads;
mod engine;
mod json_file;
mod preferences;
mod projects;
mod recent;
mod server;
mod setup;
mod tray;
mod trust;
mod update;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::window::Color;
use tauri::{
    AppHandle, Manager, RunEvent, Theme, WebviewUrl, webview::WebviewBuilder, window::WindowBuilder,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use recent::Recent;
use server::Server;

const MAIN: &str = "bonsai";
const OPEN_FOLDER: &str = "open-folder";
const WORKSPACE_PREFIX: &str = "workspace-";

/// Open workspaces by webview label.
#[derive(Debug, Default)]
struct Shell {
    open: Mutex<HashMap<String, Workspace>>,
    history: Mutex<Vec<projects::Saved>>,
    pins: Mutex<recent::Pins>,
    revision: AtomicU64,
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    next: AtomicU64,
}

#[derive(Debug)]
struct Workspace {
    path: PathBuf,
    server: Option<Server>,
    ready: bool,
    setup: Option<setup::Pending>,
    trust_prompt: Option<trust::Pending>,
    focused: u64,
    waiting: (u32, Option<u64>),
    alerts: attention::Preferences,
    agents: Option<Vec<projects::Agent>>,
}

impl Shell {
    fn label_for(&self, path: &Path) -> Option<String> {
        self.open
            .lock()
            .ok()?
            .iter()
            .find_map(|(label, workspace)| (workspace.path == path).then(|| label.clone()))
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    fn take_server(&self, label: &str) -> Option<Server> {
        let removed = self.open.lock().ok()?.remove(label)?;
        self.changed();
        removed.server
    }

    fn workers(&self) -> std::sync::MutexGuard<'_, Vec<std::thread::JoinHandle<()>>> {
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Wait for starts as well as stops on quit. A server that finishes
    // launching after shutdown has drained its slot must reap itself.
    fn spawn(&self, job: impl FnOnce() + Send + 'static) {
        let mut workers = self.workers();
        workers.retain(|worker| !worker.is_finished());
        workers.push(std::thread::spawn(job));
    }

    fn stop(&self, server: Server) {
        self.spawn(move || server.stop());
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
        let workers = std::mem::take(&mut *self.workers());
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
fn initialization_script(
    origin: &str,
    token: &str,
    shortcut: bool,
    resume: Option<u64>,
) -> Result<String> {
    let origin = serde_json::to_string(origin)?;
    let token = serde_json::to_string(token)?;
    let resume = serde_json::to_string(&resume)?;
    let projects = include_str!("projects.js");
    Ok(format!(
        "if (window.location.origin === {origin}) {{
            window.__BONSAI_SHELL_TOKEN__ = {token};
            window.__BONSAI_DESKTOP__ = {{
                resume: {resume},
                shortcut: {shortcut},
                promptTargets: true,
                testAlert: true,
                reviewTrust: () => window.__TAURI_INTERNALS__.invoke('projects', {{event: {{type: 'trust'}}}}),
                preferences: (change = null) => window.__TAURI_INTERNALS__.invoke('preferences', {{change}}),
                send: event => window.__TAURI_INTERNALS__.invoke('attention', {{event}})
            }};
            {projects}
        }}"
    ))
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

// Dialog and single-instance callbacks may arrive on worker threads.
// Serialize discovery and registration with activation and window teardown.
fn schedule_open(app: &AppHandle, path: PathBuf) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || open_workspace(&handle, &path));
}

/// Opens a project once, even if a second launch arrives during startup.
fn open_workspace(app: &AppHandle, path: &Path) {
    open_at(app, path, projects::Destination::Resume);
}

fn open_at(app: &AppHandle, path: &Path, destination: projects::Destination) {
    let path = match path.canonicalize() {
        Ok(path) if path.is_dir() => path,
        _ => {
            report(app, &format!("{} is not a folder.", path.display()));
            return;
        }
    };
    let shell = app.state::<Shell>();
    if let Some(label) = shell.label_for(&path) {
        if let Some(window) = app
            .get_webview_window(&trust::window_label(&label))
            .or_else(|| app.get_webview_window(&setup::window_label(&label)))
        {
            let _ = window.unminimize();
            let _ = window.set_focus();
        } else {
            projects::switch(app, &label, destination);
        }
        return;
    }
    launch(app, path, destination, None);
}

// Reserve a fresh label before draining an old process. A stale renderer
// can never address its replacement or answer its trust prompt.
fn launch(
    app: &AppHandle,
    path: PathBuf,
    destination: projects::Destination,
    restart: Option<(Server, desktop_trust::Decision)>,
) {
    let shell = app.state::<Shell>();
    let route = match destination {
        projects::Destination::New => "/new",
        projects::Destination::History => "/?manage",
        _ => "/",
    };
    let resume = match destination {
        projects::Destination::Chat(id) | projects::Destination::Inbox(id) => Some(id),
        projects::Destination::Board
        | projects::Destination::New
        | projects::Destination::History => Some(0),
        projects::Destination::Resume => app
            .path()
            .app_config_dir()
            .ok()
            .and_then(|dir| Recent::load(&dir).chats.get(&path).copied()),
    };
    let n = shell.next.fetch_add(1, Ordering::Relaxed);
    let label = format!("{WORKSPACE_PREFIX}{n}");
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
                ready: false,
                setup: None,
                trust_prompt: None,
                focused: n,
                waiting: (0, None),
                alerts,
                agents: None,
            },
        );
    }
    shell.changed();
    let app = app.clone();
    shell.spawn(move || {
        let shell = app.state::<Shell>();
        let change = restart.map(|(previous, decision)| {
            previous.stop();
            decision
        });
        let started = engine::locate()
            .and_then(|engine| {
                Server::start(
                    &engine,
                    &path,
                    change,
                    || trust::ask(&app, &label),
                    |prompt| setup::ask(&app, &label, prompt),
                )
            })
            .and_then(|server| {
                let origin = server.origin.clone();
                let token = server.token.clone();
                if let Ok(mut open) = shell.open.lock()
                    && let Some(slot) = open.get_mut(&label)
                {
                    slot.server = Some(server);
                    return Ok((origin, token));
                }
                server.stop();
                anyhow::bail!("Project closed during launch");
            });
        let opener = app.clone();
        let _ = app.run_on_main_thread(move || {
            let shell = opener.state::<Shell>();
            if let Some(window) = opener.get_webview_window(&setup::window_label(&label)) {
                let _ = window.destroy();
            }
            if !shell
                .open
                .lock()
                .is_ok_and(|open| open.contains_key(&label))
            {
                // The user closed the provider prompt during startup.
                return;
            }
            let result = started.and_then(|(origin, token)| {
                build_view(&opener, &label, &origin, &token, resume, route)
            });
            match result {
                Ok(()) => {
                    // Startup order is independent of the order in which the
                    // servers finish. Never steal focus after a manual switch.
                    let front = shell.open.lock().ok().and_then(|mut open| {
                        open.get_mut(&label)?.ready = true;
                        shell.changed();
                        open.iter()
                            .filter(|(_, w)| w.ready)
                            .max_by_key(|(_, w)| w.focused)
                            .map(|(key, _)| key.clone())
                    });
                    if front.as_deref() == Some(&label) {
                        show_project(&opener, &label);
                    } else if let Some(view) = opener.get_webview(&label) {
                        let _ = view.hide();
                    }
                    remember_open(&opener);
                }
                Err(error) => {
                    if let Some(server) = shell.take_server(&label) {
                        shell.stop(server);
                    }
                    if has_projects(&opener) {
                        remember_open(&opener);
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

/// Keeps a project view on its own server, so nothing replaces the chat.
fn stays_on(origin: &str) -> Result<impl Fn(&tauri::Url) -> bool + Send + 'static> {
    let home = origin.parse::<tauri::Url>()?.origin();
    Ok(move |url: &tauri::Url| url.origin() == home)
}

/// The UI's background, so windows never flash white while loading.
const BACKGROUND: Color = Color(25, 27, 26, 255);

/// The area a child webview may fill inside the window.
///
/// On Linux the menu bar shares the window's vertical box with the webviews
/// and takes its height out of `inner_size`. Tauri scales child webview
/// bounds against that remaining space, so giving it the full inner size
/// makes the page taller than the room below the menu and clips the top and
/// bottom of the UI.
fn webview_size(window: &tauri::Window) -> Result<tauri::Size> {
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::*;

        let vbox = window.default_vbox()?;
        for child in vbox.children() {
            if let Ok(fixed) = child.downcast::<gtk::Fixed>() {
                let allocation = fixed.allocation();
                if allocation.width() > 1 && allocation.height() > 1 {
                    return Ok(tauri::LogicalSize::new(
                        allocation.width() as f64,
                        allocation.height() as f64,
                    )
                    .into());
                }
            }
        }
        let inner = window
            .inner_size()?
            .to_logical::<f64>(window.scale_factor()?);
        let chrome: i32 = vbox
            .children()
            .iter()
            .filter(|child| !child.is::<gtk::Fixed>())
            .map(|child| child.preferred_height().0)
            .sum();
        Ok(tauri::LogicalSize::new(inner.width, (inner.height - chrome as f64).max(1.)).into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(window.inner_size()?.into())
    }
}

fn build_window(app: &AppHandle) -> Result<()> {
    let builder = WindowBuilder::new(app, MAIN)
        .theme(Some(Theme::Dark))
        .background_color(BACKGROUND)
        .title("bonsai")
        .inner_size(1360., 860.)
        .min_inner_size(720., 480.)
        .prevent_overflow_with_margin(tauri::LogicalSize::new(32., 64.))
        .center();
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Transparent);
    let window = builder.build()?;
    window.add_child(
        WebviewBuilder::new("loading", WebviewUrl::App("index.html".into())).auto_resize(),
        tauri::LogicalPosition::new(0., 0.),
        webview_size(&window)?,
    )?;
    Ok(())
}

fn build_view(
    app: &AppHandle,
    label: &str,
    origin: &str,
    token: &str,
    resume: Option<u64>,
    route: &str,
) -> Result<()> {
    let window = app.get_window(MAIN).context("window closed")?;
    // Webviews share a window but never a capability or server token.
    app.add_capability(
        tauri::ipc::CapabilityBuilder::new(format!("project-{label}"))
            .local(false)
            .webview(label)
            .remote(format!("{origin}/*"))
            .permission("allow-attention")
            .permission("allow-preferences")
            .permission("allow-projects"),
    )?;
    let url = format!("{origin}{route}").parse()?;
    let view = WebviewBuilder::new(label, WebviewUrl::External(url))
        .auto_resize()
        // Tauri's own handler consumes every drag, so the page would never see
        // an image dropped on the composer. Without it, the webview opens a
        // dropped file or link that the page leaves alone.
        .disable_drag_drop_handler()
        .on_navigation(stays_on(origin)?)
        .on_download(downloads::handler(origin)?)
        // Hidden projects still need to publish changes and native alerts.
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .background_color(BACKGROUND)
        .initialization_script(initialization_script(
            origin,
            token,
            app.try_state::<tray::ShortcutRegistered>().is_some(),
            resume,
        )?);
    window.add_child(
        view,
        tauri::LogicalPosition::new(0., 0.),
        webview_size(&window)?,
    )?;
    if let Some(loading) = app.get_webview("loading") {
        let _ = loading.close();
    }
    Ok(())
}

fn remember_open(app: &AppHandle) {
    let shell = app.state::<Shell>();
    let Ok(dir) = app.path().app_config_dir() else {
        return;
    };
    let mut paths = {
        let Ok(open) = shell.open.lock() else { return };
        open.values()
            .map(|w| (w.focused, w.path.clone()))
            .collect::<Vec<_>>()
    };
    paths.sort_by_key(|(order, _)| std::cmp::Reverse(*order));
    if let Err(error) = Recent::save_open(&dir, paths.into_iter().map(|(_, p)| p).collect()) {
        eprintln!("bonsai-desktop: could not remember open projects: {error:#}");
    }
}

fn activate(app: &AppHandle, label: &str) -> bool {
    let shell = app.state::<Shell>();
    {
        let Ok(mut open) = shell.open.lock() else {
            return false;
        };
        let Some(w) = open.get_mut(label) else {
            return false;
        };
        w.focused = shell.next.fetch_add(1, Ordering::Relaxed);
    }
    remember_open(app);
    show_project(app, label)
}

fn show_project(app: &AppHandle, label: &str) -> bool {
    let Some(view) = app.get_webview(label) else {
        return false;
    };
    let window = view.window();
    let name = app
        .state::<Shell>()
        .open
        .lock()
        .ok()
        .and_then(|open| open.get(label).map(|w| folder_name(&w.path)));
    let Some(name) = name else { return false };
    if view.show().is_err() {
        return false;
    }
    for other in window.webviews() {
        if other.label() != label {
            let _ = other.hide();
        }
    }
    let _ = window.set_title(&format!("bonsai — {name}"));
    #[cfg(target_os = "macos")]
    let _ = app.show();
    // Showing a GTK toplevel with `show_all` would reveal every hidden
    // sibling webview, leaving an invisible project on top of the active
    // one and swallowing its clicks. Showing just the toplevel preserves
    // each child's own visibility.
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::*;
        if let Ok(gtk_window) = window.gtk_window() {
            gtk_window.show();
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    let _ = view.set_focus();
    true
}

/// Quit after reporting an error if no projects are left.
fn report(app: &AppHandle, message: &str) {
    eprintln!("bonsai-desktop: {message}");
    let handle = app.clone();
    app.dialog()
        .message(message)
        .title("bonsai")
        .kind(MessageDialogKind::Error)
        .show(move |_| {
            if !has_projects(&handle) {
                handle.exit(1);
            }
        });
}

fn has_projects(app: &AppHandle) -> bool {
    app.state::<Shell>()
        .open
        .lock()
        .is_ok_and(|open| !open.is_empty())
}

/// Asks for a folder; quitting when cancelled with nothing else open.
fn pick_folder(app: &AppHandle) {
    let handle = app.clone();
    app.dialog()
        .file()
        .set_title("Open a folder in bonsai")
        .pick_folder(
            move |folder| match folder.and_then(|folder| folder.into_path().ok()) {
                Some(path) => schedule_open(&handle, path),
                None if !has_projects(&handle) => handle.exit(0),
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
    if !engine::development() {
        builder =
            builder.plugin(tauri_plugin_single_instance::init(
                |app, args, cwd| match workspace_arg(&args, Path::new(&cwd)) {
                    Some(path) => schedule_open(app, path),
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
        .invoke_handler(tauri::generate_handler![
            attention::attention,
            preferences::preferences,
            projects::projects,
            setup::provider_setup,
            trust::workspace_trust
        ])
        .menu(menu)
        .on_menu_event(|app, event| {
            if event.id() == OPEN_FOLDER {
                pick_folder(app);
            } else {
                tray::menu_event(app, &event);
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                if window.label() == MAIN {
                    // A provider dialog must never outlive the main window.
                    window.app_handle().exit(0);
                } else if let Some(label) = window.label().strip_prefix(trust::PREFIX) {
                    trust::cancel(window.app_handle(), label);
                } else if let Some(label) = window.label().strip_prefix(setup::PREFIX) {
                    setup::cancel(window.app_handle(), label);
                }
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();
            tray::setup(&handle);
            let args: Vec<String> = std::env::args().collect();
            let cwd = std::env::current_dir().unwrap_or_default();
            build_window(&handle)?;
            let recent = handle
                .path()
                .app_config_dir()
                .ok()
                .map(|dir| Recent::load(&dir))
                .unwrap_or_default();
            if let Ok(dir) = handle.path().app_config_dir() {
                *handle
                    .state::<Shell>()
                    .pins
                    .lock()
                    .map_err(|_| "pins unavailable")? = recent::Pins::load(&dir);
            }
            let folders = recent.restore(workspace_arg(&args, &cwd));
            projects::load_history(&handle, folders.is_empty());
            for path in folders.iter().rev() {
                open_workspace(&handle, path);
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
        let script =
            initialization_script("http://127.0.0.1:1", "a\"b</script>", true, None).unwrap();
        assert!(script.starts_with("if (window.location.origin === \"http://127.0.0.1:1\")"));
        assert!(script.contains(r#""a\"b</script>""#));
    }

    #[test]
    fn project_views_stay_on_their_server() {
        let allowed = stays_on("http://127.0.0.1:4100").unwrap();
        let allows = |url: &str| allowed(&url.parse().unwrap());
        assert!(allows("http://127.0.0.1:4100/s/1"));
        // Transcript exports use a blob link, which keeps the page's origin.
        assert!(allows("blob:http://127.0.0.1:4100/2f0c"));
        assert!(!allows("file:///Users/me/shot.png"));
        assert!(!allows("https://example.com/"));
        assert!(!allows("http://127.0.0.1:4101/s/1"));
    }

    #[test]
    fn folder_names_title_windows() {
        assert_eq!(folder_name(Path::new("/code/bonsai")), "bonsai");
    }
}
