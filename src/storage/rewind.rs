use std::io::{Read, Write};

use super::*;
use crate::episode::Episode;
use crate::recovery::rewind::WorkspaceJournal;

// Older checkpoints were two-element tuples. Keep them readable and never
// pull a later task into a rewind just because it has the same session ID.
#[derive(serde::Deserialize)]
struct CheckpointData(
    Vec<ChatCompletionRequestMessage>,
    Vec<String>,
    #[serde(default)] Option<Vec<Episode>>,
);

/// The server mutation that asked for a fork; its receipt survives a retry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ForkAdmission<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) request: &'a str,
}

/// The answer to a server fork request.
pub(crate) fn fork_receipt(child: SessionId, parent: SessionId, checkpoint: i64) -> Value {
    json!({"session_id":child.as_i64(),"parent_id":parent.as_i64(),"checkpoint_id":checkpoint,"state":"forked"})
}

#[derive(Debug, Default)]
pub(crate) struct CheckpointEpisodes {
    pub(crate) ledger: Vec<Episode>,
    pub(crate) sources: HashMap<String, Vec<ChatCompletionRequestMessage>>,
    pub(crate) source_ids: HashMap<String, Vec<String>>,
}

fn has_direct_marker(context: &ContextMessageSnapshot, episode: &Episode) -> bool {
    let Some(marker) = episode.marker_stable_id() else {
        return false;
    };
    let Some(index) = context.ids.iter().position(|id| id == marker) else {
        return false;
    };
    let Some(ChatCompletionRequestMessage::User(user)) = context.messages.get(index) else {
        return false;
    };
    let async_openai::types::chat::ChatCompletionRequestUserMessageContent::Text(text) =
        &user.content
    else {
        return false;
    };
    user.name.as_deref() == crate::agent::MessageProvenance::Harness.wire_name()
        && text.starts_with(&format!(
            "Harness note: {} #{} ",
            crate::agent::EPISODE_MARKER_PREFIX,
            episode.seq()
        ))
}

const RETAINED_CHECKPOINTS: i64 = 10;

#[derive(Debug)]
pub(crate) struct TurnCheckpoint {
    pub(crate) id: i64,
    pub(crate) workspace: PathBuf,
    pub(crate) transcript_position: usize,
    pub(crate) conversation: ContextMessageSnapshot,
    pub(crate) episodes: Option<Vec<Episode>>,
    pub(crate) workspace_journal: Option<WorkspaceJournal>,
}

/// Bounded checkpoint metadata; listing never decodes conversation or file bytes.
#[derive(Debug)]
pub(crate) struct TurnCheckpointSummary {
    pub(crate) id: i64,
    pub(crate) prompt: String,
    pub(crate) workspace: PathBuf,
    pub(crate) transcript_position: usize,
    pub(crate) journal_ready: bool,
}

impl Storage {
    /// List retained checkpoint labels and eligibility metadata, newest first.
    ///
    /// # Errors
    /// Fails if storage or a persisted position is invalid.
    pub(crate) async fn turn_checkpoint_summaries(
        &self,
        session: SessionId,
    ) -> Result<Vec<TurnCheckpointSummary>> {
        sqlx::query("SELECT id, prompt, workspace, transcript_position, workspace_journal IS NOT NULL AS journal_ready FROM turn_checkpoints WHERE session_id = ? ORDER BY id DESC LIMIT ?")
            .bind(session.as_i64()).bind(RETAINED_CHECKPOINTS).fetch_all(&self.pool).await?
            .into_iter().map(|row| Ok(TurnCheckpointSummary {
                id: row.try_get("id")?, prompt: row.try_get("prompt")?,
                workspace: PathBuf::from(row.try_get::<String, _>("workspace")?),
                transcript_position: usize::try_from(row.try_get::<i64, _>("transcript_position")?)?,
                journal_ready: row.try_get("journal_ready")?,
            })).collect()
    }

    pub(crate) async fn begin_turn_checkpoint(
        &self,
        session: SessionId,
        workspace: &Path,
        transcript_position: usize,
        prompt: &str,
        conversation: &ContextMessageSnapshot,
        episodes: Option<&[Episode]>,
    ) -> Result<i64> {
        let payload = encode((&conversation.messages, &conversation.ids, episodes))?;
        let mut tx = self.begin_write().await?;
        let id = sqlx::query_scalar(
            "INSERT INTO turn_checkpoints
                (session_id, workspace, transcript_position, prompt, conversation)
             VALUES (?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(session.as_i64())
        .bind(workspace.to_string_lossy().as_ref())
        .bind(i64::try_from(transcript_position)?)
        .bind(
            crate::redact::redact(prompt)
                .chars()
                .filter(|ch| !ch.is_control() || ch.is_whitespace())
                .take(180)
                .collect::<String>(),
        )
        .bind(payload)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM turn_checkpoints WHERE session_id = ? AND id NOT IN (
                SELECT id FROM turn_checkpoints WHERE session_id = ?
                ORDER BY id DESC LIMIT ?
             )",
        )
        .bind(session.as_i64())
        .bind(session.as_i64())
        .bind(RETAINED_CHECKPOINTS)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub(crate) async fn finish_turn_checkpoint(
        &self,
        id: i64,
        journal: &WorkspaceJournal,
    ) -> Result<()> {
        sqlx::query("UPDATE turn_checkpoints SET workspace_journal = ? WHERE id = ?")
            .bind(encode(journal)?)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn list_turn_checkpoints(
        &self,
        session: SessionId,
    ) -> Result<Vec<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT id, prompt FROM turn_checkpoints WHERE session_id = ? ORDER BY id DESC",
        )
        .bind(session.as_i64())
        .fetch_all(&self.pool)
        .await?)
    }

    pub(crate) async fn load_turn_checkpoints_from(
        &self,
        session: SessionId,
        id: i64,
    ) -> Result<Vec<TurnCheckpoint>> {
        let rows = sqlx::query(
            "SELECT id, workspace, transcript_position, conversation, workspace_journal
             FROM turn_checkpoints WHERE session_id = ? AND id >= ? ORDER BY id",
        )
        .bind(session.as_i64())
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let CheckpointData(messages, ids, episodes) = decode(row.try_get("conversation")?)?;
                let journal: Option<&[u8]> = row.try_get("workspace_journal")?;
                Ok(TurnCheckpoint {
                    id: row.try_get("id")?,
                    workspace: PathBuf::from(row.try_get::<String, _>("workspace")?),
                    transcript_position: usize::try_from(
                        row.try_get::<i64, _>("transcript_position")?,
                    )?,
                    conversation: ContextMessageSnapshot { messages, ids },
                    episodes,
                    workspace_journal: journal.map(decode).transpose()?,
                })
            })
            .collect()
    }

    /// Rebuild the checkpoint ledger and direct /ctx sources before any file
    /// rollback. Only the metadata is stored per turn, never another copy of
    /// every archived message.
    pub(crate) async fn checkpoint_episodes(
        &self,
        session: SessionId,
        context: &ContextMessageSnapshot,
        metadata: Option<Vec<Episode>>,
    ) -> Result<CheckpointEpisodes> {
        if !crate::episode::episodes_enabled() {
            return Ok(CheckpointEpisodes::default());
        }
        let ledger = match metadata {
            Some(mut saved) => {
                if saved.iter().any(|row| row.evicted_at_ms().is_some()) {
                    let persisted = self.load_episodes(session).await?;
                    for row in &mut saved {
                        if let Ok(index) = persisted.binary_search_by_key(&row.seq(), Episode::seq)
                        {
                            row.attach_checkpoint_archive(&persisted[index]);
                        }
                    }
                }
                saved
            }
            None => self
                .load_episodes(session)
                .await?
                .into_iter()
                .filter(|row| has_direct_marker(context, row))
                .collect(),
        };
        let mut sources = HashMap::new();
        let mut source_ids = HashMap::new();
        for row in &ledger {
            if let Some(marker) = row.marker_stable_id()
                && has_direct_marker(context, row)
                && !row.archive().is_empty()
            {
                sources.insert(
                    marker.to_owned(),
                    row.archive()
                        .iter()
                        .map(|item| item.message.clone())
                        .collect(),
                );
                source_ids.insert(
                    marker.to_owned(),
                    row.archive()
                        .iter()
                        .map(|item| item.stable_id.clone())
                        .collect(),
                );
            }
        }
        Ok(CheckpointEpisodes {
            ledger,
            sources,
            source_ids,
        })
    }

    async fn replace_checkpoint_episodes(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session: SessionId,
        episodes: &CheckpointEpisodes,
        now: i64,
    ) -> Result<()> {
        self.replace_context_control_snapshot_in_tx(
            tx,
            session,
            &HashMap::new(),
            &episodes.sources,
            &episodes.source_ids,
            now,
        )
        .await?;
        if crate::episode::episodes_enabled() {
            self.replace_episodes_snapshot_in_tx(tx, session, &episodes.ledger, now)
                .await?;
        }
        Ok(())
    }

    /// Publish a fork only once its history, images, worktree and, for a
    /// server request, its receipt agree.
    /// No commands, permissions, running goals or execution evidence transfer.
    ///
    /// # Errors
    /// Rolls back on a missing checkpoint, incomplete prefix or lost admission.
    pub(crate) async fn fork_checkpoint(
        &self,
        parent: SessionId,
        checkpoint: i64,
        transcript: &[TranscriptItem],
        worktree: &RecoveryId,
        admission: Option<ForkAdmission<'_>>,
    ) -> Result<SessionId> {
        let row = sqlx::query("SELECT transcript_position, conversation FROM turn_checkpoints WHERE session_id = ? AND id = ?")
            .bind(parent.as_i64()).bind(checkpoint).fetch_one(&self.pool).await?;
        let limit = usize::try_from(row.try_get::<i64, _>("transcript_position")?)?;
        let prefix = transcript
            .get(..limit)
            .context("Incomplete fork transcript")?;
        let CheckpointData(messages, ids, metadata) = decode(row.try_get("conversation")?)?;
        let context = ContextMessageSnapshot { messages, ids };
        let episodes = self.checkpoint_episodes(parent, &context, metadata).await?;
        let cache_key = self.conversation_cache_key(parent).await?;
        let now = now_ms();
        let mut tx = self.begin_write().await?;
        let child = SessionId::from_raw(sqlx::query_scalar(
            "INSERT INTO sessions (project_id, name, provider_id, model, reasoning_json,
                summary, conversation_cache_key, status, started_at_ms, updated_at_ms, kind, server_approval_level,
                server_work_mode)
             SELECT project_id, name, provider_id, model, reasoning_json,
                '', ?, 'completed', ?, ?, 'task', 'ask', server_work_mode
             FROM sessions WHERE id = ? RETURNING id")
            .bind(crate::provider::new_conversation_cache_key())
            .bind(now).bind(now).bind(parent.as_i64()).fetch_one(&mut *tx).await?);
        sqlx::query("INSERT INTO session_forks(session_id, parent_id, checkpoint_id, cache_key) VALUES (?, ?, ?, ?)")
            .bind(child.as_i64()).bind(parent.as_i64()).bind(checkpoint).bind(cache_key)
            .execute(&mut *tx).await?;
        self.replace_transcript_snapshot_in_tx(&mut tx, child, prefix, now)
            .await?;
        self.replace_context_snapshot_in_tx(&mut tx, child, &context, now)
            .await?;
        self.replace_checkpoint_episodes(&mut tx, child, &episodes, now)
            .await?;
        let mut images = std::collections::BTreeSet::new();
        for item in prefix {
            let refs = match item {
                TranscriptItem::UserImageMessage { images, .. } => images,
                TranscriptItem::FollowUpMessage(message) => &message.images,
                _ => continue,
            };
            images.extend(refs.iter().map(|image| image.id.as_str()));
        }
        if !images.is_empty() {
            let copied = sqlx::query(
                "INSERT INTO session_images (session_id,image_id,name,mime_type,byte_len,width,height,image_bytes,thumbnail_png)
                 SELECT ?,image_id,name,mime_type,byte_len,width,height,image_bytes,thumbnail_png
                 FROM session_images WHERE session_id = ? AND image_id IN (SELECT value FROM json_each(?))")
                .bind(child.as_i64()).bind(parent.as_i64()).bind(serde_json::to_string(&images)?)
                .execute(&mut *tx).await?;
            anyhow::ensure!(
                copied.rows_affected() == images.len() as u64,
                "Incomplete fork images"
            );
        }
        let linked = sqlx::query("UPDATE recovery_points SET session_id = ?, updated_at_ms = ? WHERE id = ? AND session_id IS NULL AND state = 'ready'")
            .bind(child.as_i64()).bind(now).bind(worktree.as_str()).execute(&mut *tx).await?;
        anyhow::ensure!(
            linked.rows_affected() == 1,
            "Fork worktree is no longer available"
        );
        if let Some(admission) = admission {
            let receipt = fork_receipt(child, parent, checkpoint);
            let saved = sqlx::query("UPDATE server_mutations SET result_json = ? WHERE workspace = ? AND operation = 'fork' AND session_id = ? AND request_id = ? AND result_json IS NULL")
                .bind(receipt.to_string()).bind(admission.workspace).bind(parent.as_i64()).bind(admission.request)
                .execute(&mut *tx).await?;
            anyhow::ensure!(saved.rows_affected() == 1, "Missing fork admission");
        }
        tx.commit().await?;
        Ok(child)
    }

    /// The message a fork was made before, until the fork has its own turn.
    ///
    /// Checkpoint ids are never reused, so a parent rewound past this point no
    /// longer has the row and there is nothing to offer.
    ///
    /// # Errors
    /// Fails if storage or a persisted row is invalid.
    pub(crate) async fn fork_prompt(&self, fork: SessionId) -> Result<Option<String>> {
        let origin: Option<(i64, i64)> = sqlx::query_as(
            "SELECT forks.parent_id, checkpoints.transcript_position
             FROM session_forks AS forks
             JOIN turn_checkpoints AS checkpoints
                ON checkpoints.id = forks.checkpoint_id
                AND checkpoints.session_id = forks.parent_id
             WHERE forks.session_id = ?1
                AND NOT EXISTS (SELECT 1 FROM turn_checkpoints WHERE session_id = ?1)",
        )
        .bind(fork.as_i64())
        .fetch_optional(&self.pool)
        .await?;
        let Some((parent, position)) = origin else {
            return Ok(None);
        };
        Ok(self
            .load_transcript_items(SessionId::from_raw(parent))
            .await?
            .get(usize::try_from(position)?)
            .and_then(TranscriptItem::resendable_prompt)
            .map(str::to_string))
    }

    pub(crate) async fn save_rewound_session(
        &self,
        session: SessionId,
        id: i64,
        transcript: &[TranscriptItem],
        conversation: Option<(&ContextMessageSnapshot, &CheckpointEpisodes)>,
    ) -> Result<()> {
        self.with_session_snapshot_tx("rewind", async move |tx, now| {
            self.replace_transcript_snapshot_in_tx(tx, session, transcript, now)
                .await?;
            self.replace_read_evidence_snapshot_in_tx(tx, session, &[], now).await?;
            self.replace_inspection_events_snapshot_in_tx(tx, session, &[], now).await?;
            if let Some((conversation, episodes)) = conversation {
                self.replace_context_snapshot_in_tx(tx, session, conversation, now)
                    .await?;
                self.replace_tool_call_identities_in_tx(tx, session, &[])
                    .await?;
                self.replace_native_replay_in_tx(tx, session, &Default::default())
                    .await?;
                self.replace_checkpoint_episodes(tx, session, episodes, now).await?;
                sqlx::query("DELETE FROM turn_checkpoints WHERE session_id = ? AND id >= ?")
                    .bind(session.as_i64())
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
            } else {
                // Later prompts start from the restored worktree. Retain the
                // conversation checkpoints with no outstanding file changes.
                sqlx::query("UPDATE turn_checkpoints SET workspace_journal = ? WHERE session_id = ? AND id >= ?")
                    .bind(encode(WorkspaceJournal::default())?)
                    .bind(session.as_i64())
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
            }
            Ok(())
        })
        .await
    }
}

fn encode(value: impl serde::Serialize) -> Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    serde_json::to_writer(&mut encoder, &value)?;
    encoder.flush()?;
    Ok(encoder.finish()?)
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    let mut decoded = Vec::new();
    decoder.read_to_end(&mut decoded)?;
    Ok(serde_json::from_slice(&decoded)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_checkpoint_has_no_episode_metadata() {
        let ids = vec!["msg-0".to_owned()];
        let bytes = encode((Vec::<ChatCompletionRequestMessage>::new(), &ids)).unwrap();
        let CheckpointData(_, saved, metadata) = decode(&bytes).unwrap();
        assert_eq!(saved, ids);
        assert!(metadata.is_none());
    }
}
