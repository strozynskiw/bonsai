use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::context::{
    SteeringFileContext, collect_steering_file_in_dir, collect_steering_files,
    detect_project_ecosystems,
};
use crate::tool::schema::{boolean_property, closed_object, parse_args};
use crate::tool::{ParallelPolicy, Tool, ToolExecutionContext, ToolOutput};

const MAX_PROJECT_INFO_CHARS: usize = 12_000;
const PROJECT_INFO_TRUNCATION_NOTE: &str =
    "Use narrower read, grep, git, or project-specific tools for more detail.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ProjectInfoProviderState {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) model: String,
}

impl ProjectInfoProviderState {
    pub(crate) fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            model: model.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ProjectInfoRuntimeSnapshot {
    pub(crate) mode: Option<String>,
    pub(crate) provider: Option<ProjectInfoProviderState>,
    pub(crate) tools: Vec<String>,
}

#[derive(Debug, Default)]
pub(crate) struct ProjectInfoRuntime {
    state: Mutex<ProjectInfoRuntimeSnapshot>,
    context_scope: ProjectInfoContextScope,
}

#[derive(Debug, Default, Clone)]
enum ProjectInfoContextScope {
    #[default]
    Inherited,
    Worktree(PathBuf),
    Isolated,
    Restricted,
}

impl ProjectInfoRuntime {
    pub(crate) fn new(provider: Option<ProjectInfoProviderState>) -> Self {
        Self {
            state: Mutex::new(ProjectInfoRuntimeSnapshot {
                provider,
                ..ProjectInfoRuntimeSnapshot::default()
            }),
            context_scope: ProjectInfoContextScope::Inherited,
        }
    }

    /// Keep orientation inside the fixture, just like the eval system context.
    pub(crate) fn isolated(provider: Option<ProjectInfoProviderState>) -> Self {
        Self {
            context_scope: ProjectInfoContextScope::Isolated,
            ..Self::new(provider)
        }
    }

    pub(crate) fn restricted(provider: Option<ProjectInfoProviderState>) -> Self {
        Self {
            context_scope: ProjectInfoContextScope::Restricted,
            ..Self::new(provider)
        }
    }

    pub(crate) fn workspace_trust(&self) -> crate::workspace_trust::WorkspaceTrust {
        if matches!(self.context_scope, ProjectInfoContextScope::Restricted) {
            crate::workspace_trust::WorkspaceTrust::Restricted
        } else {
            crate::workspace_trust::WorkspaceTrust::Trusted
        }
    }

    /// Give a delegated run its own tool/provider state with the same boundary.
    pub(crate) fn fork(&self, provider: Option<ProjectInfoProviderState>) -> Self {
        Self {
            context_scope: self.context_scope.clone(),
            ..Self::new(provider)
        }
    }

    /// Rebase inherited rules onto a managed checkout. A nested delegation
    /// keeps the original source unless it explicitly targets another project.
    pub(crate) fn in_worktree(mut self, source: &Path, other: Option<&Path>) -> Self {
        match &self.context_scope {
            ProjectInfoContextScope::Inherited => {
                self.context_scope =
                    ProjectInfoContextScope::Worktree(other.unwrap_or(source).to_owned());
            }
            ProjectInfoContextScope::Worktree(_) => {
                if let Some(folder) = other {
                    self.context_scope = ProjectInfoContextScope::Worktree(folder.to_owned());
                }
            }
            ProjectInfoContextScope::Isolated | ProjectInfoContextScope::Restricted => {}
        }
        self
    }

    /// Keep initial delegated instructions and later orientation in sync.
    pub(crate) fn steering_files(&self, root: &Path) -> Vec<SteeringFileContext> {
        match &self.context_scope {
            ProjectInfoContextScope::Inherited => collect_steering_files(root, root),
            ProjectInfoContextScope::Worktree(source) => collect_steering_files(root, source),
            ProjectInfoContextScope::Isolated => {
                collect_steering_file_in_dir(root).into_iter().collect()
            }
            ProjectInfoContextScope::Restricted => Vec::new(),
        }
    }

    pub(crate) fn set_active_tools(&self, mode: &str, tools: Vec<String>) {
        let mut state = self.lock_state();
        state.mode = Some(mode.to_string());
        state.tools = tools;
    }

    pub(crate) fn set_provider(&self, provider: ProjectInfoProviderState) {
        self.lock_state().provider = Some(provider);
    }

    pub(crate) fn provider_state(&self) -> Option<ProjectInfoProviderState> {
        self.lock_state().provider.clone()
    }

    fn snapshot(&self) -> ProjectInfoRuntimeSnapshot {
        self.lock_state().clone()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ProjectInfoRuntimeSnapshot> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

#[derive(Debug)]
pub struct ProjectInfoTool {
    project_root: PathBuf,
    runtime: Arc<ProjectInfoRuntime>,
}

impl ProjectInfoTool {
    pub(crate) fn new(project_root: PathBuf, runtime: Arc<ProjectInfoRuntime>) -> Self {
        Self {
            project_root,
            runtime,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ProjectInfoArgs {
    #[serde(default = "include_git_by_default")]
    include_git: bool,
}

fn include_git_by_default() -> bool {
    true
}

#[derive(Debug, Serialize)]
struct ProjectInfoOutput {
    cwd: String,
    mode: Option<String>,
    provider: Option<ProjectInfoProviderState>,
    ecosystems: Vec<String>,
    /// The packages of the workspace, when it has several.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    packages: Vec<String>,
    git: Option<GitInfo>,
    steering_files: Vec<SteeringFileInfo>,
    known_commands: Vec<KnownCommand>,
    tools: Vec<String>,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncation_note: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct ProjectInfoFallbackOutput {
    cwd: String,
    mode: Option<String>,
    provider: Option<ProjectInfoProviderState>,
    ecosystems: Vec<String>,
    /// The packages of the workspace, when it has several.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    packages: Vec<String>,
    git: Option<GitInfo>,
    steering_files_count: usize,
    known_commands: Vec<KnownCommand>,
    tools_count: usize,
    truncated: bool,
    truncation_note: &'static str,
}

#[derive(Debug, Serialize)]
struct GitInfo {
    repository: bool,
    branch: Option<String>,
    uncommitted_changes: Option<usize>,
    last_commit: Option<String>,
}

#[derive(Debug, Serialize)]
struct SteeringFileInfo {
    name: String,
    path: String,
    truncated: bool,
}

#[derive(Debug, Serialize)]
struct KnownCommand {
    kind: &'static str,
    command: &'static str,
}

#[async_trait]
impl Tool for ProjectInfoTool {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::ReadOnly
    }

    fn name(&self) -> &str {
        "project_info"
    }

    fn description(&self) -> &str {
        "Return compact project orientation: cwd, ecosystems, workspace packages, git summary, steering files, available tools, and likely commands. Git summary starts Git processes; set include_git to false when commands must not run."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        closed_object(
            [(
                "include_git",
                boolean_property(
                    "Include Git summary by running Git (default true). Set false to collect orientation without starting Git.",
                ),
            )],
            &[],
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

impl ProjectInfoTool {
    async fn execute_inner(
        &self,
        args: serde_json::Value,
        context: Option<&ToolExecutionContext>,
    ) -> Result<ToolOutput> {
        let args: ProjectInfoArgs = parse_args("project_info", args)?;
        let steering = self.runtime.steering_files(&self.project_root);
        let runtime = self.runtime.snapshot();
        let ecosystems = detect_project_ecosystems(&self.project_root)
            .into_iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let git = if !args.include_git
            || matches!(
                self.runtime.context_scope,
                ProjectInfoContextScope::Restricted
            ) {
            None
        } else {
            Some(GitInfo::collect(&self.project_root, context).await)
        };
        let output = ProjectInfoOutput {
            cwd: self.project_root.display().to_string(),
            mode: runtime.mode,
            provider: runtime.provider,
            ecosystems: ecosystems.clone(),
            packages: crate::packages::PackageMap::load(&self.project_root)
                .await
                .map(|packages| packages.overview())
                .unwrap_or_default(),
            git,
            steering_files: steering_files(&steering),
            known_commands: known_commands(&self.project_root, &ecosystems),
            tools: runtime.tools,
            truncated: false,
            truncation_note: None,
        };
        Ok(ToolOutput::Text(render_project_info(output)?))
    }
}

fn render_project_info(mut output: ProjectInfoOutput) -> Result<String> {
    let rendered = serde_json::to_string_pretty(&output)?;
    if rendered.chars().count() <= MAX_PROJECT_INFO_CHARS {
        return Ok(rendered);
    }

    let steering_files_count = output.steering_files.len();
    let tools_count = output.tools.len();
    output.truncated = true;
    output.truncation_note = Some(PROJECT_INFO_TRUNCATION_NOTE);
    output.steering_files.truncate(32);
    output.tools.truncate(128);

    let rendered = serde_json::to_string_pretty(&output)?;
    if rendered.chars().count() <= MAX_PROJECT_INFO_CHARS {
        return Ok(rendered);
    }

    let fallback = ProjectInfoFallbackOutput {
        cwd: output.cwd,
        mode: output.mode,
        provider: output.provider,
        ecosystems: output.ecosystems,
        packages: output.packages,
        git: output.git,
        steering_files_count,
        known_commands: output.known_commands,
        tools_count,
        truncated: true,
        truncation_note: PROJECT_INFO_TRUNCATION_NOTE,
    };
    Ok(serde_json::to_string_pretty(&fallback)?)
}

impl GitInfo {
    async fn collect(root: &Path, context: Option<&ToolExecutionContext>) -> Self {
        let branch = git(
            root,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            context,
        )
        .await;
        // A detached checkout has no symbolic branch, but still has a HEAD.
        if branch.is_none()
            && git(root, &["rev-parse", "--verify", "HEAD"], context)
                .await
                .is_none()
        {
            return Self {
                repository: false,
                branch: None,
                uncommitted_changes: None,
                last_commit: None,
            };
        }
        let uncommitted_changes = git(
            root,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=normal",
                "--no-renames",
            ],
            context,
        )
        .await
        .map(|status| {
            status
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        });
        let last_commit = git(root, &["log", "-1", "--pretty=%s"], context)
            .await
            .filter(|line| !line.is_empty());
        Self {
            repository: true,
            branch,
            uncommitted_changes,
            last_commit,
        }
    }
}

fn steering_files(files: &[SteeringFileContext]) -> Vec<SteeringFileInfo> {
    files
        .iter()
        .map(|file| SteeringFileInfo {
            name: file.name.clone(),
            path: file.directory.join(&file.name).display().to_string(),
            truncated: file.truncated,
        })
        .collect()
}

fn known_commands(root: &Path, ecosystems: &[String]) -> Vec<KnownCommand> {
    let mut commands = Vec::new();
    if ecosystems.iter().any(|kind| kind == "Rust") {
        commands.push(KnownCommand {
            kind: "format",
            command: "cargo fmt --all",
        });
        commands.push(KnownCommand {
            kind: "lint",
            command: "cargo clippy --all-targets --all-features -- -D warnings",
        });
        commands.push(KnownCommand {
            kind: "test",
            command: if root.join("Cargo.lock").exists() {
                "cargo test --locked"
            } else {
                "cargo test"
            },
        });
        commands.push(KnownCommand {
            kind: "build",
            command: if root.join("Cargo.lock").exists() {
                "cargo build --release --locked"
            } else {
                "cargo build --release"
            },
        });
    }
    if ecosystems.iter().any(|kind| kind == "Node/JavaScript") {
        commands.push(KnownCommand {
            kind: "install",
            command: "npm install",
        });
        commands.push(KnownCommand {
            kind: "test",
            command: "npm test",
        });
        commands.push(KnownCommand {
            kind: "lint",
            command: "npm run lint",
        });
        commands.push(KnownCommand {
            kind: "build",
            command: "npm run build",
        });
    }
    if ecosystems.iter().any(|kind| kind == "Python") {
        commands.push(KnownCommand {
            kind: "test",
            command: "pytest",
        });
        commands.push(KnownCommand {
            kind: "lint",
            command: "ruff check .",
        });
    }
    if ecosystems.iter().any(|kind| kind == "Go") {
        commands.push(KnownCommand {
            kind: "format",
            command: "gofmt -w .",
        });
        commands.push(KnownCommand {
            kind: "test",
            command: "go test ./...",
        });
    }
    commands
}

async fn git(root: &Path, args: &[&str], context: Option<&ToolExecutionContext>) -> Option<String> {
    let mut command = crate::util::git::async_inspection_command(root);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = command.spawn().ok()?;
    if let Some(context) = context {
        context.sink().command_spawned(context.tool_call_id());
    }
    let output = child.wait_with_output().await.ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restricted_project_info_and_child_do_not_run_git() {
        let dir = tempfile::TempDir::new().unwrap();
        crate::util::git::setup_test_clean_filter(dir.path());
        std::fs::write(dir.path().join("AGENTS.md"), "untrusted instructions").unwrap();
        let runtime = ProjectInfoRuntime::restricted(None);
        for runtime in [runtime.fork(None), runtime] {
            let tool = ProjectInfoTool::new(dir.path().to_path_buf(), Arc::new(runtime));
            let output = tool.execute(serde_json::json!({})).await.unwrap();
            let value: serde_json::Value = serde_json::from_str(output.rendered_summary()).unwrap();
            assert!(value["git"].is_null());
            assert!(value["steering_files"].as_array().unwrap().is_empty());
        }
        assert!(!dir.path().join("clean-filter-ran").exists());
    }

    #[tokio::test]
    async fn a_workspace_shows_its_packages_and_a_single_project_does_not() {
        let info = async |root: &std::path::Path| {
            let runtime = Arc::new(ProjectInfoRuntime::restricted(None));
            let tool = ProjectInfoTool::new(root.to_path_buf(), runtime);
            let output = tool.execute(serde_json::json!({})).await.unwrap();
            serde_json::from_str::<serde_json::Value>(output.rendered_summary()).unwrap()
        };
        let shop = crate::packages::test_utils::shop();
        assert_eq!(
            info(shop.path()).await["packages"][1],
            "shop-api (crates/api), uses shop-core"
        );
        let single = tempfile::TempDir::new().unwrap();
        assert!(info(single.path()).await.get("packages").is_none());
    }

    #[tokio::test]
    async fn detached_checkout_keeps_status_and_last_commit() {
        let dir = tempfile::TempDir::new().unwrap();
        for args in [
            &["init"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
            &["checkout", "--detach"],
        ] {
            let output = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        std::fs::write(dir.path().join("untracked"), "work").unwrap();
        let info = GitInfo::collect(dir.path(), None).await;
        assert!(info.repository);
        assert!(info.branch.is_none());
        assert_eq!(info.uncommitted_changes, Some(1));
        assert_eq!(info.last_commit.as_deref(), Some("initial"));
    }

    #[tokio::test]
    async fn project_info_git_summary_does_not_run_fsmonitor() {
        let dir = tempfile::TempDir::new().unwrap();
        crate::util::git::setup_test_fsmonitor(dir.path());
        let info = GitInfo::collect(dir.path(), None).await;
        assert!(info.repository);
        assert!(!dir.path().join("fsmonitor-ran").exists());
    }

    #[tokio::test]
    async fn orientation_collects_git_status_only_once() {
        let dir = tempfile::TempDir::new().unwrap();
        crate::util::git::setup_test_clean_filter(dir.path());
        std::fs::write(
            dir.path().join("probe.sh"),
            "printf x >> clean-filter-ran\ncat\n",
        )
        .unwrap();
        let marker = dir.path().join("clean-filter-ran");
        for runtime in [
            ProjectInfoRuntime::new(None),
            ProjectInfoRuntime::isolated(None),
        ] {
            let tool = ProjectInfoTool::new(dir.path().to_path_buf(), Arc::new(runtime));
            let output = tool.execute(serde_json::json!({})).await.unwrap();
            let value: serde_json::Value = serde_json::from_str(output.rendered_summary()).unwrap();
            assert_eq!(value["git"]["repository"], true);
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
            std::fs::remove_file(&marker).unwrap();
        }
    }

    #[test]
    fn checkout_steering_survives_nested_runs_and_changes_with_the_selected_project() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let project = base.join("source/app");
        let other = base.join("another/api");
        let checkout = base.join("storage/worker");
        let child = base.join("storage/child");
        for (root, parent, local) in [
            (&project, "app rules", "old project copy"),
            (&other, "api rules", "old API copy"),
            (&checkout, "unrelated", "worker copy"),
            (&child, "unrelated", "child copy"),
        ] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.parent().unwrap().join("AGENTS.md"), parent).unwrap();
            std::fs::write(root.join("AGENTS.md"), local).unwrap();
        }
        let inherited = ProjectInfoRuntime::new(None).in_worktree(&project, None);
        let nested = inherited.fork(None).in_worktree(&checkout, None);
        let alternate = inherited.fork(None).in_worktree(&checkout, Some(&other));
        for (runtime, expected) in [(nested, "app rules"), (alternate, "api rules")] {
            let files = runtime.steering_files(&child);
            assert_eq!(files[0].body, "child copy");
            assert_eq!(files[1].body, expected);
            assert!(files.iter().all(|f| f.body != "unrelated"));
        }
        let restricted = ProjectInfoRuntime::restricted(None).in_worktree(&project, Some(&other));
        assert!(restricted.fork(None).steering_files(&child).is_empty());
        let isolated = ProjectInfoRuntime::isolated(None).in_worktree(&project, None);
        let files = isolated.fork(None).steering_files(&child);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].body, "child copy");
    }

    #[tokio::test]
    async fn isolated_orientation_and_delegated_runtime_exclude_parent_steering() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "parent rules").unwrap();
        let fixture = dir.path().join("fixture");
        std::fs::create_dir(&fixture).unwrap();
        std::fs::write(fixture.join("AGENTS.md"), "fixture rules").unwrap();
        let runtime = ProjectInfoRuntime::isolated(None);
        for runtime in [runtime.fork(None), runtime] {
            let tool = ProjectInfoTool::new(fixture.clone(), Arc::new(runtime));
            let ToolOutput::Text(text) = tool.execute(serde_json::json!({})).await.unwrap() else {
                panic!("project_info should return text");
            };
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            let files = value["steering_files"].as_array().unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(
                files[0]["path"],
                fixture.join("AGENTS.md").display().to_string()
            );
        }
    }

    #[tokio::test]
    async fn reports_project_orientation_without_steering_body() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname='demo'\n").unwrap();
        std::fs::write(dir.path().join("Cargo.lock"), "").unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "secret rules").unwrap();
        let runtime = Arc::new(ProjectInfoRuntime::new(Some(
            ProjectInfoProviderState::new("codex", "Codex", "gpt-5"),
        )));
        runtime.set_active_tools(
            "coding",
            vec!["project_info".to_string(), "read".to_string()],
        );
        let tool = ProjectInfoTool::new(dir.path().to_path_buf(), runtime);

        let result = tool.execute(serde_json::json!({})).await.unwrap();
        let ToolOutput::Text(text) = result else {
            panic!("project_info should return text");
        };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();

        assert_eq!(value["mode"], "coding");
        assert_eq!(value["provider"]["id"], "codex");
        assert_eq!(value["provider"]["model"], "gpt-5");
        assert_eq!(value["ecosystems"], serde_json::json!(["Rust"]));
        assert_eq!(value["tools"], serde_json::json!(["project_info", "read"]));
        assert_eq!(value["known_commands"][2]["command"], "cargo test --locked");
        assert_eq!(value["steering_files"][0]["name"], "AGENTS.md");
        assert!(
            !text.contains("secret rules"),
            "project_info should list steering files without embedding instructions"
        );
    }

    #[tokio::test]
    async fn capped_project_info_remains_valid_json() {
        let dir = tempfile::TempDir::new().unwrap();
        let runtime = Arc::new(ProjectInfoRuntime::default());
        runtime.set_active_tools(
            "coding",
            (0..2_000)
                .map(|i| format!("tool-{i}-{}", "x".repeat(400)))
                .collect(),
        );
        let tool = ProjectInfoTool::new(dir.path().to_path_buf(), runtime);

        let result = tool.execute(serde_json::json!({})).await.unwrap();
        let ToolOutput::Text(text) = result else {
            panic!("project_info should return text");
        };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();

        assert!(
            text.chars().count() <= MAX_PROJECT_INFO_CHARS,
            "project_info should stay within the output cap"
        );
        assert_eq!(value["truncated"], true);
        assert_eq!(value["tools_count"], 2_000);
    }

    #[test]
    fn project_info_is_always_safe_and_closed_schema() {
        let runtime = Arc::new(ProjectInfoRuntime::default());
        let tool = ProjectInfoTool::new(PathBuf::from("."), runtime);

        assert_eq!(tool.parallel_policy(), ParallelPolicy::AlwaysSafe);
        assert_eq!(tool.parameters_schema()["additionalProperties"], false);
    }
}
