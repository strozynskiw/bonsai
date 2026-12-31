use super::*;
use crate::protocol::{OutputTruncation, ToolResultContent, TranscriptItem};
use crate::tool::saved_output::FOLDER;

fn shortened(name: &str) -> TranscriptItem {
    let mut activity = crate::protocol::inspection::tests::activity(
        crate::protocol::inspection::tests::evidence(),
    );
    activity.id = name.into();
    activity.status = crate::protocol::ToolStatus::Succeeded;
    let result = activity.tool_result.as_mut().unwrap();
    result.status = crate::protocol::ToolExecutionStatus::Succeeded;
    result.inspection = None;
    result.content = ToolResultContent::Command {
        rendered: "first lines".into(),
        stdout: "first lines".into(),
        stderr: String::new(),
        exit_code: Some(0),
        timed_out: false,
        truncation: Some(OutputTruncation {
            path: format!("{FOLDER}/{name}"),
            total_chars: 40_000,
            preview_chars: 11,
        }),
    };
    TranscriptItem::ToolActivity(activity)
}

#[tokio::test]
async fn a_chat_opens_only_the_output_its_own_commands_saved() {
    let h = HttpFixture::new().await;
    let folder = std::path::Path::new(&h.api.0.root).join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    let (own, other, gone) = ("bash_1_2_3.txt", "bash_4_5_6.txt", "bash_7_8_9.txt");
    std::fs::write(
        folder.join(own),
        "line 1\nAuthorization: Bearer abcdefghijklmnopqrstuvwxyz\n",
    )
    .unwrap();
    std::fs::write(folder.join(other), "from another chat").unwrap();
    h.f.db
        .storage
        .replace_transcript_snapshot(h.f.id, &[shortened(own), shortened(gone)])
        .await
        .unwrap();
    let path = |name: &str| format!("/sessions/{}/outputs/{name}", h.f.id);

    let response = h.get(&path(own)).send().await.unwrap();
    let status = response.status();
    let value: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["path"], format!("{FOLDER}/{own}"));
    assert_eq!(value["truncated"], false);
    let text = value["text"].as_str().unwrap();
    assert!(text.starts_with("line 1\n"), "{text}");
    assert!(!text.contains("abcdefghijklmnopqrstuvwxyz"), "{text}");

    for (name, code) in [
        (other, "not_found"),
        (gone, "output_gone"),
        (".gitignore", "not_found"),
        ("..%2F..%2FREADME.md", "not_found"),
    ] {
        let response = h.get(&path(name)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{name}");
        let value: Value = response.json().await.unwrap();
        assert_eq!(value["error"]["code"], code, "{name}");
    }
}
