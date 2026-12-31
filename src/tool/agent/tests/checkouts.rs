//! Batches whose tasks write, run with the tools a real session has.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use async_openai::types::chat::{
    ChatCompletionRequestToolMessageContent, ChatCompletionRequestUserMessageContent,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::*;
use crate::output::ToolExecutionStatus;
use crate::provider::ToolCall;
use crate::recovery::{discard, merge, recovery_fixture};
use crate::storage::test_utils::TestStorage;
use crate::storage::{CheckoutOutcome, RecoveryId, RecoveryState, SessionId, SetupState};
use crate::tool::ToolWorkspaceEffect;
use crate::tool::registry_assembly::{ToolRegistryDeps, build_tool_registries, tests::fixture};
use crate::verification::FinalResult;

mod denied;
mod packages;
mod progress;

const WRITER: &str = "---\nname: writer\ndescription: Write\n\
    tools: [read, write, edit, grep, glob, git, bash, project_info]\n---\nWrite.";
const CHECKER: &str = "---\nname: checker\ndescription: Check\ntools: [read, bash]\n---\nCheck.";
const OUTSIDER: &str =
    "---\nname: outsider\ndescription: Ask outside\ntools: [read, write, bash]\n---\nAsk.";

/// Plays each task's steps, which its prompt lists as JSON: tool calls, and
/// `@signal`, `@wait`, `@stall` and `@answer` between them. A task that is sent
/// back goes on after its latest `@answer`.
#[derive(Default)]
pub(super) struct Script {
    position: Mutex<HashMap<String, usize>>,
    /// The latest tool results each task was sent.
    results: Mutex<HashMap<String, Vec<String>>>,
    /// The latest complete provider request for each task.
    pub(super) requests: Mutex<HashMap<String, String>>,
    policies: Mutex<HashMap<String, String>>,
    signals: Mutex<HashSet<String>>,
    signalled: Notify,
    progress: progress::Progress,
}

impl Script {
    fn signal(&self, name: &str) {
        self.signals.lock().unwrap().insert(name.to_owned());
        self.signalled.notify_waiters();
    }

    pub(super) async fn wait(&self, name: &str) {
        let signalled = async {
            loop {
                let next = self.signalled.notified();
                tokio::pin!(next);
                next.as_mut().enable();
                if self.signals.lock().unwrap().contains(name) {
                    return;
                }
                next.await;
            }
        };
        let what = format!("the wait for '{name}'");
        let patience = Duration::from_secs(30);
        if let Err(stuck) = self.progress.guard(&what, patience, signalled).await {
            panic!("{stuck}");
        }
    }

    pub(super) fn results(&self, task: &str) -> Vec<String> {
        self.results
            .lock()
            .unwrap()
            .get(task)
            .cloned()
            .unwrap_or_default()
    }

    async fn play(&self, messages: &[ChatCompletionRequestMessage]) -> StreamedResponse {
        let prompt = messages
            .iter()
            .find_map(|message| match message {
                ChatCompletionRequestMessage::User(user) => match &user.content {
                    ChatCompletionRequestUserMessageContent::Text(text) => {
                        text.contains("STEPS ").then(|| text.clone())
                    }
                    ChatCompletionRequestUserMessageContent::Array(_) => None,
                },
                _ => None,
            })
            .expect("every task lists its steps");
        let (task, steps) = prompt.split_once(" STEPS ").unwrap();
        let task = task.lines().last().unwrap().to_owned();
        self.requests
            .lock()
            .unwrap()
            .insert(task.clone(), serde_json::to_string(messages).unwrap());
        let steps = steps.lines().next().unwrap();
        let steps: Vec<(String, Value)> = serde_json::from_str(steps).unwrap();
        let results = messages
            .iter()
            .filter_map(|message| match message {
                ChatCompletionRequestMessage::Tool(tool) => match &tool.content {
                    ChatCompletionRequestToolMessageContent::Text(text) => Some(text.clone()),
                    ChatCompletionRequestToolMessageContent::Array(_) => None,
                },
                _ => None,
            })
            .collect();
        self.results.lock().unwrap().insert(task.clone(), results);
        if let Some(policy) = messages
            .iter()
            .filter_map(|message| serde_json::to_string(message).ok())
            .rfind(|text| text.contains("[Execution policy snapshot"))
        {
            self.policies.lock().unwrap().insert(task.clone(), policy);
        }
        let usage = Some(TokenUsage {
            prompt_tokens: 10,
            completion_tokens: 2,
            input_cache: None,
        });
        loop {
            let at = {
                let mut position = self.position.lock().unwrap();
                let at = position.entry(task.clone()).or_default();
                *at += 1;
                *at - 1
            };
            let next = steps.get(at).filter(|(step, _)| step != "@answer");
            let stage = match next {
                Some((step, args)) if step.starts_with('@') => format!("reached {step} {args}"),
                Some((step, _)) => format!("calls {step} as step {at}"),
                None => "answers".to_owned(),
            };
            self.progress.reached(&task, stage);
            let Some((step, args)) = next else {
                return StreamedResponse {
                    content: format!("answer of {task}"),
                    usage,
                    ..StreamedResponse::default()
                };
            };
            match step.as_str() {
                "@signal" => self.signal(args.as_str().unwrap()),
                "@wait" => self.wait(args.as_str().unwrap()).await,
                "@stall" => std::future::pending().await,
                _ => {
                    return StreamedResponse {
                        tool_calls: vec![ToolCall {
                            id: format!("{task}-{at}"),
                            name: step.clone(),
                            arguments: args.to_string(),
                        }],
                        usage,
                        ..StreamedResponse::default()
                    };
                }
            }
        }
    }
}

pub(super) struct ScriptProvider(pub(super) Arc<Script>);

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for ScriptProvider {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        _: &[ChatCompletionTool],
        _: CancellationToken,
        _: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        Ok(self.0.play(messages).await)
    }
}

/// A saved session in a repository with uncommitted changes.
pub(super) struct Project {
    pub(super) db: TestStorage,
    pub(super) root: PathBuf,
    pub(super) session: SessionId,
    pub(super) script: Arc<Script>,
    /// The tools of the session's coding agent.
    pub(super) tools: Arc<ToolRegistry>,
    agent: Arc<dyn Tool>,
    subagents: Arc<SubagentRegistry>,
    notices: Arc<Notices>,
}

/// What the user was told while tasks ran.
#[derive(Default)]
struct Notices(Mutex<Vec<String>>);

impl crate::output::OutputSink for Notices {
    fn status(&self, text: &str) {
        self.0.lock().unwrap().push(text.to_owned());
    }
}

#[derive(Debug)]
pub(super) struct Report {
    pub(super) text: String,
    pub(super) status: ToolExecutionStatus,
    pub(super) effect: ToolWorkspaceEffect,
    pub(super) completed_plan_tasks: Vec<String>,
}

impl Report {
    /// The recovery id the report gives for `task`.
    pub(super) fn id(&self, task: &str) -> RecoveryId {
        let section = self.section(task);
        let id = section
            .split_once("Recovery ")
            .and_then(|(_, rest)| rest.split(':').next())
            .unwrap_or_else(|| panic!("no recovery id in {section}"));
        RecoveryId::parse(id).unwrap()
    }

    pub(super) fn section(&self, task: &str) -> &str {
        let (_, rest) = self
            .text
            .split_once(&format!("## {task} ·"))
            .unwrap_or_else(|| panic!("no {task} in {}", self.text));
        rest.split("\n\n## ").next().unwrap()
    }
}

pub(super) fn step(name: &str, args: Value) -> Value {
    json!([name, args])
}

pub(super) fn bash(command: &str) -> Value {
    step("bash", json!({ "command": command }))
}

pub(super) fn write(path: &str, content: &str) -> Value {
    step("write", json!({"path": path, "content": content}))
}

pub(super) fn read(path: &str) -> Value {
    step("read", json!({ "path": path }))
}

pub(super) fn signal(name: &str) -> Value {
    step("@signal", json!(name))
}

pub(super) fn wait(name: &str) -> Value {
    step("@wait", json!(name))
}

pub(super) fn task(id: &str, agent: &str, after: &[&str], steps: Vec<Value>) -> Value {
    json!({
        "id": id,
        "agent": agent,
        "prompt": format!("{id} STEPS {}", Value::from(steps)),
        "after": after,
    })
}

impl Project {
    pub(super) async fn new(settings: &str) -> Self {
        Self::with(settings, |deps| deps).await
    }

    async fn with(
        settings: &str,
        change: impl FnOnce(ToolRegistryDeps) -> ToolRegistryDeps,
    ) -> Self {
        let (temp_dir, storage, root) = recovery_fixture().await;
        let db = TestStorage { temp_dir, storage };
        let session = db
            .storage
            .start_session(&root, "test", "model", ReasoningSelection::default())
            .await
            .unwrap();
        let folder = db.temp_dir.path().join("settings");
        std::fs::create_dir_all(folder.join(".bonsai")).unwrap();
        std::fs::write(folder.join(".bonsai/config.toml"), settings).unwrap();
        let config = crate::config::load(&folder, &folder.join("home"));
        let script = Arc::new(Script::default());
        let provider: SubagentProviderFactory = {
            let script = script.clone();
            Arc::new(move |_, _| {
                let script = script.clone();
                Box::pin(async move {
                    SubagentProviderConfig::new(
                        Box::new(ScriptProvider(script)),
                        DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                        PromptEstimator::heuristic(),
                        "test-model".to_string(),
                    )
                })
            })
        };
        let base = fixture(&db);
        let project_id = db.storage.ensure_project(&root).await.unwrap();
        let memory = crate::memory::MemoryService::load(
            std::path::Path::new(""),
            &root,
            db.storage.clone(),
            project_id,
        );
        let deps = change(ToolRegistryDeps {
            memory: Some(Arc::new(memory)),
            project_root: root.clone(),
            config: Some(Arc::new(config)),
            path_evidence: crate::tool::PathEvidence::new(&root).unwrap(),
            workspace_locks: crate::tool::WorkspaceLockContext::disabled(root.clone()),
            yolo_mode: crate::yolo::YoloMode::with_level(crate::tool::ApprovalLevel::Yolo),
            session_title: crate::tool::registry_assembly::SessionTitleToolDeps {
                storage: db.storage.clone(),
                active_session_id: Arc::new(tokio::sync::Mutex::new(Some(session))),
            },
            subagent_provider_factory: Some(provider),
            custom_agents: crate::resource::agent::shared_registry(custom_registry(&[
                ("writer", WRITER),
                ("checker", CHECKER),
                ("outsider", OUTSIDER),
            ])),
            ..base
        });
        let subagents = deps.subagents.clone();
        let (coding, ..) = build_tool_registries(deps);
        Self {
            root,
            session,
            script,
            agent: coding.get("agent").unwrap(),
            tools: coding,
            subagents,
            notices: Arc::default(),
            db,
        }
    }

    pub(super) async fn try_run(
        &self,
        tasks: Vec<Value>,
        stop: CancellationToken,
    ) -> Result<Report> {
        self.call(tasks, StartedBy::Model, stop).await
    }

    /// Run `tasks` and combine their results.
    pub(super) async fn combine(&self, tasks: Vec<Value>) -> Report {
        self.call(tasks, StartedBy::Bonsai, CancellationToken::new())
            .await
            .unwrap()
    }

    pub(super) async fn call(
        &self,
        tasks: Vec<Value>,
        started_by: StartedBy,
        stop: CancellationToken,
    ) -> Result<Report> {
        let args = json!({ "tasks": tasks });
        let context =
            crate::tool::ToolExecutionContext::new("call-1".to_string(), self.notices.clone())
                .with_cancellation_token(stop)
                .with_started_by(started_by);
        let work = self.agent.execute_with_context(args, context);
        let patience = Duration::from_secs(60);
        let output = match self
            .script
            .progress
            .guard("the batch", patience, work)
            .await
        {
            Ok(output) => output?,
            Err(stuck) => panic!("{stuck} {}", self.open_checkouts().await),
        };
        let ToolOutput::TextWithUsage {
            text,
            status,
            workspace_effect: effect,
            completed_plan_tasks,
            ..
        } = output
        else {
            panic!("a batch reports its text and usage");
        };
        Ok(Report {
            text,
            status,
            effect,
            completed_plan_tasks,
        })
    }

    pub(super) async fn run(&self, tasks: Vec<Value>) -> Report {
        self.try_run(tasks, CancellationToken::new()).await.unwrap()
    }

    pub(super) fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap()
    }

    pub(super) fn git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Everything a task could disturb in the project.
    pub(super) fn state(&self) -> [String; 4] {
        [
            self.file("tracked.txt"),
            self.file("untracked.txt"),
            self.git(&["status", "--porcelain=v2", "--branch"]),
            self.git(&["diff", "--cached"]),
        ]
    }

    pub(super) async fn checkout(&self, id: &RecoveryId) -> crate::storage::SubagentCheckout {
        self.db
            .storage
            .subagent_checkout(id)
            .await
            .unwrap()
            .unwrap()
    }

    /// How far each checkout got, without its paths or commands.
    async fn open_checkouts(&self) -> String {
        let storage = &self.db.storage;
        let mut states = Vec::new();
        for checkout in storage
            .open_subagent_checkouts(self.session)
            .await
            .unwrap_or_default()
        {
            let point = storage.recovery_point(&checkout.recovery_id).await;
            states.push(match point {
                Ok(point) => {
                    let task = &checkout.task_id;
                    format!("{task} {:?}, setup {:?}", point.state, checkout.setup)
                }
                Err(_) => "unknown".to_owned(),
            });
        }
        format!("Open checkouts: [{}].", states.join("; "))
    }

    /// Wait until the user was told something that contains `part`.
    pub(super) async fn told(&self, part: &str) {
        let told = async {
            while !self.notices.0.lock().unwrap().join("\n").contains(part) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let what = format!("the wait for a notice about {part}");
        let patience = Duration::from_secs(10);
        if let Err(stuck) = self.script.progress.guard(&what, patience, told).await {
            panic!("{stuck}");
        }
    }

    /// The checkouts that are settled but not applied, once there are `count`.
    pub(super) async fn settled(&self, count: usize) -> Vec<crate::storage::SubagentCheckout> {
        let settled = async {
            loop {
                let list = || self.db.storage.open_subagent_checkouts(self.session);
                let open = list().await.unwrap();
                let mut ready = 0;
                for checkout in &open {
                    let id = &checkout.recovery_id;
                    let point = self.db.storage.recovery_point(id).await.unwrap();
                    ready += usize::from(point.state == RecoveryState::Ready);
                }
                if open.len() == count && ready == count {
                    // One may have ended after the list was read.
                    return list().await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let what = format!("settling {count} checkouts");
        let patience = Duration::from_secs(30);
        match self.script.progress.guard(&what, patience, settled).await {
            Ok(checkouts) => checkouts,
            Err(stuck) => panic!("{stuck} {}", self.open_checkouts().await),
        }
    }
}

/// Write `text` to the shared file, then look at it through both the reader
/// and a command once the other task has written too.
fn own_version(me: &str, other: &str, text: &str) -> Vec<Value> {
    vec![
        read("tracked.txt"),
        write("tracked.txt", text),
        signal(me),
        wait(other),
        step("read", json!({"path": "tracked.txt", "recheck": true})),
        bash("cat tracked.txt; echo lines=$(grep -c '' tracked.txt)"),
    ]
}

#[tokio::test]
async fn writers_of_one_file_only_see_their_own_version() {
    let project = Project::new("").await;
    let before = project.state();

    let mut left = own_version("left", "right", "left 1\nleft 2\n");
    left.extend([
        signal("left looked"),
        // Outlives the other one, then looks again.
        wait("right stopped"),
        step("read", json!({"path": "tracked.txt", "recheck": true})),
        bash("cat tracked.txt; echo lines=$(grep -c '' tracked.txt)"),
    ]);
    let mut right = own_version("right", "left", "right 1\nright 2\nright 3\n");
    right.extend([wait("left looked"), step("@stall", json!(null))]);
    let mut right = task("right", "writer", &[], right);
    right["limits"] = json!({"seconds": 3});
    let tasks = vec![task("left", "writer", &[], left), right];

    let watch = async {
        loop {
            let runs = project.subagents.list();
            if runs.len() == 2 && runs.iter().any(|run| run.status != SubagentStatus::Running) {
                return project.script.signal("right stopped");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let (report, ()) = tokio::join!(project.run(tasks), watch);

    let left = project.script.results("left");
    assert_eq!(left.len(), 6, "{left:#?}");
    for seen in &left[2..] {
        assert!(!seen.contains("right"), "{seen}");
    }
    for command in [&left[3], &left[5]] {
        assert!(command.contains("left 1\nleft 2\nlines=2"), "{command}");
    }
    let right = project.script.results("right");
    assert!(
        right[3].contains("right 1\nright 2\nright 3\nlines=3"),
        "{right:#?}"
    );
    assert!(
        right.iter().all(|seen| !seen.contains("left")),
        "{right:#?}"
    );

    // The project is as it was, and both results can be looked at.
    assert_eq!(project.state(), before);
    let id = report.id("left");
    assert!(
        report.section("left").contains("1 file changed (+2 -1)"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("Nothing is applied to the project yet.")
    );
    let point = project.db.storage.recovery_point(&id).await.unwrap();
    assert_eq!(point.state, RecoveryState::Ready);
    let stopped = project.checkout(&report.id("right")).await;
    assert_ne!(stopped.outcome, None);

    merge(&project.db.storage, &id).await.unwrap();
    assert_eq!(project.file("tracked.txt"), "left 1\nleft 2\n");
    assert!(merge(&project.db.storage, &id).await.is_err());
}

#[tokio::test]
async fn conflicts_show_before_anything_is_applied() {
    let project = Project::new("").await;
    let tasks = vec![
        task("one", "writer", &[], own_version("one", "two", "one\n")),
        task("two", "writer", &[], own_version("two", "one", "two\n")),
        task("other", "writer", &[], vec![write("new.txt", "new\n")]),
    ];
    let report = project.run(tasks).await;

    assert_eq!(report.status, ToolExecutionStatus::Succeeded);
    assert!(
        report
            .text
            .contains("'two' conflicts with the ones before it in `tracked.txt`."),
        "{}",
        report.text
    );
    assert_eq!(report.effect, ToolWorkspaceEffect::AwaitsMerge);
    merge(&project.db.storage, &report.id("one")).await.unwrap();
    let before = project.state();
    let error = merge(&project.db.storage, &report.id("two"))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("tracked.txt"), "{error:#}");
    assert_eq!(project.state(), before);
    merge(&project.db.storage, &report.id("other"))
        .await
        .unwrap();
    assert_eq!(project.file("new.txt"), "new\n");
}

#[tokio::test]
async fn a_task_works_on_what_it_builds_on() {
    let project = Project::new("[verification]\ntest = [\"grep -q better tracked.txt\"]\n").await;
    let tasks = vec![
        task(
            "write",
            "writer",
            &[],
            vec![
                read("tracked.txt"),
                write("tracked.txt", "good\n"),
                bash("grep -qx good tracked.txt && echo checked-$(cat tracked.txt)"),
            ],
        ),
        // Only reads, but must see the change.
        task("review", "explore", &["write"], vec![read("tracked.txt")]),
        task(
            "improve",
            "writer",
            &["write", "review"],
            vec![
                read("tracked.txt"),
                write("tracked.txt", "better\n"),
                bash("grep -q better tracked.txt"),
            ],
        ),
    ];
    let report = project.run(tasks).await;

    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    assert!(project.script.results("review")[0].contains("good"));
    assert!(project.script.results("improve")[0].contains("good"));
    assert!(
        report.section("review").contains("It changed no files."),
        "{}",
        report.text
    );
    assert!(
        report
            .section("improve")
            .contains("Checks: `grep -q better tracked.txt` passed."),
        "{}",
        report.text
    );
    let (first, second) = (report.id("write"), report.id("improve"));
    // The writer ran its own check outside the configured verification command.
    assert!(project.script.results("write")[2].contains("checked-good"));
    assert!(project.checkout(&first).await.checks.is_empty());
    assert!(
        report.section("write").contains("No checks recorded."),
        "{}",
        report.text
    );
    let recorded = project.checkout(&second).await;
    assert_eq!(recorded.needs, std::slice::from_ref(&first));
    assert_eq!(recorded.checks[0].result, FinalResult::Passed);
    let usage = recorded.usage.unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (40, 8));

    // The later result waits for the one it contains.
    assert!(merge(&project.db.storage, &second).await.is_err());
    merge(&project.db.storage, &first).await.unwrap();
    merge(&project.db.storage, &second).await.unwrap();
    assert_eq!(project.file("tracked.txt"), "better\n");
}

#[tokio::test]
async fn stopping_the_parent_keeps_unfinished_files() {
    let project = Project::new("").await;
    let before = project.state();
    let steps = |name: &str| {
        vec![
            read("tracked.txt"),
            write("tracked.txt", &format!("{name}\n")),
            signal(name),
            step("@stall", json!(null)),
        ]
    };
    let tasks = vec![
        task("one", "writer", &[], steps("one")),
        task("two", "writer", &[], steps("two")),
        task("later", "writer", &["one"], vec![write("x.txt", "x\n")]),
    ];
    let stop = CancellationToken::new();
    {
        let run = project.try_run(tasks, stop.clone());
        tokio::pin!(run);
        let written = async {
            project.script.wait("one").await;
            project.script.wait("two").await;
        };
        tokio::select! {
            _ = &mut run => panic!("nothing can finish"),
            () = written => {}
        }
        stop.cancel();
        // What the agent does with a cancelled call: one more look, then gone.
        let _ = futures::FutureExt::now_or_never(&mut run);
    }

    let open = project.settled(2).await;
    assert_eq!(project.state(), before);
    let mut kept = Vec::new();
    for checkout in &open {
        assert_eq!(checkout.outcome, Some(CheckoutOutcome::Cancelled));
        let id = checkout.recovery_id.clone();
        project.told(&format!("bonsai recovery inspect {id}")).await;
        merge(&project.db.storage, &id).await.unwrap();
        kept.push(project.file("tracked.txt"));
        project.git(&["checkout", "--quiet", "--", "tracked.txt"]);
        std::fs::write(project.root.join("tracked.txt"), "working\n").unwrap();
        assert!(merge(&project.db.storage, &id).await.is_err());
    }
    kept.sort();
    assert_eq!(kept, ["one\n", "two\n"]);
}

#[tokio::test]
async fn every_worktree_gets_its_own_database_port_and_build_folder() {
    let settings = r#"
        [worktree]
        setup = ["echo installed > installed.txt"]
        first_port = 43000
        [worktree.env]
        DATABASE_URL = "postgres://localhost/app_{slot}"
        PORT = "{port}"
        BUILD_DIR = "{build}"
    "#;
    let project = Project::new(settings).await;
    let steps = |me: &str, other: &str| {
        vec![
            bash("cat installed.txt; echo $DATABASE_URL $PORT; echo out > $BUILD_DIR/artifact"),
            signal(me),
            wait(other),
            bash("ls $BUILD_DIR; echo $BUILD_DIR"),
            write(&format!("{me}.txt"), "x\n"),
        ]
    };
    let report = project
        .run(vec![
            task("one", "writer", &[], steps("one", "two")),
            task("two", "writer", &[], steps("two", "one")),
        ])
        .await;

    let mut seen: Vec<Vec<String>> = ["one", "two"]
        .iter()
        .map(|name| project.script.results(name))
        .collect();
    seen.sort();
    for (results, slot) in seen.iter().zip([1, 2]) {
        let port = 43000 + (slot - 1) * 10;
        let expected = format!("installed\npostgres://localhost/app_{slot} {port}");
        assert!(results[0].contains(&expected), "{results:#?}");
        assert!(results[1].contains("artifact"), "{results:#?}");
    }
    assert_ne!(seen[0][1], seen[1][1]);
    // Setup is where a task starts from, not part of its work.
    for name in ["one", "two"] {
        assert!(
            report
                .section(name)
                .contains(&format!(": `{name}.txt` +1 -0.")),
            "{}",
            report.text
        );
        let checkout = project.checkout(&report.id(name)).await;
        assert_eq!(checkout.setup, SetupState::Ready);
    }
    assert!(!project.root.join("installed.txt").exists());
}

#[tokio::test]
async fn batch_skips_worktree_setup_when_a_writer_has_no_allowance() {
    use crate::run_budget::ChildBudget;

    for (budget, requests) in [
        // The first task consumes all 12 tokens in one response. The
        // independent writer must see the remainder, not the initial limit.
        (
            ChildBudget {
                billed_tokens: Some(12),
                width: Some(1),
                ..Default::default()
            },
            1,
        ),
        (
            ChildBudget {
                cost_micros: Some(0),
                ..Default::default()
            },
            0,
        ),
    ] {
        let project = Project::new("[worktree]\nsetup = [\"false\"]\n").await;
        let tasks = [
            task("inspect", "explore", &[], vec![]),
            task("change", "writer", &[], vec![]),
            task("review", "explore", &["change"], vec![]),
        ];
        let context =
            crate::tool::ToolExecutionContext::new("batch".into(), project.notices.clone())
                .with_child_budget(budget);
        let output = project
            .agent
            .execute_with_context(json!({ "tasks": tasks }), context)
            .await
            .unwrap();
        let ToolOutput::TextWithUsage {
            text,
            status,
            usage_turns,
            workspace_effect,
            ..
        } = output
        else {
            panic!("a batch reports its text and usage");
        };
        assert_eq!(status, ToolExecutionStatus::Failed);
        assert!(
            text.contains("## change · writer · failed\n\nNo session token or cost allowance"),
            "{text}"
        );
        assert!(text.contains("## review · explore · skipped"), "{text}");
        assert_eq!(usage_turns.len(), requests);
        assert_eq!(project.script.requests.lock().unwrap().len(), requests);
        assert_eq!(workspace_effect, ToolWorkspaceEffect::NoMutation);
        let notices = project.notices.0.lock().unwrap().join("\n");
        assert!(!notices.contains("Setting up worktrees"), "{notices}");
    }
}

#[tokio::test]
async fn a_task_never_starts_in_a_worktree_that_is_not_set_up() {
    let project =
        Project::new("[worktree]\nsetup = [\"echo no registry >&2; exit 3\", \"touch never\"]\n")
            .await;
    let report = project
        .run(vec![
            task("one", "writer", &[], vec![write("one.txt", "x\n")]),
            // Has no shell, so nothing here needs the setup.
            task("two", "explore", &["three"], vec![read("three.txt")]),
            {
                let mut three = task("three", "writer", &[], vec![write("three.txt", "3\n")]);
                three["tools"] = json!(["read", "write"]);
                three
            },
        ])
        .await;

    assert_eq!(report.status, ToolExecutionStatus::Failed);
    assert!(
        report
            .section("one")
            .contains("setting up its worktree failed")
            && report.section("one").contains("no registry"),
        "{}",
        report.text
    );
    assert!(project.script.results("one").is_empty());
    assert!(
        report.section("two").contains("succeeded"),
        "{}",
        report.text
    );
    assert_eq!(
        project.checkout(&report.id("three")).await.setup,
        SetupState::None
    );
}

#[tokio::test]
async fn commands_that_need_one_resource_run_one_at_a_time() {
    let overlap = |settings: &'static str| async move {
        let project = Project::new(settings).await;
        let lock = project.db.temp_dir.path().join("in-use");
        let check = format!(
            "integration_tests() {{ mkdir {0} || echo OVERLAP; sleep 0.5; rmdir {0} 2>/dev/null; }}; integration_tests",
            crate::util::paths::in_shell(&lock)
        );
        let steps = |me: &str, other: &str| vec![signal(me), wait(other), bash(&check)];
        project
            .run(vec![
                task("one", "writer", &[], steps("one", "two")),
                task("two", "checker", &[], steps("two", "one")),
            ])
            .await;
        ["one", "two"]
            .iter()
            .any(|name| project.script.results(name)[0].contains("OVERLAP"))
    };
    let (shared, exclusive) = tokio::join!(
        overlap(""),
        overlap("[worktree.exclusive]\ndatabase = [\"integration_tests*\"]\n")
    );
    assert!(shared, "without the setting they must meet");
    assert!(!exclusive);
}

#[tokio::test]
async fn a_task_stays_inside_its_paths() {
    let project = Project::new("").await;
    let mut tidy = task(
        "tidy",
        "writer",
        &[],
        vec![write("docs/a.md", "a\n"), write("src.txt", "no\n")],
    );
    tidy["paths"] = json!(["docs/**"]);
    let mut sneaky = task(
        "sneaky",
        "writer",
        &[],
        vec![bash(
            "mkdir -p docs && echo a > docs/a.md && echo b > new.txt && echo c > tracked.txt",
        )],
    );
    sneaky["paths"] = json!(["docs"]);
    let report = project.run(vec![tidy, sneaky]).await;

    let refused = &project.script.results("tidy")[1];
    assert!(refused.contains("outside this task's paths"), "{refused}");
    assert!(
        report.section("tidy").contains("· succeeded"),
        "{}",
        report.text
    );
    let sneaky = report.section("sneaky");
    assert!(
        sneaky.contains("· failed")
            && sneaky.contains("It changed files outside its paths: `tracked.txt`."),
        "{}",
        report.text
    );
    assert!(sneaky.contains("`new.txt` +1 -0"), "{sneaky}");
    // Its files are still there for the user to look at.
    let id = report.id("sneaky");
    assert_eq!(
        project.checkout(&id).await.outcome,
        Some(CheckoutOutcome::Failed)
    );
    discard(&project.db.storage, &id).await.unwrap();
}

/// The project with a second repository `api` next to it, which the user opened.
async fn project_and_api(settings: &str) -> (Project, PathBuf) {
    let mut api = PathBuf::new();
    let project = Project::with(settings, |deps| {
        let base = deps.project_root.parent().unwrap().to_owned();
        api = base.join("api");
        std::fs::create_dir_all(api.join(".bonsai/skills/release")).unwrap();
        for (file, text) in [
            ("price.txt", "2\n"),
            (
                ".bonsai/config.toml",
                "[worktree]\nsetup = [\"echo api > installed.txt\"]\n",
            ),
            (
                ".bonsai/skills/release/SKILL.md",
                "---\nname: release\ndescription: Release the api\n---\nTag it.\n",
            ),
        ] {
            std::fs::write(api.join(file), text).unwrap();
        }
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&api)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "start"]);
        let read_folders = crate::tool::ReadFolders::new(
            crate::tool::SessionPlaces {
                workspace: deps.project_root.clone(),
                project: deps.project_root.clone(),
                state: base.join("bonsai"),
            },
            &["../api".to_owned()],
        )
        .unwrap();
        ToolRegistryDeps {
            read_folders,
            ..deps
        }
    })
    .await;
    (project, api.canonicalize().unwrap())
}

async fn trust(project: &Project, folder: &std::path::Path) {
    let storage = &project.db.storage;
    let id = storage.ensure_project(folder).await.unwrap();
    crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), id)
        .await
        .unwrap()
        .set_state(crate::workspace_trust::WorkspaceTrust::Trusted)
        .await
        .unwrap();
}

fn within(folder: &str, mut task: Value) -> Value {
    task["folder"] = json!(folder);
    task
}

#[tokio::test]
async fn worktrees_recall_only_their_own_project_memory() {
    let (project, api) = project_and_api("").await;
    trust(&project, &api).await;
    for (root, fact) in [(&project.root, "app-only-fact"), (&api, "api-only-fact")] {
        let dir = root.join(".bonsai/memory");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("price.md"),
            format!("---\nname: price\ntype: project\ndescription: pricing\n---\n{fact}\n"),
        )
        .unwrap();
    }
    let report = project
        .run(vec![
            within("../api", task("pricing-api", "writer", &[], vec![])),
            task("pricing-app", "writer", &[], vec![]),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    let requests = project.script.requests.lock().unwrap();
    for (task, own, other) in [
        ("pricing-api", "api-only-fact", "app-only-fact"),
        ("pricing-app", "app-only-fact", "api-only-fact"),
    ] {
        assert!(requests[task].contains(own), "missing {own}");
        assert!(!requests[task].contains(other), "leaked {other}");
    }
}

#[tokio::test]
async fn approved_batch_keeps_results_separate_between_repositories() {
    let (project, api) = project_and_api("").await;
    trust(&project, &api).await;
    let report = project
        .combine(vec![
            within(
                "../api",
                task(
                    "server",
                    "batch",
                    &[],
                    vec![
                        read(project.root.join("tracked.txt").to_str().unwrap()),
                        write("answer.txt", "api\n"),
                    ],
                ),
            ),
            task(
                "page",
                "batch",
                &["server"],
                vec![write("answer.txt", "app\n")],
            ),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    {
        let requests = project.script.requests.lock().unwrap();
        for writer in ["server", "page"] {
            assert!(!requests[writer].contains("the results are combined afterwards"));
            assert!(requests[writer].contains("reviewed separately"));
            assert!(!requests[writer].contains("combined run"));
        }
    }
    let results = project.script.results("server");
    assert!(results[0].contains("outside project root"), "{results:#?}");
    assert!(crate::tool::batch_summary(&report.text).contains("bonsai recovery inspect"));
    assert!(!api.join("answer.txt").exists());
    assert!(!project.root.join("answer.txt").exists());
    for name in ["server", "page"] {
        merge(&project.db.storage, &report.id(name)).await.unwrap();
    }
    assert_eq!(project.file("answer.txt"), "app\n");
    assert_eq!(
        std::fs::read_to_string(api.join("answer.txt")).unwrap(),
        "api\n"
    );
}

#[tokio::test]
async fn a_task_can_change_another_repository_that_the_user_opened_and_trusts() {
    let (project, api) =
        project_and_api("[worktree]\nsetup = [\"echo app > installed.txt\"]\n").await;
    trust(&project, &api).await;
    // An approval in one project says nothing about the other.
    let id = project.db.storage.ensure_project(&api).await.unwrap();
    crate::permissions::PermissionManager::load(project.db.storage.clone(), id)
        .await
        .unwrap()
        .deny_for_project("touch *")
        .await
        .unwrap();
    let before = project.state();
    let tracked = project.root.join("tracked.txt");
    let steps = |own: &str| {
        vec![
            bash("cat installed.txt"),
            bash("touch new.txt"),
            write(own, "3\n"),
        ]
    };
    let mut server = steps("price.txt");
    server.extend([
        read(tracked.to_str().unwrap()),
        step("skill", json!({"name": "release"})),
    ]);
    let mut server = within(api.to_str().unwrap(), task("server", "batch", &[], server));
    server["paths"] = json!(["price.txt"]);
    let report = project
        .run(vec![
            server,
            task("page", "writer", &["server"], steps("page.txt")),
        ])
        .await;

    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    let server = project.script.results("server");
    assert!(server[0].contains("api"), "{server:#?}");
    assert!(server[1].contains("permission rules"), "{server:#?}");
    // The project can be read from there.
    assert!(server[3].contains("working"), "{server:#?}");
    assert!(server[4].contains("Loaded skill 'release'"), "{server:#?}");
    let page = project.script.results("page");
    assert!(page[0].contains("app"), "{page:#?}");
    assert!(!page[1].contains("permission rules"), "{page:#?}");

    // Both wait, each for its own repository.
    assert_eq!(project.state(), before);
    assert_eq!(
        std::fs::read_to_string(api.join("price.txt")).unwrap(),
        "2\n"
    );
    assert!(!api.join("installed.txt").exists());
    let applied = |name: &str| format!("Nothing is applied to {name} yet.");
    for name in ["the project".to_owned(), api.display().to_string()] {
        assert!(report.text.contains(&applied(&name)), "{}", report.text);
    }
    merge(&project.db.storage, &report.id("server"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(api.join("price.txt")).unwrap(),
        "3\n"
    );
    assert_eq!(project.state(), before);
    merge(&project.db.storage, &report.id("page"))
        .await
        .unwrap();
    assert_eq!(project.file("page.txt"), "3\n");
    assert!(!api.join("page.txt").exists());
}

#[tokio::test]
async fn batch_writer_uses_its_checkout_cwd_without_repeating_the_path_or_session_database() {
    let project = Project::new("").await;
    std::fs::write(project.root.join("AGENTS.md"), "root steering marker").unwrap();
    let mut job = task(
        "job",
        "batch",
        &[],
        vec![read("tracked.txt"), write("one.txt", "1\n")],
    );
    // An explicit absolute reference in the assignment must still move with it.
    job["prompt"] = json!(format!(
        "{}\nInspect {}. Check local cases by name.\nShared plan: test the final project together.",
        job["prompt"].as_str().unwrap(),
        crate::util::paths::shown(&project.root.join("tracked.txt")).display()
    ));
    let other = task("other", "writer", &[], vec![write("two.txt", "2\n")]);
    let report = project.combine(vec![job, other]).await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    let requests = project.script.requests.lock().unwrap();
    for id in ["job", "other"] {
        let messages: Vec<Value> = serde_json::from_str(&requests[id]).unwrap();
        let system = messages[0]["content"].as_str().unwrap();
        let cwd = system
            .lines()
            .find_map(|s| s.strip_prefix("- cwd: "))
            .unwrap();
        let assignment = messages
            .iter()
            .filter_map(|m| m["content"].as_str())
            .find(|s| s.contains(" STEPS "))
            .unwrap();
        assert!(std::path::Path::new(cwd).is_absolute());
        assert_ne!(std::path::Path::new(cwd), project.root);
        assert!(system.contains("root steering marker"));
        assert!(assignment.contains("leave them uncommitted"));
        if id == "job" {
            let path = crate::util::paths::shown(&PathBuf::from(cwd).join("tracked.txt"));
            assert!(assignment.contains(&format!("Inspect {}", path.display())));
            assert_eq!(assignment.matches(cwd).count(), 1);
            assert!(!system.contains("- local data:"));
            assert!(system.contains("edit or write for code and tests"));
            assert!(system.contains("select all independent cases by name"));
            assert!(system.contains("enabled for the combined run"));
            let (local, tail) = assignment.split_once("Shared plan:").unwrap();
            assert!(local.contains("Check local cases by name."));
            assert!(tail.contains("local checks assigned to 'job'"));
            assert!(tail.contains("separately selectable"));
            assert!(!system.contains("Shared plan:"));
        } else {
            assert!(!assignment.contains("local checks assigned"));
            assert!(!system.contains("select all independent cases by name"));
            assert!(assignment.contains(cwd));
            assert!(system.contains("- local data:"));
        }
    }
}

#[tokio::test]
async fn checkout_steering_comes_from_the_project_and_not_the_storage_directory() {
    let project = Project::new("").await;
    std::fs::write(
        project.db.storage.home_dir().join("CLAUDE.md"),
        "storage-only-marker",
    )
    .unwrap();
    std::fs::write(
        project.root.parent().unwrap().join("AGENTS.md"),
        "source-parent-marker",
    )
    .unwrap();
    std::fs::write(project.root.join("AGENTS.md"), "source-root-marker").unwrap();
    std::fs::create_dir(project.root.join("nested")).unwrap();
    std::fs::write(project.root.join("nested/AGENTS.md"), "nested-marker").unwrap();
    std::fs::write(project.root.join("nested/file.txt"), "hello").unwrap();
    let report = project
        .run(vec![
            task(
                "work",
                "writer",
                &[],
                vec![
                    step("project_info", json!({"include_git":false})),
                    read("nested/file.txt"),
                    write("worked.txt", "done"),
                ],
            ),
            task("peer", "writer", &[], vec![write("peer.txt", "done")]),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    let request = &project.script.requests.lock().unwrap()["work"];
    assert!(request.contains("source-root-marker"));
    assert!(request.contains("nested-marker"));

    assert!(request.contains("source-parent-marker"));
    let results = project.script.results("work");
    let orientation: Value = serde_json::from_str(&results[0]).unwrap();
    let paths = orientation["steering_files"].as_array().unwrap();
    assert_eq!(paths[0]["name"], "AGENTS.md");
    assert!(!request.contains("storage-only-marker"));
    // Listed under the project path as given, which may contain a link.
    let parent = project.root.parent().unwrap().join("AGENTS.md");
    assert!(
        paths
            .iter()
            .any(|file| file["path"] == parent.display().to_string())
    );
}

#[tokio::test]
async fn a_subagent_is_told_the_policy_that_its_tools_follow() {
    let project = Project::new("").await;
    let report = project
        .run(vec![
            task("look", "explore", &[], vec![read("tracked.txt")]),
            task("write", "writer", &[], vec![write("one.txt", "x\n")]),
        ])
        .await;
    assert_eq!(report.status, ToolExecutionStatus::Succeeded);
    let policies = project.script.policies.lock().unwrap();
    for name in ["look", "write"] {
        let policy = &policies[name];
        assert!(policy.contains("- autonomy: yolo"), "{policy}");
        assert!(policy.contains("prompts: available"), "{policy}");
    }
}

#[tokio::test]
async fn a_task_works_only_in_a_folder_that_is_open_and_trusted() {
    let (project, api) = project_and_api("").await;
    let refused = |folder: String| {
        let project = &project;
        async move {
            let steps = vec![write("price.txt", "3\n")];
            let tasks = vec![within(&folder, task("one", "writer", &[], steps))];
            let error = project
                .try_run(tasks, CancellationToken::new())
                .await
                .expect_err("nothing may start");
            format!("{error:#}")
        }
    };
    let other = api.parent().unwrap().join("bonsai");
    let reason = refused(other.display().to_string()).await;
    assert!(reason.contains("is not open"), "{reason}");
    let reason = refused("../api".to_owned()).await;
    assert!(reason.contains("has not trusted"), "{reason}");
    assert!(project.script.results("one").is_empty());

    // Naming the project itself is the same as naming nothing.
    let page = task("page", "writer", &[], vec![write("page.txt", "x\n")]);
    let other = task("other", "writer", &[], vec![write("other.txt", "x\n")]);
    let report = project
        .run(vec![within(".", page), within("", other)])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("Nothing is applied to the project yet.")
    );
    assert!(report.text.contains("These results fit together."));
}

#[tokio::test]
async fn nothing_starts_when_worktrees_are_not_possible() {
    let two = || {
        vec![
            task("one", "writer", &[], vec![write("one.txt", "x\n")]),
            task("two", "explore", &[], vec![read("tracked.txt")]),
        ]
    };
    let refused = async |project: &Project, reason: &str| {
        let before = project.state();
        let error = project
            .try_run(two(), CancellationToken::new())
            .await
            .err()
            .unwrap_or_else(|| panic!("{reason}: the batch ran"));
        let error = format!("{error:#}");
        assert!(error.contains("Nothing was started."), "{error}");
        assert!(error.contains(reason), "{error}");
        assert!(project.subagents.list().is_empty());
        assert_eq!(project.state(), before);
    };

    let unsaved = Project::with("", |deps| ToolRegistryDeps {
        session_title: crate::tool::registry_assembly::SessionTitleToolDeps {
            active_session_id: Arc::new(tokio::sync::Mutex::new(None)),
            ..deps.session_title
        },
        ..deps
    })
    .await;
    refused(&unsaved, "this session is not saved").await;

    let untrusted = Project::with("", |deps| ToolRegistryDeps {
        project_info_runtime: Arc::new(ProjectInfoRuntime::restricted(None)),
        ..deps
    })
    .await;
    refused(&untrusted, "does not trust the project").await;

    let misconfigured = Project::new("[worktree.env]\nPATH = \"/x\"\n").await;
    refused(&misconfigured, "PATH").await;

    let evals = Project::with("", |deps| ToolRegistryDeps {
        config: None,
        ..deps
    })
    .await;
    refused(&evals, "cannot create them").await;
}
