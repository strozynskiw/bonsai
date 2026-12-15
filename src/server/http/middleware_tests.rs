use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tower::ServiceExt;

#[tokio::test]
async fn disconnected_mutation_settles_before_releasing_its_permit() {
    let semaphore = Arc::new(Semaphore::new(1));
    let permit = Arc::new(semaphore.clone().acquire_owned().await.unwrap());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let settled = Arc::new(AtomicBool::new(false));
    let router = Router::new()
        .route(
            "/mutation",
            post({
                let started = started.clone();
                let release = release.clone();
                let settled = settled.clone();
                move || async move {
                    started.notify_one();
                    release.notified().await;
                    settled.store(true, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        )
        .layer(middleware::from_fn(dispatch));
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/mutation")
        .body(Body::from("{}"))
        .unwrap();
    request.extensions_mut().insert(Identity {
        digest: String::new(),
        token: crate::storage::server_api::ApiToken {
            id: String::new(),
            workspace: String::new(),
            sessions: Vec::new(),
            scopes: Vec::new(),
            expires_at_ms: 0,
        },
        request: "disconnect-test".into(),
    });
    request.extensions_mut().insert(permit);
    let request = tokio::spawn(async move { router.oneshot(request).await });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(semaphore.available_permits(), 0);
    release.notify_one();
    let _permit = tokio::time::timeout(Duration::from_secs(5), semaphore.acquire())
        .await
        .unwrap()
        .unwrap();
    assert!(settled.load(Ordering::SeqCst));
}
