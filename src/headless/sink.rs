use std::io::{self, Write};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Result;
use serde::Serialize;

use super::*;
use crate::output::OutputSink;

type SharedWriter = Arc<StdMutex<Box<dyn Write + Send>>>;

/// Machine-readable headless output schema. The 1.x line keeps version 1
/// backward compatible; a breaking payload change must increment this value.
const HEADLESS_OUTPUT_SCHEMA_VERSION: u32 = 1;

/// Buffer short fragments while allowing long lines to stream with one label.
struct ProgressWriter {
    writer: io::BufWriter<Box<dyn Write + Send>>,
    reasoning_open: bool,
}

impl ProgressWriter {
    fn reasoning_delta(&mut self, text: &str) -> io::Result<()> {
        for part in text.split_inclusive('\n') {
            if !self.reasoning_open && part != "\n" {
                self.writer.write_all(b"[reasoning] ")?;
            }
            self.writer.write_all(part.as_bytes())?;
            self.reasoning_open = !part.ends_with('\n');
            if !self.reasoning_open {
                self.writer.flush()?;
            }
        }
        Ok(())
    }

    fn finish_reasoning(&mut self) -> io::Result<()> {
        if self.reasoning_open {
            self.writer.write_all(b"\n")?;
            self.reasoning_open = false;
            self.writer.flush()?;
        }
        Ok(())
    }
}

pub(crate) struct HeadlessSink {
    format: OutputFormat,
    stdout: SharedWriter,
    stderr: StdMutex<ProgressWriter>,
    assistant_output: StdMutex<String>,
    assistant_line_open: StdMutex<bool>,
    write_error: StdMutex<Option<String>>,
    stdout_closed: CancellationToken,
    recorder: TranscriptRecorder,
    completion_evidence: crate::completion_report::CompletionEvidenceCollector,
    managed_capture: StdMutex<Option<managed::ManagedCapture>>,
    /// `text` prints nothing but the checked answer to stdout.
    answer_held: bool,
}

impl HeadlessSink {
    pub(crate) fn stdio(format: OutputFormat) -> Self {
        Self::with_writers(format, Box::new(io::stdout()), Box::new(io::stderr()))
    }

    /// A sink that writes nothing, for `--report brief`: the final output is
    /// only captured, and the caller prints its own single object.
    pub(crate) fn silent() -> Self {
        Self::with_writers(
            OutputFormat::Json,
            Box::new(io::sink()),
            Box::new(io::sink()),
        )
    }

    /// Keep the streamed text out of stdout: with `--output-schema`, only an
    /// answer that matches may reach the program that reads it.
    pub(super) fn hold_answer(&mut self) {
        self.answer_held = true;
    }

    /// The managed verdict of the finished run, if one was recorded.
    pub(crate) fn take_managed_capture(&self) -> Option<managed::ManagedCapture> {
        self.managed_capture.lock().ok()?.take()
    }

    /// Print what a slash command returned. JSON formats get one object, also
    /// when the command failed.
    pub(super) fn finish_command(&self, report: &super::command::CommandReport) -> Result<()> {
        use crate::commands::CommandMessageKind;
        match self.format {
            OutputFormat::Text => {
                for message in &report.messages {
                    let line = format!("{}\n", message.text);
                    match message.kind {
                        CommandMessageKind::Status => self.write_stdout(&line),
                        CommandMessageKind::Error => self.write_stderr(&line),
                    }
                }
            }
            OutputFormat::Json | OutputFormat::StreamJson => {
                let mut result = serde_json::json!({
                    "type": "command_completed",
                    "schema_version": HEADLESS_OUTPUT_SCHEMA_VERSION,
                    "status": if report.exit_code == 0 { "completed" } else { "failed" },
                    "command": report.command,
                    "output": report.text(),
                });
                if let Some(session) = report.session_id {
                    result["session_id"] = session.into();
                }
                self.write_stdout(&format!("{result}\n"));
            }
        }
        self.finish_pending_writes()
    }

    pub(crate) fn finish_rewind(&self, session: SessionId, output: &str) -> Result<()> {
        match self.format {
            OutputFormat::Text => self.write_stdout(&format!("{output}\n")),
            OutputFormat::Json | OutputFormat::StreamJson => {
                let result = serde_json::json!({
                    "type": "rewind_completed",
                    "schema_version": HEADLESS_OUTPUT_SCHEMA_VERSION,
                    "status": "completed",
                    "session_id": session.as_i64(),
                    "output": output,
                });
                self.write_stdout(&format!("{result}\n"));
            }
        }
        self.finish_pending_writes()
    }

    #[cfg(test)]
    pub(crate) fn new(
        format: OutputFormat,
        stdout: Box<dyn Write + Send>,
        stderr: Box<dyn Write + Send>,
    ) -> Self {
        Self::with_writers(format, stdout, stderr)
    }

    fn with_writers(
        format: OutputFormat,
        stdout: Box<dyn Write + Send>,
        stderr: Box<dyn Write + Send>,
    ) -> Self {
        Self {
            format,
            stdout: Arc::new(StdMutex::new(stdout)),
            stderr: StdMutex::new(ProgressWriter {
                writer: io::BufWriter::new(stderr),
                reasoning_open: false,
            }),
            assistant_output: StdMutex::new(String::new()),
            assistant_line_open: StdMutex::new(false),
            write_error: StdMutex::new(None),
            stdout_closed: CancellationToken::new(),
            recorder: TranscriptRecorder::default(),
            completion_evidence: crate::completion_report::CompletionEvidenceCollector::default(),
            managed_capture: StdMutex::new(None),
            answer_held: false,
        }
    }

    pub(crate) fn user_message(&self, text: &str) {
        self.recorder.user_message(text);
    }

    /// A crash checkpoint must not consume the recorder used by final delivery.
    pub(super) fn checkpoint_transcript(
        &self,
        prefix: &[crate::protocol::TranscriptItem],
    ) -> Vec<crate::protocol::TranscriptItem> {
        let mut transcript = prefix.to_vec();
        transcript.extend(self.recorder.snapshot_with_attempt().0);
        transcript
    }

    pub(crate) fn take_transcript(&self) -> Vec<crate::protocol::TranscriptItem> {
        self.recorder.take()
    }

    pub(crate) fn tool_finished_at(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        finished_at_ms: i64,
    ) {
        self.recorder
            .tool_finished_at(id, result, status, None, finished_at_ms);
        self.completion_evidence
            .record_tool_result(id, result, status, None);
        self.record_tool_finished_output(id, result, status, None);
    }

    fn record_tool_finished_output(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        diff: Option<&crate::diff::FileDiff>,
    ) {
        let state = status.label();
        self.emit_tool_progress(&format!("[tool:{id} {state}] {result}"));
        if let Some(diff) = diff {
            self.emit_tool_progress(&format!("[diff:{} ready]", diff.path));
        }
        let _ = self.write_stream_event(&StreamToolFinishedEvent {
            event_type: "tool_finished",
            id,
            result,
            status,
            diff,
        });
    }

    pub(crate) fn finish(&self, output: &HeadlessFinalOutput) -> Result<()> {
        self.with_stderr(ProgressWriter::finish_reasoning);
        if let Some(outcome) = output.managed.as_ref()
            && let Ok(mut capture) = self.managed_capture.lock()
        {
            *capture = Some(managed::ManagedCapture {
                session_id: output.session_id,
                cost_micros: output.usage.cost_micros,
                outcome: outcome.clone(),
            });
        }
        match self.format {
            OutputFormat::Text if self.answer_held => {
                match &output.structured_output {
                    Some(answer) => self.write_stdout(&format!("{}\n", answer.text)),
                    None => self.write_stderr(&format!("{}\n", output.output.trim_end())),
                }
                self.write_text_summary(output);
            }
            OutputFormat::Text => {
                let assistant_output = self
                    .assistant_output
                    .lock()
                    .map(|value| value.clone())
                    .unwrap_or_default();
                if assistant_output.is_empty() && !output.output.is_empty() {
                    self.write_stdout(&output.output);
                    if !output.output.ends_with('\n') {
                        self.write_stdout("\n");
                    }
                } else if self
                    .assistant_line_open
                    .lock()
                    .map(|value| *value)
                    .unwrap_or(false)
                {
                    self.write_stdout("\n");
                }
                if let Ok(mut line_open) = self.assistant_line_open.lock() {
                    *line_open = false;
                }
                self.write_text_summary(output);
            }
            OutputFormat::Json => {
                self.write_versioned_json_stdout(output)?;
            }
            OutputFormat::StreamJson => {
                self.write_stream_event(&StreamFinalEvent {
                    event_type: "final",
                    final_output: output,
                })?;
            }
        }
        self.finish_pending_writes()
    }

    fn write_text_summary(&self, output: &HeadlessFinalOutput) {
        self.write_stderr(&format!("{}\n", output.completion_report.render_compact()));
        self.write_stderr(&format!(
            "Lifecycle: {} · Task: {}\n",
            output.session_lifecycle,
            output.task_outcome.label()
        ));
        if let Some(reason) = output.task_terminal_reason.as_ref() {
            self.write_stderr(&format!(
                "Task reason: {} · {}\n",
                reason.code.as_db_str(),
                reason.detail
            ));
        }
        self.write_stderr(&format!("Resume: bonsai -c {}\n", output.session_id));
    }

    pub(crate) fn finish_pending_writes(&self) -> Result<()> {
        self.with_stderr(ProgressWriter::finish_reasoning);
        if let Some(error) = self.take_write_error() {
            anyhow::bail!("{error}");
        }
        Ok(())
    }

    /// Stop streaming work when the downstream reader exits. Interrupting a
    /// single run must not invalidate the sink or cancel a subsequent run.
    pub(super) fn run_cancellation(&self) -> CancellationToken {
        self.stdout_closed.child_token()
    }

    /// Answer text can be buffered until the entire response is accepted.
    /// Detect a lost reader even when there is no write to report BrokenPipe.
    #[cfg(unix)]
    pub(super) fn watch_output_pipe(
        &self,
        output: impl std::os::fd::AsFd + Send + 'static,
    ) -> Option<RunWatch> {
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
        use nix::sys::stat::{SFlag, fstat};

        let kind = SFlag::from_bits_truncate(fstat(&output).ok()?.st_mode) & SFlag::S_IFMT;
        if !matches!(kind, SFlag::S_IFIFO | SFlag::S_IFSOCK) {
            return None;
        }
        let closed = self.stdout_closed.clone();
        Some(RunWatch::new(tokio::spawn(async move {
            // macOS requires an interest bit to report HUP. Writable is the
            // normal state, so use a nonblocking check and sleep between polls.
            let mut fds = [PollFd::new(output.as_fd(), PollFlags::POLLOUT)];
            let lost = PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL;
            while !closed.is_cancelled() {
                if poll(&mut fds, PollTimeout::ZERO).is_ok()
                    && fds[0]
                        .revents()
                        .is_some_and(|events| events.intersects(lost))
                {
                    closed.cancel();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })))
    }

    fn write_stdout(&self, text: &str) {
        if let Err(err) = Self::write_to(&self.stdout, text) {
            if err.kind() == io::ErrorKind::BrokenPipe {
                self.stdout_closed.cancel();
            }
            self.remember_write_error(err.to_string());
        }
    }

    /// Keep the notice out of stdout, including the versioned event stream.
    pub(super) fn approval_notice(&self) {
        self.write_stderr(
            "Headless ask mode denies edits and commands that need approval. Use --autonomy balanced for routine edits and tests.\n",
        );
    }

    fn write_stderr(&self, text: &str) {
        self.with_stderr(|progress| {
            progress.finish_reasoning()?;
            progress.writer.write_all(text.as_bytes())?;
            progress.writer.flush()
        });
    }

    fn with_stderr(&self, write: impl FnOnce(&mut ProgressWriter) -> io::Result<()>) {
        let result = self
            .stderr
            .lock()
            .map_err(|err| io::Error::other(format!("output lock poisoned: {err}")))
            .and_then(|mut progress| write(&mut progress));
        if let Err(err) = result {
            self.remember_write_error(err.to_string());
        }
    }

    fn write_to(writer: &SharedWriter, text: &str) -> io::Result<()> {
        let mut writer = writer
            .lock()
            .map_err(|err| io::Error::other(format!("output lock poisoned: {err}")))?;
        writer.write_all(text.as_bytes())?;
        writer.flush()
    }

    fn write_json_stdout<T: Serialize>(&self, value: &T) -> Result<()> {
        let mut line = serde_json::to_string(value)?;
        line.push('\n');
        self.write_stdout(&line);
        Ok(())
    }

    fn write_versioned_json_stdout<T: Serialize>(&self, value: &T) -> Result<()> {
        self.write_json_stdout(&VersionedJson {
            schema_version: HEADLESS_OUTPUT_SCHEMA_VERSION,
            payload: value,
        })
    }

    fn write_stream_event<T: Serialize>(&self, event: &T) -> Result<()> {
        if self.format == OutputFormat::StreamJson
            && let Err(err) = self.write_versioned_json_stdout(event)
        {
            tracing::error!(%err, "headless stream event serialization failed");
            return Err(err);
        }
        Ok(())
    }

    fn emit_progress(&self, text: &str) {
        match self.format {
            OutputFormat::Text | OutputFormat::Json => {
                self.write_stderr(&format!("{text}\n"));
            }
            OutputFormat::StreamJson => {
                let _ = self.write_stream_event(&StreamTextEvent {
                    event_type: "status",
                    text,
                });
            }
        }
    }

    fn emit_tool_progress(&self, text: &str) {
        if matches!(self.format, OutputFormat::Text | OutputFormat::Json) {
            self.write_stderr(&format!("{text}\n"));
        }
    }

    pub(crate) fn completion_evidence(
        &self,
    ) -> crate::completion_report::CompletionEvidenceSnapshot {
        self.completion_evidence.snapshot()
    }

    pub(crate) fn begin_completion_run(&self) {
        self.completion_evidence.begin_run();
    }

    pub(crate) fn record_completion_report(
        &self,
        report: &crate::completion_report::CompletionReport,
    ) {
        self.recorder
            .push(crate::protocol::TranscriptItem::CompletionReport(Box::new(
                report.clone(),
            )));
    }

    fn remember_write_error(&self, message: String) {
        if let Ok(mut slot) = self.write_error.lock()
            && slot.is_none()
        {
            *slot = Some(message);
        }
    }

    fn take_write_error(&self) -> Option<String> {
        self.write_error
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }
}

#[derive(Serialize)]
struct VersionedJson<'a, T> {
    schema_version: u32,
    #[serde(flatten)]
    payload: &'a T,
}

impl OutputSink for HeadlessSink {
    fn wants_context_updates(&self) -> bool {
        self.format == OutputFormat::StreamJson
    }

    fn begin_completion_run(&self) {
        self.completion_evidence.begin_run();
    }

    fn completion_evidence(&self) -> Option<crate::completion_report::CompletionEvidenceSnapshot> {
        Some(self.completion_evidence.snapshot())
    }

    fn assistant_delta(&self, text: &str) {
        if !text.is_empty() {
            self.with_stderr(ProgressWriter::finish_reasoning);
        }
        self.recorder.assistant_delta(text);
        if let Ok(mut output) = self.assistant_output.lock() {
            output.push_str(text);
        }
        if !text.is_empty()
            && let Ok(mut line_open) = self.assistant_line_open.lock()
        {
            *line_open = true;
        }
        match self.format {
            OutputFormat::Text if !self.answer_held => self.write_stdout(text),
            OutputFormat::Text | OutputFormat::Json => {}
            OutputFormat::StreamJson => {
                let _ = self.write_stream_event(&StreamTextEvent {
                    event_type: "assistant_delta",
                    text,
                });
            }
        }
    }

    fn assistant_done(&self) {
        self.with_stderr(ProgressWriter::finish_reasoning);
        self.recorder.assistant_done();
        let had_open_line = self
            .assistant_line_open
            .lock()
            .map(|value| *value)
            .unwrap_or(false);
        if self.format == OutputFormat::Text && !self.answer_held && had_open_line {
            self.write_stdout("\n");
        }
        if let Ok(mut line_open) = self.assistant_line_open.lock() {
            *line_open = false;
        }
    }

    fn reasoning_delta(&self, text: &str) {
        self.recorder.reasoning_delta(text);
        match self.format {
            OutputFormat::Text | OutputFormat::Json => {
                self.with_stderr(|progress| progress.reasoning_delta(text));
            }
            OutputFormat::StreamJson => {
                let _ = self.write_stream_event(&StreamTextEvent {
                    event_type: "reasoning_delta",
                    text,
                });
            }
        }
    }

    fn attempt_started(&self) {
        self.with_stderr(ProgressWriter::finish_reasoning);
        self.recorder.attempt_started();
    }

    fn attempt_discarded(&self) {
        self.recorder.attempt_discarded();
        match self.format {
            // Reasoning already went to stderr line-by-line and cannot be
            // unprinted; the note is how a reader knows those lines were
            // abandoned rather than part of the final turn.
            OutputFormat::Text | OutputFormat::Json => {
                self.write_stderr("[retry] discarded streamed output from a failed attempt\n");
            }
            OutputFormat::StreamJson => {
                let _ = self.write_stream_event(&StreamMarkerEvent {
                    event_type: "attempt_discarded",
                });
            }
        }
    }

    fn thinking(&self, text: &str) {
        self.emit_progress(text);
    }

    fn tool_started(&self, id: &str, name: &str, arguments: &str) {
        self.recorder.tool_started(id, name, arguments);
        self.completion_evidence
            .record_tool_started(id, name, arguments);
        self.emit_tool_progress(&format!("[{name}:{id} running] {arguments}"));
        let _ = self.write_stream_event(&StreamToolStartedEvent {
            event_type: "tool_started",
            id,
            name,
            arguments,
        });
    }

    fn tool_output(&self, id: &str, output: &str) {
        self.emit_tool_progress(&format!("[tool:{id} output] {output}"));
        let _ = self.write_stream_event(&StreamToolOutputEvent {
            event_type: "tool_output",
            id,
            output,
        });
    }

    fn tool_result(&self, id: &str, result: crate::protocol::ToolResult) {
        if result.status == crate::output::ToolExecutionStatus::Started {
            self.tool_output(id, &result.preview);
        } else {
            self.completion_evidence.record_tool_report(id, &result);
            self.record_tool_finished_output(id, &result.preview, result.status, result.diff());
            if let Some(changes) = &result.changes {
                self.completion_evidence.record_command_changes(changes);
            }
        }
        self.recorder.tool_result(id, result);
    }

    fn tool_finished(&self, id: &str, result: &str, status: crate::output::ToolExecutionStatus) {
        self.tool_result(
            id,
            crate::protocol::ToolResult::legacy(result.to_string(), status),
        );
    }

    fn tool_finished_with_diff(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        diff: crate::diff::FileDiff,
    ) {
        let mut typed = crate::protocol::ToolResult::legacy(result.to_string(), status);
        typed.content = crate::protocol::ToolResultContent::Edit {
            summary: result.to_string(),
            diff: Box::new(diff),
        };
        self.tool_result(id, typed);
    }

    fn workspace_changed(&self, paths: &[String], intent: &str) {
        self.completion_evidence
            .record_workspace_changes(paths, intent);
    }

    fn status(&self, text: &str) {
        self.emit_progress(text);
    }

    fn context_updated(&self, report: crate::agent::ContextReport) {
        let _ = self.write_stream_event(&StreamContextEvent::from_report(&report));
    }

    fn error(&self, text: &str) {
        match self.format {
            OutputFormat::Text | OutputFormat::Json => {
                self.write_stderr(&format!("{text}\n"));
            }
            OutputFormat::StreamJson => {
                let _ = self.write_stream_event(&StreamTextEvent {
                    event_type: "error",
                    text,
                });
            }
        }
    }
}

#[derive(Serialize)]
struct StreamTextEvent<'a> {
    #[serde(rename = "type")]
    event_type: &'static str,
    text: &'a str,
}

/// A payload-free lifecycle marker (e.g. `attempt_discarded`, which tells a
/// stream consumer that the reasoning/assistant deltas since the failed
/// attempt began are not part of the final turn).
#[derive(Serialize)]
struct StreamMarkerEvent {
    #[serde(rename = "type")]
    event_type: &'static str,
}

#[derive(Serialize)]
struct StreamToolStartedEvent<'a> {
    #[serde(rename = "type")]
    event_type: &'static str,
    id: &'a str,
    name: &'a str,
    arguments: &'a str,
}

#[derive(Serialize)]
struct StreamToolOutputEvent<'a> {
    #[serde(rename = "type")]
    event_type: &'static str,
    id: &'a str,
    output: &'a str,
}

#[derive(Serialize)]
struct StreamToolFinishedEvent<'a> {
    #[serde(rename = "type")]
    event_type: &'static str,
    id: &'a str,
    result: &'a str,
    status: crate::output::ToolExecutionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<&'a crate::diff::FileDiff>,
}

#[derive(Serialize)]
struct StreamContextEvent {
    #[serde(rename = "type")]
    event_type: &'static str,
    used_tokens: usize,
    budget_tokens: usize,
    last_prompt_tokens: Option<u32>,
    last_completion_tokens: Option<u32>,
    session_prompt_tokens: u64,
    session_completion_tokens: u64,
    session_cost_micros: Option<u64>,
    last_turn_cost_micros: Option<u64>,
}

impl StreamContextEvent {
    fn from_report(report: &crate::agent::ContextReport) -> Self {
        Self {
            event_type: "context",
            used_tokens: report.used_tokens(),
            budget_tokens: report.budget_tokens,
            last_prompt_tokens: report.last_prompt_tokens,
            last_completion_tokens: report.last_completion_tokens,
            session_prompt_tokens: report.session_prompt_tokens,
            session_completion_tokens: report.session_completion_tokens,
            session_cost_micros: report.session_cost_micros,
            last_turn_cost_micros: report.last_turn_cost_micros,
        }
    }
}

#[derive(Serialize)]
struct StreamFinalEvent<'a> {
    #[serde(rename = "type")]
    event_type: &'static str,
    #[serde(flatten)]
    final_output: &'a HeadlessFinalOutput,
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn buffered_answer_is_cancelled_only_after_the_last_reader_leaves() {
        let sink = HeadlessSink::silent();
        let run = sink.run_cancellation();
        assert!(
            sink.watch_output_pipe(tempfile::tempfile().unwrap())
                .is_none()
        );
        let (reader, writer) = std::io::pipe().unwrap();
        let second_reader = reader.try_clone().unwrap();
        let _watch = sink.watch_output_pipe(writer).unwrap();
        drop(reader);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!run.is_cancelled());
        // A concurrent fork can briefly hold a reader until exec. The OS
        // cannot advance with Tokio's virtual clock, so bound the disconnect
        // wait in real time while keeping the open-reader check deterministic.
        tokio::time::resume();
        drop(second_reader);
        tokio::time::timeout(Duration::from_secs(1), run.cancelled())
            .await
            .expect("reader disconnect should interrupt even a silent run");
    }

    #[test]
    fn broken_stdout_cancels_the_run_but_closed_stderr_does_not() {
        struct ClosedPipe;
        impl Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let sink = HeadlessSink::new(
            OutputFormat::StreamJson,
            Box::new(ClosedPipe),
            Box::new(ClosedPipe),
        );
        sink.run_cancellation().cancel();
        let run = sink.run_cancellation();
        sink.write_stderr("warning");
        assert!(sink.finish_pending_writes().is_err());
        assert!(!run.is_cancelled());
        sink.emit_progress("streaming");
        assert!(run.is_cancelled());
        assert!(sink.finish_pending_writes().is_err());
    }

    #[derive(Clone)]
    struct BufferWriter {
        buffer: Arc<StdMutex<Vec<u8>>>,
    }

    impl BufferWriter {
        fn new() -> (Self, Arc<StdMutex<Vec<u8>>>) {
            let buffer = Arc::new(StdMutex::new(Vec::new()));
            (
                Self {
                    buffer: buffer.clone(),
                },
                buffer,
            )
        }
    }

    impl Write for BufferWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.buffer.lock() {
                Ok(mut buffer) => {
                    buffer.extend_from_slice(buf);
                    Ok(buf.len())
                }
                Err(_) => Err(io::Error::other("buffer lock poisoned")),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn read_buffer(buffer: &Arc<StdMutex<Vec<u8>>>) -> String {
        let bytes = buffer.lock().expect("buffer lock").clone();
        String::from_utf8(bytes).expect("utf8")
    }

    #[tokio::test]
    async fn headless_ask_explains_permissions_before_work_and_stops_identical_retries() {
        use crate::headless::tests::{
            ProviderScenario, headless_test_config, scenario_factory, scenario_runtime,
        };
        use crate::storage::test_utils::TestStorage;

        for (prompt, tool, args) in [
            (
                "Write hello.txt",
                "write",
                r#"{"path":"hello.txt","content":"hello"}"#,
            ),
            (
                "Run the tests and make sure they pass.",
                "bash",
                r#"{"command":"python3 -m unittest -v"}"#,
            ),
            (
                "Write a summary of https://example.com/ to hello.txt",
                "webfetch",
                r#"{"url":"https://example.com/"}"#,
            ),
        ] {
            let fixture = TestStorage::new().await;
            let root = fixture.project_path().to_path_buf();
            let (stdout, out) = BufferWriter::new();
            let (stderr, err) = BufferWriter::new();
            let (factory, _, attempts) =
                scenario_factory(ProviderScenario::RepeatRefusal { tool, args });
            let result = run_inner_with_provider_runtime(
                headless_test_config(prompt, None),
                Arc::new(HeadlessSink::new(
                    OutputFormat::Json,
                    Box::new(stdout),
                    Box::new(stderr),
                )),
                HeadlessRunEnvironment {
                    storage: fixture.storage.clone(),
                    autonomy: ApprovalLevel::Ask,
                    project_root: root.clone(),
                    session_project_root: root.clone(),
                    recovery_id: None,
                    trust: ProjectTrust::Saved,
                },
                Some(scenario_runtime(factory)),
            )
            .await
            .unwrap();
            let stderr = read_buffer(&err);
            let first = stderr.lines().next().unwrap();
            assert!(
                first.contains("ask") && first.contains("--autonomy balanced"),
                "{first}"
            );
            assert!(
                stderr.contains("ask, conservative, balanced, auto-accept, yolo"),
                "{tool}: {stderr}"
            );
            assert!(!root.join("hello.txt").exists());
            assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
            assert_eq!(result.exit_code(), 1);
            let output: Value = serde_json::from_str(&read_buffer(&out)).unwrap();
            assert_eq!(output["status"], "blocked");
            assert_eq!(output["completion_report"]["authorization"]["denied"], 1);
            let reason = &output["task_terminal_reason"];
            assert_ne!(reason["code"], "verification_failure");
            let detail = reason["detail"].as_str().unwrap().to_lowercase();
            assert!(detail.contains("permission") && !detail.contains("by user"));
        }
    }

    /// Run `answers` against a schema that wants `{"port": <integer>}`.
    async fn shaped_run(
        format: OutputFormat,
        answers: &'static [&'static str],
        change: impl FnOnce(&mut crate::headless::HeadlessConfig),
    ) -> (i32, usize, String, String) {
        use crate::headless::tests::{
            ProviderScenario, headless_test_config, scenario_factory, scenario_runtime,
        };
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let root = fixture.project_path().to_path_buf();
        let (stdout, out) = BufferWriter::new();
        let (stderr, err) = BufferWriter::new();
        let (factory, _, attempts) = scenario_factory(ProviderScenario::Answers(answers));
        let mut config = headless_test_config("Which port?", None);
        config.output_schema = Some(
            crate::headless::OutputSchema::new(serde_json::json!({
                "type": "object",
                "required": ["port"],
                "properties": {"port": {"type": "integer"}}
            }))
            .unwrap(),
        );
        change(&mut config);
        let mut sink = HeadlessSink::new(format, Box::new(stdout), Box::new(stderr));
        sink.hold_answer();
        let outcome = run_inner_with_provider_runtime(
            config,
            Arc::new(sink),
            HeadlessRunEnvironment {
                storage: fixture.storage.clone(),
                autonomy: ApprovalLevel::Ask,
                project_root: root.clone(),
                session_project_root: root,
                recovery_id: None,
                trust: crate::headless::ProjectTrust::Saved,
            },
            Some(scenario_runtime(factory)),
        )
        .await
        .unwrap();
        (
            outcome.exit_code(),
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            read_buffer(&out),
            read_buffer(&err),
        )
    }

    #[tokio::test]
    async fn a_wrong_answer_goes_back_until_it_matches_the_schema() {
        let answers = &[
            "It is 4096.",
            "{\"port\": \"4096\"}",
            "```json\n{\"port\": 4096, \"a\": 1}\n```",
        ];
        let (exit, attempts, out, _) = shaped_run(OutputFormat::Text, answers, |_| {}).await;
        assert_eq!((exit, attempts), (0, 3));
        assert_eq!(out, "{\"port\": 4096, \"a\": 1}\n");

        let (exit, _, out, _) = shaped_run(OutputFormat::Json, answers, |_| {}).await;
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(exit, 0);
        assert_eq!(
            result["structured_output"],
            serde_json::json!({"port": 4096, "a": 1})
        );

        let (_, _, out, _) = shaped_run(OutputFormat::StreamJson, answers, |_| {}).await;
        let last: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(last["type"], "final");
        assert_eq!(last["structured_output"]["port"], 4096);
    }

    #[tokio::test]
    async fn a_run_that_never_matches_fails_and_prints_no_answer() {
        let answers = &["{}", "{}", "{\"port\": true}"];
        let (exit, attempts, out, err) = shaped_run(OutputFormat::Text, answers, |_| {}).await;
        assert_eq!((exit, attempts), (1, 3));
        assert_eq!(out, "");
        assert!(err.contains("does not match --output-schema: /port: expected integer"));

        let (exit, _, out, _) = shaped_run(OutputFormat::Json, answers, |_| {}).await;
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!((exit, &result["status"]), (1, &"failed".into()));
        assert!(result.get("structured_output").is_none());
        let detail = result["task_terminal_reason"]["detail"].as_str().unwrap();
        assert!(detail.contains("/port: expected integer"), "{detail}");
    }

    #[tokio::test]
    async fn the_shape_is_settled_before_checks_and_again_after_their_retry() {
        let answers = &["{}", "{\"port\": 1}", "fixed", "{\"port\": 2}"];
        let (exit, attempts, out, _) = shaped_run(OutputFormat::Text, answers, |config| {
            config.managed.verify = vec![
                "echo run >> checks; test -f .ok || { touch .ok; exit 7; }; test $(wc -l < checks) -eq 2"
                    .to_owned(),
            ];
            config.managed.verify_retries = 1;
        })
        .await;
        assert_eq!((exit, attempts), (0, 4), "{out}");
        assert_eq!(out, "{\"port\": 2}\n");

        // A question for the caller is not an answer of the wrong shape.
        let blocked = &["BLOCKER: Which server?"];
        let (exit, attempts, out, err) = shaped_run(OutputFormat::Text, blocked, |config| {
            config.managed.blocker_exit = true;
        })
        .await;
        assert_eq!((exit, attempts), (4, 1));
        assert_eq!(out, "");
        assert!(err.contains("BLOCKER: Which server?"));
    }

    fn sample_final() -> HeadlessFinalOutput {
        HeadlessFinalOutput {
            timing: None,
            managed: None,
            status: HeadlessStatus::Completed,
            session_lifecycle: "completed".to_string(),
            task_outcome: crate::storage::TaskOutcome::Succeeded,
            task_terminal_reason: None,
            output: "done".to_string(),
            structured_output: None,
            provider: "provider-a".to_string(),
            model: "model-a".to_string(),
            session_id: 42,
            usage: HeadlessUsage::from_totals(crate::agent::UsageTotals {
                prompt_tokens: 10,
                completion_tokens: 5,
                cost_micros: Some(25),
                no_cache_cost_micros: Some(25),
                input_cache: Some(crate::provider::InputCacheUsage::new(6, 1, 10)),
            }),
            persistence_duration_ms: 7,
            budget_exhaustion: None,
            verification: None,
            completion_report: crate::completion_report::CompletionReport::from_evidence(
                crate::completion_report::CompletionStatus::Completed,
                crate::completion_report::CompletionEvidenceSnapshot::default(),
                crate::completion_report::CompletionSessionEvidence {
                    completion_guard: None,
                    verification: None,
                    review: None,
                    authorization_decisions: &[],
                    usage: crate::agent::UsageTotals {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        cost_micros: Some(25),
                        no_cache_cost_micros: Some(25),
                        input_cache: None,
                    },
                    session_budget: crate::run_budget::SessionBudgetUsage::default(),
                    budget_exhaustion: None,
                },
            ),
        }
    }

    #[test]
    fn saved_headless_session_keeps_a_structured_completion_report() {
        let (stdout, _) = BufferWriter::new();
        let (stderr, _) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Json, Box::new(stdout), Box::new(stderr));
        let report = sample_final().completion_report;
        sink.record_completion_report(&report);
        assert!(matches!(sink.recorder.snapshot().as_slice(),
            [crate::protocol::TranscriptItem::CompletionReport(saved)] if saved.status == report.status));
    }

    #[test]
    fn final_json_output_is_valid() {
        let (stdout, stdout_buffer) = BufferWriter::new();
        let (stderr, stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Json, Box::new(stdout), Box::new(stderr));

        sink.finish(&sample_final()).unwrap();

        let value: Value = serde_json::from_str(&read_buffer(&stdout_buffer)).unwrap();
        assert_eq!(value["status"], "completed");
        assert_eq!(value["session_lifecycle"], "completed");
        assert_eq!(value["task_outcome"], "succeeded");
        assert!(value.get("task_terminal_reason").is_none());
        assert_eq!(value["schema_version"], HEADLESS_OUTPUT_SCHEMA_VERSION);
        assert_eq!(value["output"], "done");
        assert_eq!(value["session_id"], 42);
        assert_eq!(value["usage"]["total_tokens"], 15);
        assert_eq!(value["usage"]["input_cache"]["read_tokens"], 6);
        assert_eq!(value["usage"]["input_cache"]["hit_rate_percent"], 600);
        assert_eq!(value["persistence_duration_ms"], 7);
        assert_eq!(value["completion_report"]["status"], "completed");
        assert!(read_buffer(&stderr_buffer).is_empty());
    }

    #[test]
    fn final_json_distinguishes_budget_exhaustion() {
        let (stdout, stdout_buffer) = BufferWriter::new();
        let (stderr, stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Json, Box::new(stdout), Box::new(stderr));
        let mut output = sample_final();
        output.status = HeadlessStatus::BudgetExhausted;
        output.session_lifecycle = "interrupted".to_string();
        output.task_outcome = crate::storage::TaskOutcome::Blocked;
        output.task_terminal_reason = Some(crate::storage::TaskTerminalReason::new(
            crate::storage::TaskTerminalReasonCode::BudgetExhausted,
            "Run-time budget exhausted.",
        ));
        output.budget_exhaustion = Some(
            crate::run_budget::RunBudgetExhaustion::SessionBilledTokens {
                limit_tokens: 100_000,
                used_tokens: 100_000,
            },
        );
        output.completion_report = crate::completion_report::CompletionReport::from_evidence(
            crate::completion_report::CompletionStatus::BudgetExhausted,
            crate::completion_report::CompletionEvidenceSnapshot::default(),
            crate::completion_report::CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: crate::agent::UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: output.budget_exhaustion,
            },
        );

        sink.finish(&output).unwrap();

        let value: Value = serde_json::from_str(&read_buffer(&stdout_buffer)).unwrap();
        assert_eq!(value["status"], "budget_exhausted");
        assert_eq!(value["session_lifecycle"], "interrupted");
        assert_eq!(value["task_outcome"], "blocked");
        assert_eq!(value["task_terminal_reason"]["code"], "budget_exhausted");
        assert_eq!(value["budget_exhaustion"]["kind"], "session_billed_tokens");
        assert_eq!(value["budget_exhaustion"]["limit_tokens"], 100_000);
        assert_eq!(value["budget_exhaustion"]["used_tokens"], 100_000);
        assert_eq!(
            value["completion_report"]["usage"]["budget_exhaustion"]["kind"],
            "session_billed_tokens"
        );
        assert!(read_buffer(&stderr_buffer).is_empty());
    }

    #[test]
    fn stream_json_output_is_newline_delimited_events() {
        let (stdout, stdout_buffer) = BufferWriter::new();
        let (stderr, _stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::StreamJson, Box::new(stdout), Box::new(stderr));

        sink.assistant_delta("hi");
        sink.status("working");
        sink.tool_started("call-1", "read", r#"{"path":"README.md"}"#);
        sink.finish(&sample_final()).unwrap();

        let output = read_buffer(&stdout_buffer);
        let events = output
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|event| {
            event["schema_version"] == serde_json::json!(HEADLESS_OUTPUT_SCHEMA_VERSION)
        }));
        assert_eq!(events[0]["type"], "assistant_delta");
        assert_eq!(events[1]["type"], "status");
        assert_eq!(events[2]["type"], "tool_started");
        assert_eq!(events[3]["type"], "final");
    }

    #[test]
    fn stream_json_error_output_is_newline_delimited_json() {
        let (stdout, stdout_buffer) = BufferWriter::new();
        let (stderr, stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::StreamJson, Box::new(stdout), Box::new(stderr));

        sink.error("provider missing");
        sink.finish_pending_writes().unwrap();

        let output = read_buffer(&stdout_buffer);
        let events = output
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["schema_version"], HEADLESS_OUTPUT_SCHEMA_VERSION);
        assert_eq!(events[0]["type"], "error");
        assert_eq!(events[0]["text"], "provider missing");
        assert!(read_buffer(&stderr_buffer).is_empty());
    }

    #[test]
    fn reasoning_joins_fragments_and_preserves_lines_on_stderr() {
        for format in [OutputFormat::Text, OutputFormat::Json] {
            let (stdout, out) = BufferWriter::new();
            let (stderr, err) = BufferWriter::new();
            let sink = HeadlessSink::new(format, Box::new(stdout), Box::new(stderr));
            for text in ["", "Fix", " parse", "_amount", "  café\n\n", "  Nex", "t"] {
                sink.reasoning_delta(text);
            }
            assert_eq!(read_buffer(&err), "[reasoning] Fix parse_amount  café\n\n");
            sink.tool_output("1", "ready");
            sink.reasoning_delta("done\n");
            sink.status("finished");
            sink.finish_pending_writes().unwrap();
            assert_eq!(
                read_buffer(&err),
                "[reasoning] Fix parse_amount  café\n\n[reasoning]   Next\n[tool:1 output] ready\n[reasoning] done\nfinished\n"
            );
            assert!(read_buffer(&out).is_empty());
        }
    }

    #[test]
    fn reasoning_flushes_at_retry_answer_and_run_boundaries() {
        let (stdout, out) = BufferWriter::new();
        let (stderr, err) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Json, Box::new(stdout), Box::new(stderr));
        sink.attempt_started();
        sink.reasoning_delta("fir");
        sink.reasoning_delta("st");
        sink.attempt_discarded();
        sink.attempt_started();
        sink.reasoning_delta("sec");
        sink.reasoning_delta("ond");
        sink.assistant_delta("answer");
        sink.reasoning_delta("th");
        sink.reasoning_delta("ird");
        sink.finish(&sample_final()).unwrap();

        assert_eq!(
            read_buffer(&err),
            "[reasoning] first\n[retry] discarded streamed output from a failed attempt\n[reasoning] second\n[reasoning] third\n"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&read_buffer(&out)).unwrap()["output"],
            "done"
        );
    }

    #[test]
    fn stream_json_preserves_individual_reasoning_deltas() {
        let (stdout, out) = BufferWriter::new();
        let (stderr, err) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::StreamJson, Box::new(stdout), Box::new(stderr));
        let parts = ["Fix", " parse", "_amount\n", ""];
        for text in parts {
            sink.reasoning_delta(text);
        }
        sink.finish_pending_writes().unwrap();
        let events: Vec<Value> = read_buffer(&out)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            events,
            parts.map(|text| serde_json::json!({"schema_version": 1, "type": "reasoning_delta", "text": text}))
        );
        assert!(read_buffer(&err).is_empty());
    }

    #[test]
    fn text_output_keeps_assistant_on_stdout_and_progress_on_stderr() {
        let (stdout, stdout_buffer) = BufferWriter::new();
        let (stderr, stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Text, Box::new(stdout), Box::new(stderr));

        sink.assistant_delta("hello");
        sink.status("working");
        sink.tool_finished(
            "call-1",
            "ok",
            crate::output::ToolExecutionStatus::Succeeded,
        );
        sink.finish(&sample_final()).unwrap();

        let stdout = read_buffer(&stdout_buffer);
        let stderr = read_buffer(&stderr_buffer);
        assert_eq!(stdout, "hello\n");
        assert!(stderr.contains("working"));
        assert!(stderr.contains("[tool:call-1 ok] ok"));
        assert!(stderr.contains("Lifecycle: completed · Task: succeeded"));
        assert!(stderr.contains("Resume: bonsai -c 42"));
    }

    #[test]
    fn text_output_surfaces_the_typed_task_reason() {
        let (stdout, _stdout_buffer) = BufferWriter::new();
        let (stderr, stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Text, Box::new(stdout), Box::new(stderr));
        let mut output = sample_final();
        output.session_lifecycle = "interrupted".to_string();
        output.task_outcome = crate::storage::TaskOutcome::Blocked;
        output.task_terminal_reason = Some(crate::storage::TaskTerminalReason::new(
            crate::storage::TaskTerminalReasonCode::BudgetExhausted,
            "Run-time budget exhausted.",
        ));

        sink.finish(&output).unwrap();

        let stderr = read_buffer(&stderr_buffer);
        assert!(stderr.contains("Lifecycle: interrupted · Task: blocked"));
        assert!(stderr.contains("Task reason: budget_exhausted · Run-time budget exhausted."));
    }

    #[test]
    fn stream_json_context_event_is_compact_usage_projection() {
        let (stdout, stdout_buffer) = BufferWriter::new();
        let (stderr, _stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::StreamJson, Box::new(stdout), Box::new(stderr));
        assert!(sink.wants_context_updates());

        sink.context_updated(crate::agent::ContextReport {
            budget_tokens: 100,
            prompt_estimate_tokens: 25,
            last_prompt_tokens: Some(20),
            last_completion_tokens: Some(5),
            session_prompt_tokens: 70,
            session_completion_tokens: 9,
            session_cost_micros: Some(123),
            last_turn_cost_micros: Some(45),
            ..Default::default()
        });

        let output = read_buffer(&stdout_buffer);
        let value: Value = serde_json::from_str(output.trim()).unwrap();
        assert_eq!(value["type"], "context");
        assert_eq!(value["used_tokens"], 25);
        assert_eq!(value["budget_tokens"], 100);
        assert_eq!(value["session_cost_micros"], 123);
    }

    #[test]
    fn non_stream_headless_sinks_skip_context_reports() {
        for format in [OutputFormat::Text, OutputFormat::Json] {
            let sink = HeadlessSink::new(format, Box::new(io::sink()), Box::new(io::sink()));
            assert!(!sink.wants_context_updates());
        }
    }

    #[test]
    fn repeated_tool_failure_classifies_completed_run_as_failed() {
        let (stdout, _stdout_buffer) = BufferWriter::new();
        let (stderr, _stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Json, Box::new(stdout), Box::new(stderr));

        sink.begin_completion_run();
        // One failure is adaptive noise and keeps the run Completed; the same
        // invocation failing three times is a detected loop and fails it.
        sink.tool_started("call-1", "bash", r#"{"command":"cargo test"}"#);
        sink.tool_finished(
            "call-1",
            "Error: denied",
            crate::output::ToolExecutionStatus::Failed,
        );
        let noisy = classify_headless_status(
            HeadlessStatus::Completed,
            &sink.completion_evidence(),
            None,
            None,
        );
        assert_eq!(noisy, HeadlessStatus::Completed);

        for call in ["call-2", "call-3"] {
            sink.tool_started(call, "bash", r#"{"command":"cargo test"}"#);
            sink.tool_finished(
                call,
                "Error: denied",
                crate::output::ToolExecutionStatus::Failed,
            );
        }
        let status = classify_headless_status(
            HeadlessStatus::Completed,
            &sink.completion_evidence(),
            None,
            None,
        );
        let outcome =
            HeadlessRunOutcome::from_status(status, crate::storage::SessionId::from_raw(1));
        assert_eq!(status, HeadlessStatus::Failed);
        assert_eq!(outcome.exit_code(), 1);
    }

    #[test]
    fn repaired_bash_failure_completes_without_erasing_attempt_history() {
        let (stdout, _stdout_buffer) = BufferWriter::new();
        let (stderr, _stderr_buffer) = BufferWriter::new();
        let sink = HeadlessSink::new(OutputFormat::Json, Box::new(stdout), Box::new(stderr));

        sink.begin_completion_run();
        sink.tool_started(
            "call-1",
            "bash",
            r#"{"command":"cargo test","timeout_ms":1000}"#,
        );
        sink.tool_finished(
            "call-1",
            "tests failed",
            crate::output::ToolExecutionStatus::Failed,
        );
        sink.tool_started(
            "call-2",
            "bash",
            r#"{"timeout_ms":5000,"command":"cargo test"}"#,
        );
        sink.tool_finished(
            "call-2",
            "tests passed",
            crate::output::ToolExecutionStatus::Succeeded,
        );

        let evidence = sink.completion_evidence();
        let status = classify_headless_status(HeadlessStatus::Completed, &evidence, None, None);
        let outcome =
            HeadlessRunOutcome::from_status(status, crate::storage::SessionId::from_raw(1));
        assert_eq!(evidence.failed_tool_attempts, 1);
        assert!(!evidence.unresolved_tool_failure);
        assert_eq!(status, HeadlessStatus::Completed);
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(
            status.storage_status(),
            crate::storage::SessionStatus::Completed
        );
    }
}
