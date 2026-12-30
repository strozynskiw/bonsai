//! Session-scoped images. Admission writes them in the command's transaction.
use super::*;

/// Validated image bytes and a bounded PNG thumbnail prepared outside SQLite.
#[derive(Debug)]
pub(crate) struct SessionImage {
    pub(crate) reference: crate::protocol::ImageReference,
    pub(crate) bytes: Vec<u8>,
    pub(crate) thumbnail_png: Vec<u8>,
}

/// Encoded content returned only after the caller authorizes this session.
#[derive(Debug)]
pub(crate) struct ImageContent {
    pub(crate) mime_type: String,
    pub(crate) bytes: Vec<u8>,
}

/// A small preview or the original encoded image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageVariant {
    Thumbnail,
    Original,
}

impl Storage {
    /// Store validated data atomically with the command that accepted it.
    ///
    /// # Errors
    /// Returns transaction or schema-constraint failures.
    pub(crate) async fn insert_session_images_in_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        session: SessionId,
        images: &[SessionImage],
    ) -> Result<()> {
        for image in images {
            let reference = &image.reference;
            sqlx::query("INSERT INTO session_images (session_id,image_id,name,mime_type,byte_len,width,height,image_bytes,thumbnail_png) VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(session_id,image_id) DO NOTHING")
                .bind(session.as_i64()).bind(&reference.id).bind(&reference.name)
                .bind(&reference.mime_type).bind(reference.byte_len as i64)
                .bind(i64::from(reference.width)).bind(i64::from(reference.height))
                .bind(&image.bytes).bind(&image.thumbnail_png).execute(&mut **tx).await?;
        }
        Ok(())
    }

    /// Reload only the images accepted for this session. Missing or changed
    /// bytes must hold a queued request instead of silently sending text alone.
    ///
    /// # Errors
    /// Returns an error when an owned image is missing, changed or cannot be read.
    pub(crate) async fn queued_images(
        &self,
        session: SessionId,
        references: &[crate::protocol::ImageReference],
    ) -> Result<Vec<SessionImage>> {
        let mut images = Vec::new();
        for reference in references {
            let (bytes, thumbnail_png): (Vec<u8>, Vec<u8>) = sqlx::query_as(
                "SELECT image_bytes, thumbnail_png FROM session_images WHERE session_id = ? AND image_id = ? AND mime_type = ? AND byte_len = ?"
            ).bind(session.as_i64()).bind(&reference.id).bind(&reference.mime_type).bind(reference.byte_len as i64)
             .fetch_one(&self.pool).await?;
            anyhow::ensure!(
                bytes.len() == reference.byte_len
                    && blake3::hash(&bytes).to_hex().as_str() == reference.id,
                "Queued image changed"
            );
            images.push(SessionImage {
                reference: reference.clone(),
                bytes,
                thumbnail_png,
            });
        }
        Ok(images)
    }

    /// Fetch session-owned data without accepting any filesystem path.
    ///
    /// # Errors
    /// Returns storage errors; unknown ids and unsupported stored media are absent.
    pub(crate) async fn session_image(
        &self,
        session: SessionId,
        image_id: &str,
        variant: ImageVariant,
    ) -> Result<Option<ImageContent>> {
        if image_id.len() != 64
            || !image_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Ok(None);
        }
        let query = match variant {
            ImageVariant::Thumbnail => {
                "SELECT 'image/png' AS mime_type, thumbnail_png AS bytes FROM session_images WHERE session_id = ? AND image_id = ?"
            }
            ImageVariant::Original => {
                "SELECT mime_type, image_bytes AS bytes FROM session_images WHERE session_id = ? AND image_id = ?"
            }
        };
        let row = sqlx::query(query)
            .bind(session.as_i64())
            .bind(image_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|row| {
            Ok(ImageContent {
                mime_type: row.try_get("mime_type")?,
                bytes: row.try_get("bytes")?,
            })
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(value: u8) -> SessionImage {
        let bytes = crate::image_input::png_bytes(2, 1, &[value; 8]).unwrap();
        SessionImage {
            reference: crate::protocol::ImageReference {
                id: blake3::hash(&bytes).to_hex().to_string(),
                name: "image.png".into(),
                mime_type: "image/png".into(),
                byte_len: bytes.len(),
                width: 2,
                height: 1,
            },
            thumbnail_png: bytes.clone(),
            bytes,
        }
    }

    #[tokio::test]
    async fn rejected_receipt_rolls_back_new_blobs_and_checks_attachment_identity() {
        let fixture = super::super::test_utils::TestStorage::new().await;
        let db = &fixture.storage;
        let session = fixture.start_session().await;
        let first = image(100);
        let second = image(200);
        db.admit_server_command_with_images(session, "same", "Inspect", "run", &[first])
            .await
            .unwrap();
        let second_id = second.reference.id.clone();
        assert!(
            db.admit_server_command_with_images(session, "same", "Inspect", "other", &[second])
                .await
                .is_err()
        );
        assert!(
            db.session_image(session, &second_id, ImageVariant::Original)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.server_command(session, "same", "Inspect").await.is_err(),
            "text-only replay cannot claim an image receipt"
        );
        let first = image(100);
        assert!(
            db.server_command_with_images(
                session,
                "same",
                "Inspect",
                std::slice::from_ref(&first.reference)
            )
            .await
            .unwrap()
            .is_some()
        );
        db.admit_server_command_with_images(session, "another", "Inspect", "other", &[first])
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_images")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 1, "identical bytes are stored once per session");
        let mut invalid = image(42);
        invalid.reference.byte_len += 1;
        assert!(
            db.admit_server_command_with_images(session, "invalid", "Inspect", "other", &[invalid])
                .await
                .is_err()
        );
        assert!(
            db.server_command(session, "invalid", "Inspect")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn cold_followup_restores_images_as_uncertain_display_evidence() {
        let fixture = super::super::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let image = image(100);
        let reference = image.reference.clone();
        fixture
            .storage
            .admit_server_followup_with_images(session, "followup", "Look here", "run", 0, &[image])
            .await
            .unwrap();
        fixture
            .storage
            .interrupt_abandoned_server_commands(session)
            .await
            .unwrap();
        let saved = fixture
            .storage
            .load_session_snapshot(session)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(&saved.transcript[..], [crate::protocol::TranscriptItem::FollowUpMessage(message)] if message.images == [reference] && message.state == crate::protocol::FollowUpState::Unknown)
        );
        assert!(
            fixture
                .storage
                .load_message_history(session)
                .await
                .unwrap()
                .is_empty(),
            "uncertain image follow-ups never auto-resend"
        );
        let tui = saved
            .transcript
            .iter()
            .cloned()
            .map(crate::tui::transcript::TranscriptItem::from)
            .collect::<Vec<_>>();
        let roundtrip = tui
            .iter()
            .map(crate::protocol::TranscriptItem::from)
            .collect::<Vec<_>>();
        assert_eq!(
            serde_json::to_value(roundtrip).unwrap(),
            serde_json::to_value(saved.transcript).unwrap()
        );
    }
}
