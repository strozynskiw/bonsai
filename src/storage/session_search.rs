//! Finding a chat again by something that was written in it.
use anyhow::{Context, Result};
use sqlx::Row;

use super::Storage;
use super::sessions::fts_literal_query;

/// How much of the matching line to keep around the match, in characters.
const BEFORE: usize = 48;
const AFTER: usize = 120;
/// Marks the match in `highlight()`; neither occurs in ordinary text.
const OPEN: char = '\u{2}';
const CLOSE: char = '\u{3}';

/// The newest matching message of one session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SessionMatch {
    pub(crate) session_id: i64,
    /// Index of the message in the session's transcript.
    pub(crate) position: i64,
    pub(crate) role: String,
    /// How many messages of the session match.
    pub(crate) hits: i64,
    #[serde(flatten)]
    pub(crate) line: MatchLine,
}

/// The line around a match, with credentials masked.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct MatchLine {
    pub(crate) before: String,
    /// `None` when the text is part of a credential.
    #[serde(rename = "match")]
    pub(crate) found: Option<String>,
    pub(crate) after: String,
}

impl Storage {
    /// Reuse the project's saved prompt text, oldest first. Read only the
    /// transcript, never expanded model input, tool output or attachments.
    ///
    /// # Errors
    /// Returns an error if the local transcript cannot be queried.
    pub(crate) async fn recent_project_prompts(
        &self,
        root: &std::path::Path,
    ) -> Result<Vec<(super::SessionId, String)>> {
        use futures::TryStreamExt;
        const MAX_BYTES: usize = 1024 * 1024;
        let mut rows = sqlx::query_as::<_, (i64, String)>(
            r#"
            SELECT b.session_id, b.body FROM transcript_blocks b
            JOIN sessions s ON s.id = b.session_id
            JOIN projects p ON p.id = s.project_id
            WHERE p.path = ? AND s.kind = 'task' AND s.archived_at_ms IS NULL
              AND ((b.kind = 'user' AND b.metadata_json = '{}')
                OR (b.kind = 'followup' AND CASE WHEN json_valid(b.metadata_json) THEN
                    json_extract(b.metadata_json, '$.state') = 'delivered'
                    AND json_array_length(b.metadata_json, '$.images') = 0 END))
              AND length(CAST(b.body AS BLOB)) BETWEEN 1 AND 262144
            ORDER BY s.updated_at_ms DESC, s.id DESC, b.seq DESC
            LIMIT 200
            "#,
        )
        .bind(super::canonical_project_path(root))
        .fetch(&self.pool);
        let mut prompts = Vec::new();
        let mut bytes = 0;
        while let Some((id, text)) = rows
            .try_next()
            .await
            .context("Failed to load prompt history")?
        {
            if text.trim().is_empty()
                || crate::redact::first_secret(&text).is_some()
                || text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
            {
                continue;
            }
            bytes += text.len();
            if bytes > MAX_BYTES {
                break;
            }
            prompts.push((super::SessionId::from_raw(id), text));
        }
        prompts.reverse();
        Ok(prompts)
    }

    /// Sessions of `project` whose user or assistant messages hold `query`,
    /// most recently updated first. The last word may be incomplete, so a
    /// search can follow the typing. A non-empty `allowed` limits the sessions.
    ///
    /// # Errors
    /// Returns an error when the index cannot be read.
    pub(crate) async fn search_project_sessions(
        &self,
        project: &str,
        query: &str,
        limit: i64,
        allowed: &[i64],
    ) -> Result<Vec<SessionMatch>> {
        if !query.chars().any(char::is_alphanumeric) {
            // The index holds words. Punctuation alone is no search term.
            return Ok(Vec::new());
        }
        let terms = format!("{} *", fts_literal_query(query));
        let allowed = serde_json::to_string(allowed)?;
        let newest = sqlx::query(
            r#"
            SELECT messages.session_id, MAX(messages.id) AS message_id, COUNT(*) AS hits
            FROM messages_fts
            JOIN messages ON messages.id = messages_fts.rowid
            JOIN sessions ON sessions.id = messages.session_id
            JOIN projects ON projects.id = sessions.project_id
            WHERE messages_fts MATCH ?
              AND messages.role IN ('user', 'assistant')
              AND projects.path = ?
              AND (? = '[]' OR sessions.id IN (SELECT value FROM json_each(?)))
            GROUP BY messages.session_id
            ORDER BY sessions.updated_at_ms DESC, sessions.id DESC
            LIMIT ?
            "#,
        )
        .bind(&terms)
        .bind(project)
        .bind(&allowed)
        .bind(&allowed)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await
        .context("Failed to search the project's sessions")?;

        let mut matches = Vec::with_capacity(newest.len());
        for row in newest {
            let session: i64 = row.try_get("session_id")?;
            let message: i64 = row.try_get("message_id")?;
            // Suppressed rows leave gaps in `seq`; a reader counts what is there.
            let found = sqlx::query(
                r#"
                SELECT messages.role,
                       highlight(messages_fts, 0, char(2), char(3)) AS marked,
                       (SELECT COUNT(*) FROM transcript_blocks
                        WHERE session_id = messages.session_id AND seq < (
                          SELECT MAX(seq) FROM transcript_blocks AS block
                          WHERE block.session_id = messages.session_id
                            AND block.body = messages.content)) AS position
                FROM messages_fts
                JOIN messages ON messages.id = messages_fts.rowid
                WHERE messages_fts MATCH ? AND messages_fts.rowid = ?
                "#,
            )
            .bind(&terms)
            .bind(message)
            .fetch_optional(&self.pool)
            .await
            .context("Failed to read a matching message")?;
            // A run that ended meanwhile may have rewritten its messages.
            let Some(found) = found else { continue };
            matches.push(SessionMatch {
                session_id: session,
                position: found.try_get("position")?,
                role: found.try_get("role")?,
                hits: row.try_get("hits")?,
                line: MatchLine::of(&found.try_get::<String, _>("marked")?),
            });
        }
        Ok(matches)
    }
}

impl MatchLine {
    fn of(marked: &str) -> Self {
        let Some((before, rest)) = marked.split_once(OPEN) else {
            return Self::default();
        };
        let Some((found, after)) = rest.split_once(CLOSE) else {
            return Self::default();
        };
        let after = after.replace([OPEN, CLOSE], "");
        let text = format!("{before}{found}{after}");
        let masked = crate::redact::redact(&text);
        // Masking moves the text. The first place it still stands will do:
        // only what is left after masking is ever shown.
        let start = match &masked {
            std::borrow::Cow::Borrowed(_) => Some(before.len()),
            std::borrow::Cow::Owned(masked) => masked.find(found),
        };
        let Some(start) = start else {
            return Self::default();
        };
        let line = masked[..start].rsplit('\n').next().unwrap_or_default();
        let rest = masked[start + found.len()..]
            .split('\n')
            .next()
            .unwrap_or_default();
        Self {
            before: tail(line.trim_start(), BEFORE),
            found: Some(found.split_whitespace().collect::<Vec<_>>().join(" ")),
            after: head(rest.trim_end(), AFTER),
        }
    }
}

fn tail(text: &str, limit: usize) -> String {
    match text.char_indices().rev().nth(limit) {
        Some((at, cut)) => format!("…{}", &text[at + cut.len_utf8()..]),
        None => text.to_string(),
    }
}

fn head(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::TranscriptItem;
    use crate::storage::test_utils::TestStorage;

    fn user(text: &str) -> TranscriptItem {
        TranscriptItem::UserMessage { text: text.into() }
    }
    fn assistant(text: &str) -> TranscriptItem {
        TranscriptItem::AssistantMessage { text: text.into() }
    }

    async fn search(fixture: &TestStorage, query: &str) -> Vec<SessionMatch> {
        let project = fixture.project_path().canonicalize().unwrap();
        fixture
            .storage
            .search_project_sessions(&project.to_string_lossy(), query, 10, &[])
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn prompt_history_uses_only_project_prompts_and_forgets_deleted_sessions() {
        let fixture = TestStorage::new().await;
        let root = fixture.project_path();
        let store = &fixture.storage;
        let first = fixture.start_session().await;
        let second = fixture.start_session().await;
        store
            .replace_transcript_snapshot(
                first,
                &[
                    user("first\nline"),
                    assistant("never a prompt"),
                    user(&format!("ghp_{}", "a1B2c3D4e5".repeat(4))),
                    user(&"x".repeat(262145)),
                ],
            )
            .await
            .unwrap();
        store
            .replace_transcript_snapshot(second, &[user("next")])
            .await
            .unwrap();
        let other = root.join("elsewhere");
        std::fs::create_dir(&other).unwrap();
        let foreign = store
            .start_session(&other, "mock", "model", Default::default())
            .await
            .unwrap();
        store
            .replace_transcript_snapshot(foreign, &[user("other project")])
            .await
            .unwrap();
        assert_eq!(
            store.recent_project_prompts(root).await.unwrap(),
            [(first, "first\nline".into()), (second, "next".into())]
        );
        store.forget_session(root, first).await.unwrap();
        assert_eq!(
            store.recent_project_prompts(root).await.unwrap(),
            [(second, "next".into())]
        );
    }

    #[tokio::test]
    async fn finds_the_newest_line_and_where_it_is() {
        let fixture = TestStorage::new().await;
        let chat = fixture.start_session().await;
        let other = fixture.start_session().await;
        fixture
            .storage
            .replace_transcript_snapshot(
                chat,
                &[
                    user("Why does the parser fail?"),
                    TranscriptItem::ReasoningSummary {
                        text: "A lifetime problem".into(),
                    },
                    assistant("Two causes.\n  The lifetime of `Token` is too short.\nFixed."),
                    user("Thanks"),
                ],
            )
            .await
            .unwrap();
        fixture
            .storage
            .replace_transcript_snapshot(other, &[user("Unrelated")])
            .await
            .unwrap();

        // Any case, an unfinished last word, and thinking left out.
        let found = search(&fixture, "THE lifet").await;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, chat.as_i64());
        assert_eq!((found[0].position, found[0].hits), (2, 1));
        assert_eq!(found[0].role, "assistant");
        assert_eq!(
            found[0].line,
            MatchLine {
                before: String::new(),
                found: Some("The lifetime".into()),
                after: " of `Token` is too short.".into(),
            }
        );
        assert!(search(&fixture, "problem").await.is_empty());
        assert!(search(&fixture, "*(").await.is_empty());

        // A limited token never learns about other chats.
        let project = fixture.project_path().canonicalize().unwrap();
        let limited = fixture
            .storage
            .search_project_sessions(
                &project.to_string_lossy(),
                "lifetime",
                10,
                &[other.as_i64()],
            )
            .await
            .unwrap();
        assert!(limited.is_empty());
        let elsewhere = fixture
            .storage
            .search_project_sessions("/another/project", "lifetime", 10, &[])
            .await
            .unwrap();
        assert!(elsewhere.is_empty());
    }

    #[test]
    fn a_long_line_is_cut_around_the_match() {
        let line = MatchLine::of(&format!(
            "first\n{}\u{2}needle\u{3}{}\nlast",
            "é".repeat(60),
            "ü".repeat(200)
        ));
        assert_eq!(line.before, format!("…{}", "é".repeat(BEFORE)));
        assert_eq!(line.found.as_deref(), Some("needle"));
        assert_eq!(line.after, format!("{}…", "ü".repeat(AFTER)));
    }

    #[test]
    fn credentials_never_reach_the_line() {
        let key = format!("sk-ant-api03-{}", "a1B2c3D4".repeat(8));
        let beside = MatchLine::of(&format!("use \u{2}key\u{3} {key} here"));
        let shown = format!("{beside:?}");
        assert_eq!(beside.found.as_deref(), Some("key"));
        assert!(!shown.contains("a1B2c3D4"), "{shown}");

        let inside = MatchLine::of(&key.replacen("api03", "\u{2}api03\u{3}", 1));
        assert_eq!(inside, MatchLine::default());
    }
}
