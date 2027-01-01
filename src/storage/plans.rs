use super::*;

/// A session's library write failed and SQLite confirmed the rollback.
#[derive(Debug, thiserror::Error)]
#[error("The plan library save was rolled back")]
pub(crate) struct PlanSaveRolledBack;

impl Storage {
    pub(crate) async fn replace_plan_snapshot_in_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session_id: SessionId,
        plan: &PlanDoc,
        now: i64,
    ) -> Result<()> {
        storage_op!(
            tx,
            "upsert plan",
            sqlx::query(
                r#"
            INSERT INTO plans (session_id, title, revision, updated_at_ms)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(session_id) DO UPDATE SET
              title = excluded.title,
              revision = excluded.revision,
              updated_at_ms = excluded.updated_at_ms
            "#,
            )
            .bind(session_id.as_i64())
            .bind(&plan.title)
            .bind(plan.revision as i64)
            .bind(now),
        )?;
        replace_plan_rows(tx, session_id.as_i64(), plan).await?;
        touch_session(tx, session_id, now).await
    }

    /// Freeze the current plan into the library as an immutable JSON snapshot.
    /// `saved_plan_id: None` creates a new entry; `Some` overwrites that
    /// entry's content in place (the re-save flow). Later live edits never
    /// touch the snapshot — saving again is the only way to update it.
    pub async fn save_plan_to_library(
        &self,
        current_session_id: SessionId,
        saved_plan_id: Option<SavedPlanId>,
        plan: &PlanDoc,
        branch: Option<&str>,
    ) -> Result<SavedPlanSummary> {
        let mut tx = self.begin_write().await?;
        let plan_id = self
            .write_saved_plan(&mut tx, current_session_id, saved_plan_id, plan, branch)
            .await?;
        tx.commit().await.context("Failed to commit saved plan")?;
        self.saved_plan_summary(plan_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Saved plan #{plan_id} was not found"))
    }

    /// Save a canvas and its library link together, so re-saving after a
    /// reload updates the same entry.
    ///
    /// # Errors
    /// Fails if the session or linked plan is missing, belongs to another
    /// project, or cannot be persisted.
    pub(crate) async fn save_session_plan_to_library(
        &self,
        session_id: SessionId,
        plan: &PlanDoc,
    ) -> Result<SavedPlanSummary> {
        let mut tx = self.begin_write().await?;
        let plan_id = match self.write_session_plan(&mut tx, session_id, plan).await {
            Ok(id) => id,
            Err(error) => {
                // A failed rollback or commit leaves the outcome uncertain.
                // Only a confirmed rollback permits a fresh save request.
                tx.rollback()
                    .await
                    .context("Failed to roll back saved session plan")?;
                return Err(error.context(PlanSaveRolledBack));
            }
        };
        tx.commit()
            .await
            .context("Failed to commit saved session plan")?;
        self.saved_plan_summary(plan_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Saved plan #{plan_id} was not found"))
    }

    async fn write_session_plan(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session_id: SessionId,
        plan: &PlanDoc,
    ) -> Result<SavedPlanId> {
        let saved: Option<i64> =
            sqlx::query_scalar("SELECT source_plan_id FROM sessions WHERE id = ?")
                .bind(session_id.as_i64())
                .fetch_one(&mut **tx)
                .await?;
        let plan_id = self
            .write_saved_plan(tx, session_id, saved.map(SavedPlanId::from_raw), plan, None)
            .await?;
        let link = sqlx::query("UPDATE sessions SET source_plan_id = ? WHERE id = ?")
            .bind(plan_id.as_i64())
            .bind(session_id.as_i64())
            .execute(&mut **tx)
            .await?;
        anyhow::ensure!(link.rows_affected() == 1, "Failed to link saved plan");
        Ok(plan_id)
    }

    async fn write_saved_plan(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        current_session_id: SessionId,
        saved_plan_id: Option<SavedPlanId>,
        plan: &PlanDoc,
        branch: Option<&str>,
    ) -> Result<SavedPlanId> {
        plan.validate_task_graph()?;
        let now = now_ms();
        let doc_json = serde_json::to_string(plan).context("Failed to serialize plan snapshot")?;
        let section_count = plan.sections.len() as i64;
        let task_count = Self::saved_task_count(plan);
        let plan_id = match saved_plan_id {
            Some(plan_id) => {
                let result = sqlx::query(
                    r#"
                    UPDATE saved_plans
                    SET title = ?, branch = ?, saved_at_ms = ?, updated_at_ms = ?,
                        section_count = ?, task_count = ?, doc_json = ?
                    WHERE id = ? AND project_id = (SELECT project_id FROM sessions WHERE id = ?)
                    "#,
                )
                .bind(&plan.title)
                .bind(branch.map(str::to_string))
                .bind(now)
                .bind(now)
                .bind(section_count)
                .bind(task_count)
                .bind(&doc_json)
                .bind(plan_id.as_i64())
                .bind(current_session_id.as_i64())
                .execute(&mut **tx)
                .await
                .with_context(|| format!("Failed to update saved plan #{plan_id}"))?;
                if result.rows_affected() == 0 {
                    anyhow::bail!(
                        "Saved plan #{plan_id} no longer exists; save again to recreate it"
                    );
                }
                plan_id
            }
            None => {
                let row = sqlx::query(
                    r#"
                    INSERT INTO saved_plans (
                      project_id, title, source_session_id, branch, status,
                      saved_at_ms, updated_at_ms, section_count, task_count, doc_json
                    )
                    SELECT sessions.project_id, ?, ?, ?, ?, ?, ?, ?, ?, ?
                    FROM sessions WHERE sessions.id = ?
                    RETURNING id
                    "#,
                )
                .bind(&plan.title)
                .bind(current_session_id.as_i64())
                .bind(branch.map(str::to_string))
                .bind(SavedPlanStatus::Draft.as_db_str())
                .bind(now)
                .bind(now)
                .bind(section_count)
                .bind(task_count)
                .bind(&doc_json)
                .bind(current_session_id.as_i64())
                .fetch_optional(&mut **tx)
                .await
                .context("Failed to save plan to the library")?
                .ok_or_else(|| {
                    anyhow::anyhow!("Session #{current_session_id} was not found for plan save")
                })?;
                SavedPlanId::from_raw(row.try_get("id")?)
            }
        };

        Ok(plan_id)
    }
    fn saved_task_count(plan: &PlanDoc) -> i64 {
        (plan.tasks.len()
            + plan
                .phases
                .iter()
                .map(|phase| phase.tasks.len())
                .sum::<usize>()) as i64
    }

    /// Initialize a fresh session with a saved plan and no conversation.
    /// The plan and its library link are committed together; no model runs.
    ///
    /// # Errors
    /// Fails if the new session and saved plan belong to different projects,
    /// the session has already been used, or storage cannot be written.
    pub(crate) async fn initialize_saved_plan_session(
        &self,
        session_id: SessionId,
        saved: &SavedPlanSnapshot,
    ) -> Result<()> {
        let mut tx = self.begin_write().await?;
        self.initialize_saved_plan_session_in_tx(&mut tx, session_id, saved)
            .await?;
        tx.commit()
            .await
            .context("Failed to initialize saved plan session")?;
        Ok(())
    }

    pub(super) async fn initialize_saved_plan_session_in_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session_id: SessionId,
        saved: &SavedPlanSnapshot,
    ) -> Result<()> {
        let result = sqlx::query(
            "UPDATE sessions SET source_plan_id = ?, agent_mode = 'planning',
                summary = CASE WHEN title_by_user = 1 THEN summary ELSE ? END
             WHERE id = ? AND project_id = (SELECT project_id FROM saved_plans WHERE id = ?)
               AND NOT EXISTS (SELECT 1 FROM transcript_blocks WHERE session_id = sessions.id)
               AND NOT EXISTS (SELECT 1 FROM plans WHERE session_id = sessions.id)",
        )
        .bind(saved.summary.id.as_i64())
        .bind(&saved.plan.title)
        .bind(session_id.as_i64())
        .bind(saved.summary.id.as_i64())
        .execute(&mut **tx)
        .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "Saved plan requires a fresh session in its own project"
        );
        self.replace_plan_snapshot_in_tx(tx, session_id, &saved.plan, now_ms())
            .await
    }

    pub async fn saved_plans_for_project(
        &self,
        project_path: &Path,
        limit: i64,
    ) -> Result<Vec<SavedPlanSummary>> {
        self.saved_plan_page(project_path, limit, 0).await
    }

    /// A bounded page of the workspace's saved plans, newest saves first.
    ///
    /// # Errors
    /// Fails when library metadata cannot be read.
    pub(crate) async fn saved_plan_page(
        &self,
        project_path: &Path,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<SavedPlanSummary>> {
        let project_path = canonical_project_path(project_path);
        let query = saved_plan_summary_query(
            "projects.path = ?",
            "ORDER BY saved_plans.saved_at_ms DESC, saved_plans.id DESC LIMIT ? OFFSET ?",
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(project_path)
            .bind(limit.max(1))
            .bind(offset.max(0))
            .fetch_all(&self.pool)
            .await
            .context("Failed to list saved plans")?;

        rows.into_iter().map(saved_plan_summary_from_row).collect()
    }

    /// Read a snapshot only after its owning workspace has been checked.
    ///
    /// # Errors
    /// Fails when metadata or a snapshot in this workspace cannot be read.
    pub(crate) async fn saved_plan_for_project(
        &self,
        project_path: &Path,
        plan_id: SavedPlanId,
    ) -> Result<Option<SavedPlanSnapshot>> {
        let Some(summary) = self.saved_plan_summary(plan_id).await? else {
            return Ok(None);
        };
        if summary.project_path != canonical_project_path(project_path) {
            return Ok(None);
        }
        self.load_saved_plan(plan_id).await
    }

    pub async fn load_saved_plan(&self, plan_id: SavedPlanId) -> Result<Option<SavedPlanSnapshot>> {
        let Some(summary) = self.saved_plan_summary(plan_id).await? else {
            return Ok(None);
        };
        let doc_json: String = sqlx::query_scalar("SELECT doc_json FROM saved_plans WHERE id = ?")
            .bind(plan_id.as_i64())
            .fetch_one(&self.pool)
            .await
            .with_context(|| format!("Failed to load saved plan #{plan_id} content"))?;
        let plan: PlanDoc = serde_json::from_str(&doc_json)
            .with_context(|| format!("Failed to parse saved plan #{plan_id} snapshot"))?;
        plan.validate_task_graph()
            .context("Invalid saved plan task graph")?;
        Ok(Some(SavedPlanSnapshot { summary, plan }))
    }

    pub async fn delete_saved_plan(&self, plan_id: SavedPlanId) -> Result<bool> {
        let mut tx = self
            .begin_write()
            .await
            .context("Failed to begin saved-plan delete transaction")?;
        let now = now_ms();
        sqlx::query(
            r#"
            UPDATE sessions
            SET source_plan_id = NULL, updated_at_ms = ?
            WHERE source_plan_id = ?
            "#,
        )
        .bind(now)
        .bind(plan_id.as_i64())
        .execute(&mut *tx)
        .await?;
        // Saved plans own their snapshot outright (no shared rows with any
        // session's live plan), so deleting one is a plain DELETE.
        let result = sqlx::query("DELETE FROM saved_plans WHERE id = ?")
            .bind(plan_id.as_i64())
            .execute(&mut *tx)
            .await
            .with_context(|| format!("Failed to delete saved plan #{plan_id}"))?;
        tx.commit()
            .await
            .context("Failed to commit saved-plan delete transaction")?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn mark_plan_started(
        &self,
        plan_id: SavedPlanId,
        execution_session_id: SessionId,
    ) -> Result<bool> {
        let mut tx = self
            .begin_write()
            .await
            .context("Failed to begin saved-plan start transaction")?;
        let now = now_ms();
        let result = sqlx::query(
            r#"
            UPDATE saved_plans
            SET status = ?, execution_session_id = ?, updated_at_ms = ?
            WHERE id = ?
            "#,
        )
        .bind(SavedPlanStatus::Started.as_db_str())
        .bind(execution_session_id.as_i64())
        .bind(now)
        .bind(plan_id.as_i64())
        .execute(&mut *tx)
        .await
        .with_context(|| format!("Failed to mark saved plan #{plan_id} as started"))?;
        if result.rows_affected() == 0 {
            tx.commit()
                .await
                .context("Failed to commit saved-plan start transaction")?;
            return Ok(false);
        }

        sqlx::query(
            r#"
            UPDATE sessions
            SET source_plan_id = ?, updated_at_ms = ?
            WHERE id = ?
            "#,
        )
        .bind(plan_id.as_i64())
        .bind(now)
        .bind(execution_session_id.as_i64())
        .execute(&mut *tx)
        .await
        .with_context(|| {
            format!("Failed to link session #{execution_session_id} to saved plan #{plan_id}")
        })?;

        tx.commit()
            .await
            .context("Failed to commit saved-plan start transaction")?;
        Ok(true)
    }

    /// Reopen a plan whose original conversation is already active.
    pub(crate) async fn resume_current_plan_source(
        &self,
        session_id: SessionId,
        plan_id: SavedPlanId,
    ) -> Result<()> {
        Self::link_plan_source_on(&self.pool, session_id, plan_id).await
    }

    pub(super) async fn link_plan_source_on<'e>(
        executor: impl sqlx::Executor<'e, Database = Sqlite>,
        session_id: SessionId,
        plan_id: SavedPlanId,
    ) -> Result<()> {
        // The picker can outlive a library entry. A plan must still belong to
        // this project and identify this exact session as its source.
        let linked = sqlx::query(
            "UPDATE sessions SET source_plan_id = ?, agent_mode = 'planning', updated_at_ms = ?
             WHERE id = ? AND EXISTS (
                 SELECT 1 FROM saved_plans WHERE id = ? AND project_id = sessions.project_id
                   AND source_session_id = sessions.id
             )",
        )
        .bind(plan_id.as_i64())
        .bind(now_ms())
        .bind(session_id.as_i64())
        .bind(plan_id.as_i64())
        .execute(executor)
        .await?;
        anyhow::ensure!(
            linked.rows_affected() == 1,
            "The saved plan or its source changed. Reopen /plans to refresh the list."
        );
        Ok(())
    }

    #[cfg(test)]
    pub async fn set_session_source_plan(
        &self,
        session_id: SessionId,
        plan_id: Option<SavedPlanId>,
    ) -> Result<()> {
        let now = now_ms();
        sqlx::query(
            r#"
            UPDATE sessions
            SET source_plan_id = ?, updated_at_ms = ?
            WHERE id = ?
            "#,
        )
        .bind(plan_id.map(SavedPlanId::as_i64))
        .bind(now)
        .bind(session_id.as_i64())
        .execute(&self.pool)
        .await
        .with_context(|| format!("Failed to set source plan for session #{session_id}"))?;
        Ok(())
    }

    async fn saved_plan_summary(&self, plan_id: SavedPlanId) -> Result<Option<SavedPlanSummary>> {
        let query = saved_plan_summary_query("saved_plans.id = ?", "");
        let row = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(plan_id.as_i64())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("Failed to load saved plan #{plan_id}"))?;

        row.map(saved_plan_summary_from_row).transpose()
    }
    pub(super) async fn load_plan_snapshot(&self, session_id: SessionId) -> Result<PlanDoc> {
        let plan_row = sqlx::query("SELECT title, revision FROM plans WHERE session_id = ?")
            .bind(session_id.as_i64())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("Failed to load plan for session {session_id}"))?;

        let Some(plan_row) = plan_row else {
            return Ok(PlanDoc::default());
        };

        let section_rows = sqlx::query(
            "SELECT heading, body FROM plan_sections WHERE session_id = ? ORDER BY seq",
        )
        .bind(session_id.as_i64())
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("Failed to load plan sections for session {session_id}"))?;
        let question_rows =
            sqlx::query("SELECT text FROM plan_questions WHERE session_id = ? ORDER BY seq")
                .bind(session_id.as_i64())
                .fetch_all(&self.pool)
                .await
                .with_context(|| {
                    format!("Failed to load plan questions for session {session_id}")
                })?;
        let task_rows = sqlx::query(
            "SELECT text, done, phase_seq, details_json FROM plan_tasks WHERE session_id = ? ORDER BY seq",
        )
        .bind(session_id.as_i64())
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("Failed to load plan tasks for session {session_id}"))?;
        let phase_rows =
            sqlx::query("SELECT name FROM plan_phases WHERE session_id = ? ORDER BY seq")
                .bind(session_id.as_i64())
                .fetch_all(&self.pool)
                .await
                .with_context(|| format!("Failed to load plan phases for session {session_id}"))?;
        let finding_rows = sqlx::query(
            "SELECT severity, file, line, issue, required_fix, acceptance_tests, source_ids, task, resolved \
             FROM plan_findings WHERE session_id = ? ORDER BY seq",
        )
        .bind(session_id.as_i64())
        .fetch_all(&self.pool)
        .await
        .with_context(|| format!("Failed to load plan findings for session {session_id}"))?;

        let (tasks, phases) = Self::decode_plan_tasks(task_rows, phase_rows)?;
        let findings = Self::decode_findings(finding_rows)?;
        let plan = PlanDoc {
            title: plan_row.try_get("title")?,
            sections: section_rows
                .into_iter()
                .map(|row| {
                    Ok(crate::plan::PlanSection {
                        heading: row.try_get("heading")?,
                        body: row.try_get("body")?,
                    })
                })
                .collect::<Result<Vec<_>>>()?,
            questions: question_rows
                .into_iter()
                .map(|row| row.try_get("text").map_err(anyhow::Error::from))
                .collect::<Result<Vec<String>>>()?,
            tasks,
            phases,
            findings,
            revision: plan_row.try_get::<i64, _>("revision")?.max(0) as u64,
        };
        plan.validate_task_graph()
            .context("Invalid stored plan task graph")?;
        Ok(plan)
    }
    fn decode_plan_tasks(
        task_rows: Vec<sqlx::sqlite::SqliteRow>,
        phase_rows: Vec<sqlx::sqlite::SqliteRow>,
    ) -> Result<(Vec<crate::plan::PlanTask>, Vec<crate::plan::PlanPhase>)> {
        let mut phases = phase_rows
            .into_iter()
            .map(|row| {
                Ok(crate::plan::PlanPhase {
                    name: row.try_get("name")?,
                    tasks: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        // Bucket each task into its owning phase by phase_seq; NULL (or an
        // out-of-range index from a corrupt row) stays a flat, unphased task.
        let mut tasks = Vec::new();
        for row in task_rows {
            let mut details: serde_json::Value =
                serde_json::from_str(&row.try_get::<String, _>("details_json")?)
                    .context("Failed to parse stored task details")?;
            anyhow::ensure!(details.is_object(), "Stored task details must be an object");
            details["text"] = serde_json::json!(row.try_get::<String, _>("text")?);
            details["done"] = serde_json::json!(row.try_get::<i64, _>("done")? != 0);
            let task: crate::plan::PlanTask =
                serde_json::from_value(details).context("Failed to decode stored task details")?;
            match row.try_get::<Option<i64>, _>("phase_seq")? {
                Some(phase_seq) if (phase_seq as usize) < phases.len() => {
                    phases[phase_seq as usize].tasks.push(task);
                }
                _ => tasks.push(task),
            }
        }

        Ok((tasks, phases))
    }
    fn decode_findings(
        finding_rows: Vec<sqlx::sqlite::SqliteRow>,
    ) -> Result<Vec<crate::plan::Finding>> {
        finding_rows
            .into_iter()
            .map(|row| {
                let severity =
                    crate::plan::Severity::from_db_str(&row.try_get::<String, _>("severity")?)
                        .unwrap_or(crate::plan::Severity::Major);
                let acceptance_tests: Vec<String> =
                    serde_json::from_str(&row.try_get::<String, _>("acceptance_tests")?)
                        .unwrap_or_default();
                let source_ids: Vec<String> =
                    serde_json::from_str(&row.try_get::<String, _>("source_ids")?)
                        .unwrap_or_default();
                Ok(crate::plan::Finding {
                    severity,
                    file: row.try_get::<Option<String>, _>("file")?,
                    line: row
                        .try_get::<Option<i64>, _>("line")?
                        .map(|line| line as u32),
                    issue: row.try_get("issue")?,
                    required_fix: row.try_get("required_fix")?,
                    acceptance_tests,
                    source_ids,
                    task: row.try_get::<Option<String>, _>("task")?,
                    resolved: row.try_get::<i64, _>("resolved")? != 0,
                })
            })
            .collect::<Result<Vec<_>>>()
    }
}

fn saved_plan_summary_query(where_clause: &str, suffix: &str) -> String {
    format!(
        r#"
            SELECT
{SAVED_PLAN_SUMMARY_PROJECTION}
            FROM saved_plans
            JOIN projects ON projects.id = saved_plans.project_id
            WHERE {where_clause}
            {suffix}
            "#
    )
}

fn saved_plan_summary_from_row(row: sqlx::sqlite::SqliteRow) -> Result<SavedPlanSummary> {
    Ok(SavedPlanSummary {
        id: SavedPlanId::from_raw(row.try_get("id")?),
        project_path: row.try_get("project_path")?,
        title: row.try_get("title")?,
        source_session_id: row
            .try_get::<Option<i64>, _>("source_session_id")?
            .map(SessionId::from_raw),
        branch: row.try_get("branch")?,
        status: SavedPlanStatus::from_db_str(&row.try_get::<String, _>("status")?),
        execution_session_id: row
            .try_get::<Option<i64>, _>("execution_session_id")?
            .map(SessionId::from_raw),
        saved_at_ms: row.try_get("saved_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
        section_count: row.try_get("section_count")?,
        task_count: row.try_get("task_count")?,
    })
}

async fn replace_plan_rows(
    tx: &mut Transaction<'_, Sqlite>,
    session_id: i64,
    plan: &PlanDoc,
) -> Result<()> {
    plan.validate_task_graph()?;
    sqlx::query("DELETE FROM plan_sections WHERE session_id = ?")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM plan_questions WHERE session_id = ?")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM plan_tasks WHERE session_id = ?")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM plan_phases WHERE session_id = ?")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM plan_findings WHERE session_id = ?")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    for (seq, section) in plan.sections.iter().enumerate() {
        sqlx::query(
            "INSERT INTO plan_sections (session_id, seq, heading, body) VALUES (?, ?, ?, ?)",
        )
        .bind(session_id)
        .bind(seq as i64)
        .bind(&section.heading)
        .bind(&section.body)
        .execute(&mut **tx)
        .await?;
    }
    for (seq, question) in plan.questions.iter().enumerate() {
        sqlx::query("INSERT INTO plan_questions (session_id, seq, text) VALUES (?, ?, ?)")
            .bind(session_id)
            .bind(seq as i64)
            .bind(question)
            .execute(&mut **tx)
            .await?;
    }
    for (seq, phase) in plan.phases.iter().enumerate() {
        sqlx::query("INSERT INTO plan_phases (session_id, seq, name) VALUES (?, ?, ?)")
            .bind(session_id)
            .bind(seq as i64)
            .bind(&phase.name)
            .execute(&mut **tx)
            .await?;
    }
    insert_plan_tasks(tx, session_id, plan).await?;
    for (seq, finding) in plan.findings.iter().enumerate() {
        sqlx::query(
            "INSERT INTO plan_findings \
             (session_id, seq, severity, file, line, issue, required_fix, acceptance_tests, source_ids, task, resolved) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(session_id)
        .bind(seq as i64)
        .bind(finding.severity.as_db_str())
        .bind(finding.file.as_deref())
        .bind(finding.line.map(|line| line as i64))
        .bind(&finding.issue)
        .bind(&finding.required_fix)
        .bind(serde_json::to_string(&finding.acceptance_tests)?)
        .bind(serde_json::to_string(&finding.source_ids)?)
        .bind(finding.task.as_deref())
        .bind(finding.resolved as i64)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
async fn insert_plan_tasks(
    tx: &mut Transaction<'_, Sqlite>,
    session_id: i64,
    plan: &PlanDoc,
) -> Result<()> {
    // plan_tasks keeps one row per task across the whole plan (UNIQUE seq), with
    // phase_seq tying each row to its owning phase (NULL = flat task). Flat tasks
    // come first, then each phase's tasks in order, so the global seq preserves
    // both flat order and per-phase order on load.
    let mut task_seq: i64 = 0;
    for task in &plan.tasks {
        insert_plan_task(tx, session_id, task_seq, task, None).await?;
        task_seq += 1;
    }
    for (phase_seq, phase) in plan.phases.iter().enumerate() {
        for task in &phase.tasks {
            insert_plan_task(tx, session_id, task_seq, task, Some(phase_seq as i64)).await?;
            task_seq += 1;
        }
    }
    Ok(())
}

async fn insert_plan_task(
    tx: &mut Transaction<'_, Sqlite>,
    session_id: i64,
    seq: i64,
    task: &crate::plan::PlanTask,
    phase_seq: Option<i64>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO plan_tasks (session_id, seq, text, done, phase_seq, details_json) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(session_id)
    .bind(seq)
    .bind(&task.text)
    .bind(if task.is_done() { 1_i64 } else { 0_i64 })
    .bind(phase_seq)
    .bind(serde_json::to_string(task).context("Failed to encode task details")?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
