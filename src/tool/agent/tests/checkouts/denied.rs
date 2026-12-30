//! Refusing a combined check is not a request for a worker to fix it.

use super::super::combine::{answer, limited};
use super::*;
use crate::interaction::{
    InteractionOutcome, InteractionRequest, InteractionService, PermissionDecision,
};

const CHECK: &str = "printf ok";
const PROFILE: &str = "[verification]\ntest = ['printf ok']\n";

/// Approve the individual workers once, but refuse every combined check.
async fn refuse(
    settings: &str,
    tasks: Vec<Value>,
    setup: impl FnOnce(&Project),
) -> (Project, Report, Vec<String>) {
    reply_to_checks(settings, tasks, setup, |_, _| false).await
}

async fn reply_to_checks(
    settings: &str,
    tasks: Vec<Value>,
    setup: impl FnOnce(&Project),
    mut approve: impl FnMut(&str, &str) -> bool,
) -> (Project, Report, Vec<String>) {
    let (interaction, mut requests) = InteractionService::new();
    let interaction = Arc::new(interaction);
    let project = Project::with(settings, |deps| ToolRegistryDeps {
        interaction: interaction.clone(),
        yolo_mode: crate::yolo::YoloMode::with_level(crate::tool::ApprovalLevel::Ask),
        ..deps
    })
    .await;
    setup(&project);
    let before = project.state();
    let mut prompted = Vec::new();
    let report = {
        let run = project.combine(tasks);
        tokio::pin!(run);
        loop {
            tokio::select! {
                result = &mut run => break result,
                request = requests.recv() => {
                    let Some(InteractionRequest::Permission {request_id, command, origin, ..}) = request else {
                        panic!("unexpected approval");
                    };
                    let mut decision = PermissionDecision::AllowOnce;
                    if let Some(origin) = origin.as_deref()
                        && (origin.starts_with("batch ") || origin.starts_with("final "))
                    {
                        if !approve(origin, &command) {
                            decision = PermissionDecision::Deny;
                        }
                        prompted.push(command);
                    }
                    interaction.respond(request_id, InteractionOutcome::Permission(decision)).await.unwrap();
                }
            }
        }
    };
    assert_eq!(project.state(), before);
    assert_eq!(
        report.status,
        ToolExecutionStatus::Failed,
        "{}",
        report.text
    );
    (project, report, prompted)
}

#[tokio::test]
async fn batch_check_prompts_distinguish_merges_and_the_final_project_check() {
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![write("one.txt", "1\n"), bash(CHECK)],
        ),
        task("second", "writer", &[], vec![write("two.txt", "2\n")]),
        task("third", "writer", &[], vec![write("three.txt", "3\n")]),
    ];
    let mut origins = Vec::new();
    let (_, report, commands) = reply_to_checks(
        "[verification]\ntest = ['printf ok', 'printf final']\n",
        tasks,
        |_| {},
        |origin, command| {
            origins.push(origin.to_owned());
            command == CHECK
        },
    )
    .await;
    assert_eq!(commands, [CHECK, CHECK, "printf final"], "{}", report.text);
    assert_eq!(
        origins,
        [
            "batch merge · 2 tasks",
            "batch merge · 3 tasks",
            "final batch check"
        ]
    );
    assert!(report.text.contains("`printf final` was blocked"));
}

#[tokio::test]
async fn batch_check_prompts_count_only_commands_pending_on_each_tree() {
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![write("one.txt", "1\n"), bash(CHECK)],
        ),
        task(
            "second",
            "writer",
            &[],
            vec![write("two.txt", "2\n"), bash("printf second")],
        ),
        task(
            "third",
            "writer",
            &[],
            vec![write("three.txt", "3\n"), bash("printf third")],
        ),
    ];
    let mut origins = Vec::new();
    let (_, report, commands) = reply_to_checks(
        "[verification]\ntest = ['printf ok', 'printf second', 'printf third', 'printf release', 'printf final']\n",
        tasks,
        |_| {},
        |origin, command| {
            origins.push(origin.to_owned());
            command != "printf final"
        },
    )
    .await;
    assert_eq!(
        commands,
        [
            CHECK,
            "printf second",
            CHECK,
            "printf second",
            "printf third",
            "printf release",
            "printf final"
        ],
        "{}",
        report.text
    );
    assert_eq!(
        origins,
        [
            "batch merge · 2 tasks · check 1/2",
            "batch merge · 2 tasks · check 2/2",
            "batch merge · 3 tasks · check 1/3",
            "batch merge · 3 tasks · check 2/3",
            "batch merge · 3 tasks · check 3/3",
            "final batch check 1/2",
            "final batch check 2/2",
        ]
    );
    assert!(report.text.contains("`printf final` was blocked"));
}

#[tokio::test]
async fn batch_check_prompts_identify_a_repaired_candidate() {
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![
                read("tracked.txt"),
                write("tracked.txt", "first\n"),
                bash(CHECK),
            ],
        ),
        task(
            "second",
            "writer",
            &[],
            vec![
                read("tracked.txt"),
                write("tracked.txt", "second\n"),
                answer(),
                read("tracked.txt"),
                write("tracked.txt", "both\n"),
            ],
        ),
    ];
    let (_, report, commands) = reply_to_checks(
        PROFILE,
        tasks,
        |_| {},
        |origin, _| {
            assert_eq!(origin, "batch repair · 2 tasks");
            false
        },
    )
    .await;
    assert_eq!(commands, [CHECK], "{}", report.text);
}

#[cfg(unix)]
#[tokio::test]
async fn inconclusive_replay_does_not_block_a_different_candidate_or_the_final_suite() {
    use std::os::unix::fs::PermissionsExt;

    const COMMAND: &str = "./python3 -m unittest";
    const MERGE: &str = "batch merge · 2 tasks";
    let profile = format!("[verification]\ntest = ['{COMMAND}']\n");
    // Only the combination of the first two changes hides the tests. If the
    // rejected task supplied the check, it next comes due in the final suite.
    for (checked, next) in [("first", MERGE), ("second", "final batch check")] {
        let tasks = ["first", "second", "third"].map(|id| {
            let mut steps = vec![write(id, "change\n")];
            if id == checked {
                steps.push(bash(COMMAND));
            }
            task(id, "writer", &[], steps)
        });
        let mut origins = Vec::new();
        let (project, report, prompted) = reply_to_checks(
            &profile,
            tasks.into(),
            |project| {
                let runner = project.root.join("python3");
                std::fs::write(
                    &runner,
                    "#!/bin/sh\n\
                     if test -f first && test -f second; then echo 'Ran 0 tests in 0.001s';\n\
                     else echo 'Ran 1 test in 0.001s'; fi\n\
                     echo OK\n",
                )
                .unwrap();
                std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
                project.git(&["add", "--chmod=+x", "python3"]);
            },
            |origin, _| {
                origins.push(origin.to_owned());
                true
            },
        )
        .await;
        assert_eq!(origins, [MERGE, next], "{}", report.text);
        // An executable selected by path adds a policy explanation below the command.
        assert!(
            prompted
                .iter()
                .all(|prompt| prompt.lines().next() == Some(COMMAND)),
            "{prompted:?}"
        );
        assert_eq!(report.completed_plan_tasks, ["first", "third"]);
        assert!(
            report
                .text
                .starts_with("Combined verification is incomplete.")
        );
        assert!(report.text.contains(&format!(
            "'second' was kept separate because `{COMMAND}` ran without a clear result"
        )));
        let open = project.settled(2).await;
        assert!(open.iter().any(|entry| entry.task_id == "second"));
        let combined = open
            .iter()
            .find(|entry| entry.task_id == "combined")
            .unwrap();
        assert_eq!(combined.outcome, Some(CheckoutOutcome::Succeeded));
        assert_eq!(combined.checks[0].result, FinalResult::Passed);
    }
}

#[tokio::test]
async fn denied_replay_keeps_the_workers_without_repairs_or_repeated_prompts() {
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![write("first.txt", "1\n"), bash(CHECK)],
        ),
        task("second", "writer", &[], vec![write("second.txt", "2\n")]),
        task("third", "writer", &[], vec![write("third.txt", "3\n")]),
    ];
    let (project, report, refused) = refuse(PROFILE, tasks, |_| {}).await;
    assert_eq!(refused, [CHECK], "{}", report.text);
    assert!(report.section("first").contains("`printf ok` passed"));
    assert!(
        report
            .text
            .starts_with("Combined verification was blocked."),
        "{}",
        report.text
    );
    assert!(!report.text.contains("makes `printf ok` fail"));
    for id in ["second", "third"] {
        assert_eq!(project.script.position.lock().unwrap()[id], 2);
        let point = project
            .db
            .storage
            .recovery_point(&report.id(id))
            .await
            .unwrap();
        assert_eq!(point.state, RecoveryState::Ready);
    }
    assert_eq!(project.settled(3).await.len(), 3);
}

async fn combined_root(project: &Project, count: usize) -> std::path::PathBuf {
    let combined = project
        .settled(count)
        .await
        .into_iter()
        .find(|checkout| checkout.task_id == "combined")
        .unwrap();
    let point = project
        .db
        .storage
        .recovery_point(&combined.recovery_id)
        .await
        .unwrap();
    point.worktree_path.unwrap()
}

#[tokio::test]
async fn denied_replay_never_installs_a_candidate_that_cannot_be_checked() {
    let settings = format!("{PROFILE}\n[worktree]\nsetup = ['echo installed > installed.txt']\n");
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![write("first.txt", "1\n"), bash(CHECK)],
        ),
        task("second", "writer", &[], vec![write("second.txt", "2\n")]),
        // The third result would bring the ignored setup file under version
        // control. Installing and then undoing it would delete the file.
        task(
            "third",
            "writer",
            &[],
            vec![
                read(".gitignore"),
                write(".gitignore", "# keep installed.txt\n"),
            ],
        ),
    ];
    let (project, report, refused) = refuse(&settings, tasks, |project| {
        std::fs::write(project.root.join(".gitignore"), "installed.txt\n").unwrap();
    })
    .await;
    assert_eq!(refused, [CHECK], "{}", report.text);
    for id in ["second", "third"] {
        let reason = format!("'{id}' was kept separate because `printf ok` was blocked");
        assert!(report.text.contains(&reason), "{}", report.text);
    }
    assert!(
        report.section("third").contains("installed.txt"),
        "{}",
        report.text
    );
    let root = combined_root(&project, 3).await;
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        "installed.txt\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("installed.txt"))
            .unwrap()
            .trim(),
        "installed"
    );
}

#[tokio::test]
async fn denied_replay_avoids_an_earlier_prompt_on_an_unverifiable_candidate() {
    const EARLIER: &str = "printf earlier";
    let profile = "[verification]\ntest = ['printf earlier', 'printf ok']\n";
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![write("first.txt", "1\n"), bash(EARLIER), bash(CHECK)],
        ),
        task("second", "writer", &[], vec![write("second.txt", "2\n")]),
        task("third", "writer", &[], vec![write("third.txt", "3\n")]),
    ];
    let (project, report, prompted) =
        reply_to_checks(profile, tasks, |_| {}, |_, command| command == EARLIER).await;
    // The second candidate needs both checks. The third cannot pass the second one.
    assert_eq!(prompted, [EARLIER, CHECK], "{}", report.text);
    assert!(
        report
            .text
            .starts_with("Combined verification was blocked.")
    );
    assert_eq!(project.settled(3).await.len(), 3);
}

#[tokio::test]
async fn denied_replay_avoids_a_conflict_repair_that_cannot_be_accepted() {
    let tasks = vec![
        task(
            "first",
            "writer",
            &[],
            vec![
                read("tracked.txt"),
                write("tracked.txt", "first\n"),
                bash(CHECK),
            ],
        ),
        task("second", "writer", &[], vec![write("second.txt", "2\n")]),
        task(
            "third",
            "writer",
            &[],
            vec![
                read("tracked.txt"),
                write("tracked.txt", "third\n"),
                answer(),
                read("tracked.txt"),
                write("tracked.txt", "first and third\n"),
            ],
        ),
    ];
    let (project, report, refused) = refuse(PROFILE, tasks, |_| {}).await;
    assert_eq!(refused, [CHECK], "{}", report.text);
    assert_eq!(
        project.script.position.lock().unwrap()["third"],
        3,
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("'third' was kept separate because `printf ok` was blocked")
    );
    assert_eq!(project.settled(3).await.len(), 3);
}

#[tokio::test]
async fn a_required_replay_does_not_replace_ignored_setup_files() {
    const ORIGINAL: &str = "installed.txt\naside.txt\n";
    let settings = format!("{PROFILE}\n[worktree]\nsetup = ['echo installed > installed.txt']\n");
    for (incoming, moved) in [
        ("aside.txt\n", false),
        ("aside.txt\n", true),
        ("installed.txt\naside.txt\ncache/\n", false),
    ] {
        let mut steps = Vec::new();
        if moved {
            // The worker has no installed.txt in its result. The combined
            // checkout still has one that a rollback must not capture.
            steps.push(bash("mv installed.txt aside.txt"));
        }
        steps.extend([read(".gitignore"), write(".gitignore", incoming)]);
        let tasks = vec![
            task(
                "first",
                "writer",
                &[],
                vec![write("first.txt", "1\n"), bash(CHECK)],
            ),
            task("second", "writer", &[], steps),
        ];
        let (project, report, prompted) = refuse(&settings, tasks, |project| {
            std::fs::write(project.root.join(".gitignore"), ORIGINAL).unwrap();
        })
        .await;
        let root = combined_root(&project, 2).await;
        assert_eq!(
            std::fs::read_to_string(root.join("installed.txt"))
                .unwrap()
                .trim(),
            "installed"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            ORIGINAL
        );
        let summary = crate::tool::batch_summary(&report.text);
        if incoming.starts_with(ORIGINAL) {
            // Harmless additions still need their normal approval.
            assert_eq!(prompted, [CHECK], "{}", report.text);
            assert!(
                summary.starts_with("Combined verification was blocked."),
                "{summary}"
            );
        } else {
            assert!(
                summary.starts_with("Only some changes were combined."),
                "{summary}"
            );
            assert!(
                summary.contains("Combined the results of 'first'. Checks: `printf ok` passed."),
                "{summary}"
            );
            assert!(summary.contains("Review separately"), "{summary}");
            assert!(summary.contains("Recovery `"), "{summary}");
            assert_eq!(
                report.section("second").contains("installed.txt"),
                !moved,
                "{}",
                report.text
            );
            assert!(prompted.is_empty(), "{prompted:?}");
            assert!(
                report
                    .text
                    .contains("'second' was kept separate to protect ignored files"),
                "{}",
                report.text
            );
        }
    }
}

#[tokio::test]
async fn a_directory_listing_does_not_decide_which_children_stay_ignored() {
    let settings = format!(
        "{PROFILE}\n[worktree]\nsetup = ['mkdir -p cache && echo installed > cache/entry.log']\n"
    );
    for (original, steps, protected) in [
        (
            "cache/\naside.txt\n",
            vec![
                bash("mv cache/entry.log aside.txt"),
                read(".gitignore"),
                write(".gitignore", "cache/*\n!cache/entry.log\naside.txt\n"),
            ],
            true,
        ),
        ("*.log\n", vec![write("cache/index.js", "ok\n")], false),
        (
            "*.log\n",
            vec![read(".gitignore"), write(".gitignore", "*.log\n*.tmp\n")],
            false,
        ),
    ] {
        let tasks = vec![
            task(
                "first",
                "writer",
                &[],
                vec![write("first.txt", "1\n"), bash(CHECK)],
            ),
            task("second", "writer", &[], steps),
        ];
        let (project, report, prompted) = refuse(&settings, tasks, |project| {
            std::fs::write(project.root.join(".gitignore"), original).unwrap();
        })
        .await;
        let root = combined_root(&project, 2).await;
        assert_eq!(
            std::fs::read_to_string(root.join("cache/entry.log"))
                .unwrap()
                .trim(),
            "installed"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            original
        );
        if protected {
            assert!(prompted.is_empty(), "{}", report.text);
            assert!(
                report.text.contains("to protect ignored files"),
                "{}",
                report.text
            );
        } else {
            assert_eq!(prompted, [CHECK], "{}", report.text);
        }
    }
}

#[tokio::test]
async fn denied_final_check_is_not_a_test_failure() {
    let tasks = vec![
        task("first", "writer", &[], vec![write("one.txt", "1\n")]),
        task("second", "writer", &[], vec![write("two.txt", "2\n")]),
    ];
    // A repeated entry is not permission to ask again after refusal.
    let profile = "[verification]\ntest = ['printf ok', 'printf ok']\n";
    let (project, report, refused) = refuse(profile, tasks, |_| {}).await;
    assert_eq!(refused, [CHECK]);
    assert!(
        report
            .text
            .starts_with("Combined verification was blocked."),
        "{}",
        report.text
    );
    assert!(report.text.contains("`printf ok` was blocked"));
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
    assert_eq!(combined.checks[0].result.phrase(), "was blocked");
}

#[tokio::test]
async fn denied_package_check_is_not_a_cargo_failure() {
    let tasks = ["first", "second"].map(|id| {
        let path = format!("crates/api/{id}.txt");
        limited(
            task(id, "writer", &[], vec![write(&path, "test\n")]),
            &[&path],
        )
    });
    let (project, report, refused) = reply_to_checks(
        "",
        tasks.into(),
        |project| {
            crate::packages::test_utils::write_shop(&project.root);
        },
        |origin, _| {
            assert_eq!(origin, "final package check");
            false
        },
    )
    .await;
    assert_eq!(refused.len(), 1, "{}", report.text);
    assert!(refused[0].starts_with("cargo test -p ") && refused[0].contains("-p shop-api"));
    assert!(
        report
            .text
            .starts_with("Combined verification was blocked."),
        "{}",
        report.text
    );
    assert!(report.text.contains("Partial verification"));
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.checks[0].result.phrase(), "was blocked");
}
