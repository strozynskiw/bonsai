//! Recently opened workspaces, so launching the app from the dock reopens
//! where the user left off.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "recent-workspaces.json";
const LIMIT: usize = 10;

// Shared by all windows. Keep pins independent of the capped recents list
// and of the main-thread writes that remember open folders and chat ids.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pins(std::collections::BTreeSet<PathBuf>);

impl Pins {
    const FILE: &'static str = "pinned-workspaces.json";

    pub(crate) fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(Self::FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.iter()
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.0.contains(path)
    }

    pub(crate) fn set(&mut self, dir: &Path, path: PathBuf, pinned: bool) -> anyhow::Result<()> {
        let mut next = self.0.clone();
        if pinned {
            next.insert(path);
        } else {
            next.remove(&path);
        }
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("pins-{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec(&next)?)?;
        std::fs::rename(tmp, dir.join(Self::FILE))?;
        self.0 = next;
        Ok(())
    }
}

/// Most recent first, de-duplicated, capped at [`LIMIT`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub workspaces: Vec<PathBuf>,
    #[serde(default)]
    pub open: Vec<PathBuf>,
    #[serde(default)]
    pub chats: std::collections::BTreeMap<PathBuf, u64>,
}

impl Recent {
    /// Loads the list, treating a missing or unreadable file as empty.
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Only deliberately opened projects are restored. Older installations
    /// have a history but no open list, so recover just their last folder.
    pub fn restore(&self, requested: Option<PathBuf>) -> Vec<PathBuf> {
        let mut paths = self
            .open
            .iter()
            .filter(|p| p.is_dir())
            .cloned()
            .collect::<Vec<_>>();
        if let Some(path) = requested {
            let path = path.canonicalize().unwrap_or(path);
            paths.retain(|p| p != &path);
            paths.insert(0, path);
        } else if self.open.is_empty()
            && let Some(path) = self.last_existing()
        {
            paths.push(path.to_owned());
        }
        paths
    }

    /// Save the open set in most recently focused order.
    pub fn save_open(dir: &Path, paths: Vec<PathBuf>) {
        let mut recent = Self::load(dir);
        for path in paths.iter().rev() {
            recent.push(path);
        }
        recent.open = paths;
        recent.save(dir);
    }

    /// Persist only the selected chat id for this canonical folder.
    pub fn remember_chat(dir: &Path, path: PathBuf, id: u64) {
        let mut recent = Self::load(dir);
        if recent.chats.insert(path, id) != Some(id) {
            recent.save(dir);
        }
    }

    fn save(&self, dir: &Path) {
        let tmp = dir.join(format!("recent-{}.tmp", std::process::id()));
        if std::fs::create_dir_all(dir).is_ok()
            && let Ok(bytes) = serde_json::to_vec_pretty(self)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(tmp, dir.join(FILE));
        }
    }

    fn push(&mut self, workspace: &Path) {
        self.workspaces.retain(|known| known != workspace);
        self.workspaces.insert(0, workspace.to_owned());
        self.workspaces.truncate(LIMIT);
    }

    /// The most recent workspace that still exists.
    pub fn last_existing(&self) -> Option<&Path> {
        self.workspaces
            .iter()
            .map(PathBuf::as_path)
            .find(|path| path.is_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_survive_restarts_and_keep_same_named_projects_distinct() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("bonsai-pins-{}", std::process::id()));
        let mut pins = Pins::default();
        pins.set(&dir, "/one/repo".into(), true)?;
        pins.set(&dir, "/two/repo".into(), true)?;
        Recent::save_open(&dir, vec!["/other".into()]);
        let mut restored = Pins::load(&dir);
        assert_eq!(pins, restored);
        restored.set(&dir, "/one/repo".into(), false)?;
        assert!(!Pins::load(&dir).contains(Path::new("/one/repo")));
        assert!(Pins::load(&dir).contains(Path::new("/two/repo")));
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn remembering_moves_to_front_without_duplicates() {
        let mut recent = Recent::default();
        recent.push(Path::new("/a"));
        recent.push(Path::new("/b"));
        recent.push(Path::new("/a"));
        assert_eq!(
            recent.workspaces,
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
        for i in 0..20 {
            recent.push(&PathBuf::from(format!("/w{i}")));
        }
        assert_eq!(recent.workspaces.len(), LIMIT);
    }

    #[test]
    fn round_trips_through_disk_and_skips_missing_folders() {
        let dir = std::env::temp_dir().join(format!("bonsai-recent-{}", std::process::id()));
        let existing = std::env::temp_dir();
        Recent::save_open(&dir, vec![existing.clone()]);
        Recent::save_open(
            &dir,
            vec![
                PathBuf::from("/definitely/missing/folder"),
                existing.clone(),
            ],
        );
        Recent::remember_chat(&dir, existing.clone(), 42);
        let recent = Recent::load(&dir);
        assert_eq!(recent.restore(None), vec![existing.clone()]);
        assert_eq!(recent.chats.get(&existing), Some(&42));
        assert_eq!(recent.workspaces.len(), 2);
        assert_eq!(recent.last_existing(), Some(existing.as_path()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
