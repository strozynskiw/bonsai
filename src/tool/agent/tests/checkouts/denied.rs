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
    reply_to_checks(settings, tasks, setup, |_| false).await
}

async fn reply_to_checks(
    settings: &str,
    tasks: Vec<Value>,
    setup: impl FnOnce(&Project),
    approve: impl Fn(&str) -> bool,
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
                    if origin.as_deref() == Some("batch checks") {
                        if !approve(&command) {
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
        reply_to_checks(profile, tasks, |_| {}, |command| command == EARLIER).await;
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
    let (project, report, refused) = refuse("", tasks.into(), |project| {
        crate::packages::test_utils::write_shop(&project.root);
    })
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
