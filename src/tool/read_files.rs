//! A batch shortcut for transports that accept only one tool call.
//! The shortcut never opens a file. Each path becomes a normal read_region
//! before hooks, budgets, permission decisions and read admission.
use std::path::{Component, Path};

use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::discovery::DiscoveryMode;
use super::{Tool, ToolEffectPolicy, ToolOutput, schema};
use crate::provider::ToolCall;

pub(crate) const WAVE_SIZE: usize = 4;
const MAX_FILES: usize = 2 * WAVE_SIZE;
const PREVIEW_LINES: usize = LINES / 2;
const MAX_PATH: usize = 512;
const LINES: usize = 100;
// The smallest wide group still has WAVE_SIZE other paths.
pub(super) const MAX_PRIMARY_LINES: usize = (MAX_FILES - WAVE_SIZE) * PREVIEW_LINES;

#[derive(Debug)]
pub(super) struct ReadFiles(pub(super) DiscoveryMode);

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
    ensure!(
        paths.iter().map(String::len).sum::<usize>() <= WAVE_SIZE * MAX_PATH,
        "Grouped paths exceed 2048 bytes. Request fewer files."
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
    fn prioritizes_first(&self) -> bool {
        matches!(
            self.0,
            DiscoveryMode::BatchDraft | DiscoveryMode::BatchWriter
        )
    }

    pub(super) fn expand(&self, call: &ToolCall) -> Option<Vec<ToolCall>> {
        let files = paths(serde_json::from_str(&call.arguments).ok()?).ok()?;
        let wide = files.len() > WAVE_SIZE;
        let per_file = if wide { PREVIEW_LINES } else { LINES };
        // Reserve every other path's share before spending the rest of the
        // 400-line budget on the batch's first file, often its contract.
        let first = if wide && self.prioritizes_first() {
            (MAX_FILES + 1 - files.len()) * PREVIEW_LINES
        } else {
            per_file
        };
        Some(
            files
                .into_iter()
                .enumerate()
                .map(|(i, path)| {
                    let lines = if i == 0 { first } else { per_file };
                    ToolCall {
                        id: if i == 0 {
                            call.id.clone()
                        } else {
                            format!("call_{}", uuid::Uuid::now_v7().simple())
                        },
                        name: "read_region".into(),
                        arguments: json!({"path":path,"start_line":1,"end_line":lines}).to_string(),
                    }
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
        if self.prioritizes_first() {
            return "Call alone with 2–8 known relative text paths. Up to 4: first 100 lines each. For 5–8: 12 KiB/file, first 50 lines each. Put the contract first. The first path gets 200, 150 or 100 lines in groups of 5, 6 or 7. Read larger files separately.";
        }
        "Call alone with 2–8 known relative text paths. Up to 4 files: first 100 lines each. For 5–8 small files: first 50 lines each, 12 KiB per file. Read larger files separately."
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
        anyhow::bail!("Use read_files alone in a turn.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_files_wide_keeps_the_total_line_budget() {
        let schema = ReadFiles(DiscoveryMode::Standard).parameters_schema();
        assert_eq!(schema["properties"]["paths"]["maxItems"], 8);
        for n in 2..=8 {
            let paths = (0..n).map(|i| format!("file{i}")).collect::<Vec<_>>();
            let request = ToolCall {
                id: "inspect".into(),
                name: "read_files".into(),
                arguments: json!({"paths": paths}).to_string(),
            };
            for mode in [
                DiscoveryMode::Standard,
                DiscoveryMode::BatchWriter,
                DiscoveryMode::BatchDraft,
            ] {
                let calls = ReadFiles(mode).expand(&request).unwrap();
                assert_eq!(calls.len(), n);
                let mut total = 0;
                for (i, (call, path)) in calls.iter().zip(&paths).enumerate() {
                    let args: Value = serde_json::from_str(&call.arguments).unwrap();
                    assert_eq!(call.name, "read_region");
                    assert_eq!(args["path"], path.as_str());
                    assert_eq!(args["start_line"], 1);
                    let lines = match (mode, n, i) {
                        (_, 2..=4, _) => 100,
                        (DiscoveryMode::BatchDraft | DiscoveryMode::BatchWriter, 5, 0) => 200,
                        (DiscoveryMode::BatchDraft | DiscoveryMode::BatchWriter, 6, 0) => 150,
                        (DiscoveryMode::BatchDraft | DiscoveryMode::BatchWriter, 7, 0) => 100,
                        _ => 50,
                    };
                    assert_eq!(args["end_line"], lines);
                    total += lines;
                }
                assert!(total <= 400);
            }
        }
    }

    #[test]
    fn read_files_describes_the_primary_preview_for_both_batch_roles() {
        let detail = "first path gets 200, 150 or 100 lines in groups of 5, 6 or 7";
        for mode in [DiscoveryMode::BatchDraft, DiscoveryMode::BatchWriter] {
            assert!(ReadFiles(mode).description().contains(detail), "{mode:?}");
        }
        assert!(
            !ReadFiles(DiscoveryMode::Standard)
                .description()
                .contains(detail)
        );
    }

    #[test]
    fn read_files_wide_preserves_the_path_byte_budget() {
        let selection = |width: usize, len: usize| {
            let names = (0..width)
                .map(|i| format!("{i}{}", "é".repeat(len)))
                .collect::<Vec<_>>();
            paths(json!({"paths":names}))
        };
        assert!(selection(4, 255).is_ok());
        assert!(selection(8, 127).is_ok());
        assert!(selection(8, 128).is_err());
    }

    #[test]
    fn read_files_rejects_an_invalid_selection_in_full() {
        for args in [
            json!({"paths":[]}),
            json!({"paths":["one"]}),
            json!({"paths":["a","b","c","d","e","f","g","h","i"]}),
            json!({"paths":["a","b","c","d","./a"]}),
            json!({"paths":["a","b","c","d","../other"]}),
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
