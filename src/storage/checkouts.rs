//! Which subagent worked in which worktree, and how far it got.
//!
//! Each row belongs to a recovery point, which owns the files and commits.

use super::*;
use crate::verification::FinalResult;

/// How far the project's setup commands got in a checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupState {
    /// The project asks for none.
    None,
    /// Not finished. Still so after a crash, since only success clears it.
    Incomplete,
    Ready,
    Failed,
}

impl SetupState {
    pub(crate) const fn as_db_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Incomplete => "incomplete",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    fn parse_db(value: &str) -> Option<Self> {
        [Self::None, Self::Incomplete, Self::Ready, Self::Failed]
            .into_iter()
            .find(|state| state.as_db_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckoutOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

impl CheckoutOutcome {
    pub(crate) const fn as_db_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse_db(value: &str) -> Option<Self> {
        [Self::Succeeded, Self::Failed, Self::Cancelled]
            .into_iter()
            .find(|outcome| outcome.as_db_str() == value)
    }
}

/// One check the subagent ran, and what it says about its final files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CheckoutCheck {
    pub command: String,
    pub result: FinalResult,
    /// The displayed command is unchanged and ran at the project root.
    /// Redacted or scoped labels must not pair with a clean-copy command.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_command: bool,
}

/// What the subagent spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CheckoutUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// `None` when the model has no known price.
    pub cost_micros: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubagentCheckout {
    pub recovery_id: RecoveryId,
    /// The session that delegated the task.
    pub session_id: SessionId,
    pub batch_id: String,
    pub task_id: String,
    pub agent: String,
    /// The checkouts whose results this one started from.
    pub needs: Vec<RecoveryId>,
    /// A number no other unfinished checkout has.
    pub slot: u32,
    pub setup: SetupState,
    pub setup_error: Option<String>,
    /// `None` until the subagent has ended, so also after a crash.
    pub outcome: Option<CheckoutOutcome>,
    pub checks: Vec<CheckoutCheck>,
    pub usage: Option<CheckoutUsage>,
    /// The checkout whose result includes this one's.
    pub part_of: Option<RecoveryId>,
}

impl SubagentCheckout {
    /// The task and how it ended.
    pub(crate) fn headline(&self) -> String {
        let outcome = match self.outcome {
            Some(CheckoutOutcome::Succeeded) => "succeeded",
            Some(CheckoutOutcome::Failed) => "failed",
            Some(CheckoutOutcome::Cancelled) => "cancelled",
            None => "did not finish",
        };
        format!("{} ({}), {outcome}", self.task_id, self.agent)
    }

    /// The task, how it went and what is known about its result, one fact per
    /// line.
    pub(crate) fn describe(&self) -> Vec<String> {
        let mut lines = vec![format!("Task: {}", self.headline())];
        if !self.needs.is_empty() {
            let needs: Vec<&str> = self.needs.iter().map(RecoveryId::as_str).collect();
            lines.push(format!("Builds on: {}", needs.join(", ")));
        }
        if let Some(combined) = &self.part_of {
            lines.push(format!("Part of: {combined}"));
        }
        let setup = match self.setup {
            SetupState::None => None,
            SetupState::Ready => Some("done".to_owned()),
            SetupState::Incomplete => {
                Some("did not finish, so checks in this worktree may fail".to_owned())
            }
            SetupState::Failed => Some(format!(
                "failed: {}",
                self.setup_error.as_deref().unwrap_or("no reason was saved")
            )),
        };
        lines.extend(setup.map(|setup| format!("Setup: {setup}")));
        lines.extend(
            self.checks
                .iter()
                .map(|check| format!("Check: {} {}", check.command, check.result.phrase())),
        );
        if let Some(usage) = self.usage {
            let cost = usage.cost_micros.map_or_else(String::new, |micros| {
                format!(
                    ", {}",
                    crate::context_view::telemetry::format_cost_micros(micros)
                )
            });
            lines.push(format!(
                "Used: {} tokens in, {} out{cost}",
                usage.prompt_tokens, usage.completion_tokens
            ));
        }
        lines
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NewSubagentCheckout<'a> {
    pub session_id: SessionId,
    pub batch_id: &'a str,
    pub task_id: &'a str,
    pub agent: &'a str,
    pub needs: &'a [RecoveryId],
    pub setup: SetupState,
}

impl Storage {
    /// Record a checkout together with its recovery point, before its folder
    /// exists. Returns the slot it got.
    ///
    /// # Errors
    ///
    /// Fails, recording nothing, when storage cannot be written.
    pub(crate) async fn insert_subagent_checkout(
        &self,
        point: NewRecoveryPoint<'_>,
        checkout: NewSubagentCheckout<'_>,
    ) -> Result<u32> {
        let mut tx = self.begin_write().await?;
        let taken: Vec<i64> = sqlx::query_scalar(
            "SELECT c.slot FROM subagent_checkouts c
             JOIN recovery_points r ON r.id = c.recovery_id
             WHERE r.worktree_path IS NOT NULL ORDER BY c.slot",
        )
        .fetch_all(&mut *tx)
        .await
        .context("Failed to look for a free checkout number")?;
        let slot = (1..)
            .find(|slot| !taken.contains(&i64::from(*slot)))
            .context("No checkout number is free")?;
        let id = point.id;
        recovery::insert_point(&mut *tx, point).await?;
        sqlx::query(
            "INSERT INTO subagent_checkouts
             (recovery_id, session_id, batch_id, task_id, agent, needs_json, slot, setup)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id.as_str())
        .bind(checkout.session_id.as_i64())
        .bind(checkout.batch_id)
        .bind(checkout.task_id)
        .bind(checkout.agent)
        .bind(needs_json(checkout.needs)?)
        .bind(i64::from(slot))
        .bind(checkout.setup.as_db_str())
        .execute(&mut *tx)
        .await
        .context("Failed to record a subagent checkout")?;
        tx.commit()
            .await
            .context("Failed to record a subagent checkout")?;
        Ok(slot)
    }

    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn set_checkout_setup(
        &self,
        id: &RecoveryId,
        setup: SetupState,
        error: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE subagent_checkouts SET setup = ?, setup_error = ? WHERE recovery_id = ?",
        )
        .bind(setup.as_db_str())
        .bind(error)
        .bind(id.as_str())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to save the setup of checkout {id}"))?;
        Ok(())
    }

    /// Record how the subagent of a checkout ended.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn finish_subagent_checkout(
        &self,
        id: &RecoveryId,
        outcome: CheckoutOutcome,
        checks: &[CheckoutCheck],
        usage: Option<CheckoutUsage>,
    ) -> Result<()> {
        let tokens = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        sqlx::query(
            "UPDATE subagent_checkouts SET outcome = ?, checks_json = ?,
               prompt_tokens = ?, completion_tokens = ?, cost_micros = ?
             WHERE recovery_id = ?",
        )
        .bind(outcome.as_db_str())
        .bind(serde_json::to_string(checks)?)
        .bind(usage.map(|usage| tokens(usage.prompt_tokens)))
        .bind(usage.map(|usage| tokens(usage.completion_tokens)))
        .bind(usage.and_then(|usage| usage.cost_micros).map(tokens))
        .bind(id.as_str())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to save how checkout {id} ended"))?;
        Ok(())
    }

    /// Record that the files of checkout `id` changed since its checks passed.
    /// Does nothing for a worktree that no subagent worked in.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read or written.
    pub(crate) async fn outdate_checkout_checks(&self, id: &RecoveryId) -> Result<()> {
        let Some(mut checkout) = self.subagent_checkout(id).await? else {
            return Ok(());
        };
        for check in &mut checkout.checks {
            if check.result == FinalResult::Passed {
                check.result = FinalResult::FilesChanged;
            }
        }
        sqlx::query("UPDATE subagent_checkouts SET checks_json = ? WHERE recovery_id = ?")
            .bind(serde_json::to_string(&checkout.checks)?)
            .bind(id.as_str())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to update the checks of checkout {id}"))?;
        Ok(())
    }

    /// Record that the result of checkout `id` is part of that of `combined`.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be written.
    pub(crate) async fn set_part_of(&self, id: &RecoveryId, combined: &RecoveryId) -> Result<()> {
        sqlx::query("UPDATE subagent_checkouts SET part_of = ? WHERE recovery_id = ?")
            .bind(combined.as_str())
            .bind(id.as_str())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to save what checkout {id} is part of"))?;
        Ok(())
    }

    /// The checkouts whose results `combined` includes, oldest first.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn parts_of(&self, combined: &RecoveryId) -> Result<Vec<SubagentCheckout>> {
        sqlx::query(
            "SELECT c.* FROM subagent_checkouts c
             JOIN recovery_points r ON r.id = c.recovery_id
             WHERE c.part_of = ? ORDER BY r.created_at_ms, c.slot",
        )
        .bind(combined.as_str())
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("Failed to list the parts of {combined}"))?
        .iter()
        .map(checkout_from_row)
        .collect()
    }

    /// The subagent's part of a recovery point, if a subagent worked there.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn subagent_checkout(
        &self,
        id: &RecoveryId,
    ) -> Result<Option<SubagentCheckout>> {
        sqlx::query("SELECT * FROM subagent_checkouts WHERE recovery_id = ?")
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("Failed to read checkout {id}"))?
            .map(|row| checkout_from_row(&row))
            .transpose()
    }

    /// The checkouts of a session's subagents that still wait for a decision,
    /// oldest first.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn open_subagent_checkouts(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<SubagentCheckout>> {
        sqlx::query(
            "SELECT c.* FROM subagent_checkouts c
             JOIN recovery_points r ON r.id = c.recovery_id
             WHERE c.session_id = ? AND r.state IN ('active', 'ready', 'failed')
             ORDER BY r.created_at_ms, c.slot",
        )
        .bind(session_id.as_i64())
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("Failed to list the checkouts of session {session_id}"))?
        .iter()
        .map(checkout_from_row)
        .collect()
    }

    /// Has this session captured a delegated result for review since the goal began?
    /// Superseded parts and work the user already applied, kept or discarded
    /// do not count as outstanding.
    pub(crate) async fn has_pending_goal_checkout(
        &self,
        session: SessionId,
        goal_created_at_ms: i64,
    ) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (
               SELECT 1 FROM subagent_checkouts c
               JOIN recovery_points r ON r.id = c.recovery_id
               WHERE c.session_id = ? AND r.created_at_ms >= ?
                 AND c.part_of IS NULL AND r.result_ref IS NOT NULL
                 AND r.state IN ('ready', 'failed')
             )",
        )
        .bind(session.as_i64())
        .bind(goal_created_at_ms)
        .fetch_one(&self.pool)
        .await
        .context("Failed to check whether goal work is awaiting review")
    }

    /// Combined results that wait for a decision, newest first, each with the
    /// session its agents worked for.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn combined_results(
        &self,
        sessions: &[i64],
    ) -> Result<Vec<(SessionId, RecoveryPoint)>> {
        let rows = sqlx::query(
            "SELECT c.session_id, c.recovery_id FROM subagent_checkouts c
             JOIN recovery_points r ON r.id = c.recovery_id
             WHERE c.session_id IN (SELECT value FROM json_each(?))
               AND r.state IN ('ready', 'failed')
               AND EXISTS (SELECT 1 FROM subagent_checkouts p WHERE p.part_of = c.recovery_id)
             ORDER BY r.created_at_ms DESC",
        )
        .bind(serde_json::to_string(sessions)?)
        .fetch_all(&self.pool)
        .await
        .context("Failed to list combined results")?;
        let mut results = Vec::with_capacity(rows.len());
        for row in rows {
            let id = RecoveryId::parse(&row.try_get::<String, _>("recovery_id")?)?;
            let session = SessionId::from_raw(row.try_get("session_id")?);
            results.push((session, self.recovery_point(&id).await?));
        }
        Ok(results)
    }
}

fn needs_json(needs: &[RecoveryId]) -> Result<String> {
    let needs: Vec<&str> = needs.iter().map(RecoveryId::as_str).collect();
    Ok(serde_json::to_string(&needs)?)
}

fn checkout_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<SubagentCheckout> {
    let count = |name: &str| -> Result<Option<u64>> {
        let value: Option<i64> = row.try_get(name)?;
        Ok(value.map(|value| u64::try_from(value).unwrap_or(0)))
    };
    let setup: String = row.try_get("setup")?;
    let outcome: Option<String> = row.try_get("outcome")?;
    let needs: Vec<String> = serde_json::from_str(&row.try_get::<String, _>("needs_json")?)?;
    Ok(SubagentCheckout {
        recovery_id: RecoveryId::parse(&row.try_get::<String, _>("recovery_id")?)?,
        session_id: SessionId::from_raw(row.try_get("session_id")?),
        batch_id: row.try_get("batch_id")?,
        task_id: row.try_get("task_id")?,
        agent: row.try_get("agent")?,
        needs: needs
            .iter()
            .map(|id| RecoveryId::parse(id))
            .collect::<Result<_>>()?,
        slot: u32::try_from(row.try_get::<i64, _>("slot")?)?,
        setup: SetupState::parse_db(&setup)
            .with_context(|| format!("Unknown setup state {setup:?}"))?,
        setup_error: row.try_get("setup_error")?,
        outcome: outcome
            .map(|outcome| {
                CheckoutOutcome::parse_db(&outcome)
                    .with_context(|| format!("Unknown checkout outcome {outcome:?}"))
            })
            .transpose()?,
        checks: serde_json::from_str(&row.try_get::<String, _>("checks_json")?)?,
        usage: count("prompt_tokens")?
            .zip(count("completion_tokens")?)
            .map(|(prompt_tokens, completion_tokens)| {
                Ok::<_, anyhow::Error>(CheckoutUsage {
                    prompt_tokens,
                    completion_tokens,
                    cost_micros: count("cost_micros")?,
                })
            })
            .transpose()?,
        part_of: row
            .try_get::<Option<String>, _>("part_of")?
            .map(|id| RecoveryId::parse(&id))
            .transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn add(storage: &Storage, session: SessionId, id: &str) -> (RecoveryId, u32) {
        let id = RecoveryId::parse(id).unwrap();
        let folder = Path::new("/work/tree").join(id.as_str());
        let slot = storage
            .insert_subagent_checkout(
                NewRecoveryPoint {
                    id: &id,
                    project_path: Path::new("/work"),
                    repository_path: Path::new("/work"),
                    worktree_path: &folder,
                    baseline_ref: "base",
                    source_index_tree: "tree",
                },
                NewSubagentCheckout {
                    session_id: session,
                    batch_id: "call-1",
                    task_id: "store",
                    agent: "writer",
                    needs: &[],
                    setup: SetupState::Incomplete,
                },
            )
            .await
            .unwrap();
        (id, slot)
    }

    #[tokio::test]
    async fn saved_batch_upgrade_withholds_only_possible_checkout_results() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let mut connection = fixture.storage.pool.acquire().await.unwrap();
        // Exercise the migration on a pre-link branch table. Include a
        // merged part, which cannot identify the destination on its own.
        sqlx::raw_sql(
            "CREATE TEMP TABLE session_branches(session_id INTEGER, branch TEXT);
             CREATE TEMP TABLE subagent_checkouts(session_id INTEGER, recovery_id TEXT, part_of TEXT);
             CREATE TEMP TABLE recovery_points(id TEXT, state TEXT, branch_name TEXT);
             INSERT INTO session_branches VALUES (1,'a'),(2,'b'),(3,'c'),(4,'d');
             INSERT INTO subagent_checkouts VALUES (1,'x',NULL),(2,'y',NULL),(3,'z',NULL),(3,'p','z');
             INSERT INTO recovery_points VALUES ('x','kept','a'),('y','merged',NULL),
               ('z','kept','elsewhere'),('p','merged',NULL);"
        ).execute(&mut *connection).await.unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0037_combined_commit.sql"))
            .execute(&mut *connection)
            .await
            .unwrap();
        let flags: Vec<Option<bool>> =
            sqlx::query_scalar("SELECT same_tree FROM session_branches ORDER BY session_id")
                .fetch_all(&mut *connection)
                .await
                .unwrap();
        assert_eq!(flags, [Some(false), Some(false), None, None]);
    }

    #[tokio::test]
    async fn saved_batch_checks_are_bound_to_the_commit_and_their_own_session() {
        use crate::finish::{CombinedSource, CommitReceipt};
        use crate::verification::test_utils::run;

        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let storage = &fixture.storage;
        let (id, _) = add(storage, session, "combined").await;
        storage
            .replace_verification_runs_snapshot(session, &[run("parent", "passed", "a", "a")])
            .await
            .unwrap();
        let receipt = |same_tree| CommitReceipt {
            commit: "c1".into(),
            branch: "saved".into(),
            files: 2,
            combined: Some(CombinedSource {
                recovery: id.clone(),
                same_tree,
            }),
        };
        let checks = || storage.finished_checks(session, "c1");
        storage
            .record_finish(session, &receipt(Some(true)))
            .await
            .unwrap();
        assert!(checks().await.unwrap().is_empty());
        // A pre-upgrade label cannot be treated as an exact root command.
        let old: CheckoutCheck =
            serde_json::from_str(r#"{"command":"make test","result":"passed"}"#).unwrap();
        assert!(!old.root_command);
        storage
            .finish_subagent_checkout(&id, CheckoutOutcome::Succeeded, &[old], None)
            .await
            .unwrap();
        for (same, result) in [
            (Some(true), FinalResult::Passed),
            (Some(false), FinalResult::FilesChanged),
            (None, FinalResult::Blocked),
        ] {
            let saved = receipt(same);
            assert!(
                serde_json::to_value(&saved)
                    .unwrap()
                    .get("combined")
                    .is_none()
            );
            storage.record_finish(session, &saved).await.unwrap();
            let [(entry, actual)] = checks().await.unwrap().try_into().unwrap();
            assert_eq!(actual, result);
            assert_eq!(entry.command, "make test");
            assert!(!entry.root_command);
        }
        let other = fixture.start_session().await;
        storage
            .record_finish(other, &receipt(Some(true)))
            .await
            .unwrap();
        assert!(storage.finished_checks(other, "c1").await.is_err());
        sqlx::query("UPDATE subagent_checkouts SET checks_json = 'bad' WHERE recovery_id = ?")
            .bind(id.as_str())
            .execute(&storage.pool)
            .await
            .unwrap();
        assert!(checks().await.is_err());
        storage
            .record_session_commit(session, "saved", "c2")
            .await
            .unwrap();
        assert!(checks().await.unwrap().is_empty());
        let next = storage.finished_checks(session, "c2").await.unwrap();
        assert_eq!(next[0].0.command, "parent");
    }

    #[tokio::test]
    async fn a_slot_is_free_again_once_its_checkout_is_gone() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let storage = &fixture.storage;
        let (first, slot) = add(storage, session, "a").await;
        assert_eq!(slot, 1);
        assert_eq!(add(storage, session, "b").await.1, 2);
        storage
            .mark_recovery_state(&first, RecoveryState::Merged, None, None, true)
            .await
            .unwrap();
        assert_eq!(add(storage, session, "c").await.1, 1);
        let open = storage.open_subagent_checkouts(session).await.unwrap();
        let open: Vec<&str> = open.iter().map(|one| one.recovery_id.as_str()).collect();
        assert_eq!(open.len(), 2);
        assert!(open.contains(&"b") && open.contains(&"c"));
    }

    #[tokio::test]
    async fn a_checkout_keeps_its_setup_checks_and_usage() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let storage = &fixture.storage;
        let (id, _) = add(storage, session, "a").await;
        let fresh = storage.subagent_checkout(&id).await.unwrap().unwrap();
        assert_eq!(
            (fresh.setup, fresh.outcome, fresh.usage),
            (SetupState::Incomplete, None, None)
        );
        let checks = vec![CheckoutCheck {
            command: "cargo test".to_owned(),
            result: FinalResult::Failed,
            root_command: true,
        }];
        let usage = CheckoutUsage {
            prompt_tokens: 10,
            completion_tokens: 2,
            cost_micros: None,
        };
        storage
            .set_checkout_setup(&id, SetupState::Failed, Some("npm ci failed"))
            .await
            .unwrap();
        storage
            .finish_subagent_checkout(&id, CheckoutOutcome::Cancelled, &checks, Some(usage))
            .await
            .unwrap();
        let ended = storage.subagent_checkout(&id).await.unwrap().unwrap();
        assert_eq!(ended.setup, SetupState::Failed);
        assert_eq!(ended.setup_error.as_deref(), Some("npm ci failed"));
        assert_eq!(ended.outcome, Some(CheckoutOutcome::Cancelled));
        assert_eq!((ended.checks, ended.usage), (checks, Some(usage)));
    }

    #[tokio::test]
    async fn history_with_unapplied_checkouts_cannot_be_deleted() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let storage = &fixture.storage;
        let (id, _) = add(storage, session, "a").await;
        let path = crate::storage::canonical_project_path(fixture.project_path());
        sqlx::query("UPDATE sessions SET status = 'completed', last_heartbeat_ms = NULL")
            .execute(&storage.pool)
            .await
            .unwrap();
        let ids = [session.as_i64()];
        assert!(storage.forget_history(&path, &ids, None).await.is_err());
        storage
            .mark_recovery_state(&id, RecoveryState::Discarded, None, None, true)
            .await
            .unwrap();
        assert!(storage.forget_history(&path, &ids, None).await.unwrap());
    }
}
