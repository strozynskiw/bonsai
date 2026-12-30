use super::*;
use crate::workspace_trust::WorkspaceTrust;

#[tokio::test]
async fn file_suggestions_require_workspace_grants_and_current_trust() {
    let h = HttpFixture::new().await;
    let path = format!("/sessions/{}/mentions", h.f.id);
    let status = |query: &str| h.get(&format!("{path}?{query}")).send();
    assert_eq!(status("q=").await.unwrap().status(), StatusCode::FORBIDDEN);
    let trust = &h.f.factory.runtime.trust;
    trust.set_state(WorkspaceTrust::Trusted).await.unwrap();
    for (scopes, sessions) in [
        (vec!["read"], vec![]),
        (vec!["control"], vec![]),
        (vec!["read", "control"], vec![h.f.id.as_i64()]),
    ] {
        let token = h.token(&scopes, sessions, 3600).await;
        assert_eq!(
            h.client
                .get(format!("{}{path}?q=", h.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    for query in [
        "q=a&q=b",
        "q=%00",
        "q=&path=/tmp",
        &format!("q={}", "x".repeat(257)),
    ] {
        assert_eq!(
            status(query).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    let root = h.f.db.project_path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join(".gitignore"), "ignored*\n").unwrap();
    for file in [
        "src/Main file.rs",
        "ignored.rs",
        "icon.PNG",
        "icon.svg",
        ".env",
        "src/.hidden",
        "doc.md",
    ] {
        std::fs::write(root.join(file), "contents must never be returned").unwrap();
    }

    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("doc.md"), root.join("linked.rs")).unwrap();
    for i in 0..15 {
        std::fs::write(root.join(format!("sample-{i:02}.txt")), "").unwrap();
    }
    let icons: Value = status("q=icon").await.unwrap().json().await.unwrap();
    assert_eq!(icons["files"], json!(["icon.svg"]));
    let limited: Value = status("q=sample").await.unwrap().json().await.unwrap();
    assert_eq!(limited["partial"], true);
    assert_eq!(limited["files"].as_array().unwrap().len(), 12);
    assert_eq!(limited["files"][0], "sample-00.txt");
    let result: Value = status("q=mn%20frs")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../docs/server-contract.json")).unwrap();
    assert_eq!(result, fixture["mentions"]);
    let list: Value = status("q=").await.unwrap().json().await.unwrap();
    for file in ["ignored.rs", ".env", "src/.hidden", "linked.rs"] {
        assert!(!list["files"].as_array().unwrap().contains(&json!(file)));
    }
    assert!(list["files"].as_array().unwrap().contains(&json!("doc.md")));
    assert!(!list.to_string().contains("contents"));
    assert!(h.api.0.pool.loaded_ids().is_empty());
    trust.set_state(WorkspaceTrust::Restricted).await.unwrap();
    assert_eq!(status("q=").await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[cfg(unix)]
#[tokio::test]
async fn file_suggestions_follow_the_worktree_even_after_unloading() {
    let home = tempfile::TempDir::new().unwrap();
    let h = fork_tests::fork_fixture(home.path()).await;
    let id = h.f.id;
    let root = h.f.db.project_path();
    std::fs::write(root.join("base.txt"), "base").unwrap();
    h.api.0.pool.release_idle(id).await.unwrap();
    h.post(
        &format!("/sessions/{id}/resume"),
        json!({"request_id":"isolated","isolation":"worktree"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let worktree = h.api.0.pool.worktree(id).unwrap().canonicalize().unwrap();
    std::fs::write(root.join("checkout.txt"), "checkout").unwrap();
    std::fs::write(worktree.join("branch.txt"), "branch").unwrap();
    let path = format!("/sessions/{id}/mentions?q=");
    for loaded in [true, false] {
        if !loaded {
            h.api.0.pool.release_idle(id).await.unwrap();
        }
        let result: Value = h
            .get(&path)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["files"], json!(["base.txt", "branch.txt"]));
        assert_eq!(h.api.0.pool.get(id).is_some(), loaded);
    }
    std::fs::rename(&worktree, worktree.with_extension("moved")).unwrap();
    assert_eq!(
        h.get(&path).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    std::os::unix::fs::symlink(root, &worktree).unwrap();
    assert_eq!(
        h.get(&path).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn new_chat_mentions_require_workspace_access_without_a_session() {
    let h = HttpFixture::new().await;
    let path = "/mentions?q=car";
    assert_eq!(
        h.get(path).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    h.f.factory
        .runtime
        .trust
        .set_state(WorkspaceTrust::Trusted)
        .await
        .unwrap();
    for (scopes, sessions) in [
        (vec!["read"], vec![]),
        (vec!["control"], vec![]),
        (vec!["read", "control"], vec![h.f.id.as_i64()]),
    ] {
        let token = h.token(&scopes, sessions, 3600).await;
        assert_eq!(
            h.client
                .get(format!("{}{path}", h.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let root = h.f.db.project_path();
    std::fs::write(root.join("cart.rs"), "private contents").unwrap();
    std::fs::write(root.join(".cart"), "hidden").unwrap();
    let result: Value = h
        .get(path)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["files"], json!(["cart.rs"]));
    assert!(!result.to_string().contains("private contents"));
    assert!(h.api.0.pool.loaded_ids().is_empty());
}
