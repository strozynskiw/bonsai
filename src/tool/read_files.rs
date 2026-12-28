//! A planning shortcut for transports that accept only one tool call.
//! The shortcut never opens a file. Each path becomes a normal read_region
//! before hooks, budgets, permission decisions and read admission.
use std::path::{Component, Path};

use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolEffectPolicy, ToolOutput, schema};
use crate::provider::ToolCall;

const MAX_FILES: usize = 4;
const MAX_PATH: usize = 512;
const LINES: usize = 100;

#[derive(Debug)]
pub(super) struct ReadFiles;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    paths: Vec<String>,
}

// Compare lexical paths without touching the filesystem before approval.
// Path already ignores interior "." and repeated separators.
fn relative(path: &str) -> &Path {
    let path = Path::new(path);
    path.strip_prefix(".").unwrap_or(path)
}

pub(crate) fn paths(args: Value) -> Result<Vec<String>> {
    let Selection { paths } = schema::parse_args("read_files", args)?;
    ensure!(
        (2..=MAX_FILES).contains(&paths.len()),
        "read_files needs 2 to {MAX_FILES} paths"
    );
    for (i, raw) in paths.iter().enumerate() {
        let path = Path::new(raw);
        ensure!(
            !raw.trim().is_empty()
                && raw.len() <= MAX_PATH
                && !raw.chars().any(char::is_control)
                && path
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
                && path.file_name().is_some()
                && !paths[..i]
                    .iter()
                    .any(|seen| relative(seen) == relative(raw)),
            "read_files needs distinct relative file paths inside the project"
        );
    }
    Ok(paths)
}

impl ReadFiles {
    pub(super) fn expand(call: &ToolCall) -> Option<Vec<ToolCall>> {
        let files = paths(serde_json::from_str(&call.arguments).ok()?).ok()?;
        Some(
            files
                .into_iter()
                .enumerate()
                .map(|(i, path)| ToolCall {
                    id: if i == 0 {
                        call.id.clone()
                    } else {
                        format!("call_{}", uuid::Uuid::now_v7().simple())
                    },
                    name: "read_region".into(),
                    arguments: json!({"path":path,"start_line":1,"end_line":LINES}).to_string(),
                })
                .collect(),
        )
    }
}

#[async_trait]
impl Tool for ReadFiles {
    fn name(&self) -> &str {
        "read_files"
    }

    fn description(&self) -> &str {
        "Prefer for inspecting 2–4 known text files together. First 100 lines per file, subject to read limits. Use relative paths. Call alone."
    }

    fn parameters_schema(&self) -> Value {
        schema::closed_object(
            [(
                "paths",
                json!({
                    "type":"array", "items":{"type":"string","maxLength":MAX_PATH},
                    "minItems":2, "maxItems":MAX_FILES
                }),
            )],
            &["paths"],
        )
    }

    fn effect_policy(&self) -> ToolEffectPolicy {
        ToolEffectPolicy::ReadOnly
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput> {
        // Only malformed or mixed calls can reach the unexpanded form.
        paths(args)?;
        anyhow::bail!("Use read_files alone in a planning turn.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_files_rejects_an_invalid_selection_in_full() {
        for args in [
            json!({"paths":[]}),
            json!({"paths":["one"]}),
            json!({"paths":["a","b","c","d","e"]}),
            json!({"paths":["one","one"]}),
            json!({"paths":["one","./one"]}),
            json!({"paths":["././file","file"]}),
            json!({"paths":["src//file","src/./file"]}),
            json!({"paths":["one",""]}),
            json!({"paths":["one","../elsewhere"]}),
            json!({"paths":["one","/etc/file"]}),
            json!({"paths":["one","file\nheader"]}),
            json!({"paths":["one","a".repeat(MAX_PATH+1)]}),
            json!({"paths":["one","two"],"extra":true}),
            json!({"paths":["one",false]}),
        ] {
            assert!(paths(args.clone()).is_err(), "{args}");
        }
    }
}
