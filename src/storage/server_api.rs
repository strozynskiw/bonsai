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
    pub updated_at_ms: i64,
    pub cost_micros: i64,
    /// Some process heartbeats the session (this server or a peer such as the TUI).
    pub live: bool,
    /// A live owner is running a turn.
    pub working: bool,
    pub run_started_at_ms: Option<i64>,
    /// Current goal state (`active`, `paused`, …), if a goal exists.
    pub goal_state: Option<String>,
    /// The connection and model the session runs on next.
    pub provider_id: String,
    pub model: String,
    /// Latest persisted completion report's status, if present.
    pub completion_status: Option<String>,
    pub approval_level: Option<crate::tool::ApprovalLevel>,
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
    pub(crate) async fn api_artifact_insert(
        &self,
        workspace: &str,
        session: i64,
        artifact: &crate::server::artifacts::Artifact,
    ) -> Result<()> {
        sqlx::query("INSERT INTO server_artifacts(id,workspace,session_id,size,digest,name) VALUES(?,?,?,?,?,?)")
            .bind(&artifact.id).bind(workspace).bind(session).bind(artifact.size as i64).bind(&artifact.digest).bind(&artifact.name).execute(&self.pool).await?;
        Ok(())
    }
    pub(crate) async fn api_artifacts(
        &self,
        workspace: &str,
        session: i64,
        id: Option<&str>,
    ) -> Result<Vec<crate::server::artifacts::Artifact>> {
        let rows=sqlx::query("SELECT id,size,digest,name FROM server_artifacts WHERE workspace=? AND session_id=? AND (? IS NULL OR id=?) ORDER BY id LIMIT 100")
            .bind(workspace).bind(session).bind(id).bind(id).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                Ok(crate::server::artifacts::Artifact {
                    id: row.try_get("id")?,
                    size: row.try_get::<i64, _>("size")? as u64,
                    digest: row.try_get("digest")?,
                    name: row.try_get("name")?,
                })
            })
            .collect()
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
            "SELECT sessions.id, sessions.summary, sessions.updated_at_ms, sessions.cost_micros,
                    sessions.provider_id, sessions.model, sessions.server_approval_level,
                    sessions.status = ? AND COALESCE(sessions.last_heartbeat_ms, 0) >= ? AS live,
                    sessions.busy, sessions.active_run_started_at_ms,
                    (SELECT json_extract(record_json, '$.state') FROM session_goals
                      WHERE session_goals.session_id = sessions.id AND is_current = 1) AS goal_state,
                    (SELECT CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.status') END
                     FROM transcript_blocks WHERE session_id = sessions.id AND kind = 'completion_report'
                     ORDER BY seq DESC LIMIT 1) AS completion_status
             FROM sessions WHERE sessions.id IN (SELECT value FROM json_each(?))",
        )
        .bind(SessionStatus::Active.as_db_str())
        .bind(live_floor)
        .bind(serde_json::to_string(ids)?)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let live: bool = row.try_get("live")?;
                let summary = ApiSessionSummary {
                    title: row.try_get("summary")?,
                    updated_at_ms: row.try_get("updated_at_ms")?,
                    cost_micros: row.try_get("cost_micros")?,
                    live,
                    working: live && row.try_get::<i64, _>("busy")? != 0,
                    run_started_at_ms: row.try_get("active_run_started_at_ms")?,
                    goal_state: row.try_get("goal_state")?,
                    provider_id: row.try_get("provider_id")?,
                    model: row.try_get("model")?,
                    completion_status: row.try_get("completion_status")?,
                    approval_level: row
                        .try_get::<Option<String>, _>("server_approval_level")?
                        .map(|value| {
                            crate::tool::ApprovalLevel::parse(&value)
                                .filter(|level| level.label() == value)
                                .with_context(|| {
                                    format!("Invalid stored session autonomy: {value}")
                                })
                        })
                        .transpose()?,
                };
                Ok((row.try_get("id")?, summary))
            })
            .collect()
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
