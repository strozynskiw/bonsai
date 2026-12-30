//! Real Git worktrees and scripted writers in Cargo workspaces.

use super::super::combine::{answer, limited};
use super::*;

#[tokio::test]
async fn package_batch_isolates_each_trusted_workspace_and_its_recovery() {
    let (project, api) =
        project_and_api("[verification]\ntest = ['cargo test --workspace --offline']\n").await;
    std::fs::write(
        api.join(".bonsai/config.toml"),
        "[verification]\ntest = ['echo not-a-package-check']\n",
    )
    .unwrap();
    for (root, marker) in [(&project.root, "page-only"), (&api, "server-only")] {
        crate::packages::test_utils::write_shop(root);
        std::fs::write(root.join("crates/api/readme"), marker).unwrap();
        std::fs::write(root.join("crates/api/details"), format!("group-{marker}")).unwrap();
        std::fs::write(root.join("crates/docs-tool/notes"), "private-unrelated").unwrap();
    }
    let tasks = [("server", &project.root), ("page", &api)].map(|(id, peer)| {
        let path = "crates/api/fix.txt";
        let mut job = task(
            id,
            "batch",
            &[],
            vec![
                read("crates/api/readme"),
                step(
                    "read_files",
                    json!({"paths": [
                        "crates/api/details", "crates/docs-tool/notes", "crates/api/missing"
                    ]}),
                ),
                read("crates/docs-tool/notes"),
                read(peer.join("crates/api/readme").to_str().unwrap()),
                write(path, id),
            ],
        );
        job["paths"] = json!([path]);
        if id == "server" {
            within("../api", job)
        } else {
            job
        }
    });
    let refused = project
        .call(tasks.to_vec(), StartedBy::Bonsai, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("not trusted"));
    assert!(project.script.requests.lock().unwrap().is_empty());
    trust(&project, &api).await;
    let report = project.combine(tasks.to_vec()).await;
    assert!(
        report.text.contains("Package checks pending"),
        "{}",
        report.text
    );
    for (id, root, peer) in [("server", &api, "page"), ("page", &project.root, "server")] {
        let request = project.script.requests.lock().unwrap()[id].clone();
        assert!(request.contains(&format!("{id}-only")), "{request}");
        assert!(request.contains("Shell and Git are unavailable"));
        assert!(!request.contains("combined run"));
        // The page can report its own affected tests. The server's
        // custom profile must never inherit the page's Cargo command.
        assert_eq!(
            request.contains("cargo test --offline -p shop-api -p shop-cli -p shop-web"),
            id == "page",
            "{request}"
        );
        assert_eq!(request.contains("(reference only)"), id == "page");
        assert!(!request.contains("While you work, check only these packages"));
        let seen = project.script.results(id);
        assert!(seen[1].contains(&format!("group-{id}-only")), "{seen:#?}");
        assert!(seen[1].contains("crates/api/missing"), "{seen:#?}");
        assert!(
            !request.contains(&format!("{peer}-only")) && !request.contains("private-unrelated"),
            "{request}"
        );
        assert!(!root.join("crates/api/fix.txt").exists());
        merge(&project.db.storage, &report.id(id)).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("crates/api/fix.txt")).unwrap(),
            id
        );
    }
}

#[tokio::test]
async fn package_batch_limits_files_checks_and_recovery_to_the_plan() {
    let project = Project::new("").await;
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = ['crates/*']\nresolver = '2'\n",
        ),
        (
            "crates/base/Cargo.toml",
            "[package]\nname = 'base'\nversion = '0.1.0'\n",
        ),
        ("crates/base/src/lib.rs", "// dependency marker\n"),
        (
            "crates/api/Cargo.toml",
            "[package]\nname = 'api'\nversion = '0.1.0'\n[lib]\npath = 'src/entry.rs'\n[dependencies]\nbase = { path = '../base' }\n",
        ),
        (
            "crates/api/src/entry.rs",
            r#"#[test]
            fn both_changes_are_present() {
                assert!(include_str!("new.rs").contains("added"));
                assert!(include_str!("support.rs").contains("support"));
            }"#,
        ),
        (
            "crates/api/build.rs",
            r#"fn main() {
            assert!(std::env::var("CARGO_TARGET_DIR").unwrap().ends_with(".build"));
        }"#,
        ),
        (
            "crates/cli/Cargo.toml",
            "[package]\nname = 'cli'\nversion = '0.1.0'\n[dependencies]\napi = { path = '../api' }\n",
        ),
        ("crates/cli/src/lib.rs", "// cli\n"),
        (
            "crates/other/Cargo.toml",
            "[package]\nname = 'other'\nversion = '0.1.0'\n",
        ),
        (
            "crates/other/src/lib.rs",
            "compile_error!(\"unrelated package marker\");\n",
        ),
        ("crates/.gitignore", "api/ignored.txt\n"),
        ("crates/api/ignored.txt", "ignored marker"),
    ];
    for (name, body) in files {
        let path = project.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    project.git(&["add", "crates", "Cargo.toml"]);
    project.git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.net",
        "commit",
        "-qm",
        "fixture",
    ]);
    std::fs::write(
        project.root.join("crates/other/src/lib.rs"),
        "dirty unrelated marker",
    )
    .unwrap();
    let report = project
        .combine(vec![
            limited(
                task(
                    "api",
                    "writer",
                    &[],
                    vec![
                        read("crates/base/src/lib.rs"),
                        read("crates/other/src/lib.rs"),
                        read("crates/api/ignored.txt"),
                        bash("cat crates/other/src/lib.rs"),
                        write("crates/api/src/new.rs", "// added\n"),
                    ],
                ),
                &["crates/api/src/new.rs"],
            ),
            limited(
                task(
                    "other",
                    "writer",
                    &[],
                    vec![write("crates/api/src/support.rs", "// support\n")],
                ),
                &["crates/api/src/support.rs"],
            ),
        ])
        .await;
    let sent = project.script.results("api").join("\n");
    assert!(sent.contains("dependency marker"), "{sent}");
    assert!(
        !sent.contains("unrelated marker")
            && !sent.contains("unrelated package marker")
            && !sent.contains("ignored marker"),
        "{sent}"
    );
    assert!(
        report.text.contains("cargo test -p api -p cli")
            && report.text.contains("Partial verification"),
        "{}",
        report.text
    );
    let [combined] = project.settled(1).await.try_into().unwrap();
    let storage = &project.db.storage;
    let point = storage.recovery_point(&combined.recovery_id).await.unwrap();
    let tree = point.worktree_path.unwrap();
    assert!(!tree.join("crates/other").exists());
    assert!(tree.join("crates/base/src/lib.rs").exists());
    assert!(tree.join("crates/cli/src/lib.rs").exists());
    assert_eq!(combined.checks.len(), 1);
    assert_eq!(
        combined.checks[0].result,
        FinalResult::Passed,
        "{}",
        report.text
    );
    let changes = project.git(&[
        "diff",
        "--name-only",
        &point.baseline_ref,
        &point.result_ref.unwrap(),
    ]);
    assert_eq!(
        changes,
        "crates/api/src/new.rs\ncrates/api/src/support.rs\n"
    );
    merge(storage, &combined.recovery_id).await.unwrap();
    assert_eq!(project.file("crates/api/src/new.rs"), "// added\n");
    assert_eq!(
        project.file("crates/other/src/lib.rs"),
        "dirty unrelated marker"
    );
}

#[tokio::test]
async fn package_batch_cannot_verify_a_candidate_with_only_ignored_cargo_tests() {
    let project = Project::new("").await;
    for (name, body) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = ['crates/*']\nresolver = '2'\n",
        ),
        (
            "crates/api/Cargo.toml",
            "[package]\nname = 'api'\nversion = '0.1.0'\n",
        ),
        (
            "crates/api/src/lib.rs",
            "#[test] #[ignore] fn unavailable() { panic!() }",
        ),
        (
            "crates/other/Cargo.toml",
            "[package]\nname = 'other'\nversion = '0.1.0'\n",
        ),
        ("crates/other/src/lib.rs", "compile_error!(\"unrelated\");"),
    ] {
        let path = project.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let tasks = ["a", "b"].map(|id| {
        let path = format!("crates/api/src/{id}.rs");
        limited(
            task(id, "writer", &[], vec![write(&path, "// task\n")]),
            &[&path],
        )
    });
    let report = project.combine(tasks.to_vec()).await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    let [check] = combined.checks.as_slice() else {
        panic!("{}", report.text);
    };
    assert_eq!(check.command, "cargo test -p api");
    assert_eq!(check.result, FinalResult::Blocked, "{}", report.text);
    let summary = crate::tool::batch_summary(&report.text);
    assert!(
        summary.starts_with("Combined verification is incomplete."),
        "{summary}"
    );
    assert!(summary.contains("ran without a clear result"), "{summary}");
    assert!(summary.contains("Partial verification"), "{summary}");
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    let point = project
        .db
        .storage
        .recovery_point(&combined.recovery_id)
        .await
        .unwrap();
    let tree = point.worktree_path.unwrap();
    assert!(!tree.join("crates/other").exists());
    for name in ["a", "b"] {
        let path = format!("crates/api/src/{name}.rs");
        assert!(tree.join(&path).is_file());
        assert!(!project.root.join(&path).exists());
    }
}

#[tokio::test]
async fn package_batch_refuses_missing_workspace_members_before_any_worker() {
    let project = Project::new("").await;
    std::fs::write(
        project.root.join("Cargo.toml"),
        "[workspace]\nmembers = ['one','missing']\n",
    )
    .unwrap();
    std::fs::create_dir(project.root.join("one")).unwrap();
    std::fs::write(
        project.root.join("one/Cargo.toml"),
        "[package]\nname = 'one'\nversion = '0.1.0'\n",
    )
    .unwrap();
    let tasks = ["a", "b"].map(|id| {
        limited(
            task(id, "writer", &[], vec![write("one/src/lib.rs", "// edit")]),
            &["one/src/lib.rs"],
        )
    });
    let failure = project
        .call(tasks.to_vec(), StartedBy::Bonsai, CancellationToken::new())
        .await
        .expect_err("a missing manifest must not widen a checkout");
    let message = format!("{failure:#}");
    assert!(
        message.contains("Cargo.toml") && message.contains("missing"),
        "{message}"
    );
    assert!(
        project
            .db
            .storage
            .open_subagent_checkouts(project.session)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn package_batch_skips_custom_profiles_without_claiming_full_verification() {
    let project = Project::new("[verification]\ntest = ['echo BAD > ran-all']\n").await;
    crate::packages::test_utils::write_shop(&project.root);
    let tasks = ["a", "b"].map(|id| {
        let path = format!("crates/api/src/{id}.rs");
        limited(
            task(id, "writer", &[], vec![write(&path, "// task\n")]),
            &[&path],
        )
    });
    let report = project.combine(tasks.to_vec()).await;
    assert!(
        report.text.contains("Partial verification") && report.text.contains("not run"),
        "{}",
        report.text
    );
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert!(combined.checks.is_empty(), "{:?}", combined.checks);
    assert_eq!(report.status, ToolExecutionStatus::Failed);
}

#[tokio::test]
async fn package_batch_independent_tasks_cannot_see_each_other_in_a_full_plan() {
    let project = Project::new("[verification]\ntest = ['test -f a/new && test -f b/new']\n").await;
    std::fs::write(
        project.root.join("Cargo.toml"),
        "[workspace]\nmembers = ['a','b']\n",
    )
    .unwrap();
    let tasks = [("a", "b"), ("b", "a")].map(|(owner, other)| {
        let folder = project.root.join(owner);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join("Cargo.toml"),
            crate::packages::test_utils::package(owner, ""),
        )
        .unwrap();
        std::fs::write(folder.join("private"), format!("marker-{owner}")).unwrap();
        let path = format!("{owner}/new");
        limited(
            task(
                owner,
                "writer",
                &[],
                vec![
                    read(&format!("{owner}/private")),
                    read(&format!("{other}/private")),
                    write(&path, "created"),
                ],
            ),
            &[&path],
        )
    });
    let report = project.combine(tasks.to_vec()).await;
    for (owner, other) in [("a", "b"), ("b", "a")] {
        let sent = project.script.results(owner).join("\n");
        assert!(sent.contains(&format!("marker-{owner}")), "{sent}");
        assert!(!sent.contains(&format!("marker-{other}")), "{sent}");
    }
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
}

fn write_pair(project: &Project) {
    std::fs::write(
        project.root.join("Cargo.toml"),
        "[workspace]\nmembers = ['a', 'b']\n",
    )
    .unwrap();
    for name in ["a", "b"] {
        let path = project.root.join(name);
        std::fs::create_dir_all(path.join("src")).unwrap();
        std::fs::write(
            path.join("Cargo.toml"),
            crate::packages::test_utils::package(name, ""),
        )
        .unwrap();
        std::fs::write(path.join("src/lib.rs"), "// starting point\n").unwrap();
    }
}

#[tokio::test]
async fn package_batch_repairs_conflicts_but_never_expands_a_missing_manifest() {
    let project = Project::new("").await;
    write_pair(&project);
    let file = "a/src/lib.rs";
    let mut second = vec![read(file), write(file, "// second\n")];
    second.extend([answer(), read(file), write(file, "// both\n")]);
    let report = project
        .combine(vec![
            limited(
                task(
                    "one",
                    "writer",
                    &[],
                    vec![read(file), write(file, "// first\n")],
                ),
                &[file],
            ),
            limited(task("two", "writer", &[], second), &[file]),
        ])
        .await;
    assert!(
        report.text.contains("missing manifest") && report.text.contains("Partial verification"),
        "{}",
        report.text
    );
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.checks[0].result, FinalResult::Failed);
    let summary = crate::tool::batch_summary(&report.text);
    assert!(summary.starts_with("Combined checks failed."), "{summary}");
    assert!(summary.contains("Partial verification"), "{summary}");
    assert!(summary.contains("missing manifest"), "{summary}");
    assert!(summary.contains("/finish"), "{summary}");
    assert!(!summary.contains("recovery merge"), "{summary}");
    let point = project
        .db
        .storage
        .recovery_point(&combined.recovery_id)
        .await
        .unwrap();
    let tree = point.worktree_path.unwrap();
    assert!(!tree.join("b").exists());
    assert_eq!(
        std::fs::read_to_string(tree.join(file)).unwrap(),
        "// both\n"
    );
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file(file), "// both\n");
    assert_eq!(project.file("b/src/lib.rs"), "// starting point\n");
}

#[tokio::test]
async fn package_batch_never_retries_a_conflict_in_another_packages_checkout() {
    let project = Project::new("[verification]\ntest = ['true']\n").await;
    std::fs::write(
        project.root.join("Cargo.toml"),
        "[workspace]\nmembers = ['a', 'b']\n",
    )
    .unwrap();
    for name in ["a", "b"] {
        let path = project.root.join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join("Cargo.toml"),
            crate::packages::test_utils::package(name, ""),
        )
        .unwrap();
        std::fs::write(path.join("private"), format!("marker-{name}")).unwrap();
    }
    let file = "a/private";
    let report = project
        .combine(vec![
            limited(
                task("one", "writer", &[], vec![read(file), write(file, "one")]),
                &[file],
            ),
            limited(
                task(
                    "two",
                    "writer",
                    &[],
                    vec![
                        read(file),
                        write(file, "two"),
                        answer(),
                        read("b/private"),
                        read(file),
                        write(file, "both"),
                    ],
                ),
                &[file],
            ),
            limited(
                task("other", "writer", &[], vec![write("b/public", "ok")]),
                &["b/public"],
            ),
        ])
        .await;
    let sent = project.script.results("two").join("\n");
    assert!(!sent.contains("marker-b"), "{sent}");
    assert!(
        report.text.contains("wider package access"),
        "{}",
        report.text
    );
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    let open = project.settled(2).await;
    assert!(open.iter().any(|entry| entry.task_id == "two"));
}

#[tokio::test]
async fn package_batch_rejects_targets_outside_the_selected_package() {
    let project = Project::new("").await;
    crate::packages::test_utils::write_shop(&project.root);
    let api = project.root.join("crates/api/Cargo.toml");
    let own =
        std::fs::read_to_string(&api).unwrap() + "\n[lib]\npath = '../docs-tool/private.rs'\n";
    std::fs::write(api, own).unwrap();
    let tasks =
        ["a", "b"].map(|id| limited(task(id, "writer", &[], vec![]), &["crates/api/src/lib.rs"]));
    let failure = project
        .call(tasks.to_vec(), StartedBy::Bonsai, CancellationToken::new())
        .await
        .expect_err("a target outside its folder needs explicit approval");
    assert!(
        format!("{failure:#}").contains("external Cargo target"),
        "{failure:#}"
    );
    assert!(project.script.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn package_batch_requires_explicit_packages_in_a_workspace() {
    let project = Project::new("").await;
    crate::packages::test_utils::write_shop(&project.root);
    for path in ["crates/old/src", "crates/a*/src/**"] {
        let tasks = ["a", "b"].map(|id| limited(task(id, "writer", &[], vec![]), &[path]));
        let failure = project
            .call(tasks.to_vec(), StartedBy::Bonsai, CancellationToken::new())
            .await
            .expect_err("an excluded project or ambiguous glob must not grant every package");
        assert!(format!("{failure:#}").contains("package"), "{failure:#}");
        assert!(project.script.requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn package_batch_does_not_run_an_unscoped_setup() {
    let project = Project::new("[worktree]\nsetup = ['echo bad > setup-was-run']\n").await;
    crate::packages::test_utils::write_shop(&project.root);
    let tasks = ["a", "b"].map(|id| limited(task(id, "writer", &[], vec![]), &["crates/api/**"]));
    let failure = project
        .call(tasks.to_vec(), StartedBy::Bonsai, CancellationToken::new())
        .await
        .expect_err("workspace setup cannot be bound to the task's packages");
    assert!(format!("{failure:#}").contains("setup"), "{failure:#}");
    assert!(project.script.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn package_batch_rechecks_changed_manifests_before_running_cargo() {
    let project = Project::new("").await;
    crate::packages::test_utils::write_shop(&project.root);
    let path = "crates/api/Cargo.toml";
    let edited = project.file(path) + "other = { path = '../docs-tool' }\n";
    let report = project
        .combine(vec![
            limited(
                task(
                    "manifest",
                    "writer",
                    &[],
                    vec![read(path), write(path, &edited)],
                ),
                &[path],
            ),
            limited(
                task("code", "writer", &[], vec![write("crates/api/new", "ok")]),
                &["crates/api/new"],
            ),
        ])
        .await;
    assert!(
        report.text.contains("outside the approved packages"),
        "{}",
        report.text
    );
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert!(combined.checks.is_empty(), "{:?}", combined.checks);
}

#[cfg(unix)]
#[tokio::test]
async fn package_batch_rejects_linked_steering_and_shared_input_ancestors() {
    use std::os::unix::fs::symlink;

    for case in [
        "staged",
        "dirty",
        "ancestor",
        "parent steering",
        "glob steering",
    ] {
        let project = Project::new("").await;
        crate::packages::test_utils::write_shop(&project.root);
        // With a glob, discovery rejects the symlink as a possible member
        // before any steering is loaded. Name the members explicitly as
        // well to exercise the separate ancestor check.
        if case == "parent steering" {
            let manifest = project.file("Cargo.toml").replace(
                "crates/*",
                r#"crates/core", "crates/api", "crates/web", "crates/docs-tool"#,
            );
            std::fs::write(project.root.join("Cargo.toml"), manifest).unwrap();
        }
        let other = project.root.join("crates/docs-tool");
        let private = other.join("config");
        std::fs::write(&private, "private marker").unwrap();
        let steering = project.root.join("AGENTS.md");
        match case {
            "staged" => {
                symlink(&private, &steering).unwrap();
                project.git(&["add", "AGENTS.md"]);
            }
            "dirty" => {
                std::fs::write(&steering, "public steering").unwrap();
                project.git(&["add", "AGENTS.md"]);
                project.git(&[
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.net",
                    "commit",
                    "-qm",
                    "ordinary steering",
                ]);
                let replacement = project.root.join("replacement");
                symlink(&private, &replacement).unwrap();
                std::fs::rename(replacement, &steering).unwrap();
            }
            "ancestor" => symlink(&other, project.root.join(".cargo")).unwrap(),
            _ => symlink(&private, project.root.join("crates/AGENTS.md")).unwrap(),
        }
        let tasks =
            ["a", "b"].map(|id| limited(task(id, "writer", &[], vec![]), &["crates/api/**"]));
        let failure = project
            .call(tasks.to_vec(), StartedBy::Bonsai, CancellationToken::new())
            .await
            .expect_err("the package has a linked shared input");
        let reason = if case == "glob steering" {
            "linked members"
        } else {
            "linked package input"
        };
        assert!(
            format!("{failure:#}").contains(reason),
            "{case}: {failure:#}"
        );
        assert!(project.script.requests.lock().unwrap().is_empty(), "{case}");
        assert!(
            project
                .db
                .storage
                .open_subagent_checkouts(project.session)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn package_batch_finishes_without_reading_an_unrelated_dirty_package() {
    use crate::finish::{CommitRequest, Destination};
    use crate::recovery::{WorktreeAfter, commit_worktree, preview_worktree};
    let project = Project::new("[verification]\ntest = ['true']\n").await;
    crate::packages::test_utils::write_shop(&project.root);
    project.git(&["config", "user.name", "test"]);
    project.git(&["config", "user.email", "test@example.net"]);
    let outside = "crates/docs-tool/notes";
    std::fs::write(project.root.join(outside), "original marker").unwrap();
    project.git(&["add", "crates", "cli", "Cargo.toml"]);
    project.git(&["commit", "-qm", "shop"]);
    // Signal a content read by Git. A status check on the whole project
    // would apply the clean filter as well as a full index snapshot.
    std::fs::write(
        project.root.join(".gitattributes"),
        format!("{outside} filter=probe\n"),
    )
    .unwrap();
    project.git(&[
        "config",
        "filter.probe.clean",
        "touch .git/unrelated-read; cat",
    ]);
    std::fs::write(project.root.join(outside), "dirty unrelated marker").unwrap();
    let marker = project.root.join(".git/unrelated-read");
    project.git(&["hash-object", outside]);
    assert!(
        marker.exists(),
        "positive control: Git should run the configured filter"
    );
    std::fs::remove_file(&marker).unwrap();

    let tasks = ["a", "b"].map(|id| {
        let path = format!("crates/api/src/{id}.rs");
        limited(
            task(id, "writer", &[], vec![write(&path, "// task\n")]),
            &[&path],
        )
    });
    let _report = project.combine(tasks.to_vec()).await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert!(
        !marker.exists(),
        "preparing the batch read an unrelated file"
    );
    let storage = &project.db.storage;
    let id = &combined.recovery_id;
    let preview = preview_worktree(storage, id, Default::default(), None)
        .await
        .unwrap();
    assert!(!marker.exists(), "finish preview read an unrelated file");
    assert_eq!(preview.files.len(), 2);
    let request = CommitRequest {
        revision: preview.revision,
        files: preview.files.into_iter().map(|file| file.path).collect(),
        message: "test: change shop".into(),
        destination: Destination::New("review-shop".into()),
    };
    let receipt = commit_worktree(storage, id, &request, WorktreeAfter::Remove)
        .await
        .unwrap();
    assert_eq!(receipt.files, 2);
    assert!(!marker.exists(), "finishing read an unrelated file");
    assert_eq!(project.file(outside), "dirty unrelated marker");
    assert_eq!(
        project.git(&["show", "review-shop:crates/docs-tool/notes"]),
        "original marker"
    );
}

#[tokio::test]
async fn package_batch_rejects_a_passing_test_that_rewrote_the_candidate() {
    let project = Project::new("").await;
    for (path, body) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = ['crates/*']\nresolver = '2'\n",
        ),
        (
            "crates/api/Cargo.toml",
            "[package]\nname = 'api'\nversion = '0.1.0'\n",
        ),
        (
            "crates/api/src/lib.rs",
            "compile_error!(\"original does not pass\");",
        ),
        ("crates/api/src/important.rs", "pub fn needed() {}"),
        (
            "crates/api/build.rs",
            r##"fn main() {
            std::fs::write("src/lib.rs", "#[test] fn temporary() {}").unwrap();
            std::fs::remove_file("src/important.rs").unwrap();
        }"##,
        ),
        (
            "crates/other/Cargo.toml",
            "[package]\nname = 'other'\nversion = '0.1.0'\n",
        ),
        ("crates/other/src/lib.rs", "// unrelated"),
    ] {
        let file = project.root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    let tasks = ["a", "b"].map(|id| {
        let path = format!("crates/api/src/{id}.rs");
        limited(
            task(id, "writer", &[], vec![write(&path, "// task\n")]),
            &[&path],
        )
    });
    let report = project.combine(tasks.to_vec()).await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    let [check] = combined.checks.as_slice() else {
        panic!("{}", report.text)
    };
    assert_eq!(check.result, FinalResult::FilesChanged, "{}", report.text);
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    let point = project
        .db
        .storage
        .recovery_point(&combined.recovery_id)
        .await
        .unwrap();
    let tree = point.worktree_path.unwrap();
    for path in ["crates/api/src/lib.rs", "crates/api/src/important.rs"] {
        assert_eq!(
            std::fs::read_to_string(tree.join(path)).unwrap(),
            project.file(path)
        );
    }
}

#[tokio::test]
async fn package_batch_reserves_shell_checks_for_the_combined_workspace() {
    // Committed files have identical tree IDs in the sparse and the full
    // checkout. The command succeeds only with the other member absent.
    const CHECK: &str = "test ! -f b/Cargo.toml";
    let project = Project::new(&format!("[verification]\ntest = ['{CHECK}']\n")).await;
    write_pair(&project);
    project.git(&["add", "a", "b", "Cargo.toml"]);
    project.git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.net",
        "commit",
        "-qm",
        "workspace",
    ]);
    let path = "a/src/new.rs";
    let report = project
        .combine(vec![
            limited(
                task(
                    "change",
                    "writer",
                    &[],
                    vec![write(path, "// new\n"), bash(CHECK)],
                ),
                &[path],
            ),
            limited(
                task("inspect", "writer", &[], vec![read("b/src/lib.rs")]),
                &["b/src/lib.rs"],
            ),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Failed,
        "{}",
        report.text
    );
    // A package worker has no shell. Even an explicit attempt cannot
    // produce a passing record for a differently populated checkout.
    assert!(
        report.section("change").contains("No checks recorded."),
        "{}",
        report.text
    );
    assert!(
        report.text.contains(&format!("Checks: `{CHECK}` failed")),
        "{}",
        report.text
    );
    assert!(
        report.text.contains("Combined the results of 'change'"),
        "{}",
        report.text
    );
    assert!(!project.root.join(path).exists());
}

#[tokio::test]
async fn package_batch_separate_writers_respect_their_declared_packages() {
    let project = Project::new("").await;
    write_pair(&project);
    std::fs::write(project.root.join("b/private.txt"), "outside-package-marker").unwrap();
    let tasks = ["first", "second"].map(|id| {
        let path = format!("a/src/{id}.rs");
        limited(
            task(
                id,
                "writer",
                &[],
                vec![
                    read("a/src/lib.rs"),
                    read("b/private.txt"),
                    write(&path, "// added\n"),
                ],
            ),
            &[&path],
        )
    });
    let report = project.run(tasks.to_vec()).await;
    for id in ["first", "second"] {
        let request = project.script.requests.lock().unwrap()[id].clone();
        assert!(
            request.contains("starting point"),
            "the selected package must remain available"
        );
        assert!(
            !request.contains("outside-package-marker"),
            "unrelated content reached {id}"
        );
        let point = project
            .db
            .storage
            .recovery_point(&report.id(id))
            .await
            .unwrap();
        let tree = point.worktree_path.unwrap();
        assert!(tree.join(format!("a/src/{id}.rs")).is_file());
        assert!(!tree.join("b").exists(), "other member was materialized");
    }
    assert!(
        report.text.contains("Package checks pending"),
        "{}",
        report.text
    );
}
