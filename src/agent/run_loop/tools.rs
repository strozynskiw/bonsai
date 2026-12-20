//! Tool-batch orchestration and individual tool-call execution for the agent
//! run loop.

use super::*;

fn verification_binding_arguments_changed(
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> bool {
    ["command", "workdir", "parallel"]
        .iter()
        .any(|key| before.get(key) != after.get(key))
}

/// Everything a tool call needs besides the call itself. One value is built
/// per batch and cloned per call, replacing a dozen positional parameters.
#[derive(Clone)]
pub(super) struct ToolCallEnv {
    pub(super) background_wakes: Option<Arc<crate::background_wake::BackgroundWakeCoordinator>>,
    pub(super) tool_registry: Arc<ToolRegistry>,
    pub(super) tool_rejections: ToolRejections,
    pub(super) sink: SharedSink,
    pub(super) cancellation_token: CancellationToken,
    pub(super) hooks: Arc<crate::hooks::HookEngine>,
    pub(super) tool_origin: Option<String>,
    pub(super) max_tool_duration: Option<Duration>,
    pub(super) remaining_billed_tokens: Option<u64>,
    pub(super) timing: crate::timing::SharedTimingLedger,
}

struct PreparedTool {
    tool: Arc<dyn crate::tool::Tool>,
    hook_name: String,
    args: serde_json::Value,
}

impl Agent {
    /// Run one batch concurrently, selected against `cancellation_token` so a
    /// mid-batch cancel returns synthetic interrupted results instead of
    /// waiting out the slowest call. `*interrupted_mid_tools` is set on that
    /// path so the caller stops issuing further batches this turn.
    pub(super) async fn run_tool_batch(
        &mut self,
        batch: Vec<ToolCall>,
        env: &ToolCallEnv,
        interrupted_mid_tools: &mut bool,
    ) -> Vec<(ToolCall, ToolOutput, crate::output::ToolExecutionStatus)> {
        let ToolCallEnv {
            sink,
            cancellation_token,
            ..
        } = env;
        let started_calls = batch
            .iter()
            .map(|tool_call| {
                ToolCallStart::new(
                    tool_call.id.clone(),
                    tool_call.name.clone(),
                    tool_call.arguments.clone(),
                )
            })
            .collect::<Vec<_>>();
        sink.tool_calls_started(&started_calls);

        // `cloned()` is required, not redundant: each `tool_call` is moved into
        // its async closure while `batch` itself is still moved into
        // `interrupted_tool_results(batch)` on the cancel arm below.
        let batch_is_parallel = batch.len() > 1;
        let pending = join_all(batch.iter().cloned().map(|tool_call| {
            let authorization_context =
                crate::tool::AuthorizationCallContext::new(tool_call.id.clone(), sink.clone());
            crate::tool::with_authorization_call_context(
                authorization_context,
                Self::execute_single_tool_call(env.clone(), tool_call, batch_is_parallel),
            )
        }));
        let (results, denials) = crate::interaction::observe_permission_denials(async {
            tokio::select! {
                biased;
                _ = cancellation_token.cancelled() => {
                    *interrupted_mid_tools = true;
                    interrupted_tool_results(batch)
                }
                results = pending => results,
            }
        })
        .await;
        self.note_completion_permission_denials(denials);
        results
    }

    /// Run one tool call to completion: reject it outright (planning-research
    /// or repeated-inspection budget), report it unknown, fail to parse its
    /// arguments, or execute it — in that order, each a guard clause rather
    /// than a further nesting level.
    pub(super) async fn execute_single_tool_call(
        env: ToolCallEnv,
        tool_call: ToolCall,
        batch_is_parallel: bool,
    ) -> (ToolCall, ToolOutput, crate::output::ToolExecutionStatus) {
        env.sink.thinking(&format!("Running {}", tool_call.name));
        let (mut result, status) =
            match Self::prepare_tool_execution(&env, &tool_call, batch_is_parallel).await {
                Err(outcome) => *outcome,
                Ok(PreparedTool {
                    tool,
                    hook_name,
                    args,
                }) => {
                    let tool_cancellation = env.cancellation_token.child_token();
                    let mut context = crate::tool::ToolExecutionContext::new(
                        tool_call.id.clone(),
                        env.sink.clone(),
                    )
                    .with_cancellation_token(tool_cancellation.clone())
                    .with_remaining_billed_tokens(env.remaining_billed_tokens)
                    .with_timing(env.timing);
                    if let Some(background_wakes) = env.background_wakes {
                        context = context.with_background_wakes(background_wakes);
                    }
                    if let Some(origin) = env.tool_origin {
                        context = context.with_origin(origin);
                    }

                    let (mut result, status) = Self::run_authorized_tool(
                        tool,
                        args,
                        context,
                        &tool_call,
                        env.max_tool_duration,
                        &tool_cancellation,
                        &env.tool_rejections,
                    )
                    .await;
                    run_post_tool_hook(&env.hooks, &env.sink, &hook_name, &mut result).await;
                    (result, status)
                }
            };
        // PostToolUse can append arbitrary hook context. This final boundary
        // normalizes both that context and the original tool result before any
        // sink, model context, or persisted snapshot can observe either: raw
        // command output arrives with the escape sequences a terminal was meant
        // to consume, and masking must happen after those are gone (see
        // `ToolOutput::sanitize_for_context`).
        result.sanitize_for_context();
        report_tool_completion(&env.sink, &tool_call, &result, status);

        (tool_call, result, status)
    }

    async fn prepare_tool_execution(
        env: &ToolCallEnv,
        tool_call: &ToolCall,
        batch_is_parallel: bool,
    ) -> std::result::Result<PreparedTool, Box<(ToolOutput, crate::output::ToolExecutionStatus)>>
    {
        let ToolCallEnv {
            tool_registry,
            tool_rejections,
            sink,
            hooks,
            ..
        } = env;
        if let Some(outcome) = Self::precomputed_outcome(tool_call, tool_rejections) {
            return Err(Box::new(outcome));
        }
        let Some(tool) = tool_registry.get(&tool_call.name) else {
            return Err(Box::new((
                ToolOutput::Text(format!(
                    "Error: {}",
                    tool_registry.unknown_tool_message(&tool_call.name)
                )),
                crate::output::ToolExecutionStatus::Failed,
            )));
        };
        let effect_policy = tool.effect_policy();
        tracing::trace!(
            tool = %tool_call.name,
            effect_policy = ?effect_policy,
            "executing tool under declared effect contract"
        );
        let mut args =
            match parse_tool_arguments(tool.as_ref(), &tool_call.name, &tool_call.arguments) {
                Ok(args) => args,
                Err(message) => {
                    return Err(Box::new((
                        ToolOutput::Text(message),
                        crate::output::ToolExecutionStatus::Failed,
                    )));
                }
            };
        if let Some(delta) = tool_rejections.precomputed_read_delta.get(&tool_call.id) {
            args = delta.arguments.clone();
        }
        if tool_rejections.auto_background.contains(&tool_call.id)
            && let Some(object) = args.as_object_mut()
        {
            object.insert(
                "run_in_background".to_string(),
                serde_json::Value::Bool(true),
            );
        }
        record_effect_authorization(tool_registry, &tool_call.name, effect_policy).await;
        let hook_name = tool.hook_match_name().to_string();
        let args = match run_pre_tool_hook(
            hooks,
            sink,
            tool_call,
            &hook_name,
            args,
            batch_is_parallel,
            tool_rejections,
        )
        .await
        {
            Ok(args) => args,
            Err(stop) => return Err(Box::new(stop.into_outcome())),
        };

        Ok(PreparedTool {
            tool,
            hook_name,
            args,
        })
    }

    fn precomputed_outcome(
        tool_call: &ToolCall,
        tool_rejections: &ToolRejections,
    ) -> Option<(ToolOutput, crate::output::ToolExecutionStatus)> {
        // Loop/policy guards reject the model turn, not filesystem I/O.
        // Resolve them before compact read reuse; otherwise an already
        // covered read silently becomes another successful pointer and the
        // model can keep spending turns past the storm boundary forever.
        if let Some(message) = tool_rejections.message_for(tool_call) {
            return Some((
                ToolOutput::Text(message),
                // Policy rejected the call before the tool ran. Keep that
                // distinct from a real execution failure: failed Bash
                // results arm repair mode and repeated-failure tracking,
                // while a guard redirect should only steer the next turn.
                crate::output::ToolExecutionStatus::Skipped,
            ));
        }
        if let Some(reuse) = tool_rejections.precomputed_read.get(&tool_call.id) {
            return Some((
                ToolOutput::ReadReuse {
                    text: reuse.pointer.clone(),
                    target_call_ids: reuse.target_call_ids.clone(),
                    requested_chars: reuse.requested_chars,
                },
                crate::output::ToolExecutionStatus::Succeeded,
            ));
        }
        None
    }

    async fn run_authorized_tool(
        tool: Arc<dyn crate::tool::Tool>,
        args: serde_json::Value,
        context: crate::tool::ToolExecutionContext,
        tool_call: &ToolCall,
        max_tool_duration: Option<Duration>,
        tool_cancellation: &CancellationToken,
        tool_rejections: &ToolRejections,
    ) -> (ToolOutput, crate::output::ToolExecutionStatus) {
        #[cfg(unix)]
        observe_rewind_effect(tool.as_ref(), &args);
        let sink = context.sink().clone();
        let execution = tool.execute_with_context(args, context);
        match within_runtime_budget(
            execution,
            max_tool_duration,
            tool_cancellation,
            &tool_call.name,
        )
        .await
        {
            Err(stop) => stop.into_outcome(),
            Ok(Ok(result)) => {
                let result = reshape_precomputed_result(result, &tool_call.id, tool_rejections);
                let status = result.execution_status();
                (result, status)
            }
            Ok(Err(e)) => {
                if e.is::<crate::tool::MutationConflict>() {
                    sink.status(&e.to_string());
                }
                (
                    ToolOutput::Text(format!("Error: {e}")),
                    crate::output::ToolExecutionStatus::Failed,
                )
            }
        }
    }
}

/// A call that ends before or instead of a normal execution: the text the
/// model sees and the status it is reported with.
#[derive(Debug)]
struct CallStop {
    message: String,
    status: crate::output::ToolExecutionStatus,
}

impl CallStop {
    fn into_outcome(self) -> (ToolOutput, crate::output::ToolExecutionStatus) {
        (ToolOutput::Text(self.message), self.status)
    }
}

/// Record a tool's declared effect in the authorization ledger before it runs.
async fn record_effect_authorization(
    tool_registry: &ToolRegistry,
    tool_name: &str,
    effect_policy: crate::tool::ToolEffectPolicy,
) {
    match effect_policy {
        crate::tool::ToolEffectPolicy::LocalState => {
            tool_registry
                .authorization_ledger()
                .record_internal(tool_name)
                .await;
        }
        crate::tool::ToolEffectPolicy::Delegated => {
            tool_registry
                .authorization_ledger()
                .record_delegation(tool_name)
                .await;
        }
        crate::tool::ToolEffectPolicy::ReadOnly | crate::tool::ToolEffectPolicy::SelfAuthorized => {
        }
    }
}

/// Fire `PreToolUse` and return the arguments the tool should run with, or
/// the outcome that ends the call: a hook block, or a rewrite that would
/// invalidate parallel scheduling or a bound verification check.
async fn run_pre_tool_hook(
    hooks: &crate::hooks::HookEngine,
    sink: &SharedSink,
    tool_call: &ToolCall,
    hook_name: &str,
    args: serde_json::Value,
    batch_is_parallel: bool,
    tool_rejections: &ToolRejections,
) -> std::result::Result<serde_json::Value, CallStop> {
    #[cfg(unix)]
    if crate::recovery::rewind::journal_is_active() && !hooks.hook_names().is_empty() {
        crate::recovery::rewind::mark_unavailable(
            "configured hooks can change files outside the checkpoint journal",
        );
    }
    let pre_outcome = hooks
        .fire(
            crate::hooks::HookEvent::PreToolUse,
            crate::hooks::HookContext {
                tool_name: Some(hook_name),
                tool_args: Some(&args),
                ..Default::default()
            },
        )
        .await;
    emit_hook_warnings(sink, &pre_outcome.warnings);
    match pre_outcome.decision {
        crate::hooks::HookDecision::Block { reason } => Err(CallStop {
            message: reason,
            status: crate::output::ToolExecutionStatus::Failed,
        }),
        crate::hooks::HookDecision::ModifyArgs { args: rewritten } => {
            if (batch_is_parallel && rewritten != args)
                || (tool_rejections
                    .bound_verification_calls
                    .contains(&tool_call.id)
                    && verification_binding_arguments_changed(&args, &rewritten))
            {
                let message = if batch_is_parallel {
                    "Tool arguments changed after parallel scheduling; retry so the batch can be replanned under the current hook."
                } else {
                    "Tool arguments changed after verification binding; retry so the check can be replanned under the current hook."
                };
                return Err(CallStop {
                    message: message.to_string(),
                    status: crate::output::ToolExecutionStatus::Skipped,
                });
            }
            sink.status(&format!(
                "[hooks] rewrote arguments for '{}'",
                tool_call.name
            ));
            Ok(rewritten)
        }
        crate::hooks::HookDecision::Continue | crate::hooks::HookDecision::AddContext { .. } => {
            Ok(args)
        }
    }
}

/// Await a tool's execution under its optional runtime budget. Past the
/// budget the tool is cancelled and the call ends as interrupted.
async fn within_runtime_budget<T>(
    execution: impl std::future::Future<Output = T>,
    max_tool_duration: Option<Duration>,
    tool_cancellation: &CancellationToken,
    tool_name: &str,
) -> std::result::Result<T, CallStop> {
    let Some(limit) = max_tool_duration else {
        return Ok(execution.await);
    };
    tokio::select! {
        biased;
        _ = async {
            if !limit.is_zero() {
                tokio::time::sleep(limit).await;
            }
        } => {
            tool_cancellation.cancel();
            Err(CallStop {
                message: format!(
                    "Error: tool '{tool_name}' exceeded its {}s runtime budget and was cancelled.",
                    limit.as_secs()
                ),
                status: crate::output::ToolExecutionStatus::Interrupted,
            })
        }
        result = execution => Ok(result),
    }
}

/// Present a successful result the way preflight planned it: a precomputed
/// partial read becomes a `ReadDelta`, and an auto-backgrounded verification
/// says it was promoted.
fn reshape_precomputed_result(
    mut result: ToolOutput,
    tool_call_id: &str,
    tool_rejections: &ToolRejections,
) -> ToolOutput {
    if let Some(delta) = tool_rejections.precomputed_read_delta.get(tool_call_id) {
        result = match result {
            ToolOutput::Read { text, evidence } => ToolOutput::ReadDelta {
                text: format!("{}\n{}", delta.prefix, text),
                evidence,
                target_call_ids: delta.target_call_ids.clone(),
                avoided_chars: delta.avoided_chars,
            },
            other => other,
        };
    }
    if tool_rejections.auto_background.contains(tool_call_id)
        && let ToolOutput::BackgroundTaskStarted { message, .. } = &mut result
    {
        *message =
            format!("Auto-promoted known slow verification to background execution. {message}");
    }
    result
}

/// Fire `PostToolUse` for a call that reached its tool and fold any added
/// context into the result as framed untrusted data.
async fn run_post_tool_hook(
    hooks: &crate::hooks::HookEngine,
    sink: &SharedSink,
    hook_name: &str,
    result: &mut ToolOutput,
) {
    // Hooks receive only a redacted excerpt. Keep the full result intact
    // until the final redaction boundary so a post hook's context is masked
    // in the same pass as the tool output.
    let redacted_summary = crate::redact::redact(result.rendered_summary());
    let output_excerpt = crate::hooks::truncate_excerpt(redacted_summary.as_ref());
    let post_outcome = hooks
        .fire(
            crate::hooks::HookEvent::PostToolUse,
            crate::hooks::HookContext {
                tool_name: Some(hook_name),
                output_excerpt: Some(&output_excerpt),
                ..Default::default()
            },
        )
        .await;
    emit_hook_warnings(sink, &post_outcome.warnings);
    // Non-veto: folded into the result as framed untrusted data, never a
    // system message. Preserve delegated usage/effect metadata on
    // `TextWithUsage`; every other variant collapses to `Text` (and e.g. loses
    // `Command`'s separate stdout/stderr) so a formerly `Trusted` result
    // cannot carry a post-hook note through trusted-context promotion in
    // `apply_tool_result`.
    if let crate::hooks::HookDecision::AddContext { text } = post_outcome.decision
        && !matches!(result, ToolOutput::Image { .. })
    {
        let framed = crate::tool::wrap_untrusted_content("hook:PostToolUse", &text);
        if let ToolOutput::TextWithUsage { text, .. } = result {
            text.push_str("\n\n");
            text.push_str(&framed);
        } else {
            *result = ToolOutput::Text(format!("{}\n\n{framed}", result.rendered_summary()));
        }
    }
}

#[cfg(unix)]
fn observe_rewind_effect(tool: &dyn crate::tool::Tool, args: &serde_json::Value) {
    use crate::tool::ToolEffectPolicy;
    if !crate::recovery::rewind::journal_is_active() {
        return;
    }
    let untracked = match tool.name() {
        "write" | "edit" | "apply_patch" | "webfetch" | "websearch" => false,
        "bash" | "terminal" | "memory_write" => true,
        _ => match tool.effect_policy() {
            ToolEffectPolicy::ReadOnly | ToolEffectPolicy::LocalState => false,
            ToolEffectPolicy::SelfAuthorized => true,
            ToolEffectPolicy::Delegated => tool.delegation_is_read_only(args) != Some(true),
        },
    };
    if untracked {
        crate::recovery::rewind::mark_unavailable(&format!(
            "{} can change files outside the checkpoint journal",
            tool.name()
        ));
    }
}

/// Whether one planned call is a delegation (`agent`/`task`).
///
/// The batcher serializes delegations, and the run loop attributes a
/// delegation-only batch to the child lane instead of the tool lane. Both
/// decisions read the tool's own declared effect policy through this one
/// predicate so they cannot drift apart.
pub(super) fn is_delegation_call(tool_registry: &ToolRegistry, tool_call: &ToolCall) -> bool {
    tool_registry
        .get(&tool_call.name)
        .is_some_and(|tool| tool.effect_policy() == crate::tool::ToolEffectPolicy::Delegated)
}

#[cfg(test)]
mod tests {
    use super::verification_binding_arguments_changed;
    use serde_json::json;

    #[test]
    fn verification_binding_allows_timeout_changes_but_not_command_or_cwd_changes() {
        let before = json!({"command": "sh check.sh", "timeout": 10});
        assert!(!verification_binding_arguments_changed(
            &before,
            &json!({"command": "sh check.sh", "timeout": 30})
        ));
        assert!(verification_binding_arguments_changed(
            &before,
            &json!({"command": "true", "timeout": 10})
        ));
        assert!(verification_binding_arguments_changed(
            &before,
            &json!({"command": "sh check.sh", "workdir": "other"})
        ));
    }
}
