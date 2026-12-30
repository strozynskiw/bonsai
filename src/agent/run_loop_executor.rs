//! Helpers that keep the run-loop's tool-batch body small: argument parsing,
//! per-tool completion reporting, and image-result message construction.

use super::*;
use crate::tool::Tool;
use crate::tool::arg_repair::{RepairNote, repair_arguments, unwrap_double_encoded_arguments};
use crate::tool::schema::compact_schema_hint;
use async_openai::types::chat::ChatCompletionRequestUserMessage;
use serde_json::{Map, Value};
const TOOL_ARGUMENT_PREVIEW_CHARS: usize = 600;
const TOOL_RESULT_PREVIEW_CHARS: usize = 4_000;
pub(super) use crate::tool::COMMAND_SUMMARY_MARKER;
use crate::tool::command_summary_footer_start;

/// Parse a tool call's JSON arguments, returning a model-readable error string
/// when they are not a valid JSON object matching the tool's schema. The error
/// names the tool and the required fields so the next turn can self-correct.
///
/// Between parsing and validation sits the [`arg_repair`] pass: schema-invalid
/// shapes that weaker models (DeepSeek-class) predictably emit are repaired in
/// place. The pass is failure-gated, not model-gated — a value that conforms
/// to the schema is never touched, so well-behaved models are unaffected by
/// construction and no model identity needs to reach this layer.
pub(super) fn parse_tool_arguments(
    tool: &dyn Tool,
    name: &str,
    arguments: &str,
) -> Result<serde_json::Value, String> {
    let schema = tool.parameters_schema();
    let mut repairs = Vec::new();
    let mut value = match serde_json::from_str::<Value>(arguments) {
        Ok(value) => value,
        Err(parse_err) => {
            let mut unknown = Vec::new();
            if let Some((candidate, key)) =
                crate::tool::arg_repair::parse_single_bare_identifier(arguments)
            {
                let properties = schema.get("properties").and_then(Value::as_object);
                match properties.and_then(|properties| properties.get(&key)) {
                    Some(property)
                        if property.get("type").and_then(Value::as_str) == Some("string") =>
                    {
                        repairs.push(RepairNote {
                            field: key,
                            action: crate::tool::arg_repair::RepairAction::QuotedBareIdentifier,
                        });
                        return validate_tool_arguments(
                            tool, name, arguments, &schema, candidate, repairs,
                        );
                    }
                    None if properties.is_some() => unknown.push(key),
                    _ => {}
                }
            }
            return Err(format_tool_argument_error(
                name,
                &schema,
                arguments,
                "are not valid JSON matching the tool schema",
                ArgumentFailure {
                    rejected: &unknown,
                    parse_error: Some(&parse_err.to_string()),
                    ..Default::default()
                },
            ));
        }
    };

    // A double-encoded payload (the whole object stringified twice) must
    // unwrap before the object check below would reject it as a string.
    repairs.extend(unwrap_double_encoded_arguments(&mut value));
    validate_tool_arguments(tool, name, arguments, &schema, value, repairs)
}

fn validate_tool_arguments(
    tool: &dyn Tool,
    name: &str,
    arguments: &str,
    schema: &Value,
    mut value: Value,
    mut repairs: Vec<RepairNote>,
) -> Result<Value, String> {
    if value.is_object() {
        repairs.extend(repair_arguments(schema, &mut value));
        repairs.extend(tool.coerce_arguments(&mut value));
    }

    // Tool-specific coercion can change the shape of the entire payload.
    let object = value.as_object().ok_or_else(|| {
        format_tool_argument_error(
            name,
            schema,
            arguments,
            &format!(
                "must be a JSON object matching the tool schema (got {})",
                json_type_name(&value)
            ),
            ArgumentFailure {
                repairs: &repairs,
                ..Default::default()
            },
        )
    })?;
    let missing = missing_required_fields(schema, object);
    let rejected = rejected_fields(schema, object);
    if missing.is_empty() && rejected.is_empty() {
        if !repairs.is_empty() {
            tracing::debug!(
                tool = %name,
                repairs = %join_repairs(&repairs),
                "repaired malformed tool-call arguments"
            );
        }
        return Ok(value);
    }

    // Repairs never remove required keys or add keys, so they cannot be the
    // cause of this failure — but naming them (e.g. an unwrapped
    // double-encoded payload) explains why the guidance below talks about an
    // object when the raw payload echoed back was a string.
    Err(format_tool_argument_error(
        name,
        schema,
        arguments,
        "do not match the tool schema",
        ArgumentFailure {
            missing: &missing,
            rejected: &rejected,
            repairs: &repairs,
            ..Default::default()
        },
    ))
}

fn join_repairs(repairs: &[RepairNote]) -> String {
    repairs
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Default)]
struct ArgumentFailure<'a> {
    missing: &'a [String],
    rejected: &'a [String],
    parse_error: Option<&'a str>,
    repairs: &'a [RepairNote],
}
fn format_tool_argument_error(
    name: &str,
    schema: &Value,
    arguments: &str,
    reason: &str,
    failure: ArgumentFailure<'_>,
) -> String {
    let ArgumentFailure {
        missing,
        rejected,
        parse_error,
        repairs,
    } = failure;
    let required = required_fields(schema);
    let mut parts = vec![format!("Error: arguments for '{name}' {reason}.")];
    if !required.is_empty() {
        parts.push(format!("Required fields: {}.", required.join(", ")));
    }
    if !missing.is_empty() {
        parts.push(format!("Missing fields: {}.", missing.join(", ")));
    }
    if !rejected.is_empty() {
        parts.push(format!("Rejected fields: {}.", rejected.join(", ")));
    }
    if let Some(hint) = compact_schema_hint(schema) {
        parts.push(format!("Schema: {hint}."));
    }
    parts.push(format!(
        "Got: {}.",
        compact_argument_payload(arguments, TOOL_ARGUMENT_PREVIEW_CHARS)
    ));
    if let Some(parse_error) = parse_error {
        parts.push(format!("Parse error: {parse_error}."));
    }
    if !repairs.is_empty() {
        parts.push(format!(
            "Attempted repairs before validation: {}.",
            join_repairs(repairs)
        ));
    }
    parts.join(" ")
}

fn missing_required_fields(schema: &Value, object: &Map<String, Value>) -> Vec<String> {
    required_fields(schema)
        .into_iter()
        .filter(|field| !object.contains_key(field))
        .collect()
}

fn rejected_fields(schema: &Value, object: &Map<String, Value>) -> Vec<String> {
    if schema.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
        return Vec::new();
    }
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        let mut rejected = object.keys().cloned().collect::<Vec<_>>();
        rejected.sort_unstable();
        return rejected;
    };
    let mut rejected = object
        .keys()
        .filter(|field| !properties.contains_key(*field))
        .cloned()
        .collect::<Vec<_>>();
    rejected.sort_unstable();
    rejected
}

fn required_fields(schema: &Value) -> Vec<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

fn compact_argument_payload(arguments: &str, max_chars: usize) -> String {
    if arguments.is_empty() {
        "<empty>".to_string()
    } else {
        truncate(arguments, max_chars)
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Report a settled call without waiting for the slowest sibling.
pub(super) fn report_tool_completion(
    sink: &SharedSink,
    tool_call: &ToolCall,
    result: &ToolOutput,
    status: crate::output::ToolExecutionStatus,
    denied_request_id: Option<u64>,
    changes: Option<&crate::diff::FileDiff>,
    execution: Option<crate::protocol::CommandExecution>,
) {
    let preview = match result {
        ToolOutput::BackgroundTaskStarted { message, .. }
        | ToolOutput::SubagentStarted { message, .. } => {
            truncate(message, TOOL_RESULT_PREVIEW_CHARS)
        }
        ToolOutput::Image { description, .. } => description.clone(),
        ToolOutput::Command { rendered, .. } => {
            truncate_command_result(rendered, TOOL_RESULT_PREVIEW_CHARS)
        }
        _ => truncate(result.rendered_summary(), TOOL_RESULT_PREVIEW_CHARS),
    };
    let phase = if status == crate::output::ToolExecutionStatus::Started {
        "Started"
    } else {
        "Finished"
    };
    sink.thinking(&format!("{phase} {}", tool_call.name));
    let mut report = result.transcript_result(preview, status);
    if status == crate::output::ToolExecutionStatus::Failed {
        report.denied_request_id = denied_request_id;
    }
    report.changes = changes.cloned().map(Box::new);
    if matches!(result, ToolOutput::Command { .. }) {
        report.execution = execution;
    }
    sink.tool_result(&tool_call.id, report);
}

fn truncate_command_result(rendered: &str, max_chars: usize) -> String {
    let char_count = rendered.chars().count();
    if char_count <= max_chars {
        return rendered.to_string();
    }
    const NOTICE: &str = "Output shortened. Open tool details for the retained output.";
    let footer_start = command_summary_footer_start(rendered).unwrap_or(rendered.len());
    let footer = &rendered[footer_start..];
    let separator = if footer.is_empty() { "" } else { "\n\n" };
    let fixed_chars = footer.chars().count() + NOTICE.len() + 2 + separator.len();
    let Some(preview_chars) = max_chars.checked_sub(fixed_chars) else {
        return if footer.is_empty() {
            rendered.chars().take(max_chars).collect()
        } else {
            footer.to_string()
        };
    };
    let preview = rendered[..footer_start]
        .trim_end()
        .chars()
        .take(preview_chars)
        .collect::<String>();
    format!("{preview}\n\n{NOTICE}{separator}{footer}")
}

pub(super) const INTERRUPTED_TOOL_MESSAGE: &str = "Error: tool interrupted before completion.";

/// A completed request retains its provider identity even if a hook
/// redirected a filesystem operation before execution.
pub(super) struct ToolCallResult {
    pub(super) denial: Option<crate::tool::ToolDenial>,
    pub(super) call: ToolCall,
    pub(super) output: ToolOutput,
    pub(super) status: crate::output::ToolExecutionStatus,
    pub(super) targets: MutationTargets,
    pub(super) execution: Option<crate::protocol::CommandExecution>,
    /// What a lone foreground command did to the project.
    pub(super) changes: Option<Box<CommandChanges>>,
}

#[derive(Default)]
pub(super) struct MutationTargets {
    /// Includes removed paths and both sides of moves for review.
    pub(super) paths: Vec<String>,
    /// A serial rewrite can require a new pre-edit baseline.
    pub(super) diagnostics: Option<Box<crate::lsp::DiagnosticSnapshot>>,
}

impl ToolCallResult {
    pub(super) fn report(&self, sink: &SharedSink) {
        let denial = self.denial.as_ref().map(|d| d.request_id);
        let changes = self
            .changes
            .as_deref()
            .and_then(|changes| changes.diff.as_ref());
        report_tool_completion(
            sink,
            &self.call,
            &self.output,
            self.status,
            denial,
            changes,
            self.execution,
        );
    }
}

/// Balance calls in later batches that were never started.
fn unexecuted_calls(
    calls: Vec<ToolCall>,
    message: &str,
    status: crate::output::ToolExecutionStatus,
) -> Vec<ToolCallResult> {
    calls
        .into_iter()
        .map(|call| ToolCallResult {
            denial: None,
            call,
            output: ToolOutput::Text(message.to_owned()),
            status,
            targets: MutationTargets::default(),
            execution: None,
            changes: None,
        })
        .collect()
}

pub(super) fn interrupted_tool_results(batch: Vec<ToolCall>) -> Vec<ToolCallResult> {
    unexecuted_calls(
        batch,
        INTERRUPTED_TOOL_MESSAGE,
        crate::output::ToolExecutionStatus::Interrupted,
    )
}

pub(super) fn skipped_tool_results(calls: Vec<ToolCall>, message: &str) -> Vec<ToolCallResult> {
    unexecuted_calls(calls, message, crate::output::ToolExecutionStatus::Skipped)
}

/// Build the synthetic user message that carries an image tool result back to
/// the model as a base64 data URI.
///
/// `label` names the source of the attachment — the tool result's own
/// description, e.g. `Image file: a.png (1024 bytes, image/png)`. Attachments
/// are flushed only after the whole tool run, so every result of the turn
/// precedes them; without the label a batch that read two images hands back two
/// indistinguishable messages and the model cannot tell which file is which.
/// See `Agent::execute_tool_calls`.
pub(crate) fn image_user_message(
    mime_type: &str,
    base64_data: &str,
    label: &str,
) -> ChatCompletionRequestMessage {
    // Ingest gate: a media type no wire target accepts (e.g. `image/svg+xml`
    // from a model-requested `read`) must never enter the history, where it
    // would ride along with every later context request as a guaranteed 400.
    let image_part = match crate::provider::transform::unsupported_media_type_placeholder(mime_type)
    {
        Some(placeholder) => ChatCompletionRequestUserMessageContentPart::Text(
            ChatCompletionRequestMessageContentPartText {
                prompt_cache_breakpoint: None,
                text: placeholder,
            },
        ),
        None => ChatCompletionRequestUserMessageContentPart::ImageUrl(
            ChatCompletionRequestMessageContentPartImage {
                prompt_cache_breakpoint: None,
                image_url: ImageUrl {
                    url: format!("data:{mime_type};base64,{base64_data}"),
                    detail: None,
                },
            },
        ),
    };
    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: ChatCompletionRequestUserMessageContent::Array(vec![
            ChatCompletionRequestUserMessageContentPart::Text(
                ChatCompletionRequestMessageContentPartText {
                    prompt_cache_breakpoint: None,
                    text: image_attachment_text(label),
                },
            ),
            image_part,
        ]),
        name: MessageProvenance::ToolImage.wire_name().map(str::to_string),
    })
}

/// The text part that introduces an image attachment. Unlabeled attachments
/// (a `ToolOutput::Image` with no description) keep the bare prefix.
fn image_attachment_text(label: &str) -> String {
    const PREFIX: &str = "Here is the image content you requested to view:";
    if label.trim().is_empty() {
        PREFIX.to_string()
    } else {
        format!("{PREFIX} {label}")
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use serde_json::json;

    use super::*;
    use crate::output::{OutputSink, SharedSink};
    use crate::tool::ToolOutput;
    use crate::tool::schema::{
        array_property, bounded_integer_property, closed_object, string_property,
    };

    #[test]
    fn image_user_message_downgrades_unsupported_media_type_to_text() {
        // Regression: `ToolOutput::Image` for an SVG produced
        // `data:image/svg+xml` here, entered the history, and 400ed every
        // later request of the session.
        let message = image_user_message(
            "image/svg+xml",
            "PHN2Zz4=",
            "Image file: logo.svg (4 bytes, image/svg+xml)",
        );
        let json = serde_json::to_string(&message).unwrap();
        assert!(!json.contains("data:image/svg+xml"));
        assert!(!json.contains("image_url"));
        assert!(json.contains("unsupported image format"));
    }

    #[test]
    fn image_user_message_keeps_supported_media_type_as_image_part() {
        let message = image_user_message(
            "image/png",
            "AAAA",
            "Image file: a.png (1 bytes, image/png)",
        );
        let json = serde_json::to_string(&message).unwrap();
        assert!(json.contains("data:image/png;base64,AAAA"));
        assert!(
            matches!(message, ChatCompletionRequestMessage::User(user) if user.name.as_deref() == Some("bonsai_tool_image"))
        );
    }

    #[test]
    fn image_user_message_names_the_tool_result_it_carries() {
        // Attachments are flushed after the whole tool run, so a batch that read
        // two images produces two adjacent `user` messages: the label is the
        // only thing that says which file each one is.
        let json = serde_json::to_string(&image_user_message(
            "image/png",
            "AAAA",
            "Image file: b.png (2 bytes, image/png)",
        ))
        .unwrap();
        assert!(
            json.contains("Here is the image content you requested to view: Image file: b.png (2 bytes, image/png)"),
            "{json}"
        );
    }

    #[test]
    fn image_attachment_text_falls_back_to_the_bare_prefix() {
        assert_eq!(
            image_attachment_text("  "),
            "Here is the image content you requested to view:"
        );
        assert_eq!(
            image_attachment_text("Image file: a.png (1 bytes, image/png)"),
            "Here is the image content you requested to view: Image file: a.png (1 bytes, image/png)"
        );
    }

    /// Stub tool with a schema rich enough to exercise every repair rule
    /// through the real `parse_tool_arguments` path.
    struct RepairableTool;

    #[async_trait]
    impl Tool for RepairableTool {
        fn name(&self) -> &str {
            "repairable"
        }

        fn description(&self) -> &str {
            "test stub"
        }

        fn parameters_schema(&self) -> Value {
            closed_object(
                [
                    (
                        "files",
                        array_property("Files", string_property("File path")),
                    ),
                    ("count", bounded_integer_property("Count", Some(1), None)),
                    ("note", string_property("Optional note")),
                ],
                &["files"],
            )
        }

        async fn execute(&self, _args: Value) -> anyhow::Result<ToolOutput> {
            unreachable!("parse-only tests never execute the tool")
        }
    }

    #[test]
    fn scalar_coercion_returns_the_original_payload_and_schema_error() {
        struct Scalar;
        #[async_trait]
        impl Tool for Scalar {
            fn name(&self) -> &str {
                "scalar"
            }
            fn description(&self) -> &str {
                "parse-only"
            }
            fn parameters_schema(&self) -> Value {
                RepairableTool.parameters_schema()
            }
            fn coerce_arguments(&self, args: &mut Value) -> Vec<RepairNote> {
                *args = json!(false);
                Vec::new()
            }
            async fn execute(&self, _: Value) -> anyhow::Result<ToolOutput> {
                unreachable!()
            }
        }
        let payload = r#"{"files":["main.rs"]}"#;
        let error = parse_tool_arguments(&Scalar, Scalar.name(), payload).unwrap_err();
        for detail in ["scalar", "Required fields: files", payload, "got bool"] {
            assert!(error.contains(detail), "{error}");
        }
    }

    #[test]
    fn parse_tool_arguments_quotes_declared_bare_strings_and_names_unknown_fields() {
        let value = parse_tool_arguments(
            &RepairableTool,
            "repairable",
            r#"{"files":["a.rs"],"note":pistol}"#,
        )
        .unwrap();
        assert_eq!(value["note"], "pistol");
        let error = parse_tool_arguments(
            &RepairableTool,
            "repairable",
            r#"{"files":["a.rs"],"ladder":pistol}"#,
        )
        .unwrap_err();
        assert!(error.contains("Rejected fields: ladder."), "{error}");
        assert!(error.contains("Parse error:"), "{error}");
    }

    #[test]
    fn parse_tool_arguments_valid_args_are_returned_identical() {
        let args = r#"{"files": ["a.rs", "b.rs"], "count": 2}"#;

        let value = parse_tool_arguments(&RepairableTool, "repairable", args)
            .expect("valid arguments should parse");

        let direct = serde_json::from_str::<Value>(args).expect("test input is valid JSON");
        assert_eq!(value, direct, "conformant arguments must be untouched");
    }

    #[test]
    fn parse_tool_arguments_repairs_deepseek_shaped_payload() {
        // The three headline DeepSeek shapes in one call: bare string for an
        // array, quoted integer, and null for an optional field.
        let args = r#"{"files": "src/main.rs", "count": "5", "note": null}"#;

        let value = parse_tool_arguments(&RepairableTool, "repairable", args)
            .expect("repairable arguments should parse after repair");

        assert_eq!(value, json!({"files": ["src/main.rs"], "count": 5}));
    }

    #[test]
    fn parse_tool_arguments_unwraps_double_encoded_payload() {
        let args = r#""{\"files\": [\"a.rs\"]}""#;

        let value = parse_tool_arguments(&RepairableTool, "repairable", args)
            .expect("double-encoded object should unwrap and parse");

        assert_eq!(value, json!({"files": ["a.rs"]}));
    }

    #[test]
    fn parse_tool_arguments_error_mentions_attempted_repairs() {
        // Unwraps to an object, but the required `files` field is absent —
        // the guidance must note the unwrap so "Got: <a string>" makes sense.
        let args = r#""{\"count\": 5}""#;

        let message = parse_tool_arguments(&RepairableTool, "repairable", args)
            .expect_err("missing required field should still fail");

        assert!(message.contains("Missing fields: files"), "{message}");
        assert!(
            message.contains("Attempted repairs before validation:"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn parse_tool_arguments_maps_read_line_range_aliases() {
        // Exact shape observed in the tool-call log: `start_line`/`end_line`
        // (as quoted numbers) imported from the `read_region` convention,
        // rejected by `read`'s closed schema before the per-tool coercion
        // hook existed.
        let fixture = crate::tool::test_utils::TestFixture::new();
        let tool =
            crate::tool::ReadTool::new(fixture.project_root.clone(), fixture.read_tracker.clone());
        let args = r#"{"end_line": "120", "path": "src/tui/event.rs", "start_line": "32"}"#;

        let value = parse_tool_arguments(&tool, "read", args)
            .expect("line-range aliases should coerce onto offset/limit");

        assert_eq!(
            value,
            json!({"path": "src/tui/event.rs", "offset": 32, "limit": 89})
        );
    }

    #[test]
    fn parse_tool_arguments_plain_string_payload_still_rejected() {
        let message = parse_tool_arguments(&RepairableTool, "repairable", r#""not json""#)
            .expect_err("a non-object payload should be rejected");

        assert!(message.contains("must be a JSON object"), "{message}");
        assert!(
            !message.contains("Attempted repairs"),
            "no repair fired, none should be reported: {message}"
        );
    }

    #[derive(Default)]
    struct FinishedSink {
        results: std::sync::Mutex<Vec<String>>,
    }

    impl FinishedSink {
        fn result(&self) -> String {
            self.results
                .lock()
                .expect("finished sink mutex should not be poisoned")
                .last()
                .cloned()
                .expect("tool completion should be captured")
        }
    }

    impl OutputSink for FinishedSink {
        fn tool_finished(
            &self,
            _id: &str,
            result: &str,
            _status: crate::output::ToolExecutionStatus,
        ) {
            self.results
                .lock()
                .expect("finished sink mutex should not be poisoned")
                .push(result.to_string());
        }
    }

    fn command_summary_footer() -> String {
        [
            "[Command summary]",
            "command: printf long-output",
            "exit_code: 0",
            "timed_out: false",
            "duration: 120ms",
            "stdout_bytes: 5000",
            "stderr_bytes: 0",
            "combined_output_chars: 5000",
            "last_output:",
            "tail",
        ]
        .join("\n")
    }

    #[test]
    fn command_completion_truncation_preserves_summary_footer() {
        let sink = std::sync::Arc::new(FinishedSink::default());
        let shared_sink: SharedSink = sink.clone();
        let body = "x".repeat(4_500);
        let rendered = format!("{body}\n\n{}", command_summary_footer());
        let output = ToolOutput::Command {
            rendered,
            stdout: body,
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            truncation: None,
        };
        let tool_call = ToolCall {
            id: "call-1".to_string(),
            name: "bash".to_string(),
            arguments: "{}".to_string(),
        };

        report_tool_completion(
            &shared_sink,
            &tool_call,
            &output,
            crate::output::ToolExecutionStatus::Succeeded,
            None,
            None,
            None,
        );

        let result = sink.result();
        assert!(
            result.contains("Output shortened. Open tool details for the retained output."),
            "large command output should be body-truncated with footer preserved: {result}"
        );
        assert!(
            result.contains("[Command summary]\ncommand: printf long-output\nexit_code: 0"),
            "footer should remain parseable after completion truncation: {result}"
        );
        assert!(
            result.ends_with("last_output:\ntail"),
            "footer should remain the final section: {result}"
        );
    }
}
