//! Opt-in removal of old finished sessions. The terminal app and the server
//! share one preference and one definition of "safe to remove".

use anyhow::{Context, Result};
use sqlx::Row;

use super::{Storage, now_ms};

const PREFERENCE: &str = "history_cleanup";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// One pass stays short. The next start or daily pass removes the rest.
const SESSIONS_PER_PASS: i64 = 200;

/// How long finished sessions are kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum HistoryCleanup {
    /// Nothing is removed automatically.
    #[default]
    Off,
    TwoWeeks,
    OneMonth,
    ThreeMonths,
}

impl HistoryCleanup {
    /// Settings labels, in the order the choices cycle.
    pub(crate) const LABELS: &'static [&'static str] = &["off", "14 days", "30 days", "90 days"];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::TwoWeeks => "14 days",
            Self::OneMonth => "30 days",
            Self::ThreeMonths => "90 days",
        }
    }

    pub(crate) fn parse(label: &str) -> Option<Self> {
        [Self::Off, Self::TwoWeeks, Self::OneMonth, Self::ThreeMonths]
            .into_iter()
            .find(|choice| choice.label() == label)
    }

    const fn days(self) -> Option<i64> {
        match self {
            Self::Off => None,
            Self::TwoWeeks => Some(14),
            Self::OneMonth => Some(30),
            Self::ThreeMonths => Some(90),
        }
    }
}

impl Storage {
    /// The saved choice. A missing or unknown value removes nothing.
    pub(crate) async fn history_cleanup(&self) -> Result<HistoryCleanup> {
        Ok(self
            .preference(PREFERENCE)
            .await?
            .as_deref()
            .and_then(HistoryCleanup::parse)
            .unwrap_or_default())
    }

    pub(crate) async fn set_history_cleanup(&self, choice: HistoryCleanup) -> Result<()> {
        self.set_preference(PREFERENCE, choice.label()).await
    }

    /// Removes completed sessions past the saved age in every project and
    /// returns how many went. Archived sessions, open sessions, unfinished
    /// goals, queued starts and unmerged worktrees always stay.
    pub(crate) async fn clean_up_history(&self) -> Result<usize> {
        let Some(days) = self.history_cleanup().await?.days() else {
            return Ok(0);
        };
        let rows = sqlx::query(
            "SELECT s.id, p.path FROM sessions s JOIN projects p ON p.id = s.project_id
             WHERE s.kind = 'task' AND s.status = 'completed' AND s.archived_at_ms IS NULL
               AND s.updated_at_ms < ?
               AND NOT EXISTS (SELECT 1 FROM session_goals g WHERE g.session_id = s.id
                 AND g.is_current = 1 AND NOT (json_valid(g.record_json)
                   AND COALESCE(json_extract(g.record_json, '$.state'), '') = 'complete'))
               AND NOT EXISTS (SELECT 1 FROM server_start_queue q WHERE q.session_id = s.id
                 AND q.state IN ('queued', 'starting', 'held'))
               AND NOT EXISTS (SELECT 1 FROM recovery_points r WHERE r.session_id = s.id
                 AND r.state IN ('active', 'ready', 'failed'))
               AND NOT EXISTS (SELECT 1 FROM subagent_checkouts c
                 JOIN recovery_points r ON r.id = c.recovery_id
                 WHERE c.session_id = s.id AND r.state IN ('active', 'ready', 'failed'))
             ORDER BY s.updated_at_ms LIMIT ?",
        )
        .bind(now_ms().saturating_sub(days * DAY_MS))
        .bind(SESSIONS_PER_PASS)
        .fetch_all(&self.pool)
        .await
        .context("Failed to list old finished sessions")?;
        let mut removed = 0;
        for row in rows {
            let id: i64 = row.try_get("id")?;
            let path: String = row.try_get("path")?;
            // Deleting checks the live owner and unfinished work once more.
            match self.forget_history(&path, &[id], None).await {
                Ok(gone) => removed += usize::from(gone),
                Err(error) => tracing::debug!(%error, session = id, "kept an old session"),
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{SessionId, test_utils::TestStorage};

    async fn age(fixture: &TestStorage, id: SessionId, status: &str, days: i64) {
        sqlx::query("UPDATE sessions SET status = ?, updated_at_ms = ? WHERE id = ?")
            .bind(status)
            .bind(now_ms() - days * DAY_MS)
            .bind(id.as_i64())
            .execute(&fixture.storage.pool)
            .await
            .unwrap();
    }

    async fn remaining(fixture: &TestStorage) -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM sessions ORDER BY id")
            .fetch_all(&fixture.storage.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn cleanup_is_off_until_chosen_and_keeps_everything_unfinished() {
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let mut ids = Vec::new();
        for (status, days) in [
            ("completed", 15),
            ("completed", 13),
            ("completed", 15), // archived below
            ("completed", 15), // unfinished goal below
            ("interrupted", 400),
            ("unverified", 400),
            ("failed", 400),
        ] {
            let id = fixture.start_session().await;
            age(&fixture, id, status, days).await;
            ids.push(id.as_i64());
        }
        sqlx::query("UPDATE sessions SET archived_at_ms = 1 WHERE id = ?")
            .bind(ids[2])
            .execute(&storage.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO session_goals VALUES ('g', ?, 1, '{\"state\":\"paused\"}')")
            .bind(ids[3])
            .execute(&storage.pool)
            .await
            .unwrap();

        assert_eq!(storage.clean_up_history().await.unwrap(), 0);
        assert_eq!(remaining(&fixture).await, ids);

        storage
            .set_history_cleanup(HistoryCleanup::TwoWeeks)
            .await
            .unwrap();
        assert_eq!(storage.clean_up_history().await.unwrap(), 1);
        assert_eq!(remaining(&fixture).await, ids[1..]);
        assert_eq!(storage.clean_up_history().await.unwrap(), 0);
    }

    #[test]
    fn labels_round_trip_and_unknown_values_remove_nothing() {
        for label in HistoryCleanup::LABELS {
            assert_eq!(HistoryCleanup::parse(label).unwrap().label(), *label);
        }
        assert_eq!(HistoryCleanup::parse("1 day"), None);
    }
}
