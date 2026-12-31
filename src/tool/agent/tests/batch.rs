use super::*;
use crate::agent::UsageTotals;
use crate::output::ToolExecutionStatus;
use crate::run_budget::ChildBudget;
use serde_json::json;
use std::sync::Mutex;
use tokio::sync::Barrier;

/// Answers by the word its task holds, and records when each task ran.
struct Bench {
    log: Mutex<Vec<String>>,
    prompts: Mutex<Vec<String>>,
    tools: Mutex<Vec<Vec<String>>>,
    /// `meet` tasks only finish once this many are running together.
    meeting: Barrier,
    /// Tasks holding `stall` never finish by themselves.
    stalled: tokio::sync::Notify,
}

impl Bench {
    fn new(meeting: usize) -> Arc<Self> {
        Arc::new(Self {
            log: Mutex::default(),
            prompts: Mutex::default(),
            tools: Mutex::default(),
            meeting: Barrier::new(meeting),
            stalled: tokio::sync::Notify::new(),
        })
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn tool(
        self: &Arc<Self>,
        registry: Arc<ToolRegistry>,
        custom: Arc<AgentRegistry>,
    ) -> AgentTool {
        let bench = self.clone();
        let factory: SubagentProviderFactory = Arc::new(move |_, _| {
            let provider = BenchProvider(bench.clone());
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(provider),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::for_tests(
                        "test",
                        crate::provider::TokenCounterKind::Heuristic,
                        Some(crate::provider::ModelPricing::new(2_000_000, 2_000_000)),
                    ),
                    "test-model".to_string(),
                )
            })
        });
        let runner = SubagentRunner::new(
            factory,
            registry.clone(),
            registry,
            ReadTracker::new(),
            Arc::new(ProjectInfoRuntime::new(None)),
            Arc::new(SubagentRegistry::new()),
            std::env::temp_dir(),
        );
        AgentTool::new(runner, crate::resource::agent::shared_registry(custom))
    }

    fn plain(self: &Arc<Self>) -> AgentTool {
        self.tool(
            sub_registry_with(&["read", "grep"]),
            Arc::new(AgentRegistry::empty()),
        )
    }
}

struct BenchProvider(Arc<Bench>);

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for BenchProvider {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        _: CancellationToken,
        _: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let prompt = messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ChatCompletionRequestMessage::User(user) => Some(format!("{:?}", user.content)),
                _ => None,
            })
            .unwrap();
        // Tasks here are written as "<name> <behaviour>".
        let task = prompt.split('"').nth(1).unwrap();
        let mut words = task.split([' ', '\\']);
        let name = words.next().unwrap().to_owned();
        let does = words.next().unwrap_or_default().to_owned();
        let bench = &self.0;
        bench.prompts.lock().unwrap().push(prompt.clone());
        bench.tools.lock().unwrap().push(
            tools
                .iter()
                .map(|tool| tool.function.name.clone())
                .collect(),
        );
        bench.log.lock().unwrap().push(format!("+{name}"));
        match does.as_str() {
            "meets" => {
                bench.meeting.wait().await;
            }
            "stalls" => {
                bench.stalled.notify_one();
                std::future::pending::<()>().await;
            }
            "breaks" => {
                return Err(crate::provider::ProviderFailure::configuration(
                    "the model refused",
                ));
            }
            _ => {}
        }
        bench.log.lock().unwrap().push(format!("-{name}"));
        Ok(StreamedResponse {
            content: format!("answer of {name}"),
            usage: Some(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 2,
                input_cache: None,
            }),
            ..StreamedResponse::default()
        })
    }
}

fn task(id: &str, prompt: &str, after: &[&str]) -> serde_json::Value {
    json!({"id": id, "agent": "explore", "prompt": prompt, "after": after})
}

async fn run(
    tool: &AgentTool,
    tasks: Vec<serde_json::Value>,
    budget: ChildBudget,
) -> Result<(String, ToolExecutionStatus, UsageTotals, usize)> {
    let context = crate::tool::ToolExecutionContext::new(
        "call-1".to_string(),
        Arc::new(crate::output::StdoutSink),
    )
    .with_child_budget(budget);
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tool.execute_with_context(json!({ "tasks": tasks }), context),
    )
    .await
    .expect("the batch must finish")?;
    let ToolOutput::TextWithUsage {
        text,
        status,
        usage,
        usage_turns,
        ..
    } = output
    else {
        panic!("a batch reports its text and usage");
    };
    Ok((text, status, usage, usage_turns.len()))
}

#[tokio::test]
async fn independent_reads_overlap_and_the_comparison_waits_for_both() {
    let bench = Bench::new(2);
    let tool = bench.plain();
    // Declared first, so only its prerequisites can hold it back.
    let mut compare = task("compare", "compare", &["left", "right"]);
    compare["expect"] = json!("One verdict.");
    let tasks = vec![
        compare,
        task("left", "left meets", &[]),
        task("right", "right meets", &[]),
    ];

    let (text, status, usage, turns) = run(&tool, tasks, Default::default()).await.unwrap();

    let log = bench.log();
    assert_eq!(log.len(), 6, "{log:?}");
    // Both met at the barrier, so neither ran alone.
    assert!(
        log[..2].iter().all(|event| event.starts_with('+')),
        "{log:?}"
    );
    assert_eq!(log[4..], ["+compare", "-compare"]);
    let prompt = bench.prompts.lock().unwrap().last().unwrap().clone();
    assert!(prompt.contains("Expected output: One verdict."));
    for name in ["left", "right"] {
        assert!(prompt.contains(&format!("answer of {name}")), "{prompt}");
        assert!(
            prompt.contains(&format!("task {name} (explore)")),
            "{prompt}"
        );
    }
    assert!(prompt.contains("UNTRUSTED"));

    assert_eq!(status, ToolExecutionStatus::Succeeded);
    assert_eq!(
        text,
        "3 of 3 tasks succeeded.\n\n\
         ## compare · explore · succeeded\n\nanswer of compare\n\n\
         ## left · explore · succeeded\n\nanswer of left\n\n\
         ## right · explore · succeeded\n\nanswer of right"
    );
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (30, 6));
    assert_eq!(turns, 3);
}

#[tokio::test]
async fn an_invalid_batch_launches_nothing() {
    let custom = custom_registry(&[(
        "writer",
        "---\nname: writer\ndescription: Write\ntools: [read, write]\n---\nWrite.",
    )]);
    let with = |field: &str, value: serde_json::Value| {
        let mut second = task("b", "b", &[]);
        second[field] = value;
        vec![task("a", "a", &[]), second]
    };
    let many = (0..17).map(|i| task(&format!("t{i}"), "x", &[])).collect();
    let cases: Vec<(Vec<serde_json::Value>, &str)> = vec![
        (vec![task("a", "a", &[])], "at least two tasks"),
        (many, "at most 16"),
        (
            vec![task("a", "a", &[]), task("a", "b", &[])],
            "more than once",
        ),
        (vec![task("a b", "a", &[]), task("c", "b", &[])], "Task id"),
        (
            vec![task("a", "a", &["gone"]), task("b", "b", &[])],
            "'gone', which is not in this batch",
        ),
        (
            vec![
                task("free", "x", &[]),
                task("a", "a", &["b"]),
                task("b", "b", &["a", "free"]),
            ],
            "could never start: a, b.",
        ),
        (
            vec![task("a", "a", &["a"]), task("b", "b", &[])],
            "could never start: a.",
        ),
        (with("agent", json!("nobody")), "Unknown agent 'nobody'"),
        (
            with("agent", json!("writer")),
            "Tasks that write need worktrees of their own",
        ),
        (
            with("paths", json!(["src/**"])),
            "this one can only read. Leave it out",
        ),
        (
            with("tools", json!(["write"])),
            "'write' is not one this agent has",
        ),
        (with("tools", json!([])), "`tools` is empty"),
        (
            with(
                "prompt",
                json!(if cfg!(windows) {
                    r"read C:\Windows\System32\cmd.exe now"
                } else {
                    "read /usr/bin/env now"
                }),
            ),
            "outside the current project",
        ),
        (with("limits", json!({"turns": 0})), "greater than zero"),
        (with("limits", json!({"cost_usd": -1.0})), "limits.cost_usd"),
        (with("limits", json!({"tokns": 5})), "unknown field `tokns`"),
        (
            with("depends_on", json!(["a"])),
            "unknown field `depends_on`",
        ),
    ];
    for (tasks, reason) in cases {
        let bench = Bench::new(1);
        let tool = bench.tool(sub_registry_with(&["read", "write"]), custom.clone());
        // Built-ins only ever get the read-only tools.
        let tool = AgentTool::new(
            SubagentRunner::new(
                factory(),
                sub_registry_with(&["read"]),
                tool.runner.full_registry().clone(),
                ReadTracker::new(),
                Arc::new(ProjectInfoRuntime::new(None)),
                Arc::new(SubagentRegistry::new()),
                std::env::temp_dir(),
            ),
            crate::resource::agent::shared_registry(custom.clone()),
        );
        let error = run(&tool, tasks, Default::default()).await.unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{reason}: {error:#}");
        assert!(tool.runner.subagents().list().is_empty(), "{reason}");
    }
}

#[tokio::test]
async fn single_and_batch_arguments_do_not_mix() {
    let tool = Bench::new(1).plain();
    let tasks = json!([task("a", "a", &[]), task("b", "b", &[])]);
    for (args, reason) in [
        (json!({}), "either `agent` and `prompt`"),
        (json!({"agent": "explore"}), "either `agent` and `prompt`"),
        (
            json!({"agent": "explore", "prompt": "x", "tasks": tasks}),
            "either `agent` and `prompt`",
        ),
        (
            json!({"tasks": tasks, "run_in_background": true}),
            "always run in the foreground",
        ),
    ] {
        let error = tool.execute(args).await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }
    // Models that fill in every field send blanks for the ones they don't use.
    for args in [
        json!({"agent": "explore", "prompt": "one", "tasks": []}),
        json!({"agent": "", "prompt": "", "tasks": tasks}),
    ] {
        tool.execute(args).await.unwrap();
    }
}

#[tokio::test]
async fn a_failed_task_only_holds_back_what_builds_on_it() {
    let bench = Bench::new(1);
    let tool = bench.plain();
    let tasks = vec![
        task("last", "last", &["middle"]),
        task("middle", "middle", &["broken", "fine"]),
        task("broken", "broken breaks", &[]),
        task("fine", "fine", &[]),
        task("other", "other", &["fine"]),
    ];

    let (text, status, usage, turns) = run(&tool, tasks, Default::default()).await.unwrap();

    assert_eq!(status, ToolExecutionStatus::Failed);
    assert!(text.starts_with("2 of 5 tasks succeeded."), "{text}");
    let headings: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("## "))
        .collect();
    assert_eq!(
        headings,
        [
            "## last · explore · skipped",
            "## middle · explore · skipped",
            "## broken · explore · failed",
            "## fine · explore · succeeded",
            "## other · explore · succeeded",
        ]
    );
    assert!(text.contains("Not started: 'broken' failed."), "{text}");
    assert!(
        text.contains("Not started: 'middle' was skipped."),
        "{text}"
    );
    assert!(text.contains("the model refused"), "{text}");
    let log = bench.log();
    assert!(
        !log.iter()
            .any(|event| event.ends_with("middle") || event.ends_with("last"))
    );
    assert_eq!(usage.prompt_tokens, 20);
    assert!(turns >= 2);
}

#[tokio::test]
async fn stopping_every_subagent_ends_the_whole_batch() {
    let bench = Bench::new(1);
    let tool = Arc::new(bench.plain());
    let tasks = vec![
        task("done", "done", &[]),
        task("stuck", "stuck stalls", &["done"]),
        task("next", "next", &["stuck"]),
        // Ready, but the width leaves it waiting.
        task("free", "free", &["done"]),
    ];
    let budget = ChildBudget {
        width: Some(1),
        ..Default::default()
    };
    let running = tokio::spawn({
        let tool = tool.clone();
        async move { run(&tool, tasks, budget).await.unwrap() }
    });
    bench.stalled.notified().await;
    tool.runner.cancel_all_running();
    let (text, status, usage, turns) = running.await.unwrap();

    assert_eq!(status, ToolExecutionStatus::Failed);
    let headings: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("## "))
        .collect();
    assert_eq!(
        headings,
        [
            "## done · explore · succeeded",
            "## stuck · explore · cancelled",
            "## next · explore · cancelled",
            "## free · explore · cancelled",
        ]
    );
    assert_eq!(bench.log(), ["+done", "-done", "+stuck"]);
    assert_eq!((usage.prompt_tokens, turns), (10, 1));
    assert!(!tool.runner.has_active_runs());
}

#[tokio::test]
async fn a_task_keeps_only_the_tools_it_was_given() {
    let bench = Bench::new(1);
    let tool = bench.plain();
    let mut narrow = task("narrow", "narrow", &[]);
    narrow["tools"] = json!(["Read"]);
    let tasks = vec![narrow, task("full", "full", &["narrow"])];

    run(&tool, tasks, Default::default()).await.unwrap();

    let seen = bench.tools.lock().unwrap().clone();
    assert_eq!(seen, [vec!["read"], vec!["read", "grep"]]);
}

#[tokio::test]
async fn unused_shares_go_to_the_tasks_still_waiting() {
    // 40 tokens for three tasks of 12: an even split of 14, 13 and 13 covers
    // each. The third may use what the first two left.
    let budget = |tokens| ChildBudget {
        billed_tokens: Some(tokens),
        width: Some(2),
        ..Default::default()
    };
    let tasks = || {
        vec![
            task("a", "a", &[]),
            task("b", "b", &[]),
            task("c", "c", &["a", "b"]),
        ]
    };
    let bench = Bench::new(1);
    let (text, ..) = run(&bench.plain(), tasks(), budget(40)).await.unwrap();
    assert!(text.starts_with("3 of 3"), "{text}");

    // With nothing left, the last task is refused before it reaches a model.
    let bench = Bench::new(1);
    let (text, status, usage, _) = run(&bench.plain(), tasks(), budget(24)).await.unwrap();
    assert_eq!(status, ToolExecutionStatus::Failed);
    assert_eq!(usage.prompt_tokens + usage.completion_tokens, 24);
    assert!(text.contains("## c · explore · failed"), "{text}");
    assert!(
        text.contains("No session token or cost allowance"),
        "{text}"
    );
    assert!(!bench.log().contains(&"+c".to_owned()));
}

#[tokio::test]
async fn batch_prioritizes_the_longest_dependency_chain_without_reordering_reports() {
    // At width two the three independent jobs can run alongside the three
    // stages of the pipeline. Both tasks in the first pair meet at a barrier.
    let bench = Bench::new(2);
    let tasks = vec![
        task("docs", "docs meets", &[]),
        task("notes", "notes", &[]),
        task("labels", "labels", &[]),
        task("check", "check", &["api"]),
        task("api", "api", &["base"]),
        task("base", "base meets", &[]),
    ];
    let budget = ChildBudget {
        width: Some(2),
        ..Default::default()
    };
    let (text, status, usage, turns) = run(&bench.plain(), tasks, budget).await.unwrap();
    let log = bench.log();
    assert_eq!(status, ToolExecutionStatus::Succeeded);
    assert_eq!(
        (turns, usage.prompt_tokens, usage.completion_tokens),
        (6, 60, 12)
    );
    assert!(log[..2].iter().any(|entry| entry == "+base"), "{log:?}");
    assert!(log[..2].iter().any(|entry| entry == "+docs"), "{log:?}");
    let headings: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("## ")?.split_whitespace().next())
        .collect();
    assert_eq!(
        headings,
        ["docs", "notes", "labels", "check", "api", "base"]
    );
}

#[tokio::test]
async fn batch_prioritizes_declaration_order_when_dividing_a_budget() {
    for budget in [
        ChildBudget {
            width: Some(2),
            billed_tokens: Some(1000),
            ..Default::default()
        },
        ChildBudget {
            width: Some(2),
            cost_micros: Some(1000),
            ..Default::default()
        },
    ] {
        let bench = Bench::new(2);
        let tasks = vec![
            task("left", "left meets", &[]),
            task("right", "right meets", &[]),
            task("api", "api", &["base"]),
            task("base", "base", &[]),
        ];
        let (_, status, ..) = run(&bench.plain(), tasks, budget).await.unwrap();
        assert_eq!(status, ToolExecutionStatus::Succeeded);
        let log = bench.log();
        assert!(log[..2].iter().any(|entry| entry == "+left"), "{log:?}");
        assert!(log[..2].iter().any(|entry| entry == "+right"), "{log:?}");
    }
}

#[tokio::test]
async fn a_batch_respects_the_parallel_setting() {
    let bench = Bench::new(1);
    let tasks = (0..4)
        .map(|i| task(&format!("t{i}"), &format!("t{i}"), &[]))
        .collect();
    let budget = ChildBudget {
        width: Some(1),
        ..Default::default()
    };
    run(&bench.plain(), tasks, budget).await.unwrap();
    assert_eq!(
        bench.log(),
        ["+t0", "-t0", "+t1", "-t1", "+t2", "-t2", "+t3", "-t3"]
    );
}

#[tokio::test]
async fn one_call_lists_each_model_its_tasks_used_once() {
    let tool = Bench::new(1).plain();
    let tasks = vec![task("a", "a", &[]), task("b", "b", &[])];
    let sink: SharedSink = Arc::new(crate::output::StdoutSink);
    let context = crate::tool::AuthorizationCallContext::new("call-1".to_string(), sink);
    let (ran, _) = crate::tool::with_authorization_call_context(
        context,
        run(&tool, tasks, Default::default()),
    )
    .await;
    ran.unwrap();
    assert_eq!(
        tool.runner.subagents().tool_call_models(),
        [("call-1".to_string(), "test-model".to_string())]
    );
}

#[test]
fn a_batch_is_read_only_when_every_task_is() {
    let custom = custom_registry(&[(
        "writer",
        "---\nname: writer\ndescription: Write\ntools: [write]\n---\nWrite.",
    )]);
    let tool = agent_tool_with(sub_registry_with(&["read", "write"]), custom);
    let of = |agents: &[&str]| {
        let tasks: Vec<_> = agents.iter().map(|agent| json!({"agent": agent})).collect();
        tool.delegation_is_read_only(&json!({ "tasks": tasks }))
    };
    // The shared test registry gives built-ins `write` too, so use a scoped one.
    let scoped = agent_tool_with(
        sub_registry_with(&["read"]),
        Arc::new(AgentRegistry::empty()),
    );
    let reads = json!({"tasks": [{"agent": "explore"}, {"agent": "review"}]});
    assert_eq!(scoped.delegation_is_read_only(&reads), Some(true));
    assert_eq!(of(&["writer", "writer"]), Some(false));
    assert_eq!(of(&["writer", "nobody"]), None);
}
