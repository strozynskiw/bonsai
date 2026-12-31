use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;

use crate::tool::credential_reads::CredentialGate;
use crate::tool::output::cap_text;
use crate::tool::schema::{
    boolean_property, bounded_integer_property, closed_object, parse_args, path_property,
    string_enum_property, string_property,
};
use crate::tool::{ParallelPolicy, ProjectPathResolver, Tool, ToolExecutionContext, ToolOutput};

const GIT_TIMEOUT_SECS: u64 = 15;
const MAX_OUTPUT_CHARS: usize = 40_000;

const OPS: &[&str] = &["status", "diff", "log", "blame", "show"];

pub struct GitTool {
    project_root: PathBuf,
    access: GitAccess,
    credentials: CredentialGate,
}

#[derive(Debug, Clone, Copy)]
enum GitAccess {
    Enabled,
    Restricted,
}

impl GitTool {
    pub fn new(project_root: PathBuf) -> Self {
        Self {
            project_root,
            access: GitAccess::Enabled,
            credentials: CredentialGate::default(),
        }
    }

    pub(crate) fn restricted(project_root: PathBuf) -> Self {
        Self {
            project_root,
            access: GitAccess::Restricted,
            credentials: CredentialGate::default(),
        }
    }

    pub(in crate::tool) fn with_credential_gate(mut self, gate: CredentialGate) -> Self {
        self.credentials = gate;
        self
    }
}

/// Read-only git operations the tool supports. Snake-case serde so an invalid
/// `op` is rejected at parse time and the dispatch match stays exhaustive. The
/// model-facing schema enum is still driven by [`OPS`].
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum GitOp {
    Status,
    Diff,
    Log,
    Blame,
    Show,
}

#[derive(Deserialize)]
struct GitArgs {
    op: GitOp,
    /// File path for diff (restrict to file), blame, or log (restrict to file).
    #[serde(default)]
    path: Option<String>,
    /// Commit ref for diff base, show, or log start. Defaults vary per op.
    #[serde(default)]
    target: Option<String>,
    /// Diff the staged index (`--cached`) instead of the working tree. `diff` op only.
    #[serde(default)]
    staged: bool,
    /// For `diff`, show only `--stat` instead of the stat plus patch body.
    #[serde(default)]
    stat_only: bool,
    /// Max commits for log (default 20).
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    20
}

async fn run_git(
    args: &[&str],
    cwd: &Path,
    context: Option<&ToolExecutionContext>,
) -> Result<String> {
    let out = tokio::time::timeout(Duration::from_secs(GIT_TIMEOUT_SECS), async {
        let mut command = crate::util::git::async_inspection_command(cwd);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = command.spawn()?;
        if let Some(context) = context {
            context.sink().command_spawned(context.tool_call_id());
        }
        child.wait_with_output().await
    })
    .await
    .map_err(|_| anyhow::anyhow!("git timed out after {GIT_TIMEOUT_SECS}s"))??;

    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    if !out.status.success() {
        anyhow::bail!(git_failure_message(&stdout, &stderr, out.status));
    }

    Ok(stdout)
}

fn git_failure_message(stdout: &str, stderr: &str, status: ExitStatus) -> String {
    let mut message = format!("git failed with {status}");
    let stdout = stdout.trim_end();
    if !stdout.is_empty() {
        message.push_str("\nstdout:\n");
        message.push_str(stdout);
    }
    let stderr = stderr.trim_end();
    if !stderr.is_empty() {
        message.push_str("\nstderr:\n");
        message.push_str(stderr);
    }
    message
}

/// A bare "no diff" misleads the model right after it creates a project: `git
/// diff` never shows untracked files, and (without `--cached`) hides staged
/// ones. On a freshly-scaffolded project every file is untracked, so the diff
/// is empty even though the model just wrote the whole app — it then puzzles
/// over the "empty"/"stale" diff instead of moving on. When the
/// diff comes back empty, name where the changes actually are.
async fn empty_diff_message(
    root: &Path,
    staged: bool,
    scoped_path: Option<&str>,
    scoped_ref: bool,
    context: Option<&ToolExecutionContext>,
) -> String {
    if let Some(path) = scoped_path {
        if let Ok(status) = run_git(&["status", "--porcelain", "--", path], root, context).await
            && status.lines().any(|line| line.starts_with("??"))
        {
            return format!(
                "no diff for {path}: file is untracked — `git diff` never shows untracked files; use `git status` or `git add -N {path}` then diff"
            );
        }
        return "no diff".to_string();
    }
    // A ref-only diff being empty is unambiguous — the model asked a specific
    // question and got a specific empty answer.
    if scoped_ref {
        return "no diff".to_string();
    }
    let Ok(status) = run_git(&["status", "--porcelain"], root, context).await else {
        return "no diff".to_string();
    };
    let untracked = status.lines().filter(|line| line.starts_with("??")).count();
    // Porcelain column 1 is the index (staged) status; any non-space,
    // non-`?` there means a staged change `git diff` (unstaged) won't show.
    let staged_count = status
        .lines()
        .filter(|line| {
            line.as_bytes()
                .first()
                .is_some_and(|c| !matches!(c, b' ' | b'?'))
        })
        .count();

    let mut hints = Vec::new();
    if !staged && staged_count > 0 {
        hints.push(format!("{staged_count} staged (see `git diff --cached`)"));
    }
    if staged {
        let unstaged = status
            .lines()
            .filter(|line| {
                line.as_bytes()
                    .get(1)
                    .is_some_and(|c| !matches!(c, b' ' | b'?'))
            })
            .count();
        if unstaged > 0 {
            hints.push(format!("{unstaged} unstaged (see `git diff`)"));
        }
    }
    if untracked > 0 {
        hints.push(format!(
            "{untracked} new/untracked file(s) — `git diff` never shows these; \
             `git status` lists them, or `git add -N <path>` then diff to include them"
        ));
    }
    if hints.is_empty() {
        return "no diff (working tree clean)".to_string();
    }
    format!(
        "no {} changes to tracked files — but the tree is NOT clean: {}.",
        if staged { "staged" } else { "unstaged" },
        hints.join("; ")
    )
}

#[async_trait]
impl Tool for GitTool {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::ReadOnly
    }

    fn name(&self) -> &str {
        "git"
    }

    fn description(&self) -> &str {
        "Run read-only git operations and return compact structured output. Prefer this over \
         bash for status, diff, log, blame, and show — it caps output automatically and \
         requires no extra parsing turns.\n\
         ops: status (working-tree state), diff (uncommitted, staged, or between refs), \
         log (commit history), blame (line attribution for a file), \
         show (diff + metadata for a commit)."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        closed_object(
            [
                ("op", string_enum_property("Git operation to run", OPS)),
                (
                    "path",
                    path_property(
                        "File path to scope diff/log/blame to (relative to project root)",
                    ),
                ),
                (
                    "target",
                    string_property(
                        "Commit ref, branch, or diff range (e.g. HEAD~1, main..HEAD). \
                         Diff defaults to uncommitted changes; show defaults to HEAD; \
                         log defaults to current branch.",
                    ),
                ),
                (
                    "staged",
                    boolean_property(
                        "diff op: show the staged index (git diff --cached) instead of the \
                         working tree (default: false).",
                    ),
                ),
                (
                    "stat_only",
                    boolean_property(
                        "diff op: show only the changed-file stat instead of stat plus full patch \
                         body (default: false).",
                    ),
                ),
                (
                    "limit",
                    bounded_integer_property(
                        "Max commits for log (default 20)",
                        Some(1),
                        Some(200),
                    ),
                ),
            ],
            &["op"],
        )
    }

    fn parallel_policy(&self) -> ParallelPolicy {
        ParallelPolicy::AlwaysSafe
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        self.execute_inner(args, None).await
    }

    async fn execute_with_context(
        &self,
        args: serde_json::Value,
        context: ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.execute_inner(args, Some(&context)).await
    }
}

impl GitTool {
    async fn execute_inner(
        &self,
        args: serde_json::Value,
        context: Option<&ToolExecutionContext>,
    ) -> Result<ToolOutput> {
        if matches!(self.access, GitAccess::Restricted) {
            anyhow::bail!(
                "Git inspection is unavailable in an untrusted workspace because Git may execute repository-configured filters. Trust the workspace and restart Bonsai to enable it."
            );
        }
        let args: GitArgs = parse_args("git", args)?;

        // A ref or range never begins with `-`; a leading dash means the model
        // leaked git CLI syntax (commonly `-- file1 file2`) into `target`, which
        // git rejects with an opaque "invalid option". Steer it to `path` before
        // shelling out.
        if let Some(target) = args.target.as_deref()
            && target.starts_with('-')
        {
            anyhow::bail!(
                "git target '{target}' starts with '-', which git reads as an option, not a ref or \
                 range. To scope to files use the `path` parameter (one path per call); put only a \
                 ref or range like 'HEAD~1' or 'main..HEAD' in `target`."
            );
        }

        // Validate optional path if provided.
        let scoped_path: Option<String> = if let Some(ref p) = args.path {
            // Deleted paths still have a diff and a history. Resolve their
            // nearest existing ancestor with the usual project boundary.
            let rel = ProjectPathResolver::new(&self.project_root)
                .action("git")
                .resolve(p)?
                .project_relative_path
                .ok_or_else(|| anyhow::anyhow!("Git path is outside the project: {p}"))?;
            Some(if rel.as_os_str().is_empty() {
                ".".to_string()
            } else {
                rel.to_string_lossy().into_owned()
            })
        } else {
            None
        };

        let root = &self.project_root;
        let shows_contents = match args.op {
            GitOp::Show | GitOp::Blame => true,
            GitOp::Diff => !args.stat_only,
            GitOp::Status | GitOp::Log => false,
        };
        if shows_contents {
            // `HEAD:.env` names a file inside a commit.
            let in_commit = args
                .target
                .as_deref()
                .and_then(|target| target.split_once(':'));
            for path in scoped_path
                .as_deref()
                .into_iter()
                .chain(in_commit.map(|(_, path)| path))
            {
                self.credentials
                    .check(root, path, &[&root.join(path)])
                    .await?;
            }
        }
        let argv = git_command_args(&args, scoped_path.as_deref())?;
        let argv = argv.iter().map(String::as_str).collect::<Vec<_>>();
        let raw = run_git(&argv, root, context).await?;
        let output = match args.op {
            GitOp::Status if raw.trim().is_empty() => {
                "nothing to commit, working tree clean".to_string()
            }
            GitOp::Diff if raw.trim().is_empty() => {
                empty_diff_message(
                    root,
                    args.staged,
                    scoped_path.as_deref(),
                    args.target.is_some(),
                    context,
                )
                .await
            }
            GitOp::Log if raw.trim().is_empty() => "no commits".to_string(),
            // Porcelain blame is verbose; condense to author + line.
            GitOp::Blame => condense_blame(&raw),
            GitOp::Status | GitOp::Diff | GitOp::Log | GitOp::Show => raw,
        };

        Ok(ToolOutput::Text(cap_text(
            output,
            MAX_OUTPUT_CHARS,
            "Use a narrower path or target to reduce output.",
        )))
    }
}

/// The git argv for one operation. Diff and show disable external diff
/// drivers and textconv filters; a path always follows `--`.
fn git_command_args(args: &GitArgs, scoped_path: Option<&str>) -> Result<Vec<String>> {
    let mut cmd: Vec<String> = match args.op {
        GitOp::Status => vec!["status".into(), "--short".into(), "--branch".into()],
        GitOp::Diff => {
            let mut cmd = vec![
                "diff".into(),
                "--no-ext-diff".into(),
                "--no-textconv".into(),
                "--stat".into(),
            ];
            if !args.stat_only {
                cmd.push("-p".into());
            }
            if args.staged {
                cmd.push("--cached".into());
            }
            cmd.extend(args.target.clone());
            cmd
        }
        GitOp::Log => {
            let mut cmd = vec![
                "log".into(),
                "--oneline".into(),
                "--decorate".into(),
                format!("-{}", args.limit),
            ];
            cmd.extend(args.target.clone());
            cmd
        }
        GitOp::Blame => {
            if scoped_path.is_none() {
                anyhow::bail!("blame requires a path");
            }
            // Ordinary porcelain omits metadata when a commit recurs later.
            let mut cmd = vec!["blame".into(), "--line-porcelain".into()];
            cmd.extend(args.target.clone());
            cmd
        }
        GitOp::Show => vec![
            "show".into(),
            "--no-ext-diff".into(),
            "--no-textconv".into(),
            "--stat".into(),
            "-p".into(),
            args.target.as_deref().unwrap_or("HEAD").into(),
        ],
    };
    if !matches!(args.op, GitOp::Status)
        && let Some(path) = scoped_path
    {
        cmd.push("--".into());
        cmd.push(path.into());
    }
    Ok(cmd)
}

/// Condense line porcelain to a short hash, author, UTC date and source text.
fn condense_blame(raw: &str) -> String {
    let mut out = String::new();
    let mut cur_hash = String::new();
    let mut cur_author = String::new();
    let mut cur_date = String::new();

    for line in raw.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            // Source line: `<TAB>content`
            use std::fmt::Write as _;
            let _ = writeln!(
                out,
                "{} ({} {}) {}",
                &cur_hash[..cur_hash.len().min(8)],
                cur_author,
                cur_date,
                content
            );
        } else if let Some(hash) = line.split_whitespace().next() {
            if matches!(hash.len(), 40 | 64) && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                cur_hash = hash.to_string();
                cur_author.clear();
                cur_date.clear();
            } else if let Some(v) = line.strip_prefix("author ") {
                cur_author = v.to_string();
            } else if let Some(v) = line.strip_prefix("author-time ")
                && let Ok(ts) = v.trim().parse::<i64>()
            {
                cur_date = crate::util::time::utc_date_string(ts.saturating_mul(1000));
            }
        }
    }

    if out.is_empty() {
        raw.to_string()
    } else {
        out.trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::test_utils::TestFixture;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct ProcessSink(AtomicUsize);

    impl crate::output::OutputSink for ProcessSink {
        fn command_spawned(&self, _id: &str) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn reports_only_git_processes_that_actually_spawn() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        let sink = Arc::new(ProcessSink::default());
        let context = ToolExecutionContext::new("git-call".to_string(), sink.clone());

        GitTool::new(fixture.project_root.clone())
            .execute_with_context(json!({"op": "status"}), context.clone())
            .await
            .unwrap();
        assert_eq!(sink.0.load(Ordering::Relaxed), 1);

        assert!(
            GitTool::restricted(fixture.project_root.clone())
                .execute_with_context(json!({"op": "status"}), context.clone())
                .await
                .is_err()
        );
        assert!(
            GitTool::new(fixture.project_root.clone())
                .execute_with_context(json!({"op": "blame"}), context)
                .await
                .is_err()
        );
        assert_eq!(sink.0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn restricted_git_tool_does_not_run_repository_filters() {
        let fixture = TestFixture::new();
        crate::util::git::setup_test_clean_filter(&fixture.project_root);
        let error = GitTool::restricted(fixture.project_root.clone())
            .execute(json!({"op": "status"}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("untrusted workspace"));
        assert!(!fixture.project_root.join("clean-filter-ran").exists());
    }

    fn init_git_repo(root: &Path) {
        for args in [
            vec!["init"],
            vec!["config", "user.email", "test@test.com"],
            vec!["config", "user.name", "Test"],
        ] {
            std::process::Command::new("git")
                .args(&args)
                .current_dir(root)
                .output()
                .unwrap();
        }
    }

    fn git_add_commit(root: &Path, msg: &str) {
        for args in [vec!["add", "."], vec!["commit", "-m", msg]] {
            std::process::Command::new("git")
                .args(&args)
                .current_dir(root)
                .output()
                .unwrap();
        }
    }

    fn git_stage_all(root: &Path) {
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(root)
            .output()
            .unwrap();
    }

    #[tokio::test]
    async fn inspection_does_not_run_repository_configured_helpers() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file(".gitattributes", "*.txt diff=probe\n");
        fixture.create_file("a.txt", "before\n");
        git_add_commit(&fixture.project_root, "init");
        fixture.create_file("a.txt", "after\n");
        fixture.create_file("probe.sh", "touch helper-ran\ncat \"$1\"\n");

        let config = |key: &str, value: &str| {
            let status = std::process::Command::new("git")
                .args(["config", key, value])
                .current_dir(&fixture.project_root)
                .status()
                .unwrap();
            assert!(status.success());
        };
        let assert_raw_git_runs_helper = |op: &str| {
            let status = std::process::Command::new("git")
                .args([op])
                .current_dir(&fixture.project_root)
                .output()
                .unwrap();
            assert!(status.status.success());
            let marker = fixture.project_root.join("helper-ran");
            assert!(
                marker.exists(),
                "raw git {op} did not run the configured helper"
            );
            std::fs::remove_file(marker).unwrap();
        };
        let tool = GitTool::new(fixture.project_root.clone());
        config("diff.probe.textconv", "sh probe.sh");
        assert_raw_git_runs_helper("diff");
        let diff = tool.execute(json!({"op": "diff"})).await.unwrap();
        assert!(diff.rendered_summary().contains("+after"));
        tool.execute(json!({"op": "show"})).await.unwrap();
        assert!(!fixture.project_root.join("helper-ran").exists());

        config("diff.probe.command", "sh probe.sh");
        assert_raw_git_runs_helper("diff");
        tool.execute(json!({"op": "diff"})).await.unwrap();
        tool.execute(json!({"op": "show"})).await.unwrap();
        assert!(!fixture.project_root.join("helper-ran").exists());

        config("core.fsmonitor", "sh probe.sh");
        assert_raw_git_runs_helper("status");
        tool.execute(json!({"op": "status"})).await.unwrap();
        assert!(!fixture.project_root.join("helper-ran").exists());
    }

    #[tokio::test]
    async fn diff_rejects_cli_syntax_leaked_into_target() {
        // Model packed `-- file1 file2` into `target`; guide it to `path`
        // instead of letting git fail with an opaque "invalid option".
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("README.md", "hello");
        git_add_commit(&fixture.project_root, "init");

        let tool = GitTool::new(fixture.project_root.clone());
        let err = tool
            .execute(json!({"op": "diff", "target": "-- README.md"}))
            .await
            .unwrap_err()
            .to_string();

        assert!(err.contains("starts with '-'"), "{err}");
        assert!(err.contains("`path`"), "{err}");
        assert!(!err.contains("invalid option"), "{err}");
    }

    #[tokio::test]
    async fn run_git_reports_nonzero_exit_even_with_stdout() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("README.md", "hello");
        git_add_commit(&fixture.project_root, "init");

        let err = run_git(
            &["rev-parse", "HEAD", "definitely-not-a-ref"],
            &fixture.project_root,
            None,
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(err.contains("git failed with"), "{err}");
        assert!(
            err.contains("exit status") || err.contains("exit code"),
            "{err}"
        );
        assert!(err.contains("stdout:"), "{err}");
        assert!(err.contains("definitely-not-a-ref"), "{err}");
        assert!(err.contains("stderr:"), "{err}");
        assert!(err.contains("unknown revision"), "{err}");
    }

    #[tokio::test]
    async fn status_clean_repo() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("README.md", "hello");
        git_add_commit(&fixture.project_root, "init");

        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool.execute(json!({"op": "status"})).await.unwrap();
        let text = match result {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };
        assert!(
            text.contains("nothing to commit") || text.contains("main") || text.contains("master"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn log_shows_commits() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("a.txt", "a");
        git_add_commit(&fixture.project_root, "first commit");

        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool
            .execute(json!({"op": "log", "limit": 5}))
            .await
            .unwrap();
        let text = match result {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };
        assert!(text.contains("first commit"), "{text}");
    }

    #[tokio::test]
    async fn diff_empty_on_clean_tree() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("a.txt", "a");
        git_add_commit(&fixture.project_root, "init");

        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool.execute(json!({"op": "diff"})).await.unwrap();
        let text = match result {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };
        assert!(text.contains("no diff"), "{text}");
    }

    #[tokio::test]
    async fn staged_diff_reports_unstaged_deletion_and_path_diff_finds_it() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        let path = fixture.create_file("deleted.txt", "before\n");
        git_add_commit(&fixture.project_root, "init");
        std::fs::remove_file(path).unwrap();
        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool
            .execute(json!({"op":"diff","staged":true}))
            .await
            .unwrap();
        assert!(
            result.rendered_summary().contains("1 unstaged"),
            "{result:?}"
        );
        let diff = tool
            .execute(json!({"op":"diff","path":"deleted.txt"}))
            .await
            .unwrap();
        assert!(diff.rendered_summary().contains("-before"), "{diff:?}");
    }

    #[tokio::test]
    async fn blame_attributes_nonconsecutive_lines_to_the_original_author() {
        let fixture = TestFixture::new();
        let root = &fixture.project_root;
        init_git_repo(root);
        fixture.create_file("a.txt", "first\nmiddle\nlast\n");
        git_add_commit(root, "first");
        assert!(
            std::process::Command::new("git")
                .current_dir(root)
                .args(["config", "user.name", "Second"])
                .status()
                .unwrap()
                .success()
        );
        fixture.create_file("a.txt", "first\nchanged\nlast\n");
        git_add_commit(root, "second");
        let output = GitTool::new(root.clone())
            .execute(json!({"op":"blame", "path":"a.txt"}))
            .await
            .unwrap();
        let lines: Vec<_> = output.rendered_summary().lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("(Test "));
        assert!(lines[1].contains("(Second "));
        assert!(lines[2].contains("(Test "));
    }

    #[tokio::test]
    async fn staged_diff_shows_index_not_working_tree() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("a.txt", "one\n");
        git_add_commit(&fixture.project_root, "init");

        // Modify and stage the change: working tree == index, so the default
        // (unstaged) diff is empty, but the staged diff shows it.
        fixture.create_file("a.txt", "one\ntwo\n");
        git_stage_all(&fixture.project_root);

        let tool = GitTool::new(fixture.project_root.clone());

        let unstaged = match tool.execute(json!({"op": "diff"})).await.unwrap() {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };
        // Empty unstaged diff, but the change isn't lost — it's staged. The
        // message must point there instead of a bare "no diff" that reads as
        // "nothing changed".
        assert!(unstaged.contains("staged"), "unstaged: {unstaged}");
        assert!(unstaged.contains("--cached"), "unstaged: {unstaged}");

        let staged = match tool
            .execute(json!({"op": "diff", "staged": true}))
            .await
            .unwrap()
        {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };
        assert!(staged.contains("a.txt"), "staged: {staged}");
        assert!(staged.contains("+two"), "staged: {staged}");
    }

    #[tokio::test]
    async fn diff_stat_only_omits_patch_body() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("a.txt", "one\n");
        git_add_commit(&fixture.project_root, "init");
        fixture.create_file("a.txt", "one\ntwo\n");

        let tool = GitTool::new(fixture.project_root.clone());
        let text = match tool
            .execute(json!({"op": "diff", "stat_only": true}))
            .await
            .unwrap()
        {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };

        assert!(text.contains("a.txt"), "{text}");
        assert!(
            !text.contains("+two"),
            "stat-only diff should omit patch body: {text}"
        );
    }

    #[tokio::test]
    async fn empty_diff_names_untracked_files_instead_of_stale_no_diff() {
        // A freshly-scaffolded project is entirely untracked, so
        // `git diff` is empty even though the model just wrote every file. A
        // bare "no diff" read as "nothing changed / stale result" and sent the
        // model puzzling. The message must instead point at the untracked files.
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("Cargo.toml", "[package]\nname = \"x\"\n");
        fixture.create_file("src/main.rs", "fn main() {}\n");

        let tool = GitTool::new(fixture.project_root.clone());
        let text = match tool.execute(json!({"op": "diff"})).await.unwrap() {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };

        assert!(text.contains("untracked"), "{text}");
        assert!(text.contains("NOT clean"), "{text}");
        // Points at the recovery paths, doesn't just say "no diff".
        assert!(
            text.contains("git status") || text.contains("git add -N"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn scoped_empty_diff_stays_terse() {
        // A diff scoped to a specific path is an unambiguous question; an empty
        // answer should stay "no diff", not get the untracked-file lecture.
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("a.txt", "a");
        git_add_commit(&fixture.project_root, "init");
        fixture.create_file("untracked.txt", "new");

        let tool = GitTool::new(fixture.project_root.clone());
        let text = match tool
            .execute(json!({"op": "diff", "path": "a.txt"}))
            .await
            .unwrap()
        {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };
        assert_eq!(text, "no diff", "{text}");
    }

    #[tokio::test]
    async fn scoped_empty_diff_on_existing_untracked_file_explains_status() {
        let fixture = TestFixture::new();
        init_git_repo(&fixture.project_root);
        fixture.create_file("a.txt", "a");
        git_add_commit(&fixture.project_root, "init");
        fixture.create_file("untracked.txt", "new");

        let tool = GitTool::new(fixture.project_root.clone());
        let text = match tool
            .execute(json!({"op": "diff", "path": "untracked.txt"}))
            .await
            .unwrap()
        {
            ToolOutput::Text(t) => t,
            _ => panic!("expected Text"),
        };

        assert!(text.contains("untracked"), "{text}");
        assert!(text.contains("git add -N"), "{text}");
    }

    #[tokio::test]
    async fn rejects_path_outside_root() {
        let fixture = TestFixture::new();
        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool
            .execute(json!({"op": "blame", "path": "../etc/passwd"}))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn rejects_unknown_op() {
        let fixture = TestFixture::new();
        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool.execute(json!({"op": "push"})).await;
        // Serde rejects the unknown enum variant at parse time; the error names
        // the bad value and lists the valid ops.
        let err = result.unwrap_err().to_string();
        assert!(err.contains("push"), "error should name the bad op: {err}");
        assert!(err.contains("status"), "error should list valid ops: {err}");
    }

    #[tokio::test]
    async fn blame_requires_path() {
        let fixture = TestFixture::new();
        let tool = GitTool::new(fixture.project_root.clone());
        let result = tool.execute(json!({"op": "blame"})).await;
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("path"),
            "error should mention path"
        );
    }

    fn git_args(value: serde_json::Value) -> GitArgs {
        serde_json::from_value(value).expect("git args should parse")
    }

    #[test]
    fn git_command_args_build_each_operation() {
        let diff = git_args(serde_json::json!({"op": "diff", "staged": true, "target": "main"}));
        assert_eq!(
            git_command_args(&diff, Some("src/lib.rs")).unwrap(),
            [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--stat",
                "-p",
                "--cached",
                "main",
                "--",
                "src/lib.rs"
            ]
        );
        let log = git_args(serde_json::json!({"op": "log", "limit": 5}));
        assert_eq!(
            git_command_args(&log, None).unwrap(),
            ["log", "--oneline", "--decorate", "-5"]
        );
        let show = git_args(serde_json::json!({"op": "show"}));
        assert_eq!(
            git_command_args(&show, None).unwrap(),
            [
                "show",
                "--no-ext-diff",
                "--no-textconv",
                "--stat",
                "-p",
                "HEAD"
            ]
        );
        let status = git_args(serde_json::json!({"op": "status"}));
        assert_eq!(
            git_command_args(&status, Some("ignored")).unwrap(),
            ["status", "--short", "--branch"]
        );
    }

    #[test]
    fn git_command_args_require_a_path_for_blame() {
        let blame = git_args(serde_json::json!({"op": "blame"}));
        assert!(git_command_args(&blame, None).is_err());
        assert_eq!(
            git_command_args(&blame, Some("a.rs")).unwrap(),
            ["blame", "--line-porcelain", "--", "a.rs"]
        );
    }
}
