//! Capture the exact workspace and toolchain used by verification checks.
//! Keep snapshot collection separate from tool execution and result rendering.

use futures::future::BoxFuture;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

use crate::verification::{
    VerificationBinding, VerificationTerminalReason, VerificationWorkspaceIdentity, command_key,
};
use crate::workspace_trust::WorkspaceTrust;

/// Most files a snapshot reads when it cannot ask Git what changed.
const MAX_LISTED_FILES: usize = 30_000;
/// Larger files are compared by size and change time, not content.
const MAX_HASHED_BYTES: u64 = 16 * 1024 * 1024;

/// How a snapshot learns the state of the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceCapture {
    /// Ask Git, which can run filters that the repository configured.
    Git,
    /// List and read files only. Runs nothing, so it is safe before the
    /// project is trusted, and it works outside a repository.
    FilesOnly,
}

impl From<WorkspaceTrust> for WorkspaceCapture {
    fn from(trust: WorkspaceTrust) -> Self {
        match trust {
            WorkspaceTrust::Trusted => Self::Git,
            WorkspaceTrust::Restricted => Self::FilesOnly,
        }
    }
}

#[derive(Debug)]
pub(in crate::agent) struct WorktreeSnapshot {
    source: WorkspaceCapture,
    files: BTreeMap<String, String>,
}

/// Only the original fingerprints of paths this task changed. Neither the
/// issue text nor a previous verification verdict belongs in this sidecar.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingIssue {
    before: BTreeMap<String, Option<String>>,
}

fn issue_path_key(root: &Path, source: WorkspaceCapture, path: &str, written: &str) -> String {
    let mut key = blake3::Hasher::new();
    key.update(root.as_os_str().as_encoded_bytes());
    key.update(match source {
        WorkspaceCapture::Git => b"\0git\0",
        WorkspaceCapture::FilesOnly => b"\0files\0",
    });
    key.update(path.as_bytes());
    key.update(b"\0");
    key.update(written.as_bytes());
    key.finalize().to_hex().to_string()
}

impl WorktreeSnapshot {
    pub(in crate::agent) fn pending_issue(
        &self,
        root: &Path,
        written: &BTreeMap<String, String>,
    ) -> PendingIssue {
        let before = written
            .iter()
            .map(|(path, fingerprint)| {
                (
                    issue_path_key(root, self.source, path, fingerprint),
                    self.files.get(path).cloned(),
                )
            })
            .collect();
        PendingIssue { before }
    }

    /// Credit only matching written bytes still visible in a fresh capture
    /// of the same workspace under the same trust rules. Never open a path
    /// supplied by a saved session. A reverted clean Git file stays absent.
    pub(in crate::agent) fn restore_issue_edits(
        &mut self,
        root: &Path,
        pending: &PendingIssue,
    ) -> BTreeMap<String, String> {
        let mut written = BTreeMap::new();
        if pending.before.is_empty() {
            return written;
        }
        self.files.retain(|path, current| {
            let key = issue_path_key(root, self.source, path, current);
            let Some(original) = pending.before.get(&key) else {
                return true;
            };
            written.insert(path.clone(), current.clone());
            let Some(original) = original else {
                // A previously clean Git file or a newly created file.
                return false;
            };
            current.clone_from(original);
            true
        });
        written
    }

    pub(super) fn source(&self) -> WorkspaceCapture {
        self.source
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    pub(in crate::agent) fn paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    /// Paths that differ between two snapshots. Git lists only uncommitted
    /// files, so snapshots from different sources say nothing together.
    pub(in crate::agent) fn changed_paths(&self, current: &Self) -> Vec<String> {
        if self.source != current.source {
            return Vec::new();
        }
        self.files
            .keys()
            .chain(current.files.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|path| self.files.get(*path) != current.files.get(*path))
            .cloned()
            .collect()
    }
}

pub(in crate::agent) async fn capture_worktree_snapshot(
    root: &Path,
    capture: WorkspaceCapture,
) -> Option<WorktreeSnapshot> {
    capture_worktree_snapshot_including(root, &[], capture).await
}

/// Fingerprint what a command could change, plus `retained_paths` from an
/// earlier snapshot. `None` when the project cannot be read or is too large.
pub(in crate::agent) async fn capture_worktree_snapshot_including(
    root: &Path,
    retained_paths: &[String],
    capture: WorkspaceCapture,
) -> Option<WorktreeSnapshot> {
    if capture == WorkspaceCapture::Git
        && let Some(snapshot) = capture_git_snapshot(root, retained_paths).await
    {
        return Some(snapshot);
    }
    let retained_paths = retained_paths.to_vec();
    let files = fingerprint_project_files(root, move |_| true, retained_paths, Purpose::Snapshot)
        .await
        .ok()?;
    Some(WorktreeSnapshot {
        source: WorkspaceCapture::FilesOnly,
        files,
    })
}

async fn capture_git_snapshot(root: &Path, retained_paths: &[String]) -> Option<WorktreeSnapshot> {
    let commands: [&[&str]; 3] = [
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            // Snapshot paths start at the project, not at the repository.
            "--relative",
            "-z",
            "HEAD",
            "--",
        ],
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--cached",
            "--name-only",
            "--relative",
            "-z",
            "--",
        ],
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ];
    let mut paths = retained_paths.iter().cloned().collect::<BTreeSet<_>>();
    let mut command_succeeded = false;
    for args in commands {
        let output = git_output(root, args).await.ok()?;
        if !output.status.success() {
            continue;
        }
        command_succeeded = true;
        for raw in output.stdout.split(|byte| *byte == 0) {
            if !raw.is_empty() {
                paths.insert(std::str::from_utf8(raw).ok()?.to_string());
            }
        }
    }
    if !command_succeeded {
        return None;
    }

    let root = root.to_path_buf();
    let files = tokio::task::spawn_blocking(move || {
        ProjectFiles::new(&root)?.fingerprints(paths, Purpose::Snapshot)
    })
    .await
    .ok()?
    .ok()?;
    Some(WorktreeSnapshot {
        source: WorkspaceCapture::Git,
        files,
    })
}

pub(in crate::agent) fn capture_verification_workspace_binding<'a>(
    root: &'a Path,
    command_cwd: &'a Path,
    command: &'a str,
    capture: WorkspaceCapture,
) -> BoxFuture<'a, VerificationBinding> {
    // Workspace capture has several process and filesystem await points. Box
    // that state machine so it does not inflate every caller all the way up to
    // the long-lived agent turn future.
    Box::pin(async move {
        match capture_verification_workspace_identity(root, command_cwd, command, capture).await {
            Ok(identity) => match identity.digest() {
                Ok(digest) => VerificationBinding::Bound {
                    digest,
                    identity: Box::new(identity),
                },
                Err(_) => VerificationBinding::Blocked {
                    reason: VerificationTerminalReason::EnvironmentBlocked,
                },
            },
            Err(_) => VerificationBinding::Blocked {
                reason: VerificationTerminalReason::EnvironmentBlocked,
            },
        }
    })
}

pub(crate) async fn capture_verification_workspace_identity(
    root: &Path,
    command_cwd: &Path,
    command: &str,
    capture: WorkspaceCapture,
) -> Result<VerificationWorkspaceIdentity, std::io::Error> {
    let project_root = tokio::fs::canonicalize(root).await?;
    let command_cwd = tokio::fs::canonicalize(command_cwd).await?;
    require_project_path(&project_root, &command_cwd)?;
    let mut group = InputGroup {
        command,
        peers: Vec::new(),
    };
    let inputs = workspace_inputs(root, &project_root, &mut group, capture).await?;
    bind_inputs(&project_root, &command_cwd, command, inputs).await
}

/// Current inputs for one trusted Finish preview at a canonical project root.
/// Never share observations between previews, check launches or delivery.
#[derive(Debug)]
pub(crate) struct VerificationPreview<'a> {
    root: &'a Path,
    commands: Vec<&'a str>,
    first: tokio::sync::OnceCell<(WorkspaceInputs, Vec<&'a str>)>,
}

impl<'a> VerificationPreview<'a> {
    /// Start a fresh preview for these commands at the canonical project root.
    pub(crate) fn new(root: &'a Path, commands: Vec<&'a str>) -> Self {
        Self {
            root,
            commands,
            first: tokio::sync::OnceCell::new(),
        }
    }

    /// Bind one command to its current inputs for the duration of this preview.
    ///
    /// # Errors
    /// Returns an error if the workspace or command inputs cannot be inspected.
    pub(crate) async fn identity(
        &self,
        command: &'a str,
    ) -> std::io::Result<VerificationWorkspaceIdentity> {
        // Only file selection may be shared. Always fingerprint this
        // command's configuration, environment and actual executables.
        let (inputs, peers) = self
            .first
            .get_or_try_init(|| async {
                let mut group = InputGroup {
                    command,
                    peers: self.commands.clone(),
                };
                let inputs =
                    workspace_inputs(self.root, self.root, &mut group, WorkspaceCapture::Git)
                        .await?;
                Ok::<_, std::io::Error>((inputs, group.peers))
            })
            .await?;
        if peers.contains(&command) {
            bind_inputs(self.root, self.root, command, inputs.clone()).await
        } else {
            capture_verification_workspace_identity(
                self.root,
                self.root,
                command,
                WorkspaceCapture::Git,
            )
            .await
        }
    }
}

/// Commands remain equivalent only if every current path is included or
/// excluded for both. In particular a command can name a new data file or
/// documentation change even when its saved inputs matched another check.
struct InputGroup<'a> {
    command: &'a str,
    peers: Vec<&'a str>,
}

impl InputGroup<'_> {
    fn includes(&mut self, path: &str, relevant: fn(&str, &str) -> bool) -> bool {
        let included = relevant(path, self.command);
        self.peers
            .retain(|peer| *peer == self.command || relevant(path, peer) == included);
        included
    }
}

async fn workspace_inputs(
    root: &Path,
    project_root: &Path,
    group: &mut InputGroup<'_>,
    capture: WorkspaceCapture,
) -> std::io::Result<WorkspaceInputs> {
    if capture == WorkspaceCapture::Git
        && let Some(checkout) = git_checkout(root).await
    {
        git_workspace_inputs(checkout, project_root, group).await
    } else {
        // Without Git the filesystem walk applies one command's filter.
        group.peers.retain(|peer| *peer == group.command);
        let inputs = capture_unversioned_inputs(project_root, group.command).await?;
        let input_digest = digest_serializable(&inputs)?;
        Ok(WorkspaceInputs {
            repository_root: None,
            worktree_root: project_root.to_owned(),
            head_oid: None,
            index_digest: blake3::hash(&[]).to_hex().to_string(),
            tracked_worktree_digest: input_digest,
            untracked_inputs: inputs,
        })
    }
}

async fn bind_inputs(
    project_root: &Path,
    command_cwd: &Path,
    command: &str,
    inputs: WorkspaceInputs,
) -> std::io::Result<VerificationWorkspaceIdentity> {
    let WorkspaceInputs {
        repository_root,
        worktree_root,
        head_oid,
        index_digest,
        tracked_worktree_digest,
        untracked_inputs,
    } = inputs;
    let environment = verification_environment();
    let command_config = verification_command_config(project_root, command_cwd, command).await?;
    let command_fingerprint = digest_serializable(&(command_key(command), command_config))?;
    let toolchain = verification_toolchain_fingerprint(project_root, command_cwd, command).await?;
    let toolchain_environment_fingerprint = digest_serializable(&(environment, toolchain))?;

    Ok(VerificationWorkspaceIdentity {
        repository_root,
        worktree_root: worktree_root.to_string_lossy().into_owned(),
        project_root: project_root.to_string_lossy().into_owned(),
        head_oid,
        index_digest,
        // A missing file today can match a file the old input policy omitted.
        // Version the file comparison itself so Finish, cross-run comparisons
        // and shared jobs all invalidate older results, even in a clean tree.
        tracked_worktree_digest: digest_serializable(&(
            "bonsai:verification:workspace-inputs:v3",
            tracked_worktree_digest,
        ))?,
        untracked_inputs,
        command_cwd: command_cwd.to_string_lossy().into_owned(),
        command_fingerprint,
        toolchain_environment_fingerprint,
    })
}

#[derive(Debug, Clone)]
struct WorkspaceInputs {
    repository_root: Option<String>,
    worktree_root: PathBuf,
    head_oid: Option<String>,
    index_digest: String,
    tracked_worktree_digest: String,
    untracked_inputs: BTreeMap<String, String>,
}

// The Finish fixture runs on a current-thread test runtime.
#[cfg(test)]
thread_local! {
    pub(crate) static GIT_INPUT_CAPTURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

async fn git_workspace_inputs(
    checkout: GitCheckout,
    project_root: &Path,
    group: &mut InputGroup<'_>,
) -> Result<WorkspaceInputs, std::io::Error> {
    #[cfg(test)]
    GIT_INPUT_CAPTURES.set(GIT_INPUT_CAPTURES.get() + 1);
    let worktree_root = tokio::fs::canonicalize(checkout.worktree).await?;
    let repository_root = match checkout.common {
        Some(path) => tokio::fs::canonicalize(path)
            .await
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
        None => None,
    };
    let head_oid = checkout.head;
    let (index_args, tracked_args) = verification_diff_args(head_oid.is_some());
    // Only inputs a check can observe participate, so a documentation-only
    // edit cannot invalidate evidence the binding model already treats as
    // irrelevant for untracked inputs.
    let index_paths = relevant_changed_paths(project_root, group, true, head_oid.is_some()).await?;
    let tracked_paths =
        relevant_changed_paths(project_root, group, false, head_oid.is_some()).await?;
    let index_digest = match &index_paths {
        Some(paths) => tracked_inputs_digest(project_root, index_args, paths).await?,
        None => git_digest(project_root, index_args).await?,
    };
    let tracked_worktree_digest = match &tracked_paths {
        Some(paths) => tracked_inputs_digest(project_root, tracked_args, paths).await?,
        None => git_digest(project_root, tracked_args).await?,
    };
    let untracked_inputs =
        capture_git_untracked_inputs(project_root, group, tracked_paths.as_deref()).await?;
    Ok(WorkspaceInputs {
        repository_root,
        worktree_root,
        head_oid,
        index_digest,
        tracked_worktree_digest,
        untracked_inputs,
    })
}

fn verification_environment() -> BTreeMap<&'static str, String> {
    let mut environment = BTreeMap::new();
    for name in [
        "CI",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "CC",
        "CFLAGS",
        "CXX",
        "CXXFLAGS",
        "GOENV",
        "RUSTFLAGS",
        "RUSTDOCFLAGS",
        "RUSTC_WRAPPER",
        "RUSTUP_TOOLCHAIN",
        "NODE_ENV",
        "PYTHONPATH",
        "VIRTUAL_ENV",
        "GOFLAGS",
        "PATH",
    ] {
        if let Some(value) = std::env::var_os(name) {
            environment.insert(name, value.to_string_lossy().into_owned());
        }
    }
    environment
}

fn verification_diff_args(has_head: bool) -> (&'static [&'static str], &'static [&'static str]) {
    if has_head {
        (
            &[
                "diff",
                "--relative",
                "--no-ext-diff",
                "--no-textconv",
                "--cached",
                "--binary",
                "HEAD",
                "--",
            ],
            &[
                "diff",
                "--relative",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                "HEAD",
                "--",
            ],
        )
    } else {
        (
            &[
                "diff",
                "--relative",
                "--no-ext-diff",
                "--no-textconv",
                "--cached",
                "--binary",
                "--",
            ],
            &[
                "diff",
                "--relative",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                "--",
            ],
        )
    }
}

async fn verification_command_config(
    root: &Path,
    command_cwd: &Path,
    command: &str,
) -> std::io::Result<BTreeMap<String, String>> {
    const INPUTS: &[&str] = &[
        ".bonsai/config.toml",
        ".cargo/config",
        ".cargo/config.toml",
        ".npmrc",
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain",
        "rust-toolchain.toml",
        "package.json",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "bun.lock",
        "bun.lockb",
        "tsconfig.json",
        "pyproject.toml",
        "requirements.txt",
        "requirements-dev.txt",
        "pytest.ini",
        ".pytest.ini",
        "pytest.toml",
        ".pytest.toml",
        "setup.cfg",
        "tox.ini",
        "uv.lock",
        "poetry.lock",
        "go.mod",
        "go.sum",
        "go.work",
        "go.work.sum",
    ];
    let root = root.to_path_buf();
    let cwd = command_cwd
        .strip_prefix(&root)
        .map_err(std::io::Error::other)?
        .to_path_buf();
    let command = command_key(command);
    tokio::task::spawn_blocking(move || {
        let mut files = ProjectFiles::new(&root)?;
        let mut inputs = BTreeMap::new();
        for (scope, base) in [("project", Path::new("")), ("cwd", cwd.as_path())] {
            for path in INPUTS {
                if scope == "cwd" && cwd.as_os_str().is_empty() {
                    if let Some(value) = inputs.get(&format!("project:{path}")).cloned() {
                        inputs.insert(format!("cwd:{path}"), value);
                    }
                    continue;
                }
                if let Some(value) = files.fingerprint(&base.join(path), Purpose::Input)? {
                    // Preserve existing bindings for regular configuration files.
                    let digest = value
                        .strip_prefix("file:")
                        .and_then(|v| v.split_once(':'))
                        .map_or(value.as_str(), |(_, hash)| hash);
                    inputs.insert(format!("{scope}:{path}"), digest.to_owned());
                }
            }
        }
        // Cargo merges configuration from every ancestor of the invocation
        // directory, including ignored files. The endpoints are covered above.
        if cwd.components().nth(1).is_some()
            && verification_command_programs(&command)
                .iter()
                .any(|program| {
                    Path::new(program)
                        .file_stem()
                        .is_some_and(|name| name == "cargo")
                })
        {
            for (depth, base) in cwd.ancestors().skip(1).enumerate() {
                if base.as_os_str().is_empty() {
                    break;
                }
                for name in [".cargo/config", ".cargo/config.toml"] {
                    if let Some(value) = files.fingerprint(&base.join(name), Purpose::Input)? {
                        inputs.insert(format!("ancestor:{depth}:{name}"), value);
                    }
                }
            }
        }
        inputs.insert("command".to_string(), command);
        Ok(inputs)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Cap on the pathspec bytes passed to one Git invocation. Beyond it the
/// digest falls back to the path-blind diff, which can only over-invalidate.
const MAX_TRACKED_PATHSPEC_BYTES: usize = 32 * 1024;

/// Digest standing in for "no changed input a check can observe".
const NO_RELEVANT_TRACKED_INPUTS: &str = "bonsai:verification:no-relevant-tracked-inputs:v1";

/// Digest the changed tracked inputs of one diff scope, restricted to the
/// paths a check can observe.
async fn tracked_inputs_digest(
    worktree_root: &Path,
    diff_args: &[&str],
    paths: &[String],
) -> Result<String, std::io::Error> {
    if paths.is_empty() {
        return Ok(NO_RELEVANT_TRACKED_INPUTS.to_string());
    }
    let pathspec_bytes = paths.iter().map(|path| path.len() + 1).sum::<usize>();
    if pathspec_bytes > MAX_TRACKED_PATHSPEC_BYTES {
        return git_digest(worktree_root, diff_args).await;
    }
    let mut args = vec!["--literal-pathspecs"];
    args.extend(diff_args.iter().copied());
    args.extend(paths.iter().map(String::as_str));
    git_digest(worktree_root, &args).await
}

/// Changed tracked paths of one diff scope that a check can observe.
///
/// `None` means the scope could not be described safely — a path outside
/// UTF-8 would be silently rewritten by a lossy conversion — so the caller
/// falls back to the path-blind diff.
async fn relevant_changed_paths(
    worktree_root: &Path,
    group: &mut InputGroup<'_>,
    cached: bool,
    head_present: bool,
) -> Result<Option<Vec<String>>, std::io::Error> {
    let mut args = vec![
        "diff",
        "--relative",
        "--name-only",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
    ];
    if cached {
        args.push("--cached");
    }
    if head_present {
        args.push("HEAD");
    }
    args.push("--");
    let raw = git_bytes(worktree_root, &args).await?;
    let mut paths = Vec::new();
    for raw_path in raw.split(|byte| *byte == 0) {
        if raw_path.is_empty() {
            continue;
        }
        let Ok(path) = std::str::from_utf8(raw_path) else {
            return Ok(None);
        };
        if group.includes(path, tracked_change_is_relevant) {
            paths.push(path.to_owned());
        }
    }
    paths.sort_unstable();
    paths.dedup();
    Ok(Some(paths))
}

/// Whether a tracked change can change a check outcome.
///
/// Versioned content participates unless it is documentation prose: an
/// extensionless `Makefile` or a `fixtures/` input can change a result, while
/// `docs/timing.md` cannot. Known build inputs always participate, so prose
/// that is also an input (`requirements.txt`) is never dropped.
fn tracked_change_is_relevant(path: &str, command: &str) -> bool {
    is_relevant_verification_input(path, command) || !is_documentation_path(path)
}

/// Documentation prose: prose-only extensions and documentation directories.
fn is_documentation_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let trimmed = normalized.trim_start_matches("./");
    let in_documentation_directory = trimmed
        .split('/')
        .rev()
        .skip(1)
        .any(|segment| matches!(segment, "docs" | "doc" | "documentation"));
    let documentation_extension = normalized.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(
            extension,
            "md" | "markdown" | "mdx" | "rst" | "adoc" | "asciidoc" | "org" | "tex"
        )
    });
    let stems = [normalized.as_str(), trimmed];
    let documentation_stem = stems.iter().any(|stem| {
        matches!(
            stem.rsplit_once('/').map_or(*stem, |(_, name)| name),
            "readme"
                | "changelog"
                | "changes"
                | "contributing"
                | "license"
                | "licence"
                | "notice"
                | "authors"
                | "code_of_conduct"
        )
    });
    in_documentation_directory || documentation_extension || documentation_stem
}

/// In the absence of a known check, keep unknown source and input types
/// eligible for verification while excluding ordinary prose.
pub(crate) fn is_potential_verification_input(path: &str) -> bool {
    is_relevant_verification_input(path, "")
        || !(is_plain_text(path) || is_documentation_path(path))
}

fn is_plain_text(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
}

pub(in crate::agent) fn is_relevant_verification_input(path: &str, command: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let file_name = normalized.rsplit('/').next().unwrap_or_default();
    verification_config_file(file_name)
        || normalized.starts_with("src/")
        || normalized.starts_with("test/")
        || normalized.starts_with("tests/")
        || normalized.starts_with("fixtures/")
        || normalized.starts_with("__fixtures__/")
        || normalized.starts_with("snapshots/")
        || normalized.starts_with("__snapshots__/")
        || normalized.starts_with("golden/")
        || normalized.starts_with("testdata/")
        || normalized.starts_with("test-data/")
        || normalized.starts_with("spec/")
        || normalized.starts_with("benches/")
        || normalized.starts_with("examples/")
        || normalized.starts_with("assets/")
        || normalized.contains("/fixtures/")
        || normalized.contains("/snapshots/")
        || normalized.contains("/__snapshots__/")
        || normalized.contains("/testdata/")
        || file_name
            .rsplit_once('.')
            .is_some_and(|(_, extension)| verification_extension(extension))
        // A test can read a new data file without naming it on the command
        // line. Bind text data like tracked changes, but don't turn a plain
        // note into a reason to start checking an otherwise unchecked task.
        || (!command.is_empty() && is_plain_text(&normalized) && !is_documentation_path(&normalized))
        || command_mentions_path(command, &normalized)
}

// A module can change a check even outside conventional source directories.
// Include all source formats supported by symbol search as well as common
// inputs to other toolchains. Keep data formats scoped to named manifests.
fn verification_extension(extension: &str) -> bool {
    // Match source extensions like symbol search, keeping the exact path as the key.
    let lowercase = extension
        .bytes()
        .any(|byte| byte.is_ascii_uppercase())
        .then(|| extension.to_ascii_lowercase());
    let extension = lowercase.as_deref().unwrap_or(extension);
    crate::symbol::SYMBOL_EXTENSIONS.contains(&extension)
        || matches!(
            extension,
            "c" | "cc" | "cpp" | "cxx" | "cppm" | "cmake" | "mk"
        )
        || matches!(
            extension,
            "h" | "hh" | "hpp" | "hxx" | "inl" | "ipp" | "tpp"
        )
        || matches!(extension, "m" | "mm" | "swift")
        || matches!(extension, "java" | "kt" | "kts" | "proto" | "sql")
        || matches!(extension, "pl" | "pm" | "t" | "lua" | "tcl" | "awk" | "jq")
        || matches!(extension, "rb" | "rake" | "gemspec" | "ru")
        || matches!(extension, "sh" | "bash" | "bats" | "zsh" | "ksh" | "fish")
        || matches!(extension, "ps1" | "psm1" | "cmd" | "bat")
        || matches!(extension, "php" | "phpt" | "phtml")
        || matches!(
            extension,
            "cs" | "csx" | "fs" | "fsi" | "fsx" | "vb" | "razor" | "cshtml"
        )
        || matches!(
            extension,
            "csproj" | "fsproj" | "vbproj" | "sln" | "slnx" | "slnf" | "props" | "targets"
        )
}

fn verification_config_file(file_name: &str) -> bool {
    matches!(
        file_name,
        "Cargo.toml"
            | "Cargo.lock"
            | "package.json"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "pnpm-workspace.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "jsconfig.json"
            | "deno.json"
            | "deno.jsonc"
            | "deno.lock"
            | "pyproject.toml"
            | "requirements.txt"
            | "requirements-dev.txt"
            | "pytest.ini"
            | ".pytest.ini"
            | "pytest.toml"
            | ".pytest.toml"
            | "setup.cfg"
            | "tox.ini"
            | "uv.lock"
            | "poetry.lock"
            | "go.mod"
            | "go.sum"
            | "go.work"
            | "go.work.sum"
            | "rust-toolchain"
            | "rust-toolchain.toml"
            | "Makefile"
            | "makefile"
            | "GNUmakefile"
            | "Justfile"
            | "justfile"
            | "Rakefile"
            | "Gemfile"
            | "Gemfile.lock"
            | ".ruby-version"
            | "Dockerfile"
            | "Containerfile"
            | "CMakeLists.txt"
            | "CMakePresets.json"
            | "meson.build"
            | "meson_options.txt"
            | "build.ninja"
            | "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "settings.gradle.kts"
            | "pom.xml"
            | "composer.json"
            | "composer.lock"
            | "phpunit.xml"
            | "phpunit.xml.dist"
            | "global.json"
            | "packages.lock.json"
            | "NuGet.Config"
            | "nuget.config"
            | "mix.exs"
            | "Package.swift"
            | "BUILD"
            | "BUILD.bazel"
            | "WORKSPACE"
            | "WORKSPACE.bazel"
    ) || (file_name.starts_with("tsconfig.") && file_name.ends_with(".json"))
}

fn command_mentions_path(command: &str, path: &str) -> bool {
    let path = path.trim_start_matches("./");
    command.split_whitespace().any(|word| {
        let word = word.trim_matches(|character: char| "'\";,&|()".contains(character));
        let word = word
            .split_once('=')
            .map_or(word, |(_, value)| value)
            .trim_start_matches("./");
        word == path
    })
}

async fn capture_git_untracked_inputs(
    worktree_root: &Path,
    group: &mut InputGroup<'_>,
    changed: Option<&[String]>,
) -> Result<BTreeMap<String, String>, std::io::Error> {
    let mut git_command = tokio::process::Command::new("git");
    git_command
        // The index mode identifies tracked links, including clean ones,
        // without statting every tracked file. -t distinguishes untracked
        // names from index records even when a name contains a tab.
        .args([
            "ls-files",
            "--others",
            "--cached",
            "--stage",
            "--exclude-standard",
            "-t",
            "-z",
        ])
        .current_dir(worktree_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::process_group::configure(&mut git_command);
    let mut child = git_command.spawn()?;
    let mut guard = crate::process_group::ProcessGroupGuard::new(child.id());
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("Git stdout pipe was unavailable"))?;
    let mut stdout = tokio::io::BufReader::new(stdout);
    let mut paths = BTreeSet::new();
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let read = stdout.read_until(0, &mut raw).await?;
        if read == 0 {
            break;
        }
        if raw.last() == Some(&0) {
            raw.pop();
        }
        if raw.is_empty() {
            continue;
        }
        let path = if let Some(path) = raw.strip_prefix(b"? ") {
            path
        } else {
            let at = raw
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or_else(|| std::io::Error::other("invalid Git index entry"))?;
            if !raw
                .get(2..at)
                .is_some_and(|mode| mode.starts_with(b"120000 "))
            {
                continue;
            }
            &raw[at + 1..]
        };
        let path = std::str::from_utf8(path).map_err(std::io::Error::other)?;
        if group.includes(path, is_relevant_verification_input) {
            paths.insert(path.to_string());
        }
    }
    let status = child.wait().await?;
    guard.disarm();
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "Git exited with status {status}"
        )));
    }
    let root = worktree_root.to_path_buf();
    let changed = changed
        .ok_or_else(|| std::io::Error::other("unrepresentable changed paths"))?
        .to_vec();
    tokio::task::spawn_blocking(move || {
        let mut files = ProjectFiles::new(&root)?;
        // An unstaged regular-file-to-link replacement still has its old
        // index mode. Include these targets as well.
        for path in changed {
            if let Some(file) = files.path(Path::new(&path))?
                && std::fs::symlink_metadata(file).is_ok_and(|m| m.is_symlink())
            {
                paths.insert(path);
            }
        }
        files.fingerprints(paths, Purpose::Input)
    })
    .await
    .map_err(std::io::Error::other)?
}

async fn capture_unversioned_inputs(
    root: &Path,
    command: &str,
) -> Result<BTreeMap<String, String>, std::io::Error> {
    let command = command.to_string();
    fingerprint_project_files(
        root,
        move |path| is_relevant_verification_input(path, &command),
        Vec::new(),
        Purpose::Input,
    )
    .await
}

/// Fingerprint the project files that `wanted` accepts, and `retained_paths`,
/// by reading them. Ignored files are left out and no program is started.
///
/// # Errors
///
/// Fails when the project cannot be listed or has over [`MAX_LISTED_FILES`]
/// such files.
async fn fingerprint_project_files(
    root: &Path,
    wanted: impl Fn(&str) -> bool + Send + 'static,
    retained_paths: Vec<String>,
    purpose: Purpose,
) -> Result<BTreeMap<String, String>, std::io::Error> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut paths = retained_paths.into_iter().collect::<BTreeSet<_>>();
        list_project_files(&root, wanted, &mut paths)?;
        let mut files = ProjectFiles::new(&root)?;
        files.limit_hash_size = true;
        files.fingerprints(paths, purpose)
    })
    .await
    .map_err(std::io::Error::other)?
}

fn list_project_files(
    root: &Path,
    wanted: impl Fn(&str) -> bool,
    paths: &mut BTreeSet<String>,
) -> Result<(), std::io::Error> {
    // A repository says which folders hold build output. Elsewhere only the
    // usual names can tell.
    let in_repository = root
        .ancestors()
        .any(|directory| directory.join(".git").exists());
    let walk_root = root.to_path_buf();
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .follow_links(false)
        .filter_entry(move |entry| {
            let Ok(relative) = entry.path().strip_prefix(&walk_root) else {
                return true;
            };
            // Its own ignore file only counts inside a repository.
            if relative == Path::new(crate::tool::saved_output::FOLDER) {
                false
            } else if in_repository {
                entry.file_name() != ".git"
            } else {
                !generated_path(relative)
            }
        });
    for entry in builder.build() {
        let entry = entry.map_err(|error| std::io::Error::other(error.to_string()))?;
        if !entry
            .file_type()
            .is_some_and(|kind| kind.is_file() || kind.is_symlink())
        {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let path = relative
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 project path"))?
            .to_string();
        #[cfg(windows)]
        let path = path.replace('\\', "/");
        if wanted(&path) {
            paths.insert(path);
        }
        if paths.len() > MAX_LISTED_FILES {
            return Err(std::io::Error::other("too many project files to compare"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Snapshot,
    Input,
}

fn require_project_path(root: &Path, path: &Path) -> std::io::Result<()> {
    if path.starts_with(root) {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "verification input outside the project",
        ))
    }
}

/// Read only within one canonical project. Retained names can outlive a
/// directory that has since been replaced by a link. Sorted siblings share
/// a parent lookup, and actual file opens do not follow links on Unix.
struct ProjectFiles {
    root: PathBuf,
    parent: Option<(PathBuf, PathBuf)>,
    limit_hash_size: bool,
}

impl ProjectFiles {
    fn new(root: &Path) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            parent: None,
            limit_hash_size: false,
        })
    }

    fn path(&mut self, relative: &Path) -> std::io::Result<Option<PathBuf>> {
        let Some(name) = relative.file_name() else {
            return Err(std::io::Error::other("missing project file name"));
        };
        let parent = relative.parent().unwrap_or_else(|| Path::new(""));
        if parent.as_os_str().is_empty() {
            return Ok(Some(self.root.join(name)));
        }
        if let Some((cached, resolved)) = &self.parent
            && cached == parent
        {
            return Ok(Some(resolved.join(name)));
        }
        let resolved = match self.root.join(parent).canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        require_project_path(&self.root, &resolved)?;
        let file = resolved.join(name);
        self.parent = Some((parent.to_owned(), resolved));
        Ok(Some(file))
    }

    fn fingerprints(
        &mut self,
        paths: BTreeSet<String>,
        purpose: Purpose,
    ) -> std::io::Result<BTreeMap<String, String>> {
        let mut files = BTreeMap::new();
        for path in paths {
            let relative = Path::new(&path);
            if !relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                if purpose == Purpose::Snapshot {
                    continue;
                }
                return Err(std::io::Error::other("invalid project path"));
            }
            let fingerprint = match self.fingerprint(relative, purpose) {
                Ok(Some(value)) => value,
                Ok(None) => "missing".to_owned(),
                Err(_) if purpose == Purpose::Snapshot => "unavailable".to_owned(),
                Err(error) => return Err(error),
            };
            files.insert(path, fingerprint);
        }
        Ok(files)
    }

    fn fingerprint(
        &mut self,
        relative: &Path,
        purpose: Purpose,
    ) -> std::io::Result<Option<String>> {
        let Some(path) = self.path(relative)? else {
            return Ok(None);
        };
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            // A link itself belongs to the project. Its target might not.
            // A snapshot still records retargeting. An unverifiable check
            // input cannot support a cached pass, even if the link is stable.
            let target = std::fs::read_link(&path)?;
            let link = blake3::hash(target.as_os_str().as_encoded_bytes());
            let contents = path.canonicalize().and_then(|resolved| {
                require_project_path(&self.root, &resolved)?;
                let metadata = std::fs::symlink_metadata(&resolved)?;
                if !metadata.is_file() {
                    return Err(std::io::Error::other("non-regular verification input"));
                }
                fingerprint_known_file(&self.root, &resolved, &metadata, self.limit_hash_size)
            });
            return match contents {
                Ok(value) => Ok(Some(format!("link:{link}:{value}"))),
                Err(_) if purpose == Purpose::Snapshot => Ok(Some(format!("link:{link}"))),
                Err(error) => Err(error),
            };
        }
        if metadata.is_file() {
            return fingerprint_known_file(&self.root, &path, &metadata, self.limit_hash_size)
                .map(Some);
        }
        if purpose == Purpose::Snapshot {
            return Ok(Some("other".to_string()));
        }
        Err(std::io::Error::other("non-regular verification input"))
    }
}

/// Open a file within a canonical project directory. Unix checks every
/// component relative to an open directory without following links.
///
/// # Errors
/// Returns an error if the path escapes the root or cannot be opened.
pub(crate) fn open_project_file(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        let relative = path.strip_prefix(root).map_err(std::io::Error::other)?;
        crate::tool::open_checkpoint_file(root, relative)
            .map_err(std::io::Error::other)?
            .ok_or_else(|| std::io::Error::other("project file disappeared"))
    }
    #[cfg(not(unix))]
    {
        let resolved = path.canonicalize()?;
        require_project_path(&root.canonicalize()?, &resolved)?;
        std::fs::File::open(resolved)
    }
}

/// A metadata hint. Cache it only if [`settled`] can verify change time.
pub(super) fn change_stamp(metadata: &std::fs::Metadata) -> String {
    format!("{}:{}", metadata.len(), executable_change_stamp(metadata))
}

/// A second write within one clock tick keeps the stamp. Remember only files
/// that have been left alone for longer than that. This reads the same clock as
/// the stamp: `cp -p` and `tar` give a file written just now an old
/// modification time.
pub(super) fn settled(metadata: &std::fs::Metadata) -> bool {
    last_change(metadata)
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age > std::time::Duration::from_secs(1))
}

#[cfg(unix)]
fn last_change(metadata: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    use std::os::unix::fs::MetadataExt;

    let seconds = u64::try_from(metadata.ctime()).ok()?;
    let nanos = u32::try_from(metadata.ctime_nsec()).ok()?;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(seconds, nanos))
}

#[cfg(not(unix))]
fn last_change(_metadata: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    // An overwrite can restore the old mtime. Without a separate change
    // clock, never reuse cached project bytes or verification hashes.
    None
}

/// Content hash of a regular file, reused while its change stamp stays the
/// same: a snapshot before and after every command must not reread them all.
fn fingerprint_known_file(
    root: &Path,
    path: &Path,
    metadata: &std::fs::Metadata,
    limit_hash_size: bool,
) -> std::io::Result<String> {
    type Known = std::collections::HashMap<PathBuf, (String, String)>;
    static KNOWN: std::sync::OnceLock<std::sync::Mutex<Known>> = std::sync::OnceLock::new();

    if !metadata.is_file() {
        return Err(std::io::Error::other("non-regular verification input"));
    }
    let stamp = change_stamp(metadata);
    if metadata.len() > MAX_HASHED_BYTES && limit_hash_size {
        return Ok(format!("stamp:{stamp}"));
    }
    let known = KNOWN.get_or_init(Default::default);
    if let Ok(known) = known.lock()
        && let Some((seen, fingerprint)) = known.get(path)
        && *seen == stamp
    {
        return Ok(fingerprint.clone());
    }
    let mut file = open_project_file(root, path)?;
    let mut hasher = blake3::Hasher::new();
    let length = std::io::copy(&mut file, &mut hasher)?;
    let fingerprint = format!("file:{length}:{}", hasher.finalize());
    if settled(metadata)
        && let Ok(mut known) = known.lock()
    {
        known.insert(path.to_path_buf(), (stamp, fingerprint.clone()));
    }
    Ok(fingerprint)
}

fn generated_path(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some(".git" | ".venv" | "__pycache__" | "build" | "dist" | "node_modules" | "target")
        )
    })
}

async fn verification_toolchain_fingerprint(
    root: &Path,
    command_cwd: &Path,
    command: &str,
) -> std::io::Result<BTreeMap<String, String>> {
    let mut tools = BTreeMap::new();
    for program in verification_command_programs(command) {
        let fingerprint = match resolve_executable(command_cwd, &program).await {
            Some(path) => {
                // Installed toolchains may be outside the project. A local
                // script cannot turn that exception into a link escape.
                let canonical = tokio::fs::canonicalize(&path).await?;
                if path.starts_with(root) {
                    require_project_path(root, &canonical)?;
                }
                let digest = if canonical.starts_with(root) {
                    let root = root.to_path_buf();
                    let file = canonical.clone();
                    tokio::task::spawn_blocking(move || {
                        let metadata = std::fs::symlink_metadata(&file)?;
                        fingerprint_known_file(&root, &file, &metadata, false)
                    })
                    .await
                    .map_err(std::io::Error::other)??
                } else {
                    fingerprint_executable(&canonical).await
                };
                format!("{}:{digest}", canonical.to_string_lossy())
            }
            None => "unresolved".to_string(),
        };
        tools.insert(program, fingerprint);
    }
    Ok(tools)
}

async fn fingerprint_executable(path: &Path) -> String {
    type CacheKey = (PathBuf, u64, String);
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<CacheKey, String>>,
    > = std::sync::OnceLock::new();

    let metadata = match tokio::fs::metadata(path).await {
        Ok(metadata) if metadata.is_file() && settled(&metadata) => metadata,
        _ => return fingerprint_path(path).await,
    };
    let key = (
        path.to_path_buf(),
        metadata.len(),
        executable_change_stamp(&metadata),
    );
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(cache) = cache.lock()
        && let Some(fingerprint) = cache.get(&key)
    {
        return fingerprint.clone();
    }

    let fingerprint = fingerprint_path(path).await;
    if let Ok(mut cache) = cache.lock() {
        cache.insert(key, fingerprint.clone());
    }
    fingerprint
}

#[cfg(unix)]
fn executable_change_stamp(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;

    format!(
        "{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec()
    )
}

#[cfg(not(unix))]
fn executable_change_stamp(metadata: &std::fs::Metadata) -> String {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn verification_command_programs(command: &str) -> BTreeSet<String> {
    let analysis = crate::tool::analyze_bash_command(command);
    // Permission strings join the words for display. Splitting them again
    // would fingerprint ./Program for a tool in "./Program Files/...".
    let mut programs: BTreeSet<_> = analysis
        .simple_commands()
        .iter()
        .filter_map(|simple| command_program(simple.arguments.iter().map(String::as_str)))
        .collect();
    if analysis.is_opaque() || analysis.simple_commands().is_empty() {
        // Keep the previous best-effort coverage for unparsed shell syntax.
        programs.extend(analysis.permission_commands().iter().filter_map(|segment| {
            command_program(
                segment
                    .split_whitespace()
                    .map(|word| word.trim_matches(['(', ')', '\'', '"']))
                    .filter(|word| !word.is_empty()),
            )
        }));
    }
    programs
}

fn command_program<'a>(words: impl Iterator<Item = &'a str>) -> Option<String> {
    let words = words.collect::<Vec<_>>();
    let mut index = 0;
    while words.get(index).is_some_and(|word| shell_assignment(word)) {
        index += 1;
    }
    if words.get(index) == Some(&"env") {
        index += 1;
        while let Some(word) = words.get(index) {
            if *word == "--" {
                index += 1;
                break;
            }
            if matches!(*word, "-u" | "--unset" | "-C" | "--chdir") {
                index = index.saturating_add(2);
                continue;
            }
            if word.starts_with('-') || shell_assignment(word) {
                index += 1;
                continue;
            }
            break;
        }
    }
    while matches!(words.get(index), Some(&"command" | &"exec")) {
        index += 1;
    }
    words.get(index).map(|program| program.to_string())
}

fn shell_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|character| character == '_' || character.is_ascii_alphanumeric())
    })
}

async fn resolve_executable(command_cwd: &Path, program: &str) -> Option<PathBuf> {
    if Path::new(program).is_absolute() || program.contains(['/', '\\']) {
        return executable_in(command_cwd, program).await;
    }
    let search_path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&search_path) {
        if let Some(candidate) = executable_in(&directory, program).await {
            return Some(candidate);
        }
    }
    None
}

async fn executable_in(directory: &Path, program: &str) -> Option<PathBuf> {
    let candidate = directory.join(program);
    match tokio::fs::symlink_metadata(&candidate).await {
        Ok(meta) if !cfg!(windows) || !meta.is_dir() => return Some(candidate),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    // A Windows shell can run cargo.exe as cargo. Try it before searching
    // the next PATH entry, without replacing an explicit extension.
    if !cfg!(windows)
        || program.is_empty()
        || program.ends_with(['/', '\\', '.'])
        || candidate.extension().is_some()
    {
        return None;
    }
    let binary = candidate.with_extension("exe");
    let metadata = tokio::fs::symlink_metadata(&binary).await.ok()?;
    (!metadata.is_dir()).then_some(binary)
}

async fn fingerprint_path(path: &Path) -> String {
    let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return "missing".to_string();
        }
        Err(_) => return "unreadable".to_string(),
    };
    if metadata.file_type().is_symlink() {
        let target = tokio::fs::read_link(path)
            .await
            .map(|target| target.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unreadable".to_string());
        let resolved = match tokio::fs::canonicalize(path).await {
            Ok(resolved) => resolved,
            Err(_) => return format!("link:{target}:missing-target"),
        };
        let resolved_metadata = match tokio::fs::metadata(&resolved).await {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return format!("link:{target}:non-regular-target"),
            Err(_) => return format!("link:{target}:unreadable-target"),
        };
        return format!(
            "link:{target}:{}:{}",
            resolved_metadata.len(),
            fingerprint_regular_file(&resolved).await,
        );
    }
    if metadata.is_file() {
        return fingerprint_regular_file(path).await;
    }
    "other".to_string()
}

async fn fingerprint_regular_file(path: &Path) -> String {
    let metadata = match tokio::fs::metadata(path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return "non-regular-file".to_string(),
        Err(_) => return "unreadable-file".to_string(),
    };
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(_) => return "unreadable-file".to_string(),
    };
    let mut hasher = blake3::Hasher::new();
    // Keep the read buffer off the async state machine's stack. This helper is
    // nested under the already-large agent turn future, so an inline 64 KiB
    // array can push ordinary debug/test threads over their stack limit.
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        match file.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buffer[..read]);
            }
            Err(_) => return "unreadable-file".to_string(),
        }
    }
    format!("file:{}:{}", metadata.len(), hasher.finalize())
}

#[derive(Debug)]
struct GitCheckout {
    worktree: PathBuf,
    common: Option<PathBuf>,
    head: Option<String>,
}

// Query one checkout per binding. Even a nested project must use the
// current worktree's HEAD and its repository's common directory.
async fn git_checkout(root: &Path) -> Option<GitCheckout> {
    let output = git_output(
        root,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-common-dir",
            "--verify",
            "--quiet",
            "HEAD",
        ],
    )
    .await
    .ok()?;
    if output.stdout.is_empty() {
        return None;
    }
    if let Ok(text) = std::str::from_utf8(&output.stdout)
        && let Some(records) = text.strip_suffix('\n')
    {
        let mut lines = records.split('\n');
        if let (Some(worktree), Some(common), head, None) =
            (lines.next(), lines.next(), lines.next(), lines.next())
            && !worktree.is_empty()
            && !common.is_empty()
            && (output.status.success() && head.is_some()
                || output.status.code() == Some(1) && head.is_none())
        {
            // --git-common-dir can be relative to the directory passed to Git.
            return Some(GitCheckout {
                worktree: PathBuf::from(worktree),
                common: Some(root.join(common)),
                head: head.map(str::to_owned),
            });
        }
    }

    // Filenames can contain newlines. Ask for each path separately when
    // we cannot identify the record boundaries in a combined response.
    let worktree = crate::util::git::worktree_root(root).await.ok()?;
    let common = crate::util::git::common_dir(&worktree).await;
    let head = git_stdout(&worktree, &["rev-parse", "--verify", "HEAD"])
        .await
        .ok()
        .map(|oid| oid.trim().to_owned());
    Some(GitCheckout {
        worktree,
        common,
        head,
    })
}

fn digest_serializable(value: &impl serde::Serialize) -> Result<String, std::io::Error> {
    serde_json::to_vec(value)
        .map(|encoded| blake3::hash(&encoded).to_hex().to_string())
        .map_err(std::io::Error::other)
}

pub(super) async fn git_stdout(root: &Path, args: &[&str]) -> Result<String, std::io::Error> {
    String::from_utf8(git_bytes(root, args).await?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

async fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, std::io::Error> {
    let output = git_output(root, args).await?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

async fn git_output(root: &Path, args: &[&str]) -> Result<std::process::Output, std::io::Error> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(args)
        .current_dir(root)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::process_group::configure(&mut command);
    let child = command.spawn()?;
    let mut guard = crate::process_group::ProcessGroupGuard::new(child.id());
    let output = child.wait_with_output().await?;
    guard.disarm();
    Ok(output)
}

async fn git_digest(root: &Path, args: &[&str]) -> Result<String, std::io::Error> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(args)
        .current_dir(root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::process_group::configure(&mut command);
    let mut child = command.spawn()?;
    let mut guard = crate::process_group::ProcessGroupGuard::new(child.id());
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("Git stdout pipe was unavailable"))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = stdout.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let status = child.wait().await?;
    guard.disarm();
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "Git exited with status {status}"
        )));
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(root: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("run git");
        assert!(status.success());
    }

    #[test]
    fn verification_programs_preserve_paths_with_spaces() {
        let windows = "C:/Program Files (x86)/Tools/check.exe";
        for command in [
            format!(r#""{windows}" test"#),
            format!("env -u TMP '{windows}' test"),
            format!("env 'LABEL=two words' '{windows}' test"),
        ] {
            assert_eq!(
                verification_command_programs(&command),
                BTreeSet::from([windows.to_string()]),
                "{command}"
            );
        }
        assert_eq!(
            verification_command_programs(
                r#"./verify\ suite test && printf "%s" "$('./helper tool' test)""#
            ),
            BTreeSet::from([
                "./verify suite".into(),
                "printf".into(),
                "./helper tool".into()
            ])
        );
    }

    #[tokio::test]
    async fn verification_programs_track_changes_to_the_quoted_executable() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let tool = root.join("check suite.exe");
        let command = r#"./"check suite.exe" test"#;
        std::fs::write(&tool, "first").unwrap();
        let first = verification_toolchain_fingerprint(&root, &root, command)
            .await
            .unwrap();
        std::fs::write(root.join("check"), "unrelated").unwrap();
        assert_eq!(
            first,
            verification_toolchain_fingerprint(&root, &root, command)
                .await
                .unwrap()
        );
        std::fs::write(&tool, "second").unwrap();
        assert_ne!(
            first,
            verification_toolchain_fingerprint(&root, &root, command)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn verification_native_executable_suffix_is_only_a_fallback() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let tool = root.join("check suite");
        let binary = root.join("check suite.exe");
        std::fs::write(&binary, "executable").unwrap();

        // Both explicit paths are local. Only Windows infers the extension.
        for program in ["./check suite", tool.to_str().unwrap()] {
            assert_eq!(
                resolve_executable(root, program).await.as_deref(),
                cfg!(windows).then_some(binary.as_path()),
                "{program}"
            );
        }
        assert_eq!(
            resolve_executable(root, "./check suite.exe").await.as_ref(),
            Some(&binary)
        );
        std::fs::write(&tool, "script").unwrap();
        assert_eq!(
            resolve_executable(root, "./check suite").await.as_ref(),
            Some(&tool)
        );
        for name in ["check.cmd", "check.exe", "check.py"] {
            std::fs::write(root.join(format!("{name}.exe")), "unrelated").unwrap();
            assert_eq!(resolve_executable(root, &format!("./{name}")).await, None);
        }
    }

    #[test]
    fn verification_input_relevance_keeps_build_files_and_fixtures() {
        for relevant in [
            "Makefile",
            "justfile",
            "CMakeLists.txt",
            "fixtures/expected.json",
            "tests/data/sample.bin",
            "snapshots/run.snap",
            "src/main.rs",
            "Cargo.lock",
        ] {
            assert!(
                is_relevant_verification_input(relevant, "cargo test --locked"),
                "{relevant} must stay a verification input"
            );
            assert!(tracked_change_is_relevant(relevant, "cargo test --locked"));
        }
        for documentation in ["docs/timing.md", "README.md", "CHANGELOG.md"] {
            assert!(!tracked_change_is_relevant(
                documentation,
                "cargo test --locked"
            ));
        }
        assert!(!is_relevant_verification_input(
            "scratch-notes.md",
            "cargo test --locked"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_identity_keeps_the_exact_checkout_path() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let repository = base.join("project");
        let sibling = base.join("task");
        for root in [&repository, &sibling] {
            std::fs::create_dir(root).unwrap();
            run_git(root, &["init", "-q"]);
            run_git(root, &["config", "user.email", "test@example.com"]);
            run_git(root, &["config", "user.name", "Test"]);
        }
        let project = repository.join("module");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("input.py"), "pass\n").unwrap();
        async fn capture(root: &Path) -> VerificationWorkspaceIdentity {
            capture_verification_workspace_identity(
                root,
                root,
                "python3 input.py",
                WorkspaceCapture::Git,
            )
            .await
            .unwrap()
        }
        let unborn = capture(&project).await;
        assert_eq!(unborn.head_oid, None);
        run_git(&repository, &["add", "module"]);
        run_git(&repository, &["commit", "-qm", "initial"]);
        let primary = capture(&project).await;
        assert!(primary.head_oid.is_some());
        assert_eq!(primary.repository_root, unborn.repository_root);
        assert_eq!(
            primary.repository_root.as_deref(),
            repository.join(".git").to_str()
        );

        // The trimmed spelling is another repository with an unborn HEAD.
        for name in ["task ", "task\n "] {
            let path = base.join(name);
            let detached = [
                "worktree",
                "add",
                "-q",
                "--detach",
                path.to_str().unwrap(),
                "HEAD",
            ];
            run_git(&repository, &detached);
            let member = path.join("module");
            let linked = capture(&member).await;
            assert_eq!(linked.worktree_root, path.to_string_lossy());
            assert_eq!(linked.repository_root, primary.repository_root);
            assert_eq!(linked.head_oid, primary.head_oid);
        }
    }

    #[tokio::test]
    async fn verification_identity_distinguishes_index_and_untracked_inputs() {
        let root = tempfile::tempdir().expect("temp repository");
        run_git(root.path(), &["init", "-q"]);
        run_git(root.path(), &["config", "user.email", "test@example.com"]);
        run_git(root.path(), &["config", "user.name", "Test"]);
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("manifest");
        run_git(root.path(), &["add", "Cargo.toml"]);
        run_git(root.path(), &["commit", "-qm", "initial"]);

        let clean = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        std::fs::write(root.path().join("input.rs"), "untracked").expect("untracked input");
        let untracked = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(clean, untracked);

        run_git(root.path(), &["add", "input.rs"]);
        let indexed = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(untracked, indexed);

        std::fs::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = []\n",
        )
        .expect("dirty tracked manifest");
        let dirty = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(indexed, dirty, "equal HEAD must not hide tracked dirt");
    }

    #[test]
    fn language_inputs_include_modules_and_project_manifests() {
        for path in [
            "lib/total.mjs",
            "lib/total.cjs",
            "lib/total.mts",
            "lib/total.cts",
            "types/total.pyi",
            "pnpm-workspace.yaml",
            "tsconfig.build.json",
            "lib/total.rb",
            "tasks/check.rake",
            "app.gemspec",
            "Gemfile.lock",
            "include/total.hh",
            "include/total.hxx",
            "Labels.m",
            "Labels.mm",
            "lib/ExportId.pm",
            "bin/export.pl",
            "t/export.t",
            "window.lua",
            "cache.tcl",
            "bytes.awk",
            "enabled.jq",
            "cmake/checks.cmake",
            "total.bash",
            "scripts/test.ps1",
            "total.zsh",
            "app/Total.php",
            "composer.lock",
            "phpunit.xml.dist",
            "app/Total.cs",
            "app/Total.fs",
            "app/Total.vb",
            "Suite.sln",
            "app/Total.csproj",
            "app/Total.fsproj",
            "app/Total.vbproj",
            "Directory.Packages.props",
            "Directory.Build.targets",
            "global.json",
        ] {
            assert!(is_relevant_verification_input(path, "./check"), "{path}");
        }
        for path in ["manual.md", "notes.json", "logs/other.lock", "total.rb.bak"] {
            assert!(!is_relevant_verification_input(path, "./check"), "{path}");
        }
    }

    #[test]
    fn language_inputs_keep_mixed_case_source_extensions() {
        for path in [
            r"Price Rules\Export.Py",
            "lib/Tax Rules.JS",
            "tools/Build.PS1",
            "tools/Check.CmD",
            "tools/Setup.BAT",
            "app/Total.CsProj",
            "docs/example/Calc.CS",
        ] {
            assert!(is_relevant_verification_input(path, "./check"), "{path}");
            assert!(tracked_change_is_relevant(path, "./check"), "{path}");
        }
        for path in ["manual.MD", "notes.JSON", "lib/Tax Rules.JS.bak"] {
            assert!(!is_relevant_verification_input(path, "./check"), "{path}");
        }
    }

    async fn check_text_input_identity(mode: WorkspaceCapture) {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("app");
        std::fs::create_dir_all(project.join("docs")).unwrap();
        std::fs::create_dir(project.join("dist")).unwrap();
        if mode == WorkspaceCapture::Git {
            run_git(root.path(), &["init", "-q"]);
            std::fs::write(project.join(".gitignore"), "dist/\n").unwrap();
        }
        let capture = || {
            capture_verification_workspace_identity(
                &project,
                &project,
                "python3 -B -m unittest",
                mode,
            )
        };
        let empty = capture().await.unwrap();
        std::fs::write(project.join("docs/usage.txt"), "prose").unwrap();
        std::fs::write(project.join("dist/generated.txt"), "build").unwrap();
        std::fs::write(root.path().join("other.txt"), "sibling").unwrap();
        assert_eq!(empty, capture().await.unwrap());
        let marker = project.join("cli.txt");
        std::fs::write(&marker, "cli-ready").unwrap();
        let passing = capture().await.unwrap();
        assert!(
            !empty.same_files(&passing),
            "missing and fixed inputs differ"
        );
        std::fs::write(&marker, "broken-cli").unwrap();
        assert!(!passing.same_files(&capture().await.unwrap()));
        std::fs::write(&marker, "cli-ready").unwrap();
        assert_eq!(passing, capture().await.unwrap());
        std::fs::remove_file(marker).unwrap();
        assert_eq!(empty, capture().await.unwrap());

        // Before #409 an indirect cli.txt read left no trace. Reconstruct
        // that saved pass with the original digests for a clean project.
        let mut legacy = passing;
        assert!(legacy.untracked_inputs.remove("cli.txt").is_some());
        legacy.tracked_worktree_digest = match mode {
            WorkspaceCapture::Git => NO_RELEVANT_TRACKED_INPUTS.into(),
            WorkspaceCapture::FilesOnly => digest_serializable(&legacy.untracked_inputs).unwrap(),
        };
        assert_ne!(legacy, empty, "Finish must invalidate a pre-upgrade pass");
        assert!(
            !legacy.same_files(&empty),
            "do not mix runs across policies"
        );
        assert_ne!(legacy.digest().unwrap(), empty.digest().unwrap());
    }

    #[tokio::test]
    async fn text_input_identity_includes_untracked_git_data() {
        check_text_input_identity(WorkspaceCapture::Git).await;
    }

    #[tokio::test]
    async fn text_input_identity_includes_data_without_git() {
        check_text_input_identity(WorkspaceCapture::FilesOnly).await;
    }

    #[test]
    fn text_input_identity_preserves_prose_and_explicit_inputs() {
        assert!(!is_potential_verification_input("notes.txt"));
        assert!(!is_relevant_verification_input("docs/usage.txt", "./test"));
        assert!(is_relevant_verification_input(
            "docs/usage.txt",
            "./test docs/usage.txt"
        ));
        assert!(is_relevant_verification_input(
            "docs/requirements.txt",
            "./test"
        ));
        assert!(is_relevant_verification_input("data/codes.TXT", "./test"));
    }

    async fn check_language_inputs(mode: WorkspaceCapture) {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Example Project");
        std::fs::create_dir_all(project.join("lib")).unwrap();
        std::fs::create_dir(project.join("dist")).unwrap();
        if mode == WorkspaceCapture::Git {
            run_git(root.path(), &["init", "-q"]);
            std::fs::write(project.join(".gitignore"), "dist/\n").unwrap();
        }
        let capture =
            || capture_verification_workspace_identity(&project, &project, "./check", mode);
        let module = project.join("lib/total.mjs");
        std::fs::write(&module, "before").unwrap();
        let before = capture().await.unwrap();
        assert_eq!(
            before.repository_root.is_some(),
            mode == WorkspaceCapture::Git
        );
        std::fs::write(root.path().join("other.mjs"), "sibling").unwrap();
        std::fs::write(project.join("dist/bundle.mjs"), "compiled").unwrap();
        std::fs::write(project.join("dist/Generated.JS"), "ignored").unwrap();
        std::fs::write(project.join("README.md"), "prose").unwrap();
        assert_eq!(before, capture().await.unwrap());

        std::fs::write(&module, "after").unwrap();
        let after = capture().await.unwrap();
        assert_ne!(
            before.digest().unwrap(),
            after.digest().unwrap(),
            "{mode:?}"
        );
        assert!(after.untracked_inputs.contains_key("lib/total.mjs"));

        let relative = "lib/Tax Rules.JS";
        let rules = project.join(relative);
        std::fs::write(&rules, "module.exports = 42;\r\n").unwrap();
        let passing = capture().await.unwrap();
        std::fs::write(&rules, "module.exports = 43;\r\n").unwrap();
        assert!(!passing.same_files(&capture().await.unwrap()), "{mode:?}");

        // A v2 pass omitted the module, so deleting it could appear unchanged.
        let mut legacy = passing;
        assert!(legacy.untracked_inputs.remove(relative).is_some());
        let old_digest = match mode {
            WorkspaceCapture::Git => NO_RELEVANT_TRACKED_INPUTS.into(),
            WorkspaceCapture::FilesOnly => digest_serializable(&legacy.untracked_inputs).unwrap(),
        };
        legacy.tracked_worktree_digest =
            digest_serializable(&("bonsai:verification:workspace-inputs:v2", old_digest)).unwrap();
        assert!(!legacy.same_files(&after), "invalidate a v2 pass");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../other.mjs", project.join("redirect.mjs")).unwrap();
            assert!(capture().await.is_err());
        }
    }

    #[tokio::test]
    async fn language_inputs_bind_untracked_git_files() {
        check_language_inputs(WorkspaceCapture::Git).await;
    }

    #[tokio::test]
    async fn language_inputs_bind_files_outside_git() {
        check_language_inputs(WorkspaceCapture::FilesOnly).await;
    }

    #[tokio::test]
    async fn verification_identity_ignores_unrelated_untracked_notes() {
        let root = tempfile::tempdir().expect("temp repository");
        run_git(root.path(), &["init", "-q"]);
        run_git(root.path(), &["config", "user.email", "test@example.com"]);
        run_git(root.path(), &["config", "user.name", "Test"]);
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("manifest");
        run_git(root.path(), &["add", "Cargo.toml"]);
        run_git(root.path(), &["commit", "-qm", "initial"]);

        let clean = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        std::fs::write(root.path().join("scratch-notes.md"), "not a test input")
            .expect("unrelated note");
        let with_note = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;

        assert_eq!(clean, with_note);
    }

    #[tokio::test]
    async fn verification_identity_ignores_tracked_documentation() {
        let root = tempfile::tempdir().expect("temp repository");
        run_git(root.path(), &["init", "-q"]);
        run_git(root.path(), &["config", "user.email", "test@example.com"]);
        run_git(root.path(), &["config", "user.name", "Test"]);
        std::fs::create_dir_all(root.path().join("docs")).expect("docs directory");
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("manifest");
        std::fs::write(root.path().join("docs/guide.md"), "prose\n").expect("docs page");
        run_git(root.path(), &["add", "Cargo.toml", "docs/guide.md"]);
        run_git(root.path(), &["commit", "-qm", "initial"]);

        let clean = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        std::fs::write(root.path().join("docs/guide.md"), "revised prose\n")
            .expect("dirty tracked documentation");
        let with_docs = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        assert_eq!(
            clean, with_docs,
            "documentation prose cannot change a cargo test outcome"
        );

        std::fs::write(root.path().join("lib.rs"), "pub fn f() {}\n").expect("source input");
        let with_source = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(with_docs, with_source, "source inputs stay invalidating");

        run_git(root.path(), &["add", "lib.rs"]);
        run_git(root.path(), &["commit", "-qm", "source"]);
        std::fs::write(root.path().join("Makefile"), "test:\n\tcargo test\n").expect("makefile");
        run_git(root.path(), &["add", "Makefile"]);
        run_git(root.path(), &["commit", "-qm", "makefile"]);
        let with_makefile = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        std::fs::write(
            root.path().join("Makefile"),
            "test:\n\tcargo test --locked\n",
        )
        .expect("dirty build file");
        let with_dirty_makefile = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(
            with_makefile, with_dirty_makefile,
            "an extensionless build file stays an input"
        );
    }

    #[tokio::test]
    async fn nested_cargo_checks_bind_ignored_intermediate_config() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let member = root.join("crates/member");
        let config = root.join("crates/.cargo");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(root.join(".gitignore"), ".cargo/").unwrap();
        run_git(root, &["init", "-q"]);
        for name in ["config", "config.toml"] {
            let path = config.join(name);
            for mode in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
                let capture =
                    || capture_verification_workspace_binding(root, &member, "cargo check", mode);
                std::fs::write(&path, "[build]\njobs = 1\n").unwrap();
                let first = capture().await;
                std::fs::write(&path, "[build]\njobs = 2\n").unwrap();
                let next = capture().await;
                assert!(matches!(first, VerificationBinding::Bound { .. }));
                assert!(matches!(next, VerificationBinding::Bound { .. }));
                assert_ne!(first, next, "{name} must participate in {mode:?}");
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nested_cargo_checks_block_an_external_intermediate_config() {
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = project.path();
        let member = root.join("crates/member");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(other.path().join("config"), "[build]\njobs = 1\n").unwrap();
        std::os::unix::fs::symlink(other.path(), root.join("crates/.cargo")).unwrap();
        run_git(root, &["init", "-q"]);
        for mode in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
            let binding =
                capture_verification_workspace_binding(root, &member, "cargo check", mode).await;
            assert!(matches!(binding, VerificationBinding::Blocked { .. }));
        }
    }

    #[tokio::test]
    async fn python_runner_settings_invalidate_existing_test_evidence() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let command = "python3 -m unittest discover -s tests -v";
        let snapshot = || {
            capture_verification_workspace_binding(root, root, command, WorkspaceCapture::FilesOnly)
        };
        let mut previous = snapshot().await;
        assert!(matches!(previous, VerificationBinding::Bound { .. }));
        let mut missed = Vec::new();
        for marker in ["pytest.ini", ".pytest.ini", "pytest.toml", ".pytest.toml"] {
            std::fs::write(root.join(marker), "").unwrap();
            let current = snapshot().await;
            assert!(matches!(current, VerificationBinding::Bound { .. }));
            if previous == current {
                missed.push(marker);
            }
            previous = current;
        }
        assert!(
            missed.is_empty(),
            "unchanged binding after adding {missed:?}"
        );
    }

    #[tokio::test]
    async fn verification_fingerprints_detect_equal_length_edits_with_restored_mtime() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("check.py");
        let restore = |bytes: &[u8]| {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(bytes).unwrap();
            file.set_modified(std::time::UNIX_EPOCH).unwrap();
        };
        let project_hash =
            || fingerprint_known_file(&root, &path, &path.metadata().unwrap(), false).unwrap();
        restore(b"exit(0)");
        let source = project_hash();
        let executable = fingerprint_executable(&path).await;
        restore(b"exit(1)");
        assert_ne!(source, project_hash());
        assert_ne!(executable, fingerprint_executable(&path).await);
    }

    #[tokio::test]
    async fn verification_identity_supports_unversioned_projects() {
        let root = tempfile::tempdir().expect("temp project");
        std::fs::write(root.path().join("main.py"), "print('first')\n").expect("source");
        let first = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "python -m pytest",
            WorkspaceCapture::Git,
        )
        .await;
        assert!(matches!(first, VerificationBinding::Bound { .. }));

        std::fs::write(root.path().join("main.py"), "print('second')\n").expect("changed source");
        let second = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "python -m pytest",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(first, second);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_tool_rejects_an_external_project_link() {
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = project.path();
        std::fs::write(other.path().join("tool"), "unrelated").unwrap();
        std::os::unix::fs::symlink(other.path().join("tool"), root.join("check")).unwrap();
        for capture in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
            let input =
                capture_verification_workspace_binding(root, root, "./check", capture).await;
            assert!(matches!(input, VerificationBinding::Blocked { .. }));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_tool_fingerprint_never_executes_the_candidate() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("temp project");
        let tool = root.path().join("verify-tool");
        let marker = root.path().join("tool-was-executed");
        std::fs::write(
            &tool,
            format!("#!/bin/sh\ntouch {:?}\n", marker.to_string_lossy()),
        )
        .expect("tool script");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
            .expect("executable tool");

        let first = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "./verify-tool test",
            WorkspaceCapture::Git,
        )
        .await;
        assert!(matches!(first, VerificationBinding::Bound { .. }));
        assert!(
            !marker.exists(),
            "fingerprinting must never execute an unapproved command"
        );

        std::fs::write(&tool, "#!/bin/sh\nexit 2\n").expect("changed tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
            .expect("executable tool");
        let second = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "./verify-tool test",
            WorkspaceCapture::Git,
        )
        .await;
        assert_ne!(first, second, "toolchain changes must alter the binding");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_binding_never_runs_git_external_diff_drivers() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("temp repository");
        run_git(root.path(), &["init", "-q"]);
        run_git(root.path(), &["config", "user.email", "test@example.com"]);
        run_git(root.path(), &["config", "user.name", "Test"]);
        std::fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("manifest");
        run_git(root.path(), &["add", "Cargo.toml"]);
        run_git(root.path(), &["commit", "-qm", "initial"]);

        let marker = root.path().join("external-diff-ran");
        let driver = root.path().join("external-diff");
        std::fs::write(
            &driver,
            format!("#!/bin/sh\ntouch {:?}\n", marker.to_string_lossy()),
        )
        .expect("external diff driver");
        std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o755))
            .expect("executable driver");
        run_git(
            root.path(),
            &[
                "config",
                "diff.external",
                driver.to_str().expect("utf-8 driver path"),
            ],
        );
        std::fs::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = []\n",
        )
        .expect("dirty manifest");

        let binding = capture_verification_workspace_binding(
            root.path(),
            root.path(),
            "cargo test --locked",
            WorkspaceCapture::Git,
        )
        .await;

        assert!(matches!(binding, VerificationBinding::Bound { .. }));
        assert!(
            !marker.exists(),
            "workspace fingerprinting must disable Git external diff execution"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fingerprinting_a_device_symlink_never_reads_the_device() {
        let root = tempfile::tempdir().expect("temp project");
        let link = root.path().join("device-link");
        std::os::unix::fs::symlink("/dev/zero", &link).expect("device symlink");

        let fingerprint =
            tokio::time::timeout(std::time::Duration::from_secs(1), fingerprint_path(&link))
                .await
                .expect("device fingerprint must remain bounded");

        assert!(fingerprint.contains("non-regular-target"), "{fingerprint}");
    }

    async fn snapshot(root: &Path, capture: WorkspaceCapture) -> WorktreeSnapshot {
        capture_worktree_snapshot(root, capture)
            .await
            .expect("workspace snapshot")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn snapshots_keep_links_and_retained_paths_inside_the_project() {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        let outside = fixture.path().join("other");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        run_git(&root, &["init", "-q"]);
        let external = outside.join("data.rs");
        let local = root.join("data.rs");
        std::fs::write(&external, "private").unwrap();
        std::fs::write(&local, "before").unwrap();
        symlink("../other/data.rs", root.join("external.rs")).unwrap();
        symlink("data.rs", root.join("alias.rs")).unwrap();
        symlink("../other", root.join("old")).unwrap();
        let retained = [
            "old/data.rs".to_string(),
            "../other/data.rs".to_string(),
            external.to_str().unwrap().to_string(),
        ];
        for capture in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
            let before = capture_worktree_snapshot_including(&root, &retained, capture)
                .await
                .unwrap();
            assert_eq!(before.source(), capture);
            assert!(before.contains("external.rs"));
            assert!(!before.contains(&retained[1]));
            assert!(!before.contains(&retained[2]));
            let digest = blake3::hash(&std::fs::read(&external).unwrap()).to_string();
            assert!(before.files.values().all(|value| !value.contains(&digest)));
            std::fs::write(&external, format!("outside {capture:?}")).unwrap();
            let after = capture_worktree_snapshot_including(&root, &retained, capture)
                .await
                .unwrap();
            assert!(before.changed_paths(&after).is_empty());

            std::fs::write(&local, format!("inside {capture:?}")).unwrap();
            let changed = capture_worktree_snapshot_including(&root, &retained, capture)
                .await
                .unwrap();
            assert_eq!(after.changed_paths(&changed), ["alias.rs", "data.rs"]);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_follows_only_in_scope_inputs_even_when_links_are_tracked() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outside = tempfile::tempdir().unwrap();
        run_git(root, &["init", "-q"]);
        run_git(root, &["config", "user.email", "test@example.com"]);
        run_git(root, &["config", "user.name", "Test"]);
        std::fs::write(root.join(".gitignore"), "payload\n").unwrap();
        std::fs::write(root.join("payload"), "first").unwrap();
        symlink("payload", root.join("input.rs")).unwrap();
        symlink(outside.path(), root.join("notes.md")).unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-qm", "links"]);
        let binding =
            |capture| capture_verification_workspace_binding(root, root, "./check", capture);
        for capture in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
            let before = binding(capture).await;
            assert!(matches!(before, VerificationBinding::Bound { .. }));
            std::fs::write(root.join("payload"), format!("second {capture:?}")).unwrap();
            let after = binding(capture).await;
            assert!(matches!(after, VerificationBinding::Bound { .. }));
            assert_ne!(before, after);
        }

        let external = outside.path().join("other");
        std::fs::write(&external, "private").unwrap();
        std::fs::remove_file(root.join("input.rs")).unwrap();
        symlink(&external, root.join("input.rs")).unwrap();
        for tracked in [false, true] {
            if tracked {
                run_git(root, &["add", "input.rs"]);
                run_git(root, &["commit", "-qm", "redirect"]);
            }
            for capture in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
                assert!(matches!(
                    binding(capture).await,
                    VerificationBinding::Blocked { .. }
                ));
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verification_blocks_external_config_ancestors_and_working_directories() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("config.toml"), "private").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join(".cargo")).unwrap();
        run_git(root.path(), &["init", "-q"]);
        for capture in [WorkspaceCapture::FilesOnly, WorkspaceCapture::Git] {
            let bound = capture_verification_workspace_binding(
                root.path(),
                root.path(),
                "./check",
                capture,
            )
            .await;
            assert!(matches!(bound, VerificationBinding::Blocked { .. }));
        }
        std::fs::remove_file(root.path().join(".cargo")).unwrap();
        let bound = capture_verification_workspace_binding(
            root.path(),
            outside.path(),
            "./check",
            WorkspaceCapture::FilesOnly,
        )
        .await;
        assert!(matches!(bound, VerificationBinding::Blocked { .. }));
    }

    #[tokio::test]
    async fn file_snapshots_find_shell_edits_and_skip_ignored_files() {
        let root = tempfile::tempdir().expect("temp repository");
        let root = root.path();
        run_git(root, &["init", "-q"]);
        for (path, text) in [
            (".gitignore", "target/\n"),
            ("edited.py", "one\n"),
            ("rewritten.py", "same\n"),
            ("deleted.py", "gone\n"),
        ] {
            std::fs::write(root.join(path), text).expect("project file");
        }
        std::fs::create_dir_all(root.join("target")).expect("ignored folder");
        let before = snapshot(root, WorkspaceCapture::FilesOnly).await;

        std::fs::write(root.join("edited.py"), "two\n").expect("edit");
        // `sed -i` replaces every file it reads, matched or not.
        std::fs::write(root.join("copy"), "same\n").expect("copy");
        std::fs::rename(root.join("copy"), root.join("rewritten.py")).expect("replace");
        std::fs::remove_file(root.join("deleted.py")).expect("delete");
        std::fs::write(root.join("added.py"), "new\n").expect("add");
        std::fs::write(root.join("target/out"), "built\n").expect("ignored file");
        run_git(root, &["add", "."]);
        let after = snapshot(root, WorkspaceCapture::FilesOnly).await;

        assert_eq!(
            before.changed_paths(&after),
            ["added.py", "deleted.py", "edited.py"]
        );
    }

    #[tokio::test]
    async fn snapshots_work_outside_a_repository() {
        let root = tempfile::tempdir().expect("temp project");
        let root = root.path();
        std::fs::create_dir_all(root.join("node_modules/dep")).expect("dependencies");
        std::fs::write(root.join("main.js"), "1\n").expect("source");
        let before = snapshot(root, WorkspaceCapture::Git).await;
        std::fs::write(root.join("main.js"), "2\n").expect("edit");
        std::fs::write(root.join("node_modules/dep/index.js"), "x\n").expect("install");
        let after = snapshot(root, WorkspaceCapture::Git).await;
        assert_eq!(before.changed_paths(&after), ["main.js"]);

        run_git(root, &["init", "-q"]);
        let versioned = snapshot(root, WorkspaceCapture::Git).await;
        assert!(
            after.changed_paths(&versioned).is_empty(),
            "a new repository is not an edit of every file"
        );
    }

    #[tokio::test]
    async fn git_snapshots_name_files_from_the_project_folder() {
        let repository = tempfile::tempdir().expect("temp repository");
        let project = repository.path().join("app");
        std::fs::create_dir_all(&project).expect("project folder");
        std::fs::write(project.join("main.py"), "1\n").expect("source");
        std::fs::write(repository.path().join("other.py"), "1\n").expect("neighbour");
        run_git(repository.path(), &["init", "-q"]);
        run_git(
            repository.path(),
            &["config", "user.email", "test@example.com"],
        );
        run_git(repository.path(), &["config", "user.name", "Test"]);
        run_git(repository.path(), &["add", "."]);
        run_git(repository.path(), &["commit", "-qm", "initial"]);

        std::fs::write(project.join("main.py"), "2\n").expect("first edit");
        let before = snapshot(&project, WorkspaceCapture::Git).await;
        std::fs::write(project.join("main.py"), "3\n").expect("second edit");
        std::fs::write(repository.path().join("other.py"), "2\n").expect("outside edit");
        let after = snapshot(&project, WorkspaceCapture::Git).await;

        assert_eq!(before.changed_paths(&after), ["main.py"]);
    }
}
