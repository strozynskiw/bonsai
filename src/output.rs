#[cfg(test)]
use std::io::Write;
use std::sync::Arc;

use tokio::sync::watch;

use crate::agent::ContextReport;
use crate::diff::FileDiff;

pub use crate::protocol::ToolExecutionStatus;

/// One tool call as it begins, batched into [`OutputSink::tool_calls_started`]
/// so all calls in a turn surface to the UI in a single frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallStart {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Metadata about a delegated tool call, without its arguments or output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegatedToolPhase {
    Attempted,
    Reached,
    Succeeded,
}

/// A one-shot fence proving that every output event queued before it reached
/// the display reducer. Most sinks are synchronous and do not need one; the TUI
/// uses this to keep terminal tool state ordered before a parent run can wake or
/// finalize on a separate runtime channel.
#[derive(Debug)]
pub struct OutputDeliveryBarrier {
    delivered: watch::Receiver<bool>,
}

impl OutputDeliveryBarrier {
    /// Create the waiting side and the ordered marker a reducer must apply.
    pub fn pair() -> (Self, OutputDeliveryMarker) {
        let (delivered, receiver) = watch::channel(false);
        (
            Self {
                delivered: receiver,
            },
            OutputDeliveryMarker { delivered },
        )
    }

    /// Wait until the marker is applied. Returns `false` only when the display
    /// receiver disappeared, in which case no visible state remains to order.
    pub async fn wait(mut self) -> bool {
        if *self.delivered.borrow() {
            return true;
        }
        self.delivered.changed().await.is_ok() && *self.delivered.borrow()
    }
}

/// Ordered reducer marker paired with [`OutputDeliveryBarrier`]. Dropping the
/// marker closes the wait instead of stranding the producer during shutdown.
#[derive(Debug, Clone)]
pub struct OutputDeliveryMarker {
    delivered: watch::Sender<bool>,
}

impl OutputDeliveryMarker {
    /// Mark every preceding output event as applied by the reducer.
    pub fn acknowledge(&self) {
        let _ = self.delivered.send(true);
    }
}

impl ToolCallStart {
    /// Construct a start record from anything string-like (id, tool name, raw
    /// JSON arguments).
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }
}

pub trait OutputSink: Send + Sync {
    /// Reset surface-neutral evidence immediately before a foreground run.
    fn begin_completion_run(&self) {}
    /// Snapshot evidence observed during the current foreground run.
    fn completion_evidence(&self) -> Option<crate::completion_report::CompletionEvidenceSnapshot> {
        None
    }
    fn assistant_delta(&self, _text: &str) {}
    fn assistant_done(&self) {}
    fn reasoning_delta(&self, _text: &str) {}
    /// A provider attempt is about to stream. Display surfaces record a
    /// retraction floor here so [`Self::attempt_discarded`] can withdraw
    /// exactly this attempt's streamed output and nothing older.
    fn attempt_started(&self) {}
    /// The streaming attempt announced by [`Self::attempt_started`] was
    /// abandoned after emitting deltas: its output will never become the
    /// turn's response (the stream failed and will be retried, hit the
    /// generation budget, or errored terminally). Deltas are forwarded
    /// live so thinking renders as it streams; this event is how surfaces
    /// withdraw them afterwards so a retry's re-stream cannot splice into
    /// abandoned text. Wrapper sinks drop any buffered copy and forward.
    fn attempt_discarded(&self) {}
    /// Whether this surface can withdraw answer text it already displayed,
    /// via [`Self::assistant_retracted`]. The run loop decides what to do
    /// with a response (deliver it, or hold it back after truncation, a
    /// pending question, finalization, steering…) only once it has fully
    /// arrived. Sinks returning `false` (the default: printed stdout, the
    /// server and ACP event streams) receive answer text only after that
    /// decision; sinks returning `true` receive it live as it streams and get
    /// [`Self::assistant_retracted`] when the response is held back.
    fn retracts_streamed_answer(&self) -> bool {
        false
    }
    /// The answer text streamed since the last [`Self::attempt_started`] will
    /// not be delivered as the turn's response: withdraw it. Unlike
    /// [`Self::attempt_discarded`], the attempt itself completed, so its
    /// reasoning stays visible; only the answer text goes. Sent only to sinks
    /// whose [`Self::retracts_streamed_answer`] is `true`.
    fn assistant_retracted(&self) {}
    /// Provisional answer text, as it streams, for a surface that receives the
    /// answer itself only once it is final ([`Self::retracts_streamed_answer`]
    /// is `false`). It is never part of the record: the final text still
    /// arrives through [`Self::assistant_delta`] and replaces it.
    fn assistant_draft(&self, _text: &str) {}
    /// The provisional answer text will not be delivered: drop it.
    fn assistant_draft_withdrawn(&self) {}
    fn thinking(&self, _text: &str) {}
    fn tool_calls_started(&self, calls: &[ToolCallStart]) {
        for call in calls {
            self.tool_started(&call.id, &call.name, &call.arguments);
        }
    }
    fn tool_started(&self, _id: &str, _name: &str, _arguments: &str) {}
    /// A command process was successfully spawned for this tool call.
    fn command_spawned(&self, _id: &str) {}
    /// Observe a child tool's effect without forwarding its conversation.
    fn delegated_tool_phase(&self, _name: &str, _phase: DelegatedToolPhase) {}
    fn tool_output(&self, _id: &str, _output: &str) {}
    /// Deliver a complete structured payload; legacy sinks retain their display callbacks.
    fn tool_result(&self, id: &str, result: crate::protocol::ToolResult) {
        if result.status == ToolExecutionStatus::Started {
            self.tool_output(id, &result.preview);
        } else if let Some(diff) = result.diff() {
            self.tool_finished_with_diff(id, &result.preview, result.status, diff.clone());
        } else {
            self.tool_finished(id, &result.preview, result.status);
        }
    }
    fn tool_finished(&self, _id: &str, _result: &str, _status: ToolExecutionStatus) {}
    fn tool_finished_with_diff(
        &self,
        _id: &str,
        _result: &str,
        _status: ToolExecutionStatus,
        _diff: FileDiff,
    ) {
        let _ = _diff;
    }
    /// Queue a delivery fence after all preceding output. Returning `None`
    /// means callbacks are already synchronous or the sink has no reducer.
    fn delivery_barrier(&self) -> Option<OutputDeliveryBarrier> {
        None
    }
    /// Files Bonsai observed changing outside a structured edit result, such
    /// as mutations made by a successful shell command.
    fn workspace_changed(&self, _paths: &[String], _intent: &str) {}
    fn queued_user_message_sent(&self, _id: u64, _text: &str) {}
    /// Whether this sink consumes context reports. Agent callers can skip
    /// report construction and tokenization when the sink discards them.
    /// Defaults to true to preserve updates for existing subscribers.
    fn wants_context_updates(&self) -> bool {
        true
    }
    fn context_updated(&self, _report: ContextReport) {}
    /// An immediate confirmation that display surfaces may show without
    /// retaining in their transcript. Sinks without a transient surface retain
    /// the readable output by forwarding it to [`Self::status`].
    fn transient_status(&self, text: &str) {
        self.status(text);
    }
    /// A readable result, warning or notice that transcript surfaces retain.
    /// Use `thinking` or `transient_status` for replaceable execution progress.
    fn status(&self, _text: &str) {}
    /// A status specifically about context compaction. Routes to `status` by
    /// default; the TUI overrides it so consecutive compaction rows collapse.
    fn compaction_status(&self, text: &str) {
        self.status(text);
    }
    fn error(&self, _text: &str) {}
}

/// A minimal `OutputSink` writing to stdout for tests.
#[cfg(test)]
#[derive(Default)]
pub struct StdoutSink;

#[cfg(test)]
impl OutputSink for StdoutSink {
    fn assistant_delta(&self, text: &str) {
        print!("{}", text);
        let _ = std::io::stdout().flush();
    }

    fn assistant_done(&self) {
        println!();
    }

    fn reasoning_delta(&self, text: &str) {
        println!("\x1b[38;5;108m{}\x1b[0m", text);
    }

    fn thinking(&self, text: &str) {
        println!("\x1b[38;5;245m{}\x1b[0m", text);
    }

    fn tool_started(&self, id: &str, name: &str, arguments: &str) {
        println!("\x1b[36m[{}:{} running]\x1b[0m {}", name, id, arguments);
    }

    fn tool_output(&self, id: &str, output: &str) {
        println!("\x1b[2m[tool:{id} output] {output}\x1b[0m");
    }

    fn tool_finished(&self, id: &str, result: &str, status: ToolExecutionStatus) {
        let state = status.label();
        println!("\x1b[2m[tool:{id} {state}] {result}\x1b[0m");
    }

    fn tool_finished_with_diff(
        &self,
        id: &str,
        result: &str,
        status: ToolExecutionStatus,
        diff: FileDiff,
    ) {
        self.tool_finished(id, result, status);
        if diff.truncated {
            eprintln!("[diff:{} truncated]", diff.path);
        } else {
            eprintln!("[diff:{} ready]", diff.path);
        }
    }

    fn status(&self, text: &str) {
        println!("{}", text);
    }

    fn error(&self, text: &str) {
        eprintln!("{}", text);
    }
}

pub type SharedSink = Arc<dyn OutputSink>;

#[cfg(test)]
mod delivery_barrier_tests {
    use super::*;

    #[tokio::test]
    async fn marker_acknowledgement_releases_barrier() {
        let (barrier, marker) = OutputDeliveryBarrier::pair();

        marker.acknowledge();

        assert!(barrier.wait().await);
    }

    #[tokio::test]
    async fn dropped_marker_releases_barrier_as_undeliverable() {
        let (barrier, marker) = OutputDeliveryBarrier::pair();

        drop(marker);

        assert!(!barrier.wait().await);
    }
}
