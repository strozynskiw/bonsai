//! Multi-file patch tool speaking the `apply_patch` (V4A) format that
//! GPT-family models were trained on in Codex. One call can create, update,
//! move, and delete several files — the fastest way to land a greenfield
//! burst or a cross-file change in a single model round-trip (a Codex run of
//! the same task used ONE 30KB patch where bonsai spent 19 separate
//! mutations).
//!
//! The patch is parsed and applied in memory first; nothing touches disk
//! until every operation has validated and every hunk has matched, so a
//! failing hunk can never leave the tree half-patched.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use strsim::normalized_levenshtein;

use crate::diff::{FileDiff, build_deleted_file_diff, build_file_diff};
use crate::storage::WorkspaceLockGuard;
use crate::tool::edit_recovery;
use crate::tool::file_mutation::{
    FileMutationAction, FileMutationContext, FileMutationGuard, FileWriteRequest, ParentDirs,
    PreflightedFileWrite, ResolvedMutationPath, WriteContentContext, WritePrecondition,
    file_mutation_tool_ctors, reject_replayed_elision_marker, remove_created_file,
    restore_file_content,
};
use crate::tool::notebook::{EditableText, stored_file, whole_file_diff};
use crate::tool::schema::{object, parse_args, string_property};
use crate::tool::{
    ActionEffect, ActionPlan, ActionPolicy, MutationTarget, ReadTracker, Tool,
    ToolExecutionContext, ToolOutput, WorkspaceLockContext,
};
use crate::yolo::YoloMode;

#[derive(Deserialize)]
struct ApplyPatchArgs {
    #[serde(alias = "patch")]
    input: String,
}

pub struct ApplyPatchTool {
    ctx: FileMutationContext,
}

file_mutation_tool_ctors!(ApplyPatchTool);

// ---------------------------------------------------------------------------
// Patch model + parser
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum PatchOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
}

impl PatchOp {
    fn path(&self) -> &str {
        match self {
            Self::Add { path, .. } | Self::Delete { path } | Self::Update { path, .. } => path,
        }
    }

    /// The path this op ends up writing (post-move destination for a move; the
    /// target for add/update). `None` for a delete — a removed file has no
    /// post-state to diagnose.
    fn written_path(&self) -> Option<&str> {
        match self {
            Self::Add { path, .. } => Some(path),
            Self::Update {
                path,
                move_to: None,
                ..
            } => Some(path),
            Self::Update {
                move_to: Some(dest),
                ..
            } => Some(dest),
            Self::Delete { .. } => None,
        }
    }
}

/// The files a patch will end up writing, given its raw tool arguments (the
/// `input`/`patch` string, or a bare string). Used by the run loop to scope
/// LSP diagnostics to the files an `apply_patch` call actually touched — the
/// analogue of the single `path` arg the write/edit tools expose. A malformed
/// patch yields an empty list; diagnostics are best-effort.
pub(crate) fn patched_paths_from_arguments(arguments: &str) -> Vec<String> {
    parsed_patch_operations_from_arguments(arguments)
        .map(|ops| {
            ops.iter()
                .filter_map(|op| op.written_path().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Every path whose contents or directory entry a patch may change. Unlike
/// [`patched_paths_from_arguments`], this includes deletions and both sides of
/// a move so steering coverage is resolved before any mutation.
pub(crate) fn patch_target_paths_from_arguments(arguments: &str) -> Vec<String> {
    serde_json::from_str(arguments).map_or_else(|_| Vec::new(), |args| patch_target_paths(&args))
}

/// All changed paths in the final, already parsed tool arguments.
pub(crate) fn patch_target_paths(args: &serde_json::Value) -> Vec<String> {
    parsed_patch_operations(args)
        .map(|ops| {
            let mut paths = Vec::new();
            for operation in ops {
                match operation {
                    PatchOp::Add { path, .. } | PatchOp::Delete { path } => paths.push(path),
                    PatchOp::Update { path, move_to, .. } => {
                        paths.push(path);
                        if let Some(destination) = move_to {
                            paths.push(destination);
                        }
                    }
                }
            }
            paths
        })
        .unwrap_or_default()
}

fn parsed_patch_operations_from_arguments(arguments: &str) -> Option<Vec<PatchOp>> {
    parsed_patch_operations(&serde_json::from_str(arguments).ok()?)
}

fn parsed_patch_operations(value: &serde_json::Value) -> Option<Vec<PatchOp>> {
    let input = value
        .as_str()
        .or_else(|| value.get("input").or_else(|| value.get("patch"))?.as_str())?;
    parse_patch(input).ok()
}

#[derive(Debug, PartialEq, Default)]
struct Hunk {
    /// Optional `@@ <text>` locator naming a line near the hunk (e.g. a fn
    /// signature). A hint for placement, not a hard requirement.
    locator: Option<String>,
    /// An explicit EOF marker anchors the old block to the file's tail.
    at_eof: bool,
    /// A later Update section starts its own forward search.
    restart_search: bool,
    lines: Vec<HunkLine>,
}

#[derive(Debug, PartialEq)]
enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

const BEGIN_MARKER: &str = "*** Begin Patch";
const END_MARKER: &str = "*** End Patch";
const EOF_MARKER: &str = "*** End of File";
const ADD_DIRECTIVE: &str = "*** Add File: ";
const UPDATE_DIRECTIVE: &str = "*** Update File: ";
const DELETE_DIRECTIVE: &str = "*** Delete File: ";
const MOVE_DIRECTIVE: &str = "*** Move to: ";

fn parse_patch(input: &str) -> Result<Vec<PatchOp>> {
    let mut lines = input.lines().peekable();
    // The envelope is expected but tolerated when missing — a model that
    // sends only the directives should still succeed.
    if lines.peek().map(|l| l.trim()) == Some(BEGIN_MARKER) {
        lines.next();
    }

    let mut ops: Vec<PatchOp> = Vec::new();
    while let Some(&line) = lines.peek() {
        let trimmed = line.trim_end();
        if trimmed.trim() == END_MARKER || trimmed.trim().is_empty() && ops.is_empty() {
            lines.next();
            continue;
        }
        if let Some(path) = trimmed.strip_prefix(ADD_DIRECTIVE) {
            lines.next();
            let content = parse_added_content(&mut lines, path)?;
            ops.push(PatchOp::Add {
                path: path.trim().to_string(),
                content,
            });
        } else if let Some(path) = trimmed.strip_prefix(DELETE_DIRECTIVE) {
            lines.next();
            ops.push(PatchOp::Delete {
                path: path.trim().to_string(),
            });
        } else if let Some(path) = trimmed.strip_prefix(UPDATE_DIRECTIVE) {
            lines.next();
            let mut move_to = None;
            if let Some(&next) = lines.peek()
                && let Some(dest) = next.trim_end().strip_prefix(MOVE_DIRECTIVE)
            {
                move_to = Some(dest.trim().to_string());
                lines.next();
            }
            let hunks = parse_hunks(&mut lines, path)?;
            ops.push(PatchOp::Update {
                path: path.trim().to_string(),
                move_to,
                hunks,
            });
        } else {
            anyhow::bail!(
                "apply_patch: unrecognized line outside any file section: {trimmed:?}. Expected \
                 '*** Add File: <path>', '*** Update File: <path>', '*** Delete File: <path>', \
                 or '*** End Patch'."
            );
        }
    }

    if ops.is_empty() {
        anyhow::bail!(
            "apply_patch: the patch contains no file operations. Wrap changes in '*** Begin \
             Patch' / '*** End Patch' with '*** Add File:', '*** Update File:', or '*** Delete \
             File:' sections."
        );
    }
    Ok(ops)
}

type PatchLines<'a> = std::iter::Peekable<std::str::Lines<'a>>;

/// Reads the `+`-prefixed body of an `*** Add File:` section up to the next
/// directive; the result ends in a newline unless it is empty.
fn parse_added_content(lines: &mut PatchLines<'_>, path: &str) -> Result<String> {
    let mut content_lines: Vec<&str> = Vec::new();
    while let Some(&body) = lines.peek() {
        if body.trim_end().starts_with("*** ") {
            break;
        }
        lines.next();
        if let Some(rest) = body.strip_prefix('+') {
            content_lines.push(rest);
        } else if body.is_empty() {
            // Tolerate a bare empty line where `+` was dropped.
            content_lines.push("");
        } else {
            anyhow::bail!(
                "apply_patch: line inside '*** Add File: {path}' must start with '+' \
                 (got: {body:?}). Every content line of an added file carries a '+' prefix."
            );
        }
    }
    let mut content = content_lines.join("\n");
    if !content_lines.is_empty() {
        content.push('\n');
    }
    Ok(content)
}

/// Reads the `@@` hunks of an `*** Update File:` section up to the next
/// directive. A section without any hunk is an error.
fn parse_hunks(lines: &mut PatchLines<'_>, path: &str) -> Result<Vec<Hunk>> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut current = Hunk::default();
    while let Some(&body) = lines.peek() {
        let body_trimmed = body.trim_end();
        if body_trimmed == EOF_MARKER {
            current.at_eof = true;
            lines.next();
            continue;
        }
        if body_trimmed.starts_with("*** ") {
            break;
        }
        lines.next();
        if let Some(locator) = body_trimmed.strip_prefix("@@") {
            if !current.lines.is_empty() {
                hunks.push(std::mem::take(&mut current));
            }
            let locator = locator.trim();
            current.locator = (!locator.is_empty()).then(|| locator.to_string());
        } else if let Some(rest) = body.strip_prefix('+') {
            current.lines.push(HunkLine::Add(rest.to_string()));
        } else if let Some(rest) = body.strip_prefix('-') {
            current.lines.push(HunkLine::Remove(rest.to_string()));
        } else if let Some(rest) = body.strip_prefix(' ') {
            current.lines.push(HunkLine::Context(rest.to_string()));
        } else {
            // Tolerate a context line whose leading space was dropped
            // (common in replayed/reformatted patches).
            current.lines.push(HunkLine::Context(body.to_string()));
        }
    }
    if !current.lines.is_empty() {
        hunks.push(current);
    }
    if hunks.is_empty() {
        anyhow::bail!(
            "apply_patch: '*** Update File: {path}' has no hunks. Provide @@ hunks with \
             context (' '), removed ('-'), and added ('+') lines, or use '*** Add File:' \
             for a new file."
        );
    }
    Ok(hunks)
}

// ---------------------------------------------------------------------------
// Hunk application
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HunkMatchKind {
    Exact,
    TrailingWhitespace,
    Indentation,
    FuzzyEdit(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HunkMatch {
    start: usize,
    kind: HunkMatchKind,
}

#[derive(Debug, PartialEq, Eq)]
struct AppliedHunks {
    content: String,
    relaxed_matches: Vec<String>,
}

fn apply_hunks(
    original: &str,
    hunks: &[Hunk],
    path: &str,
    allow_fuzzy_edit_fallback: bool,
) -> Result<AppliedHunks> {
    let had_trailing_newline = original.ends_with('\n') || original.is_empty();
    let newline = match original.split_once('\n') {
        Some((first, _)) if first.ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let mut lines: Vec<String> = original.lines().map(str::to_string).collect();
    let mut cursor = 0usize;
    let mut relaxed_matches = Vec::new();

    for (hunk_index, hunk) in hunks.iter().enumerate() {
        if hunk.restart_search {
            cursor = 0;
        }
        if let Some(locator) = &hunk.locator
            && let Some(pos) = lines[cursor..]
                .iter()
                .position(|l| l.trim() == locator.trim())
        {
            cursor += pos;
        }

        let old: Vec<&str> = hunk
            .lines
            .iter()
            .filter_map(|l| match l {
                HunkLine::Context(s) | HunkLine::Remove(s) => Some(s.as_str()),
                HunkLine::Add(_) => None,
            })
            .collect();
        if old.is_empty() {
            // Pure addition with no anchor: append at end of file.
            lines.extend(hunk_new_lines(hunk));
            cursor = lines.len();
            continue;
        }

        if hunk.at_eof {
            cursor = cursor.max(lines.len().saturating_sub(old.len()));
        }
        let matched = find_block(
            &lines,
            cursor,
            &old,
            allow_fuzzy_edit_fallback && hunks.len() == 1,
        )
        .ok_or_else(|| {
            hunk_mismatch_error(&lines, cursor, &old, path, hunk_index.saturating_add(1))
        })?;
        let actual = &lines[matched.start..matched.start + old.len()];
        let new = match matched.kind {
            HunkMatchKind::Exact => hunk_new_lines(hunk),
            HunkMatchKind::TrailingWhitespace
            | HunkMatchKind::Indentation
            | HunkMatchKind::FuzzyEdit(_) => relaxed_hunk_new_lines(hunk, actual, matched.kind),
        };
        if let Some(note) = relaxed_match_note(&matched, hunk_index, old.len()) {
            relaxed_matches.push(note);
        }
        cursor = matched.start + new.len();
        lines.splice(matched.start..matched.start + old.len(), new);
    }

    let mut result = lines.join(newline);
    if had_trailing_newline && !lines.is_empty() {
        result.push_str(newline);
    }
    Ok(AppliedHunks {
        content: result,
        relaxed_matches,
    })
}
fn relaxed_match_note(matched: &HunkMatch, hunk_index: usize, length: usize) -> Option<String> {
    let note = match matched.kind {
        HunkMatchKind::TrailingWhitespace => format!(
            "hunk {} matched modulo trailing whitespace at lines {}-{}",
            hunk_index.saturating_add(1),
            matched.start.saturating_add(1),
            matched.start.saturating_add(length)
        ),
        HunkMatchKind::Indentation => format!(
            "hunk {} matched modulo indentation at lines {}-{}",
            hunk_index.saturating_add(1),
            matched.start.saturating_add(1),
            matched.start.saturating_add(length)
        ),
        HunkMatchKind::FuzzyEdit(similarity) => {
            format!(
                "hunk {} used edit-style fuzzy fallback at lines {}-{} ({similarity}% similar)",
                hunk_index.saturating_add(1),
                matched.start.saturating_add(1),
                matched.start.saturating_add(length)
            )
        }
        HunkMatchKind::Exact => return None,
    };
    Some(note)
}

fn merge_patch_sections(ops: Vec<PatchOp>) -> Result<Vec<PatchOp>> {
    let mut merged = Vec::<PatchOp>::new();
    for op in ops {
        let Some(existing) = merged
            .iter_mut()
            .find(|existing| existing.path() == op.path())
        else {
            merged.push(op);
            continue;
        };
        let path = op.path().to_string();
        match (existing, op) {
            (
                PatchOp::Update { move_to, hunks, .. },
                PatchOp::Update {
                    move_to: moved,
                    hunks: mut next,
                    ..
                },
            ) => {
                if let Some(destination) = moved {
                    anyhow::ensure!(
                        move_to
                            .as_ref()
                            .is_none_or(|current| *current == destination),
                        "apply_patch: '{path}' has conflicting move destinations."
                    );
                    *move_to = Some(destination);
                }
                if let Some(first) = next.first_mut() {
                    first.restart_search = true;
                }
                hunks.append(&mut next);
            }
            (
                PatchOp::Add { content, .. },
                PatchOp::Update {
                    move_to: None,
                    hunks,
                    ..
                },
            ) => {
                *content = apply_hunks(content, &hunks, &path, false)?.content;
            }
            _ => anyhow::bail!(
                "apply_patch: '{path}' appears in more than one section with incompatible operations."
            ),
        }
    }
    Ok(merged)
}

fn hunk_new_lines(hunk: &Hunk) -> Vec<String> {
    hunk.lines
        .iter()
        .filter_map(|line| match line {
            HunkLine::Context(text) | HunkLine::Add(text) => Some(text.clone()),
            HunkLine::Remove(_) => None,
        })
        .collect()
}

/// Preserve the file's real context bytes when a relaxed match fires. Added
/// lines inherit an indentation mapping only when the hunk's old lines prove a
/// unique expected-prefix -> actual-prefix relationship.
fn relaxed_hunk_new_lines(hunk: &Hunk, actual: &[String], kind: HunkMatchKind) -> Vec<String> {
    let indentation = if kind == HunkMatchKind::Indentation {
        indentation_mappings(hunk, actual)
    } else {
        Vec::new()
    };
    let mut old_index = 0usize;
    let mut new = Vec::new();
    for line in &hunk.lines {
        match line {
            HunkLine::Context(_) => {
                if let Some(actual_line) = actual.get(old_index) {
                    new.push(actual_line.clone());
                }
                old_index = old_index.saturating_add(1);
            }
            HunkLine::Remove(_) => {
                old_index = old_index.saturating_add(1);
            }
            HunkLine::Add(text) => {
                let expected = leading_whitespace(text);
                let adjusted = indentation
                    .iter()
                    .find(|(from, _to)| *from == expected)
                    .map_or_else(
                        || text.clone(),
                        |(_from, to)| format!("{to}{}", &text[expected.len()..]),
                    );
                new.push(adjusted);
            }
        }
    }
    new
}

fn indentation_mappings<'hunk, 'actual>(
    hunk: &'hunk Hunk,
    actual: &'actual [String],
) -> Vec<(&'hunk str, &'actual str)> {
    let mut mappings = Vec::new();
    let mut ambiguous = Vec::new();
    for (expected, actual) in hunk
        .lines
        .iter()
        .filter_map(|line| match line {
            HunkLine::Context(text) | HunkLine::Remove(text) => Some(text.as_str()),
            HunkLine::Add(_) => None,
        })
        .zip(actual)
    {
        if expected.trim().is_empty() || actual.trim().is_empty() {
            continue;
        }
        let mapping = (leading_whitespace(expected), leading_whitespace(actual));
        if ambiguous.contains(&mapping.0) || mappings.contains(&mapping) {
            continue;
        }
        if let Some(index) = mappings
            .iter()
            .position(|(from, to)| *from == mapping.0 && *to != mapping.1)
        {
            mappings.remove(index);
            ambiguous.push(mapping.0);
        } else {
            mappings.push(mapping);
        }
    }
    mappings
}

fn leading_whitespace(text: &str) -> &str {
    let first_non_whitespace = text
        .char_indices()
        .find_map(|(index, ch)| (!ch.is_whitespace()).then_some(index))
        .unwrap_or(text.len());
    &text[..first_non_whitespace]
}

/// First position at or after `from` where `block` matches `lines`. Exact
/// matching wins, then trailing-whitespace drift, then a unique
/// indentation-only match. The uniqueness requirement is the edit tool's
/// conservative fallback rule: never auto-apply an ambiguous fuzzy guess.
fn find_block(
    lines: &[String],
    from: usize,
    block: &[&str],
    allow_fuzzy_edit_fallback: bool,
) -> Option<HunkMatch> {
    if let Some(start) = window_position(lines, from, block, |a, b| a == b)
        .first()
        .copied()
    {
        return Some(HunkMatch {
            start,
            kind: HunkMatchKind::Exact,
        });
    }
    if let Some(start) = window_position(lines, from, block, |a, b| a.trim_end() == b.trim_end())
        .first()
        .copied()
    {
        return Some(HunkMatch {
            start,
            kind: HunkMatchKind::TrailingWhitespace,
        });
    }
    let indentation = window_position(lines, from, block, |a, b| a.trim() == b.trim());
    if let [start] = indentation.as_slice() {
        return Some(HunkMatch {
            start: *start,
            kind: HunkMatchKind::Indentation,
        });
    }
    if !allow_fuzzy_edit_fallback || lines.len() < block.len() {
        return None;
    }
    let expected = block.join("\n");
    let mut candidates = (from..=lines.len() - block.len())
        .map(|start| {
            let actual = lines[start..start + block.len()].join("\n");
            (start, normalized_levenshtein(&actual, &expected))
        })
        .filter(|(_, score)| *score >= 0.85)
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| right.1.total_cmp(&left.1));
    let (start, score) = *candidates.first()?;
    if candidates
        .get(1)
        .is_some_and(|(_, runner_up)| score - runner_up < 0.05)
    {
        return None;
    }
    Some(HunkMatch {
        start,
        kind: HunkMatchKind::FuzzyEdit((score * 100.0).round() as u8),
    })
}

fn window_position(
    lines: &[String],
    from: usize,
    block: &[&str],
    eq: impl Fn(&str, &str) -> bool,
) -> Vec<usize> {
    if block.is_empty() || lines.len() < block.len() {
        return Vec::new();
    }
    (from..=lines.len() - block.len())
        .filter(|&start| (0..block.len()).all(|i| eq(&lines[start + i], block[i])))
        .collect()
}

fn hunk_mismatch_error(
    lines: &[String],
    expected_start: usize,
    old: &[&str],
    path: &str,
    hunk_number: usize,
) -> anyhow::Error {
    const MAX_ACTUAL_LINES: usize = 12;
    let start = expected_start.min(lines.len());
    let end = start
        .saturating_add(old.len().max(1))
        .min(lines.len())
        .min(start.saturating_add(MAX_ACTUAL_LINES));
    let actual = if start == end {
        "(expected range is past EOF)".to_string()
    } else {
        lines[start..end]
            .iter()
            .enumerate()
            .map(|(offset, line)| format!("{:>5}: {line}", start + offset + 1))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let current = lines.join("\n");
    let expected = old.join("\n");
    let nearest = edit_recovery::nearest_match_hint(&current, &expected)
        .map(|hint| format!("\n{hint}"))
        .unwrap_or_default();
    anyhow::anyhow!(
        "apply_patch: hunk {hunk_number} for '{path}' does not match the file. First expected \
         line: {:?}.\nActual file content near the expected range:\n{actual}{nearest}\nRe-read the \
         indicated range and resend the hunk, or use the edit tool with the exact on-disk text.",
        old.first().copied().unwrap_or_default()
    )
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// A fully validated disk action, produced before anything is written.
enum Planned {
    Write {
        resolved: ResolvedMutationPath,
        args_path: String,
        content: String,
        old_content: Option<String>,
        parent_dirs: ParentDirs,
        label: char,
        diff: FileDiff,
    },
    Remove {
        canonical: PathBuf,
        project_relative_path: Option<PathBuf>,
        mutation_target: MutationTarget,
        args_path: String,
        old_content: String,
        diff: FileDiff,
    },
    /// Content already matches — nothing to do, but the op keeps its summary
    /// line and the patch still counts as multi-file for rendering.
    Unchanged,
}

/// The inverse of one committed patch action. Built only after that action
/// succeeds, then replayed in reverse if a later filesystem operation fails so
/// a multi-file patch does not leave a half-applied tree. Hooks are fully
/// preflighted before the first action and post hooks run only after commit.
enum RollbackAction {
    RemoveCreated {
        path: PathBuf,
        project_relative_path: Option<PathBuf>,
    },
    Restore {
        path: PathBuf,
        project_relative_path: Option<PathBuf>,
        content: String,
    },
}

impl Planned {
    fn mutation_target(&self) -> Option<&MutationTarget> {
        match self {
            Self::Write { resolved, .. } => Some(&resolved.mutation_target),
            Self::Remove {
                mutation_target, ..
            } => Some(mutation_target),
            Self::Unchanged => None,
        }
    }

    fn hook_evidence(&self) -> Option<(&str, &FileDiff)> {
        match self {
            Self::Write {
                args_path, diff, ..
            }
            | Self::Remove {
                args_path, diff, ..
            } => Some((args_path, diff)),
            Self::Unchanged => None,
        }
    }
}

/// Commit one preflighted action and, once it succeeds, record its inverse
/// so a later failure can roll the whole patch back.
async fn commit_planned_action(
    write_guard: &FileMutationGuard<'_>,
    action: &Planned,
    preflighted: &PreflightedFileWrite<'_>,
    workspace_lock: Option<&WorkspaceLockGuard>,
    rollbacks: &mut Vec<RollbackAction>,
) -> Result<()> {
    match action {
        Planned::Write {
            resolved,
            content,
            old_content,
            parent_dirs,
            label,
            ..
        } => {
            let preexisting = resolved.canonical_path.is_some();
            let request = FileWriteRequest::new(
                &resolved.path,
                content,
                if resolved.canonical_path.is_some() {
                    WritePrecondition::Exact(old_content.as_deref().unwrap_or_default())
                } else {
                    WritePrecondition::Absent
                },
                if *label == 'A' {
                    WriteContentContext::CreateFile
                } else {
                    WriteContentContext::TargetedEdit
                },
                *parent_dirs,
            )
            .with_workspace_lock(workspace_lock)
            .with_project_relative_path(resolved.project_relative_path.as_deref())
            .with_read_tracking_path(resolved.canonical_path.as_deref());
            let write = write_guard.commit_write_content(preflighted, request).await;
            if write.is_ok() && preexisting {
                if let Some(old_content) = old_content {
                    rollbacks.push(RollbackAction::Restore {
                        path: resolved.path.clone(),
                        project_relative_path: resolved.project_relative_path.clone(),
                        content: old_content.clone(),
                    });
                }
            } else if write.is_ok() {
                rollbacks.push(RollbackAction::RemoveCreated {
                    path: resolved.path.clone(),
                    project_relative_path: resolved.project_relative_path.clone(),
                });
            }
            write
        }
        Planned::Remove {
            canonical,
            project_relative_path,
            old_content,
            ..
        } => {
            let delete = write_guard
                .commit_delete_file(
                    preflighted,
                    workspace_lock,
                    canonical,
                    project_relative_path.as_deref(),
                    WritePrecondition::Exact(old_content),
                )
                .await;
            if delete.is_ok() {
                rollbacks.push(RollbackAction::Restore {
                    path: canonical.clone(),
                    project_relative_path: project_relative_path.clone(),
                    content: old_content.clone(),
                });
            }
            delete
        }
        Planned::Unchanged => Ok(()),
    }
}

/// The model-facing result: a diff card with per-file summary lines when any
/// file changed, else just the summary.
fn patch_output(structured_diff: Option<FileDiff>, summary_lines: &[String]) -> ToolOutput {
    if let Some(diff) = structured_diff {
        let stats = diff.stats();
        let heading = if diff.file_count() == 1 {
            format!("Patch applied: {}", diff.path)
        } else {
            "Success. Applied the patch:".to_string()
        };
        return ToolOutput::Edit {
            summary: format!(
                "{heading}\n{}\nFiles changed: {}\nLines added: {}, Lines removed: {}",
                summary_lines.join("\n"),
                diff.file_count(),
                stats.added,
                stats.removed,
            ),
            diff,
        };
    }
    ToolOutput::Text(format!(
        "Success. Applied the patch:\n{}",
        summary_lines.join("\n")
    ))
}

async fn rollback(project_root: &Path, actions: &mut Vec<RollbackAction>) {
    while let Some(action) = actions.pop() {
        let result = match action {
            RollbackAction::RemoveCreated {
                path,
                project_relative_path,
            } => remove_created_file(project_root, &path, project_relative_path.as_deref())
                .await
                .with_context(|| format!("failed to remove rolled-back file {}", path.display())),
            RollbackAction::Restore {
                path,
                project_relative_path,
                content,
            } => restore_file_content(
                project_root,
                &path,
                project_relative_path.as_deref(),
                &content,
            )
            .await
            .with_context(|| format!("failed to restore {} during rollback", path.display())),
        };
        if let Err(error) = result {
            tracing::error!(%error, "apply_patch rollback step failed");
        }
    }
}

fn patch_operations(args: serde_json::Value) -> Result<Vec<PatchOp>> {
    // Some models send the patch as a bare string argument.
    let args = if args.is_string() {
        serde_json::json!({ "input": args })
    } else {
        args
    };
    let args: ApplyPatchArgs = parse_args("apply_patch", args)?;
    merge_patch_sections(parse_patch(&args.input)?)
}
fn patch_authorization(planned: &[Planned]) -> Option<ActionPlan> {
    let effects = planned_effects(planned);
    planned
        .iter()
        .any(|action| action.mutation_target().is_some())
        .then(|| {
            ActionPlan::file_mutation(
                "apply_patch",
                planned.iter().filter_map(Planned::mutation_target),
                effects,
            )
        })
}
fn patch_diff(planned: &[Planned]) -> Option<FileDiff> {
    FileDiff::from_files(
        planned
            .iter()
            .filter_map(|action| action.hook_evidence().map(|(_, diff)| diff.clone()))
            .collect(),
    )
}
impl ApplyPatchTool {
    /// Phase 1: validate every operation and build the full set of disk
    /// actions in memory. No writes happen until all operations succeed.
    async fn plan_patch(
        &self,
        ops: &[PatchOp],
        allow_fuzzy_edit_fallback: bool,
    ) -> Result<PatchPlan> {
        let mut plan = PatchPlan::default();
        for op in ops {
            match op {
                PatchOp::Add { path, content } => self.plan_add(&mut plan, path, content).await?,
                PatchOp::Delete { path } => self.plan_delete(&mut plan, path).await?,
                PatchOp::Update {
                    path,
                    move_to,
                    hunks,
                } => {
                    self.plan_update(
                        &mut plan,
                        path,
                        move_to.as_ref(),
                        hunks,
                        allow_fuzzy_edit_fallback,
                    )
                    .await?
                }
            }
        }
        Ok(plan)
    }

    /// Create a file, or note that it already holds exactly this content.
    async fn plan_add(&self, plan: &mut PatchPlan, path: &String, content: &String) -> Result<()> {
        reject_replayed_elision_marker(content, path)?;
        let guard = self.ctx.guard(FileMutationAction::Write);
        let resolved = guard.resolve_path(path)?;
        if let Some(canonical) = resolved.canonical_path.as_deref() {
            guard.ensure_regular_file(canonical, path)?;
            let existing = tokio::fs::read(canonical).await?;
            if existing == content.as_bytes() {
                plan.actions.push(Planned::Unchanged);
                plan.summary
                    .push(format!("= {path} (already contained this content)"));
                return Ok(());
            }
            anyhow::bail!(
                "apply_patch: '{path}' already exists with different content (BLAKE3: {}). \
                 Read the file, then fill in the exact old and new lines in this patch:\n\
                 *** Begin Patch\n*** Update File: {path}\n@@\n\
                 -<existing line from read>\n+<replacement line>\n*** End Patch",
                crate::tool::digest_content(&existing).to_hex()
            );
        }
        let added = content.lines().count();
        plan.summary.push(format!("A {path} (+{added})"));
        let content = stored_file(&resolved.path, None, content)?.into_owned();
        let diff = whole_file_diff(&resolved.path, path, None, &content);
        plan.actions.push(Planned::Write {
            resolved,
            args_path: path.clone(),
            content,
            old_content: None,
            parent_dirs: ParentDirs::Create,
            label: 'A',
            diff,
        });
        Ok(())
    }

    /// Delete a file the model has read.
    async fn plan_delete(&self, plan: &mut PatchPlan, path: &String) -> Result<()> {
        // A delete has no old-text hunk to match, so require the same complete,
        // current baseline as a whole-file overwrite.
        let guard = self.ctx.guard(FileMutationAction::Write);
        let resolved = guard.resolve_path(path)?;
        let Some(canonical) = resolved.canonical_path else {
            anyhow::bail!("apply_patch: cannot delete '{path}': file not found.");
        };
        let old_content = guard.read_existing_content(&canonical, path).await?;
        plan.summary.push(format!("D {path}"));
        let shown = EditableText::new(&canonical, &old_content);
        let diff = build_deleted_file_diff(path.clone(), shown.text());
        plan.actions.push(Planned::Remove {
            canonical,
            project_relative_path: resolved.project_relative_path,
            mutation_target: resolved.mutation_target,
            args_path: path.clone(),
            old_content,
            diff,
        });
        Ok(())
    }

    /// Apply hunks to a read file, optionally moving it to a new path.
    async fn plan_update(
        &self,
        plan: &mut PatchPlan,
        path: &String,
        move_to: Option<&String>,
        hunks: &[Hunk],
        allow_fuzzy_edit_fallback: bool,
    ) -> Result<()> {
        let guard = self.ctx.guard(FileMutationAction::Edit);
        let resolved = guard.resolve_path(path)?;
        let Some(canonical) = resolved.canonical_path.clone() else {
            anyhow::bail!(
                "apply_patch: cannot update '{path}': file not found. Use '*** Add \
                 File: {path}' to create it."
            );
        };
        let old_content = guard.read_existing_content(&canonical, path).await?;
        let editable = EditableText::new(&canonical, &old_content);
        let old_text = editable.text().to_string();
        let applied = apply_hunks(&old_text, hunks, path, allow_fuzzy_edit_fallback)?;
        // A notebook is patched and shown as cells, and stored as JSON.
        let new_text = applied.content;
        let new_content = editable.stored(&new_text)?;
        reject_replayed_elision_marker(&new_content, path)?;
        if !applied.relaxed_matches.is_empty() {
            plan.summary
                .push(format!("~ {path} ({})", applied.relaxed_matches.join("; ")));
        }

        if let Some(dest) = move_to {
            let write_guard = self.ctx.guard(FileMutationAction::Write);
            let dest_resolved = write_guard.resolve_path(dest)?;
            if dest_resolved.canonical_path.is_some() {
                anyhow::bail!(
                    "apply_patch: cannot move '{path}' to '{dest}': the destination \
                     already exists."
                );
            }
            plan.summary.push(format!("M {path} -> {dest}"));
            let destination_diff = build_file_diff(dest.clone(), None, &new_text);
            let source_diff = build_deleted_file_diff(path.clone(), &old_text);
            plan.actions.push(Planned::Write {
                resolved: dest_resolved,
                args_path: dest.clone(),
                content: new_content,
                old_content: Some(old_content.clone()),
                parent_dirs: ParentDirs::Create,
                label: 'M',
                diff: destination_diff,
            });
            plan.actions.push(Planned::Remove {
                canonical,
                project_relative_path: resolved.project_relative_path,
                mutation_target: resolved.mutation_target,
                args_path: path.clone(),
                old_content,
                diff: source_diff,
            });
        } else if new_content == old_content {
            plan.actions.push(Planned::Unchanged);
            plan.summary
                .push(format!("= {path} (already contained this content)"));
        } else {
            let (added, removed) = Self::change_counts(hunks);
            plan.summary.push(format!("M {path} (+{added} -{removed})"));
            plan.summary.extend(editable.note(&new_text));
            let diff = build_file_diff(path.clone(), Some(&old_text), &new_text);
            plan.actions.push(Planned::Write {
                resolved,
                args_path: path.clone(),
                content: new_content,
                old_content: Some(old_content),
                parent_dirs: ParentDirs::Keep,
                label: 'M',
                diff,
            });
        }
        Ok(())
    }
    fn change_counts(hunks: &[Hunk]) -> (usize, usize) {
        let (mut added, mut removed) = (0, 0);
        for line in hunks.iter().flat_map(|h| &h.lines) {
            match line {
                HunkLine::Add(_) => added += 1,
                HunkLine::Remove(_) => removed += 1,
                HunkLine::Context(_) => {}
            }
        }
        (added, removed)
    }
}

/// The validated actions of a patch and the summary line each produced.
#[derive(Default)]
struct PatchPlan {
    actions: Vec<Planned>,
    summary: Vec<String>,
}

/// Truncating an existing file and deleting one are the destructive effects
/// the permission plan must name.
fn planned_effects(planned: &[Planned]) -> Vec<ActionEffect> {
    let mut planned_effects = Vec::new();
    for action in planned {
        match action {
            Planned::Write {
                content,
                old_content,
                ..
            } => {
                if old_content
                    .as_deref()
                    .is_some_and(|old| !old.is_empty() && content.is_empty())
                {
                    planned_effects.push(ActionEffect::Truncate);
                }
            }
            Planned::Remove { .. } => {
                planned_effects.push(ActionEffect::Delete);
            }
            Planned::Unchanged => {}
        }
    }
    planned_effects
}

#[async_trait]
impl Tool for ApplyPatchTool {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::SelfAuthorized
    }

    fn name(&self) -> &str {
        "apply_patch"
    }

    fn description(&self) -> &str {
        "Atomically create or change several already-understood files with a V4A patch. Use \
         '*** Begin Patch', per-file Add/Update/Delete sections with +/-/context lines, then \
         '*** End Patch'. Reserve this for new-file creation or multi-file changes whose existing \
         targets were read in the current turn. Read the full file before deletion. Use edit for a targeted single-file replacement."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        object(
            [(
                "input",
                string_property(
                    "The full patch, from '*** Begin Patch' to '*** End Patch' inclusive",
                ),
            )],
            &["input"],
        )
    }

    /// A patch touches an unknowable set of paths in one call, so it must never
    /// run alongside a read or edit of a file it is about to write. Serialize it
    /// (→ GlobalWrite in the batcher) so it always lands in its own batch.
    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        self.run(args, None).await
    }

    async fn execute_with_context(
        &self,
        args: serde_json::Value,
        context: ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.run(args, context.origin()).await
    }
}

impl ApplyPatchTool {
    async fn run(&self, args: serde_json::Value, origin: Option<&str>) -> Result<ToolOutput> {
        let ops = patch_operations(args)?;
        let allow_fuzzy_edit_fallback =
            matches!(ops.as_slice(), [PatchOp::Update { hunks, .. }] if hunks.len() == 1);

        let patch_guard = self
            .ctx
            .guard(FileMutationAction::Write)
            .with_origin(origin);
        let workspace_lock = patch_guard.acquire_write_lock().await?;

        let PatchPlan {
            actions: planned,
            summary: summary_lines,
        } = self.plan_patch(&ops, allow_fuzzy_edit_fallback).await?;

        let structured_diff = patch_diff(&planned);
        if let Some(plan) = patch_authorization(&planned) {
            patch_guard
                .authorize(&plan, structured_diff.as_ref())
                .await?;
        }
        let write_guard = self.ctx.guard(FileMutationAction::Write);
        let mut preflighted = Vec::with_capacity(planned.len());
        for (args_path, diff) in planned.iter().filter_map(Planned::hook_evidence) {
            let preflight = write_guard.preflight_file_write("apply_patch", args_path, diff);
            preflighted.push(match workspace_lock.as_ref() {
                Some(workspace_lock) => workspace_lock.run_while_held(preflight).await?,
                None => preflight.await?,
            });
        }

        // Phase 2: every mutation and every veto-capable hook validated —
        // touch the disk. Post hooks wait until the whole transaction commits.
        let mut rollbacks = Vec::new();
        let mut preflighted_iter = preflighted.iter();
        for action in &planned {
            let Some((args_path, _diff)) = action.hook_evidence() else {
                continue;
            };
            let Some(preflighted) = preflighted_iter.next() else {
                rollback(self.ctx.project_root(), &mut rollbacks).await;
                anyhow::bail!("apply_patch lost preflight evidence for {args_path}");
            };
            let result = commit_planned_action(
                &write_guard,
                action,
                preflighted,
                workspace_lock.as_deref(),
                &mut rollbacks,
            )
            .await;
            if let Err(error) = result {
                rollback(self.ctx.project_root(), &mut rollbacks).await;
                return Err(error);
            }
        }
        for evidence in &preflighted {
            let post = async {
                write_guard.post_file_write_hook(evidence).await;
                Ok(())
            };
            match workspace_lock.as_ref() {
                Some(workspace_lock) => workspace_lock.run_while_held(post).await.context(
                    "Patch committed, but PostFileWrite was cancelled after workspace lease loss",
                )?,
                None => post.await?,
            }
        }
        write_guard
            .notify_memory_changes(preflighted.iter().map(|evidence| evidence.args_path))
            .await;

        Ok(patch_output(structured_diff, &summary_lines))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::{
        Config, ConfigSource, FailureBehavior, HookAction, HookDef, HookEvent, HookMatcher,
    };
    use crate::extension::status::ExtensionRegistry;
    use crate::hooks::HookEngine;
    use crate::interaction::InteractionService;
    use crate::permissions::PermissionManager;
    use crate::tool::test_utils::TestFixture;
    use serde_json::json;

    fn tool(fixture: &TestFixture) -> ApplyPatchTool {
        ApplyPatchTool::new(fixture.project_root.clone(), fixture.read_tracker.clone())
    }

    fn balanced_tool(fixture: &TestFixture) -> ApplyPatchTool {
        let yolo_mode = YoloMode::with_level(crate::tool::ApprovalLevel::Balanced);
        let policy = ActionPolicy::new(
            PermissionManager::memory_only(),
            Arc::new(InteractionService::noninteractive()),
            yolo_mode.clone(),
        );
        ApplyPatchTool::with_hooks_and_locks(
            fixture.project_root.clone(),
            fixture.read_tracker.clone(),
            yolo_mode,
            Arc::new(HookEngine::disabled()),
            WorkspaceLockContext::disabled(fixture.project_root.clone()),
            policy,
        )
    }

    async fn mark_read(fixture: &TestFixture, path: &std::path::Path) {
        fixture
            .read_tracker
            .mark_read(&path.canonicalize().unwrap())
            .await;
    }

    #[tokio::test]
    async fn later_hook_veto_happens_before_any_patch_write_or_post_event() {
        let fixture = TestFixture::new();
        let hook = HookDef {
            name: "block-second-file".to_string(),
            event: HookEvent::PreFileWrite,
            matcher: HookMatcher::default(),
            action: HookAction::Shell {
                command: "if [ \"$BONSAI_FILE_PATH\" = \"b.txt\" ]; then \
                          if [ -e a.txt ]; then touch .observed-partial-write; fi; \
                          echo blocked >&2; exit 2; fi"
                    .to_string(),
            },
            timeout_secs: 5,
            blocking: true,
            on_failure: FailureBehavior::Block,
            capabilities: Vec::new(),
            enabled: true,
        };
        let post_hook = HookDef {
            name: "record-post-file-write".to_string(),
            event: HookEvent::PostFileWrite,
            matcher: HookMatcher::default(),
            action: HookAction::Shell {
                command: "touch .observed-post-event".to_string(),
            },
            timeout_secs: 5,
            blocking: false,
            on_failure: FailureBehavior::Warn,
            capabilities: Vec::new(),
            enabled: true,
        };
        let config = Config {
            hooks: vec![
                (hook, ConfigSource::Global),
                (post_hook, ConfigSource::Global),
            ],
            ..Config::default()
        };
        let hooks = Arc::new(
            HookEngine::build(
                &config,
                fixture.project_root.clone(),
                PermissionManager::memory_only_hooks(),
                Arc::new(InteractionService::noninteractive()),
                Arc::new(ExtensionRegistry::new()),
                None,
            )
            .await,
        );
        let tool = ApplyPatchTool::with_hooks_and_locks(
            fixture.project_root.clone(),
            fixture.read_tracker.clone(),
            YoloMode::new(),
            hooks,
            WorkspaceLockContext::disabled(fixture.project_root.clone()),
            ActionPolicy::testing(),
        );
        let patch = "*** Begin Patch\n\
                     *** Add File: a.txt\n\
                     +first\n\
                     *** Add File: b.txt\n\
                     +second\n\
                     *** End Patch";

        let error = tool
            .execute(json!({ "input": patch }))
            .await
            .expect_err("the second hook blocks the transaction");
        assert!(error.to_string().contains("blocked"), "{error:#}");
        assert!(
            !fixture.project_root.join("a.txt").exists(),
            "the first write must be rolled back"
        );
        assert!(
            !fixture.project_root.join("b.txt").exists(),
            "the blocked write never reaches disk"
        );
        assert!(
            !fixture
                .project_root
                .join(".observed-partial-write")
                .exists(),
            "all pre hooks must finish before the first disk write"
        );
        assert!(
            !fixture.project_root.join(".observed-post-event").exists(),
            "a vetoed transaction must not emit committed post events"
        );
    }

    #[tokio::test]
    async fn adds_multiple_files_in_one_patch() {
        let fixture = TestFixture::new();
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Add File: Cargo.toml\n\
                     +[package]\n\
                     +name = \"demo\"\n\
                     *** Add File: src/lib.rs\n\
                     +pub fn hello() -> &'static str {\n\
                     +    \"hi\"\n\
                     +}\n\
                     *** End Patch";
        let output = tool.execute(json!({ "input": patch })).await.unwrap();
        let text = output.rendered_summary();
        assert!(text.contains("A Cargo.toml (+2)"), "{text}");
        assert!(text.contains("A src/lib.rs (+3)"), "{text}");
        let ToolOutput::Edit { diff, .. } = &output else {
            panic!("multi-file patch should return one structured edit");
        };
        assert_eq!(diff.file_count(), 2);
        assert_eq!(
            diff.files()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["Cargo.toml", "src/lib.rs"]
        );
        let lib = std::fs::read_to_string(fixture.project_root.join("src/lib.rs")).unwrap();
        assert_eq!(lib, "pub fn hello() -> &'static str {\n    \"hi\"\n}\n");
    }

    #[tokio::test]
    async fn file_hooks_receive_exact_per_file_diffs_for_every_patch_operation() {
        let fixture = TestFixture::new();
        let updated = fixture.create_file("updated.txt", "old value\n");
        let deleted = fixture.create_file("deleted.txt", "delete me\n");
        let moved = fixture.create_file("moved.txt", "move old\n");
        for path in [&updated, &deleted, &moved] {
            mark_read(&fixture, path).await;
        }
        let capture = HookAction::Shell {
            command: "cat >> .file-hook-events.jsonl; printf '\\n' >> .file-hook-events.jsonl"
                .to_string(),
        };
        let hook = |name: &str, event: HookEvent, blocking: bool| HookDef {
            name: name.to_string(),
            event,
            matcher: HookMatcher::default(),
            action: capture.clone(),
            timeout_secs: 5,
            blocking,
            on_failure: FailureBehavior::Block,
            capabilities: Vec::new(),
            enabled: true,
        };
        let hooks = Arc::new(
            HookEngine::build(
                &Config {
                    hooks: vec![
                        (
                            hook("capture-pre", HookEvent::PreFileWrite, true),
                            ConfigSource::Global,
                        ),
                        (
                            hook("capture-post", HookEvent::PostFileWrite, false),
                            ConfigSource::Global,
                        ),
                    ],
                    ..Config::default()
                },
                fixture.project_root.clone(),
                PermissionManager::memory_only_hooks(),
                Arc::new(InteractionService::noninteractive()),
                Arc::new(ExtensionRegistry::new()),
                None,
            )
            .await,
        );
        let tool = ApplyPatchTool::with_hooks_and_locks(
            fixture.project_root.clone(),
            fixture.read_tracker.clone(),
            YoloMode::new(),
            hooks,
            WorkspaceLockContext::disabled(fixture.project_root.clone()),
            ActionPolicy::testing(),
        );
        let patch = "*** Begin Patch\n\
                     *** Add File: added.txt\n\
                     +added\n\
                     *** Update File: updated.txt\n\
                     -old value\n\
                     +new value\n\
                     *** Delete File: deleted.txt\n\
                     *** Update File: moved.txt\n\
                     *** Move to: renamed.txt\n\
                     -move old\n\
                     +move new\n\
                     *** End Patch";

        let output = tool
            .execute(json!({ "input": patch }))
            .await
            .expect("all hook preflights should allow the patch");
        let ToolOutput::Edit { diff, .. } = output else {
            panic!("patch should return structured diffs");
        };
        let events = std::fs::read_to_string(fixture.project_root.join(".file-hook-events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();

        assert_eq!(events.len(), diff.file_count() * 2, "{events:#?}");
        for file_diff in diff.files() {
            let path_events = events
                .iter()
                .filter(|event| event["file_path"] == file_diff.path)
                .collect::<Vec<_>>();
            assert_eq!(path_events.len(), 2, "{}: {path_events:#?}", file_diff.path);
            assert!(
                path_events
                    .iter()
                    .any(|event| event["event"] == "PreFileWrite")
            );
            assert!(
                path_events
                    .iter()
                    .any(|event| event["event"] == "PostFileWrite")
            );
            for event in path_events {
                assert_eq!(event["diff"], file_diff.render_for_hook(), "{event:#?}");
            }
        }

        let event_diff = |path: &str| {
            events
                .iter()
                .find(|event| event["event"] == "PreFileWrite" && event["file_path"] == path)
                .and_then(|event| event["diff"].as_str())
                .unwrap_or_default()
        };
        assert!(event_diff("added.txt").contains("--- /dev/null"));
        assert!(event_diff("updated.txt").contains("-old value"));
        assert!(event_diff("updated.txt").contains("+new value"));
        assert!(event_diff("deleted.txt").contains("+++ /dev/null"));
        assert!(event_diff("renamed.txt").contains("+move new"));
        assert!(event_diff("moved.txt").contains("-move old"));
    }

    #[tokio::test]
    async fn update_hunk_applies_with_context() {
        let fixture = TestFixture::new();
        let file = fixture.create_file("src/main.rs", "fn main() {\n    old();\n}\n");
        mark_read(&fixture, &file).await;
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: src/main.rs\n\
                     @@ fn main() {\n\
                     -    old();\n\
                     +    new();\n\
                     *** End Patch";
        let output = tool.execute(json!({ "input": patch })).await.unwrap();
        assert!(
            output.rendered_summary().contains("Patch applied"),
            "{}",
            output.rendered_summary()
        );
        assert!(
            matches!(output, ToolOutput::Edit { .. }),
            "single-file update should render a diff card"
        );
        let content = std::fs::read_to_string(file).unwrap();
        assert_eq!(content, "fn main() {\n    new();\n}\n");
    }

    #[tokio::test]
    async fn update_requires_prior_read() {
        let fixture = TestFixture::new();
        fixture.create_file("src/main.rs", "fn main() {}\n");
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: src/main.rs\n\
                     -fn main() {}\n\
                     +fn main() { run(); }\n\
                     *** End Patch";
        let err = tool
            .execute(json!({ "input": patch }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("must be read before"), "{err}");
    }

    #[tokio::test]
    async fn mismatched_hunk_leaves_all_files_untouched() {
        let fixture = TestFixture::new();
        let ok = fixture.create_file("a.txt", "alpha\n");
        mark_read(&fixture, &ok).await;
        let bad = fixture.create_file("b.txt", "content that is almost there\n");
        mark_read(&fixture, &bad).await;
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: a.txt\n\
                     -alpha\n\
                     +beta\n\
                     *** Update File: b.txt\n\
                     -content that is not there\n\
                     +replacement\n\
                     *** End Patch";
        let err = tool
            .execute(json!({ "input": patch }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not match the file"), "{err}");
        assert!(
            err.contains("Actual file content near the expected range"),
            "{err}"
        );
        assert!(err.contains("Closest match"), "{err}");
        // Atomicity: the matching first hunk must not have been written.
        assert_eq!(std::fs::read_to_string(ok).unwrap(), "alpha\n");
        assert_eq!(
            std::fs::read_to_string(bad).unwrap(),
            "content that is almost there\n"
        );
    }

    #[tokio::test]
    async fn unique_indentation_drift_uses_edit_style_fallback_and_reports_it() {
        let fixture = TestFixture::new();
        let file = fixture.create_file(
            "src/main.rs",
            "fn main() {\n        old();\n        keep();\n}\n",
        );
        mark_read(&fixture, &file).await;
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: src/main.rs\n\
                     -    old();\n\
                     +    new();\n\
                          keep();\n\
                     *** End Patch";

        let output = tool.execute(json!({ "input": patch })).await.unwrap();

        assert!(
            output
                .rendered_summary()
                .contains("matched modulo indentation"),
            "{}",
            output.rendered_summary()
        );
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "fn main() {\n        new();\n        keep();\n}\n"
        );
    }

    #[tokio::test]
    async fn single_file_patch_uses_unique_fuzzy_edit_fallback() {
        let fixture = TestFixture::new();
        let file = fixture.create_file(
            "src/lib.rs",
            "fn load() {\n    let value = service.fetch_one(&self.pool)?;\n    save(value);\n}\n",
        );
        mark_read(&fixture, &file).await;
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: src/lib.rs\n\
                     -    let value = service.fetch_one(&pool)?;\n\
                     -    save(value);\n\
                     +    let value = service.fetch_optional(&self.pool)?;\n\
                     +    save(value);\n\
                     *** End Patch";

        let output = tool.execute(json!({ "input": patch })).await.unwrap();

        assert!(
            output
                .rendered_summary()
                .contains("edit-style fuzzy fallback"),
            "{}",
            output.rendered_summary()
        );
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "fn load() {\n    let value = service.fetch_optional(&self.pool)?;\n    save(value);\n}\n"
        );
    }

    #[test]
    fn ambiguous_indentation_drift_is_not_auto_applied() {
        let lines = vec![
            "    old();".to_string(),
            "    keep();".to_string(),
            "        old();".to_string(),
            "        keep();".to_string(),
        ];
        let block = ["old();", "keep();"];

        assert_eq!(find_block(&lines, 0, &block, false), None);
    }

    #[tokio::test]
    async fn update_rejects_an_elided_body_before_other_files_are_created() {
        let fixture = TestFixture::new();
        let file = fixture.create_file("old.txt", "old\n");
        mark_read(&fixture, &file).await;
        let err = tool(&fixture).execute(json!({
            "input": "*** Add File: other\n+new\n*** Update File: old.txt\n-old\n+<omitted: 9053 bytes, 296 lines>"
        })).await.unwrap_err();
        assert!(err.to_string().contains("context-elision"), "{err}");
        assert!(!fixture.project_root.join("other").exists());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "old\n");
    }

    #[tokio::test]
    async fn delete_rejects_partial_and_stale_reads_before_writing_other_files() {
        let fixture = TestFixture::new();
        let file = fixture
            .create_file("old.txt", "old\n")
            .canonicalize()
            .unwrap();
        let tool = tool(&fixture);
        let patch = json!({"input": "*** Add File: new.txt\n+new\n*** Delete File: old.txt"});
        fixture.read_tracker.mark_read_partial(&file).await;
        let error = tool.execute(patch.clone()).await.unwrap_err();
        assert!(error.to_string().contains("only read in part"), "{error}");
        assert!(!fixture.project_root.join("new.txt").exists());
        fixture
            .read_tracker
            .mark_read_with_content(&file, b"old\n", true)
            .await;
        std::fs::write(&file, "new\n").unwrap();
        let error = tool.execute(patch).await.unwrap_err();
        assert!(error.to_string().contains("changed after"), "{error}");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "new\n");
        assert!(!fixture.project_root.join("new.txt").exists());
    }

    #[test]
    fn fuzzy_fallback_respects_the_locator() {
        let lines = [
            "return old_value();".into(),
            "fn target() {".into(),
            "}".into(),
        ];
        let old = ["return old_values();"];
        assert!(find_block(&lines, 0, &old, true).is_some());
        assert_eq!(find_block(&lines, 1, &old, true), None);
    }

    #[tokio::test]
    async fn patch_preserves_single_blank_lines_and_crlf_endings() {
        let fixture = TestFixture::new();
        let file = fixture.create_file("old.txt", "old\r\n");
        mark_read(&fixture, &file).await;
        tool(&fixture)
            .execute(json!({
                "input": "*** Add File: new.txt\n+\n*** Update File: old.txt\n-old\n+"
            }))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "\r\n");
        assert_eq!(
            std::fs::read_to_string(fixture.project_root.join("new.txt")).unwrap(),
            "\n"
        );
    }

    #[tokio::test]
    async fn delete_and_move_work_after_read() {
        let fixture = TestFixture::new();
        let gone = fixture.create_file("old.txt", "bye\n");
        mark_read(&fixture, &gone).await;
        let moved = fixture.create_file("src/util.rs", "pub fn util() {}\n");
        mark_read(&fixture, &moved).await;
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Delete File: old.txt\n\
                     *** Update File: src/util.rs\n\
                     *** Move to: src/helpers.rs\n\
                     -pub fn util() {}\n\
                     +pub fn helpers() {}\n\
                     *** End Patch";
        let output = tool.execute(json!({ "input": patch })).await.unwrap();
        let text = output.rendered_summary();
        assert!(text.contains("D old.txt"), "{text}");
        assert!(text.contains("M src/util.rs -> src/helpers.rs"), "{text}");
        assert!(!gone.exists());
        assert!(!moved.exists());
        let content = std::fs::read_to_string(fixture.project_root.join("src/helpers.rs")).unwrap();
        assert_eq!(content, "pub fn helpers() {}\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_alias_to_protected_target_requires_permission() {
        use std::os::unix::fs::symlink;

        let fixture = TestFixture::new();
        let target = fixture.create_file(".env", "TOKEN=old\n");
        mark_read(&fixture, &target).await;
        symlink(".env", fixture.project_root.join("settings.txt")).unwrap();
        let tool = balanced_tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: settings.txt\n\
                     -TOKEN=old\n\
                     +TOKEN=new\n\
                     *** End Patch";

        let error = tool
            .execute(json!({ "input": patch }))
            .await
            .expect_err("patching a protected resolved target must require permission");

        assert!(
            error.to_string().contains("Permission prompt unavailable"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(target).unwrap(), "TOKEN=old\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn move_from_protected_alias_requires_permission() {
        use std::os::unix::fs::symlink;

        let fixture = TestFixture::new();
        let target = fixture.create_file(".env", "TOKEN=old\n");
        mark_read(&fixture, &target).await;
        symlink(".env", fixture.project_root.join("settings.txt")).unwrap();
        let tool = balanced_tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: settings.txt\n\
                     *** Move to: moved.txt\n\
                     -TOKEN=old\n\
                     +TOKEN=new\n\
                     *** End Patch";

        let error = tool
            .execute(json!({ "input": patch }))
            .await
            .expect_err("moving from a protected resolved target must require permission");

        assert!(
            error.to_string().contains("Permission prompt unavailable"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(target).unwrap(), "TOKEN=old\n");
        assert!(!fixture.project_root.join("moved.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn move_into_symlinked_protected_directory_requires_permission() {
        use std::os::unix::fs::symlink;

        let fixture = TestFixture::new();
        let source = fixture.create_file("source.txt", "old\n");
        mark_read(&fixture, &source).await;
        std::fs::create_dir(fixture.project_root.join(".ssh")).unwrap();
        symlink(".ssh", fixture.project_root.join("safe-dir")).unwrap();
        let tool = balanced_tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: source.txt\n\
                     *** Move to: safe-dir/config\n\
                     -old\n\
                     +new\n\
                     *** End Patch";

        let error = tool
            .execute(json!({ "input": patch }))
            .await
            .expect_err("moving into a protected resolved target must require permission");

        assert!(
            error.to_string().contains("Permission prompt unavailable"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(source).unwrap(), "old\n");
        assert!(!fixture.project_root.join(".ssh/config").exists());
    }

    #[tokio::test]
    async fn add_of_identical_existing_file_is_a_noop_success() {
        let fixture = TestFixture::new();
        fixture.create_file("same.txt", "content\n");
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Add File: same.txt\n\
                     +content\n\
                     *** End Patch";
        let output = tool.execute(json!({ "input": patch })).await.unwrap();
        assert!(
            output
                .rendered_summary()
                .contains("already contained this content"),
            "{}",
            output.rendered_summary()
        );
    }

    #[tokio::test]
    async fn add_over_different_existing_file_is_rejected() {
        let fixture = TestFixture::new();
        fixture.create_file("taken.txt", "original\n");
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Add File: taken.txt\n\
                     +other\n\
                     *** End Patch";
        let err = tool
            .execute(json!({ "input": patch }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("already exists"), "{err}");
        assert!(
            err.contains(
                &crate::tool::digest_content(b"original\n")
                    .to_hex()
                    .to_string()
            )
        );
        assert!(err.contains("*** Update File: taken.txt\n@@"));
        assert_eq!(
            std::fs::read_to_string(fixture.project_root.join("taken.txt")).unwrap(),
            "original\n"
        );
    }

    #[tokio::test]
    async fn bare_string_args_and_missing_envelope_are_tolerated() {
        let fixture = TestFixture::new();
        let tool = tool(&fixture);
        let patch = "*** Add File: note.md\n+hello";
        let output = tool.execute(json!(patch)).await.unwrap();
        // A single-file patch takes the diff-card path, not the A/M/D summary.
        assert!(
            output.rendered_summary().contains("Patch applied: note.md"),
            "{}",
            output.rendered_summary()
        );
        assert_eq!(
            std::fs::read_to_string(fixture.project_root.join("note.md")).unwrap(),
            "hello\n"
        );
    }

    #[tokio::test]
    async fn elision_marker_as_add_content_is_rejected() {
        let fixture = TestFixture::new();
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Add File: doc.md\n\
                     +<content elided: 9187 bytes, 273 lines>\n\
                     *** End Patch";
        let err = tool
            .execute(json!({ "input": patch }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("context-elision placeholder"), "{err}");
    }

    #[tokio::test]
    async fn duplicate_paths_in_one_patch_are_rejected() {
        let fixture = TestFixture::new();
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Add File: x.txt\n\
                     +one\n\
                     *** Add File: x.txt\n\
                     +two\n\
                     *** End Patch";
        let err = tool
            .execute(json!({ "input": patch }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("more than one section"), "{err}");
    }

    #[tokio::test]
    async fn repeated_update_sections_apply_in_order_and_can_return_to_earlier_lines() {
        let fixture = TestFixture::new();
        fixture.create_file("order.txt", "before\nlater\n");
        let path = fixture
            .project_root
            .join("order.txt")
            .canonicalize()
            .unwrap();
        fixture.read_tracker.mark_read(&path).await;
        tool(&fixture)
            .execute(json!({"input":
                "*** Begin Patch\n*** Update File: order.txt\n@@\n-later\n+second\n\
                 *** Update File: order.txt\n@@\n-before\n+first\n*** End Patch"
            }))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "first\nsecond\n");
    }

    #[tokio::test]
    async fn empty_patch_is_rejected_with_guidance() {
        let fixture = TestFixture::new();
        let tool = tool(&fixture);
        let err = tool
            .execute(json!({ "input": "*** Begin Patch\n*** End Patch" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no file operations"), "{err}");
    }

    #[tokio::test]
    async fn eof_marker_and_patch_alias_are_accepted() {
        let fixture = TestFixture::new();
        let file = fixture.create_file("tail.txt", "end\r\nstart\r\nend\r\n");
        mark_read(&fixture, &file).await;
        let tool = tool(&fixture);
        let patch = "*** Begin Patch\n\
                     *** Update File: tail.txt\n\
                     @@\n\
                      end\n\
                     +appended\n\
                     *** End of File\n\
                     *** End Patch";
        tool.execute(json!({ "patch": patch })).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "end\r\nstart\r\nend\r\nappended\r\n"
        );
    }
}
