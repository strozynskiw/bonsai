use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionTargetAvailability {
    Available,
    NotFound,
    DifferentProject,
    Live,
}

enum SessionCreation {
    Task,
    Lifecycle,
    Server(Option<crate::tool::ApprovalLevel>),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct HistoryEntry {
    pub project: i64,
    pub path: String,
    pub agent: HistoryAgent,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct HistoryAgent {
    pub id: i64,
    pub title: String,
    pub model: String,
    pub working: bool,
    pub completion_status: Option<String>,
    pub task_ended_at_ms: Option<i64>,
    pub checks_failed: bool,
    pub updated_at_ms: i64,
}

impl Storage {
    /// Read only the desktop project tree. No workspace locks, migrations,
    /// transcript bodies, queued instructions or provider credentials.
    pub(crate) async fn desktop_history(path: &Path) -> Result<Vec<HistoryEntry>> {
        use sqlx::Connection;
        if !path.try_exists()? {
            return Ok(Vec::new());
        }
        let options = SqliteConnectOptions::new().filename(path).read_only(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        let rows = sqlx::query(
            "SELECT p.id AS project, p.path, s.id, s.summary, s.updated_at_ms,
                    CASE WHEN json_valid(report.metadata_json) THEN json_extract(report.metadata_json, '$.status') END AS completion_status,
                    COALESCE(CASE WHEN json_valid(report.metadata_json) THEN json_extract(report.metadata_json, '$.verification.status') END = 'failed', 0) AS checks_failed,
                    (SELECT ended_at_ms FROM task_runs WHERE session_id = s.id
                     ORDER BY started_at_ms DESC, id DESC LIMIT 1) AS task_ended_at_ms,
                    s.model, s.busy AND s.status = ? AND COALESCE(s.last_heartbeat_ms,0) >= ? AS working
             FROM projects p JOIN sessions s ON p.id = s.project_id
             LEFT JOIN transcript_blocks report ON report.session_id = s.id AND report.seq = (
                 SELECT seq FROM transcript_blocks WHERE session_id = s.id AND kind = 'completion_report'
                 ORDER BY seq DESC LIMIT 1
             )
             WHERE s.kind = 'task' ORDER BY s.updated_at_ms DESC, s.id DESC"
        )
        .bind(SessionStatus::Active.as_db_str())
        .bind(now_ms().saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS))
        .fetch_all(&mut connection).await?;
        rows.into_iter()
            .map(|row| {
                Ok(HistoryEntry {
                    project: row.try_get("project")?,
                    path: row.try_get("path")?,
                    agent: HistoryAgent {
                        id: row.try_get("id")?,
                        title: row.try_get("summary")?,
                        model: row.try_get("model")?,
                        working: row.try_get("working")?,
                        completion_status: row.try_get("completion_status")?,
                        task_ended_at_ms: row.try_get("task_ended_at_ms")?,
                        checks_failed: row.try_get("checks_failed")?,
                        updated_at_ms: row.try_get("updated_at_ms")?,
                    },
                })
            })
            .collect()
    }

    pub async fn ensure_project(&self, path: &Path) -> Result<i64> {
        let path = canonicalize_lossy(path);
        Self::ensure_project_on(&self.pool, &path).await
    }

    async fn ensure_project_on<'e>(
        executor: impl sqlx::Executor<'e, Database = Sqlite>,
        path: &Path,
    ) -> Result<i64> {
        let path_text = path.to_string_lossy().to_string();
        let display_name = path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| path_text.clone());
        sqlx::query_scalar(
            r#"
            INSERT INTO projects (path, display_name)
            VALUES (?, ?)
            ON CONFLICT(path) DO UPDATE SET
              display_name = excluded.display_name
            RETURNING id
            "#,
        )
        .bind(path_text)
        .bind(display_name)
        .fetch_one(executor)
        .await
        .with_context(|| format!("Failed to save project {}", path.display()))
    }

    pub async fn start_session(
        &self,
        project_path: &Path,
        provider_id: &str,
        model: &str,
        reasoning: ReasoningSelection,
    ) -> Result<SessionId> {
        self.create_session(
            project_path,
            provider_id,
            model,
            reasoning,
            SessionCreation::Task,
        )
        .await
    }

    /// Reserve startup/peer identity without claiming that task work began.
    pub(crate) async fn start_lifecycle_session(
        &self,
        project_path: &Path,
        provider_id: &str,
        model: &str,
        reasoning: ReasoningSelection,
    ) -> Result<SessionId> {
        self.create_session(
            project_path,
            provider_id,
            model,
            reasoning,
            SessionCreation::Lifecycle,
        )
        .await
    }

    /// Create an unloaded server session and its approval policy in one insert.
    ///
    /// # Errors
    /// Fails if the project or session cannot be persisted.
    pub(crate) async fn start_server_session(
        &self,
        project_path: &Path,
        selection: &SessionRunSelection,
        level: Option<crate::tool::ApprovalLevel>,
    ) -> Result<SessionId> {
        self.create_session(
            project_path,
            &selection.provider_id,
            &selection.model,
            selection.reasoning,
            SessionCreation::Server(level),
        )
        .await
    }

    async fn create_session(
        &self,
        project_path: &Path,
        provider_id: &str,
        model: &str,
        reasoning: ReasoningSelection,
        creation: SessionCreation,
    ) -> Result<SessionId> {
        let project_id = self.ensure_project(project_path).await?;
        Self::insert_session_on(
            &self.pool,
            project_id,
            project_path,
            provider_id,
            model,
            reasoning,
            creation,
        )
        .await
    }

    async fn insert_session_on<'e>(
        executor: impl sqlx::Executor<'e, Database = Sqlite>,
        project_id: i64,
        project_path: &Path,
        provider_id: &str,
        model: &str,
        reasoning: ReasoningSelection,
        creation: SessionCreation,
    ) -> Result<SessionId> {
        let name = project_path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| project_path.to_string_lossy().to_string());
        let reasoning_json =
            serde_json::to_string(&reasoning).context("Failed to serialize session reasoning")?;
        let conversation_cache_key = crate::provider::new_conversation_cache_key();
        let now = now_ms();
        let (kind, status, level) = match creation {
            SessionCreation::Task => (SessionKind::Task, SessionStatus::Active, None),
            SessionCreation::Lifecycle => (SessionKind::LifecycleOnly, SessionStatus::Active, None),
            SessionCreation::Server(level) => (
                SessionKind::LifecycleOnly,
                SessionStatus::Interrupted,
                level,
            ),
        };

        let id = sqlx::query_scalar(
            r#"
            INSERT INTO sessions (
              project_id, name, provider_id, model, reasoning_json,
              conversation_cache_key, status, started_at_ms, updated_at_ms, kind, server_approval_level
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING id
            "#,
        )
        .bind(project_id)
        .bind(name)
        .bind(provider_id)
        .bind(model)
        .bind(reasoning_json)
        .bind(conversation_cache_key)
        .bind(status.as_db_str())
        .bind(now)
        .bind(now)
        .bind(kind.as_db_str())
        .bind(level.map(crate::tool::ApprovalLevel::label))
        .fetch_one(executor)
        .await
        .context("Failed to create persisted session")?;
        Ok(SessionId::from_raw(id))
    }

    /// Publish the new identity and end the previous session together.
    /// No other connection can observe a replacement while the old task or
    /// its advisory claims still belong to the outgoing session.
    pub(crate) async fn rotate_lifecycle_session(
        &self,
        current: SessionId,
        project_path: &Path,
        execution_root: &Path,
        selection: &SessionRunSelection,
        exit: SessionExit<'_>,
        initial_plan: Option<&SavedPlanSnapshot>,
    ) -> Result<(SessionId, String)> {
        let path = canonicalize_lossy(project_path);
        let root = canonical_project_path(execution_root);
        let mut tx = self
            .begin_write()
            .await
            .context("Failed to begin session rotation")?;
        let project_id = Self::ensure_project_on(&mut *tx, &path).await?;
        let next = Self::insert_session_on(
            &mut *tx,
            project_id,
            project_path,
            &selection.provider_id,
            &selection.model,
            selection.reasoning,
            if initial_plan.is_some() {
                SessionCreation::Task
            } else {
                SessionCreation::Lifecycle
            },
        )
        .await?;
        anyhow::ensure!(next != current, "Cannot rotate missing session {current}");
        Self::supersede_active_task_in_tx(
            &mut tx,
            current,
            now_ms(),
            "A session reset superseded the active task.",
        )
        .await?;
        if let Some(episode) = exit.boundary {
            Self::close_rotation_episode_in_tx(&mut tx, current, episode).await?;
        }
        let updated =
            Self::write_session_termination(&mut *tx, current, &exit.status, exit.reason).await?;
        anyhow::ensure!(updated == 1, "Cannot rotate missing session {current}");
        if exit.status.is_terminal() {
            Self::release_all_peer_claims_on(&mut *tx, current).await?;
        }
        Self::retire_clean_lifecycle_session_on(&mut *tx, current).await?;
        if let Some(saved) = initial_plan {
            self.initialize_saved_plan_session_in_tx(&mut tx, next, saved)
                .await?;
        }
        // The new idle session must be live and own its execution workspace
        // when other connections first see it. No run timer is open yet.
        let now = now_ms();
        // This is a new session, never a fork. Return its cache key before
        // commit so a later lookup cannot strand the old provider identity.
        let cache_key = sqlx::query_scalar(
            "UPDATE sessions SET peer_execution_root = ?, last_heartbeat_ms = ?
             WHERE id = ? RETURNING conversation_cache_key",
        )
        .bind(root)
        .bind(now)
        .bind(next.as_i64())
        .fetch_one(&mut *tx)
        .await
        .context("Failed to publish replacement session")?;
        self.attach_recovery_workspace_session_in_tx(&mut tx, execution_root, next, now)
            .await?;
        tx.commit()
            .await
            .context("Failed to commit session rotation")?;
        Ok((next, cache_key))
    }

    /// Load the opaque provider cache-routing identity for a persisted session.
    pub(crate) async fn conversation_cache_key(&self, session_id: SessionId) -> Result<String> {
        sqlx::query_scalar(
            "SELECT COALESCE(f.cache_key, s.conversation_cache_key) FROM sessions s
             LEFT JOIN session_forks f ON f.session_id = s.id WHERE s.id = ?",
        )
        .bind(session_id.as_i64())
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("Failed to load cache key for session {session_id}"))
    }

    /// Record a liveness heartbeat for `session_id`, carrying whether the
    /// agent is currently running a turn (`busy`) so peers can tell working
    /// from idle. It also checkpoints an open active-run timer, but never
    /// touches `updated_at_ms`, which orders `/resume` by content recency and
    /// must not advance for an idle-but-alive session.
    pub async fn record_session_heartbeat(&self, session_id: SessionId, busy: bool) -> Result<()> {
        let now = now_ms();
        sqlx::query(
            r#"
            UPDATE sessions
            SET active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL AND ? > active_run_started_at_ms
                    THEN ? - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = CASE
                  WHEN active_run_started_at_ms IS NOT NULL THEN ?
                  ELSE NULL
                END,
                last_heartbeat_ms = ?, busy = ?
            WHERE id = ?
            "#,
        )
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(busy)
        .bind(session_id.as_i64())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to record heartbeat for session {session_id}"))?;
        Ok(())
    }

    /// Start one foreground execution segment and return active milliseconds
    /// already consumed by this resumable session. A stale open segment from a
    /// crash is recovered only through its last heartbeat, never through the
    /// idle gap before this resume.
    pub(crate) async fn begin_session_run(&self, session_id: SessionId) -> Result<u64> {
        let now = now_ms();
        let active_run_ms: i64 = sqlx::query_scalar(
            r#"
            UPDATE sessions
            SET active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL
                       AND last_heartbeat_ms IS NOT NULL
                       AND last_heartbeat_ms > active_run_started_at_ms
                    THEN last_heartbeat_ms - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = ?, status = ?, terminal_reason = NULL,
                updated_at_ms = ?, ended_at_ms = NULL
            WHERE id = ?
            RETURNING active_run_ms
            "#,
        )
        .bind(now)
        .bind(SessionStatus::Active.as_db_str())
        .bind(now)
        .bind(session_id.as_i64())
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("Failed to begin active run for session {session_id}"))?;
        Ok(u64::try_from(active_run_ms).unwrap_or(0))
    }

    /// Return cumulative active milliseconds, including an open segment up to
    /// the instant of this query without mutating its start time.
    pub(crate) async fn session_active_run_ms_now(&self, session_id: SessionId) -> Result<u64> {
        let now = now_ms();
        let active_run_ms: i64 = sqlx::query_scalar(
            r#"
            SELECT active_run_ms + CASE
              WHEN active_run_started_at_ms IS NOT NULL AND ? > active_run_started_at_ms
                THEN ? - active_run_started_at_ms
              ELSE 0
            END
            FROM sessions WHERE id = ?
            "#,
        )
        .bind(now)
        .bind(now)
        .bind(session_id.as_i64())
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("Failed to load active time for session {session_id}"))?;
        Ok(u64::try_from(active_run_ms).unwrap_or(0))
    }

    /// Close the current foreground execution segment and return cumulative
    /// active milliseconds. Safe to call more than once; a closed segment is a
    /// no-op.
    pub(crate) async fn finish_session_run(&self, session_id: SessionId) -> Result<u64> {
        let now = now_ms();
        // IMPORTANT LIFECYCLE INVARIANT: closing the active run also clears the
        // peer-visible busy bit. Do not split these updates; a crash between two
        // statements would leave an idle session advertised as permanently busy.
        let active_run_ms: i64 = sqlx::query_scalar(
            r#"
            UPDATE sessions
            SET active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL AND ? > active_run_started_at_ms
                    THEN ? - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = NULL,
                busy = 0
            WHERE id = ?
            RETURNING active_run_ms
            "#,
        )
        .bind(now)
        .bind(now)
        .bind(session_id.as_i64())
        .fetch_one(&self.pool)
        .await
        .with_context(|| format!("Failed to finish active run for session {session_id}"))?;
        Ok(u64::try_from(active_run_ms).unwrap_or(0))
    }

    /// Cumulative active-compute milliseconds this session has spent.
    ///
    /// Distinct from [`Self::session_active_run_ms_now`]: this counter excludes
    /// queue, permission, user, and child waits, because it is incremented from
    /// each timing checkpoint's own compute delta. It is the clock the default
    /// session active-time budget consumes.
    pub(crate) async fn session_active_compute_ms(&self, session_id: SessionId) -> Result<u64> {
        let active_compute_ms: i64 =
            sqlx::query_scalar("SELECT active_compute_ms FROM sessions WHERE id = ?")
                .bind(session_id.as_i64())
                .fetch_one(&self.pool)
                .await
                .with_context(|| {
                    format!("Failed to load active compute time for session {session_id}")
                })?;
        Ok(u64::try_from(active_compute_ms).unwrap_or(0))
    }

    #[cfg(test)]
    pub(crate) async fn session_active_run_ms(&self, session_id: SessionId) -> Result<u64> {
        let active_run_ms: i64 =
            sqlx::query_scalar("SELECT active_run_ms FROM sessions WHERE id = ?")
                .bind(session_id.as_i64())
                .fetch_one(&self.pool)
                .await
                .with_context(|| format!("Failed to load active time for session {session_id}"))?;
        Ok(u64::try_from(active_run_ms).unwrap_or(0))
    }

    pub async fn mark_session_status(
        &self,
        session_id: SessionId,
        status: SessionStatus,
    ) -> Result<()> {
        self.mark_session_termination(session_id, status, None)
            .await
    }

    /// Do not overwrite an already persisted terminal outcome during unload.
    pub(crate) async fn finish_active_session_at_disconnect(
        &self,
        session_id: SessionId,
        status: SessionStatus,
    ) -> Result<()> {
        let now = now_ms();
        let changed = sqlx::query(
            "UPDATE sessions SET status = ?, updated_at_ms = ?, ended_at_ms = ?, busy = 0 \
             WHERE id = ? AND status = 'active'",
        )
        .bind(status.as_db_str())
        .bind(now)
        .bind(now)
        .bind(session_id.as_i64())
        .execute(&self.pool)
        .await
        .context("Failed to finish active session during disconnect")?;
        if changed.rows_affected() != 0 {
            self.release_all_peer_claims(session_id).await?;
        }
        Ok(())
    }

    pub(crate) async fn mark_session_termination(
        &self,
        session_id: SessionId,
        status: SessionStatus,
        reason: Option<crate::run_budget::RunBudgetExhaustion>,
    ) -> Result<()> {
        Self::write_session_termination(&self.pool, session_id, &status, reason).await?;
        // A finished session holds no advisory claims (peers P4).
        if status.is_terminal() {
            self.release_all_peer_claims(session_id).await?;
        }
        Ok(())
    }

    async fn write_session_termination<'e>(
        executor: impl sqlx::Executor<'e, Database = Sqlite>,
        session_id: SessionId,
        status: &SessionStatus,
        reason: Option<crate::run_budget::RunBudgetExhaustion>,
    ) -> Result<u64> {
        let now = now_ms();
        let ended_at = status.is_terminal().then_some(now);
        let terminal_reason = reason
            .map(crate::run_budget::RunBudgetExhaustion::to_json)
            .transpose()?;
        // IMPORTANT LIFECYCLE INVARIANT: no terminal session may remain busy.
        // Peers and `/sessions` treat that bit as live work; leaving it set after
        // interruption creates a permanently running ghost session.
        let updated = sqlx::query(
            r#"
            UPDATE sessions
            SET status = ?, terminal_reason = ?, updated_at_ms = ?,
                ended_at_ms = COALESCE(?, ended_at_ms),
                active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL AND ? > active_run_started_at_ms
                    THEN ? - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = NULL,
                busy = CASE WHEN ? THEN 0 ELSE busy END
            WHERE id = ?
            "#,
        )
        .bind(status.as_db_str())
        .bind(terminal_reason)
        .bind(now)
        .bind(ended_at)
        .bind(now)
        .bind(now)
        .bind(status.is_terminal())
        .bind(session_id.as_i64())
        .execute(executor)
        .await
        .with_context(|| {
            format!(
                "Failed to mark session {session_id} as {}",
                status.as_db_str()
            )
        })?;
        Ok(updated.rows_affected())
    }

    /// Sets the title on the agent's behalf. Returns `false` when the user named
    /// the session, whose title then stays.
    ///
    /// # Errors
    /// Fails when the title cannot be saved.
    pub async fn set_session_summary(&self, session_id: SessionId, summary: &str) -> Result<bool> {
        let now = now_ms();
        let result = sqlx::query(
            r#"
            UPDATE sessions
            SET summary = ?, updated_at_ms = ?
            WHERE id = ? AND title_by_user = 0
            "#,
        )
        .bind(summary.trim())
        .bind(now)
        .bind(session_id.as_i64())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to update session {session_id} title"))?;
        Ok(result.rows_affected() == 1)
    }

    /// Gives a session the title the user typed. Later titles from the agent or
    /// a plan leave it alone. The session keeps its place in lists.
    ///
    /// # Errors
    /// Fails for a missing session or when the title cannot be saved.
    pub(crate) async fn rename_session(&self, session_id: SessionId, title: &str) -> Result<()> {
        let result = sqlx::query("UPDATE sessions SET summary = ?, title_by_user = 1 WHERE id = ?")
            .bind(title)
            .bind(session_id.as_i64())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to rename session #{session_id}"))?;
        anyhow::ensure!(result.rows_affected() == 1, "Missing session #{session_id}");
        Ok(())
    }

    /// Names a session only while it has no title of its own.
    pub(crate) async fn seed_session_summary(&self, id: SessionId, summary: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET summary = ? WHERE id = ? AND TRIM(summary) = ''")
            .bind(summary.trim())
            .bind(id.as_i64())
            .execute(&self.pool)
            .await
            .with_context(|| format!("Failed to name session {id}"))?;
        Ok(())
    }

    pub async fn set_session_run_selection(
        &self,
        session_id: SessionId,
        provider_id: &str,
        model: &str,
        reasoning: ReasoningSelection,
    ) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        Self::write_run_selection(&mut connection, session_id, provider_id, model, reasoning).await
    }

    /// Record model configuration with the selection itself. Only a startup
    /// identity becomes a probe, so changing models preserves existing work.
    pub(super) async fn write_run_selection(
        connection: &mut sqlx::SqliteConnection,
        session_id: SessionId,
        provider_id: &str,
        model: &str,
        reasoning: ReasoningSelection,
    ) -> Result<()> {
        let reasoning_json =
            serde_json::to_string(&reasoning).context("Failed to serialize session reasoning")?;
        let now = now_ms();
        let result = sqlx::query(
            r#"
            UPDATE sessions
            SET provider_id = ?, model = ?, reasoning_json = ?, updated_at_ms = ?,
                kind = CASE WHEN kind = 'lifecycle_only' THEN 'provider_probe' ELSE kind END
            WHERE id = ?
            "#,
        )
        .bind(provider_id)
        .bind(model)
        .bind(reasoning_json)
        .bind(now)
        .bind(session_id.as_i64())
        .execute(connection)
        .await
        .with_context(|| format!("Failed to update run selection for session {session_id}"))?;
        anyhow::ensure!(result.rows_affected() == 1, "Unknown session {session_id}");
        Ok(())
    }

    #[cfg(test)]
    pub async fn switch_active_session(
        &self,
        current_session_id: SessionId,
        next_session_id: SessionId,
        project_path: &Path,
        current_status: SessionStatus,
    ) -> Result<ResumeSessionOutcome> {
        self.switch_active_session_inner(
            current_session_id,
            next_session_id,
            project_path,
            current_status,
            None,
            None,
        )
        .await
    }

    pub(crate) async fn switch_active_session_with_selection(
        &self,
        current_session_id: SessionId,
        next_session_id: SessionId,
        project_path: &Path,
        current_status: SessionStatus,
        next_selection: &SessionRunSelection,
        source_plan: Option<SavedPlanId>,
    ) -> Result<ResumeSessionOutcome> {
        self.switch_active_session_inner(
            current_session_id,
            next_session_id,
            project_path,
            current_status,
            Some(next_selection),
            source_plan,
        )
        .await
    }

    async fn switch_active_session_inner(
        &self,
        current_session_id: SessionId,
        next_session_id: SessionId,
        project_path: &Path,
        current_status: SessionStatus,
        next_selection: Option<&SessionRunSelection>,
        source_plan: Option<SavedPlanId>,
    ) -> Result<ResumeSessionOutcome> {
        let Some(_owner) = self.try_session_owner(next_session_id)? else {
            return Ok(ResumeSessionOutcome::Live);
        };
        let project_path = canonical_project_path(project_path);
        let reasoning_json = next_selection
            .map(|selection| serde_json::to_string(&selection.reasoning))
            .transpose()
            .context("Failed to serialize resumed session reasoning")?;
        let mut tx = self
            .begin_write()
            .await
            .context("Failed to begin session switch transaction")?;
        let now = now_ms();
        let claimed = SessionClaim {
            session_id: next_session_id,
            project_path: &project_path,
            selection: next_selection,
            reasoning_json: reasoning_json.as_deref(),
            now,
        }
        .execute(&mut *tx)
        .await
        .with_context(|| format!("Failed to claim session {next_session_id} for resume"))?;
        if claimed.is_none() {
            tx.rollback()
                .await
                .context("Failed to roll back refused session switch")?;
            return self
                .resume_outcome_for_unclaimed_session(&project_path, next_session_id)
                .await;
        }

        Self::finish_switched_session(&mut tx, current_session_id, current_status, now).await?;
        self.attach_recovery_workspace_session_in_tx(
            &mut tx,
            project_path.as_ref(),
            next_session_id,
            now,
        )
        .await?;
        if let Some(plan_id) = source_plan {
            Self::link_plan_source_on(&mut *tx, next_session_id, plan_id).await?;
        }
        tx.commit()
            .await
            .context("Failed to commit session switch")?;
        Ok(ResumeSessionOutcome::Resumed)
    }
    async fn finish_switched_session(
        tx: &mut Transaction<'_, Sqlite>,
        current_session_id: SessionId,
        current_status: SessionStatus,
        now: i64,
    ) -> Result<()> {
        let completed = sqlx::query(
            r#"
            UPDATE sessions
            SET status = CASE
                  WHEN active_run_started_at_ms IS NULL AND (
                    SELECT outcome FROM task_runs
                    WHERE session_id = sessions.id
                    ORDER BY started_at_ms DESC, id DESC
                    LIMIT 1
                  ) = 'succeeded' THEN 'completed'
                  ELSE ?
                END,
                busy = 0, updated_at_ms = ?, ended_at_ms = COALESCE(ended_at_ms, ?),
                active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL AND ? > active_run_started_at_ms
                    THEN ? - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = NULL,
                busy = 0
            WHERE id = ?
            "#,
        )
        .bind(current_status.as_db_str())
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(current_session_id.as_i64())
        .execute(&mut **tx)
        .await
        .with_context(|| format!("Failed to complete session {current_session_id}"))?;
        anyhow::ensure!(
            completed.rows_affected() == 1,
            "Cannot switch from missing session {current_session_id}"
        );
        Ok(())
    }

    #[cfg(test)]
    pub async fn claim_session_for_resume(
        &self,
        project_path: &Path,
        session_id: SessionId,
    ) -> Result<ResumeSessionOutcome> {
        self.claim_session_for_resume_inner(project_path, session_id, None)
            .await
    }

    pub(crate) async fn claim_session_for_resume_with_selection(
        &self,
        project_path: &Path,
        session_id: SessionId,
        selection: &SessionRunSelection,
    ) -> Result<ResumeSessionOutcome> {
        self.claim_session_for_resume_inner(project_path, session_id, Some(selection))
            .await
    }

    async fn claim_session_for_resume_inner(
        &self,
        project_path: &Path,
        session_id: SessionId,
        selection: Option<&SessionRunSelection>,
    ) -> Result<ResumeSessionOutcome> {
        let Some(owner) = self.try_session_owner(session_id)? else {
            return Ok(ResumeSessionOutcome::Live);
        };
        self.claim_session_with_owner(project_path, session_id, selection, &owner)
            .await
    }

    pub(crate) async fn claim_session_with_owner(
        &self,
        project_path: &Path,
        session_id: SessionId,
        selection: Option<&SessionRunSelection>,
        owner: &super::SessionOwnerGuard,
    ) -> Result<ResumeSessionOutcome> {
        anyhow::ensure!(owner.session_id == session_id, "Wrong session owner");
        let project_path = canonical_project_path(project_path);
        let reasoning_json = selection
            .map(|selection| serde_json::to_string(&selection.reasoning))
            .transpose()
            .context("Failed to serialize resumed session reasoning")?;
        let now = now_ms();
        let claimed = SessionClaim {
            session_id,
            project_path: &project_path,
            selection,
            reasoning_json: reasoning_json.as_deref(),
            now,
        }
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to claim session {session_id} for resume"))?;
        if claimed.is_some() {
            return Ok(ResumeSessionOutcome::Resumed);
        }
        self.resume_outcome_for_unclaimed_session(&project_path, session_id)
            .await
    }

    pub async fn is_session_live(&self, session_id: SessionId) -> Result<bool> {
        let row = sqlx::query("SELECT status, last_heartbeat_ms FROM sessions WHERE id = ?")
            .bind(session_id.as_i64())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("Failed to inspect liveness for session {session_id}"))?;
        let Some(row) = row else {
            return Ok(false);
        };
        let status = SessionStatus::from_db_str(&row.try_get::<String, _>("status")?);
        let heartbeat = row.try_get::<Option<i64>, _>("last_heartbeat_ms")?;
        Ok(status == SessionStatus::Active
            && heartbeat.is_some_and(|heartbeat| {
                heartbeat >= now_ms().saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS)
            }))
    }

    /// Flip every leftover `Active` session for `project_path` (a row that was
    /// never marked terminal because the prior run did not exit cleanly) to
    /// `Interrupted`, then return summaries for the rows promoted *by this call*.
    ///
    /// `current_session_id` is excluded so the freshly started session for this
    /// run is never promoted. A clean exit leaves its row `Completed`, so it is
    /// not `Active` here and produces no summary — the caller uses a non-empty
    /// result as the signal to surface the "Interrupted session found" hint.
    /// The call is idempotent: a second invocation finds nothing `Active` left
    /// to promote and returns an empty vec.
    ///
    /// A session with a **fresh heartbeat** is a live concurrent process, not a
    /// crash leftover, and is never promoted — this is what makes multiple
    /// bonsai sessions in one project root safe. Legacy rows (`NULL`
    /// heartbeat) and stale heartbeats are promoted exactly as before; the
    /// known tradeoff is that a session that crashed less than
    /// [`PEER_LIVENESS_THRESHOLD_MS`](super::peers::PEER_LIVENESS_THRESHOLD_MS)
    /// before a boot survives one cycle as `Active` and is promoted on the
    /// next.
    pub async fn promote_active_sessions_to_interrupted(
        &self,
        project_path: &Path,
        current_session_id: SessionId,
        limit: i64,
    ) -> Result<Vec<SessionSummary>> {
        let project_path = canonical_project_path(project_path);
        let now = now_ms();

        let mut tx = self
            .begin_write()
            .await
            .context("Failed to begin interrupted-session promotion")?;

        let promoted_ids =
            Self::interrupt_stale_sessions(&mut tx, &project_path, current_session_id, now).await?;
        if promoted_ids.is_empty() {
            tx.commit()
                .await
                .context("Failed to commit interrupted-session promotion")?;
            return Ok(Vec::new());
        }

        Self::release_interrupted_work(&mut tx, &promoted_ids, now).await?;
        let placeholders = vec!["?"; promoted_ids.len()].join(", ");
        let query = session_summary_query(
            &format!(
                "sessions.kind = 'task' AND sessions.status = 'interrupted' AND sessions.id IN ({placeholders})"
            ),
            "ORDER BY sessions.updated_at_ms DESC\n            LIMIT ?",
        );
        let mut select = sqlx::query(sqlx::AssertSqlSafe(query));
        for id in &promoted_ids {
            select = select.bind(id);
        }
        let rows = select
            .bind(limit.max(1))
            .fetch_all(&mut *tx)
            .await
            .context("Failed to list interrupted sessions")?;

        tx.commit()
            .await
            .context("Failed to commit interrupted-session promotion")?;

        // A promoted session died without firing its wake subscriptions; fire
        // them now so no waiter stays parked on a crash leftover. Outside the
        // promotion transaction on purpose (firing is idempotent and its own
        // tx); a failure here must not roll back the promotion.
        for id in &promoted_ids {
            let target = SessionId::from_raw(*id);
            if let Err(err) = self.fire_wake_subscriptions(target).await {
                tracing::warn!(
                    error = %format!("{err:#}"),
                    session = %target,
                    "failed to fire wake subscriptions for promoted session"
                );
            }
        }

        rows.into_iter().map(session_summary_from_row).collect()
    }
    async fn interrupt_stale_sessions(
        tx: &mut Transaction<'_, Sqlite>,
        project_path: &str,
        current_session_id: SessionId,
        now: i64,
    ) -> Result<Vec<i64>> {
        let promoted_ids: Vec<i64> = sqlx::query_scalar(
            r#"
            UPDATE sessions
            SET status = ?, updated_at_ms = ?, ended_at_ms = COALESCE(ended_at_ms, ?),
                active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL
                       AND last_heartbeat_ms IS NOT NULL
                       AND last_heartbeat_ms > active_run_started_at_ms
                    THEN last_heartbeat_ms - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = NULL
            WHERE project_id = (SELECT id FROM projects WHERE path = ?)
              AND status = ?
              AND id != ?
              AND (last_heartbeat_ms IS NULL OR last_heartbeat_ms < ?)
            RETURNING id
            "#,
        )
        .bind(SessionStatus::Interrupted.as_db_str())
        .bind(now)
        .bind(now)
        .bind(project_path)
        .bind(SessionStatus::Active.as_db_str())
        .bind(current_session_id.as_i64())
        .bind(now.saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS))
        .fetch_all(&mut **tx)
        .await
        .context("Failed to promote interrupted sessions")?;

        Ok(promoted_ids)
    }
    async fn release_interrupted_work(
        tx: &mut Transaction<'_, Sqlite>,
        promoted_ids: &[i64],
        now: i64,
    ) -> Result<()> {
        // The process died while these sessions were live. Close only active
        // task rows; an outcome persisted before the crash is immutable and
        // must remain independent from the interrupted session lifecycle.
        let placeholders = vec!["?"; promoted_ids.len()].join(", ");
        let finish_tasks = format!(
            "UPDATE task_runs SET outcome = ?, terminal_reason_code = ?, \
             terminal_reason_detail = ?, ended_at_ms = ? \
             WHERE outcome IS NULL AND session_id IN ({placeholders})"
        );
        let mut finish_tasks_query = sqlx::query(sqlx::AssertSqlSafe(finish_tasks))
            .bind(TaskOutcome::Failed.as_db_str())
            .bind(TaskTerminalReasonCode::ProcessInterrupted.as_db_str())
            .bind("The prior Bonsai process ended before this task completed.")
            .bind(now);
        for id in promoted_ids {
            finish_tasks_query = finish_tasks_query.bind(id);
        }
        storage_op!(
            tx,
            "finish tasks from interrupted sessions",
            finish_tasks_query,
        )?;

        // Crash leftovers hold no advisory claims (peers P4); release inside
        // the same transaction as the promotion.
        let release = format!(
            "UPDATE peer_claims SET released_at_ms = ? \
             WHERE released_at_ms IS NULL AND session_id IN ({placeholders})"
        );
        let mut release_query = sqlx::query(sqlx::AssertSqlSafe(release)).bind(now);
        for id in promoted_ids {
            release_query = release_query.bind(id);
        }
        storage_op!(tx, "release promoted sessions' claims", release_query,)?;

        Ok(())
    }

    /// Toggle only the archive marker of the exact task shown in the picker.
    /// The owner lock also protects server sessions with a stale heartbeat.
    pub(crate) async fn toggle_session_archive(
        &self,
        project_path: &Path,
        current: SessionId,
        selected: &SessionSummary,
    ) -> Result<()> {
        let id = selected.id;
        anyhow::ensure!(id != current, "Session #{id} is currently open.");
        let Some(_owner) = self.try_session_owner(id)? else {
            anyhow::bail!("Session #{id} is live in another process.");
        };
        let project_path = canonical_project_path(project_path);
        let mut tx = self.begin_write().await?;
        let now = now_ms();
        let changed = sqlx::query(
            "UPDATE sessions SET archived_at_ms = CASE WHEN archived_at_ms IS NULL THEN ? END
             WHERE id = ? AND project_id = (SELECT id FROM projects WHERE path = ?)
               AND kind = 'task' AND archived_at_ms IS ? AND updated_at_ms = ?
               AND NOT (status = ? AND last_heartbeat_ms IS NOT NULL AND last_heartbeat_ms >= ?)",
        )
        .bind(now)
        .bind(id.as_i64())
        .bind(&project_path)
        .bind(selected.archived_at_ms)
        .bind(selected.updated_at_ms)
        .bind(SessionStatus::Active.as_db_str())
        .bind(now.saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed == 0 {
            tx.rollback().await?;
            match self.session_target_availability(&project_path, id).await? {
                SessionTargetAvailability::NotFound => {
                    anyhow::bail!("Session #{id} no longer exists.")
                }
                SessionTargetAvailability::DifferentProject => {
                    anyhow::bail!("Session #{id} belongs to another project.")
                }
                SessionTargetAvailability::Live => {
                    anyhow::bail!("Session #{id} is live in another process.")
                }
                SessionTargetAvailability::Available => {
                    anyhow::bail!("Session #{id} changed. Review the refreshed list.")
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn recent_sessions_for_project(
        &self,
        project_path: &Path,
        limit: i64,
    ) -> Result<Vec<SessionSummary>> {
        self.sessions_for_project(project_path, limit, SessionListScope::Recent)
            .await
    }

    /// List task sessions by default, or all identities for diagnostics.
    pub async fn sessions_for_project(
        &self,
        project_path: &Path,
        limit: i64,
        scope: SessionListScope,
    ) -> Result<Vec<SessionSummary>> {
        let project_path = canonical_project_path(project_path);
        let where_clause = match scope {
            SessionListScope::Recent => {
                "projects.path = ? AND sessions.kind = 'task' AND sessions.archived_at_ms IS NULL"
            }
            SessionListScope::Tasks => "projects.path = ? AND sessions.kind = 'task'",
            SessionListScope::All => "projects.path = ?",
        };
        let query = session_summary_query(
            where_clause,
            "ORDER BY sessions.updated_at_ms DESC, sessions.id DESC\n            LIMIT ?",
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(project_path)
            .bind(limit.max(1))
            .fetch_all(&self.pool)
            .await
            .context("Failed to list project sessions")?;

        rows.into_iter().map(session_summary_from_row).collect()
    }

    pub async fn latest_prior_session_for_project(
        &self,
        project_path: &Path,
        current_session_id: SessionId,
    ) -> Result<Option<SessionSummary>> {
        let project_path = canonical_project_path(project_path);
        let query = session_summary_query(
            "projects.path = ? AND sessions.kind = 'task' AND sessions.archived_at_ms IS NULL AND sessions.id != ?",
            "ORDER BY sessions.updated_at_ms DESC, sessions.id DESC\n            LIMIT 1",
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(project_path)
            .bind(current_session_id.as_i64())
            .fetch_optional(&self.pool)
            .await
            .context("Failed to resolve latest project session")?;

        row.map(session_summary_from_row).transpose()
    }

    #[cfg(test)]
    pub async fn load_session_snapshot(
        &self,
        session_id: SessionId,
    ) -> Result<Option<SessionSnapshot>> {
        self.load_session_snapshot_inner(session_id, true).await
    }

    /// Runtime resume loader. When the episode kill switch is set, do not
    /// hydrate archive rows that the unwired agent would immediately discard;
    /// this keeps the opt-out inert even for sessions with large old archives.
    pub(crate) async fn load_runtime_session_snapshot(
        &self,
        session_id: SessionId,
    ) -> Result<Option<SessionSnapshot>> {
        #[cfg(test)]
        self.read_counts
            .full
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.load_session_snapshot_inner(session_id, crate::episode::episodes_enabled())
            .await
    }

    async fn load_session_snapshot_inner(
        &self,
        session_id: SessionId,
        include_episodes: bool,
    ) -> Result<Option<SessionSnapshot>> {
        let Some(summary) = self.session_summary(session_id).await? else {
            return Ok(None);
        };
        // Cross-linked rows must share a SQLite read snapshot. A writer may
        // commit an atomic replacement while resume is preparing its state.
        let mut context_tx = self.pool.begin().await?;
        let context_snapshot = self
            .load_context_messages(&mut context_tx, session_id)
            .await?;
        let context_sources = self
            .load_context_sources(&mut context_tx, session_id)
            .await?;
        let native_replay = self.load_native_replay(&mut context_tx, session_id).await?;
        let context_controls = self
            .load_context_controls(&mut context_tx, session_id)
            .await?;
        let context_source_stable_ids = self
            .load_context_source_stable_ids(&mut context_tx, session_id)
            .await?;
        native_replay
            .validate(
                &context_snapshot.messages,
                &context_snapshot.ids,
                &context_sources,
            )
            .with_context(|| format!("Invalid native response replay for session {session_id}"))?;
        context_tx.commit().await?;
        Ok(Some(SessionSnapshot {
            summary,
            transcript: self.load_transcript_items(session_id).await?,
            context_messages: context_snapshot.messages,
            context_message_ids: context_snapshot.ids,
            tool_call_identities: self.load_tool_call_identities(session_id).await?,
            native_replay,
            context_controls,
            context_sources,
            context_source_stable_ids,
            read_evidence: self.load_read_evidence(session_id).await?,
            read_folders: self.load_read_folders(session_id).await?,
            inspection_events: self.load_inspection_events(session_id).await?,
            compaction_events: self.load_compaction_events(session_id).await?,
            episodes: if include_episodes {
                self.load_episodes(session_id).await?
            } else {
                Vec::new()
            },
            usage_turns: self.load_usage_turns(session_id).await?,
            verification_runs: self.load_verification_runs(session_id).await?,
            self_review_runs: self.load_self_review_runs(session_id).await?,
            message_history: self.load_message_history(session_id).await?,
            plan: self.load_plan_snapshot(session_id).await?,
            todos: self.load_todos_snapshot(session_id).await?,
        }))
    }

    pub async fn forget_session(
        &self,
        project_path: &Path,
        session_id: SessionId,
    ) -> Result<ForgetSessionOutcome> {
        let project_path = canonical_project_path(project_path);
        if self
            .forget_history(&project_path, &[session_id.as_i64()], None)
            .await?
        {
            return Ok(ForgetSessionOutcome::Forgotten);
        }
        Ok(
            match self
                .session_target_availability(&project_path, session_id)
                .await?
            {
                SessionTargetAvailability::NotFound => ForgetSessionOutcome::NotFound,
                SessionTargetAvailability::DifferentProject => {
                    ForgetSessionOutcome::DifferentProject
                }
                SessionTargetAvailability::Live | SessionTargetAvailability::Available => {
                    ForgetSessionOutcome::Live
                }
            },
        )
    }

    /// Delete only reviewed IDs. For a whole project the listing must still
    /// match, including sessions created while the confirmation was visible.
    /// Keep project identity, trust, saved plans and files intact.
    pub(crate) async fn forget_history(
        &self,
        path: &str,
        ids: &[i64],
        scope: Option<SessionListScope>,
    ) -> Result<bool> {
        if scope.is_none() && ids.len() != 1 {
            return Ok(false);
        }
        self.delete_reviewed_history(path, ids, scope).await
    }

    /// Remove exactly the chats selected in the history picker, atomically.
    /// No implicit project scope, even if the selection is empty.
    pub(crate) async fn forget_selected_history(&self, path: &str, ids: &[i64]) -> Result<bool> {
        self.delete_reviewed_history(path, ids, None).await
    }

    async fn delete_reviewed_history(
        &self,
        path: &str,
        ids: &[i64],
        scope: Option<SessionListScope>,
    ) -> Result<bool> {
        if ids.is_empty() {
            return Ok(false);
        }
        let targets = serde_json::to_string(ids)?;
        let mut tx = self.begin_write().await?;
        if let Some(scope) = scope {
            let unseen: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN projects p ON p.id=s.project_id
                 WHERE p.path=? AND (? OR s.kind='task')
                 AND s.id NOT IN (SELECT value FROM json_each(?)))",
            )
            .bind(path)
            .bind(scope == SessionListScope::All)
            .bind(&targets)
            .fetch_one(&mut *tx)
            .await?;
            if unseen {
                return Ok(false);
            }
        }
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM server_start_queue WHERE state IN ('queued','starting','held')
               AND session_id IN (SELECT value FROM json_each(?1)))
             OR EXISTS(SELECT 1 FROM recovery_points WHERE state IN ('active','ready','failed')
               AND session_id IN (SELECT value FROM json_each(?1)))
             OR EXISTS(SELECT 1 FROM subagent_checkouts c JOIN recovery_points r
               ON r.id=c.recovery_id WHERE r.state IN ('active','ready','failed')
               AND c.session_id IN (SELECT value FROM json_each(?1)))")
            .bind(&targets).fetch_one(&mut *tx).await?;
        anyhow::ensure!(
            !blocked,
            "Remove queued starts and resolve unfinished worktrees before deleting history."
        );
        let artifacts: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM server_artifacts WHERE session_id IN (SELECT value FROM json_each(?))",
        )
        .bind(&targets)
        .fetch_all(&mut *tx)
        .await?;
        let deleted = sqlx::query(
            "DELETE FROM sessions WHERE id IN (SELECT value FROM json_each(?))
             AND project_id=(SELECT id FROM projects WHERE path=?)
             AND NOT (status='active' AND last_heartbeat_ms IS NOT NULL AND last_heartbeat_ms>=?)",
        )
        .bind(&targets)
        .bind(path)
        .bind(now_ms().saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if deleted != ids.len() as u64 {
            return Ok(false); // Roll back even the idle subset.
        }
        // A server can still own an idle session after its heartbeat expires.
        // BEGIN IMMEDIATE fences new claims until commit. Probe one lock at
        // a time so large projects don't exhaust the file descriptor limit.
        for &id in ids {
            if self.try_session_owner(SessionId::from_raw(id))?.is_none() {
                return Ok(false);
            }
        }
        tx.commit().await?;
        // Metadata deletion is authoritative. File cleanup is best effort.
        if !artifacts.is_empty()
            && let Err(error) = super::artifacts::ArtifactFiles::new(self.home_dir())
                .and_then(|store| store.remove(&artifacts))
        {
            tracing::warn!(%error, "failed to remove forgotten session artifacts");
        }
        Ok(true)
    }

    async fn resume_outcome_for_unclaimed_session(
        &self,
        project_path: &str,
        session_id: SessionId,
    ) -> Result<ResumeSessionOutcome> {
        Ok(
            match self
                .session_target_availability(project_path, session_id)
                .await?
            {
                SessionTargetAvailability::NotFound => ResumeSessionOutcome::NotFound,
                SessionTargetAvailability::DifferentProject => {
                    ResumeSessionOutcome::DifferentProject
                }
                SessionTargetAvailability::Live | SessionTargetAvailability::Available => {
                    ResumeSessionOutcome::Live
                }
            },
        )
    }

    async fn session_target_availability(
        &self,
        project_path: &str,
        session_id: SessionId,
    ) -> Result<SessionTargetAvailability> {
        let row = sqlx::query(
            r#"
            SELECT projects.path, sessions.status, sessions.last_heartbeat_ms
            FROM sessions
            JOIN projects ON projects.id = sessions.project_id
            WHERE sessions.id = ?
            "#,
        )
        .bind(session_id.as_i64())
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("Failed to inspect session {session_id}"))?;
        let Some(row) = row else {
            return Ok(SessionTargetAvailability::NotFound);
        };
        if row.try_get::<String, _>("path")? != project_path {
            return Ok(SessionTargetAvailability::DifferentProject);
        }
        let status = SessionStatus::from_db_str(&row.try_get::<String, _>("status")?);
        let heartbeat = row.try_get::<Option<i64>, _>("last_heartbeat_ms")?;
        if status == SessionStatus::Active
            && heartbeat.is_some_and(|heartbeat| {
                heartbeat >= now_ms().saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS)
            })
        {
            Ok(SessionTargetAvailability::Live)
        } else {
            Ok(SessionTargetAvailability::Available)
        }
    }

    #[cfg(test)]
    pub(crate) async fn update_session_usage(
        &self,
        session_id: SessionId,
        prompt_tokens: u64,
        completion_tokens: u64,
        cost_micros: Option<u64>,
        input_cache: Option<InputCacheUsage>,
    ) -> Result<()> {
        let usage = crate::agent::UsageTotals {
            prompt_tokens,
            completion_tokens,
            cost_micros,
            no_cache_cost_micros: cost_micros,
            input_cache,
        };
        self.update_session_usage_totals(session_id, &usage).await
    }

    pub(crate) async fn update_session_usage_totals(
        &self,
        session_id: SessionId,
        usage: &crate::agent::UsageTotals,
    ) -> Result<()> {
        let mut tx = self
            .begin_write()
            .await
            .context("Failed to begin usage update transaction")?;
        let now = now_ms();
        self.update_session_usage_in_tx(&mut tx, session_id, usage, now)
            .await?;
        tx.commit()
            .await
            .context("Failed to commit usage update transaction")?;
        Ok(())
    }

    pub(crate) async fn update_session_usage_in_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session_id: SessionId,
        usage: &crate::agent::UsageTotals,
        now: i64,
    ) -> Result<()> {
        let input_cache = usage.input_cache.unwrap_or_default();
        sqlx::query(
            r#"
            UPDATE sessions
            SET prompt_token_count = ?,
                completion_token_count = ?,
                cache_read_input_token_count = ?,
                cache_creation_input_token_count = ?,
                cache_measured_input_token_count = ?,
                cost_micros = ?,
                no_cache_cost_micros = COALESCE(
                  (SELECT SUM(no_cache_cost_micros)
                   FROM usage_turns
                   WHERE session_id = ? AND turn_cost_micros IS NOT NULL
                   HAVING COUNT(*) > 0
                     AND COUNT(no_cache_cost_micros) = COUNT(*)
                     AND MIN(turn_cost_micros) >= 0
                     AND MIN(no_cache_cost_micros) >= 0
                     AND SUM(turn_cost_micros) = ?),
                  ?
                ),
                updated_at_ms = ?
            WHERE id = ?
            "#,
        )
        .bind(i64::try_from(usage.prompt_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(usage.completion_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(input_cache.read_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(input_cache.creation_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(input_cache.total_input_tokens).unwrap_or(i64::MAX))
        .bind(encode_cost_micros(usage.cost_micros))
        .bind(session_id.as_i64())
        .bind(encode_cost_micros(usage.cost_micros))
        .bind(encode_cost_micros(usage.no_cache_cost_micros))
        .bind(now)
        .bind(session_id.as_i64())
        .execute(&mut **tx)
        .await
        .with_context(|| format!("Failed to update usage for session {session_id}"))?;
        Ok(())
    }

    /// Session-scoped FTS over the persisted transcript messages (user /
    /// assistant / thinking only — tool bytes never enter this index). Used by
    /// the `recall` tool's query mode; the cross-session [`Self::search_messages`]
    /// stays the TUI `/search` surface.
    pub async fn search_session_messages(
        &self,
        session_id: SessionId,
        query: &str,
        limit: i64,
    ) -> Result<Vec<(String, String)>> {
        let fts_query = fts_literal_query(query);
        let rows = sqlx::query(
            r#"
            SELECT
              messages.role,
              snippet(messages_fts, 0, '[', ']', '...', 12) AS content
            FROM messages_fts
            JOIN messages ON messages.id = messages_fts.rowid
            WHERE messages_fts MATCH ? AND messages.session_id = ?
            ORDER BY rank
            LIMIT ?
            "#,
        )
        .bind(fts_query)
        .bind(session_id.as_i64())
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await
        .context("Failed to search session messages")?;

        rows.into_iter()
            .map(|row| Ok((row.try_get("role")?, row.try_get("content")?)))
            .collect()
    }

    pub async fn search_messages(&self, query: &str, limit: i64) -> Result<Vec<SearchHit>> {
        let fts_query = fts_literal_query(query);
        let rows = sqlx::query(
            r#"
            SELECT
              messages.session_id,
              projects.path AS project_path,
              messages.role,
              snippet(messages_fts, 0, '[', ']', '...', 12) AS content,
              sessions.updated_at_ms
            FROM messages_fts
            JOIN messages ON messages.id = messages_fts.rowid
            JOIN sessions ON sessions.id = messages.session_id
            JOIN projects ON projects.id = sessions.project_id
            WHERE messages_fts MATCH ?
            ORDER BY rank
            LIMIT ?
            "#,
        )
        .bind(fts_query)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await
        .context("Failed to search persisted messages")?;

        rows.into_iter()
            .map(|row| {
                Ok(SearchHit {
                    session_id: SessionId::from_raw(row.try_get("session_id")?),
                    project_path: row.try_get("project_path")?,
                    role: row.try_get("role")?,
                    content: row.try_get("content")?,
                    updated_at_ms: row.try_get("updated_at_ms")?,
                })
            })
            .collect()
    }
    pub(crate) async fn session_summary(
        &self,
        session_id: SessionId,
    ) -> Result<Option<SessionSummary>> {
        let query = session_summary_query("sessions.id = ?", "");
        let row = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(session_id.as_i64())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("Failed to load session {session_id}"))?;

        row.map(session_summary_from_row).transpose()
    }
}

fn reasoning_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ReasoningSelection> {
    let reasoning_json: String = row.try_get("reasoning_json")?;
    serde_json::from_str(&reasoning_json).context("Failed to parse persisted session reasoning")
}

fn session_summary_query(where_clause: &str, suffix: &str) -> String {
    format!(
        r#"
            SELECT
{SESSION_SUMMARY_PROJECTION}
            FROM sessions
            JOIN projects ON projects.id = sessions.project_id
            LEFT JOIN task_runs AS latest_task ON latest_task.id = (
              SELECT task_runs.id
              FROM task_runs
              WHERE task_runs.session_id = sessions.id
              ORDER BY task_runs.started_at_ms DESC, task_runs.id DESC
              LIMIT 1
            )
            LEFT JOIN messages ON messages.session_id = sessions.id
            WHERE {where_clause}
            GROUP BY sessions.id
            {suffix}
            "#
    )
}

fn session_summary_from_row(row: sqlx::sqlite::SqliteRow) -> Result<SessionSummary> {
    let id = SessionId::from_raw(
        row.try_get("id")
            .context("Persisted session row has no valid id")?,
    );
    let decode = || -> Result<SessionSummary> {
        Ok(SessionSummary {
            id,
            project_path: row.try_get("project_path")?,
            name: row.try_get("name")?,
            summary: row.try_get("summary")?,
            provider_id: row.try_get("provider_id")?,
            model: row.try_get("model")?,
            reasoning: reasoning_from_row(&row)?,
            status: SessionStatus::from_db_str(&row.try_get::<String, _>("status")?),
            kind: SessionKind::from_db_str(&row.try_get::<String, _>("kind")?),
            lifecycle_diagnostic: row.try_get("lifecycle_diagnostic")?,
            terminal_reason: row
                .try_get::<Option<String>, _>("terminal_reason")?
                .map(|value| crate::run_budget::RunBudgetExhaustion::from_json(&value))
                .transpose()?,
            latest_task: super::task_runs::latest_task_run_from_session_row(&row, id)?
                .map(Box::new),
            updated_at_ms: row.try_get("updated_at_ms")?,
            archived_at_ms: row.try_get("archived_at_ms")?,
            message_count: row.try_get("message_count")?,
            prompt_token_count: row.try_get("prompt_token_count")?,
            completion_token_count: row.try_get("completion_token_count")?,
            cache_read_input_token_count: row.try_get("cache_read_input_token_count")?,
            cache_creation_input_token_count: row.try_get("cache_creation_input_token_count")?,
            cache_measured_input_token_count: row.try_get("cache_measured_input_token_count")?,
            cost_micros: row.try_get("cost_micros")?,
            no_cache_cost_micros: row.try_get("no_cache_cost_micros")?,
            source_plan_id: row
                .try_get::<Option<i64>, _>("source_plan_id")?
                .map(SavedPlanId::from_raw),
            forked_from: row
                .try_get::<Option<i64>, _>("forked_from")?
                .map(SessionId::from_raw),
        })
    };
    decode().with_context(|| {
        format!(
            "Persisted session {id} is damaged; run `bonsai doctor` and restore bonsai.db from backup if needed"
        )
    })
}
pub(super) fn fts_literal_query(query: &str) -> String {
    let escaped = query.trim().replace('"', "\"\"");
    format!("\"{escaped}\"")
}

#[derive(Debug)]
struct SessionClaim<'a> {
    session_id: SessionId,
    project_path: &'a str,
    selection: Option<&'a SessionRunSelection>,
    reasoning_json: Option<&'a str>,
    now: i64,
}

impl SessionClaim<'_> {
    async fn execute<'e>(
        self,
        executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            r#"
            UPDATE sessions
            SET status = ?, terminal_reason = NULL, updated_at_ms = ?, ended_at_ms = NULL,
                archived_at_ms = NULL,
                provider_id = COALESCE(?, provider_id),
                model = COALESCE(?, model),
                reasoning_json = COALESCE(?, reasoning_json),
                active_run_ms = active_run_ms + CASE
                  WHEN active_run_started_at_ms IS NOT NULL
                       AND last_heartbeat_ms IS NOT NULL
                       AND last_heartbeat_ms > active_run_started_at_ms
                    THEN last_heartbeat_ms - active_run_started_at_ms
                  ELSE 0
                END,
                active_run_started_at_ms = NULL,
                last_heartbeat_ms = ?,
                busy = 0
            WHERE id = ?
              AND project_id = (SELECT id FROM projects WHERE path = ?)
              AND NOT (
                status = ?
                AND last_heartbeat_ms IS NOT NULL
                AND last_heartbeat_ms >= ?
              )
            RETURNING id
            "#,
        )
        .bind(SessionStatus::Active.as_db_str())
        .bind(self.now)
        .bind(
            self.selection
                .map(|selection| selection.provider_id.as_str()),
        )
        .bind(self.selection.map(|selection| selection.model.as_str()))
        .bind(self.reasoning_json)
        .bind(self.now)
        .bind(self.session_id.as_i64())
        .bind(self.project_path)
        .bind(SessionStatus::Active.as_db_str())
        .bind(
            self.now
                .saturating_sub(super::peers::PEER_LIVENESS_THRESHOLD_MS),
        )
        .fetch_optional(executor)
        .await?)
    }
}
