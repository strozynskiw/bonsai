use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerCommand {
    pub(crate) run_id: String,
    pub(crate) state: String,
}

impl Storage {
    #[cfg(test)]
    pub(crate) async fn admit_server_followup(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        run: &str,
        index: u64,
    ) -> Result<()> {
        self.admit_server_followup_with_images(session, request, prompt, run, index, &[])
            .await
    }

    pub(crate) async fn admit_server_followup_with_images(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        run: &str,
        index: u64,
        images: &[SessionImage],
    ) -> Result<()> {
        anyhow::ensure!(index < 64, "Goal follow-up queue is full");
        let references = images
            .iter()
            .map(|image| &image.reference)
            .collect::<Vec<_>>();
        let mut tx = self.pool.begin().await?;
        self.insert_session_images_in_tx(&mut tx, session, images)
            .await?;
        sqlx::query("INSERT INTO server_commands(session_id, request_id, prompt, run_id, state, followup_index, followup_delivery, images_json) VALUES (?, ?, ?, ?, 'accepted', ?, 'queued', ?)")
            .bind(session.as_i64()).bind(request).bind(prompt).bind(run).bind(index as i64)
            .bind(serde_json::to_string(&references)?).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Recover display evidence only. These records never enter model history.
    pub(super) async fn restore_followup_delivery(
        &self,
        session: SessionId,
        items: &mut Vec<crate::protocol::TranscriptItem>,
    ) -> Result<()> {
        use crate::protocol::{FollowUpMessage, FollowUpState, TranscriptItem};
        let rows = sqlx::query("SELECT request_id, run_id, prompt, followup_delivery, images_json FROM server_commands WHERE session_id = ? AND followup_index IS NOT NULL ORDER BY rowid")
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
                recovery: None,
                run_id: row.try_get("run_id")?,
                request_id: row.try_get("request_id")?,
                text: row.try_get("prompt")?,
                images: serde_json::from_str(&row.try_get::<String, _>("images_json")?)?,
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
        self.server_command_with_images(session, request, prompt, &[])
            .await
    }

    pub(crate) async fn server_command_with_images(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        images: &[crate::protocol::ImageReference],
    ) -> Result<Option<ServerCommand>> {
        let row = sqlx::query("SELECT prompt, run_id, state, images_json FROM server_commands WHERE session_id = ? AND request_id = ?")
            .bind(session.as_i64()).bind(request).fetch_optional(&self.pool).await?;
        row.map(|row| {
            let saved_images: Vec<crate::protocol::ImageReference> =
                serde_json::from_str(&row.try_get::<String, _>("images_json")?)?;
            anyhow::ensure!(
                row.try_get::<String, _>("prompt")? == prompt && saved_images == images,
                "Request ID was already used with different content"
            );
            Ok(ServerCommand {
                run_id: row.try_get("run_id")?,
                state: row.try_get("state")?,
            })
        })
        .transpose()
    }

    #[cfg(test)]
    pub(crate) async fn admit_server_command(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        run: &str,
    ) -> Result<()> {
        self.admit_server_command_with_images(session, request, prompt, run, &[])
            .await
    }

    pub(crate) async fn admit_server_command_with_images(
        &self,
        session: SessionId,
        request: &str,
        prompt: &str,
        run: &str,
        images: &[SessionImage],
    ) -> Result<()> {
        let references = images
            .iter()
            .map(|image| &image.reference)
            .collect::<Vec<_>>();
        let mut tx = self.pool.begin().await?;
        self.insert_session_images_in_tx(&mut tx, session, images)
            .await?;
        sqlx::query("INSERT INTO server_commands(session_id, request_id, prompt, run_id, state, images_json) VALUES (?, ?, ?, ?, 'accepted', ?)")
            .bind(session.as_i64()).bind(request).bind(prompt).bind(run)
            .bind(serde_json::to_string(&references)?).execute(&mut *tx).await?;
        tx.commit().await?;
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
    async fn recovered_followups_round_trip_without_becoming_live_history() {
        use crate::protocol::FollowUpRecovery;
        let fixture = TestStorage::new().await;
        let session = fixture.start_session().await;
        let items: Vec<_> = [
            FollowUpRecovery::Text,
            FollowUpRecovery::RequiresAttachments,
            FollowUpRecovery::Resent,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, recovery)| {
            TranscriptItem::FollowUpMessage(FollowUpMessage {
                recovery: Some(recovery),
                run_id: "tui-1".into(),
                request_id: index.to_string(),
                text: "[Text 1: 4 lines]".into(),
                images: Vec::new(),
                state: FollowUpState::Interrupted,
            })
        })
        .collect();
        fixture
            .storage
            .replace_transcript_snapshot(session, &items)
            .await
            .unwrap();
        let restored = fixture
            .storage
            .load_session_snapshot(session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(restored.transcript).unwrap(),
            serde_json::to_value(items).unwrap()
        );
        assert!(restored.message_history.is_empty());
    }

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
                recovery: None,
                run_id: "run-1".into(),
                request_id: request.into(),
                text: "Identical text".into(),
                images: Vec::new(),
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
