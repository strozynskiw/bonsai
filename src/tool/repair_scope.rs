//! Per-turn boundary for repairing one pull request.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

struct Repair {
    root: PathBuf,
    files: HashSet<PathBuf>,
}

tokio::task_local! {
    static REPAIR: Repair;
}

/// Restrict one foreground repair. Concurrent turns and subsequent prompts
/// in the same session keep their ordinary permissions.
pub(crate) async fn within<T>(root: &Path, paths: &[String], run: impl Future<Output = T>) -> T {
    // PR paths are data. A file named a[0] may never authorize an edit to a0.
    let files = paths
        .iter()
        .map(PathBuf::from)
        .filter(|path| {
            !path.as_os_str().is_empty()
                && path.components().all(|c| matches!(c, Component::Normal(_)))
        })
        .collect();
    REPAIR
        .scope(
            Repair {
                root: root.to_path_buf(),
                files,
            },
            run,
        )
        .await
}

/// Whether this task is executing a foreground repair.
pub(crate) fn active() -> bool {
    REPAIR.try_with(|_| ()).is_ok()
}

/// Compare resolved mutation destinations, never aliases from tool arguments.
pub(super) fn expands(targets: &[PathBuf]) -> bool {
    REPAIR
        .try_with(|repair| {
            targets.iter().any(|target| {
                let path = target.strip_prefix(&repair.root).unwrap_or(target);
                !repair.files.contains(path)
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::BackgroundTaskRegistry;
    use crate::interaction::{
        ApprovalScope, InteractionOutcome, InteractionRequest, InteractionService,
        PermissionDecision,
    };
    use crate::permissions::Permission;
    use crate::sandbox::CommandSandbox;
    use crate::tool::test_utils::TestFixture;
    use crate::tool::{ApprovalLevel, BashTool, Tool, WriteTool};
    use crate::yolo::YoloMode;
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn repairs_are_literal_and_do_not_affect_other_turns() {
        let f = TestFixture::new();
        let write = WriteTool::with_yolo_mode(
            f.project_root.clone(),
            f.read_tracker.clone(),
            YoloMode::with_level(ApprovalLevel::Yolo),
        );
        let create = |path| write.execute(json!({"path":path, "content":"new"}));
        let paths = [
            "one[1]".to_string(),
            "src".to_string(),
            "data/*.rs".to_string(),
        ];
        let limited = within(&f.project_root, &paths, async {
            tokio::task::yield_now().await;
            create("one[1]").await.unwrap();
            for path in ["one1", "src/lib.rs", "data/example.rs"] {
                assert!(create(path).await.is_err(), "{path}");
                assert!(!f.project_root.join(path).exists());
            }
        });
        let ((), ordinary) = tokio::join!(limited, create("unrelated"));
        ordinary.unwrap();
        create("one1").await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn repair_scope_follows_the_real_destination() {
        let f = TestFixture::new();
        let target = f.create_file("other", "old");
        std::os::unix::fs::symlink(&target, f.project_root.join("selected")).unwrap();
        let write = WriteTool::with_yolo_mode(
            f.project_root.clone(),
            f.read_tracker.clone(),
            YoloMode::with_level(ApprovalLevel::Yolo),
        );
        let attempt = write.execute(json!({"path":"selected", "content":"new"}));
        assert!(
            within(&f.project_root, &["selected".into()], attempt)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(target).unwrap(), "old");
    }

    #[tokio::test]
    async fn repair_commands_need_a_fresh_human_answer_even_with_saved_approval() {
        let f = TestFixture::new();
        let (service, mut requests) = InteractionService::new();
        let service = Arc::new(service);
        let bash = BashTool::with_background_tasks_and_yolo_mode(
            f.project_root.clone(),
            f.permissions.clone(),
            f.read_tracker.clone(),
            service.clone(),
            Arc::new(BackgroundTaskRegistry::new()),
            YoloMode::with_level(ApprovalLevel::Yolo),
            CommandSandbox::disabled(),
        );
        let command = "echo changed > outside";
        f.permissions
            .allow_command_for_session(&f.project_root, command)
            .unwrap();
        within(&f.project_root, &["in".into()], async {
            for decision in [PermissionDecision::Deny, PermissionDecision::AllowOnce] {
                let mut run = bash.execute(json!({"command":command}));
                let request = tokio::select! {
                    result = &mut run => panic!("missing approval: {result:?}"),
                    request = requests.recv() => request,
                };
                let Some(InteractionRequest::Permission {
                    request_id,
                    scope,
                    command: shown,
                    ..
                }) = request
                else {
                    panic!("expected permission request")
                };
                assert_eq!(scope, ApprovalScope::Once);
                assert!(shown.contains(command) && shown.contains("PR"));
                assert!(!f.project_root.join("outside").exists());
                let allowed = matches!(decision, PermissionDecision::AllowOnce);
                service
                    .respond(request_id, InteractionOutcome::Permission(decision))
                    .await
                    .unwrap();
                assert_eq!(run.await.is_ok(), allowed);
                assert_eq!(f.project_root.join("outside").exists(), allowed);
            }
            f.permissions.add_session_rule("echo *", Permission::Deny);
            tokio::select! {
                result = bash.execute(json!({"command":command})) => assert!(result.is_err()),
                request = requests.recv() => panic!("a deny must not prompt: {request:?}"),
            }
        })
        .await;
    }

    #[tokio::test]
    async fn repair_commands_cannot_outlive_the_guard_or_escape_the_sandbox() {
        let f = TestFixture::new();
        let bash = BashTool::new(
            f.project_root.clone(),
            f.permissions.clone(),
            f.read_tracker.clone(),
            f.interaction.clone(),
        );
        for mode in ["interactive", "run_in_background", "escape_sandbox"] {
            let run = bash.execute(json!({"command":"echo hello", (mode):true}));
            let err = within(&f.project_root, &[], run).await.unwrap_err();
            assert!(err.to_string().contains("PR repair"), "{err}");
        }
    }
}
