//! The issue a session was started for.

use anyhow::{Context, Result};

use super::{SessionId, Storage};
use crate::forge::IssueAddress;
use crate::util::time::now_ms;

impl Storage {
    /// Links `session_id` to the issue it works on.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn record_session_issue(
        &self,
        session_id: SessionId,
        issue: &IssueAddress,
    ) -> Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO session_issues (session_id, url, created_at_ms) VALUES (?, ?, ?)",
        )
        .bind(session_id.as_i64())
        .bind(issue.url())
        .bind(now_ms())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to record the issue of session {session_id}"))?;
        Ok(())
    }

    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn session_issue(
        &self,
        session_id: SessionId,
    ) -> Result<Option<IssueAddress>> {
        let url: Option<String> =
            sqlx::query_scalar("SELECT url FROM session_issues WHERE session_id = ?")
                .bind(session_id.as_i64())
                .fetch_optional(&self.pool)
                .await
                .with_context(|| format!("Failed to read the issue of session {session_id}"))?;
        url.as_deref().map(IssueAddress::parse).transpose()
    }
}

#[cfg(test)]
mod tests {
    use crate::storage::test_utils::TestStorage;

    #[tokio::test]
    async fn a_session_remembers_its_issue() {
        let fixture = TestStorage::new().await;
        let id = fixture.start_session().await;
        assert_eq!(fixture.storage.session_issue(id).await.unwrap(), None);
        let issue = crate::forge::test_issue().address;
        fixture
            .storage
            .record_session_issue(id, &issue)
            .await
            .unwrap();
        assert_eq!(
            fixture.storage.session_issue(id).await.unwrap(),
            Some(issue)
        );
    }
}
