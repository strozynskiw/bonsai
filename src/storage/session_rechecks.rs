//! What a session's checks came to on a clean copy of its commit.

use anyhow::{Context, Result};

use super::{SessionId, Storage};
use crate::recheck::Recheck;
use crate::util::time::now_ms;

impl Storage {
    /// Replaces the results saved for `session_id`.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn record_session_recheck(
        &self,
        session_id: SessionId,
        recheck: &Recheck,
    ) -> Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO session_rechecks \
             (session_id, commit_id, checks_json, finished_at_ms) VALUES (?, ?, ?, ?)",
        )
        .bind(session_id.as_i64())
        .bind(&recheck.commit)
        .bind(serde_json::to_string(&recheck.checks)?)
        .bind(now_ms())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to save the checks of session {session_id}"))?;
        Ok(())
    }

    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn session_recheck(&self, session_id: SessionId) -> Result<Option<Recheck>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT commit_id, checks_json FROM session_rechecks WHERE session_id = ?",
        )
        .bind(session_id.as_i64())
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("Failed to read the checks of session {session_id}"))?;
        row.map(|(commit, checks)| {
            Ok(Recheck {
                commit,
                checks: serde_json::from_str(&checks)?,
            })
        })
        .transpose()
    }

    /// The session of a project that committed its work last.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn last_finished_session(&self, project_id: i64) -> Result<Option<SessionId>> {
        let id: Option<i64> = sqlx::query_scalar(
            "SELECT session_id FROM session_branches \
             JOIN sessions ON sessions.id = session_id WHERE project_id = ? \
             ORDER BY session_branches.updated_at_ms DESC, session_id DESC LIMIT 1",
        )
        .bind(project_id)
        .fetch_optional(&self.pool)
        .await
        .context("Failed to look for a finished session")?;
        Ok(id.map(SessionId::from_raw))
    }
}
