//! Recently opened workspaces, so launching the app from the dock reopens
//! where the user left off.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "recent-workspaces.json";
const LIMIT: usize = 10;

// Shared by all windows. Keep pins independent of the capped recents list
// and of the main-thread writes that remember open folders and chat ids.
// The list keeps the order the user gave the projects.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pins(Vec<PathBuf>);

impl Pins {
    const FILE: &'static str = "pinned-workspaces.json";

    pub(crate) fn load(dir: &Path) -> Self {
        crate::json_file::display(dir, Self::FILE)
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.iter()
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.position(path).is_some()
    }

    /// Where the user put this project, counted from the top.
    pub(crate) fn position(&self, path: &Path) -> Option<usize> {
        self.0.iter().position(|pin| pin == path)
    }

    pub(crate) fn set(&mut self, dir: &Path, path: PathBuf, pinned: bool) -> anyhow::Result<()> {
        let Self(mut next) = crate::json_file::load(dir, Self::FILE)?;
        if !pinned {
            next.retain(|pin| pin != &path);
        } else if !next.contains(&path) {
            next.push(path);
        }
        self.replace(dir, next)
    }

    /// Put a pinned project in front of another one, or last without one.
    pub(crate) fn arrange(
        &mut self,
        dir: &Path,
        path: &Path,
        before: Option<&Path>,
    ) -> anyhow::Result<()> {
        let Self(mut next) = crate::json_file::load(dir, Self::FILE)?;
        let Some(from) = next.iter().position(|pin| pin == path) else {
            anyhow::bail!("Only pinned projects have an order");
        };
        let moved = next.remove(from);
        let to = before
            .and_then(|before| next.iter().position(|pin| pin == before))
            .unwrap_or(next.len());
        next.insert(to, moved);
        self.replace(dir, next)
    }

    fn replace(&mut self, dir: &Path, next: Vec<PathBuf>) -> anyhow::Result<()> {
        crate::json_file::replace(dir, Self::FILE, &next)?;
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
    /// Load a best-effort display snapshot. Mutations independently validate the file.
    pub fn load(dir: &Path) -> Self {
        crate::json_file::display(dir, FILE)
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
    pub fn save_open(dir: &Path, paths: Vec<PathBuf>) -> anyhow::Result<()> {
        let mut recent: Self = crate::json_file::load(dir, FILE)?;
        for path in paths.iter().rev() {
            recent.push(path);
        }
        recent.open = paths;
        crate::json_file::replace(dir, FILE, &recent)
    }

    /// Persist only the selected chat id for this canonical folder.
    pub fn remember_chat(dir: &Path, path: PathBuf, id: u64) -> anyhow::Result<()> {
        let mut recent: Self = crate::json_file::load(dir, FILE)?;
        if recent.chats.insert(path, id) != Some(id) {
            crate::json_file::replace(dir, FILE, &recent)?;
        }
        Ok(())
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
        Recent::save_open(&dir, vec!["/other".into()])?;
        let mut restored = Pins::load(&dir);
        assert_eq!(pins, restored);
        restored.set(&dir, "/one/repo".into(), false)?;
        assert!(!Pins::load(&dir).contains(Path::new("/one/repo")));
        assert!(Pins::load(&dir).contains(Path::new("/two/repo")));
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn pinned_projects_keep_the_order_the_user_gave_them() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        // Written by a version that sorted the pins by path.
        std::fs::write(root.join(Pins::FILE), r#"["/a","/b","/c"]"#)?;
        let mut pins = Pins::load(root);
        pins.arrange(root, Path::new("/c"), Some(Path::new("/a")))?;
        pins.arrange(root, Path::new("/a"), None)?;
        pins.set(root, "/new".into(), true)?;
        pins.set(root, "/c".into(), true)?;
        assert_eq!(Pins::load(root), pins);
        assert_eq!(
            pins.paths().collect::<Vec<_>>(),
            ["/c", "/b", "/a", "/new"]
                .map(PathBuf::from)
                .iter()
                .collect::<Vec<_>>()
        );
        assert_eq!(pins.position(Path::new("/b")), Some(1));
        assert!(pins.arrange(root, Path::new("/other"), None).is_err());
        assert_eq!(Pins::load(root), pins);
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
    fn round_trips_through_disk_and_skips_missing_folders() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("bonsai-recent-{}", std::process::id()));
        let existing = std::env::temp_dir();
        Recent::save_open(&dir, vec![existing.clone()])?;
        Recent::save_open(
            &dir,
            vec![
                PathBuf::from("/definitely/missing/folder"),
                existing.clone(),
            ],
        )?;
        Recent::remember_chat(&dir, existing.clone(), 42)?;
        let recent = Recent::load(&dir);
        assert_eq!(recent.restore(None), vec![existing.clone()]);
        assert_eq!(recent.chats.get(&existing), Some(&42));
        assert_eq!(recent.workspaces.len(), 2);
        assert_eq!(recent.last_existing(), Some(existing.as_path()));
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn malformed_navigation_files_survive_updates() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let pins_path = root.join(Pins::FILE);
        let invalid = br#"["old",false]"#;
        std::fs::write(&pins_path, invalid)?;
        let mut pins = Pins::load(root);
        assert!(pins.set(root, "new".into(), true).is_err());
        assert_eq!(pins, Pins::default());
        assert_eq!(std::fs::read(&pins_path)?, invalid);

        let file = root.join(FILE);
        for bytes in [
            r#"{"workspaces":["old"],"open":["old"],"chats":{"old":"invalid"}}"#,
            "{",
        ] {
            std::fs::write(&file, bytes)?;
            assert!(Recent::remember_chat(root, "new".into(), 9).is_err());
            assert!(Recent::save_open(root, vec!["new".into()]).is_err());
            assert_eq!(std::fs::read_to_string(&file)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn unreadable_and_failed_replacements_leave_state_intact() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut pins = Pins::default();
        pins.set(root, "old".into(), true)?;
        let path = root.join(Pins::FILE);
        std::fs::remove_file(&path)?;
        std::fs::create_dir(&path)?;
        assert!(pins.set(root, "new".into(), true).is_err());
        assert!(pins.contains(Path::new("old")));
        assert!(!pins.contains(Path::new("new")));
        assert!(crate::json_file::replace(root, Pins::FILE, &pins).is_err());
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(root)?.count(), 1);
        Ok(())
    }

    #[test]
    fn legacy_recents_keep_workspaces_when_chat_changes() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join(FILE), r#"{"workspaces":["old"]}"#)?;
        Recent::remember_chat(dir.path(), "new".into(), 9)?;
        let recent = Recent::load(dir.path());
        assert_eq!(recent.workspaces, [PathBuf::from("old")]);
        assert_eq!(recent.chats.get(Path::new("new")), Some(&9));
        Ok(())
    }
}
