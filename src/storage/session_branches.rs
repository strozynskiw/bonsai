//! Where a session's finished work went in Git.

use anyhow::{Context, Result};
use sqlx::Row;

use super::{CheckoutCheck, SessionId, Storage};
use crate::finish::CommitReceipt;
use crate::util::time::now_ms;
use crate::verification::{FinalResult, SessionCheck, command_key, final_results};

/// The branch a session last committed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionBranch {
    pub branch: String,
    pub commit: String,
    pub pull_request_url: Option<String>,
}

impl Storage {
    /// Reserve one repair across sessions. A single conditional INSERT keeps
    /// simultaneous watches from both starting, even on different causes.
    ///
    /// # Errors
    ///
    /// Fails if this cause was already tried, another attempt started less
    /// than five minutes ago, or the reservation cannot be saved.
    pub(crate) async fn claim_repair(
        &self,
        session: SessionId,
        url: &str,
        commit: &str,
        cause: &str,
        now: i64,
    ) -> Result<()> {
        let saved = sqlx::query(
            "INSERT INTO pull_request_repairs (url, cause, session_id, commit_id, started_at_ms)
             SELECT ?, ?, ?, ?, ?
             WHERE NOT EXISTS (
                 SELECT 1 FROM pull_request_repairs WHERE url = ? AND started_at_ms > ?
             )
             ON CONFLICT(url, cause) DO NOTHING",
        )
        .bind(url)
        .bind(cause)
        .bind(session.as_i64())
        .bind(commit)
        .bind(now)
        .bind(url)
        .bind(now.saturating_sub(300_000))
        .execute(&self.pool)
        .await
        .context("Could not save this repair attempt")?;
        if saved.rows_affected() == 0 {
            let repeated: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pull_request_repairs WHERE url = ? AND cause = ?)",
            )
            .bind(url)
            .bind(cause)
            .fetch_one(&self.pool)
            .await?;
            anyhow::ensure!(
                !repeated,
                "Bonsai already tried this cause. Inspect the result before continuing manually."
            );
            anyhow::bail!("Wait five minutes between repairs on the same pull request.");
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn record_session_commit(
        &self,
        session_id: SessionId,
        branch: &str,
        commit: &str,
    ) -> Result<()> {
        self.record_finish(
            session_id,
            &CommitReceipt {
                commit: commit.into(),
                branch: branch.into(),
                files: 1,
                combined: None,
            },
        )
        .await
    }

    /// Records a commit. A pull request stays linked while the session keeps
    /// committing to its branch.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn record_finish(
        &self,
        session_id: SessionId,
        receipt: &CommitReceipt,
    ) -> Result<()> {
        let combined = receipt.combined.as_ref();
        sqlx::query(
            r#"
            INSERT INTO session_branches
                (session_id, branch, commit_id, updated_at_ms, combined_checkout, same_tree)
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(session_id) DO UPDATE SET
              pull_request_url = CASE WHEN branch = excluded.branch THEN pull_request_url END,
              branch = excluded.branch,
              commit_id = excluded.commit_id,
              combined_checkout = excluded.combined_checkout,
              same_tree = excluded.same_tree,
              updated_at_ms = excluded.updated_at_ms
            "#,
        )
        .bind(session_id.as_i64())
        .bind(&receipt.branch)
        .bind(&receipt.commit)
        .bind(now_ms())
        .bind(combined.map(|source| source.recovery.as_str()))
        .bind(combined.and_then(|source| source.same_tree))
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to record the commit of session {session_id}"))?;
        Ok(())
    }

    /// Checks for a saved change. A combined checkout has its own evidence,
    /// even when the list is empty or the parent kept working afterwards.
    ///
    /// # Errors
    ///
    /// Fails if the saved link or check records cannot be read.
    pub(crate) async fn finished_checks(
        &self,
        session: SessionId,
        commit: &str,
    ) -> Result<Vec<(SessionCheck, FinalResult)>> {
        let saved = sqlx::query(
            "SELECT b.commit_id, b.combined_checkout IS NOT NULL AS combined, b.same_tree, c.checks_json
             FROM session_branches b LEFT JOIN subagent_checkouts c
               ON c.recovery_id = b.combined_checkout AND c.session_id = b.session_id
             WHERE b.session_id = ?",
        )
        .bind(session.as_i64())
        .fetch_optional(&self.pool)
        .await
        .context("Failed to load the source of a saved change")?;
        if let Some(row) = saved {
            if row.try_get::<&str, _>("commit_id")? != commit {
                return Ok(Vec::new());
            }
            let same = row.try_get::<Option<bool>, _>("same_tree")?;
            if row.try_get::<bool, _>("combined")? {
                let json = row
                    .try_get::<Option<&str>, _>("checks_json")?
                    .context("The saved batch result is missing")?;
                let checks: Vec<CheckoutCheck> =
                    serde_json::from_str(json).context("Could not read the saved batch checks")?;
                return Ok(checks
                    .into_iter()
                    .map(|check| {
                        let result = match same {
                            Some(true) => check.result,
                            Some(false) => FinalResult::FilesChanged,
                            None => FinalResult::Blocked,
                        };
                        let entry = SessionCheck {
                            command: if check.root_command {
                                command_key(&check.command)
                            } else {
                                check.command
                            },
                            directory: None,
                            root_command: check.root_command,
                        };
                        (entry, result)
                    })
                    .collect());
            }
            // An older batch save may lack a checkout link. The parent's
            // checks cannot be attributed to this commit.
            if same == Some(false) {
                return Ok(Vec::new());
            }
        }
        Ok(final_results(&self.load_verification_runs(session).await?))
    }

    /// Links the pull request opened from `branch`.
    ///
    /// # Errors
    ///
    /// Fails on a storage error or when the session now records a different commit.
    pub(crate) async fn record_session_pull_request(
        &self,
        session_id: SessionId,
        branch: &str,
        commit: &str,
        url: &str,
    ) -> Result<()> {
        // A push can outlive a session's next commit. Link the receipt
        // only to the exact work we sent. Keep the commit time used by recheck.
        let linked = sqlx::query(
            r#"
            INSERT INTO session_branches
                (session_id, branch, commit_id, pull_request_url, updated_at_ms)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(session_id) DO UPDATE SET
                pull_request_url = excluded.pull_request_url
            WHERE session_branches.branch = excluded.branch
              AND session_branches.commit_id = excluded.commit_id
            "#,
        )
        .bind(session_id.as_i64())
        .bind(branch)
        .bind(commit)
        .bind(url)
        .bind(now_ms())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to record the pull request of session {session_id}"))?;
        anyhow::ensure!(
            linked.rows_affected() == 1,
            "The session commit changed before the pull request could be linked."
        );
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
    async fn repair_attempts_share_the_limit_across_sessions_and_commits() {
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let one = fixture.start_session().await;
        let two = fixture.start_session().await;
        let url = "https://github.com/ada/project/pull/12";
        let time = now_ms();
        let (first, racing) = tokio::join!(
            storage.claim_repair(one, url, "c1", "cause", time),
            storage.claim_repair(two, url, "c1", "cause", time)
        );
        assert_ne!(first.is_ok(), racing.is_ok());
        let again = storage
            .claim_repair(two, url, "c2", "cause", time + 900_000)
            .await
            .unwrap_err();
        assert!(again.to_string().contains("already tried"), "{again}");
        let soon = storage
            .claim_repair(two, url, "c2", "new", time + 1)
            .await
            .unwrap_err();
        assert!(soon.to_string().contains("five minutes"), "{soon}");
        storage
            .claim_repair(two, url, "c2", "new", time + 300_000)
            .await
            .unwrap();
        storage
            .claim_repair(
                two,
                "https://github.com/ada/project/pull/13",
                "c2",
                "cause",
                time,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn late_pull_request_receipts_do_not_change_the_default_recheck_session() {
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let first = fixture.start_session().await;
        let second = fixture.start_session().await;
        storage
            .record_session_commit(first, "one", "c1")
            .await
            .unwrap();
        storage
            .record_session_commit(second, "two", "c2")
            .await
            .unwrap();

        // Establish commit order without relying on the clock's resolution.
        sqlx::query("UPDATE session_branches SET updated_at_ms = CASE WHEN session_id = ? THEN 1 ELSE 2 END")
            .bind(first.as_i64())
            .execute(&storage.pool)
            .await
            .unwrap();
        let project_id = sqlx::query_scalar("SELECT project_id FROM sessions WHERE id = ?")
            .bind(first.as_i64())
            .fetch_one(&storage.pool)
            .await
            .unwrap();
        assert_eq!(
            storage.last_finished_session(project_id).await.unwrap(),
            Some(second)
        );
        storage
            .record_session_pull_request(
                first,
                "one",
                "c1",
                "https://github.com/ada/project/pull/7",
            )
            .await
            .unwrap();
        assert_eq!(
            storage.last_finished_session(project_id).await.unwrap(),
            Some(second)
        );
    }

    #[tokio::test]
    async fn late_pull_request_receipts_never_move_or_relabel_newer_work() {
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let id = fixture.start_session().await;
        let other = fixture.start_session().await;
        let url = "https://github.com/ada/project/pull/7";
        let stale = "https://github.com/ada/project/pull/1";

        storage
            .record_session_commit(id, "feat/x", "c1")
            .await
            .unwrap();
        storage
            .record_session_commit(id, "feat/x", "c2")
            .await
            .unwrap();
        storage
            .record_session_pull_request(id, "feat/x", "c2", url)
            .await
            .unwrap();
        let same_branch = storage
            .record_session_pull_request(id, "feat/x", "c1", stale)
            .await;
        let saved = storage.session_branch(id).await.unwrap().unwrap();
        assert_eq!(saved.commit, "c2");
        assert_eq!(saved.pull_request_url.as_deref(), Some(url));
        assert!(same_branch.is_err());

        storage
            .record_session_commit(id, "feat/y", "c3")
            .await
            .unwrap();
        let different_branch = storage
            .record_session_pull_request(id, "feat/x", "c2", url)
            .await;
        let saved = storage.session_branch(id).await.unwrap().unwrap();
        assert_eq!(
            (saved.branch.as_str(), saved.commit.as_str()),
            ("feat/y", "c3")
        );
        assert!(saved.pull_request_url.is_none());
        assert!(different_branch.is_err());

        storage
            .record_session_pull_request(other, "feat/x", "c1", stale)
            .await
            .unwrap();
        assert_eq!(storage.session_branch(id).await.unwrap(), Some(saved));
        let linked = storage.session_branch(other).await.unwrap().unwrap();
        assert_eq!(linked.pull_request_url.as_deref(), Some(stale));
    }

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
