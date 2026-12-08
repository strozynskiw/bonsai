use super::*;
use crate::output::OutputSink;

#[tokio::test]
async fn server_turn_checkpoints_preserve_the_prefix_across_resume() {
    let f = Fixture::new().await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.resume().await;
    f.controller
        .message(f.id, "checkpoint-first", "First checkpoint message")
        .await
        .unwrap();
    f.wait_idle().await;
    let prefix = f.controller.snapshot().await.unwrap().1.transcript();
    f.controller.release_idle().await.unwrap();
    f.resume().await;
    let receipt = f
        .controller
        .message(f.id, "checkpoint-second", "Second checkpoint message")
        .await
        .unwrap();
    f.wait_idle().await;
    let duplicate = f
        .controller
        .message(f.id, "checkpoint-second", "Second checkpoint message")
        .await
        .unwrap();
    assert_eq!(receipt.run_id, duplicate.run_id);
    let entries = f.db.storage.list_turn_checkpoints(f.id).await.unwrap();
    assert_eq!(
        entries.len(),
        2,
        "idempotent delivery must not checkpoint twice"
    );
    let checkpoints =
        f.db.storage
            .load_turn_checkpoints_from(f.id, entries.last().unwrap().0)
            .await
            .unwrap();
    assert_eq!(checkpoints[0].transcript_position, 0);
    assert_eq!(checkpoints[1].transcript_position, prefix.len());
    assert_eq!(
        checkpoints[1].workspace,
        f.db.project_path().canonicalize().unwrap()
    );
    assert!(
        checkpoints
            .iter()
            .all(|checkpoint| checkpoint.workspace_journal.is_some())
    );
    let context = serde_json::to_string(&checkpoints[1].conversation.messages).unwrap();
    assert!(context.contains("First checkpoint message"));
    assert!(!context.contains("Second checkpoint message"));
    let transcript = f.controller.snapshot().await.unwrap().1.transcript();
    assert!(
        matches!(&transcript[checkpoints[1].transcript_position], crate::protocol::TranscriptItem::UserMessage { text } if text == "Second checkpoint message")
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
    let restored = crate::recovery::rewind::rewind_session(
        &f.db.storage,
        f.id,
        checkpoints[1].id,
        f.db.project_path(),
        &transcript,
        crate::workspace_trust::WorkspaceTrust::Restricted,
        crate::recovery::rewind::RewindMode::Conversation,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(&restored.transcript[..prefix.len()]).unwrap(),
        serde_json::to_value(&prefix).unwrap(),
        "the existing rewind engine must recover the exact pre-message prefix"
    );
    assert_eq!(
        serde_json::to_string(&restored.conversation.unwrap().messages).unwrap(),
        context
    );
}

#[tokio::test]
async fn interrupted_server_turn_keeps_its_finished_checkpoint_without_duplicate_admission() {
    let f = Fixture::new().await;
    f.resume().await;
    let first = f
        .controller
        .message(
            f.id,
            "checkpoint-interrupt",
            "Interrupt this checkpointed turn",
        )
        .await
        .unwrap();
    f.wait_calls(1).await;
    let duplicate = f
        .controller
        .message(
            f.id,
            "checkpoint-interrupt",
            "Interrupt this checkpointed turn",
        )
        .await
        .unwrap();
    assert_eq!(first.run_id, duplicate.run_id);
    f.controller.interrupt(f.id).await.unwrap();
    f.wait_idle().await;
    f.controller.release_idle().await.unwrap();
    let entries = f.db.storage.list_turn_checkpoints(f.id).await.unwrap();
    assert_eq!(entries.len(), 1);
    let checkpoints =
        f.db.storage
            .load_turn_checkpoints_from(f.id, entries[0].0)
            .await
            .unwrap();
    assert_eq!(checkpoints[0].transcript_position, 0);
    assert!(
        checkpoints[0].workspace_journal.is_some(),
        "interruption still finishes the observed file journal"
    );
    assert!(
        !serde_json::to_string(&checkpoints[0].conversation.messages)
            .unwrap()
            .contains("Interrupt this checkpointed turn")
    );
}

#[test]
fn server_checkpoint_positions_include_archived_and_buffered_rows() {
    use crate::protocol::TranscriptItem;
    let sink = super::super::sink::SessionSink::new(vec![TranscriptItem::UserMessage {
        text: "Archived".into(),
    }]);
    sink.reasoning_delta("Earlier reasoning");
    sink.assistant_delta("Earlier answer");
    let position = sink.user_image_message("Image prompt", &[]);
    assert_eq!(position, 3);
    assert!(
        matches!(&sink.transcript()[position], TranscriptItem::UserImageMessage { text, .. } if text == "Image prompt")
    );
    sink.assistant_delta(" \n ");
    let next = sink.user_message("Text prompt");
    assert_eq!(
        next, 4,
        "whitespace that flushes away cannot shift the checkpoint"
    );
    assert!(
        matches!(&sink.transcript()[next], TranscriptItem::UserMessage { text } if text == "Text prompt")
    );
}
