//! Shared context projection: applies user controls once, records why each
//! source row is selected or omitted, and derives the final wire payload.

use super::*;

#[derive(Debug, Clone)]
pub(in crate::agent) struct ContextProjection {
    control_messages: Vec<ChatCompletionRequestMessage>,
    wire_messages: Vec<ChatCompletionRequestMessage>,
    wire_request_context: crate::provider::ProviderRequestContext,
    source_message_tokens: Vec<usize>,
    estimate: Option<PromptEstimate>,
    estimate_error: Option<String>,
    estimate_fingerprint: Option<blake3::Hash>,
    native_message_budgets: HashMap<usize, crate::context_view::NativeMessageBudget>,
    items: Vec<ContextProjectionItem>,
}

impl ContextProjection {
    pub(in crate::agent) fn into_prepared_model_request(self) -> PreparedModelRequest {
        PreparedModelRequest {
            messages: self.wire_messages,
            context: self.wire_request_context,
            options: Default::default(),
            estimate_fingerprint: self.estimate_fingerprint,
        }
    }
    pub(in crate::agent) fn control_messages(&self) -> &[ChatCompletionRequestMessage] {
        &self.control_messages
    }

    #[cfg(test)]
    pub(in crate::agent) fn wire_messages(&self) -> &[ChatCompletionRequestMessage] {
        &self.wire_messages
    }

    pub(in crate::agent) fn source_message_tokens(&self) -> &[usize] {
        &self.source_message_tokens
    }

    pub(in crate::agent) fn estimate(&self) -> Option<&PromptEstimate> {
        self.estimate.as_ref()
    }

    pub(in crate::agent) fn estimate_error(&self) -> Option<&str> {
        self.estimate_error.as_deref()
    }

    pub(in crate::agent) fn estimate_fingerprint(&self) -> Option<blake3::Hash> {
        self.estimate_fingerprint
    }

    pub(in crate::agent) fn native_message_budgets(
        &self,
    ) -> &HashMap<usize, crate::context_view::NativeMessageBudget> {
        &self.native_message_budgets
    }

    pub(in crate::agent) fn volatile_terminal_tokens(&self) -> usize {
        self.items
            .iter()
            .find(|item| item.source == ContextProjectionSource::VolatileTerminal)
            .map_or(0, |item| item.tokens)
    }

    #[cfg(test)]
    pub(in crate::agent) fn items(&self) -> &[ContextProjectionItem] {
        &self.items
    }

    pub(in crate::agent) fn message_inclusions(&self) -> HashMap<usize, ContextInclusion> {
        self.items
            .iter()
            .filter_map(|item| {
                if !matches!(
                    item.selection,
                    ContextProjectionSelection::UserDropped
                        | ContextProjectionSelection::VolatileSuperseded
                ) {
                    return None;
                }
                item.source
                    .message_index()
                    .map(|index| (index, ContextInclusion::NotSent))
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::agent) struct ContextProjectionItem {
    pub(in crate::agent) id: String,
    pub(in crate::agent) source: ContextProjectionSource,
    pub(in crate::agent) source_index: usize,
    pub(in crate::agent) role: ContextRole,
    pub(in crate::agent) lifecycle: ContextProjectionLifecycle,
    pub(in crate::agent) cache_class: ContextProjectionCacheClass,
    pub(in crate::agent) trust_class: ContextProjectionTrustClass,
    pub(in crate::agent) selection: ContextProjectionSelection,
    pub(in crate::agent) transform: ContextProjectionTransform,
    pub(in crate::agent) tokens: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum ContextProjectionSource {
    Message(usize),
    VolatileTerminal,
    ToolSchema,
}

impl ContextProjectionSource {
    const fn message_index(self) -> Option<usize> {
        match self {
            Self::Message(index) => Some(index),
            Self::VolatileTerminal | Self::ToolSchema => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum ContextProjectionLifecycle {
    Mandatory,
    Pinned,
    Recent,
    Evictable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum ContextProjectionCacheClass {
    StablePrefix,
    VolatileTail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum ContextProjectionTrustClass {
    TrustedInstruction,
    UserIntent,
    UntrustedData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum ContextProjectionSelection {
    Selected,
    UserDropped,
    VolatileSuperseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum ContextProjectionTransform {
    None,
    ControlStubbed,
    VolatileReplaced,
    SmolSummarized,
    SmolCapped,
    DuplicateCommandTail,
    DuplicateEditLines,
    SharedBatchHandoff,
}

struct WireEstimateOutput<'a> {
    rows: &'a mut ProjectionRows,
    estimate_fingerprint: &'a mut Option<blake3::Hash>,
    native_message_budgets: &'a mut HashMap<usize, crate::context_view::NativeMessageBudget>,
}

impl Agent {
    pub(in crate::agent) fn context_projection_for_controls(
        &self,
        messages: &[ChatCompletionRequestMessage],
        message_ids: &[String],
        controls: &HashMap<String, ContextControlState>,
    ) -> ContextProjection {
        self.build_context_projection(messages, message_ids, controls, None)
    }

    pub(in crate::agent) fn context_projection_with_estimate_for_controls(
        &self,
        messages: &[ChatCompletionRequestMessage],
        message_ids: &[String],
        controls: &HashMap<String, ContextControlState>,
        tool_schema: &ToolSchemaPayload,
    ) -> ContextProjection {
        self.build_context_projection(messages, message_ids, controls, Some(tool_schema))
    }

    fn build_context_projection(
        &self,
        messages: &[ChatCompletionRequestMessage],
        message_ids: &[String],
        controls: &HashMap<String, ContextControlState>,
        tool_schema: Option<&ToolSchemaPayload>,
    ) -> ContextProjection {
        let mut rows = self.project_control_rows(messages, message_ids, controls);

        let mut estimate = self.estimate_control_rows(&mut rows, tool_schema, messages.len());
        let (mut wire_messages, mut wire_source_indices) =
            if self.compact_applies_to_active_persona() {
                self.smol_outgoing_messages_with_sources(rows.control_messages.clone())
            } else {
                (
                    rows.control_messages.clone(),
                    (0..rows.control_messages.len()).map(Some).collect(),
                )
            };
        // Record reductions before reassembling protocol calls. Combining
        // the results of grouped reads leaves their contents intact.
        if self.compact_applies_to_active_persona() {
            mark_smol_transforms(&mut rows.items, &rows.control_messages, &wire_messages);
        } else if self.execution_lane.kind == ExecutionLaneKind::Subagent
            || (self.execution_lane.kind == ExecutionLaneKind::Parent
                && !self.is_pure()
                && self.active_persona.builtin() == Some(AgentMode::Coding))
        {
            use async_openai::types::chat::ChatCompletionRequestToolMessageContent as Content;

            // Keep stored messages, pinned rows and verification evidence intact.
            for (position, (message, &index)) in wire_messages
                .iter_mut()
                .zip(&rows.control_item_indices)
                .enumerate()
            {
                if let ChatCompletionRequestMessage::Tool(tool) = message
                    && rows.items[index].lifecycle != ContextProjectionLifecycle::Pinned
                    && let Content::Text(text) = &mut tool.content
                    && let Some(detail) = self.tool_context_details.get(&tool.tool_call_id)
                    && detail.call_id == tool.tool_call_id
                {
                    if let Some(end) = command_tail_start(detail, text, self.execution_lane.kind) {
                        text.truncate(end);
                        rows.items[index].transform =
                            ContextProjectionTransform::DuplicateCommandTail;
                    } else if self.execution_lane.kind == ExecutionLaneKind::Subagent
                        && let Some(prior) = rows.control_messages[..position].last()
                        && let Some(receipt) = worker_edit_receipt(detail, text, prior)
                    {
                        *text = receipt;
                        rows.items[index].transform =
                            ContextProjectionTransform::DuplicateEditLines;
                    }
                } else if self.execution_lane.kind == ExecutionLaneKind::Parent
                    && rows.items[index].lifecycle == ContextProjectionLifecycle::Recent
                    && let ChatCompletionRequestMessage::Assistant(assistant) = message
                    && let Some([ChatCompletionMessageToolCalls::Function(call)]) =
                        assistant.tool_calls.as_deref_mut()
                    && let Some(arguments) = shared_batch_handoff(call)
                {
                    call.function.arguments = arguments;
                    rows.items[index].transform = ContextProjectionTransform::SharedBatchHandoff;
                }
            }
        }
        super::read_files::project(self, &mut wire_messages, &mut wire_source_indices);
        let wire_request_context = crate::provider::ProviderRequestContext {
            assistant_response_ids: Some(self.wire_assistant_response_ids(
                &wire_messages,
                &wire_source_indices,
                &rows,
                message_ids,
            )),
            response_id: None,
        };
        let mut estimate_error = None;
        let mut estimate_fingerprint = None;
        let mut native_message_budgets = HashMap::new();
        if let Some(tool_schema) = tool_schema {
            let counted = self.estimate_prepared_wire(
                &wire_messages,
                &wire_source_indices,
                tool_schema,
                &wire_request_context,
                WireEstimateOutput {
                    rows: &mut rows,
                    estimate_fingerprint: &mut estimate_fingerprint,
                    native_message_budgets: &mut native_message_budgets,
                },
            );
            estimate = Some(counted.unwrap_or_else(|error| {
                estimate_error = Some(error.to_string());
                let mut unavailable = PromptEstimate::heuristic(
                    self.budget.context_budget_tokens,
                    tool_schema.report_tool_schema_tokens(),
                    TokenCounterKind::Heuristic,
                );
                unavailable.native_cost_unknown = true;
                unavailable
            }));
        }
        let ProjectionRows {
            items,
            control_messages,
            source_message_tokens,
            ..
        } = rows;

        ContextProjection {
            control_messages,
            wire_messages,
            wire_request_context,
            source_message_tokens,
            estimate,
            estimate_error,
            estimate_fingerprint,
            native_message_budgets,
            items,
        }
    }

    fn estimate_control_rows(
        &self,
        rows: &mut ProjectionRows,
        tool_schema: Option<&ToolSchemaPayload>,
        message_count: usize,
    ) -> Option<PromptEstimate> {
        let estimate = tool_schema.map(|tool_schema| {
            let (payload_tokens, estimate) = self
                .prompt_estimator
                .estimate_messages_for_report_with_tool_schema_tokens(
                    &rows.control_messages,
                    tool_schema.report_tool_schema_tokens(),
                );
            for (control_index, tokens) in payload_tokens.iter().copied().enumerate() {
                rows.add_control_tokens(control_index, tokens);
            }
            estimate
        });
        if let Some(estimate) = estimate.as_ref()
            && estimate.tool_schema_tokens > 0
        {
            rows.items.push(ContextProjectionItem {
                id: "tool-schemas".to_string(),
                source: ContextProjectionSource::ToolSchema,
                source_index: message_count,
                role: ContextRole::ToolSchema,
                lifecycle: ContextProjectionLifecycle::Mandatory,
                cache_class: ContextProjectionCacheClass::StablePrefix,
                trust_class: ContextProjectionTrustClass::TrustedInstruction,
                selection: ContextProjectionSelection::Selected,
                transform: ContextProjectionTransform::None,
                tokens: estimate.tool_schema_tokens,
            });
        }

        estimate
    }

    /// One projection item per stored message (plus the live terminal tail),
    /// and the control-selected messages that survive drops and stubbing.
    fn project_control_rows(
        &self,
        messages: &[ChatCompletionRequestMessage],
        message_ids: &[String],
        controls: &HashMap<String, ContextControlState>,
    ) -> ProjectionRows {
        let mut rows = ProjectionRows {
            items: Vec::with_capacity(messages.len()),
            control_messages: Vec::with_capacity(messages.len().saturating_add(1)),
            control_item_indices: Vec::with_capacity(messages.len().saturating_add(1)),
            source_message_tokens: vec![0; messages.len()],
        };
        let goal = self.goal_context(messages);
        for (index, message) in messages.iter().enumerate() {
            let message_id = message_ids
                .get(index)
                .cloned()
                .unwrap_or_else(|| ContextNodeId::message(index).into_string());
            let (role, _text) = describe_message_full(message);
            let pinned = Self::message_has_control_in(
                controls,
                index,
                message,
                Some(&message_id),
                |state| state.pinned,
            );
            let dropped = Self::message_has_control_in(
                controls,
                index,
                message,
                Some(&message_id),
                |state| state.drop_next_turn,
            );
            let (selection, transform, selected_message) =
                self.select_message(message, controls, dropped, goal.supersedes(index, message));
            rows.push(
                ContextProjectionItem {
                    id: message_id,
                    source: ContextProjectionSource::Message(index),
                    source_index: index,
                    role,
                    lifecycle: projection_lifecycle(index, role, pinned),
                    cache_class: projection_cache_class(index, role),
                    trust_class: projection_trust_class(message, role),
                    selection,
                    transform,
                    tokens: 0,
                },
                selected_message,
            );
        }

        if let Some(message) = self.volatile_terminal_context_message() {
            let (role, _text) = describe_message_full(&message);
            rows.push(
                ContextProjectionItem {
                    id: "terminal-live".to_string(),
                    source: ContextProjectionSource::VolatileTerminal,
                    source_index: messages.len(),
                    role,
                    lifecycle: ContextProjectionLifecycle::Recent,
                    cache_class: ContextProjectionCacheClass::VolatileTail,
                    trust_class: ContextProjectionTrustClass::UntrustedData,
                    selection: ContextProjectionSelection::Selected,
                    transform: ContextProjectionTransform::None,
                    tokens: 0,
                },
                Some(message),
            );
        }
        rows
    }

    fn select_message(
        &self,
        message: &ChatCompletionRequestMessage,
        controls: &HashMap<String, ContextControlState>,
        dropped: bool,
        superseded: bool,
    ) -> (
        ContextProjectionSelection,
        ContextProjectionTransform,
        Option<ChatCompletionRequestMessage>,
    ) {
        if superseded || is_volatile_terminal_message(message) {
            (
                ContextProjectionSelection::VolatileSuperseded,
                ContextProjectionTransform::VolatileReplaced,
                None,
            )
        } else if dropped {
            (
                ContextProjectionSelection::UserDropped,
                ContextProjectionTransform::None,
                None,
            )
        } else if let Some(stubbed) = self.stubbed_message_with_controls(message, controls) {
            (
                ContextProjectionSelection::Selected,
                ContextProjectionTransform::ControlStubbed,
                Some(stubbed),
            )
        } else {
            (
                ContextProjectionSelection::Selected,
                ContextProjectionTransform::None,
                Some(message.clone()),
            )
        }
    }

    /// The native response id to replay for each assistant row on the wire,
    /// when that row is an untransformed stored message bound to one.
    fn wire_assistant_response_ids(
        &self,
        wire_messages: &[ChatCompletionRequestMessage],
        wire_source_indices: &[Option<usize>],
        rows: &ProjectionRows,
        message_ids: &[String],
    ) -> Vec<Option<crate::provider::ResponseId>> {
        wire_messages
            .iter()
            .zip(wire_source_indices.iter().copied())
            .filter(|(message, _)| matches!(message, ChatCompletionRequestMessage::Assistant(_)))
            .map(|(_, source_index)| {
                source_index
                    .and_then(|index| rows.control_item_indices.get(index))
                    .and_then(|&index| rows.items.get(index))
                    .filter(|item| item.transform == ContextProjectionTransform::None)
                    .and_then(|item| item.source.message_index())
                    .and_then(|index| message_ids.get(index))
                    .and_then(|id| self.native_response_bindings.get(id))
                    .cloned()
            })
            .collect()
    }

    /// Count the provider-prepared wire request, and charge each replayed
    /// assistant row its native reasoning text and opaque reserve. The
    /// fingerprint is recorded as soon as the request is identified, even if
    /// counting then fails.
    fn estimate_prepared_wire(
        &self,
        wire_messages: &[ChatCompletionRequestMessage],
        wire_source_indices: &[Option<usize>],
        tool_schema: &ToolSchemaPayload,
        wire_request_context: &crate::provider::ProviderRequestContext,
        output: WireEstimateOutput<'_>,
    ) -> std::result::Result<PromptEstimate, crate::provider::ProviderFailure> {
        let WireEstimateOutput {
            rows,
            estimate_fingerprint,
            native_message_budgets,
        } = output;
        let options = self
            .verification_reasoning_for_request()
            .map(crate::provider::ProviderRequestOptions::with_reasoning)
            .unwrap_or_default();
        let prepared = self.provider.prepare_request_for_estimation(
            wire_messages,
            tool_schema.tools(),
            options,
            wire_request_context,
        )?;
        *estimate_fingerprint = Some(prepared.estimate_fingerprint().map_err(|error| {
            crate::provider::ProviderFailure::configuration(format!(
                "Failed to identify prepared prompt: {error}"
            ))
        })?);
        let counted = self
            .prompt_estimator
            .estimate_prepared_for_report(
                &prepared,
                tool_schema.report_tool_schema_tokens(),
                self.budget.context_budget_tokens,
            )
            .map_err(|error| {
                crate::provider::ProviderFailure::configuration(format!("{error:#}"))
            })?;
        let native_by_slot = prepared
            .native_budget
            .iter()
            .map(|native| (native.assistant_slot, native))
            .collect::<HashMap<_, _>>();
        // SMOL can remove old assistant rows; use its source sidecar, rather
        // than the ordinal of untransformed control rows.
        let assistant_sources = wire_messages
            .iter()
            .zip(wire_source_indices.iter().copied())
            .filter(|(message, _)| matches!(message, ChatCompletionRequestMessage::Assistant(_)))
            .map(|(_, source)| source);
        for (assistant_slot, source) in assistant_sources.enumerate() {
            let (Some(native), Some(control_index)) = (native_by_slot.get(&assistant_slot), source)
            else {
                continue;
            };
            let budget = self.native_message_budget(native);
            let extra = budget
                .reasoning_tokens
                .saturating_add(budget.opaque_reserve_tokens);
            if let Some(source_index) = rows.add_control_tokens(control_index, extra) {
                native_message_budgets.insert(source_index, budget);
            }
        }
        Ok(counted)
    }

    /// The context a replayed assistant row's native reasoning costs: its
    /// reasoning text, plus a capped reserve for opaque (encrypted) content.
    fn native_message_budget(
        &self,
        native: &crate::provider::NativeBudgetAttribution,
    ) -> crate::context_view::NativeMessageBudget {
        let context_budget = self.budget.context_budget_tokens;
        let opaque_reserve_tokens = if native.opaque {
            native
                .opaque_allowance_tokens
                .map(|tokens| {
                    usize::try_from(tokens)
                        .unwrap_or(context_budget)
                        .min(context_budget)
                })
                .unwrap_or(context_budget)
        } else {
            0
        };
        let reasoning_tokens = if native.reasoning_text.is_empty() {
            0
        } else {
            self.prompt_estimator
                .estimate_text_for_report(&native.reasoning_text)
        };
        crate::context_view::NativeMessageBudget {
            reasoning_tokens,
            opaque_reserve_tokens,
            opaque_cost_unknown: native.opaque && native.opaque_allowance_tokens.is_none(),
        }
    }
}

/// The projection items under construction, the control-selected messages,
/// and the token totals charged back to each stored message.
struct ProjectionRows {
    items: Vec<ContextProjectionItem>,
    control_messages: Vec<ChatCompletionRequestMessage>,
    /// The item index of each control message.
    control_item_indices: Vec<usize>,
    source_message_tokens: Vec<usize>,
}

impl ProjectionRows {
    fn push(
        &mut self,
        item: ContextProjectionItem,
        selected: Option<ChatCompletionRequestMessage>,
    ) {
        if let Some(message) = selected {
            self.control_item_indices.push(self.items.len());
            self.control_messages.push(message);
        }
        self.items.push(item);
    }

    /// Charge `tokens` to the item behind control message `control_index` and
    /// to its stored message, returning that message's index.
    fn add_control_tokens(&mut self, control_index: usize, tokens: usize) -> Option<usize> {
        let item = self
            .control_item_indices
            .get(control_index)
            .and_then(|&index| self.items.get_mut(index))?;
        item.tokens = item.tokens.saturating_add(tokens);
        let source_index = item.source.message_index()?;
        let source_tokens = self.source_message_tokens.get_mut(source_index)?;
        *source_tokens = source_tokens.saturating_add(tokens);
        Some(source_index)
    }
}

/// Only a matching, visible single call can supply the line text in an edit receipt.
fn worker_edit_receipt(
    detail: &ToolContextDetail,
    content: &str,
    previous: &ChatCompletionRequestMessage,
) -> Option<String> {
    let ToolContextResult::Edit { summary, .. } = &detail.result else {
        return None;
    };
    let ChatCompletionRequestMessage::Assistant(assistant) = previous else {
        return None;
    };
    let [ChatCompletionMessageToolCalls::Function(call)] = assistant.tool_calls.as_deref()? else {
        return None;
    };
    if detail.name != "edit"
        || summary != content
        || call.id != detail.call_id
        || call.function.name != detail.name
        || call.function.arguments != detail.arguments
    {
        return None;
    }
    crate::tool::EditTool::repeated_excerpt_receipt(summary, &detail.arguments)
}

/// The coordinator executes each complete task locally. Only a later
/// parent request can refer to an exact duplicate in the same assistant row.
fn shared_batch_handoff(call: &ChatCompletionMessageToolCall) -> Option<String> {
    use crate::plan::ParallelTask;

    // Provider calls have canonical call_ IDs, even if a provider uses
    // batch_ on its wire. Only a plan with a shared request has batch_goal_.
    let id = call.id.strip_prefix("batch_goal_")?;
    if call.function.name != "agent"
        || id.len() != 32
        || uuid::Uuid::parse_str(id).ok()?.get_version_num() != 7
    {
        return None;
    }
    let mut args: serde_json::Value = serde_json::from_str(&call.function.arguments).ok()?;
    let tasks = args.get_mut("tasks")?.as_array_mut()?;
    if tasks.iter().any(|task| {
        task.get("folder").is_some()
            || task["agent"] != crate::subagent::BuiltinSubagentId::Batch.as_str()
    }) {
        return None;
    }
    let (first, rest) = tasks.split_first_mut()?;
    let (_, shared) = ParallelTask::split_handoff(first["prompt"].as_str()?)?;
    let mut changed = false;
    for task in rest {
        let (own, suffix) = ParallelTask::split_handoff(task["prompt"].as_str()?)?;
        if suffix == shared {
            task["prompt"] =
                format!("{own}\n[Same user request and context as the first task.]").into();
            changed = true;
        }
    }
    changed.then(|| args.to_string())
}

/// Only a Bash footer outside the complete captured stream can be redundant.
/// Never parse a marker printed by the command as the start of its metadata.
fn command_tail_start(
    detail: &ToolContextDetail,
    content: &str,
    lane: ExecutionLaneKind,
) -> Option<usize> {
    let ToolContextResult::Command {
        rendered,
        stdout,
        stderr,
        exit_code: Some(code),
        timed_out: false,
        truncation: None,
    } = &detail.result
    else {
        return None;
    };
    if detail.name != "bash" || rendered != content {
        return None;
    }
    if *code < 0 || (*code == 0 && lane != ExecutionLaneKind::Subagent) {
        return None;
    }
    let limit = run_loop::COMMAND_OUTPUT_KEEP_FULL_CHARS;
    if stdout.len() + stderr.len() > limit
        && stdout.chars().count() + stderr.chars().count() > limit
    {
        return None;
    }
    let budget = crate::tool::BashOutputBudget::normal();
    let check = |body: &str| {
        if *code == 0 {
            return budget.repeated_tail_start(rendered, body);
        }
        budget.repeated_failure_tail_start(
            rendered,
            body,
            &detail.arguments,
            *code,
            (stdout.len(), stderr.len()),
        )
    };
    match (stdout.as_str(), stderr.as_str()) {
        ("", "") => None,
        (stream, "") | ("", stream) => check(stream),
        // The two pipes can arrive in either order. Only drop the tail if
        // both captures match the rendered body verbatim. Never reorder or
        // try to reconstruct interleaved chunks.
        (out, err) => check(&[out, err].concat()).or_else(|| check(&[err, out].concat())),
    }
}

fn projection_lifecycle(
    index: usize,
    role: ContextRole,
    pinned: bool,
) -> ContextProjectionLifecycle {
    if index == 0 || role == ContextRole::System {
        ContextProjectionLifecycle::Mandatory
    } else if pinned {
        ContextProjectionLifecycle::Pinned
    } else if role == ContextRole::Tool {
        ContextProjectionLifecycle::Evictable
    } else {
        ContextProjectionLifecycle::Recent
    }
}

fn projection_cache_class(index: usize, role: ContextRole) -> ContextProjectionCacheClass {
    if index == 0 || role == ContextRole::System {
        ContextProjectionCacheClass::StablePrefix
    } else {
        ContextProjectionCacheClass::VolatileTail
    }
}

fn projection_trust_class(
    message: &ChatCompletionRequestMessage,
    role: ContextRole,
) -> ContextProjectionTrustClass {
    match role {
        ContextRole::System | ContextRole::ToolSchema => {
            ContextProjectionTrustClass::TrustedInstruction
        }
        ContextRole::User => match message {
            ChatCompletionRequestMessage::User(user) if user.name.is_none() => {
                ContextProjectionTrustClass::UserIntent
            }
            _ => ContextProjectionTrustClass::UntrustedData,
        },
        ContextRole::Assistant | ContextRole::Tool => ContextProjectionTrustClass::UntrustedData,
    }
}

fn mark_smol_transforms(
    items: &mut [ContextProjectionItem],
    control_messages: &[ChatCompletionRequestMessage],
    wire_messages: &[ChatCompletionRequestMessage],
) {
    let wire_json = wire_messages
        .iter()
        .filter_map(|message| serde_json::to_string(message).ok())
        .collect::<Vec<_>>();
    let wire_tool_call_ids = wire_messages
        .iter()
        .filter_map(tool_message_call_id)
        .collect::<HashSet<_>>();

    for (control_index, message) in control_messages.iter().enumerate() {
        let Some(item) = items
            .iter_mut()
            .filter(|item| item.selection == ContextProjectionSelection::Selected)
            .nth(control_index)
        else {
            continue;
        };
        let Ok(encoded) = serde_json::to_string(message) else {
            continue;
        };
        if wire_json.iter().any(|wire| wire == &encoded) {
            continue;
        }
        item.transform = if tool_message_call_id(message)
            .as_ref()
            .is_some_and(|call_id| wire_tool_call_ids.contains(call_id))
        {
            ContextProjectionTransform::SmolCapped
        } else {
            ContextProjectionTransform::SmolSummarized
        };
    }
}

#[cfg(test)]
mod trust_tests {
    use super::*;

    #[test]
    fn user_role_trust_uses_structured_provenance_name() {
        let human =
            crate::agent::messages::provenance_message(MessageProvenance::Human, "human request");
        assert_eq!(
            projection_trust_class(&human, ContextRole::User),
            ContextProjectionTrustClass::UserIntent
        );

        for provenance in [
            MessageProvenance::Peer,
            MessageProvenance::Background,
            MessageProvenance::Terminal,
            MessageProvenance::ToolImage,
            MessageProvenance::Memory,
            MessageProvenance::UntrustedData,
        ] {
            let message = crate::agent::messages::provenance_message(provenance, "external data");
            assert_eq!(
                projection_trust_class(&message, ContextRole::User),
                ContextProjectionTrustClass::UntrustedData,
                "{provenance:?}"
            );
        }
    }
}
