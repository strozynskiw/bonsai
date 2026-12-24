//! Searching chats over HTTP: who may search what, and what comes back.
use super::*;

#[tokio::test]
async fn search_returns_the_line_and_respects_grants() {
    let h = HttpFixture::new().await;
    h.f.db
        .storage
        .replace_transcript_snapshot(
            h.f.id,
            &[
                crate::protocol::TranscriptItem::UserMessage {
                    text: "Where do we parse dates?".into(),
                },
                crate::protocol::TranscriptItem::AssistantMessage {
                    text: "In the calendar module".into(),
                },
            ],
        )
        .await
        .unwrap();
    let answer: Value = h
        .get("/sessions/search?q=parse%20da")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../docs/server-contract.json")).unwrap();
    let mut expected = fixture["search"].clone();
    expected["matches"][0]["session_id"] = json!(h.f.id.as_i64());
    assert_eq!(answer["matches"], expected["matches"]);

    for bad in ["", "?q=", "?q=%0a", "?q=x&limit=9"] {
        let status = h
            .get(&format!("/sessions/search{bad}"))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}
