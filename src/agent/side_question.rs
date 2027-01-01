//! `/btw`: one question about the conversation that never becomes part of it.
//!
//! A run holds the agent for as long as it works, so the question cannot wait
//! for it. Each model request leaves a copy here, and the side question adds
//! itself to that copy. Between runs the agent builds the next request
//! instead. The answer comes from a provider of its own: the conversation, its
//! tools and its request history stay as they are. Only the cost is added to
//! the session.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_openai::types::chat::{ChatCompletionRequestMessage, ChatCompletionTool};
use tokio_util::sync::CancellationToken;

use super::messages::user_text_message;
use super::types::PreparedModelRequest;
use super::{Agent, SideCallUsage, UsageBaseline};
use crate::output::{OutputSink, SharedSink};
use crate::provider::{
    NativeReplayStore, ProviderRequestContext, ProviderRequestOptions, StreamedResponse,
    ToolCallIdentityStore,
};
use crate::tool::SubagentProviderConfig;

pub(crate) const MAX_QUESTION_CHARS: usize = 4_000;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);
/// How long a question waits for a run that has not sent a request yet.
const REQUEST_WAIT: Duration = Duration::from_secs(10);
/// A model can still try a tool. It is not run, and the model is asked again.
const MAX_ATTEMPTS: usize = 2;

const INSTRUCTIONS: &str = "The user asks a side question about this conversation. Answer it directly and briefly \
from what is already above. No tool can run for this answer, so do not call one. If the conversation does not hold \
the answer, say so. A step that the agent just started may still be running and is not shown above. Do not continue the task and do not announce next steps.\n\nSide question: ";

/// Why a side question has no answer. The texts are shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SideQuestionError {
    #[error("Type a question after /btw.")]
    Empty,
    #[error("A side question can have at most {MAX_QUESTION_CHARS} characters.")]
    TooLong,
    #[error("The last side question is still being answered.")]
    Busy,
    #[error("The agent has not sent its first request yet. Ask again in a moment.")]
    NotReady,
    #[error("This session has used its budget.")]
    Budget,
    #[error("The model gave no answer. Ask again, or send it as a normal message.")]
    NoAnswer,
    #[error("The model did not answer in time.")]
    TimedOut,
    #[error("The side question was stopped.")]
    Stopped,
    #[error("The model could not be reached: {0}")]
    Provider(String),
}

impl SideQuestionError {
    /// The code of the HTTP API.
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::Empty | Self::TooLong => "invalid_question",
            Self::Busy => "question_busy",
            Self::NotReady => "question_not_ready",
            Self::Budget => "budget_exhausted",
            Self::NoAnswer => "no_answer",
            Self::TimedOut => "answer_timeout",
            Self::Stopped => "question_stopped",
            Self::Provider(_) => "provider_error",
        }
    }
}

type ConnectFuture = Pin<Box<dyn Future<Output = SubagentProviderConfig> + Send>>;
type Connect = Box<dyn Fn() -> ConnectFuture + Send + Sync>;

/// What the conversation would send next, without the question.
#[derive(Clone)]
struct ConversationRequest {
    messages: Vec<ChatCompletionRequestMessage>,
    tools: Arc<Vec<ChatCompletionTool>>,
    context: ProviderRequestContext,
    cache_key: String,
    tool_call_identities: ToolCallIdentityStore,
    native_replay: NativeReplayStore,
}

/// Side questions of one agent. Surfaces keep a handle, because a running turn
/// holds the agent itself.
#[derive(Default)]
pub(crate) struct SideQuestions {
    connect: Option<Connect>,
    sent: Mutex<Option<ConversationRequest>>,
    /// Calls the session has not counted yet, with the conversation they
    /// belong to.
    uncounted: Mutex<Vec<(String, SideCallUsage)>>,
    asking: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for SideQuestions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SideQuestions")
            .field("connected", &self.connect.is_some())
            .finish_non_exhaustive()
    }
}

/// What a surface keeps its agent in.
pub(crate) trait AgentHolder: Send {
    fn agent(&mut self) -> &mut Agent;
}

impl AgentHolder for Agent {
    fn agent(&mut self) -> &mut Agent {
        self
    }
}

impl AgentHolder for crate::runtime::RuntimeCore {
    fn agent(&mut self) -> &mut Agent {
        &mut self.agent
    }
}

struct SilentSink;
impl OutputSink for SilentSink {}

impl SideQuestions {
    /// `connect` opens the session's current model for one question.
    pub(crate) fn new(connect: impl Fn() -> ConnectFuture + Send + Sync + 'static) -> Self {
        Self {
            connect: Some(Box::new(connect)),
            ..Self::default()
        }
    }

    /// Answer `question` from the conversation that `agent` holds.
    ///
    /// # Errors
    /// Returns a reason to show to the user.
    pub(crate) async fn ask(
        &self,
        agent: &tokio::sync::Mutex<impl AgentHolder>,
        question: &str,
        cancellation: CancellationToken,
    ) -> Result<String, SideQuestionError> {
        let question = question.trim();
        if question.is_empty() {
            return Err(SideQuestionError::Empty);
        }
        if question.chars().count() > MAX_QUESTION_CHARS {
            return Err(SideQuestionError::TooLong);
        }
        let Some(connect) = &self.connect else {
            return Err(SideQuestionError::NotReady);
        };
        let _asking = self
            .asking
            .try_lock()
            .map_err(|_| SideQuestionError::Busy)?;
        let answer = async {
            let request = self.conversation(agent).await?;
            self.answer(connect().await, request, question, &cancellation)
                .await
        };
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(SideQuestionError::Stopped),
            answer = tokio::time::timeout(ANSWER_TIMEOUT, answer) => {
                answer.unwrap_or(Err(SideQuestionError::TimedOut))
            }
        }
    }

    /// The next request of an idle agent, or the last one of a running turn.
    async fn conversation(
        &self,
        agent: &tokio::sync::Mutex<impl AgentHolder>,
    ) -> Result<ConversationRequest, SideQuestionError> {
        let waiting = tokio::time::Instant::now();
        loop {
            if let Ok(mut holder) = agent.try_lock() {
                let agent = holder.agent();
                agent.count_side_questions();
                if agent.session_budget_exhaustion().is_some() {
                    return Err(SideQuestionError::Budget);
                }
                return Ok(agent.conversation_request());
            }
            if let Some(request) = self.last_sent().clone() {
                return Ok(request);
            }
            if waiting.elapsed() >= REQUEST_WAIT {
                return Err(SideQuestionError::NotReady);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn answer(
        &self,
        mut config: SubagentProviderConfig,
        request: ConversationRequest,
        question: &str,
        cancellation: &CancellationToken,
    ) -> Result<String, SideQuestionError> {
        let provider = &mut config.provider;
        provider.set_conversation_cache_key(&request.cache_key);
        provider.set_tool_call_identity_store(request.tool_call_identities);
        provider.set_native_replay_store(request.native_replay);
        let mut messages = request.messages;
        messages.push(user_text_message(&format!("{INSTRUCTIONS}{question}")));
        for _ in 0..MAX_ATTEMPTS {
            // Dropping the future also stops the request.
            let token = cancellation.child_token();
            let _stop = token.clone().drop_guard();
            let sink: SharedSink = Arc::new(SilentSink);
            let mut call = UncountedCall {
                questions: self,
                config: &config,
                cache_key: &request.cache_key,
                started_at_ms: crate::util::time::now_ms(),
                counted: false,
            };
            let response = config
                .provider
                .chat_stream_with_context(
                    &messages,
                    &request.tools,
                    ProviderRequestOptions::default(),
                    &request.context,
                    token,
                    sink,
                )
                .await;
            call.count(response.as_ref().ok());
            let response = response.map_err(|error| {
                let reason = crate::redact::redact(&format!("{error:#}")).into_owned();
                SideQuestionError::Provider(reason)
            })?;
            if response.is_interrupted() {
                return Err(SideQuestionError::Stopped);
            }
            let text = crate::util::ansi::strip_terminal_controls(response.content.trim());
            if !text.trim().is_empty() {
                return Ok(text.trim().to_owned());
            }
        }
        Err(SideQuestionError::NoAnswer)
    }

    fn last_sent(&self) -> std::sync::MutexGuard<'_, Option<ConversationRequest>> {
        self.sent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_uncounted(&self, cache_key: &str) -> Vec<SideCallUsage> {
        std::mem::take(
            &mut *self
                .uncounted
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
        .into_iter()
        // Another session may have been opened while the question ran.
        .filter_map(|(key, usage)| (key == cache_key).then_some(usage))
        .collect()
    }
}

/// One model call. Stopping it early still leaves a usage record, because the
/// provider may bill a call that nobody waited for.
struct UncountedCall<'a> {
    questions: &'a SideQuestions,
    config: &'a SubagentProviderConfig,
    cache_key: &'a str,
    started_at_ms: i64,
    counted: bool,
}

impl UncountedCall<'_> {
    fn count(&mut self, response: Option<&StreamedResponse>) {
        self.counted = true;
        let usage = SideCallUsage::side_question(self.config, response, self.started_at_ms);
        self.questions
            .uncounted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((self.cache_key.to_owned(), usage));
    }
}

impl Drop for UncountedCall<'_> {
    fn drop(&mut self) {
        if !self.counted {
            self.count(None);
        }
    }
}

/// Add what side questions cost to the session and save it. Waits for a
/// running turn, so surfaces call this after they have shown the answer.
///
/// # Errors
/// Returns a storage error. The usage is then saved with the next turn.
pub(crate) async fn save_usage(
    agent: &tokio::sync::Mutex<impl AgentHolder>,
    storage: &crate::storage::Storage,
    session: &crate::tool::SharedActiveSessionId,
) -> anyhow::Result<()> {
    let (session, totals, turns, start) = {
        let mut holder = agent.lock().await;
        let agent = holder.agent();
        let baseline = UsageBaseline::capture(agent);
        // A turn that counted them also saves them.
        if !agent.count_side_questions() {
            return Ok(());
        }
        let Some(session) = *session.lock().await else {
            return Ok(());
        };
        (
            session,
            agent.usage_totals(),
            agent.shared_usage_turns(),
            baseline.start(agent),
        )
    };
    crate::persistence::SnapshotTicket::new(storage, session)
        .lock_required()
        .await
        .persist_usage_checkpoint(totals, &turns, start)
        .await
}

impl Agent {
    pub(crate) fn side_questions(&self) -> Arc<SideQuestions> {
        self.side_questions.clone()
    }

    pub(crate) fn set_side_questions(&mut self, side_questions: SideQuestions) {
        self.side_questions = Arc::new(side_questions);
    }

    /// Returns whether there was anything to add.
    pub(super) fn count_side_questions(&mut self) -> bool {
        let calls = self
            .side_questions
            .take_uncounted(&self.conversation_cache_key);
        for call in &calls {
            self.usage.absorb_side_call(call);
        }
        !calls.is_empty()
    }

    /// Keep a copy of the request that a running turn is about to send.
    pub(super) fn share_request(
        &self,
        request: &PreparedModelRequest,
        tools: &Arc<Vec<ChatCompletionTool>>,
    ) {
        if self.side_questions.connect.is_none() {
            return;
        }
        let request = self.request_for_side_question(
            request.messages.clone(),
            request.context.clone(),
            tools.clone(),
        );
        *self.side_questions.last_sent() = Some(request);
    }

    /// The copy may belong to another session or to an older state.
    pub(super) fn forget_shared_request(&self) {
        *self.side_questions.last_sent() = None;
    }

    fn conversation_request(&self) -> ConversationRequest {
        let request = self
            .context_projection_for_controls(
                &self.messages,
                &self.message_ids,
                &self.context_controls,
            )
            .into_prepared_model_request();
        let (tools, _) = self.next_request_tools(self.mode);
        self.request_for_side_question(request.messages, request.context, tools.tools.clone())
    }

    fn request_for_side_question(
        &self,
        messages: Vec<ChatCompletionRequestMessage>,
        context: ProviderRequestContext,
        tools: Arc<Vec<ChatCompletionTool>>,
    ) -> ConversationRequest {
        ConversationRequest {
            messages,
            tools,
            // Without a response id nothing is added to the replay history.
            context: ProviderRequestContext {
                response_id: None,
                ..context
            },
            cache_key: self.conversation_cache_key.clone(),
            tool_call_identities: self.tool_call_identities.clone(),
            native_replay: self.native_replay.clone(),
        }
    }
}
