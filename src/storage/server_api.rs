//! Durable server authorization and audit data; never stores bearer material.
use super::*;

#[derive(Debug, Clone)]
pub(crate) struct ApiToken {
    pub id: String,
    pub workspace: String,
    pub sessions: Vec<i64>,
    pub scopes: Vec<String>,
    pub expires_at_ms: i64,
}
/// What `GET /sessions` reports per session beside its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApiSessionSummary {
    /// `set_session_title` text, empty when never set.
    pub title: String,
    pub forked_from: Option<i64>,
    pub updated_at_ms: i64,
    pub cost_micros: i64,
    /// Some process heartbeats the session (this server or a peer such as the TUI).
    pub live: bool,
    /// A live owner is running a turn.
    pub working: bool,
    pub run_started_at_ms: Option<i64>,
    /// Bounds of the latest task attempt, independent of the live turn.
    pub task_started_at_ms: Option<i64>,
    pub task_ended_at_ms: Option<i64>,
    /// Current goal state (`active`, `paused`, …), if a goal exists.
    pub goal_state: Option<String>,
    /// Bounded objective for the board; full text remains in the session view.
    pub goal_objective: Option<String>,
    pub todos: TodoProgress,
    pub completion_verification: VerificationSummary,
    pub changed_files: i64,
    pub caveats: i64,
    /// The connection and model the session runs on next.
    pub provider_id: String,
    pub model: String,
    pub reasoning: crate::provider::ReasoningSelection,
    /// Latest persisted completion report's status, if present.
    pub completion_status: Option<String>,
    /// The latest attempt failed to save a result, superseding any saved report.
    pub unsaved_result: bool,
    pub approval_level: Option<crate::tool::ApprovalLevel>,
    pub work_mode: Option<crate::work_mode::WorkMode>,
}

/// Counts only; listing sessions never loads todo contents or transcripts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct TodoProgress {
    pub total: usize,
    pub completed: usize,
    pub in_progress: usize,
    pub cancelled: usize,
}

impl TodoProgress {
    pub(crate) fn from_todos(todos: &[crate::todo::TodoItem]) -> Self {
        let mut progress = Self {
            total: todos.len(),
            ..Self::default()
        };
        for todo in todos {
            match todo.status {
                crate::todo::TodoStatus::Completed => progress.completed += 1,
                crate::todo::TodoStatus::InProgress => progress.in_progress += 1,
                crate::todo::TodoStatus::Cancelled => progress.cancelled += 1,
                crate::todo::TodoStatus::Pending => {}
            }
        }
        progress
    }
}

/// Evidence metadata only: no commands, paths, output or workspace bindings.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct VerificationSummary {
    pub status: Option<crate::verification::VerificationRunStatus>,
    pub freshness: Option<crate::completion_report::CompletionVerificationFreshness>,
    pub passed: usize,
    pub total: usize,
}

/// Read-only metadata for the server's canonical workspace.
#[derive(Debug)]
pub(crate) struct ApiWorkspaceSummary {
    pub project_id: i64,
    pub name: String,
    pub session_count: i64,
    pub last_activity_ms: Option<i64>,
}

impl Storage {
    /// The browser agent's explicit policy, or the legacy server default.
    ///
    /// # Errors
    /// Fails for a missing session, malformed stored level or storage failure.
    pub(crate) async fn session_approval_level(
        &self,
        id: SessionId,
    ) -> Result<Option<crate::tool::ApprovalLevel>> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT server_approval_level FROM sessions WHERE id = ?")
                .bind(id.as_i64())
                .fetch_one(&self.pool)
                .await
                .with_context(|| format!("Failed to read autonomy for session #{id}"))?;
        value
            .map(|value| {
                crate::tool::ApprovalLevel::parse(&value)
                    .filter(|level| level.label() == value)
                    .with_context(|| format!("Invalid stored autonomy for session #{id}: {value}"))
            })
            .transpose()
    }

    /// Save a browser agent's policy without altering the operator ceiling.
    ///
    /// # Errors
    /// Fails for a missing session or storage failure.
    pub(crate) async fn set_session_approval_level(
        &self,
        id: SessionId,
        level: crate::tool::ApprovalLevel,
    ) -> Result<()> {
        let result = sqlx::query("UPDATE sessions SET server_approval_level = ? WHERE id = ?")
            .bind(level.label())
            .bind(id.as_i64())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to save autonomy for session #{id}"))?;
        anyhow::ensure!(result.rows_affected() == 1, "Missing session #{id}");
        Ok(())
    }

    /// The work mode chosen for a browser chat, or `None` to follow the saved one.
    ///
    /// # Errors
    /// Fails for a missing session or storage failure.
    pub(crate) async fn session_work_mode(
        &self,
        id: SessionId,
    ) -> Result<Option<crate::work_mode::WorkMode>> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT server_work_mode FROM sessions WHERE id = ?")
                .bind(id.as_i64())
                .fetch_one(&self.pool)
                .await
                .with_context(|| format!("Failed to read the work mode of session #{id}"))?;
        Ok(value.as_deref().and_then(crate::work_mode::WorkMode::parse))
    }

    /// # Errors
    /// Fails for a missing session or storage failure.
    pub(crate) async fn set_session_work_mode(
        &self,
        id: SessionId,
        mode: crate::work_mode::WorkMode,
    ) -> Result<()> {
        let result = sqlx::query("UPDATE sessions SET server_work_mode = ? WHERE id = ?")
            .bind(mode.as_str())
            .bind(id.as_i64())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to save the work mode of session #{id}"))?;
        anyhow::ensure!(result.rows_affected() == 1, "Missing session #{id}");
        Ok(())
    }

    /// Summarizes only `root`, without registering or modifying any project.
    ///
    /// # Errors
    /// Returns an error when the workspace metadata cannot be read.
    pub(crate) async fn api_workspace_summary(
        &self,
        root: &str,
    ) -> Result<Option<ApiWorkspaceSummary>> {
        let row = sqlx::query(
            "SELECT projects.id, projects.display_name, COUNT(sessions.id) AS session_count,
                    MAX(sessions.updated_at_ms) AS last_activity_ms
             FROM projects LEFT JOIN sessions ON sessions.project_id = projects.id
             WHERE projects.path = ? GROUP BY projects.id",
        )
        .bind(root)
        .fetch_optional(&self.pool)
        .await
        .context("Failed to read server workspace summary")?;
        row.map(|row| {
            Ok(ApiWorkspaceSummary {
                project_id: row.try_get("id")?,
                name: row.try_get("display_name")?,
                session_count: row.try_get("session_count")?,
                last_activity_ms: row.try_get("last_activity_ms")?,
            })
        })
        .transpose()
    }
    /// The built-in agent `bonsai serve` last left the session in
    /// (`coding` or `planning`).
    pub(crate) async fn session_agent_mode(&self, id: SessionId) -> Result<Option<String>> {
        let row = sqlx::query("SELECT agent_mode FROM sessions WHERE id = ?")
            .bind(id.as_i64())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("Failed to read agent mode for session #{id}"))?;
        row.map(|row| row.try_get("agent_mode").map_err(Into::into))
            .transpose()
    }
    pub(crate) async fn set_session_agent_mode(&self, id: SessionId, mode: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET agent_mode = ? WHERE id = ?")
            .bind(mode)
            .bind(id.as_i64())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to save agent mode for session #{id}"))?;
        Ok(())
    }
    pub(crate) async fn api_insert_token(&self, token: &ApiToken, digest: &str) -> Result<()> {
        sqlx::query("INSERT INTO server_tokens(id,digest,workspace,sessions_json,scopes_json,expires_at_ms) VALUES(?,?,?,?,?,?)")
            .bind(&token.id).bind(digest).bind(&token.workspace).bind(serde_json::to_string(&token.sessions)?)
            .bind(serde_json::to_string(&token.scopes)?).bind(token.expires_at_ms).execute(&self.pool).await?;
        Ok(())
    }
    pub(crate) async fn api_token(&self, digest: &str) -> Result<Option<ApiToken>> {
        let row = sqlx::query("SELECT id,workspace,sessions_json,scopes_json,expires_at_ms FROM server_tokens WHERE digest=? AND revoked=0 AND expires_at_ms>?")
            .bind(digest).bind(now_ms()).fetch_optional(&self.pool).await?;
        row.map(|r| {
            Ok(ApiToken {
                id: r.try_get("id")?,
                workspace: r.try_get("workspace")?,
                sessions: serde_json::from_str(&r.try_get::<String, _>("sessions_json")?)?,
                scopes: serde_json::from_str(&r.try_get::<String, _>("scopes_json")?)?,
                expires_at_ms: r.try_get("expires_at_ms")?,
            })
        })
        .transpose()
    }
    /// Moves the expiry of a token that was not revoked, even once it passed.
    pub(crate) async fn api_renew_token(&self, id: &str, expires_at_ms: i64) -> Result<()> {
        sqlx::query("UPDATE server_tokens SET expires_at_ms=? WHERE id=? AND revoked=0")
            .bind(expires_at_ms)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
    /// Confirm ownership and expiry before even opening a possible crash file.
    #[cfg(unix)]
    pub(crate) async fn api_token_expired(&self, workspace: &str, id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM server_tokens WHERE id=? AND workspace=? AND expires_at_ms<=?)",
        )
        .bind(id)
        .bind(workspace)
        .bind(now_ms())
        .fetch_one(&self.pool)
        .await?)
    }
    pub(crate) async fn api_revoke(&self, workspace: &str, id: &str) -> Result<()> {
        let result = sqlx::query("UPDATE server_tokens SET revoked=1 WHERE id=? AND workspace=?")
            .bind(id)
            .bind(workspace)
            .execute(&self.pool)
            .await?;
        anyhow::ensure!(result.rows_affected() == 1, "Unknown token");
        Ok(())
    }
    pub(crate) async fn api_audit(
        &self,
        token: Option<&str>,
        session: Option<i64>,
        run: Option<&str>,
        request: &str,
        action: &str,
        decision: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO server_audit(at_ms,token_id,session_id,run_id,request_id,action,decision) VALUES(?,?,?,?,?,?,?)")
            .bind(now_ms()).bind(token).bind(session).bind(run).bind(request).bind(action).bind(decision).execute(&self.pool).await?;
        Ok(())
    }
    pub(crate) async fn api_mutation(
        &self,
        workspace: &str,
        operation: &str,
        session: i64,
        request: &str,
        digest: &str,
    ) -> Result<Option<Option<String>>> {
        let row = sqlx::query("SELECT digest,result_json FROM server_mutations WHERE workspace=? AND operation=? AND session_id=? AND request_id=?")
            .bind(workspace).bind(operation).bind(session).bind(request).fetch_optional(&self.pool).await?;
        row.map(|row| {
            anyhow::ensure!(
                row.try_get::<String, _>("digest")? == digest,
                "Request ID content conflict"
            );
            Ok(row.try_get("result_json")?)
        })
        .transpose()
    }
    pub(crate) async fn api_admit(
        &self,
        workspace: &str,
        operation: &str,
        session: i64,
        request: &str,
        digest: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO server_mutations(workspace,operation,session_id,request_id,digest) VALUES(?,?,?,?,?)")
            .bind(workspace).bind(operation).bind(session).bind(request).bind(digest).execute(&self.pool).await?;
        Ok(())
    }
    pub(crate) async fn api_finish(
        &self,
        workspace: &str,
        operation: &str,
        session: i64,
        request: &str,
        result: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE server_mutations SET result_json=? WHERE workspace=? AND operation=? AND session_id=? AND request_id=?")
            .bind(result).bind(workspace).bind(operation).bind(session).bind(request).execute(&self.pool).await?;
        Ok(())
    }
    /// Sidebar metadata for the listed sessions, keyed by id. Liveness follows
    /// the peer rule (active status plus a fresh heartbeat), so a crashed
    /// process never reads as working.
    pub(crate) async fn api_session_summaries(
        &self,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, ApiSessionSummary>> {
        let live_floor = now_ms().saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS);
        let rows = sqlx::query(
            "WITH requested AS (SELECT value AS id FROM json_each(?)),
             todo_counts AS (
                SELECT session_id, COUNT(*) AS total,
                       SUM(status = 'completed') AS completed,
                       SUM(status = 'in_progress') AS in_progress,
                       SUM(status = 'cancelled') AS cancelled
                FROM todos WHERE session_id IN (SELECT id FROM requested) GROUP BY session_id
             )
             SELECT sessions.id, sessions.summary, forks.parent_id AS forked_from, sessions.updated_at_ms, sessions.cost_micros,
                    sessions.provider_id, sessions.model, sessions.reasoning_json, sessions.server_approval_level,
                    sessions.server_work_mode,
                    sessions.status = ? AND COALESCE(sessions.last_heartbeat_ms, 0) >= ? AS live,
                    sessions.busy,
                    -- Each heartbeat moves the open timer forward, so the run's
                    -- own start is the one on its unfinished task.
                    CASE WHEN task.ended_at_ms IS NULL
                         THEN MIN(sessions.active_run_started_at_ms, COALESCE(task.started_at_ms, sessions.active_run_started_at_ms))
                         ELSE sessions.active_run_started_at_ms END AS run_start,
                    task.started_at_ms AS task_start, task.ended_at_ms AS task_end,
                    task.outcome AS latest_task_outcome,
                    task.terminal_reason_code AS latest_task_terminal_reason_code,
                    task.terminal_reason_detail AS latest_task_terminal_reason_detail,
                    CASE WHEN json_valid(goal.record_json) THEN json_extract(goal.record_json, '$.state') END AS goal_state,
                    CASE WHEN json_valid(goal.record_json) THEN substr(json_extract(goal.record_json, '$.objective'), 1, 512) END AS goal_objective,
                    COALESCE(todo_counts.total, 0) AS todos_total,
                    COALESCE(todo_counts.completed, 0) AS todos_completed,
                    COALESCE(todo_counts.in_progress, 0) AS todos_in_progress,
                    COALESCE(todo_counts.cancelled, 0) AS todos_cancelled,
                    COALESCE(CASE WHEN json_valid(report.metadata_json) THEN json_array_length(report.metadata_json, '$.changed_files') END, 0) AS changed_files,
                    COALESCE(CASE WHEN json_valid(report.metadata_json) THEN json_array_length(report.metadata_json, '$.caveats') END, 0) AS caveats,
                    CASE WHEN json_valid(report.metadata_json) THEN json_extract(report.metadata_json, '$.status') END AS completion_status,
                    CASE WHEN json_valid(report.metadata_json) THEN json_extract(report.metadata_json, '$.verification.status') END AS verification_status,
                    CASE WHEN json_valid(report.metadata_json) THEN json_extract(report.metadata_json, '$.verification_evidence.freshness') END AS verification_freshness,
                    CASE WHEN json_valid(report.metadata_json) THEN COALESCE(json_array_length(report.metadata_json, '$.verification.checks'), 0) ELSE 0 END AS verification_total,
                    (SELECT COUNT(*) FROM json_each(CASE WHEN json_valid(report.metadata_json) THEN report.metadata_json ELSE '{}' END, '$.verification.checks')
                     WHERE CASE WHEN json_valid(value) THEN json_extract(value, '$.status') END = 'passed') AS verification_passed
             FROM sessions
             LEFT JOIN session_forks forks ON forks.session_id = sessions.id
             LEFT JOIN session_goals goal ON goal.session_id = sessions.id AND goal.is_current = 1
             LEFT JOIN todo_counts ON todo_counts.session_id = sessions.id
             LEFT JOIN task_runs task ON task.id = (
                SELECT id FROM task_runs WHERE session_id = sessions.id
                ORDER BY started_at_ms DESC, id DESC LIMIT 1
             )
             LEFT JOIN transcript_blocks report ON report.session_id = sessions.id AND report.seq = (
                SELECT seq FROM transcript_blocks WHERE session_id = sessions.id AND kind = 'completion_report' ORDER BY seq DESC LIMIT 1
             )
             WHERE sessions.id IN (SELECT id FROM requested)",
        )
        .bind(serde_json::to_string(ids)?)
        .bind(SessionStatus::Active.as_db_str())
        .bind(live_floor)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(Self::decode_api_summary).collect()
    }
    fn decode_api_summary(row: sqlx::sqlite::SqliteRow) -> Result<(i64, ApiSessionSummary)> {
        let live: bool = row.try_get("live")?;
        let (outcome, reason) = super::task_runs::latest_task_result_from_session_row(&row)?;
        let summary = ApiSessionSummary {
            title: row.try_get("summary")?,
            forked_from: row.try_get("forked_from")?,
            updated_at_ms: row.try_get("updated_at_ms")?,
            cost_micros: row.try_get("cost_micros")?,
            live,
            working: live && row.try_get::<i64, _>("busy")? != 0,
            run_started_at_ms: row.try_get("run_start")?,
            task_started_at_ms: row.try_get("task_start")?,
            task_ended_at_ms: row.try_get("task_end")?,
            goal_state: row.try_get("goal_state")?,
            goal_objective: row.try_get("goal_objective")?,
            todos: TodoProgress {
                total: usize::try_from(row.try_get::<i64, _>("todos_total")?)?,
                completed: usize::try_from(row.try_get::<i64, _>("todos_completed")?)?,
                in_progress: usize::try_from(row.try_get::<i64, _>("todos_in_progress")?)?,
                cancelled: usize::try_from(row.try_get::<i64, _>("todos_cancelled")?)?,
            },
            completion_verification: VerificationSummary {
                status: row
                    .try_get::<Option<String>, _>("verification_status")?
                    .as_deref()
                    .and_then(crate::verification::VerificationRunStatus::from_label),
                freshness: row
                    .try_get::<Option<String>, _>("verification_freshness")?
                    .as_deref()
                    .and_then(|label| {
                        use crate::completion_report::CompletionVerificationFreshness as F;
                        match label {
                            "fresh" => Some(F::Fresh),
                            "stale" => Some(F::Stale),
                            "skipped" => Some(F::Skipped),
                            "blocked" => Some(F::Blocked),
                            _ => None,
                        }
                    }),
                passed: usize::try_from(row.try_get::<i64, _>("verification_passed")?)?,
                total: usize::try_from(row.try_get::<i64, _>("verification_total")?)?,
            },
            provider_id: row.try_get("provider_id")?,
            model: row.try_get("model")?,
            reasoning: serde_json::from_str(&row.try_get::<String, _>("reasoning_json")?)
                .unwrap_or_default(),
            changed_files: row.try_get("changed_files")?,
            caveats: row.try_get("caveats")?,
            completion_status: row.try_get("completion_status")?,
            unsaved_result: super::task_runs::is_unsaved_result(outcome, reason.as_ref()),
            approval_level: row
                .try_get::<Option<String>, _>("server_approval_level")?
                .map(|value| {
                    crate::tool::ApprovalLevel::parse(&value)
                        .filter(|level| level.label() == value)
                        .with_context(|| format!("Invalid stored session autonomy: {value}"))
                })
                .transpose()?,
            work_mode: row
                .try_get::<Option<String>, _>("server_work_mode")?
                .as_deref()
                .and_then(crate::work_mode::WorkMode::parse),
        };
        Ok((row.try_get("id")?, summary))
    }
    pub(crate) async fn api_session_ids(
        &self,
        root: &str,
        after: i64,
        limit: i64,
        allowed: &[i64],
    ) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar("SELECT sessions.id FROM sessions JOIN projects ON projects.id=sessions.project_id WHERE projects.path=? AND sessions.id>? AND (?='[]' OR sessions.id IN (SELECT value FROM json_each(?))) ORDER BY sessions.id LIMIT ?")
            .bind(root).bind(after).bind(serde_json::to_string(allowed)?).bind(serde_json::to_string(allowed)?).bind(limit).fetch_all(&self.pool).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn board_uses_only_the_latest_task_interval() {
        let fixture = super::super::test_utils::TestStorage::new().await;
        let storage = &fixture.storage;
        let id = fixture.start_session().await.as_i64();
        for end in [10_i64, 15] {
            sqlx::query("INSERT INTO task_runs(session_id, goal_id, goal, started_at_ms, ended_at_ms, outcome) VALUES (?, 'test', 'task', 5, ?, 'succeeded')")
                .bind(id).bind(end).execute(&storage.pool).await.unwrap();
        }
        let rows = storage.api_session_summaries(&[id]).await.unwrap();
        assert_eq!(rows[&id].task_started_at_ms, Some(5));
        assert_eq!(rows[&id].task_ended_at_ms, Some(15));
    }

    #[tokio::test]
    async fn a_heartbeat_keeps_the_start_of_the_running_task() {
        let fixture = super::super::test_utils::TestStorage::new().await;
        let storage = &fixture.storage;
        let id = fixture.start_session().await;
        let raw = id.as_i64();
        let start =
            async || storage.api_session_summaries(&[raw]).await.unwrap()[&raw].run_started_at_ms;
        assert_eq!(start().await, None);
        sqlx::query("INSERT INTO task_runs(session_id, goal_id, goal, started_at_ms) VALUES (?, 'test', 'task', 5)")
            .bind(raw).execute(&storage.pool).await.unwrap();
        storage.begin_session_run(id).await.unwrap();
        storage.record_session_heartbeat(id, true).await.unwrap();
        assert_eq!(start().await, Some(5));
        // An older, finished task says nothing about this run.
        sqlx::query("UPDATE task_runs SET ended_at_ms = 6, outcome = 'succeeded'")
            .execute(&storage.pool)
            .await
            .unwrap();
        assert!(start().await.unwrap() > 6);
    }

    #[tokio::test]
    async fn board_metadata_is_bounded_counts_todos_and_uses_only_latest_evidence() {
        use crate::completion_report::{
            CompletionEvidenceSnapshot, CompletionReport, CompletionSessionEvidence,
            CompletionStatus, CompletionVerificationEvidence, CompletionVerificationFreshness,
        };
        use crate::protocol::TranscriptItem;
        use crate::verification::{
            VerificationCheck, VerificationCheckStatus, VerificationKind, VerificationRunRecord,
            VerificationRunStatus,
        };
        let fixture = super::super::test_utils::TestStorage::new().await;
        let storage = &fixture.storage;
        let id = fixture.start_session().await;
        let objective = "🪴".repeat(600);
        let goal = crate::goal::GoalRecord {
            id: "board-goal".into(),
            objective,
            state: crate::goal::GoalState::Paused,
            reason: None,
            question_timeout_seconds: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        sqlx::query("INSERT INTO session_goals(goal_id, session_id, is_current, record_json) VALUES (?, ?, 1, ?)")
            .bind(&goal.id).bind(id.as_i64()).bind(serde_json::to_string(&goal).unwrap()).execute(&storage.pool).await.unwrap();
        for (seq, status) in ["completed", "in_progress", "pending", "cancelled"]
            .iter()
            .enumerate()
        {
            sqlx::query("INSERT INTO todos(session_id,seq,content,status) VALUES (?,?,?,?)")
                .bind(id.as_i64())
                .bind(seq as i64)
                .bind("private todo content")
                .bind(status)
                .execute(&storage.pool)
                .await
                .unwrap();
        }
        let mut verification = VerificationRunRecord::running(
            VerificationKind::Test,
            &[VerificationCheck {
                name: "private check".into(),
                command: "PRIVATE_COMMAND=secret run-tests".into(),
            }],
        );
        verification.status = VerificationRunStatus::Passed;
        verification.checks[0].status = VerificationCheckStatus::Passed;
        let mut report = CompletionReport::from_evidence(
            CompletionStatus::Completed,
            CompletionEvidenceSnapshot::default(),
            CompletionSessionEvidence {
                completion_guard: None,
                verification: Some(verification),
                review: None,
                authorization_decisions: &[],
                usage: Default::default(),
                session_budget: Default::default(),
                budget_exhaustion: None,
            },
        );
        report.verification_evidence = Some(CompletionVerificationEvidence {
            freshness: CompletionVerificationFreshness::Fresh,
            workspace_binding: Some("private binding".into()),
            reason: Some("private reason".into()),
        });
        storage
            .replace_transcript_snapshot(
                id,
                &[TranscriptItem::CompletionReport(Box::new(report.clone()))],
            )
            .await
            .unwrap();
        let summaries = storage.api_session_summaries(&[id.as_i64()]).await.unwrap();
        let summary = &summaries[&id.as_i64()];
        assert_eq!(
            summary.goal_objective.as_ref().unwrap().chars().count(),
            512
        );
        assert_eq!(
            summary.todos,
            TodoProgress {
                total: 4,
                completed: 1,
                in_progress: 1,
                cancelled: 1
            }
        );
        assert_eq!(
            summary.completion_verification,
            VerificationSummary {
                status: Some(VerificationRunStatus::Passed),
                freshness: Some(CompletionVerificationFreshness::Fresh),
                passed: 1,
                total: 1
            }
        );
        assert!(
            !serde_json::to_string(&summary.completion_verification)
                .unwrap()
                .contains("private")
        );
        let earlier = report.clone();
        report.verification = None;
        report.verification_evidence = None;
        storage
            .replace_transcript_snapshot(
                id,
                &[
                    TranscriptItem::CompletionReport(Box::new(earlier)),
                    TranscriptItem::CompletionReport(Box::new(report)),
                ],
            )
            .await
            .unwrap();
        let summaries = storage.api_session_summaries(&[id.as_i64()]).await.unwrap();
        assert_eq!(
            summaries[&id.as_i64()].completion_verification,
            VerificationSummary::default()
        );
        assert!(storage.api_session_summaries(&[]).await.unwrap().is_empty());
    }
}
