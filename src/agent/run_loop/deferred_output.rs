use std::sync::{Arc, Mutex};

use crate::{
    agent::ContextReport,
    diff::FileDiff,
    output::{OutputDeliveryBarrier, OutputSink, SharedSink, ToolCallStart, ToolExecutionStatus},
};

/// How a model call's answer text reaches the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnswerDelivery {
    /// Hold every delta until the run loop decides: `flush` delivers it,
    /// `discard` drops it. For surfaces that cannot take back text they
    /// already printed (headless stdout, server and ACP streams). Each delta
    /// is also offered as an [`OutputSink::assistant_draft`], which a surface
    /// may show as provisional or ignore.
    Deferred,
    /// Forward deltas as they stream; `discard` withdraws what was shown via
    /// [`OutputSink::assistant_retracted`]. For surfaces that can retract.
    Live,
}

#[derive(Default)]
struct DeferredAssistantOutput {
    /// Answer text not yet forwarded. One growing buffer, not a `Vec` of
    /// per-delta `String`s: this sink sits on the per-token path, and the
    /// flush never needed the original delta boundaries — downstream sinks
    /// only append. In live mode it holds only a whitespace-only prefix, so
    /// a blank answer never opens a transcript cell it would have to retract.
    text: String,
    /// `assistant_done` arrived while nothing had been forwarded.
    done: bool,
    /// Live mode forwarded answer text that a discard must retract.
    streamed: bool,
}

/// Wraps one model call's sink so the run loop can decide, once the response
/// has fully arrived, whether its answer text is delivered or held back.
/// Reasoning and every other event pass straight through.
pub(super) struct DeferredAssistantSink {
    inner: SharedSink,
    delivery: AnswerDelivery,
    assistant: Mutex<DeferredAssistantOutput>,
}

impl DeferredAssistantSink {
    pub(super) fn new(inner: SharedSink) -> Arc<Self> {
        let delivery = if inner.retracts_streamed_answer() {
            AnswerDelivery::Live
        } else {
            AnswerDelivery::Deferred
        };
        Arc::new(Self {
            inner,
            delivery,
            assistant: Mutex::new(DeferredAssistantOutput::default()),
        })
    }

    /// Deliver the response's answer text: whatever is still buffered (all
    /// of it when deferred, at most a whitespace prefix when live).
    pub(super) fn flush(&self) {
        let output = self.take_output();
        if !output.text.is_empty() {
            self.inner.assistant_delta(&output.text);
        }
        if output.done {
            self.inner.assistant_done();
        }
    }

    /// Hold the response's answer text back: drop the buffer, and withdraw
    /// anything a live surface already showed.
    pub(super) fn discard(&self) {
        let output = self.take_output();
        if output.streamed {
            self.inner.assistant_retracted();
        } else if self.delivery == AnswerDelivery::Deferred && !output.text.is_empty() {
            self.inner.assistant_draft_withdrawn();
        }
    }

    fn take_output(&self) -> DeferredAssistantOutput {
        self.assistant
            .lock()
            .map(|mut output| std::mem::take(&mut *output))
            .unwrap_or_default()
    }
}

impl OutputSink for DeferredAssistantSink {
    fn wants_context_updates(&self) -> bool {
        self.inner.wants_context_updates()
    }

    fn retracts_streamed_answer(&self) -> bool {
        self.inner.retracts_streamed_answer()
    }

    fn assistant_retracted(&self) {
        self.inner.assistant_retracted();
    }

    fn assistant_draft(&self, text: &str) {
        self.inner.assistant_draft(text);
    }

    fn assistant_draft_withdrawn(&self) {
        self.inner.assistant_draft_withdrawn();
    }

    fn assistant_delta(&self, text: &str) {
        let Ok(mut output) = self.assistant.lock() else {
            return;
        };
        match self.delivery {
            AnswerDelivery::Deferred => {
                output.text.push_str(text);
                drop(output);
                self.inner.assistant_draft(text);
            }
            AnswerDelivery::Live if output.streamed => {
                drop(output);
                self.inner.assistant_delta(text);
            }
            AnswerDelivery::Live => {
                output.text.push_str(text);
                if output.text.trim().is_empty() {
                    return;
                }
                let pending = std::mem::take(&mut output.text);
                output.streamed = true;
                drop(output);
                self.inner.assistant_delta(&pending);
            }
        }
    }

    fn assistant_done(&self) {
        let Ok(mut output) = self.assistant.lock() else {
            return;
        };
        if self.delivery == AnswerDelivery::Live && output.streamed {
            drop(output);
            self.inner.assistant_done();
        } else {
            output.done = true;
        }
    }

    fn reasoning_delta(&self, text: &str) {
        self.inner.reasoning_delta(text);
    }

    fn attempt_started(&self) {
        self.inner.attempt_started();
    }

    fn attempt_discarded(&self) {
        // The abandoned attempt's buffered answer text must go with it, or
        // the retry's deltas would splice onto it at the next flush. Live
        // text needs no separate retraction: the inner discard withdraws the
        // whole attempt.
        let _ = self.take_output();
        self.inner.attempt_discarded();
    }

    fn thinking(&self, text: &str) {
        self.inner.thinking(text);
    }

    fn tool_calls_started(&self, calls: &[ToolCallStart]) {
        self.inner.tool_calls_started(calls);
    }

    fn tool_started(&self, id: &str, name: &str, arguments: &str) {
        self.inner.tool_started(id, name, arguments);
    }

    fn command_spawned(&self, id: &str) {
        self.inner.command_spawned(id);
    }

    fn delegated_tool_phase(&self, name: &str, phase: crate::output::DelegatedToolPhase) {
        self.inner.delegated_tool_phase(name, phase);
    }

    fn tool_output(&self, id: &str, output: &str) {
        self.inner.tool_output(id, output);
    }

    fn tool_result(&self, id: &str, result: crate::protocol::ToolResult) {
        self.inner.tool_result(id, result);
    }

    fn tool_finished(&self, id: &str, result: &str, status: ToolExecutionStatus) {
        self.inner.tool_finished(id, result, status);
    }

    fn tool_finished_with_diff(
        &self,
        id: &str,
        result: &str,
        status: ToolExecutionStatus,
        diff: FileDiff,
    ) {
        self.inner.tool_finished_with_diff(id, result, status, diff);
    }

    fn delivery_barrier(&self) -> Option<OutputDeliveryBarrier> {
        self.inner.delivery_barrier()
    }

    fn workspace_changed(&self, paths: &[String], intent: &str) {
        self.inner.workspace_changed(paths, intent);
    }

    fn queued_user_message_sent(&self, id: u64, text: &str) {
        self.inner.queued_user_message_sent(id, text);
    }

    fn context_updated(&self, report: ContextReport) {
        self.inner.context_updated(report);
    }

    fn transient_status(&self, text: &str) {
        self.inner.transient_status(text);
    }

    fn status(&self, text: &str) {
        self.inner.status(text);
    }

    fn compaction_status(&self, text: &str) {
        self.inner.compaction_status(text);
    }

    fn error(&self, text: &str) {
        self.inner.error(text);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        output: Mutex<Vec<String>>,
        retracts: bool,
    }

    impl RecordingSink {
        fn retracting() -> Self {
            Self {
                retracts: true,
                ..Self::default()
            }
        }

        fn take(&self) -> Vec<String> {
            std::mem::take(
                &mut *self
                    .output
                    .lock()
                    .expect("recording sink mutex should not be poisoned"),
            )
        }

        fn record(&self, event: &str) {
            self.output
                .lock()
                .expect("recording sink mutex should not be poisoned")
                .push(event.to_string());
        }
    }

    impl OutputSink for RecordingSink {
        fn retracts_streamed_answer(&self) -> bool {
            self.retracts
        }

        fn assistant_retracted(&self) {
            self.record("retracted");
        }

        fn attempt_discarded(&self) {
            self.record("attempt_discarded");
        }

        fn assistant_delta(&self, text: &str) {
            self.output
                .lock()
                .expect("recording sink mutex should not be poisoned")
                .push(format!("delta:{text}"));
        }

        fn assistant_done(&self) {
            self.output
                .lock()
                .expect("recording sink mutex should not be poisoned")
                .push("done".to_string());
        }

        fn thinking(&self, text: &str) {
            self.output
                .lock()
                .expect("recording sink mutex should not be poisoned")
                .push(format!("thinking:{text}"));
        }
    }

    #[test]
    fn preserves_context_subscription_when_deferring_assistant_output() {
        let silent: SharedSink = Arc::new(crate::agent::SilentSink);
        assert!(!DeferredAssistantSink::new(silent).wants_context_updates());
        let subscriber: SharedSink = Arc::new(RecordingSink::default());
        assert!(DeferredAssistantSink::new(subscriber).wants_context_updates());
    }

    #[test]
    fn buffers_assistant_output_until_flush_and_forwards_other_output() {
        let inner = Arc::new(RecordingSink::default());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("hello");
        sink.assistant_delta(" world");
        sink.assistant_done();
        sink.thinking("working");

        assert_eq!(
            *inner
                .output
                .lock()
                .expect("recording sink mutex should not be poisoned"),
            vec!["thinking:working"]
        );

        sink.flush();

        assert_eq!(
            *inner
                .output
                .lock()
                .expect("recording sink mutex should not be poisoned"),
            vec!["thinking:working", "delta:hello world", "done"]
        );
    }

    #[test]
    fn retracting_surface_streams_answer_live_and_flush_adds_nothing() {
        let inner = Arc::new(RecordingSink::retracting());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("hello");
        assert_eq!(inner.take(), vec!["delta:hello"]);
        sink.assistant_delta(" world");
        sink.assistant_done();
        assert_eq!(inner.take(), vec!["delta: world", "done"]);

        sink.flush();
        assert!(inner.take().is_empty());
    }

    #[test]
    fn retracting_surface_discard_withdraws_streamed_answer() {
        let inner = Arc::new(RecordingSink::retracting());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("partial");
        sink.discard();

        assert_eq!(inner.take(), vec!["delta:partial", "retracted"]);
    }

    #[test]
    fn retracting_surface_holds_a_blank_answer_and_never_retracts_it() {
        let inner = Arc::new(RecordingSink::retracting());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("\n ");
        sink.assistant_done();
        assert!(inner.take().is_empty());
        sink.discard();
        assert!(inner.take().is_empty());

        // Text after a blank prefix carries the prefix with it.
        sink.assistant_delta("\n");
        sink.assistant_delta("answer");
        assert_eq!(inner.take(), vec!["delta:\nanswer"]);
    }

    #[test]
    fn retracting_surface_attempt_discard_replaces_answer_retraction() {
        let inner = Arc::new(RecordingSink::retracting());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("doomed");
        sink.attempt_discarded();
        // The retry's response is then held back without having streamed.
        sink.discard();

        assert_eq!(inner.take(), vec!["delta:doomed", "attempt_discarded"]);
    }

    #[test]
    fn deferring_surface_may_show_a_draft_until_the_answer_is_decided() {
        #[derive(Default)]
        struct DraftSink(Mutex<Vec<String>>);
        impl DraftSink {
            fn push(&self, event: String) {
                self.0
                    .lock()
                    .expect("draft sink mutex should not be poisoned")
                    .push(event);
            }
        }
        impl OutputSink for DraftSink {
            fn assistant_delta(&self, text: &str) {
                self.push(format!("final:{text}"));
            }
            fn assistant_draft(&self, text: &str) {
                self.push(format!("draft:{text}"));
            }
            fn assistant_draft_withdrawn(&self) {
                self.push("withdrawn".into());
            }
        }
        let inner = Arc::new(DraftSink::default());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("one ");
        sink.assistant_delta("two");
        sink.assistant_done();
        sink.flush();
        sink.assistant_delta("held");
        sink.discard();
        sink.discard();

        assert_eq!(
            *inner
                .0
                .lock()
                .expect("draft sink mutex should not be poisoned"),
            [
                "draft:one ",
                "draft:two",
                "final:one two",
                "draft:held",
                "withdrawn"
            ]
        );
    }

    #[test]
    fn deferring_surface_discard_drops_answer_unseen() {
        let inner = Arc::new(RecordingSink::default());
        let sink = DeferredAssistantSink::new(inner.clone());

        sink.assistant_delta("partial");
        sink.assistant_done();
        sink.discard();

        assert!(inner.take().is_empty());
    }
}
