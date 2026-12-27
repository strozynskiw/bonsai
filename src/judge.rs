//! One isolated question to a model: no tools, no conversation, no screen.
//!
//! Policy checks (`llm_prompt` hooks and the approval reviewer) ask through
//! here. Callers frame every value they did not write themselves with
//! [`crate::tool::wrap_untrusted_content`].

use std::sync::Arc;
use std::time::Duration;

use async_openai::types::chat::{
    ChatCompletionRequestMessage, ChatCompletionRequestSystemMessageArgs,
    ChatCompletionRequestUserMessageArgs,
};
use tokio_util::sync::CancellationToken;

use crate::output::{OutputSink, SharedSink};
use crate::provider::{Provider, StreamedResponse};

struct NullSink;
impl OutputSink for NullSink {}

/// Why a question has no answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum JudgeError {
    #[error("could not build the request")]
    Request,
    #[error("provider call failed: {0}")]
    Provider(String),
    #[error("timed out after {0:?}")]
    TimedOut(Duration),
    #[error("call was interrupted")]
    Interrupted,
}

/// Ask `provider` once and wait at most `timeout`. Dropping the future stops
/// the request.
///
/// # Errors
///
/// Returns why there is no complete answer. There is no retry.
pub(crate) async fn ask(
    provider: &dyn Provider,
    system: &str,
    question: String,
    timeout: Duration,
) -> Result<StreamedResponse, JudgeError> {
    let messages = match (
        ChatCompletionRequestSystemMessageArgs::default()
            .content(system)
            .build(),
        ChatCompletionRequestUserMessageArgs::default()
            .content(question)
            .build(),
    ) {
        (Ok(system), Ok(user)) => [
            ChatCompletionRequestMessage::System(system),
            ChatCompletionRequestMessage::User(user),
        ],
        _ => return Err(JudgeError::Request),
    };
    let sink: SharedSink = Arc::new(NullSink);
    let cancellation = CancellationToken::new();
    let _stop = cancellation.clone().drop_guard();
    let response = tokio::time::timeout(
        timeout,
        provider.chat_stream(&messages, &[], cancellation, sink),
    )
    .await
    .map_err(|_| JudgeError::TimedOut(timeout))?
    .map_err(|error| JudgeError::Provider(format!("{error:#}")))?;
    if response.is_interrupted() {
        return Err(JudgeError::Interrupted);
    }
    Ok(response)
}
