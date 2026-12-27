//! The home folder that holds the user's own `.bonsai`.
//!
//! Resolve it here, not with `directories`: test builds then get a scratch
//! folder and cannot read or change the settings of whoever runs them.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// The user's home folder.
///
/// # Errors
///
/// Fails when the system does not name one.
#[cfg(not(test))]
pub(crate) fn user_home() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .context("Failed to determine home directory")
}

/// A scratch folder for this test thread, removed when the thread ends.
///
/// # Errors
///
/// Fails when the folder cannot be created or the thread is ending.
#[cfg(test)]
pub(crate) fn user_home() -> Result<PathBuf> {
    use std::cell::OnceCell;

    thread_local! {
        static HOME: OnceCell<tempfile::TempDir> = const { OnceCell::new() };
    }
    HOME.try_with(|home| {
        if let Some(home) = home.get() {
            return Ok(home.path().to_path_buf());
        }
        let created = tempfile::Builder::new()
            .prefix("bonsai-test-home-")
            .tempdir()
            .context("Failed to create a home folder for the test")?;
        Ok(home.get_or_init(|| created).path().to_path_buf())
    })
    .context("The test's home folder is gone")?
}

#[cfg(test)]
mod tests {
    use crate::session::SessionStore;
    use crate::storage::BonsaiPaths;

    #[tokio::test]
    async fn tests_never_reach_the_real_bonsai_folder() {
        let home = super::user_home().unwrap();
        let real = directories::BaseDirs::new().unwrap();
        assert_ne!(home, real.home_dir());

        let paths = BonsaiPaths::discover().unwrap();
        assert_eq!(paths.home_dir(), home.join(".bonsai"));

        // A store that no database backs saves to the file in that folder.
        SessionStore::default().save_async().await.unwrap();
        assert!(home.join(".bonsai/sessions.toml").is_file());

        let gone = std::thread::spawn(|| super::user_home().unwrap())
            .join()
            .unwrap();
        assert_ne!(gone, home, "every test has its own");
        assert!(!gone.exists(), "and leaves nothing behind");
    }
}
