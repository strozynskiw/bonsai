//! The folders outside the project a session may read.
use super::*;

impl Storage {
    pub(crate) async fn replace_read_folders_in_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session_id: SessionId,
        folders: &[PathBuf],
        now: i64,
    ) -> Result<()> {
        let json = serde_json::to_string(folders).context("Failed to serialize read folders")?;
        storage_op!(
            tx,
            "update read folders",
            sqlx::query("UPDATE sessions SET read_folders_json = ? WHERE id = ?")
                .bind(json)
                .bind(session_id.as_i64()),
        )?;
        touch_session(tx, session_id, now).await
    }

    pub(super) async fn load_read_folders(&self, session_id: SessionId) -> Result<Vec<PathBuf>> {
        let json: String =
            sqlx::query_scalar("SELECT read_folders_json FROM sessions WHERE id = ?")
                .bind(session_id.as_i64())
                .fetch_one(&self.pool)
                .await
                .context("Failed to load read folders")?;
        serde_json::from_str(&json)
            .with_context(|| format!("Invalid read folders in session {session_id}"))
    }
}
