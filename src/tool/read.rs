use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
use ignore::gitignore::Gitignore;
use serde::Deserialize;
use tokio::fs;
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

use crate::tool::arg_repair::{RepairAction, RepairNote};
use crate::tool::credential_reads::CredentialGate;
use crate::tool::notebook::{MAX_NOTEBOOK_BYTES, Notebook};
use crate::tool::output::{LARGE_LINE_CHARS, truncate_line};
use crate::tool::read_evidence::digest_content;
use crate::tool::schema::{
    bounded_integer_property, closed_object, parse_args, path_property, string_property,
};
use crate::tool::{
    PathEvidence, ProjectPathResolver, ReadCoverage, ReadEvidence, ReadFolders, ReadTracker,
    ReadWindow, Tool, ToolOutput, ToolPathError, output, search,
};

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(default = "default_offset")]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
    depth: Option<usize>,
    #[serde(default)]
    recheck: bool,
}

fn default_offset() -> usize {
    1
}

fn default_limit() -> usize {
    MAX_READ_LINES
}

const MAX_TREE_DEPTH: usize = 6;
const MAX_READ_LINES: usize = 1000;
const MAX_READ_CHARS: usize = 30_000;
const ADAPTIVE_FIRST_READ_MAX_REQUEST_LINES: usize = 100;
const ADAPTIVE_FIRST_READ_MAX_FILE_LINES: usize = 300;
const ADAPTIVE_FIRST_READ_MAX_CHARS: usize = 12_000;
const READ_OUTPUT_CAP_HINT: &str = "Use a narrower offset/limit, or grep for targeted content.";

/// Cap on entries shown in a flat directory listing before truncating, so a
/// `read` on a large directory can't flood the context window.
const MAX_DIR_ENTRIES: usize = 200;

/// Cap on total nodes emitted across a directory tree walk, for the same reason.
const MAX_TREE_ENTRIES: usize = 300;

/// Upper bound on the size of a text file we will slurp into memory. Reading a
/// multi-gigabyte file would otherwise risk OOM. Files above this are paged from
/// disk one line at a time via [`ReadTool::read_large_file_window`].
const MAX_READ_BYTES: u64 = 10 * 1024 * 1024;

/// Upper bound on image bytes read from disk. [`crate::image_input::MAX_IMAGE_BYTES`]
/// is the *encoded* ceiling providers accept; a source file above it is still
/// readable because the ingest downscaler shrinks it, so this is only a memory
/// guard against slurping a multi-hundred-megabyte image.
const MAX_SOURCE_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// Map the `start_line`/`end_line` line-range convention onto `offset`/`limit`.
/// That convention is canonical on the sibling `read_region` tool and on other
/// harnesses' read tools, so models routinely import it here (observed as
/// closed-schema rejections in the tool-call log). The mapping is unambiguous —
/// `offset = start_line`, `limit = end_line - start_line + 1` — so it is
/// coerced rather than bounced. An alias only fills an *absent* canonical
/// field; when the canonical field is also present it wins and the redundant
/// alias is dropped. Conformant calls carry neither alias and pass through
/// untouched, per the validate-then-repair contract.
fn coerce_line_range_aliases(args: &mut serde_json::Value) -> Vec<RepairNote> {
    let Some(object) = args.as_object_mut() else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    let mapped = |field: &str| RepairNote {
        field: field.to_string(),
        action: RepairAction::MappedAliasField,
    };

    // The generic repair pass only walks declared schema fields, so quoted
    // numbers ("120") on these undeclared aliases are parsed here. A value
    // that isn't a line number is left in place for rejected-fields guidance.
    if let Some(start) = object.get("start_line").and_then(line_number) {
        object.remove("start_line");
        if !object.contains_key("offset") {
            object.insert("offset".to_string(), start.into());
        }
        notes.push(mapped("start_line"));
    }
    if let Some(end) = object.get("end_line").and_then(line_number) {
        object.remove("end_line");
        if !object.contains_key("limit") {
            let offset = object.get("offset").and_then(line_number).unwrap_or(1);
            // An inverted range maps to limit 0, which execute rejects with
            // its existing "limit must be greater than 0" guidance.
            let limit = end.saturating_sub(offset.saturating_sub(1));
            object.insert("limit".to_string(), limit.into());
        }
        notes.push(mapped("end_line"));
    }
    notes
}

fn line_number(value: &serde_json::Value) -> Option<u64> {
    match value {
        serde_json::Value::Number(number) => number.as_u64(),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

pub struct ReadTool {
    project_root: PathBuf,
    read_tracker: ReadTracker,
    path_evidence: Option<PathEvidence>,
    folders: ReadFolders,
    credentials: CredentialGate,
}

impl ReadTool {
    pub fn new(project_root: PathBuf, read_tracker: ReadTracker) -> Self {
        Self {
            project_root,
            read_tracker,
            path_evidence: None,
            folders: ReadFolders::default(),
            credentials: CredentialGate::default(),
        }
    }

    pub(crate) fn with_path_evidence(mut self, path_evidence: PathEvidence) -> Self {
        self.path_evidence = Some(path_evidence);
        self
    }

    pub(crate) fn with_folders(mut self, folders: ReadFolders) -> Self {
        self.folders = folders;
        self
    }

    pub(in crate::tool) fn with_credential_gate(mut self, gate: CredentialGate) -> Self {
        self.credentials = gate;
        self
    }
}

impl ReadTool {
    async fn read_text_window(
        &self,
        canonical_path: &std::path::Path,
        args: ReadArgs,
        offset: usize,
        effective_limit: usize,
    ) -> Result<ToolOutput> {
        let content = read_utf8_file(canonical_path, &args.path).await?;
        let notebook = crate::tool::notebook::is_notebook(canonical_path)
            .then(|| Notebook::parse(&content))
            .flatten();
        let shown = notebook.as_ref().map_or(content.as_str(), Notebook::text);

        let lines: Vec<&str> = shown.lines().collect();
        let total_lines = lines.len();

        let (start, end) = Self::window_bounds(&args, &lines, offset, effective_limit);
        let file_digest = digest_content(content.as_bytes());

        let RenderedWindow {
            text: result,
            line_truncated,
            char_truncated,
        } = render_line_window(&lines, start, end);
        let result = if start == end {
            empty_window_notice(&args, total_lines)
        } else {
            result
        };
        let visible_end_line = displayed_line_range(&result)
            .map(|(_start, end)| end)
            .or_else(|| (end > start).then_some(end));

        let result = match &notebook {
            Some(notebook) => result + &notebook.hint(),
            None => result,
        };

        // The model-visible display covers the whole file only when the window
        // spans every line and no output cap hid any content.
        let full = start == 0 && end == total_lines && !char_truncated && !line_truncated;
        // Reuse the digest just computed for the freshness ledger rather than
        // digesting the same bytes inside the tracker.
        if full || visible_end_line.is_some() {
            self.read_tracker
                .mark_read_with_file_digest(canonical_path, file_digest, full)
                .await;
        }

        // Stat after the read so the recorded mtime and file digest
        // describe the same bytes, and take `len` from the read buffer for the
        // same reason. Reusing the pre-read stat here paired the old file's
        // len/mtime with the new file's digest; because refresh_freshness checks
        // len first, an unchanged-since-read file could then spuriously report
        // Stale.
        let modified = fs::metadata(canonical_path)
            .await
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        let evidence = ReadEvidence::new(
            args.path,
            canonical_path.to_path_buf(),
            ReadWindow {
                requested_offset: args.offset,
                requested_limit: args.limit,
                start_line: start.saturating_add(1),
                end_line: visible_end_line,
                total_lines: Some(total_lines),
            },
            if full {
                ReadCoverage::Full
            } else {
                ReadCoverage::Partial
            },
            &result,
            crate::tool::read_evidence::ReadFileVersion {
                modified,
                len: content.len() as u64,
                file_digest_at_read: Some(file_digest),
            },
        );

        Ok(ToolOutput::Read {
            text: result,
            evidence,
        })
    }
    fn window_bounds(
        args: &ReadArgs,
        lines: &[&str],
        offset: usize,
        effective_limit: usize,
    ) -> (usize, usize) {
        let total_lines = lines.len();
        let expand_first_window = should_expand_first_window(args, lines);
        let start = if expand_first_window {
            0
        } else {
            offset.min(total_lines)
        };
        let end = if expand_first_window {
            total_lines
        } else {
            offset.saturating_add(effective_limit).min(total_lines)
        };
        (start, end)
    }
}
#[async_trait]
impl Tool for ReadTool {
    fn grouped_region_reader(&self) -> Option<super::ReadRegionTool> {
        let mut reader =
            super::ReadRegionTool::new(self.project_root.clone(), self.read_tracker.clone())
                .with_folders(self.folders.clone())
                .with_credential_gate(self.credentials.clone());
        if let Some(evidence) = &self.path_evidence {
            reader = reader.with_path_evidence(evidence.clone());
        }
        Some(reader)
    }

    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::ReadOnly
    }

    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read a project file, directory, image, PDF or notebook (.ipynb). Text is line-numbered; offset and limit select a range (pages in a PDF)."
    }

    fn batch_writer_description(&self, parameter: Option<&str>) -> Option<&'static str> {
        Some(match parameter {
            None => {
                "Read numbered text, directories, images or PDF. PDF offset and limit count pages."
            }
            Some("path") => "Project-relative or absolute within project",
            Some("offset") => "First line (default 1)",
            Some("limit") => "Max lines (default 1000)",
            Some("depth") => "Directory tree depth",
            Some("reason") => {
                "Why a broad reread after full delegated coverage is essential. Omit otherwise."
            }
            Some("recheck") => "Retry paths cached as missing",
            _ => return None,
        })
    }

    fn parameters_schema(&self) -> serde_json::Value {
        closed_object(
            [
                (
                    "path",
                    path_property("Project-relative path or in-project absolute path"),
                ),
                (
                    "offset",
                    bounded_integer_property("1-based start line (default 1)", Some(1), None),
                ),
                (
                    "limit",
                    bounded_integer_property(
                        "Maximum lines (default 1000)",
                        Some(1),
                        Some(MAX_READ_LINES as i64),
                    ),
                ),
                (
                    "depth",
                    bounded_integer_property(
                        "Optional directory-tree depth (1-6)",
                        Some(1),
                        Some(MAX_TREE_DEPTH as i64),
                    ),
                ),
                (
                    "reason",
                    string_property(
                        "Concrete reason a broad parent reread is essential after delegated full-file coverage; omit for ordinary reads",
                    ),
                ),
                (
                    "recheck",
                    crate::tool::schema::boolean_property(
                        "Bypass cached missing-path evidence and check the filesystem again",
                    ),
                ),
            ],
            &["path"],
        )
    }

    fn coerce_arguments(&self, args: &mut serde_json::Value) -> Vec<RepairNote> {
        coerce_line_range_aliases(args)
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        let args: ReadArgs = parse_args("read tool", args)?;

        let mut resolver = ProjectPathResolver::new(&self.project_root)
            .action("read files")
            .folders(&self.folders)
            .recheck(args.recheck);
        if let Some(evidence) = self.path_evidence.as_ref() {
            resolver = resolver.path_evidence(evidence);
        }
        let resolved_path = match resolver.resolve_existing(&args.path) {
            Err(ToolPathError::ReusedMissingPath { evidence }) => {
                return Ok(ToolOutput::MissingPathReuse {
                    text: evidence.render_reuse(),
                });
            }
            result => result?,
        };
        let canonical_path = resolved_path.canonical_path();
        let canonical_root = resolved_path.canonical_root();

        let metadata = fs::metadata(canonical_path)
            .await
            .with_context(|| format!("Failed to read file: {}", args.path))?;
        if metadata.is_dir() {
            if let Some(depth) = args.depth {
                check_tree_depth(depth)?;
                return self
                    .list_directory_tree(canonical_path, canonical_root, depth)
                    .await;
            }
            return self.list_directory(canonical_path, canonical_root).await;
        }

        anyhow::ensure!(metadata.is_file(), "Not a regular file: {}", args.path);
        self.credentials
            .check(canonical_root, &args.path, &[canonical_path])
            .await?;
        match read_input(canonical_path, &args.path, metadata.len()).await? {
            ReadInput::Image => return self.read_image(canonical_path).await,
            ReadInput::Pdf => {
                check_line_window(args.offset, args.limit)?;
                let text = crate::pdf::read(
                    canonical_path,
                    crate::pdf::PageRequest {
                        first: args.offset,
                        count: args.limit.min(crate::pdf::MAX_PAGES),
                        max_chars: MAX_READ_CHARS,
                    },
                )
                .await
                .with_context(|| format!("Failed to read {}", args.path))?;
                return Ok(ToolOutput::Text(text.render()));
            }
            ReadInput::Notebook | ReadInput::Text { .. } => {}
        }

        check_line_window(args.offset, args.limit)?;
        let effective_limit = args.limit.min(MAX_READ_LINES);

        let offset = args.offset.saturating_sub(1);

        // Files above the slurp ceiling are paged from disk one line at a time
        // (bounded memory) rather than rejected — offset/limit pick the window.
        // A notebook is large because of its images, which are never shown.
        let max_bytes = if crate::tool::notebook::is_notebook(canonical_path) {
            MAX_NOTEBOOK_BYTES
        } else {
            MAX_READ_BYTES
        };
        if metadata.len() > max_bytes {
            return self
                .read_large_file_window(
                    canonical_path,
                    &args.path,
                    offset,
                    args.limit,
                    effective_limit,
                )
                .await;
        }

        self.read_text_window(canonical_path, args, offset, effective_limit)
            .await
    }
}

fn check_tree_depth(depth: usize) -> Result<()> {
    if depth == 0 {
        anyhow::bail!("depth must be greater than 0");
    }
    if depth > MAX_TREE_DEPTH {
        anyhow::bail!("depth must be {MAX_TREE_DEPTH} or less");
    }
    Ok(())
}

fn check_line_window(offset: usize, limit: usize) -> Result<()> {
    if offset == 0 {
        anyhow::bail!("offset must be 1-indexed (minimum value is 1)");
    }
    if limit == 0 {
        anyhow::bail!("limit must be greater than 0");
    }
    Ok(())
}

/// Read a whole text file, naming non-UTF-8 content rather than surfacing a
/// bare I/O error.
pub(super) async fn read_utf8_file(path: &Path, display_path: &str) -> Result<String> {
    match fs::read_to_string(path).await {
        Ok(content) => Ok(content),
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
            anyhow::bail!(
                "File is not valid UTF-8: {display_path} (it appears to be binary or to use a non-UTF-8 text encoding)."
            );
        }
        Err(err) => Err(err).with_context(|| format!("Failed to read file: {display_path}")),
    }
}

/// The numbered lines `[start, end)` of a file, as shown to the model.
#[derive(Debug, PartialEq, Eq)]
struct RenderedWindow {
    text: String,
    /// Some line was shortened to [`LARGE_LINE_CHARS`].
    line_truncated: bool,
    /// The whole rendering was capped at [`MAX_READ_CHARS`].
    char_truncated: bool,
}

/// Number the window's lines, add a continuation hint when the file goes on,
/// and cap the result.
fn render_line_window(lines: &[&str], start: usize, end: usize) -> RenderedWindow {
    let total_lines = lines.len();
    let mut text = String::new();
    let mut line_truncated = false;
    for (i, line) in lines[start..end].iter().enumerate() {
        let displayed_line = truncate_line(line, LARGE_LINE_CHARS);
        if matches!(&displayed_line, std::borrow::Cow::Owned(_)) {
            line_truncated = true;
        }
        let _ = writeln!(text, "{}: {}", start + i + 1, displayed_line);
    }

    if end < total_lines {
        text.push_str(&format!(
            "\n[File truncated. Total: {} lines. Showing lines {}-{}. Use offset={} to read more.]\n",
            total_lines,
            start + 1,
            end,
            end + 1
        ));
    }
    let char_truncated = text.chars().count() > MAX_READ_CHARS;
    if char_truncated {
        text = output::cap_text(text, MAX_READ_CHARS, READ_OUTPUT_CAP_HINT);
    }
    RenderedWindow {
        text,
        line_truncated,
        char_truncated,
    }
}

/// Say why there are no lines to show. A blank answer reads as a failed call.
fn empty_window_notice(args: &ReadArgs, total_lines: usize) -> String {
    if total_lines == 0 {
        return "[The file is empty.]".to_string();
    }
    let noun = if total_lines == 1 { "line" } else { "lines" };
    format!(
        "[Offset {} is past the end of the file, which has {total_lines} {noun}.]",
        args.offset
    )
}

fn should_expand_first_window(args: &ReadArgs, lines: &[&str]) -> bool {
    if args.offset != 1
        || args.limit > ADAPTIVE_FIRST_READ_MAX_REQUEST_LINES
        || lines.len() > ADAPTIVE_FIRST_READ_MAX_FILE_LINES
    {
        return false;
    }

    let mut rendered_chars = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let mut line_chars = 0usize;
        for _character in line.chars() {
            line_chars = line_chars.saturating_add(1);
            if line_chars > LARGE_LINE_CHARS {
                return false;
            }
        }
        rendered_chars = rendered_chars
            .saturating_add((index + 1).to_string().len())
            .saturating_add(2)
            .saturating_add(line_chars)
            .saturating_add(1);
        if rendered_chars > ADAPTIVE_FIRST_READ_MAX_CHARS {
            return false;
        }
    }
    true
}

impl ReadTool {
    /// Page a file too large to slurp by streaming it one line at a time and
    /// emitting only the requested `[offset, offset+limit)` window — memory stays
    /// bounded by the window and model-visible character cap regardless of file size.
    /// Read tracking falls back to len+mtime (no whole-file digest, since we never
    /// load the whole file). `offset` is 0-indexed.
    async fn read_large_file_window(
        &self,
        canonical_path: &std::path::Path,
        display_path: &str,
        offset: usize,
        requested_limit: usize,
        limit: usize,
    ) -> Result<ToolOutput> {
        let metadata = fs::metadata(canonical_path)
            .await
            .with_context(|| format!("Failed to read file: {display_path}"))?;
        let file = fs::File::open(canonical_path)
            .await
            .with_context(|| format!("Failed to read file: {display_path}"))?;
        let lines = tokio::io::BufReader::new(file).lines();

        let (result, emitted, more, line_no) =
            Self::page_lines(lines, display_path, offset, limit).await?;
        if emitted > 0 {
            self.read_tracker.mark_read_partial(canonical_path).await;
        }
        let evidence = ReadEvidence::new(
            display_path.to_string(),
            canonical_path.to_path_buf(),
            ReadWindow {
                requested_offset: offset.saturating_add(1),
                requested_limit,
                start_line: offset.saturating_add(1),
                end_line: (emitted > 0).then_some(offset + emitted),
                total_lines: (!more).then_some(line_no),
            },
            ReadCoverage::Partial,
            &result,
            crate::tool::read_evidence::ReadFileVersion {
                modified: metadata.modified().ok(),
                len: metadata.len(),
                file_digest_at_read: None,
            },
        );

        Ok(ToolOutput::Read {
            text: result,
            evidence,
        })
    }
    async fn page_lines<R: tokio::io::AsyncBufRead + Unpin>(
        mut lines: tokio::io::Lines<R>,
        display_path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<(String, usize, bool, usize)> {
        let mut result = String::new();
        let mut line_no = 0usize; // 1-indexed line most recently read
        let mut emitted = 0usize;
        let mut more = false;
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                    anyhow::bail!(
                        "File is not valid UTF-8: {display_path} (it appears to be binary or to use a non-UTF-8 text encoding)."
                    );
                }
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("Failed to read file: {display_path}"));
                }
            };
            line_no += 1;
            if line_no <= offset {
                continue; // before the window
            }
            if emitted >= limit || result.len() >= MAX_READ_CHARS {
                more = true; // window full (line count or byte cap) — more remains
                break;
            }
            // A single line longer than this is almost always machine-generated
            // (a minified bundle); truncate it so it can't flood the window.
            let _ = writeln!(
                result,
                "{}: {}",
                line_no,
                truncate_line(&line, LARGE_LINE_CHARS)
            );
            emitted += 1;
        }

        let mut result = if emitted == 0 && !more {
            format!(
                "[Large file: offset {} is past the end of the file.]",
                offset + 1
            )
        } else {
            result
        };
        if more {
            let next_offset = offset + emitted + 1;
            result.push_str(&format!(
                "\n[Large file (> {} MiB): showing from line {}. Use offset={} to read more.]\n",
                MAX_READ_BYTES / (1024 * 1024),
                offset + 1,
                next_offset
            ));
        }

        Ok((result, emitted, more, line_no))
    }

    async fn list_directory(
        &self,
        path: &std::path::Path,
        project_root: &std::path::Path,
    ) -> Result<ToolOutput> {
        let (respect_gitignore, gitignore) = Self::directory_filters(path, project_root);

        let mut entries = Vec::new();
        let mut read_dir = fs::read_dir(path)
            .await
            .with_context(|| format!("Failed to read directory: {}", path.display()))?;

        while let Some(entry) = read_dir
            .next_entry()
            .await
            .context("Failed to read directory entry")?
        {
            let entry_path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let entry_type = entry.file_type().await.ok();
            let is_dir = entry_type.as_ref().map(|ft| ft.is_dir()).unwrap_or(false);
            let relative = entry_path
                .strip_prefix(project_root)
                .unwrap_or(entry_path.as_path());

            // Hide dotfiles and gitignored entries by default, matching `glob`
            // and `grep`, so a bare `read` on the project root doesn't dump
            // `.git/`, `target/`, or `node_modules/`.
            if search::is_hidden_or_gitignored_kind(
                relative,
                gitignore.as_ref(),
                respect_gitignore,
                is_dir,
            ) {
                continue;
            }

            let metadata = entry.metadata().await.ok();
            let type_char = if is_dir {
                "d"
            } else if entry_type
                .as_ref()
                .map(|ft| ft.is_symlink())
                .unwrap_or(false)
            {
                "l"
            } else {
                "-"
            };

            let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified = metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .map(|t| {
                    let since_epoch = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                    let secs = since_epoch.as_secs();
                    let (y, m, d) = unix_to_ymd(secs);
                    let h = (secs % 86400) / 3600;
                    let min = (secs % 3600) / 60;
                    format!("{:04}-{:02}-{:02} {:02}:{:02}", y, m, d, h, min)
                })
                .unwrap_or_else(|| "unknown".to_string());

            entries.push((name, type_char.to_string(), size, modified));
        }

        Ok(ToolOutput::Text(Self::render_directory(path, entries)))
    }

    fn render_directory(
        path: &std::path::Path,
        mut entries: Vec<(String, String, u64, String)>,
    ) -> String {
        entries.sort_by(|a, b| dir_first_ordering(a.1 == "d", &a.0, b.1 == "d", &b.0));

        let dir_name = directory_display_name(path);
        let total = entries.len();
        let truncated = total > MAX_DIR_ENTRIES;
        if truncated {
            entries.truncate(MAX_DIR_ENTRIES);
        }

        let mut result = format!("Directory: {}/\n\n", dir_name);
        for (name, type_char, size, modified) in &entries {
            result.push_str(&format!(
                "  {}  {:>10}  {}  {}\n",
                type_char, size, modified, name
            ));
        }

        if total == 0 {
            result.push_str("  (empty directory)\n");
        }

        if truncated {
            result.push_str(&output::truncation_note(&format!(
                "showing {MAX_DIR_ENTRIES} of {total} entries. Narrow with a subdirectory path, or use glob/grep."
            )));
        }

        result
    }

    async fn list_directory_tree(
        &self,
        path: &std::path::Path,
        project_root: &std::path::Path,
        depth: usize,
    ) -> Result<ToolOutput> {
        let (respect_gitignore, gitignore) = Self::directory_filters(path, project_root);

        let dir_name = directory_display_name(path);
        let mut result = format!("Directory tree: {dir_name}/ (depth {depth})\n\n{dir_name}/\n");
        let entries =
            sorted_tree_entries(path, project_root, gitignore.as_ref(), respect_gitignore).await?;
        if entries.is_empty() {
            result.push_str("  (empty directory)\n");
            return Ok(ToolOutput::Text(result));
        }

        let mut stack = vec![TreeFrame {
            entries,
            index: 0,
            prefix: String::new(),
            remaining_depth: depth,
        }];

        let mut emitted = 0usize;
        let mut truncated = false;
        while let Some(frame) = stack.last_mut() {
            if frame.index >= frame.entries.len() {
                stack.pop();
                continue;
            }
            if emitted >= MAX_TREE_ENTRIES {
                truncated = true;
                break;
            }

            let entry = frame.entries[frame.index].clone();
            let is_last = frame.index + 1 == frame.entries.len();
            let prefix = frame.prefix.clone();
            let remaining_depth = frame.remaining_depth;
            frame.index += 1;

            let connector = if is_last { "`-- " } else { "|-- " };
            result.push_str(&prefix);
            result.push_str(connector);
            result.push_str(&entry.display_name());
            result.push('\n');
            emitted += 1;

            if entry.is_dir && remaining_depth > 1 {
                let children = sorted_tree_entries(
                    &entry.path,
                    project_root,
                    gitignore.as_ref(),
                    respect_gitignore,
                )
                .await?;
                if !children.is_empty() {
                    let child_prefix = if is_last { "    " } else { "|   " };
                    stack.push(TreeFrame {
                        entries: children,
                        index: 0,
                        prefix: format!("{prefix}{child_prefix}"),
                        remaining_depth: remaining_depth - 1,
                    });
                }
            }
        }

        if truncated {
            result.push_str(&output::truncation_note(&format!(
                "tree capped at {MAX_TREE_ENTRIES} entries. Narrow with a subdirectory path, or lower depth."
            )));
        }

        Ok(ToolOutput::Text(result))
    }
    fn directory_filters(
        path: &std::path::Path,
        project_root: &std::path::Path,
    ) -> (bool, Option<Gitignore>) {
        let respect_gitignore = search::respect_gitignore("BONSAI_READ_RESPECT_GITIGNORE");
        let gitignore = if respect_gitignore {
            search::build_gitignore(project_root, path)
        } else {
            None
        };
        (respect_gitignore, gitignore)
    }

    async fn read_image(&self, path: &std::path::Path) -> Result<ToolOutput> {
        let metadata = fs::metadata(path)
            .await
            .with_context(|| format!("Failed to read image: {}", path.display()))?;
        if metadata.len() > MAX_SOURCE_IMAGE_BYTES {
            anyhow::bail!(
                "Image too large to read: {} ({} bytes, limit {MAX_SOURCE_IMAGE_BYTES} bytes).",
                path.display(),
                metadata.len()
            );
        }

        let bytes = fs::read(path)
            .await
            .with_context(|| format!("Failed to read image: {}", path.display()))?;

        let size = bytes.len();
        let mime_type = mime_for_path(path);
        // A provider rejects an image whose width or height exceeds its
        // per-side limit (Anthropic: "The image is too large to process: its
        // width and height must each be at most 8192 pixels") with a 400 — and
        // because the attachment stays in history, that 400 repeats on every
        // later turn. Downscale here instead of handing back an image that
        // permanently wedges the session.
        let fitted = match crate::image_input::fit_for_wire(&mime_type, &bytes) {
            Ok(fitted) => fitted,
            Err(err) => {
                return Ok(ToolOutput::Text(format!(
                    "Image not attached: {} ({err})",
                    path.display()
                )));
            }
        };
        let base64_data =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &fitted.bytes);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let description = match fitted.downscaled_from {
            Some((width, height)) => format!(
                "Image file: {file_name} ({} bytes, {}, downscaled from {width}x{height} to fit the {} px per-side limit)",
                fitted.bytes.len(),
                fitted.mime_type,
                crate::image_input::MAX_WIRE_IMAGE_EDGE,
            ),
            None => format!(
                "Image file: {file_name} ({size} bytes, {})",
                fitted.mime_type
            ),
        };

        self.read_tracker.mark_read(path).await;

        Ok(ToolOutput::Image {
            mime_type: fitted.mime_type,
            base64_data,
            description,
        })
    }
}

fn displayed_line_range(rendered: &str) -> Option<(usize, usize)> {
    let mut first = None;
    let mut last = None;
    for line in rendered.lines() {
        let Some((number, _rest)) = line.split_once(": ") else {
            continue;
        };
        let Ok(parsed) = number.trim().parse::<usize>() else {
            continue;
        };
        first.get_or_insert(parsed);
        last = Some(parsed);
    }
    Some((first?, last?))
}

#[derive(Debug)]
struct TreeFrame {
    entries: Vec<TreeEntry>,
    index: usize,
    prefix: String,
    remaining_depth: usize,
}

#[derive(Debug, Clone)]
struct TreeEntry {
    name: String,
    path: PathBuf,
    is_dir: bool,
}

impl TreeEntry {
    fn display_name(&self) -> String {
        if self.is_dir {
            format!("{}/", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// List a directory's immediate children for the tree renderer, pruning hidden
/// and gitignored entries. `root` is the directory the tree is rooted at, used
/// to make each entry's path relative for gitignore matching (the `gitignore`
/// is built once at `root`).
async fn sorted_tree_entries(
    dir: &std::path::Path,
    root: &std::path::Path,
    gitignore: Option<&Gitignore>,
    respect_gitignore: bool,
) -> Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    let mut read_dir = fs::read_dir(dir)
        .await
        .with_context(|| format!("Failed to read directory: {}", dir.display()))?;

    while let Some(entry) = read_dir
        .next_entry()
        .await
        .context("Failed to read directory entry")?
    {
        let path = entry.path();
        let file_type = entry.file_type().await.ok();
        let is_dir = file_type
            .as_ref()
            .is_some_and(|file_type| file_type.is_dir());

        let relative = path.strip_prefix(root).unwrap_or(&path);
        if search::is_hidden_or_gitignored_kind(relative, gitignore, respect_gitignore, is_dir) {
            continue;
        }

        entries.push(TreeEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path,
            is_dir,
        });
    }

    entries.sort_by(|left, right| {
        dir_first_ordering(left.is_dir, &left.name, right.is_dir, &right.name)
    });
    Ok(entries)
}

/// Ordering that lists directories before files, then sorts by name. Shared by
/// the flat listing and the tree renderer.
fn dir_first_ordering(
    a_is_dir: bool,
    a_name: &str,
    b_is_dir: bool,
    b_name: &str,
) -> std::cmp::Ordering {
    match (a_is_dir, b_is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a_name.cmp(b_name),
    }
}

fn directory_display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string())
}

/// Region reads can replay the inspected prefix without reopening the file.
#[derive(Debug)]
pub(super) enum ReadInput {
    Image,
    Pdf,
    /// Its text form has other lines than the file, see [`Notebook`].
    Notebook,
    Text {
        prefix: Vec<u8>,
        file: fs::File,
    },
}

/// Classify a regular file after path and credential checks. Text reads must
/// never substitute for image attachments or PDF page extraction.
pub(super) async fn read_input(path: &Path, display_path: &str, len: u64) -> Result<ReadInput> {
    // SVG remains editable source because no wire target accepts image/svg+xml.
    if crate::provider::transform::SUPPORTED_IMAGE_MEDIA_TYPES
        .contains(&mime_for_path(path).as_str())
    {
        return Ok(ReadInput::Image);
    }
    let mut file = fs::File::open(path)
        .await
        .with_context(|| format!("Failed to open file: {display_path}"))?;
    const PREFIX_BYTES: usize = 8192;
    let mut prefix = Vec::with_capacity(PREFIX_BYTES);
    (&mut file)
        .take(PREFIX_BYTES as u64)
        .read_to_end(&mut prefix)
        .await
        .context("Failed to read file bytes for format detection")?;
    if crate::pdf::has_pdf_header(path, &prefix) {
        return Ok(ReadInput::Pdf);
    }
    anyhow::ensure!(
        !prefix.contains(&0),
        "Binary file detected: {display_path} ({len} bytes)"
    );
    if crate::tool::notebook::is_notebook(path) {
        return Ok(ReadInput::Notebook);
    }
    Ok(ReadInput::Text { prefix, file })
}

fn mime_for_path(path: &std::path::Path) -> String {
    // Lowercase the extension so `.PNG`/`.SVG` map like `.png`/`.svg`.
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png".to_string(),
        Some("jpg") | Some("jpeg") => "image/jpeg".to_string(),
        Some("gif") => "image/gif".to_string(),
        Some("webp") => "image/webp".to_string(),
        Some("svg") => "image/svg+xml".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

fn unix_to_ymd(secs: u64) -> (i32, u32, u32) {
    let days = secs / 86400;
    let mut days = days as i64;
    let mut y = 1970;
    loop {
        let days_in_year = if is_leap(y) { 366 } else { 365 };
        if days < days_in_year {
            break;
        }
        days -= days_in_year;
        y += 1;
    }
    let months = [
        31,
        if is_leap(y) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut m = 0;
    for (i, &dim) in months.iter().enumerate() {
        if days < dim as i64 {
            m = i as u32 + 1;
            break;
        }
        days -= dim as i64;
    }
    (y, m, days as u32 + 1)
}

fn is_leap(y: i32) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::read_evidence::ReadFreshness;
    use crate::tool::test_utils::TestFixture;
    use base64::Engine;
    use serde_json::json;

    fn read_output(output: ToolOutput) -> (String, ReadEvidence) {
        match output {
            ToolOutput::Read { text, evidence } => (text, evidence),
            other => panic!("Expected read output, got {other:?}"),
        }
    }

    #[test]
    fn test_mime_for_path() {
        assert_eq!(
            mime_for_path(PathBuf::from("image.png").as_path()),
            "image/png"
        );
        // Extensions are case-insensitive: `.PNG`/`.SVG` map like `.png`/`.svg`.
        assert_eq!(
            mime_for_path(PathBuf::from("image.PNG").as_path()),
            "image/png"
        );
        assert_eq!(
            mime_for_path(PathBuf::from("diagram.SVG").as_path()),
            "image/svg+xml"
        );
        assert_eq!(
            mime_for_path(PathBuf::from("photo.jpg").as_path()),
            "image/jpeg"
        );
        assert_eq!(
            mime_for_path(PathBuf::from("icon.svg").as_path()),
            "image/svg+xml"
        );
        assert_eq!(
            mime_for_path(PathBuf::from("file.txt").as_path()),
            "application/octet-stream"
        );
    }

    #[test]
    fn test_coerce_line_range_aliases_maps_to_offset_and_limit() {
        let mut args = json!({"path": "src/lib.rs", "start_line": 150, "end_line": 175});
        let notes = coerce_line_range_aliases(&mut args);
        assert_eq!(notes.len(), 2);
        assert_eq!(
            args,
            json!({"path": "src/lib.rs", "offset": 150, "limit": 26})
        );
    }

    #[test]
    fn test_coerce_line_range_aliases_parses_quoted_numbers() {
        let mut args = json!({"path": "a.rs", "start_line": "32", "end_line": "120"});
        coerce_line_range_aliases(&mut args);
        assert_eq!(args, json!({"path": "a.rs", "offset": 32, "limit": 89}));
    }

    #[test]
    fn test_coerce_line_range_aliases_end_line_alone_reads_from_top() {
        let mut args = json!({"path": "a.rs", "end_line": 40});
        coerce_line_range_aliases(&mut args);
        assert_eq!(args, json!({"path": "a.rs", "limit": 40}));
    }

    #[test]
    fn test_coerce_line_range_aliases_canonical_fields_win() {
        let mut args =
            json!({"path": "a.rs", "offset": 10, "limit": 5, "start_line": 99, "end_line": 200});
        coerce_line_range_aliases(&mut args);
        assert_eq!(args, json!({"path": "a.rs", "offset": 10, "limit": 5}));
    }

    #[test]
    fn test_coerce_line_range_aliases_untouched_when_conformant() {
        let mut args = json!({"path": "a.rs", "offset": 10, "limit": 5});
        let notes = coerce_line_range_aliases(&mut args);
        assert!(notes.is_empty());
        assert_eq!(args, json!({"path": "a.rs", "offset": 10, "limit": 5}));
    }

    #[test]
    fn test_coerce_line_range_aliases_leaves_unparseable_alias() {
        let mut args = json!({"path": "a.rs", "start_line": true});
        let notes = coerce_line_range_aliases(&mut args);
        assert!(notes.is_empty());
        assert_eq!(args, json!({"path": "a.rs", "start_line": true}));
    }

    #[test]
    fn test_coerce_line_range_aliases_inverted_range_yields_zero_limit() {
        let mut args = json!({"path": "a.rs", "start_line": 50, "end_line": 10});
        coerce_line_range_aliases(&mut args);
        // limit 0 is rejected by execute with its existing guidance.
        assert_eq!(args, json!({"path": "a.rs", "offset": 50, "limit": 0}));
    }

    #[test]
    fn test_unix_to_ymd() {
        // 2024-01-01 00:00:00 UTC
        let (y, m, d) = unix_to_ymd(1704067200);
        assert_eq!((y, m, d), (2024, 1, 1));
    }

    #[test]
    fn test_is_leap() {
        assert!(is_leap(2024));
        assert!(!is_leap(2023));
        assert!(!is_leap(1900));
        assert!(is_leap(2000));
    }

    #[tokio::test]
    async fn test_read_simple_file() {
        let fixture = TestFixture::new();
        fixture.create_file("test.txt", "Line 1\nLine 2\nLine 3");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt"
            }))
            .await
            .unwrap();

        let (output, evidence) = read_output(result);

        assert!(output.contains("1: Line 1"));
        assert!(output.contains("2: Line 2"));
        assert!(output.contains("3: Line 3"));
        assert_eq!(evidence.display_path(), "test.txt");
        assert_eq!(evidence.coverage(), ReadCoverage::Full);
        assert_eq!(evidence.freshness(), ReadFreshness::Fresh);
        assert_eq!(evidence.window().start_line, 1);
        assert_eq!(evidence.window().end_line, Some(3));
        assert_eq!(evidence.window().total_lines, Some(3));
        assert!(evidence.file_digest_at_read().is_some());
    }

    #[tokio::test]
    async fn large_files_paginate_instead_of_rejecting() {
        let fixture = TestFixture::new();
        // Build a file just over the slurp ceiling (~11 MiB) so it takes the
        // streaming window path rather than the in-memory slurp.
        let mut content = String::with_capacity(12 * 1024 * 1024);
        let filler = "x".repeat(1000);
        for n in 1..=11_000 {
            content.push_str(&format!("line {n}: {filler}\n"));
        }
        assert!(content.len() as u64 > MAX_READ_BYTES);
        fixture.create_file("big.txt", &content);

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({ "path": "big.txt", "offset": 5, "limit": 3 }))
            .await
            .expect("a large file should paginate, not reject");

        let (output, evidence) = read_output(result);
        // The requested window (lines 5-7) with line numbers, and nothing else.
        assert!(
            output.contains("5: line 5: "),
            "output: {}",
            &output[..200.min(output.len())]
        );
        assert!(output.contains("7: line 7: "));
        assert!(!output.contains("8: line 8: "));
        // And a pointer to page further.
        assert!(output.contains("Use offset=8 to read more"));
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert_eq!(evidence.freshness(), ReadFreshness::Fresh);
        assert_eq!(evidence.window().start_line, 5);
        assert_eq!(evidence.window().end_line, Some(7));
        assert_eq!(evidence.window().total_lines, None);
        assert!(evidence.file_digest_at_read().is_none());
    }

    #[tokio::test]
    async fn test_read_with_pagination() {
        let fixture = TestFixture::new();
        fixture.create_file("test.txt", "Line 1\nLine 2\nLine 3\nLine 4\nLine 5");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt",
                "offset": 2,
                "limit": 2
            }))
            .await
            .unwrap();

        let (output, evidence) = read_output(result);

        assert!(output.contains("2: Line 2"));
        assert!(output.contains("3: Line 3"));
        assert!(!output.contains("1: Line 1"));
        assert!(!output.contains("4: Line 4"));
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert_eq!(evidence.window().start_line, 2);
        assert_eq!(evidence.window().end_line, Some(3));
        assert_eq!(evidence.window().total_lines, Some(5));
    }

    #[tokio::test]
    async fn read_evidence_refresh_marks_same_length_edit_stale() {
        let fixture = TestFixture::new();
        let path = fixture.create_file("test.txt", "aaaaa");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt"
            }))
            .await
            .unwrap();
        let (_, mut evidence) = read_output(result);

        tokio::fs::write(path, "bbbbb").await.unwrap();
        evidence.refresh_freshness().await;

        assert_eq!(evidence.freshness(), ReadFreshness::Stale);
    }

    #[tokio::test]
    async fn read_evidence_refresh_marks_deleted_file() {
        let fixture = TestFixture::new();
        let path = fixture.create_file("test.txt", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt"
            }))
            .await
            .unwrap();
        let (_, mut evidence) = read_output(result);

        tokio::fs::remove_file(path).await.unwrap();
        evidence.refresh_freshness().await;

        assert_eq!(evidence.freshness(), ReadFreshness::Deleted);
    }

    #[tokio::test]
    async fn read_evidence_refresh_marks_non_regular_replacement_stale() {
        let fixture = TestFixture::new();
        let path = fixture.create_file("test.txt", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt"
            }))
            .await
            .unwrap();
        let (_, mut evidence) = read_output(result);

        tokio::fs::remove_file(&path).await.unwrap();
        tokio::fs::create_dir(&path).await.unwrap();
        evidence.refresh_freshness().await;

        assert_eq!(evidence.freshness(), ReadFreshness::Stale);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_evidence_refresh_marks_file_symlink_escape_stale() {
        let fixture = TestFixture::new();
        let path = fixture.create_file("test.txt", "same");
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("test.txt"), "same").unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt"
            }))
            .await
            .unwrap();
        let (_, mut evidence) = read_output(result);

        tokio::fs::remove_file(&path).await.unwrap();
        std::os::unix::fs::symlink(outside.path().join("test.txt"), &path).unwrap();
        evidence.refresh_freshness().await;

        assert_eq!(evidence.freshness(), ReadFreshness::Stale);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_evidence_refresh_marks_parent_symlink_escape_stale() {
        let fixture = TestFixture::new();
        fixture.create_file("dir/test.txt", "same");
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("test.txt"), "same").unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "dir/test.txt"
            }))
            .await
            .unwrap();
        let (_, mut evidence) = read_output(result);

        tokio::fs::remove_dir_all(fixture.project_root.join("dir"))
            .await
            .unwrap();
        std::os::unix::fs::symlink(outside.path(), fixture.project_root.join("dir")).unwrap();
        evidence.refresh_freshness().await;

        assert_eq!(evidence.freshness(), ReadFreshness::Stale);
    }

    #[tokio::test]
    async fn test_read_directory() {
        let fixture = TestFixture::new();
        fixture.create_file("dir/file1.txt", "content");
        fixture.create_file("dir/file2.txt", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "dir"
            }))
            .await
            .unwrap();

        let output = match result {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(output.contains("Directory: dir/"));
        assert!(output.contains("file1.txt"));
        assert!(output.contains("file2.txt"));
    }

    #[tokio::test]
    async fn read_directory_excludes_hidden_and_gitignored() {
        let fixture = TestFixture::new();
        fixture.create_file("proj/.gitignore", "ignored.txt\n");
        fixture.create_file("proj/ignored.txt", "x");
        fixture.create_file("proj/kept.txt", "x");
        fixture.create_file("proj/.secret", "x");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool.execute(json!({"path": "proj"})).await.unwrap() {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(output.contains("kept.txt"), "{output}");
        assert!(!output.contains("ignored.txt"), "{output}");
        assert!(!output.contains(".secret"), "{output}");
        assert!(!output.contains(".gitignore"), "{output}");
    }

    #[tokio::test]
    async fn read_directory_scoped_path_respects_root_gitignore() {
        let fixture = TestFixture::new();
        fixture.create_gitignore(&["proj/ignored.txt"]);
        fixture.create_file("proj/ignored.txt", "x");
        fixture.create_file("proj/kept.txt", "x");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool.execute(json!({"path": "proj"})).await.unwrap() {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(output.contains("kept.txt"), "{output}");
        assert!(!output.contains("ignored.txt"), "{output}");
    }

    #[tokio::test]
    async fn read_directory_caps_entries_with_footer() {
        let fixture = TestFixture::new();
        for i in 0..(MAX_DIR_ENTRIES + 5) {
            fixture.create_file(&format!("big/f{i:04}.txt"), "x");
        }

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool.execute(json!({"path": "big"})).await.unwrap() {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(
            output.contains(&format!(
                "showing {MAX_DIR_ENTRIES} of {} entries",
                MAX_DIR_ENTRIES + 5
            )),
            "{output}"
        );
        assert!(output.contains("[Truncated:"), "{output}");
    }

    #[tokio::test]
    async fn read_directory_tree_excludes_hidden_and_gitignored() {
        let fixture = TestFixture::new();
        fixture.create_file("proj/.gitignore", "ignored/\n");
        fixture.create_file("proj/ignored/secret.txt", "x");
        fixture.create_file("proj/kept/file.txt", "x");
        fixture.create_file("proj/.hiddendir/h.txt", "x");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool
            .execute(json!({"path": "proj", "depth": 3}))
            .await
            .unwrap()
        {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(output.contains("kept/"), "{output}");
        // `ignored/` is a directory-only ignore pattern; it must still be pruned.
        assert!(!output.contains("ignored"), "{output}");
        assert!(!output.contains(".hiddendir"), "{output}");
        assert!(!output.contains(".gitignore"), "{output}");
    }

    #[tokio::test]
    async fn read_directory_tree_scoped_path_respects_root_gitignore() {
        let fixture = TestFixture::new();
        fixture.create_gitignore(&["proj/ignored/\n"]);
        fixture.create_file("proj/ignored/secret.txt", "x");
        fixture.create_file("proj/kept/file.txt", "x");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool
            .execute(json!({"path": "proj", "depth": 3}))
            .await
            .unwrap()
        {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(output.contains("kept/"), "{output}");
        assert!(!output.contains("ignored"), "{output}");
        assert!(!output.contains("secret.txt"), "{output}");
    }

    #[tokio::test]
    async fn read_directory_tree_caps_entries_with_footer() {
        let fixture = TestFixture::new();
        for i in 0..(MAX_TREE_ENTRIES + 5) {
            fixture.create_file(&format!("big/f{i:04}.txt"), "x");
        }

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool
            .execute(json!({"path": "big", "depth": 1}))
            .await
            .unwrap()
        {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert!(output.contains("tree capped at"), "{output}");
        assert!(output.contains("[Truncated:"), "{output}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_directory_lists_symlink_without_following() {
        let fixture = TestFixture::new();
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("escape.txt"), "x").unwrap();
        fixture.create_file("dir/real.txt", "x");
        std::os::unix::fs::symlink(outside.path(), fixture.project_root.join("dir/link")).unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool.execute(json!({"path": "dir"})).await.unwrap() {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        // The symlink is listed (as type `l`) but its target is not expanded.
        assert!(output.contains("link"), "{output}");
        assert!(!output.contains("escape.txt"), "{output}");
    }

    #[tokio::test]
    async fn test_read_directory_tree_respects_depth() {
        let fixture = TestFixture::new();
        fixture.create_file("dir/a/nested.txt", "content");
        fixture.create_file("dir/b/deeper/hidden.txt", "content");
        fixture.create_file("dir/root.txt", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "dir",
                "depth": 2
            }))
            .await
            .unwrap();

        let output = match result {
            ToolOutput::Text(text) => text,
            _ => panic!("Expected Text output"),
        };

        assert_eq!(
            output,
            "Directory tree: dir/ (depth 2)\n\n\
             dir/\n\
             |-- a/\n\
             |   `-- nested.txt\n\
             |-- b/\n\
             |   `-- deeper/\n\
             `-- root.txt\n"
        );
        assert!(!output.contains("hidden.txt"));
    }

    #[tokio::test]
    async fn test_read_directory_tree_rejects_zero_depth() {
        let fixture = TestFixture::new();
        fixture.create_file("dir/file.txt", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "dir",
                "depth": 0
            }))
            .await;

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("depth"));
    }

    #[tokio::test]
    async fn read_schema_encodes_bounds_and_is_closed() {
        let fixture = TestFixture::new();
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let schema = tool.parameters_schema();

        assert_eq!(
            schema["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["properties"]["offset"]["minimum"], 1);
        assert_eq!(schema["properties"]["limit"]["minimum"], 1);
        assert_eq!(schema["properties"]["limit"]["maximum"], MAX_READ_LINES);
        assert_eq!(schema["properties"]["depth"]["minimum"], 1);
        assert_eq!(schema["properties"]["depth"]["maximum"], MAX_TREE_DEPTH);
    }

    #[tokio::test]
    async fn test_read_binary_file() {
        let fixture = TestFixture::new();
        fixture.create_binary_file("binary.bin");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "binary.bin"
            }))
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Binary file detected"));
    }

    #[tokio::test]
    async fn offset_and_limit_count_pages_in_a_pdf() {
        let fixture = TestFixture::new();
        std::fs::write(
            fixture.project_root.join("spec.pdf"),
            crate::pdf::sample::pages(&["Alpha", "Beta", "Gamma"]),
        )
        .unwrap();
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());

        let all = tool
            .execute(serde_json::json!({ "path": "spec.pdf" }))
            .await
            .unwrap();
        assert!(
            matches!(&all, ToolOutput::Text(text) if text.contains("Alpha") && text.contains("Gamma"))
        );

        let one = tool
            .execute(serde_json::json!({ "path": "spec.pdf", "offset": 2, "limit": 1 }))
            .await
            .unwrap();
        assert!(
            matches!(&one, ToolOutput::Text(text) if text.contains("--- page 2 ---\nBeta") && !text.contains("Gamma"))
        );

        let error = tool
            .execute(serde_json::json!({ "path": "spec.pdf", "offset": 4 }))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("There is no page 4"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn secrets_in_a_pdf_are_masked_like_in_text() {
        let fixture = TestFixture::new();
        let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
        std::fs::write(
            fixture.project_root.join("keys.pdf"),
            crate::pdf::sample::pages(&[secret]),
        )
        .unwrap();
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let mut output = tool
            .execute(serde_json::json!({ "path": "keys.pdf" }))
            .await
            .unwrap();
        assert!(output.rendered_summary().contains(secret));
        output.redact_secrets();
        assert!(!output.rendered_summary().contains(secret));
    }

    #[tokio::test]
    async fn test_read_image() {
        let fixture = TestFixture::new();
        fixture.create_image_file("image.png");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "image.png"
            }))
            .await
            .unwrap();

        match result {
            ToolOutput::Image {
                mime_type,
                base64_data,
                description,
            } => {
                assert_eq!(mime_type, "image/png");
                assert!(!base64_data.is_empty());
                assert!(description.contains("image.png"));
            }
            _ => panic!("Expected Image output"),
        }
    }

    #[tokio::test]
    async fn test_read_oversized_image_is_downscaled_to_the_wire_limit() {
        // Regression (observed live): a full-page browser screenshot read as an
        // image 400ed every turn of the session — "The image is too large to
        // process: its width and height must each be at most 8192 pixels".
        let fixture = TestFixture::new();
        let width = crate::image_input::MAX_WIRE_IMAGE_EDGE + 24;
        let rgba = vec![7u8; width as usize * 3 * 4];
        let png = crate::image_input::png_bytes(width as usize, 3, &rgba).expect("png encode");
        std::fs::write(fixture.project_root.join("screenshot.png"), &png).unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "screenshot.png"
            }))
            .await
            .unwrap();

        let ToolOutput::Image {
            mime_type,
            base64_data,
            description,
        } = result
        else {
            panic!("Expected Image output");
        };
        assert_eq!(mime_type, "image/png");
        assert!(description.contains("downscaled from"), "{description}");
        let fitted = base64::engine::general_purpose::STANDARD
            .decode(&base64_data)
            .unwrap();
        let (fitted_width, fitted_height) =
            crate::image_input::dimensions(&fitted).expect("fitted dimensions");
        assert!(fitted_width <= crate::image_input::MAX_WIRE_IMAGE_EDGE);
        assert_eq!(fitted_height, 3);
        assert!(
            fitted_width >= 3,
            "aspect ratio is preserved: {fitted_width}"
        );
    }

    #[tokio::test]
    async fn test_read_svg_returns_text_not_image() {
        // Regression (observed live, session #259): an SVG read as
        // `image/svg+xml` base64 400s every provider ("The image data you
        // provided does not represent a valid image") and wedges the session.
        // SVG is editable source text — return it as such.
        let fixture = TestFixture::new();
        fixture.create_file(
            "logo.svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
        );

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool.execute(json!({ "path": "logo.svg" })).await.unwrap();

        let (text, _evidence) = read_output(result);
        assert!(text.contains("<svg"), "{text}");
    }

    #[tokio::test]
    async fn test_read_nonexistent() {
        let fixture = TestFixture::new();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "nonexistent.txt"
            }))
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn read_wrong_path_suggests_a_near_existing_file() {
        let fixture = TestFixture::new();
        fixture.create_file("src/widgets/input.rs", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let err = tool
            .execute(json!({ "path": "src/widget/input.rs" }))
            .await
            .unwrap_err()
            .to_string();

        assert!(err.contains("Path not found: src/widget/input.rs"), "{err}");
        assert!(err.contains("Did you mean:"), "{err}");
        assert!(err.contains("src/widgets/input.rs"), "{err}");
    }

    #[tokio::test]
    async fn test_read_tracking() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_file("test.txt", "content");
        let canonical_path = file_path.canonicalize().unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        tool.execute(json!({
            "path": "test.txt"
        }))
        .await
        .unwrap();

        assert!(fixture.read_tracker.is_read(&canonical_path).await);
    }

    #[tokio::test]
    async fn test_read_image_marks_read() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_image_file("image.png");
        let canonical_path = file_path.canonicalize().unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        tool.execute(json!({
            "path": "image.png"
        }))
        .await
        .unwrap();

        assert!(fixture.read_tracker.is_read(&canonical_path).await);
    }

    #[tokio::test]
    async fn test_read_invalid_offset_does_not_mark_read() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_file("test.txt", "content");
        let canonical_path = file_path.canonicalize().unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt",
                "offset": 0
            }))
            .await;

        assert!(result.is_err());
        assert!(!fixture.read_tracker.is_read(&canonical_path).await);
    }

    #[tokio::test]
    async fn test_read_rejects_zero_limit() {
        let fixture = TestFixture::new();
        fixture.create_file("test.txt", "content");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt",
                "limit": 0
            }))
            .await;

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("limit"));
    }

    #[tokio::test]
    async fn test_read_truncated_notice() {
        let fixture = TestFixture::new();
        let content = (1..=301)
            .map(|i| format!("Line {}", i))
            .collect::<Vec<_>>()
            .join("\n");
        fixture.create_file("test.txt", &content);

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt",
                "limit": 5
            }))
            .await
            .unwrap();

        let (output, evidence) = read_output(result);

        assert!(output.contains("[File truncated"));
        assert!(output.contains("Total: 301 lines"));
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
    }

    #[tokio::test]
    async fn bounded_first_window_expands_to_small_whole_file() {
        let fixture = TestFixture::new();
        let content = (1..=250)
            .map(|line| format!("line {line}: compact"))
            .collect::<Vec<_>>()
            .join("\n");
        let path = fixture.create_file("compact.txt", &content);
        let canonical_path = path.canonicalize().unwrap();
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());

        let (output, evidence) = read_output(
            tool.execute(json!({
                "path": "compact.txt",
                "offset": 1,
                "limit": 80
            }))
            .await
            .unwrap(),
        );

        assert!(output.contains("250: line 250: compact"), "{output}");
        assert!(!output.contains("[File truncated"), "{output}");
        assert_eq!(evidence.coverage(), ReadCoverage::Full);
        assert_eq!(evidence.window().requested_limit, 80);
        assert_eq!(evidence.window().end_line, Some(250));
        assert!(fixture.read_tracker.was_fully_read(&canonical_path).await);
    }

    #[tokio::test]
    async fn adaptive_first_window_keeps_large_files_windowed() {
        let fixture = TestFixture::new();
        let wide_content = (1..=250)
            .map(|line| format!("line {line}: {}", "x".repeat(80)))
            .collect::<Vec<_>>()
            .join("\n");
        let long_content = (1..=500)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        fixture.create_file("wide.txt", &wide_content);
        fixture.create_file("long.txt", &long_content);
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());

        for path in ["wide.txt", "long.txt"] {
            let (output, evidence) = read_output(
                tool.execute(json!({ "path": path, "offset": 1, "limit": 80 }))
                    .await
                    .unwrap(),
            );
            assert!(output.contains("[File truncated"), "{path}: {output}");
            assert_eq!(evidence.coverage(), ReadCoverage::Partial, "{path}");
            assert_eq!(evidence.window().end_line, Some(80), "{path}");
        }
    }

    #[tokio::test]
    async fn read_clamps_oversized_line_limit() {
        let fixture = TestFixture::new();
        let content = (1..=MAX_READ_LINES + 20)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        fixture.create_file("long.txt", &content);

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "long.txt",
                "limit": MAX_READ_LINES + 500
            }))
            .await
            .unwrap();

        let (output, evidence) = read_output(result);

        assert!(output.contains(&format!("{MAX_READ_LINES}: line {MAX_READ_LINES}")));
        assert!(
            !output.contains(&format!(
                "{}: line {}",
                MAX_READ_LINES + 1,
                MAX_READ_LINES + 1
            )),
            "{output}"
        );
        assert!(output.contains("Use offset=1001 to read more"), "{output}");
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert_eq!(evidence.window().requested_limit, MAX_READ_LINES + 500);
        assert_eq!(evidence.window().end_line, Some(MAX_READ_LINES));
    }

    #[tokio::test]
    async fn read_caps_model_visible_text_by_chars() {
        let fixture = TestFixture::new();
        let long_line = "x".repeat(1000);
        let content = (1..=80)
            .map(|line| format!("line {line} {long_line}"))
            .collect::<Vec<_>>()
            .join("\n");
        fixture.create_file("wide.txt", &content);

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "wide.txt",
                "limit": 80
            }))
            .await
            .unwrap();

        let (output, evidence) = read_output(result);

        assert!(output.contains("[Truncated: showing 30000 of"), "{output}");
        assert!(output.contains(READ_OUTPUT_CAP_HINT), "{output}");
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert!(
            evidence.window().end_line.is_some_and(|line| line < 80),
            "{:?}",
            evidence.window()
        );
    }

    #[tokio::test]
    async fn failed_page_cannot_count_as_read() {
        let fixture = TestFixture::new();
        let path = fixture.create_file("bad.txt", "").canonicalize().unwrap();
        std::fs::write(&path, [0xff]).unwrap();
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        assert!(
            tool.read_large_file_window(&path, "bad.txt", 0, 1, 1)
                .await
                .is_err()
        );
        assert!(!fixture.read_tracker.is_read(&path).await);
    }

    #[test]
    fn final_representable_line_has_a_one_line_window() {
        let mut args = json!({"start_line":u64::MAX,"end_line":u64::MAX.to_string()});
        coerce_line_range_aliases(&mut args);
        assert_eq!(args["limit"], 1);
    }

    #[tokio::test]
    async fn a_read_without_lines_says_why() {
        let fixture = TestFixture::new();
        fixture.create_file("empty.txt", "");
        fixture.create_file("short.txt", "one\ntwo\n");
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());

        let (empty, evidence) =
            read_output(tool.execute(json!({"path": "empty.txt"})).await.unwrap());
        assert_eq!(empty, "[The file is empty.]");
        assert_eq!(evidence.coverage(), ReadCoverage::Full);

        let past = json!({"path": "short.txt", "offset": 500});
        let (past, evidence) = read_output(tool.execute(past).await.unwrap());
        assert_eq!(
            past,
            "[Offset 500 is past the end of the file, which has 2 lines.]"
        );
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert_eq!(evidence.window().end_line, None);
    }

    #[tokio::test]
    async fn test_read_huge_offset_does_not_panic() {
        let fixture = TestFixture::new();
        let file = fixture.create_file("test.txt", "Line 1\nLine 2\nLine 3");

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({
                "path": "test.txt",
                "offset": usize::MAX,
                "limit": usize::MAX,
            }))
            .await
            .unwrap();

        let (output, evidence) = read_output(result);

        // An offset past EOF yields no lines, and crucially no overflow panic
        // from the previously unchecked `offset + limit` addition.
        assert!(output.contains("is past the end of the file"), "{output}");
        assert!(
            !fixture
                .read_tracker
                .is_read(&file.canonicalize().unwrap())
                .await
        );
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert_eq!(evidence.window().end_line, None);
    }

    #[tokio::test]
    async fn large_single_line_file_is_paged_and_truncated() {
        // A file above the ceiling that is one enormous line (e.g. a minified
        // bundle) is no longer rejected — it pages, and the giant line is
        // truncated so it can't flood the window or exhaust memory.
        let fixture = TestFixture::new();
        let big = "a".repeat(MAX_READ_BYTES as usize + 1024);
        fixture.create_file("big.txt", &big);

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let output = match tool
            .execute(json!({ "path": "big.txt" }))
            .await
            .expect("a large single-line file should page, not reject")
        {
            ToolOutput::Text(text) | ToolOutput::Read { text, .. } => text,
            other => panic!("expected Text output, got {other:?}"),
        };

        assert!(
            output.starts_with("1: "),
            "the line is emitted with a number"
        );
        assert!(
            output.contains("[line truncated]"),
            "the giant line is truncated"
        );
        // Bounded well below the ~10 MiB on disk (per-line cap + marker).
        assert!(
            output.len() < LARGE_LINE_CHARS + 64,
            "output: {} bytes",
            output.len()
        );
    }

    #[tokio::test]
    async fn small_file_with_truncated_line_is_partial_read() {
        let fixture = TestFixture::new();
        let file_path = fixture.create_file("long.txt", &"a".repeat(LARGE_LINE_CHARS + 1));
        let canonical_path = file_path.canonicalize().unwrap();

        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let result = tool
            .execute(json!({ "path": "long.txt" }))
            .await
            .expect("read should succeed");

        let (output, evidence) = read_output(result);
        assert!(output.contains("[line truncated]"), "{output}");
        assert_eq!(evidence.coverage(), ReadCoverage::Partial);
        assert!(
            !fixture.read_tracker.was_fully_read(&canonical_path).await,
            "a hidden long-line tail must not authorize overwrite"
        );
    }

    #[tokio::test]
    async fn repeated_missing_read_reuses_evidence_and_recheck_refreshes() {
        let fixture = TestFixture::new();
        let evidence = PathEvidence::new(&fixture.project_root).unwrap();
        let tool = ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone())
            .with_path_evidence(evidence);

        let first = tool.execute(json!({ "path": "missing.md" })).await;
        assert!(
            first.is_err(),
            "the first miss must keep normal failure behavior"
        );

        let second = tool
            .execute(json!({ "path": "./missing.md" }))
            .await
            .unwrap();
        let ToolOutput::MissingPathReuse { text } = second else {
            panic!("expected missing-path reuse output");
        };
        assert!(text.contains("[reused missing-path evidence]"));

        fixture.create_file("missing.md", "restored");
        let restored = tool
            .execute(json!({ "path": "missing.md", "recheck": true }))
            .await
            .unwrap();
        assert!(matches!(restored, ToolOutput::Read { .. }));
    }

    #[test]
    fn render_line_window_numbers_lines_and_hints_at_the_rest() {
        let lines = ["alpha", "beta", "gamma"];
        let whole = render_line_window(&lines, 0, 3);
        assert_eq!(whole.text, "1: alpha\n2: beta\n3: gamma\n");
        assert!(!whole.line_truncated && !whole.char_truncated);

        let middle = render_line_window(&lines, 1, 2);
        assert!(middle.text.starts_with("2: beta\n"));
        assert!(
            middle
                .text
                .contains("Showing lines 2-2. Use offset=3 to read more.")
        );
    }

    #[test]
    fn render_line_window_flags_shortened_lines() {
        let long = "x".repeat(LARGE_LINE_CHARS + 10);
        let lines = [long.as_str()];
        assert!(render_line_window(&lines, 0, 1).line_truncated);
    }
}
