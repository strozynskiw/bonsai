//! Tool-batch orchestration and individual tool-call execution for the agent
//! run loop.

use super::*;
use futures::FutureExt;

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
pub(super) struct ToolCallEnv<'a> {
    pub(super) background_wakes: Option<Arc<crate::background_wake::BackgroundWakeCoordinator>>,
    pub(super) tool_registry: Arc<ToolRegistry>,
    pub(super) tool_decisions: &'a ToolDecisions,
    pub(super) mutation_scope: Option<MutationScope>,
    /// Set for a lone foreground command: what to compare the project with.
    pub(super) command_scope: Option<(Arc<CommandBaseline>, PathBuf)>,
    pub(super) sink: SharedSink,
    pub(super) cancellation_token: CancellationToken,
    pub(super) delegation_cancellation: Option<CancellationToken>,
    pub(super) hooks: Arc<crate::hooks::HookEngine>,
    pub(super) tool_origin: Option<String>,
    pub(super) max_tool_duration: Option<Duration>,
    pub(super) child_budget: crate::run_budget::ChildBudget,
    pub(super) timing: crate::timing::SharedTimingLedger,
}

/// A serialized mutation may be redirected within its preflighted scope.
#[derive(Clone)]
pub(super) struct MutationScope {
    pub(super) root: PathBuf,
    pub(super) hub: Option<Arc<LspHub>>,
}

struct PreparedTool {
    targets: MutationTargets,
    tool: Arc<dyn crate::tool::Tool>,
    hook_name: String,
    preview_lines: Option<usize>,
    args: serde_json::Value,
}

impl Agent {
    /// Run one tool call to completion: reject it outright (planning-research
    /// or repeated-inspection budget), report it unknown, fail to parse its
    /// arguments, or execute it — in that order, each a guard clause rather
    /// than a further nesting level.
    pub(super) async fn execute_single_tool_call(
        env: ToolCallEnv<'_>,
        tool_call: ToolCall,
        batch_is_parallel: bool,
    ) -> ToolCallResult {
        env.sink.thinking(&format!("Running {}", tool_call.name));
        let preparation = env
            .delegation_cancellation
            .as_ref()
            .unwrap_or(&env.cancellation_token);
        let prepared = tokio::select! {
            biased;
            _ = preparation.cancelled() => Err(Box::new(CallStop::interrupted().into_outcome())),
            prepared = Self::prepare_tool_execution(&env, &tool_call, batch_is_parallel) => prepared,
        };
        let mut targets = MutationTargets::default();
        let mut changes = None;
        let command_execution =
            (tool_call.name == "bash").then(|| Arc::new(std::sync::OnceLock::new()));
        let (mut result, status) = match prepared {
            Err(outcome) => *outcome,
            Ok(PreparedTool {
                targets: prepared_targets,
                tool,
                hook_name,
                preview_lines,
                args,
            }) => {
                // Check the final arguments after hook rewrites. A replacement
                // request must not tear down a mutation already in progress.
                let cancellation = match &env.delegation_cancellation {
                    Some(token) if tool.delegation_is_read_only(&args) == Some(true) => token,
                    _ => &env.cancellation_token,
                };
                let tool_cancellation = cancellation.child_token();
                let mut context =
                    crate::tool::ToolExecutionContext::new(tool_call.id.clone(), env.sink.clone())
                        .with_cancellation_token(tool_cancellation.clone())
                        .with_child_budget(env.child_budget)
                        .with_started_by(env.tool_decisions.started_by)
                        .with_timing(env.timing);
                context.preview_lines = preview_lines;
                context.command_execution = command_execution.clone();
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
                    env.tool_decisions,
                )
                .await;
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {},
                    () = run_post_tool_hook(&env.hooks, &env.sink, &hook_name, &mut result) => {},
                }
                if status.is_success() {
                    targets = prepared_targets;
                }
                // A command that failed or was stopped may still have written.
                if status != crate::output::ToolExecutionStatus::Started
                    && let Some((baseline, root)) = &env.command_scope
                {
                    changes = Some(Box::new(Box::pin(baseline.changes(root)).await));
                }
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

        ToolCallResult {
            denial: None,
            call: tool_call,
            output: result,
            status,
            execution: command_execution.and_then(|measurement| measurement.get().copied()),
            targets,
            changes,
        }
    }

    async fn prepare_tool_execution(
        env: &ToolCallEnv<'_>,
        tool_call: &ToolCall,
        batch_is_parallel: bool,
    ) -> std::result::Result<PreparedTool, Box<(ToolOutput, crate::output::ToolExecutionStatus)>>
    {
        let ToolCallEnv {
            tool_registry,
            tool_decisions,
            sink,
            hooks,
            ..
        } = env;
        if let Some(outcome) = Self::precomputed_outcome(tool_call, tool_decisions) {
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
        // Keep the advertised call intact for history, tool events and the
        // repeated-failure guard. Only strict writer validation sees this copy.
        let arguments = if tool_call.name == "plan_replace_draft" {
            tool_decisions
                .draft_arguments
                .get(&tool_call.arguments)
                .unwrap_or(&tool_call.arguments)
        } else {
            &tool_call.arguments
        };
        let mut args = match tool_decisions.reads.get(&tool_call.id) {
            Some(ReadPlan::Delta { arguments, .. }) => arguments.clone(),
            _ => parse_tool_arguments(tool.as_ref(), &tool_call.name, arguments).map_err(
                |message| {
                    Box::new((
                        ToolOutput::Text(message),
                        crate::output::ToolExecutionStatus::Failed,
                    ))
                },
            )?,
        };
        if tool_decisions.auto_background.contains(&tool_call.id)
            && let Some(object) = args.as_object_mut()
        {
            object.insert(
                "run_in_background".to_string(),
                serde_json::Value::Bool(true),
            );
        }
        record_effect_authorization(tool_registry, &tool_call.name, effect_policy)
            .await
            .map_err(|error| {
                Box::new((
                    ToolOutput::Text(format!("Error: {error:#}")),
                    crate::output::ToolExecutionStatus::Failed,
                ))
            })?;
        // Only standalone read_files expansion can request previews. Pin
        // this member's limit before a hook can rewrite its arguments.
        let preview_lines = tool_decisions.preview_read.then(|| {
            args["end_line"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or_default()
        });
        let hook_name = tool.hook_match_name().to_string();
        let args = match run_pre_tool_hook(
            hooks,
            sink,
            tool_call,
            &hook_name,
            args,
            batch_is_parallel,
            tool_decisions,
        )
        .await
        {
            Ok(args) => args,
            Err(stop) => return Err(Box::new(stop.into_outcome())),
        };

        // The batcher saw the original payload. A delegation must still be
        // read-only after argument repair, hooks and live tool discovery.
        if batch_is_parallel
            && effect_policy == crate::tool::ToolEffectPolicy::Delegated
            && tool.delegation_is_read_only(&args) != Some(true)
        {
            return Err(Box::new((
                ToolOutput::Text("Cannot confirm a read-only subagent for this parallel call. Retry the delegation separately.".into()),
                crate::output::ToolExecutionStatus::Skipped,
            )));
        }
        let targets = mutation_targets(tool_call, &args, env.mutation_scope.as_ref())
            .await
            .map_err(|stop| Box::new(stop.into_outcome()))?;
        Ok(PreparedTool {
            targets,
            tool,
            hook_name,
            preview_lines,
            args,
        })
    }

    fn precomputed_outcome(
        tool_call: &ToolCall,
        tool_decisions: &ToolDecisions,
    ) -> Option<(ToolOutput, crate::output::ToolExecutionStatus)> {
        // Loop/policy guards reject the model turn, not filesystem I/O.
        // Resolve them before compact read reuse; otherwise an already
        // covered read silently becomes another successful pointer and the
        // model can keep spending turns past the storm boundary forever.
        if let Some(message) = tool_decisions.message_for(tool_call) {
            return Some((
                ToolOutput::Text(message),
                // Policy rejected the call before the tool ran. Keep that
                // distinct from a real execution failure: failed Bash
                // results arm repair mode and repeated-failure tracking,
                // while a guard redirect should only steer the next turn.
                crate::output::ToolExecutionStatus::Skipped,
            ));
        }
        if let Some(ReadPlan::Reuse {
            pointer,
            target_call_ids,
            requested_chars,
        }) = tool_decisions.reads.get(&tool_call.id)
        {
            return Some((
                ToolOutput::ReadReuse {
                    text: pointer.clone(),
                    target_call_ids: target_call_ids.clone(),
                    requested_chars: *requested_chars,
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
        tool_decisions: &ToolDecisions,
    ) -> (ToolOutput, crate::output::ToolExecutionStatus) {
        #[cfg(unix)]
        observe_rewind_effect(tool.as_ref(), &args);
        let sink = context.sink().clone();
        let settling = if tool.effect_policy() != crate::tool::ToolEffectPolicy::Delegated {
            Settling::Nothing
        } else if crate::tool::declares_batch(&args) {
            Settling::Report
        } else {
            Settling::Usage
        };
        let execution = tool.execute_with_context(args, context);
        match within_runtime_budget(
            execution,
            max_tool_duration,
            tool_cancellation,
            &tool_call.name,
            settling,
        )
        .await
        {
            Err(stop) => stop.into_outcome(),
            Ok(Ok(result)) => {
                let result = reshape_precomputed_result(result, &tool_call.id, tool_decisions);
                let status = result.execution_status();
                (result, status)
            }
            Ok(Err(e)) => {
                if e.is::<crate::tool::MutationConflict>() {
                    sink.status(&e.to_string());
                }
                (
                    ToolOutput::Text(format!("Error: {}", failure_text(&e))),
                    crate::output::ToolExecutionStatus::Failed,
                )
            }
        }
    }
}

/// A tool failure with the reasons under it. "Failed to write file" alone
/// gives the model nothing to act on; "permission denied" does. A cause that
/// an outer message already quotes is not repeated.
fn failure_text(error: &anyhow::Error) -> String {
    let mut text = error.to_string();
    for cause in error.chain().skip(1) {
        let cause = cause.to_string();
        if !cause.is_empty() && !text.contains(&cause) {
            text.push_str(": ");
            text.push_str(&cause);
        }
    }
    text
}

pub(super) async fn mutation_targets(
    call: &ToolCall,
    args: &serde_json::Value,
    scope: Option<&MutationScope>,
) -> Result<MutationTargets, CallStop> {
    let paths = match call.name.as_str() {
        "apply_patch" => crate::tool::patch_target_paths(args),
        "write" | "edit" => path_arg(args).map(str::to_owned).into_iter().collect(),
        _ => return Ok(MutationTargets::default()),
    };
    let requested = scoped_instruction_paths(call);
    let mut targets = MutationTargets {
        paths,
        diagnostics: None,
    };
    if requested == targets.paths {
        return Ok(targets);
    }

    // Only the original directories have had their scoped instructions
    // admitted. A different scope requires a new turn before writing.
    let replan = || CallStop {
        message: "Mutation targets changed outside preflight coverage. Retry with the effective \
                  paths so steering and diagnostics can be checked."
            .to_owned(),
        status: crate::output::ToolExecutionStatus::Skipped,
    };
    let scope = scope.ok_or_else(replan)?;
    let checked = requested
        .iter()
        .filter_map(|path| scoped_target_dir(&scope.root, path))
        .collect::<HashSet<_>>();
    if targets
        .paths
        .iter()
        .any(|path| scoped_target_dir(&scope.root, path).is_none_or(|dir| !checked.contains(&dir)))
    {
        return Err(replan());
    }
    if let Some(hub) = &scope.hub {
        let baseline = Agent::diagnostic_baseline_for_paths(hub, &targets.paths)
            .await.map_err(|err| CallStop {
                message: format!("Cannot refresh diagnostics for rewritten targets: {err}. Retry with the effective paths."),
                status: crate::output::ToolExecutionStatus::Skipped,
            })?;
        targets.diagnostics = Some(Box::new(baseline));
    }
    Ok(targets)
}

/// A call that ends before or instead of a normal execution: the text the
/// model sees and the status it is reported with.
#[derive(Debug)]
pub(super) struct CallStop {
    message: String,
    status: crate::output::ToolExecutionStatus,
}

impl CallStop {
    fn interrupted() -> Self {
        Self {
            message: INTERRUPTED_TOOL_MESSAGE.to_owned(),
            status: crate::output::ToolExecutionStatus::Interrupted,
        }
    }

    fn into_outcome(self) -> (ToolOutput, crate::output::ToolExecutionStatus) {
        (ToolOutput::Text(self.message), self.status)
    }
}

/// Record a tool's declared effect in the authorization ledger before it runs.
async fn record_effect_authorization(
    tool_registry: &ToolRegistry,
    tool_name: &str,
    effect_policy: crate::tool::ToolEffectPolicy,
) -> anyhow::Result<()> {
    match effect_policy {
        crate::tool::ToolEffectPolicy::LocalState => {
            tool_registry
                .authorization_ledger()
                .record_internal(tool_name)
                .await
        }
        crate::tool::ToolEffectPolicy::Delegated => {
            tool_registry
                .authorization_ledger()
                .record_delegation(tool_name)
                .await
        }
        crate::tool::ToolEffectPolicy::ReadOnly | crate::tool::ToolEffectPolicy::SelfAuthorized => {
            Ok(())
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
    tool_decisions: &ToolDecisions,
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
                || (tool_decisions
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

/// What a stopped call can still hand back once its cancellation is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settling {
    Nothing,
    /// One child: what it spent. Its own text only says that it was stopped.
    Usage,
    /// A batch: also which tasks finished, and with what answers.
    Report,
}

/// Await a tool's execution under its optional runtime budget. Past the
/// budget the tool is cancelled and the call ends as interrupted.
async fn within_runtime_budget(
    execution: impl std::future::Future<Output = Result<ToolOutput>>,
    max_tool_duration: Option<Duration>,
    tool_cancellation: &CancellationToken,
    tool_name: &str,
    settling: Settling,
) -> std::result::Result<Result<ToolOutput>, CallStop> {
    if tool_cancellation.is_cancelled() {
        return Err(CallStop::interrupted());
    }
    tokio::pin!(execution);
    let stop = tokio::select! {
        biased;
        _ = tool_cancellation.cancelled() => CallStop::interrupted(),
        limit = async {
            let Some(limit) = max_tool_duration else {
                return std::future::pending::<Duration>().await;
            };
            if !limit.is_zero() {
                tokio::time::sleep(limit).await;
            }
            limit
        } => {
            tool_cancellation.cancel();
            CallStop {
                message: format!(
                    "Error: tool '{tool_name}' exceeded its {}s runtime budget and was cancelled.",
                    limit.as_secs()
                ),
                status: crate::output::ToolExecutionStatus::Interrupted,
            }
        }
        result = &mut execution => return Ok(result),
    };
    // A scoped runner can settle its already billed turns synchronously once
    // cancelled. Never wait for an uncooperative provider or re-poll a shell.
    if settling != Settling::Nothing
        && max_tool_duration != Some(Duration::ZERO)
        && let Some(Ok(mut output)) = execution.now_or_never()
        && let ToolOutput::TextWithUsage { text, status, .. } = &mut output
    {
        *text = match settling {
            Settling::Report => format!("{}\n\n{text}", stop.message),
            _ => stop.message,
        };
        *status = stop.status;
        return Ok(Ok(output));
    }
    Err(stop)
}

/// Present a successful result the way preflight planned it: a precomputed
/// partial read becomes a `ReadDelta`, and an auto-backgrounded verification
/// says it was promoted.
fn reshape_precomputed_result(
    mut result: ToolOutput,
    tool_call_id: &str,
    tool_decisions: &ToolDecisions,
) -> ToolOutput {
    if let Some(ReadPlan::Delta {
        prefix,
        target_call_ids,
        avoided_chars,
        ..
    }) = tool_decisions.reads.get(tool_call_id)
    {
        result = match result {
            ToolOutput::Read { text, evidence } => ToolOutput::ReadDelta {
                text: format!("{}\n{}", prefix, text),
                evidence,
                target_call_ids: target_call_ids.clone(),
                avoided_chars: *avoided_chars,
            },
            other => other,
        };
    }
    if tool_decisions.auto_background.contains(tool_call_id)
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
    // system message. Preserve delegated usage and explicit no-op results.
    // Other non-image variants collapse to `Text` (and e.g. lose
    // `Command`'s separate stdout/stderr) so a formerly `Trusted` result
    // cannot carry a post-hook note through trusted-context promotion in
    // `apply_tool_result`.
    if let crate::hooks::HookDecision::AddContext { text } = post_outcome.decision
        && !matches!(result, ToolOutput::Image { .. })
    {
        let framed = crate::tool::wrap_untrusted_content("hook:PostToolUse", &text);
        if let ToolOutput::TextWithUsage { text, .. } | ToolOutput::Unchanged(text) = result {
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
            // Tasks of a batch write in checkouts of their own.
            ToolEffectPolicy::Delegated => {
                !crate::tool::declares_batch(args)
                    && tool.delegation_is_read_only(args) != Some(true)
            }
        },
    };
    if untracked {
        crate::recovery::rewind::mark_unavailable(&format!(
            "{} can change files outside the checkpoint journal",
            tool.name()
        ));
    }
}

/// Whether a delegation call declares several tasks at once.
pub(super) fn is_batch_call(tool_call: &ToolCall) -> bool {
    serde_json::from_str(&tool_call.arguments).is_ok_and(|args| crate::tool::declares_batch(&args))
}

/// Whether one planned call is a delegation (`agent`/`task`).
///
/// Timing and checkpointing use the same declared effect policy.
pub(super) fn is_delegation_call(tool_registry: &ToolRegistry, tool_call: &ToolCall) -> bool {
    tool_registry
        .get(&tool_call.name)
        .is_some_and(|tool| tool.effect_policy() == crate::tool::ToolEffectPolicy::Delegated)
}

#[cfg(test)]
mod tests {
    use super::{failure_text, verification_binding_arguments_changed};
    use serde_json::json;

    #[test]
    fn a_tool_failure_names_its_cause_once() {
        use anyhow::Context as _;
        let denied = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let error = Err::<(), _>(denied()).context("Failed to write file: a.txt");
        assert_eq!(
            failure_text(&error.unwrap_err()),
            "Failed to write file: a.txt: permission denied"
        );
        let quoted = Err::<(), _>(denied()).with_context(|| format!("No access: {}", denied()));
        assert_eq!(
            failure_text(&quoted.unwrap_err()),
            "No access: permission denied"
        );
    }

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
