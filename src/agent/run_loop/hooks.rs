//! The two hook events around a whole turn: a message on its way to the model
//! and an answer that is about to end the run.

use super::*;
use crate::hooks::{HookContext, HookDecision, HookEvent, NOTICE_PREFIX};

/// How often `Stop` hooks may send one answer back. A hook that never agrees
/// must not keep the agent, and the bill, running.
pub(super) const MAX_STOP_RETURNS: usize = 3;

impl Agent {
    /// Ask the `UserPromptSubmit` hooks about a message nobody has recorded
    /// yet. `None` means that the run was cancelled meanwhile.
    pub(super) async fn ask_prompt_hooks(
        &self,
        text: &str,
        cancellation: Option<&CancellationToken>,
        sink: &SharedSink,
    ) -> Option<HookDecision> {
        if !self.hooks.listens_to(HookEvent::UserPromptSubmit) {
            return Some(HookDecision::Continue);
        }
        let prompt = crate::redact::redact(text);
        let context = HookContext {
            prompt: Some(&prompt),
            ..HookContext::default()
        };
        self.fire_turn_hooks(HookEvent::UserPromptSubmit, context, cancellation, sink)
            .await
    }

    /// Ask the `Stop` hooks about the answer. `None` means cancelled.
    pub(super) async fn ask_stop_hooks(
        &self,
        answer: &str,
        sent_back: usize,
        cancellation: &CancellationToken,
        sink: &SharedSink,
    ) -> Option<HookDecision> {
        if !self.hooks.listens_to(HookEvent::Stop) {
            return Some(HookDecision::Continue);
        }
        if crate::recovery::rewind::journal_is_active() {
            crate::recovery::rewind::mark_unavailable(
                "configured hooks can change files outside the checkpoint journal",
            );
        }
        let answer = crate::hooks::truncate_excerpt(&crate::redact::redact(answer));
        let context = HookContext {
            output_excerpt: Some(&answer),
            sent_back: Some(sent_back),
            ..HookContext::default()
        };
        self.fire_turn_hooks(HookEvent::Stop, context, Some(cancellation), sink)
            .await
    }

    async fn fire_turn_hooks(
        &self,
        event: HookEvent,
        context: HookContext<'_>,
        cancellation: Option<&CancellationToken>,
        sink: &SharedSink,
    ) -> Option<HookDecision> {
        let cancelled = async {
            match cancellation {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let outcome = tokio::select! {
            biased;
            () = cancelled => return None,
            outcome = self.hooks.fire(event, context) => outcome,
        };
        emit_hook_warnings(sink, &outcome.warnings);
        Some(outcome.decision)
    }

    /// Messages that came in while the agent worked, without those a hook
    /// stopped. Each stopped one leaves the queue with its reason.
    pub(super) async fn admit_queued_messages(
        &self,
        queued: Vec<QueuedUserMessage>,
        sink: &SharedSink,
    ) -> Vec<QueuedUserMessage> {
        let mut admitted = Vec::with_capacity(queued.len());
        for mut message in queued {
            let decision = self
                .ask_prompt_hooks(&message.input.text, self.input_cancellation.as_ref(), sink)
                .await;
            match decision {
                Some(HookDecision::Block { reason }) => {
                    sink.queued_user_message_sent(message.id, &message.transcript_text);
                    sink.status(&prompt_blocked_notice(&reason));
                    continue;
                }
                Some(HookDecision::AddContext { text }) => {
                    message.input.add_hook_context(text);
                }
                // The cancelled run stops before it asks the model again.
                None | Some(HookDecision::Continue | HookDecision::ModifyArgs { .. }) => {}
            }
            admitted.push(message);
        }
        admitted
    }
}

impl UserInput {
    pub(super) fn add_hook_context(&mut self, body: String) {
        self.references.push(UntrustedReference {
            source: "context from the user's own UserPromptSubmit hook".to_owned(),
            body,
        });
    }
}

fn prompt_blocked_notice(reason: &str) -> String {
    format!("{NOTICE_PREFIX} This message was not sent to the model: {reason}")
}

/// The run of a message that a hook stopped. The model never saw it.
pub(super) fn prompt_blocked(reason: &str, sink: &SharedSink) -> AgentRunResult {
    sink.status(&prompt_blocked_notice(reason));
    AgentRunResult::Incomplete {
        output: String::new(),
        failure: CompletionGuardFailure::hook(CompletionGap::PromptBlocked, reason),
    }
}
