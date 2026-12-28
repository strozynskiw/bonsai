//! Turn-scoped, descriptor-relative access to explicitly attached Plan docs.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::File;
use std::future::Future;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use nix::dir::Dir;
use nix::fcntl::{AtFlags, OFlag, open, openat};
use nix::sys::stat::{Mode, SFlag, fstat, fstatat};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::schema::{
    bounded_integer_property, closed_object, parse_args, path_property, string_enum_property,
    string_property,
};
use super::{ParallelPolicy, Tool, ToolEffectPolicy, ToolExecutionContext, ToolOutput, output};

const DIRECTORY: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);
const READ: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_NONBLOCK)
    .union(OFlag::O_CLOEXEC);
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SCAN_BYTES: usize = 64 * 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 50_000;
const MAX_SCAN_DEPTH: usize = 64;
const MAX_OUTPUT_CHARS: usize = 20_000;

#[derive(Debug)]
struct AttachedDirectory {
    requested: PathBuf,
    canonical: PathBuf,
    fd: OwnedFd,
}

tokio::task_local! {
    // Like a turn's cancellation scope, this survives awaits and parallel
    // tool calls but is neither persisted nor inherited by spawned agents.
    static ATTACHMENTS: RefCell<Vec<Arc<AttachedDirectory>>>;
}

/// Run a single Plan turn with its own attachments.
pub(crate) async fn during_turn<T>(run: impl Future<Output = T>) -> T {
    ATTACHMENTS.scope(RefCell::default(), run).await
}

/// Advertise the reader only after at least one directory opened successfully.
/// The tool still checks every path against the descriptors at dispatch.
pub(super) fn has_attachment() -> bool {
    ATTACHMENTS
        .try_with(|dirs| !dirs.borrow().is_empty())
        .unwrap_or(false)
}

/// Attach directories named by live human input and report the granted scope.
pub(crate) async fn attach(paths: &[PathBuf]) -> Vec<String> {
    let mut notes = Vec::new();
    for path in paths {
        if ATTACHMENTS
            .try_with(|dirs| dirs.borrow().iter().any(|dir| dir.requested == *path))
            .unwrap_or(true)
        {
            continue;
        }
        let requested = path.clone();
        match tokio::task::spawn_blocking(move || AttachedDirectory::open(requested)).await {
            Ok(Ok(directory)) => {
                ATTACHMENTS.with(|dirs| dirs.borrow_mut().push(Arc::new(directory)));
                notes.push(format!(
                    "Attached documentation directory {path:?} for this turn. Use read_docs directly with this absolute path to list, search, or read the local copy."
                ));
            }
            Ok(Err(error)) => notes.push(format!(
                "Could not attach documentation directory {path:?}: {error:#}"
            )),
            Err(error) => notes.push(format!(
                "Could not attach documentation directory {path:?}: {error}"
            )),
        }
    }
    notes
}

impl AttachedDirectory {
    fn open(requested: PathBuf) -> Result<Self> {
        if requested
            .components()
            .any(|part| part == Component::ParentDir)
        {
            bail!("attach a directory with an absolute path without parent-directory components");
        }
        let canonical = requested
            .canonicalize()
            .context("directory path does not resolve")?;
        let relative = canonical
            .strip_prefix("/")
            .context("expected an absolute directory")?;
        if relative.as_os_str().is_empty() {
            bail!("attach a documentation directory below the filesystem root");
        }
        let filesystem = open(Path::new("/"), DIRECTORY, Mode::empty())?;
        let fd = open_directory(filesystem, relative).context("could not open directory")?;
        Ok(Self {
            requested,
            canonical,
            fd,
        })
    }

    fn relative_path<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.strip_prefix(&self.requested)
            .or_else(|_| path.strip_prefix(&self.canonical))
            .ok()
    }
}

fn open_directory(mut parent: OwnedFd, relative: &Path) -> Result<OwnedFd> {
    for part in relative.components() {
        let Component::Normal(name) = part else {
            bail!("expected a directory path without parent components");
        };
        parent = openat(&parent, name, DIRECTORY, Mode::empty())?;
    }
    Ok(parent)
}

fn entry_type(parent: &impl AsFd, name: &OsStr) -> Result<SFlag> {
    let stat = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    Ok(SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT)
}

fn read_file(parent: &impl AsFd, name: &OsStr, cap: usize) -> Result<Vec<u8>> {
    if entry_type(parent, name)? != SFlag::S_IFREG {
        bail!("expected a regular file inside the attachment");
    }
    let fd = openat(parent, name, READ, Mode::empty())?;
    if SFlag::from_bits_truncate(fstat(&fd)?.st_mode) & SFlag::S_IFMT != SFlag::S_IFREG {
        bail!("expected a regular file inside the attachment");
    }
    let mut bytes = Vec::new();
    File::from(fd).take(cap as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    List,
    Search,
    Read,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    operation: Operation,
    path: PathBuf,
    glob: Option<String>,
    pattern: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

/// List, search, or read text beneath a directory attached by the human.
#[derive(Debug)]
pub(super) struct ReadDocsTool;

#[async_trait]
impl Tool for ReadDocsTool {
    fn name(&self) -> &str {
        "read_docs"
    }

    fn description(&self) -> &str {
        "List or search files, or read a text file, inside a directory the user attached to the current Plan turn. Only use absolute paths under the announced attachment."
    }

    fn effect_policy(&self) -> ToolEffectPolicy {
        ToolEffectPolicy::ReadOnly
    }

    fn parallel_policy(&self) -> ParallelPolicy {
        ParallelPolicy::PathScoped
    }

    fn parameters_schema(&self) -> Value {
        closed_object(
            [
                (
                    "operation",
                    string_enum_property("Read-only operation", &["list", "search", "read"]),
                ),
                (
                    "path",
                    path_property(
                        "Absolute path to the attached directory, a subdirectory, or a file for read",
                    ),
                ),
                (
                    "glob",
                    string_property(
                        "Optional filename glob for list/search, relative to path (e.g. '**/*.md')",
                    ),
                ),
                (
                    "pattern",
                    string_property("Line regex; required for search"),
                ),
                (
                    "offset",
                    bounded_integer_property("Starting line for read (default 1)", Some(1), None),
                ),
                (
                    "limit",
                    bounded_integer_property(
                        "Maximum lines or file matches (default 100, capped at 250)",
                        Some(1),
                        Some(250),
                    ),
                ),
            ],
            &["operation", "path"],
        )
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput> {
        self.inspect(args, CancellationToken::new()).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        context: ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.inspect(args, context.cancellation_token().unwrap_or_default())
            .await
    }
}

impl ReadDocsTool {
    async fn inspect(&self, args: Value, cancel: CancellationToken) -> Result<ToolOutput> {
        let args: Args = parse_args("read_docs", args)?;
        if !args.path.is_absolute()
            || args
                .path
                .components()
                .any(|part| part == Component::ParentDir)
        {
            bail!("read_docs requires an absolute path without parent-directory components");
        }
        let directory = ATTACHMENTS
            .try_with(|dirs| {
                dirs.borrow()
                    .iter()
                    .filter_map(|dir| Some((dir, dir.relative_path(&args.path)?)))
                    .min_by_key(|(_, relative)| relative.components().count())
                    .map(|(dir, _)| Arc::clone(dir))
            })
            .ok()
            .flatten();
        let Some(directory) = directory else {
            bail!(
                "Path is outside this turn's attached documentation directories. Attach one in Plan mode with @{{/absolute/path/to/docs}}."
            );
        };
        tokio::task::spawn_blocking(move || inspect_attachment(&directory, args, &cancel)).await?
    }
}

fn inspect_attachment(
    directory: &AttachedDirectory,
    args: Args,
    cancel: &CancellationToken,
) -> Result<ToolOutput> {
    let relative = directory
        .relative_path(&args.path)
        .context("path is outside the attachment")?;
    let limit = args.limit.unwrap_or(100).clamp(1, 250);
    let text = match args.operation {
        Operation::Read => read_attachment(directory, relative, args.offset, limit)?,
        Operation::List | Operation::Search => {
            let glob = super::search::compile_glob(args.glob.as_deref(), None)?;
            let regex = match args.operation {
                Operation::Search => Some(regex::Regex::new(
                    args.pattern
                        .as_deref()
                        .context("search requires a pattern")?,
                )?),
                _ => None,
            };
            let fd = open_directory(directory.fd.try_clone()?, relative)?;
            let mut scan = Scan::default();
            let query = Query {
                glob,
                regex,
                limit,
                cancel,
            };
            scan.walk(&fd, &args.path, Path::new(""), &query, 0)?;
            if scan.results.is_empty() {
                scan.results.push("No matching files.".to_string());
            }
            if scan.truncated {
                scan.results.push(
                    "[Results limited. Narrow the path or glob to inspect more.]".to_string(),
                );
            }
            scan.results.join("\n")
        }
    };
    let text = output::cap_text(
        text,
        MAX_OUTPUT_CHARS,
        "Narrow the search or use a smaller line limit.",
    );
    Ok(ToolOutput::untrusted_context(
        format!("local documentation {:?}", args.path),
        &text,
    ))
}
fn read_attachment(
    directory: &AttachedDirectory,
    relative: &Path,
    offset: Option<usize>,
    limit: usize,
) -> Result<String> {
    let name = relative.file_name().context("read requires a file path")?;
    let parent = open_directory(
        directory.fd.try_clone()?,
        relative.parent().context("missing parent directory")?,
    )?;
    let bytes = read_file(&parent, name, MAX_FILE_BYTES + 1)?;
    if bytes.contains(&0) {
        bail!("read_docs reads text files only");
    }
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_FILE_BYTES)]);
    let offset = offset.unwrap_or(1).max(1);
    let mut lines = text.lines().enumerate().skip(offset - 1);
    let mut result = String::new();
    for (index, line) in lines.by_ref().take(limit) {
        let line = output::truncate_line(line, output::LARGE_LINE_CHARS);
        let _ = writeln!(result, "{}: {line}", index + 1);
    }
    if lines.next().is_some() {
        let _ = writeln!(
            result,
            "[More lines available. Use offset={}.]",
            offset.saturating_add(limit)
        );
    }
    if bytes.len() > MAX_FILE_BYTES {
        result.push_str("[Only the first 2 MiB of the file can be read.]\n");
    }
    if result.is_empty() {
        result.push_str("No lines at this offset.");
    }
    Ok(result)
}

struct Query<'a> {
    glob: Option<glob::Pattern>,
    regex: Option<regex::Regex>,
    limit: usize,
    cancel: &'a CancellationToken,
}

#[derive(Default)]
struct Scan {
    results: Vec<String>,
    entries: usize,
    bytes: usize,
    truncated: bool,
}

impl Scan {
    fn walk(
        &mut self,
        fd: &OwnedFd,
        base: &Path,
        relative: &Path,
        query: &Query<'_>,
        depth: usize,
    ) -> Result<()> {
        let mut dir = Dir::openat(fd, ".", DIRECTORY, Mode::empty())?;
        for entry in dir.iter() {
            if query.cancel.is_cancelled() {
                bail!("documentation search cancelled");
            }
            if self.results.len() >= query.limit
                || self.entries >= MAX_SCAN_ENTRIES
                || self.bytes >= MAX_SCAN_BYTES
            {
                self.truncated = true;
                break;
            }
            self.entries += 1;
            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let path = relative.join(name);
            match entry_type(fd, name) {
                Ok(SFlag::S_IFDIR) => {
                    if depth == MAX_SCAN_DEPTH {
                        self.truncated = true;
                    } else if let Ok(child) = openat(fd, name, DIRECTORY, Mode::empty()) {
                        self.walk(&child, base, &path, query, depth + 1)?;
                    }
                }
                Ok(SFlag::S_IFREG)
                    if query
                        .glob
                        .as_ref()
                        .is_none_or(|glob| glob.matches_path(&path)) =>
                {
                    self.inspect_file(fd, name, &base.join(path), query);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn inspect_file(&mut self, fd: &OwnedFd, name: &OsStr, absolute: &Path, query: &Query<'_>) {
        let Some(regex) = &query.regex else {
            self.results.push(format!("{absolute:?}"));
            return;
        };
        let cap = MAX_FILE_BYTES.min(MAX_SCAN_BYTES.saturating_sub(self.bytes));
        let Ok(bytes) = read_file(fd, name, cap + 1) else {
            return;
        };
        self.bytes += bytes.len();
        self.truncated |= bytes.len() > cap;
        if bytes.contains(&0) {
            return;
        }
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(cap)]);
        if let Some((index, line)) = text
            .lines()
            .enumerate()
            .find(|(_, line)| regex.is_match(line))
        {
            let line = output::truncate_line(line, 300);
            self.results
                .push(format!("{absolute:?}:{}: {line}", index + 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn attached_docs_can_be_listed_searched_and_read_only_during_the_turn() {
        let parent = tempfile::tempdir().unwrap();
        let docs = parent.path().join("Graph API");
        let page = docs.join("users/list.md");
        std::fs::create_dir_all(page.parent().unwrap()).unwrap();
        std::fs::write(&page, "Microsoft Graph\nGET /users\n").unwrap();

        during_turn(async {
            assert!(
                ReadDocsTool
                    .execute(json!({"operation": "read", "path": page}))
                    .await
                    .is_err()
            );
            assert!(
                attach(std::slice::from_ref(&docs)).await[0]
                    .contains("Attached documentation directory")
            );

            let result = ReadDocsTool
                .execute(json!({"operation": "list", "path": docs, "glob": "**/*.md"}))
                .await
                .unwrap();
            assert!(result.rendered_summary().contains("users/list.md"));
            let result = ReadDocsTool
                .execute(json!({"operation": "search", "path": docs, "pattern": "GET /users"}))
                .await
                .unwrap();
            assert!(
                result
                    .rendered_summary()
                    .contains("list.md\":2: GET /users")
            );
            let ToolOutput::UntrustedContext { content, .. } = ReadDocsTool
                .execute(json!({"operation": "read", "path": page, "offset": 2}))
                .await
                .unwrap()
            else {
                panic!("external file content must be untrusted");
            };
            assert!(content.contains("2: GET /users"));
        })
        .await;

        let error = during_turn(ReadDocsTool.execute(json!({"operation": "read", "path": page})))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("outside this turn"));
    }

    #[tokio::test]
    async fn attached_docs_reject_paths_and_symlinks_outside_the_grant() {
        let parent = tempfile::tempdir().unwrap();
        let docs = parent.path().join("docs");
        let outside = parent.path().join("docs-private");
        std::fs::create_dir(&docs).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.md"), "not attached").unwrap();
        std::os::unix::fs::symlink(&outside, docs.join("linked-dir")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), docs.join("linked.md")).unwrap();

        during_turn(async {
            attach(std::slice::from_ref(&docs)).await;
            for path in [
                outside.join("secret.md"),
                docs.join("../docs-private/secret.md"),
                docs.join("linked-dir/secret.md"),
                docs.join("linked.md"),
            ] {
                assert!(
                    ReadDocsTool
                        .execute(json!({"operation": "read", "path": path}))
                        .await
                        .is_err(),
                    "{path:?}"
                );
            }
            let result = ReadDocsTool
                .execute(json!({"operation": "search", "path": docs, "pattern": "not attached"}))
                .await
                .unwrap();
            assert!(result.rendered_summary().contains("No matching files."));
        })
        .await;
    }
}
