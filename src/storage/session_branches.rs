//! Where a session's finished work went in Git.

use anyhow::{Context, Result};
use sqlx::Row;

use super::{SessionId, Storage};
use crate::util::time::now_ms;

/// The branch a session last committed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionBranch {
    pub branch: String,
    pub commit: String,
    pub pull_request_url: Option<String>,
}

impl Storage {
    /// Records a commit. A pull request stays linked while the session keeps
    /// committing to its branch.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn record_session_commit(
        &self,
        session_id: SessionId,
        branch: &str,
        commit: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO session_branches (session_id, branch, commit_id, updated_at_ms)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(session_id) DO UPDATE SET
              pull_request_url = CASE WHEN branch = excluded.branch THEN pull_request_url END,
              branch = excluded.branch,
              commit_id = excluded.commit_id,
              updated_at_ms = excluded.updated_at_ms
            "#,
        )
        .bind(session_id.as_i64())
        .bind(branch)
        .bind(commit)
        .bind(now_ms())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to record the commit of session {session_id}"))?;
        Ok(())
    }

    /// Links the pull request opened from `branch`.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn record_session_pull_request(
        &self,
        session_id: SessionId,
        branch: &str,
        commit: &str,
        url: &str,
    ) -> Result<()> {
        self.record_session_commit(session_id, branch, commit)
            .await?;
        sqlx::query("UPDATE session_branches SET pull_request_url = ? WHERE session_id = ?")
            .bind(url)
            .bind(session_id.as_i64())
            .execute(&self.pool)
            .await
            .with_context(|| {
                format!("Failed to record the pull request of session {session_id}")
            })?;
        Ok(())
    }

    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn session_branch(
        &self,
        session_id: SessionId,
    ) -> Result<Option<SessionBranch>> {
        let row = sqlx::query(
            "SELECT branch, commit_id, pull_request_url FROM session_branches WHERE session_id = ?",
        )
        .bind(session_id.as_i64())
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("Failed to read the branch of session {session_id}"))?;
        row.map(|row| {
            Ok(SessionBranch {
                branch: row.try_get("branch")?,
                commit: row.try_get("commit_id")?,
                pull_request_url: row.try_get("pull_request_url")?,
            })
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_utils::TestStorage;

    #[tokio::test]
    async fn a_pull_request_stays_linked_to_its_branch_only() {
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let id = fixture.start_session().await;
        assert_eq!(storage.session_branch(id).await.unwrap(), None);

        let url = "https://github.com/ada/project/pull/7";
        storage
            .record_session_pull_request(id, "feat/x", "c1", url)
            .await
            .unwrap();
        storage
            .record_session_commit(id, "feat/x", "c2")
            .await
            .unwrap();
        let saved = storage.session_branch(id).await.unwrap().unwrap();
        assert_eq!(saved.commit, "c2");
        assert_eq!(saved.pull_request_url.as_deref(), Some(url));

        storage
            .record_session_commit(id, "feat/y", "c3")
            .await
            .unwrap();
        assert_eq!(
            storage.session_branch(id).await.unwrap(),
            Some(SessionBranch {
                branch: "feat/y".into(),
                commit: "c3".into(),
                pull_request_url: None,
            })
        );
    }
}
