//! Conflicts between a session's worktree and the checkout.

use std::collections::BTreeMap;

use serde::Serialize;

use super::extract::{MutationKind, SessionRequest};
use super::*;
use crate::finish::FinishError;
use crate::recovery::{Choice, Conflict, ConflictBody, Part, Version};

/// One answer to one conflict.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Project,
    Agent,
    Both,
    Open,
    Text(String),
}

impl From<Answer> for Choice {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Project => Self::Project,
            Answer::Agent => Self::Agent,
            Answer::Both => Self::Both,
            Answer::Open => Self::Open,
            Answer::Text(text) => Self::Text(text),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettleMutation {
    request_id: String,
    revision: String,
    choices: BTreeMap<String, Vec<Answer>>,
}

/// `GET /sessions/{id}/worktree/conflicts`: both versions of every conflict.
pub(super) async fn read(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    // The checkout's side can hold other uncommitted work.
    authorize(api, &context.request.id, "read", None).await?;
    let set = match api.0.pool.conflicts(context.sid).await {
        Ok(set) => set,
        Err(PoolError::NoWorktree) => return Err(Failure(StatusCode::NOT_FOUND, "no_worktree")),
        Err(error) => {
            tracing::warn!(error = ?error, "worktree conflicts could not be read");
            return Err(Failure(StatusCode::CONFLICT, "worktree_failed"));
        }
    };
    Ok(response(json!({
        "session_id": context.sid.as_i64(),
        "revision": set.revision,
        "agent": set.agent_here,
        "conflicts": set.conflicts.iter().map(view).collect::<Vec<_>>(),
    })))
}

/// `POST /sessions/{id}/worktree/conflicts`: settles them in the worktree.
pub(super) async fn settle(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let session = context.sid.as_i64();
    // The checkout's files go into the worktree, not just this session's.
    authorize(api, id, "control", None).await?;
    let input: SettleMutation = body(req).await?;
    request_id(&input.request_id)?;
    let content = serde_json::to_string(&(&input.revision, &input.choices))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "conflicts", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    admit(api, id, "conflicts", session, &input.request_id, &content).await?;
    let choices = input
        .choices
        .into_iter()
        .map(|(path, answers)| (path, answers.into_iter().map(Choice::from).collect()))
        .collect();
    let settled = match api
        .0
        .pool
        .settle_conflicts(context.sid, &input.revision, &choices)
        .await
    {
        Ok(settled) => settled,
        Err(PoolError::Finish(FinishError::Changed)) => {
            return Err(Failure(StatusCode::CONFLICT, "changes_moved"));
        }
        Err(PoolError::Finish(FinishError::Invalid(reason))) => {
            return Ok(refused(
                StatusCode::BAD_REQUEST,
                "invalid_choices",
                &reason,
                id,
            ));
        }
        Err(PoolError::Finish(FinishError::Git(error)) | PoolError::Failed(error)) => {
            let reason = format!("{error:#}");
            return Ok(refused(
                StatusCode::CONFLICT,
                "worktree_failed",
                &reason,
                id,
            ));
        }
        Err(error) => return Err(pool_failure(error)),
    };
    let result = json!({
        "session_id": session,
        "open": settled.open,
        "request": settled.request,
    });
    finish(api, "conflicts", session, &input.request_id, &result).await?;
    Ok(response(result))
}

fn refused(status: StatusCode, code: &'static str, reason: &str, id: &Identity) -> Response {
    error_with(status, code, &crate::redact::redact(reason), &id.request)
}

fn view(conflict: &Conflict) -> Value {
    match &conflict.body {
        ConflictBody::Lines(parts) => {
            let parts: Vec<Value> = parts
                .iter()
                .enumerate()
                .map(|(index, part)| part_view(&conflict.body, index, part))
                .collect();
            json!({"path": conflict.path, "kind": "lines", "parts": parts})
        }
        ConflictBody::Versions { project, agent } => json!({
            "path": conflict.path,
            "kind": "versions",
            "project": project.iter().map(version_view).collect::<Vec<_>>(),
            "agent": agent.iter().map(version_view).collect::<Vec<_>>(),
        }),
    }
}

fn part_view(body: &ConflictBody, index: usize, part: &Part) -> Value {
    let mask = |text: &str| crate::redact::redact(text).into_owned();
    match part {
        Part::Same(_) => {
            let shown = body.nearby(index);
            json!({"same": shown.map(|shown| json!({
                "start": mask(shown.start),
                "left_out": shown.left_out,
                "end": mask(shown.end),
            }))})
        }
        Part::Both {
            project,
            base,
            agent,
        } => {
            let shown = [project, base, agent].map(|text| mask(text));
            // Editing masked text would write the mask into the file.
            let masked = shown
                .iter()
                .zip([project, base, agent])
                .any(|(a, b)| a != b);
            let [project, base, agent] = shown;
            json!({"project": project, "base": base, "agent": agent, "masked": masked})
        }
    }
}

fn version_view(version: &Version) -> Value {
    let shown = version.text.as_deref().map(crate::redact::redact);
    let masked = shown.as_deref() != version.text.as_deref();
    json!({"path": version.path, "bytes": version.bytes, "text": shown, "masked": masked})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conflict_shows_nearby_lines_and_masks_secrets() {
        let key = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let conflict = Conflict {
            path: "a.txt".into(),
            body: ConflictBody::Lines(vec![
                Part::Same("1\n2\n3\n4\n5\n6\n".into()),
                Part::Both {
                    project: "mine\n".into(),
                    base: String::new(),
                    agent: format!("token={key}\n"),
                },
                Part::Same("7\n".into()),
            ]),
        };
        assert_eq!(
            view(&conflict),
            json!({"path": "a.txt", "kind": "lines", "parts": [
                {"same": {"start": "", "left_out": 3, "end": "4\n5\n6\n"}},
                {"project": "mine\n", "base": "", "agent": "token=[REDACTED:GitHub token]\n", "masked": true},
                {"same": {"start": "7\n", "left_out": 0, "end": ""}},
            ]})
        );
    }

    #[test]
    fn the_documented_samples_match() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../docs/server-contract.json")).unwrap();
        let input: SettleMutation =
            serde_json::from_value(fixture["requests"]["conflicts"].clone()).unwrap();
        assert_eq!(input.revision, fixture["conflicts"]["revision"]);
        let text = format!("{}\nfn parse() {{\n    trim();\n", "// note\n".repeat(12));
        let conflicts = [
            Conflict {
                path: "src/parser.rs".into(),
                body: ConflictBody::Lines(vec![
                    Part::Same(text),
                    Part::Both {
                        project: "    check_length();\n".into(),
                        base: "    check();\n".into(),
                        agent: "    check_input();\n".into(),
                    },
                    Part::Same("}\n".into()),
                ]),
            },
            Conflict {
                path: "assets/logo.png".into(),
                body: ConflictBody::Versions {
                    project: vec![Version {
                        path: "assets/logo.png".into(),
                        bytes: 2048,
                        text: None,
                    }],
                    agent: vec![],
                },
            },
        ];
        assert_eq!(
            json!(conflicts.iter().map(view).collect::<Vec<_>>()),
            fixture["conflicts"]["conflicts"]
        );
        let known: Vec<&str> = conflicts.iter().map(|one| one.path.as_str()).collect();
        assert!(
            input
                .choices
                .keys()
                .all(|path| known.contains(&path.as_str()))
        );
    }

    #[test]
    fn a_deleted_or_binary_side_has_no_text() {
        let conflict = Conflict {
            path: "logo.png".into(),
            body: ConflictBody::Versions {
                project: vec![],
                agent: vec![Version {
                    path: "logo.png".into(),
                    bytes: 9,
                    text: None,
                }],
            },
        };
        assert_eq!(
            view(&conflict),
            json!({"path": "logo.png", "kind": "versions", "project": [],
                "agent": [{"path": "logo.png", "bytes": 9, "text": null, "masked": false}]})
        );
    }
}
