use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerCommand {
    pub(crate) run_id: String,
    pub(crate) state: String,
}

impl Storage {
    pub(crate) async fn admit_server_followup(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        run: &str,
        index: u64,
    ) -> Result<()> {
        anyhow::ensure!(index < 64, "Goal follow-up queue is full");
        sqlx::query("INSERT INTO server_commands(session_id, request_id, prompt, run_id, state, followup_index, followup_delivery) VALUES (?, ?, ?, ?, 'accepted', ?, 'queued')")
            .bind(session.as_i64()).bind(request).bind(prompt).bind(run).bind(index as i64).execute(&self.pool).await?;
        Ok(())
    }

    /// Recover display evidence only. These records never enter model history.
    pub(super) async fn restore_followup_delivery(
        &self,
        session: SessionId,
        items: &mut Vec<crate::protocol::TranscriptItem>,
    ) -> Result<()> {
        use crate::protocol::{FollowUpMessage, FollowUpState, TranscriptItem};
        let rows = sqlx::query("SELECT request_id, run_id, prompt, followup_delivery FROM server_commands WHERE session_id = ? AND followup_index IS NOT NULL ORDER BY rowid")
            .bind(session.as_i64()).fetch_all(&self.pool).await?;
        let mut positions = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match item {
                TranscriptItem::FollowUpMessage(message) => {
                    Some(((message.run_id.clone(), message.request_id.clone()), index))
                }
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        for row in rows {
            let mut message = FollowUpMessage {
                run_id: row.try_get("run_id")?,
                request_id: row.try_get("request_id")?,
                text: row.try_get("prompt")?,
                state: FollowUpState::from_db_str(&row.try_get::<String, _>("followup_delivery")?),
            };
            // A cold read cannot prove that an unfinished delivery reached the
            // agent. Preserve the text, but never invent receipt or resend it.
            if message.state == FollowUpState::Queued {
                message.state = FollowUpState::Unknown;
            }
            let key = (message.run_id.clone(), message.request_id.clone());
            if let Some(index) = positions.get(&key) {
                if let TranscriptItem::FollowUpMessage(existing) = &mut items[*index]
                    && matches!(
                        existing.state,
                        FollowUpState::Queued | FollowUpState::Unknown
                    )
                {
                    existing.state = message.state;
                }
            } else {
                positions.insert(key, items.len());
                items.push(TranscriptItem::FollowUpMessage(message));
            }
        }
        // A queued snapshot written before the receipt became durable is also
        // historical evidence, never a queue to reinstall in a new runtime.
        for item in items {
            if let TranscriptItem::FollowUpMessage(message) = item
                && message.state == FollowUpState::Queued
            {
                message.state = FollowUpState::Unknown;
            }
        }
        Ok(())
    }

    pub(crate) async fn record_followup_delivery(
        &self,
        session: SessionId,
        request: &str,
        run: &str,
        delivery: crate::protocol::FollowUpState,
    ) -> Result<()> {
        sqlx::query("UPDATE server_commands SET followup_delivery = ? WHERE session_id = ? AND request_id = ? AND run_id = ? AND followup_index IS NOT NULL")
            .bind(delivery.as_db_str()).bind(session.as_i64()).bind(request).bind(run).execute(&self.pool).await?;
        Ok(())
    }
    pub(crate) async fn server_command(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
    ) -> Result<Option<ServerCommand>> {
        let row = sqlx::query("SELECT prompt, run_id, state FROM server_commands WHERE session_id = ? AND request_id = ?")
            .bind(session.as_i64()).bind(request).fetch_optional(&self.pool).await?;
        row.map(|row| {
            anyhow::ensure!(
                row.try_get::<String, _>("prompt")? == prompt,
                "Request ID was already used with different content"
            );
            Ok(ServerCommand {
                run_id: row.try_get("run_id")?,
                state: row.try_get("state")?,
            })
        })
        .transpose()
    }

    pub(crate) async fn admit_server_command(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        run: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO server_commands(session_id, request_id, prompt, run_id, state) VALUES (?, ?, ?, ?, 'accepted')")
            .bind(session.as_i64()).bind(request).bind(prompt).bind(run).execute(&self.pool).await?;
        Ok(())
    }

    pub(crate) async fn finish_server_commands(
        &self,
        session: SessionId,
        run: &str,
        delivered: &[String],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE server_commands SET state = 'interrupted', followup_delivery = CASE WHEN followup_index IS NOT NULL THEN 'interrupted' ELSE NULL END WHERE session_id = ? AND run_id = ? AND state = 'accepted'")
            .bind(session.as_i64()).bind(run).execute(&mut *tx).await?;
        for request in delivered {
            sqlx::query("UPDATE server_commands SET state = 'finished', followup_delivery = CASE WHEN followup_index IS NOT NULL THEN 'delivered' ELSE NULL END WHERE session_id = ? AND run_id = ? AND request_id = ? AND state = 'interrupted'")
                .bind(session.as_i64()).bind(run).bind(request).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn interrupt_server_command(
        &self,
        session: SessionId,
        request: &str,
        run: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE server_commands SET state = 'interrupted' WHERE session_id = ? AND request_id = ? AND run_id = ? AND state = 'accepted'")
            .bind(session.as_i64()).bind(request).bind(run).execute(&self.pool).await?;
        Ok(())
    }

    /// Called only after acquiring the session claim. Never replays admitted work.
    pub(crate) async fn interrupt_abandoned_server_commands(
        &self,
        session: SessionId,
    ) -> Result<()> {
        sqlx::query("UPDATE server_commands SET state = 'interrupted', followup_delivery = CASE WHEN followup_delivery = 'queued' THEN 'unknown' ELSE followup_delivery END WHERE session_id = ? AND state = 'accepted'")
            .bind(session.as_i64()).execute(&self.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::protocol::{FollowUpMessage, FollowUpState, TranscriptItem};
    use crate::storage::test_utils::TestStorage;

    #[tokio::test]
    async fn followup_receipts_restore_delivery_without_replaying_input() {
        let fixture = TestStorage::new().await;
        let session = fixture.start_session().await;
        let db = &fixture.storage;
        db.admit_server_command(session, "first", "Initial request", "run-1")
            .await
            .unwrap();
        for (index, request) in ["delivered", "interrupted", "missing"].iter().enumerate() {
            db.admit_server_followup(session, request, "Identical text", "run-1", index as u64)
                .await
                .unwrap();
        }
        let followup = |request: &str, state| {
            TranscriptItem::FollowUpMessage(FollowUpMessage {
                run_id: "run-1".into(),
                request_id: request.into(),
                text: "Identical text".into(),
                state,
            })
        };
        db.replace_transcript_snapshot(
            session,
            &[
                TranscriptItem::UserMessage {
                    text: "Initial request".into(),
                },
                followup("delivered", FollowUpState::Delivered),
                followup("interrupted", FollowUpState::Interrupted),
            ],
        )
        .await
        .unwrap();
        db.finish_server_commands(session, "run-1", &["first".into(), "delivered".into()])
            .await
            .unwrap();
        db.admit_server_followup(session, "unknown", "Do not resend after crash", "run-2", 0)
            .await
            .unwrap();
        db.interrupt_abandoned_server_commands(session)
            .await
            .unwrap();
        let restored = db.load_session_snapshot(session).await.unwrap().unwrap();
        let messages = restored
            .transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::FollowUpMessage(message) => {
                    Some((message.request_id.as_str(), message.state))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            vec![
                ("delivered", FollowUpState::Delivered),
                ("interrupted", FollowUpState::Interrupted),
                ("missing", FollowUpState::Interrupted),
                ("unknown", FollowUpState::Unknown)
            ]
        );
        assert_eq!(
            db.load_message_history(session).await.unwrap(),
            vec![
                ("user".into(), "Initial request".into()),
                ("user".into(), "Identical text".into())
            ]
        );
        db.replace_transcript_snapshot(session, &restored.transcript)
            .await
            .unwrap();
        let again = db.load_session_snapshot(session).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&again.transcript).unwrap(),
            serde_json::to_value(&restored.transcript).unwrap()
        );
        assert_eq!(db.load_message_history(session).await.unwrap().len(), 2);
        assert_eq!(
            db.server_command(session, "unknown", "Do not resend after crash")
                .await
                .unwrap()
                .unwrap()
                .state,
            "interrupted"
        );
    }
}
