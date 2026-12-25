//! `bonsai sessions`: list this project's chats from the shell.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;

use crate::storage::{SessionSummary, Storage};
use crate::tui::session_picker::session_title;

const USAGE: &str = "Usage: bonsai sessions [--limit <n>] [--json]";
const DEFAULT_LIMIT: u32 = 20;

/// What `bonsai sessions` lists and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionsCommand {
    limit: u32,
    json: bool,
}

impl SessionsCommand {
    /// Parse the arguments after `sessions`.
    ///
    /// # Errors
    ///
    /// Returns the usage line for an unknown option or an invalid limit.
    pub(super) fn parse(args: &[String]) -> Result<Self> {
        let mut command = Self {
            limit: DEFAULT_LIMIT,
            json: false,
        };
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let flag = super::Flag::parse(arg);
            match flag.name {
                "--limit" => {
                    command.limit = flag
                        .value(&mut args, "a positive number.")?
                        .parse()
                        .ok()
                        .filter(|limit| *limit > 0)
                        .ok_or_else(|| anyhow::anyhow!(USAGE))?;
                }
                "--json" if flag.inline.is_none() => command.json = true,
                _ => anyhow::bail!(USAGE),
            }
        }
        Ok(command)
    }

    /// Render the sessions of the project in `project`, newest activity first.
    ///
    /// # Errors
    ///
    /// Fails when the session database cannot be read.
    pub(crate) async fn run(self, project: &Path) -> Result<String> {
        let storage = Storage::open().await?;
        let result = self.list(&storage, project).await;
        storage.close().await;
        result
    }

    async fn list(self, storage: &Storage, project: &Path) -> Result<String> {
        // One row more than shown tells whether older sessions are left out.
        let mut sessions = storage
            .recent_sessions_for_project(project, i64::from(self.limit) + 1)
            .await?;
        let shown = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let more = sessions.len() > shown;
        sessions.truncate(shown);
        if self.json {
            return Ok(serde_json::to_string_pretty(
                &sessions.iter().map(json_row).collect::<Vec<_>>(),
            )? + "\n");
        }
        Ok(render_text(&sessions, more, project))
    }
}

fn json_row(session: &SessionSummary) -> serde_json::Value {
    serde_json::json!({
        "id": session.id.as_i64(),
        "title": session_title(session),
        "status": session.status.label(),
        "provider": session.provider_id,
        "model": session.model,
        "updated_at_ms": session.updated_at_ms,
    })
}

fn render_text(sessions: &[SessionSummary], more: bool, project: &Path) -> String {
    if sessions.is_empty() {
        return format!("No saved sessions in {}.\n", project.display());
    }
    let mut text = String::new();
    for session in sessions {
        // A title comes from a prompt or the model: keep it on its row.
        let title: String = session_title(session)
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect();
        let _ = writeln!(
            text,
            "{:>6}  {:<8}  {:<11}  {}",
            format!("#{}", session.id),
            crate::util::time::relative_age(session.updated_at_ms),
            session.status.label(),
            title.trim(),
        );
    }
    text.push_str("\nResume one with `bonsai -c <id>`.");
    if more {
        text.push_str(" Older ones: `--limit <n>`.");
    }
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<SessionsCommand> {
        SessionsCommand::parse(&args.iter().map(ToString::to_string).collect::<Vec<_>>())
    }

    #[test]
    fn options_parse_strictly() {
        let command = parse(&["--limit=3", "--json"]).unwrap();
        assert_eq!((command.limit, command.json), (3, true));
        assert_eq!(parse(&[]).unwrap().limit, DEFAULT_LIMIT);
        for args in [&["--limit", "0"][..], &["--limit", "x"], &["12"]] {
            assert_eq!(parse(args).unwrap_err().to_string(), USAGE, "{args:?}");
        }
    }

    #[tokio::test]
    async fn lists_this_projects_sessions_newest_first() {
        let temp = tempfile::TempDir::new().unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let here = temp.path().join("here");
        let other = temp.path().join("other");
        for path in [&here, &other] {
            std::fs::create_dir(path).unwrap();
        }
        let list = |args: &'static [&'static str]| {
            let (storage, here) = (&storage, &here);
            async move { parse(args).unwrap().list(storage, here).await.unwrap() }
        };
        assert!(list(&[]).await.starts_with("No saved sessions in "));
        assert_eq!(list(&["--json"]).await, "[]\n");

        let mut ids = Vec::new();
        for (path, title) in [
            (&here, "First\ntask"),
            (&other, "Elsewhere"),
            (&here, "Second"),
        ] {
            let id = storage
                .start_session(path, "openai", "model", Default::default())
                .await
                .unwrap();
            storage.set_session_summary(id, title).await.unwrap();
            ids.push(id);
        }
        let text = list(&[]).await;
        let rows: Vec<_> = text.lines().take(2).collect();
        assert!(rows[0].contains(&format!("#{}", ids[2])) && rows[0].ends_with("Second"));
        assert!(rows[1].contains(&format!("#{}", ids[0])) && rows[1].ends_with("First task"));
        assert!(!text.contains("Elsewhere") && !text.contains("--limit"));
        assert!(list(&["--limit", "1"]).await.contains("Older ones"));

        let json: serde_json::Value = serde_json::from_str(&list(&["--json"]).await).unwrap();
        assert_eq!(json[0]["id"], ids[2].as_i64());
        assert_eq!(json[1]["title"], "First\ntask");
    }
}
