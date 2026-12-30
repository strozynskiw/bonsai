//! Durable first-message admission. Payloads and authorization references stay
//! private; the server projects only scoped, user-facing queue metadata.
use super::*;
use sqlx::sqlite::SqliteRow;

/// One durable start, including completed admission for crash-safe deduplication.
#[derive(Debug, Clone)]
pub(crate) struct QueuedStartRecord {
    pub id: String,
    pub session_id: SessionId,
    pub payload_json: String,
    pub token_digest: String,
    pub queued_at_ms: i64,
    pub state: String,
    pub reason: Option<String>,
    pub run_id: Option<String>,
}

fn decode(row: SqliteRow) -> Result<QueuedStartRecord> {
    Ok(QueuedStartRecord {
        id: row.try_get("id")?,
        session_id: SessionId::from_raw(row.try_get("session_id")?),
        payload_json: row.try_get("payload_json")?,
        token_digest: row.try_get("token_digest")?,
        queued_at_ms: row.try_get("queued_at_ms")?,
        state: row.try_get("state")?,
        reason: row.try_get("reason")?,
        run_id: row.try_get("run_id")?,
    })
}

impl Storage {
    /// No conversation or admitted work may precede a queued first message.
    pub(crate) async fn start_queue_is_fresh(&self, id: SessionId) -> Result<bool> {
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM transcript_blocks WHERE session_id = ?) AND NOT EXISTS(SELECT 1 FROM server_commands WHERE session_id = ?) AND NOT EXISTS(SELECT 1 FROM task_runs WHERE session_id = ?)")
            .bind(id.as_i64()).bind(id.as_i64()).bind(id.as_i64()).fetch_one(&self.pool).await
            .context("Failed to check queued-start eligibility")
    }

    /// Persist the complete request before acknowledging it. Cancelled starts
    /// may be replaced; an active entry cannot be overwritten by another tab.
    pub(crate) async fn insert_queued_start(
        &self,
        workspace: &str,
        entry: &QueuedStartRecord,
        images: &[SessionImage],
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        self.insert_session_images_in_tx(&mut tx, entry.session_id, images)
            .await?;
        sqlx::query("DELETE FROM server_start_queue WHERE workspace = ? AND session_id = ? AND state = 'cancelled'")
            .bind(workspace).bind(entry.session_id.as_i64()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO server_start_queue(id,workspace,session_id,payload_json,token_digest,queued_at_ms,state) VALUES(?,?,?,?,?,?,'queued')")
            .bind(&entry.id).bind(workspace).bind(entry.session_id.as_i64()).bind(&entry.payload_json)
            .bind(&entry.token_digest).bind(entry.queued_at_ms).execute(&mut *tx).await
            .context("Failed to persist queued start")?;
        tx.commit().await.context("Failed to commit queued start")
    }

    /// Drop images from a cancelled first message only when a command has
    /// not already claimed them, including after interrupted admission.
    ///
    /// # Errors
    /// Returns an error when the queue entry changed or its transaction fails.
    pub(crate) async fn cancel_queued_start(
        &self,
        id: &str,
        session: SessionId,
        images: &[crate::protocol::ImageReference],
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let updated = sqlx::query("UPDATE server_start_queue SET state = 'cancelled', reason = NULL, run_id = NULL WHERE id = ? AND session_id = ? AND state IN ('queued','held')")
            .bind(id).bind(session.as_i64()).execute(&mut *tx).await?;
        anyhow::ensure!(
            updated.rows_affected() == 1,
            "Queued start no longer exists"
        );
        for image in images {
            sqlx::query("DELETE FROM session_images WHERE session_id = ? AND image_id = ? AND NOT EXISTS(SELECT 1 FROM server_commands WHERE session_id = ?)")
                .bind(session.as_i64()).bind(&image.id).bind(session.as_i64()).execute(&mut *tx).await?;
        }
        tx.commit().await.context("Failed to cancel queued start")
    }

    pub(crate) async fn pending_starts(&self, workspace: &str) -> Result<Vec<QueuedStartRecord>> {
        sqlx::query("SELECT * FROM server_start_queue WHERE workspace = ? AND state IN ('queued','starting','held') ORDER BY seq")
            .bind(workspace).fetch_all(&self.pool).await?.into_iter().map(decode).collect()
    }

    pub(crate) async fn queued_start(
        &self,
        workspace: &str,
        session: SessionId,
    ) -> Result<Option<QueuedStartRecord>> {
        sqlx::query("SELECT * FROM server_start_queue WHERE workspace = ? AND session_id = ?")
            .bind(workspace)
            .bind(session.as_i64())
            .fetch_optional(&self.pool)
            .await?
            .map(decode)
            .transpose()
    }

    pub(crate) async fn has_pending_start(
        &self,
        workspace: &str,
        session: SessionId,
    ) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM server_start_queue WHERE workspace = ? AND session_id = ? AND state IN ('queued','starting','held'))")
            .bind(workspace).bind(session.as_i64()).fetch_one(&self.pool).await.context("Failed to inspect queued start")
    }

    pub(crate) async fn set_queued_start_state(
        &self,
        id: &str,
        state: &str,
        reason: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<()> {
        let result = sqlx::query(
            "UPDATE server_start_queue SET state = ?, reason = ?, run_id = ? WHERE id = ?",
        )
        .bind(state)
        .bind(reason)
        .bind(run_id)
        .bind(id)
        .execute(&self.pool)
        .await?;
        anyhow::ensure!(result.rows_affected() == 1, "Queued start no longer exists");
        Ok(())
    }

    /// A process restart never turns stored intent into autonomous execution.
    pub(crate) async fn hold_queued_starts(&self, workspace: &str) -> Result<()> {
        sqlx::query("UPDATE server_start_queue SET state = 'held', reason = 'server_restarted' WHERE workspace = ? AND state IN ('queued','starting')")
            .bind(workspace).execute(&self.pool).await?;
        Ok(())
    }

    pub(crate) async fn release_queued_start(
        &self,
        id: &str,
        payload: &str,
        token_digest: &str,
    ) -> Result<()> {
        let result = sqlx::query("UPDATE server_start_queue SET payload_json = ?, token_digest = ?, state = 'queued', reason = NULL WHERE id = ? AND state = 'held'")
            .bind(payload).bind(token_digest).bind(id).execute(&self.pool).await?;
        anyhow::ensure!(result.rows_affected() == 1, "Queued start is not held");
        Ok(())
    }
}
