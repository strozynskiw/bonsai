//! Desktop attention is scoped to the window and origin of one running server.
//! Only the session number and event kind appear in a notification. Optional
//! prompt identifiers travel back to the same webview on click, never to the OS.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};

use crate::Shell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Approval,
    Question,
    Done,
    Failed,
}

impl Kind {
    fn message(self, id: u64) -> String {
        let text = match self {
            Self::Approval => "needs your approval",
            Self::Question => "has a question for you",
            Self::Done => "finished",
            Self::Failed => "stopped without finishing",
        };
        format!("Session {id} {text}")
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct Preferences {
    enabled: bool,
    kinds: BTreeMap<Kind, bool>,
}

impl Preferences {
    fn allows(&self, kind: Kind) -> bool {
        self.enabled && self.kinds.get(&kind) != Some(&false)
    }
}

// Server ports are ephemeral. Key opt-ins by canonical workspace path, not
// web storage origin, so another project cannot inherit an old permission.
type Saved = BTreeMap<PathBuf, Preferences>;

fn read(file: &Path) -> anyhow::Result<Saved> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Saved::new()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn load(dir: &Path, path: &Path) -> Preferences {
    read(&dir.join("alerts.json"))
        .ok()
        .and_then(|mut saved| saved.remove(path))
        .unwrap_or_default()
}

fn save(dir: &Path, path: &Path, prefs: &Preferences) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let file = dir.join("alerts.json");
    let mut saved = read(&file)?;
    saved.insert(path.to_owned(), prefs.clone());
    let tmp = dir.join(format!("alerts-{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&saved)?)?;
    std::fs::rename(tmp, file)?;
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PromptTarget {
    run_id: String,
    request_id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Event {
    Load,
    Test {},
    Waiting {
        count: u32,
        first: Option<u64>,
    },
    Configure {
        prefs: Preferences,
    },
    Alert {
        id: u64,
        kind: Kind,
        target: Option<PromptTarget>,
    },
}

#[tauri::command]
pub(crate) async fn attention(
    window: WebviewWindow,
    event: Event,
) -> Result<Option<Preferences>, &'static str> {
    let app = window.app_handle();
    let shell = window.state::<Shell>();
    let label = window.label();
    const CLOSED: &str = "The workspace is closed.";
    match event {
        Event::Load => {
            let open = shell.open.lock().map_err(|_| CLOSED)?;
            return Ok(Some(open.get(label).ok_or(CLOSED)?.alerts.clone()));
        }
        Event::Test {} => {
            let enabled = shell
                .open
                .lock()
                .map_err(|_| CLOSED)?
                .get(label)
                .ok_or(CLOSED)?
                .alerts
                .enabled;
            if !enabled {
                return Err("Turn on Desktop alerts first.");
            }
            tokio::time::timeout(Duration::from_secs(8), test_alert())
                .await
                .map_err(|_| "No response from the notification service. Try again.")??;
        }
        Event::Waiting { count, first } => {
            if (count == 0) != first.is_none() || first == Some(0) {
                return Err("Invalid waiting count.");
            }
            {
                let mut open = shell.open.lock().map_err(|_| CLOSED)?;
                let workspace = open.get_mut(label).ok_or(CLOSED)?;
                workspace.waiting = (count, first);
            }
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || crate::tray::refresh(&handle));
        }
        Event::Configure { prefs } => {
            let enabled = shell
                .open
                .lock()
                .map_err(|_| CLOSED)?
                .get(label)
                .ok_or(CLOSED)?
                .alerts
                .enabled;
            if prefs.enabled && !enabled {
                tokio::time::timeout(Duration::from_secs(60), authorize()).await
                    .map_err(|_| "Notification permission is still pending. Check system notifications and try again.")??;
            }
            const SAVE_ERROR: &str = "Could not save notification preferences.";
            let dir = app.path().app_config_dir().map_err(|_| SAVE_ERROR)?;
            let mut open = shell.open.lock().map_err(|_| CLOSED)?;
            let workspace = open.get_mut(label).ok_or(CLOSED)?;
            save(&dir, &workspace.path, &prefs).map_err(|_| SAVE_ERROR)?;
            workspace.alerts = prefs;
        }
        Event::Alert { id, kind, target } => {
            if id == 0
                || !shell
                    .open
                    .lock()
                    .map_err(|_| CLOSED)?
                    .get(label)
                    .ok_or(CLOSED)?
                    .alerts
                    .allows(kind)
            {
                return Ok(None);
            }
            let app = app.clone();
            let label = label.to_owned();
            tauri::async_runtime::spawn(async move {
                match clicked(id, kind).await {
                    Ok(true) => focus(&app, &label, Some(id), target.as_ref()),
                    Ok(false) => {}
                    Err(error) => eprintln!("bonsai-desktop: notification unavailable: {error}"),
                }
            });
        }
    }
    Ok(None)
}

pub(super) fn focus(
    app: &AppHandle,
    label: &str,
    session: Option<u64>,
    target: Option<&PromptTarget>,
) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let _ = app.show();
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    if let Some(id) = session {
        // Serialize the entire target as data. The callback is installed on
        // the server origin by the same script as the one-use token.
        let origin = app.state::<Shell>().open.lock().ok().and_then(|open| {
            open.get(label)?
                .server
                .as_ref()
                .map(|server| server.origin.clone())
        });
        if let Some(origin) = origin
            && let Ok(origin) = serde_json::to_string(&origin)
            && let Ok(target) = serde_json::to_string(&target)
        {
            let _ = window.eval(format!(
                "if (location.origin === {origin}) window.__BONSAI_DESKTOP__?.open?.({id}, {target})"
            ));
        }
    }
}

// A test has no session, action, workspace name or caller-supplied content.
// Never ask for permission here. Only enabling alerts may prompt the user.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const TEST_BODY: &str = "This is a test alert from Bonsai.";

#[cfg(target_os = "macos")]
fn check_banners(
    authorization: mac_usernotifications::AuthorizationStatus,
    alerts: mac_usernotifications::NotificationSettingStatus,
) -> Result<(), &'static str> {
    use mac_usernotifications::{AuthorizationStatus, NotificationSettingStatus};
    match authorization {
        AuthorizationStatus::Authorized | AuthorizationStatus::Ephemeral
            if alerts == NotificationSettingStatus::Enabled =>
        {
            Ok(())
        }
        AuthorizationStatus::Denied | AuthorizationStatus::NotDetermined => {
            Err("Allow Bonsai in System Settings → Notifications, then try again.")
        }
        AuthorizationStatus::Unknown => Err("Could not check notification permissions."),
        _ => Err("Turn on banners for Bonsai in System Settings → Notifications."),
    }
}

#[cfg(target_os = "macos")]
async fn test_alert() -> Result<(), &'static str> {
    use mac_usernotifications::{Notification, get_notification_settings, send};
    mac_usernotifications::check_bundle()
        .map_err(|_| "Open the installed Bonsai.app to test alerts.")?;
    let settings = get_notification_settings()
        .await
        .map_err(|_| "Could not read notification settings.")?;
    check_banners(settings.authorization_status, settings.alert_enabled)?;
    send(Notification::new().title("Bonsai").message(TEST_BODY))
        .await
        .map(|_| ())
        .map_err(|_| "macOS could not send the test alert. Check System Settings → Notifications.")
}

#[cfg(target_os = "linux")]
async fn test_alert() -> Result<(), &'static str> {
    notify_rust::Notification::new()
        .appname("Bonsai")
        .summary("Bonsai")
        .body(TEST_BODY)
        .show_async()
        .await
        .map(|_| ())
        .map_err(|_| "Could not send the test alert. Check your desktop notification service.")
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn test_alert() -> Result<(), &'static str> {
    Err("Native alerts are unavailable on this platform.")
}

#[cfg(target_os = "macos")]
async fn authorize() -> Result<(), &'static str> {
    mac_usernotifications::check_bundle()
        .map_err(|_| "Open the installed Bonsai.app to enable native alerts.")?;
    match mac_usernotifications::request_auth().await {
        Ok(true) => Ok(()),
        _ => Err("Allow Bonsai in System Settings → Notifications, then try again."),
    }
}

#[cfg(target_os = "macos")]
async fn clicked(id: u64, kind: Kind) -> anyhow::Result<bool> {
    let notification = mac_usernotifications::Notification::new()
        .title("Bonsai")
        .message(kind.message(id))
        .timeout(Duration::from_secs(3600));
    let handle = notification.send().await?;
    Ok(handle.response().await?.is_default_action())
}

#[cfg(target_os = "linux")]
async fn authorize() -> Result<(), &'static str> {
    tauri::async_runtime::spawn_blocking(notify_rust::get_capabilities)
        .await
        .map_err(|_| "Could not check desktop notifications.")?
        .map(|_| ())
        .map_err(|_| "No desktop notification service is available.")
}

#[cfg(target_os = "linux")]
async fn clicked(id: u64, kind: Kind) -> anyhow::Result<bool> {
    use notify_rust::{Notification, NotificationResponse};
    let handle = Notification::new()
        .appname("Bonsai")
        .summary("Bonsai")
        .body(&kind.message(id))
        .action("default", "Open")
        .show_async()
        .await?;
    let mut open = false;
    let wait = handle
        .wait_for_action_async(|response| open = matches!(response, NotificationResponse::Default));
    let _ = tokio::time::timeout(Duration::from_secs(3600), wait).await;
    Ok(open)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn authorize() -> Result<(), &'static str> {
    Err("Native alerts are unavailable on this platform.")
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn clicked(_: u64, _: Kind) -> anyhow::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn test_alerts_distinguish_blocked_permissions_from_silent_delivery() {
        use mac_usernotifications::{
            AuthorizationStatus as Auth, NotificationSettingStatus as Alert,
        };
        assert_eq!(check_banners(Auth::Authorized, Alert::Enabled), Ok(()));
        for auth in [Auth::Denied, Auth::NotDetermined] {
            assert!(
                check_banners(auth, Alert::Disabled)
                    .unwrap_err()
                    .contains("Allow Bonsai")
            );
        }
        for auth in [Auth::Provisional, Auth::Authorized] {
            assert!(
                check_banners(auth, Alert::Disabled)
                    .unwrap_err()
                    .contains("banners")
            );
        }
        assert!(check_banners(Auth::Unknown, Alert::Enabled).is_err());
    }

    #[test]
    fn test_alerts_cannot_target_sessions_or_carry_content() {
        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"type":"test"}"#),
            Ok(Event::Test {})
        ));
        for data in [
            r#"{"type":"test","id":9}"#,
            r#"{"type":"test","body":"private"}"#,
        ] {
            assert!(serde_json::from_str::<Event>(data).is_err());
        }
    }

    #[test]
    fn only_known_events_cross_the_bridge() {
        let alert: Event =
            serde_json::from_str(r#"{"type":"alert","id":9,"kind":"approval"}"#).unwrap();
        assert!(matches!(
            alert,
            Event::Alert {
                id: 9,
                kind: Kind::Approval,
                target: None
            }
        ));
        let targeted: Event = serde_json::from_str(
            r#"{"type":"alert","id":9,"kind":"question","target":{"run_id":"run-2","request_id":7}}"#,
        ).unwrap();
        assert!(
            matches!(targeted, Event::Alert { target: Some(PromptTarget { request_id:7, run_id }), .. } if run_id == "run-2")
        );
        for invalid in [
            r#"{"type":"alert","id":9,"kind":"question","target":{"run_id":"run-2","request_id":7,"body":"private"}}"#,
            r#"{"type":"approve","id":9}"#,
            r#"{"type":"alert","id":9,"kind":"permission"}"#,
            r#"{"type":"alert","id":9,"kind":"approval","body":"private"}"#,
            r#"{"type":"alert","id":9,"kind":"done","window":"workspace-2"}"#,
            r#"{"type":"alert","id":"9;quit()","kind":"done"}"#,
        ] {
            assert!(serde_json::from_str::<Event>(invalid).is_err());
        }
        assert_eq!(Kind::Approval.message(9), "Session 9 needs your approval");
    }

    #[test]
    fn alert_settings_are_opt_in_and_workspace_specific() {
        let dir = std::env::temp_dir().join(format!("bonsai-alerts-{}", std::process::id()));
        let a = Path::new("/work/a");
        let b = Path::new("/work/b");
        let mut prefs = Preferences::default();
        assert!(!prefs.allows(Kind::Approval));
        prefs.enabled = true;
        prefs.kinds.insert(Kind::Done, false);
        save(&dir, a, &prefs).unwrap();
        assert!(!load(&dir, b).allows(Kind::Approval));
        save(&dir, b, &Preferences::default()).unwrap();
        assert!(load(&dir, a).allows(Kind::Approval));
        assert!(!load(&dir, a).allows(Kind::Done));
        let file = dir.join("alerts.json");
        std::fs::write(&file, b"broken").unwrap();
        assert!(!load(&dir, a).enabled);
        assert!(save(&dir, a, &prefs).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"broken");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
