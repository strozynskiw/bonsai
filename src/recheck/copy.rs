//! A clean copy of one commit, away from the user's checkout.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;

use crate::util::git::run_git;

/// A copy this old was left behind by a run that was killed.
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// A repository of its own with only the committed files, removed when
/// dropped. It shares the objects of the original and runs none of its hooks.
#[derive(Debug)]
pub(super) struct CleanCopy {
    _folder: tempfile::TempDir,
    root: PathBuf,
}

impl CleanCopy {
    /// Copies `commit` of `repository` into a new folder inside `parent`.
    ///
    /// # Errors
    ///
    /// Fails when Git cannot check the commit out.
    pub(super) async fn create(
        repository: &Path,
        commit: &str,
        parent: &Path,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not create {}", parent.display()))?;
        remove_abandoned(parent);
        let folder = tempfile::Builder::new()
            .prefix(PREFIX)
            .tempdir_in(parent)
            .context("Could not create a folder for the clean copy")?;
        let root = folder.path().canonicalize()?.join("files");
        let mut clone: Vec<OsString> = [
            "clone",
            "--quiet",
            "--shared",
            "--no-checkout",
            "--config",
            "core.hooksPath=/dev/null",
            "--",
        ]
        .map(OsString::from)
        .into();
        clone.extend([repository.into(), root.clone().into()]);
        run_git(repository, clone, &[]).await?;
        let checkout = ["checkout", "--quiet", "--detach", commit].map(OsString::from);
        run_git(&root, checkout, &[])
            .await
            .with_context(|| format!("Could not check out {commit}"))?;
        Ok(Self {
            _folder: folder,
            root,
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }
}

const PREFIX: &str = "recheck-";

/// Builds are large, so copies of killed runs must not pile up.
fn remove_abandoned(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(PREFIX);
        let abandoned = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age > ABANDONED_AFTER);
        if ours
            && abandoned
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            tracing::debug!(%error, "could not remove an old clean copy");
        }
    }
}

// Windows cannot change the time of a folder opened this way.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_old_copies_are_removed() {
        let parent = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - ABANDONED_AFTER * 2;
        for (name, modified) in [
            ("recheck-old", Some(old)),
            ("recheck-new", None),
            ("other", Some(old)),
        ] {
            let path = parent.path().join(name);
            std::fs::create_dir(&path).unwrap();
            if let Some(modified) = modified {
                let folder = std::fs::File::open(&path).unwrap();
                folder.set_modified(modified).unwrap();
            }
        }
        remove_abandoned(parent.path());
        let left = |name: &str| parent.path().join(name).exists();
        assert!(!left("recheck-old") && left("recheck-new") && left("other"));
    }
}
