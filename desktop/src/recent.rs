//! Recently opened workspaces, so launching the app from the dock reopens
//! where the user left off.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "recent-workspaces.json";
const LIMIT: usize = 10;

/// Most recent first, de-duplicated, capped at [`LIMIT`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub workspaces: Vec<PathBuf>,
}

impl Recent {
    /// Loads the list, treating a missing or unreadable file as empty.
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Records `workspace` as the most recent and saves, best effort.
    pub fn remember(dir: &Path, workspace: &Path) {
        let mut recent = Self::load(dir);
        recent.push(workspace);
        if std::fs::create_dir_all(dir).is_ok()
            && let Ok(bytes) = serde_json::to_vec_pretty(&recent)
        {
            let _ = std::fs::write(dir.join(FILE), bytes);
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
        Recent::remember(&dir, &existing);
        Recent::remember(&dir, Path::new("/definitely/missing/folder"));
        let recent = Recent::load(&dir);
        assert_eq!(recent.workspaces.len(), 2);
        assert_eq!(recent.last_existing(), Some(existing.as_path()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
