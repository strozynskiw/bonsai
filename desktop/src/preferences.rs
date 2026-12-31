//! Shared desktop preferences and overrides for the calling webview's project.
//! The renderer never supplies a path or reads another project's settings.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Manager, Webview};

type Fields = BTreeMap<String, Value>;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    app: Fields,
    projects: BTreeMap<PathBuf, Fields>,
}

#[derive(Debug, Serialize)]
pub(crate) struct View {
    app: Fields,
    project: Fields,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    project: bool,
    key: String,
    value: Value,
}

impl Change {
    fn valid(&self) -> bool {
        let v = self.value.as_str().unwrap_or_default();
        let reset = self.value.is_null();
        match self.key.as_str() {
            "theme" => !self.project && matches!(v, "system" | "dark" | "light"),
            "density" => !self.project && matches!(v, "comfortable" | "compact"),
            "size" => !self.project && matches!(v, "standard" | "large" | "larger"),
            "reviewed" | "favorites" | "recentModels" => {
                !self.project
                    && self.value.as_object().is_some_and(|obj| {
                        obj.len() == 2
                            && obj.get("remove").is_some_and(Value::is_boolean)
                            && obj.get("id").and_then(Value::as_str).is_some_and(|id| {
                                !id.is_empty()
                                    && if self.key == "reviewed" {
                                        id.len() <= 100
                                            && id.bytes().all(|b| {
                                                b.is_ascii_alphanumeric()
                                                    || matches!(b, b':' | b'_')
                                            })
                                    } else {
                                        id.len() <= 2048
                                            && id.contains('/')
                                            && !id.chars().any(char::is_control)
                                    }
                            })
                    })
            }
            "motion" => !self.project && self.value.is_boolean(),
            "mode" => reset || matches!(v, "code" | "plan"),
            "work_mode" => reset || matches!(v, "full" | "smol" | "tiny" | "pure"),
            "isolation" => reset || matches!(v, "auto" | "worktree" | "checkout"),
            "autonomy" => reset || matches!(v, "ask" | "conservative" | "balanced" | "auto-accept"),
            "goal" => reset || self.value.is_boolean(),
            "model" => {
                reset
                    || self.value.as_object().is_some_and(|obj| {
                        let effort = obj.get("reasoning");
                        obj.len() == 2 + usize::from(effort.is_some())
                            && effort.is_none_or(|level| {
                                level.as_str().is_some_and(|s| {
                                    !s.is_empty()
                                        && s.len() <= 16
                                        && s.bytes().all(|b| b.is_ascii_lowercase())
                                })
                            })
                            && ["provider_id", "model"].iter().all(|k| {
                                obj.get(*k)
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| !s.is_empty() && s.len() <= 1024)
                            })
                    })
            }
            _ => false,
        }
    }
}

fn access(dir: &Path, path: &Path, change: Option<Change>) -> Result<View> {
    const FILE: &str = "preferences.json";
    let mut saved: Saved = crate::json_file::load(dir, FILE)?;
    if let Some(change) = change {
        ensure!(change.valid(), "Invalid preference");
        let fields = if change.project {
            saved.projects.entry(path.to_owned()).or_default()
        } else {
            &mut saved.app
        };
        // Merge one item under the file lock so a stale webview cannot undo
        // changes made while another project was active.
        if matches!(
            change.key.as_str(),
            "reviewed" | "favorites" | "recentModels"
        ) {
            let limit = match change.key.as_str() {
                "reviewed" => 1000,
                "favorites" => 100,
                _ => 8,
            };
            let id = &change.value["id"];
            let mut list = fields
                .get(&change.key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            list.retain(|entry| entry != id);
            if change.value["remove"] == false {
                list.insert(0, id.clone());
            }
            list.truncate(limit);
            fields.insert(change.key, Value::Array(list));
        } else if change.value.is_null() {
            fields.remove(&change.key);
        } else {
            fields.insert(change.key, change.value);
        }
        saved.projects.retain(|_, fields| !fields.is_empty());
        crate::json_file::replace(dir, FILE, &saved)?;
    }
    Ok(View {
        app: saved.app,
        project: saved.projects.remove(path).unwrap_or_default(),
    })
}

#[tauri::command]
pub(crate) async fn preferences(
    webview: Webview,
    change: Option<Change>,
) -> Result<View, &'static str> {
    static FILE: Mutex<()> = Mutex::new(());
    const ERROR: &str = "Could not access desktop preferences.";
    let dir = webview
        .app_handle()
        .path()
        .app_config_dir()
        .map_err(|_| ERROR)?;
    let shell = webview.state::<crate::Shell>();
    let path = shell
        .open
        .lock()
        .map_err(|_| ERROR)?
        .get(webview.label())
        .ok_or("Project closed.")?
        .path
        .clone();
    let _guard = FILE.lock().map_err(|_| ERROR)?;
    access(&dir, &path, change).map_err(|_| ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn desktop_defaults_are_shared_but_overrides_stay_local() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("bonsai-settings-{}", std::process::id()));
        let first = Path::new("/a/example");
        let second = Path::new("/b/example");
        let set = |project, key: &str, value| {
            access(
                &dir,
                first,
                Some(Change {
                    project,
                    key: key.to_owned(),
                    value,
                }),
            )
        };
        set(false, "mode", json!("plan"))?;
        set(true, "mode", json!("code"))?;
        let edit = |id, remove| set(false, "reviewed", json!({"id":id, "remove":remove}));
        edit("1:completed:32", false)?;
        edit("2:failed:34", false)?;
        edit("1:completed:32", true)?;
        assert!(edit("bad path", false).is_err());
        assert!(set(true, "favorites", json!({"id":"mock/m","remove":false})).is_err());
        let other = access(&dir, second, None)?;
        assert_eq!(other.app["reviewed"], json!(["2:failed:34"]));
        assert_eq!(other.app["mode"], "plan");
        assert!(other.project.is_empty());
        assert!(set(true, "autonomy", json!("yolo")).is_err());
        assert_eq!(
            set(false, "work_mode", json!("tiny"))?.app["work_mode"],
            "tiny"
        );
        assert!(set(false, "work_mode", json!("huge")).is_err());
        assert!(set(true, "theme", json!("dark")).is_err());
        assert!(set(false, "model", json!({"api_key":"bad"})).is_err());
        let model = json!({"provider_id":"p","model":"m","reasoning":"high"});
        assert_eq!(set(false, "model", model.clone())?.app["model"], model);
        for effort in [json!("Not a level"), json!(""), json!(3)] {
            let model = json!({"provider_id":"p","model":"m","reasoning":effort});
            assert!(set(false, "model", model).is_err());
        }
        assert_eq!(access(&dir, first, None)?.project["mode"], "code");
        assert!(set(true, "mode", Value::Null)?.project.is_empty());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
