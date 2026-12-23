//! Project navigation only. Every chat, approval and file operation stays on
//! the owning server. The renderer cannot choose a filesystem path.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager, Webview};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::recent::Pins;
use crate::{Recent, Shell, Workspace, attention, folder_name, open_at, pick_folder, tray};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agent {
    id: u64,
    title: Option<String>,
    model: Option<String>,
    working: bool,
    updated_at_ms: Option<u64>,
    #[serde(default)]
    pending_interactions: u32,
    #[serde(default)]
    queued: bool,
    #[serde(default)]
    pending_questions: u32,
    completion_status: Option<Outcome>,
    run_started_at_ms: Option<u64>,
    task_ended_at_ms: Option<u64>,
    #[serde(default)]
    progress_done: u32,
    #[serde(default)]
    progress_total: u32,
    #[serde(default)]
    progress_cancelled: u32,
    #[serde(default)]
    checks_failed: bool,
    #[serde(default)]
    changed_files: Option<u32>,
    #[serde(default)]
    checks_passed: u32,
    #[serde(default)]
    checks_total: u32,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    quiet_minutes: u32,
}

/// Only coarse state crosses project boundaries, never prompt or tool text.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Completed,
    Unverified,
    Failed,
    Blocked,
    Interrupted,
    BudgetExhausted,
}

#[derive(Debug, Deserialize)]
struct Record {
    project: u64,
    path: PathBuf,
    agent: Agent,
}

#[derive(Debug)]
pub(crate) struct Saved {
    label: String,
    path: PathBuf,
    agents: Vec<Agent>,
}

// Only the agent reads the database. Keep closed projects cold until selected.
fn history() -> anyhow::Result<Vec<Saved>> {
    let output = std::process::Command::new(crate::engine::locate()?)
        .env("BONSAI_DOTENV", "0")
        .args(["ui", "--history-json"])
        .output()?;
    anyhow::ensure!(output.status.success(), "Agent project history unavailable");
    let records: Vec<Record> = serde_json::from_slice(&output.stdout)?;
    let mut groups = Vec::<Saved>::new();
    let mut positions = HashMap::new();
    for row in records {
        let i = positions.entry(row.project).or_insert_with(|| {
            groups.push(Saved {
                label: format!("saved-{}", row.project),
                path: row.path,
                agents: Vec::new(),
            });
            groups.len() - 1
        });
        groups[*i].agents.push(row.agent);
    }
    groups.retain(|group| group.path.is_absolute() && group.path.is_dir());
    Ok(groups)
}

pub(crate) fn load_history(app: &AppHandle, choose_initial: bool) {
    let handle = app.clone();
    app.state::<Shell>().spawn(move || {
        let shell = handle.state::<Shell>();
        let mut saved = history().unwrap_or_else(|e| {
            eprintln!("bonsai-desktop: could not read project history: {e}");
            Vec::new()
        });
        let latest = saved.first().map(|p| p.path.clone());
        // An explicitly pinned folder can have no saved chats yet.
        if let Ok(pins) = shell.pins.lock() {
            for path in pins.paths() {
                if !saved.iter().any(|p| &p.path == path) && path.is_dir() {
                    saved.push(Saved {
                        label: format!("pin-{}", shell.next.fetch_add(1, Ordering::Relaxed)),
                        path: path.clone(),
                        agents: Vec::new(),
                    });
                }
            }
        }
        if let Ok(mut index) = shell.history.lock() {
            *index = saved;
            shell.changed();
        }
        if choose_initial {
            let app = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                if crate::has_projects(&app) {
                    return;
                }
                if let Some(path) = latest {
                    crate::open_workspace(&app, &path);
                } else {
                    pick_folder(&app);
                }
            });
        }
    });
}

#[derive(Debug, Serialize)]
pub(crate) struct Project {
    label: String,
    name: String,
    /// Shown under the name. Requests name a project by its label only.
    path: String,
    current: bool,
    loading: bool,
    saved: bool,
    pinned: bool,
    agents: Option<Vec<Agent>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Destination {
    Resume,
    Board,
    New,
    History,
    Chat(u64),
    Inbox(u64),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Event {
    Publish {
        agents: Option<Vec<Agent>>,
    },
    Selected {
        id: u64,
    },
    List {
        revision: Option<u64>,
    },
    Switch {
        label: String,
        destination: Destination,
    },
    Pin {
        label: String,
        pinned: bool,
    },
    Order {
        label: String,
        before: Option<String>,
    },
    Pick {},
    Trust {},
    Close {},
    Cleared {},
}

const CLOSED: &str = "Project no longer open.";

/// The folder as people write it, with `~` for their home folder.
fn short(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// The folder behind a label, whether the project is open or only saved.
fn folder(
    open: &HashMap<String, Workspace>,
    history: &[Saved],
    label: &str,
) -> Result<PathBuf, &'static str> {
    open.get(label)
        .map(|project| &project.path)
        .or_else(|| {
            history
                .iter()
                .find(|project| project.label == label)
                .map(|project| &project.path)
        })
        .cloned()
        .ok_or(CLOSED)
}

fn list(
    open: &HashMap<String, Workspace>,
    history: &[Saved],
    caller: &str,
    pins: &Pins,
    home: Option<&Path>,
) -> Vec<Project> {
    let mut names = HashMap::new();
    for path in open
        .values()
        .map(|w| &w.path)
        .chain(history.iter().map(|p| &p.path))
    {
        let name = folder_name(path);
        names
            .entry(name)
            .or_insert_with(std::collections::HashSet::new)
            .insert(path);
    }
    let display = |path: &PathBuf| {
        let name = folder_name(path);
        if names[&name].len() == 1 {
            name
        } else {
            let mut parents = path.parent();
            let mut suffix = PathBuf::new();
            while let Some(parent) = parents {
                let Some(part) = parent.file_name() else {
                    break;
                };
                suffix = if suffix.as_os_str().is_empty() {
                    PathBuf::from(part)
                } else {
                    PathBuf::from(part).join(suffix)
                };
                if names[&name]
                    .iter()
                    .filter(|other| other.parent().is_some_and(|p| p.ends_with(&suffix)))
                    .count()
                    == 1
                {
                    break;
                }
                parents = parent.parent();
            }
            format!(
                "{name} · {}",
                if suffix.as_os_str().is_empty() {
                    "/".into()
                } else {
                    suffix.display().to_string()
                }
            )
        }
    };
    let mut active = open.iter().collect::<Vec<_>>();
    active.sort_by_key(|(_, w)| std::cmp::Reverse(w.focused));
    let mut projects: Vec<_> = active
        .into_iter()
        .map(|(label, w)| {
            let current = label == caller;
            let project = Project {
                label: label.clone(),
                name: display(&w.path),
                path: short(&w.path, home),
                current,
                saved: false,
                pinned: pins.contains(&w.path),
                loading: !w.ready,
                agents: if current { None } else { w.agents.clone() },
            };
            (&w.path, project)
        })
        .collect();
    for p in history {
        if open.values().any(|w| w.path == p.path)
            || (p.label.starts_with("pin-") && !pins.contains(&p.path))
        {
            continue;
        }
        let project = Project {
            label: p.label.clone(),
            name: display(&p.path),
            path: short(&p.path, home),
            saved: true,
            pinned: pins.contains(&p.path),
            current: false,
            loading: false,
            agents: Some(p.agents.clone()),
        };
        projects.push((&p.path, project));
    }
    // Pinned projects first, in the user's order. The rest stay by last use.
    let mut projects: Vec<_> = projects
        .into_iter()
        .map(|(path, project)| (pins.position(path).unwrap_or(usize::MAX), project))
        .collect();
    projects.sort_by_key(|(position, _)| *position);
    projects.into_iter().map(|(_, project)| project).collect()
}

pub(crate) fn switch(app: &AppHandle, label: &str, destination: Destination) {
    let id = match destination {
        Destination::Chat(id) => Some(id),
        _ => None,
    };
    attention::focus(app, label, id, None);
    let argument = match destination {
        Destination::Inbox(id) => id.to_string(),
        _ => String::new(),
    };
    let action = match destination {
        Destination::Inbox(_) => "inbox",
        Destination::Board => "home",
        Destination::New => "newAgent",
        Destination::History => "manageHistory",
        _ => return,
    };
    if let Some(view) = app.get_webview(label)
        && let Some(origin) =
            app.state::<Shell>().open.lock().ok().and_then(|open| {
                serde_json::to_string(&open.get(label)?.server.as_ref()?.origin).ok()
            })
    {
        let _ = view.eval(format!(
            "if (location.origin === {origin}) window.__BONSAI_DESKTOP__?.{action}?.({argument})"
        ));
    }
}

fn available(agents: Option<&[Agent]>, destination: &Destination) -> bool {
    match destination {
        Destination::Inbox(id) => agents.is_some_and(|items| {
            items
                .iter()
                .any(|a| a.id == *id && a.pending_interactions > 0)
        }),
        Destination::Chat(id) => agents.is_some_and(|items| items.iter().any(|a| a.id == *id)),
        _ => true,
    }
}

#[tauri::command]
pub(crate) async fn projects(
    webview: Webview,
    event: Event,
) -> Result<Option<(u64, Vec<Project>)>, &'static str> {
    let app = webview.app_handle();
    let shell = app.state::<Shell>();
    let caller = webview.label();
    let mut open = shell.open.lock().map_err(|_| CLOSED)?;
    let own = open.get_mut(caller).ok_or(CLOSED)?;
    match event {
        Event::Publish { agents } => {
            own.agents = agents;
            shell.changed();
        }
        Event::Selected { id } => {
            let path = own.path.clone();
            drop(open);
            let dir = app.path().app_config_dir().map_err(|_| CLOSED)?;
            app.run_on_main_thread(move || {
                if let Err(error) = Recent::remember_chat(&dir, path, id) {
                    eprintln!("bonsai-desktop: could not remember selected chat: {error:#}");
                }
            })
            .map_err(|_| CLOSED)?;
        }
        Event::List { revision } => {
            let current = shell.revision.load(Ordering::Relaxed);
            if Some(current) != revision {
                let history = shell.history.lock().map_err(|_| CLOSED)?;
                let pins = shell.pins.lock().map_err(|_| CLOSED)?;
                let home = app.path().home_dir().ok();
                let projects = list(&open, &history, caller, &pins, home.as_deref());
                return Ok(Some((current, projects)));
            }
        }
        Event::Pin { label, pinned } => {
            let path = folder(&open, &shell.history.lock().map_err(|_| CLOSED)?, &label)?;
            drop(open);
            let dir = app.path().app_config_dir().map_err(|_| CLOSED)?;
            shell
                .pins
                .lock()
                .map_err(|_| CLOSED)?
                .set(&dir, path, pinned)
                .map_err(|_| "Could not save pinned projects.")?;
            shell.changed();
        }
        Event::Order { label, before } => {
            let (path, before) = {
                let history = shell.history.lock().map_err(|_| CLOSED)?;
                let path = folder(&open, &history, &label)?;
                let before = before.map(|label| folder(&open, &history, &label));
                (path, before.transpose()?)
            };
            drop(open);
            let dir = app.path().app_config_dir().map_err(|_| CLOSED)?;
            shell
                .pins
                .lock()
                .map_err(|_| CLOSED)?
                .arrange(&dir, &path, before.as_deref())
                .map_err(|_| "Could not save the order.")?;
            shell.changed();
        }
        Event::Switch { label, destination } => {
            let path = if let Some(target) = open.get(&label) {
                if !target.ready || !available(target.agents.as_deref(), &destination) {
                    return Err(CLOSED);
                }
                None
            } else {
                let history = shell.history.lock().map_err(|_| CLOSED)?;
                let saved = history.iter().find(|p| p.label == label).ok_or(CLOSED)?;
                if !available(Some(&saved.agents), &destination) {
                    return Err(CLOSED);
                }
                Some(saved.path.clone())
            };
            drop(open);
            let handle = app.clone();
            app.run_on_main_thread(move || {
                if let Some(path) = path {
                    open_at(&handle, &path, destination);
                } else {
                    switch(&handle, &label, destination);
                }
            })
            .map_err(|_| CLOSED)?;
        }
        Event::Trust {} => {
            if !own.ready {
                return Err(CLOSED);
            }
            drop(open);
            // The project may request a local window but supplies neither
            // the project identity nor a decision.
            let handle = app.clone();
            let label = caller.to_owned();
            app.run_on_main_thread(move || crate::trust::review(&handle, &label))
                .map_err(|_| CLOSED)?;
        }
        Event::Pick {} => {
            drop(open);
            pick_folder(app);
        }
        Event::Cleared {} => {
            // Only close the calling view, after it published an empty list.
            if own.agents.as_ref().is_some_and(Vec::is_empty) {
                drop(open);
                let label = caller.to_owned();
                let handle = app.clone();
                app.run_on_main_thread(move || close(&handle, &label))
                    .map_err(|_| CLOSED)?;
            }
        }
        Event::Close {} => {
            let name = folder_name(&own.path);
            drop(open);
            let label = caller.to_owned();
            let handle = app.clone();
            app.dialog().message(format!("Close {name}? Running agents in this project will stop and unsent drafts may be lost."))
                .buttons(MessageDialogButtons::OkCancel).show(move |confirmed| {
                    if confirmed {
                        let app = handle.clone();
                        let _ = handle.run_on_main_thread(move || close(&app, &label));
                    }
                });
        }
    }
    Ok(None)
}
pub(crate) fn busy(workspace: &Workspace) -> bool {
    workspace.waiting.0 > 0
        || workspace.agents.as_deref().is_some_and(|agents| {
            agents
                .iter()
                .any(|a| a.working || a.pending_interactions > 0 || a.queued)
        })
}

fn close(app: &AppHandle, label: &str) {
    let shell = app.state::<Shell>();
    let next = shell.open.lock().ok().and_then(|open| {
        open.iter()
            .filter(|(key, w)| key.as_str() != label && w.ready)
            .max_by_key(|(_, w)| w.focused)
            .map(|(key, _)| key.clone())
    });
    let Some(next) = next else { return };
    if let Some(view) = app.get_webview(label)
        && view.close().is_err()
    {
        return;
    }
    if let Some(window) = app.get_webview_window(&crate::trust::window_label(label)) {
        let _ = window.destroy();
    }
    if let Some(server) = shell.take_server(label) {
        shell.stop(server);
    }
    load_history(app, false);
    tray::refresh(app);
    attention::focus(app, &next, None, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn workspace(path: &str, title: &str) -> Workspace {
        let agents = serde_json::from_value(serde_json::json!([{
            "id": 7, "title": title, "working": true, "pending_interactions": 0,
            "queued": false
        }]))
        .unwrap();
        Workspace {
            path: path.into(),
            server: None,
            ready: true,
            setup: None,
            trust_prompt: None,
            focused: 0,
            waiting: (0, None),
            alerts: Default::default(),
            agents: Some(agents),
        }
    }

    #[test]
    fn summaries_only_include_peers_and_disambiguate_identical_folder_names() {
        let open = HashMap::from([
            ("one".to_owned(), workspace("/a/repo", "First")),
            ("two".to_owned(), workspace("/b/repo", "Second")),
            ("three".to_owned(), workspace("/b/other", "Third")),
        ]);
        let mut items = list(&open, &[], "one", &Pins::default(), Some(Path::new("/a")));
        items.sort_by(|a, b| a.name.cmp(&b.name));
        assert!(items[1].current && items[1].agents.is_none());
        assert_eq!(items[0].name, "other");
        assert_eq!(items[1].name, "repo · a");
        assert_eq!(items[2].name, "repo · b");
        assert_eq!(items[0].path, "/b/other");
        assert_eq!(
            items[1].path,
            Path::new("~").join("repo").display().to_string()
        );
        assert_eq!(
            items[2].agents.as_ref().unwrap()[0].title.as_deref(),
            Some("Second")
        );
        assert_eq!(items[2].agents.as_ref().unwrap()[0].id, 7);
    }

    #[test]
    fn saved_projects_are_lazy_and_open_projects_replace_their_history() {
        let open = HashMap::from([("one".into(), workspace("/a/repo", "First"))]);
        let saved = ["/a/repo", "/b/repo"].map(|path| Saved {
            label: format!("saved-{path}"),
            path: path.into(),
            agents: vec![],
        });
        let items = list(&open, &saved, "one", &Pins::default(), None);
        assert_eq!(items.len(), 2);
        assert!(items[0].current && !items[0].saved);
        assert!(items[1].saved && !items[1].loading);
        assert_eq!(items[1].name, "repo · b");
        assert!(!available(
            items[1].agents.as_deref(),
            &Destination::Chat(7)
        ));
    }

    #[test]
    fn pinned_projects_come_first_in_the_users_order() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let open = HashMap::from([("one".into(), workspace("/open", "First"))]);
        let saved = ["/late", "/early"].map(|path| Saved {
            label: format!("saved-{path}"),
            path: path.into(),
            agents: vec![],
        });
        let mut pins = Pins::default();
        pins.set(dir.path(), "/late".into(), true)?;
        pins.set(dir.path(), "/early".into(), true)?;
        pins.arrange(dir.path(), Path::new("/early"), Some(Path::new("/late")))?;
        let items = list(&open, &saved, "one", &pins, None);
        let names: Vec<_> = items.iter().map(|p| (p.name.as_str(), p.pinned)).collect();
        assert_eq!(names, [("early", true), ("late", true), ("open", false)]);
        assert_eq!(folder(&open, &saved, "saved-/late"), Ok("/late".into()));
        assert!(folder(&open, &saved, "/late").is_err());
        Ok(())
    }

    #[test]
    fn inbox_navigation_requires_an_actual_waiting_agent() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "id": 7, "working": true, "pending_interactions": 1, "pending_questions": 1,
            "progress_total": 3, "progress_done": 2
        }))
        .unwrap();
        assert!(!available(None, &Destination::Inbox(7)));
        let agents = [agent];
        assert!(available(Some(&agents), &Destination::Inbox(7)));
        assert!(!available(Some(&agents), &Destination::Inbox(8)));
        assert!(!available(
            workspace("/a", "idle").agents.as_deref(),
            &Destination::Inbox(7)
        ));
        assert!(
            serde_json::from_str::<Agent>(
                r#"{"id":7,"working":true,"completion_status":"private text"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn cannot_pick_an_arbitrary_path_or_publish_for_another_project() {
        for input in [
            r#"{"type":"pick","path":"/tmp"}"#,
            r#"{"type":"pin","label":"one","pinned":true,"path":"/tmp"}"#,
            r#"{"type":"order","label":"one","before":"two","path":"/tmp"}"#,
            r#"{"type":"publish","label":"other","agents":[]}"#,
            r#"{"type":"close","label":"other"}"#,
            r#"{"type":"trust","decision":"trusted"}"#,
            r#"{"type":"trust","label":"other"}"#,
            r#"{"type":"trust","path":"/tmp"}"#,
            r#"{"type":"switch","label":"other","id":"7);"}"#,
        ] {
            assert!(serde_json::from_str::<Event>(input).is_err(), "{input}");
        }
    }
}
