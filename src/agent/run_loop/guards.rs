//! Loop guards: the per-turn detectors that reject or stop repeated
//! inspection, read storms, repeated failures, planning-research overruns,
//! session-title churn, delegated-read overlap and implementation stalls.

use super::*;
use crate::verification::CheckHistory;

pub(super) fn planning_research_limit_message() -> String {
    format!(
        "Error: planning research budget reached after {PLANNING_RESEARCH_TURN_LIMIT} tool-call turns without a canvas update. Stop calling read, grep, project_info, bash, or other inspection tools. If a consequential choice is unresolved, ask the user now with the question tool. Otherwise, write the complete initial canvas with plan_replace_draft and state any non-consequential assumption in the plan. Never put open questions on the canvas."
    )
}

pub(super) fn planning_research_stop_message() -> String {
    "Agent stopped after the planning research limit: the model repeated non-progress planning tools after Bonsai rejected the over-budget turn. Ask the user with the question tool, update the plan canvas with no open questions, or start a new turn with narrower instructions."
        .to_string()
}

pub(super) fn planning_research_advisory_message() -> String {
    format!(
        "### Planning decision required\n- Planning research has reached the {PLANNING_RESEARCH_TURN_LIMIT}-turn budget without a canvas update.\n- Do not inspect further. If a consequential choice is unresolved, ask the user now with the question tool.\n- Otherwise, call plan_replace_draft once with the title, sections, and complete tasks or phases. State any non-consequential assumption in a section; never put open questions on the canvas."
    )
}

#[derive(Debug, Default)]
pub(super) struct PlanningResearchGuard {
    pub(super) turns_without_progress: usize,
    pub(super) rejections: usize,
}

impl PlanningResearchGuard {
    pub(super) fn reset(&mut self) {
        self.turns_without_progress = 0;
        self.rejections = 0;
    }
}

/// One guard's verdict on a turn's tool calls: `Reject` answers the offending
/// calls with synthetic results (the payload — a message, target set, or
/// per-call rejection map — varies by guard) and lets the run continue; `Stop`
/// terminates the run with a message. Every guard shares this shape so they all
/// resolve identically through [`resolve_guard`].
pub(super) enum GuardAction<T> {
    Reject(T),
    Stop(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadGuardBlockerReason {
    ReadStorm,
    RepeatedInspection,
    DelegatedReread,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct ReadGuardBlocker {
    reason: ReadGuardBlockerReason,
    message: String,
}

impl ReadGuardBlocker {
    #[cfg(test)]
    pub(crate) fn reason(&self) -> ReadGuardBlockerReason {
        self.reason
    }
}

/// Resolve one guard's action. A `Reject` warns and hands its payload back for
/// the caller to answer the offending calls; a `Stop` warns, logs the discarded
/// response, and bails the run; `None` passes through. Centralized so no guard
/// path can forget the warn / `log_response` / bail ritual.
pub(super) fn resolve_guard<T>(
    agent: &Agent,
    name: &'static str,
    action: Option<GuardAction<T>>,
    response: &StreamedResponse,
) -> Result<Option<T>> {
    match action {
        Some(GuardAction::Reject(payload)) => {
            tracing::warn!(target: "bonsai::guard", guard = name, action = "reject", "guard rejected tool calls");
            Ok(Some(payload))
        }
        Some(GuardAction::Stop(message)) => {
            tracing::warn!(target: "bonsai::guard", guard = name, action = "stop", "guard stopped run");
            agent.log_response(response, false);
            let reason = match name {
                "read_storm" => Some(ReadGuardBlockerReason::ReadStorm),
                "repeated_inspection" => Some(ReadGuardBlockerReason::RepeatedInspection),
                "delegated_read" => Some(ReadGuardBlockerReason::DelegatedReread),
                _ => None,
            };
            if let Some(reason) = reason {
                return Err(anyhow::Error::new(ReadGuardBlocker { reason, message }));
            }
            bail!("{message}")
        }
        None => Ok(None),
    }
}

pub(super) type PlanningResearchAction = GuardAction<String>;

pub(super) type SessionTitleAction = GuardAction<HashMap<String, String>>;

#[derive(Debug)]
pub(super) struct SessionTitleGuard {
    pub(super) policy: SessionTitleRunPolicy,
    pub(super) handled: bool,
    pub(super) title_only_rejections: usize,
}

impl Default for SessionTitleGuard {
    fn default() -> Self {
        Self::new(SessionTitleRunPolicy::ContinuationOrAutomatic)
    }
}

impl SessionTitleGuard {
    pub(super) const fn new(policy: SessionTitleRunPolicy) -> Self {
        Self {
            policy,
            handled: false,
            title_only_rejections: 0,
        }
    }

    pub(super) fn project_registry(&self, registry: Arc<ToolRegistry>) -> Arc<ToolRegistry> {
        if self.policy.allows_initial_attempt() && !self.handled {
            registry
        } else {
            registry.without("set_session_title")
        }
    }

    pub(super) fn action_for(&mut self, tool_calls: &[ToolCall]) -> Option<SessionTitleAction> {
        let title_calls = tool_calls
            .iter()
            .filter(|tool_call| tool_call.name == "set_session_title")
            .collect::<Vec<_>>();
        if title_calls.is_empty() {
            self.title_only_rejections = 0;
            return None;
        }

        if self.policy.allows_initial_attempt() && !self.handled {
            if title_calls.len() == 1 {
                return None;
            }
            let rejected = title_calls
                .into_iter()
                .skip(1)
                .map(|tool_call| (tool_call.id.clone(), self.rejection_message().to_string()))
                .collect();
            return Some(GuardAction::Reject(rejected));
        }

        if title_calls.len() == tool_calls.len() {
            if self.title_only_rejections >= SESSION_TITLE_ONLY_REJECTION_LIMIT {
                return Some(GuardAction::Stop(session_title_loop_stop_message()));
            }
            self.title_only_rejections = self.title_only_rejections.saturating_add(1);
        } else {
            self.title_only_rejections = 0;
        }
        Some(GuardAction::Reject(
            title_calls
                .into_iter()
                .map(|tool_call| (tool_call.id.clone(), self.rejection_message().to_string()))
                .collect(),
        ))
    }

    pub(super) fn observe(&mut self, observations: &[ToolCallObservation]) {
        if observations.iter().any(|observation| {
            observation.tool_name == "set_session_title"
                || observation.status != crate::output::ToolExecutionStatus::Skipped
        }) {
            self.handled = true;
        }
    }

    pub(super) fn reset(&mut self, policy: SessionTitleRunPolicy) {
        *self = Self::new(policy);
    }

    pub(super) const fn rejection_message(&self) -> &'static str {
        match self.policy {
            SessionTitleRunPolicy::ExplicitHumanTask => session_title_rejection_message(),
            SessionTitleRunPolicy::ContinuationOrAutomatic => {
                continuation_title_rejection_message()
            }
        }
    }
}

pub(super) const fn session_title_rejection_message() -> &'static str {
    "set_session_title is limited to one attempt before substantive work in each explicit human \
     turn. It was already attempted or task work has begun. Do not call it for Harness notes, \
     retries, `continue`, corrections, or phase changes; perform the pending substantive action now."
}

pub(super) const fn continuation_title_rejection_message() -> &'static str {
    "set_session_title is unavailable on continuation, retry, and automatic runs because no new \
     human task boundary exists. Preserve the current title and perform the pending substantive \
     action now."
}

pub(super) fn session_title_loop_stop_message() -> String {
    "Session-title loop guard stopped the run after set_session_title was repeated despite an \
     explicit rejection. The title is metadata and was already handled, but no substantive task \
     action followed. Partial workspace and conversation state are preserved."
        .to_string()
}

#[derive(Debug, Default)]
pub(super) struct ToolDecisions {
    pub(super) started_by: crate::tool::StartedBy,
    /// Only a standalone, expanded read_files can opt into bounded previews.
    pub(super) preview_read: bool,
    /// Only for the built-in batch draft writer. Key by the exact original
    /// arguments so a malformed sibling can never inherit a valid replacement.
    pub(super) draft_arguments: HashMap<String, String>,
    /// Title calls after the one metadata attempt permitted at a human boundary.
    pub(super) session_title: HashMap<String, String>,
    /// Mutations planned before newly discovered or changed scoped steering was
    /// active. The update is injected and the model must re-plan the write.
    pub(super) scoped_steering: HashMap<String, String>,
    /// Only shortcuts are stored. No entry means execute normally.
    pub(super) reads: HashMap<String, ReadPlan>,
    pub(super) auto_background: HashSet<String>,
    pub(super) planning_research: Option<String>,
    /// Broad parent reads that duplicate current full-file delegated evidence
    /// without explaining why parent-local bytes are still essential.
    pub(super) delegated_read: HashMap<String, String>,
    pub(super) repeated_inspection: Option<String>,
    /// Read targets that stormed this turn. A call is rejected only when its own
    /// target is in the set, so sibling reads of other files pass through.
    pub(super) read_storm: Option<HashSet<String>>,
    /// Identical calls that already failed twice. Keyed by call id so a fresh
    /// sibling in the same batch still executes.
    pub(super) repeated_failure: HashMap<String, String>,
    /// Calls whose verification evidence was bound to the planned arguments.
    pub(super) bound_verification_calls: HashSet<String>,
    /// Serial reviewer calls after automatic review, plus verification calls
    /// after the unchanged workspace passed its final gate.
    pub(super) finalization: HashMap<String, String>,
}

impl ToolDecisions {
    pub(super) fn message_for(&self, tool_call: &ToolCall) -> Option<String> {
        if let Some(message) = self.session_title.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(message) = self.planning_research.as_deref()
            && !planning_tool_makes_progress(tool_call)
        {
            return Some(message.to_string());
        }

        if let Some(message) = self.delegated_read.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(message) = self.scoped_steering.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(stormed) = self.read_storm.as_ref()
            && let Some(target) = read_storm_target(tool_call)
            && stormed.contains(&target)
        {
            return Some(read_storm_loop_message(&target));
        }

        if let Some(message) = self.repeated_failure.get(&tool_call.id) {
            return Some(message.clone());
        }

        if let Some(message) = self.finalization.get(&tool_call.id) {
            return Some(message.clone());
        }

        self.repeated_inspection.as_deref().map(str::to_string)
    }
}

pub(super) type DelegatedReadAction = GuardAction<HashMap<String, String>>;

#[derive(Debug, Default)]
pub(super) struct DelegatedReadGuard {
    pub(super) rejected_paths: HashSet<PathBuf>,
}

impl DelegatedReadGuard {
    pub(super) fn reset(&mut self) {
        self.rejected_paths.clear();
    }
}

#[derive(Debug)]
pub(super) struct DelegatedReadOverlap {
    pub(super) call_id: String,
    pub(super) canonical_path: PathBuf,
    pub(super) display_path: String,
    pub(super) subtasks: Vec<String>,
    pub(super) concrete_reason: bool,
}

impl Agent {
    pub(super) async fn auto_background_verification_calls(
        &self,
        tool_calls: &[ToolCall],
    ) -> HashSet<String> {
        if crate::tool::repair_scope::active() {
            return HashSet::new();
        }
        let runs_a_check = tool_calls.iter().any(|call| {
            call.name == "bash"
                && tool_argument_string(&call.arguments, "command")
                    .is_some_and(|command| self.verification_kind_for_command(&command).is_some())
        });
        let history = if runs_a_check {
            self.check_history().await
        } else {
            CheckHistory::default()
        };
        resolve_auto_background_verification_calls(
            tool_calls,
            &history,
            self.auto_background_verification,
            self.verification.active_verification.is_some(),
        )
    }

    pub(super) fn delegated_read_action(
        &mut self,
        tool_calls: &[ToolCall],
        guard: &mut DelegatedReadGuard,
    ) -> Option<DelegatedReadAction> {
        for tool_call in tool_calls {
            if let Some(path) = delegated_read_recovery_path(tool_call, &self.project_root) {
                guard.rejected_paths.remove(&path);
            }
        }

        let overlaps = self.delegated_read_overlaps(tool_calls);
        self.record_delegated_read_overlaps(&overlaps);
        let rejected_before_turn = guard.rejected_paths.clone();
        let mut rejections = HashMap::new();
        for overlap in overlaps {
            if overlap.concrete_reason {
                guard.rejected_paths.remove(&overlap.canonical_path);
                tracing::info!(
                    target: "bonsai::guard",
                    guard = "delegated_read",
                    action = "recover",
                    recovery_action = "explicit_reason",
                    path = %overlap.display_path,
                    "guard admitted justified parent reread",
                );
                continue;
            }
            if rejected_before_turn.contains(&overlap.canonical_path) {
                return Some(DelegatedReadAction::Stop(format!(
                    "Agent stopped after a delegated-reread loop for {}: the model repeated a broad parent read without the concrete reason requested by the prior guard result.",
                    overlap.display_path
                )));
            }
            guard.rejected_paths.insert(overlap.canonical_path);
            rejections.insert(
                overlap.call_id,
                format!(
                    "Error: broad parent reread deferred for {}: completed delegation {} already observed the full file. Use the child report, read a narrow cited/risky range with read_region/read_symbol, or retry once with a concrete `reason` explaining why complete parent-local bytes are essential (for example, edit authorization or missing uncited evidence).",
                    overlap.display_path,
                    overlap.subtasks.join(", ")
                ),
            );
        }
        (!rejections.is_empty()).then_some(DelegatedReadAction::Reject(rejections))
    }

    pub(super) fn delegated_read_overlaps(
        &self,
        tool_calls: &[ToolCall],
    ) -> Vec<DelegatedReadOverlap> {
        let mut overlaps = Vec::new();
        for tool_call in tool_calls {
            let Some((canonical_path, display_path)) =
                broad_read_target(tool_call, &self.project_root)
            else {
                continue;
            };
            let mut subtasks = self
                .read_evidence
                .delegated_read_evidence
                .iter()
                .filter(|delegated| {
                    let evidence = &delegated.evidence;
                    evidence.observation_is_current()
                        && evidence.observation().coverage() == crate::tool::ReadCoverage::Full
                        && evidence.observation().canonical_path() == canonical_path
                })
                .map(|delegated| delegated.subtask_id.as_str())
                .collect::<Vec<_>>();
            if subtasks.is_empty() {
                continue;
            }
            subtasks.sort_unstable();
            subtasks.dedup();
            overlaps.push(DelegatedReadOverlap {
                call_id: tool_call.id.clone(),
                canonical_path,
                display_path,
                subtasks: subtasks.into_iter().map(str::to_string).collect(),
                concrete_reason: delegated_read_reason_is_concrete(tool_call),
            });
        }
        overlaps
    }

    pub(super) fn record_delegated_read_overlaps(&mut self, overlaps: &[DelegatedReadOverlap]) {
        for overlap in overlaps {
            let advice_key = format!(
                "{}:{}",
                overlap.canonical_path.display(),
                overlap.subtasks.join(",")
            );
            if !self
                .read_evidence
                .delegated_overlap_advised
                .insert(advice_key)
            {
                continue;
            }
            self.usage
                .record_delegated_parent_overlap(&self.execution_lane);
            tracing::info!(
                target: "bonsai::delegation",
                path = %overlap.display_path,
                subtasks = ?overlap.subtasks,
                "broad parent reread overlaps delegated full-file coverage",
            );
        }
    }

    #[cfg(test)]
    pub(in crate::agent) fn observe_delegated_read_overlap(&mut self, tool_calls: &[ToolCall]) {
        let overlaps = self.delegated_read_overlaps(tool_calls);
        self.record_delegated_read_overlaps(&overlaps);
    }

    pub(in crate::agent) fn read_follows_compact_reuse(&self, tool_call: &ToolCall) -> bool {
        if self
            .current_covering_compact_reuse_target(tool_call)
            .is_some()
        {
            return true;
        }
        if self.most_recent_live_structured_read_is_reuse(tool_call) {
            return true;
        }
        self.read_evidence
            .inspection_events
            .iter()
            .any(|(call_id, admission)| {
                if admission.outcome != InspectionOutcome::Reused {
                    return false;
                }
                if !self.tool_result_is_live(call_id) {
                    return false;
                }
                let Some(prior_detail) = self.tool_context_details.get(call_id) else {
                    return false;
                };
                if prior_detail.name != tool_call.name
                    || normalize_tool_call_arguments_json(&prior_detail.arguments)
                        != normalize_tool_call_arguments_json(&tool_call.arguments)
                {
                    return false;
                }
                let Some(target_call_id) = admission.reuse_target_tool_call_id.as_deref() else {
                    return false;
                };
                if !self.tool_result_is_live(target_call_id) {
                    return false;
                }
                if tool_call.name == "bash" {
                    // Bash read details do not carry typed ReadEvidence. The prior
                    // Reused event itself proves that this exact clean cat/head/tail
                    // call matched a live full result; execution has already
                    // produced current bytes, so return them on the explicit retry.
                    return true;
                }
                self.tool_context_details
                    .get(target_call_id)
                    .and_then(|detail| detail.read_evidence.as_ref())
                    .is_some_and(ReadEvidence::observation_is_current)
            })
    }

    pub(super) fn most_recent_live_structured_read_is_reuse(&self, tool_call: &ToolCall) -> bool {
        if !structured_file_read_tool(&tool_call.name) {
            return false;
        }
        let Some((requested_target, _path)) = file_read_target(tool_call) else {
            return false;
        };
        self.messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, message)| {
                let call_id = tool_message_call_id(message)?;
                if self.message_has_control(index, message, |state| {
                    state.stubbed || state.drop_next_turn
                }) {
                    return None;
                }
                let detail = self.tool_context_details.get(&call_id)?;
                if !structured_file_read_tool(&detail.name) {
                    return None;
                }
                let prior = ToolCall {
                    id: call_id,
                    name: detail.name.clone(),
                    arguments: detail.arguments.clone(),
                };
                let (target, _path) = file_read_target(&prior)?;
                (target == requested_target).then_some(detail)
            })
            .next()
            .is_some_and(|detail| {
                let Some(target_call_id) = detail.reuse_target_call_id.as_deref() else {
                    return false;
                };
                self.tool_result_is_live(target_call_id)
                    && self
                        .tool_context_details
                        .get(target_call_id)
                        .and_then(|target| target.read_evidence.as_ref())
                        .is_some_and(ReadEvidence::observation_is_current)
            })
    }

    pub(super) fn tool_result_is_live(&self, call_id: &str) -> bool {
        self.messages.iter().enumerate().any(|(index, message)| {
            tool_message_call_id(message).as_deref() == Some(call_id)
                && !self.message_has_control(index, message, |state| {
                    state.stubbed || state.drop_next_turn
                })
        })
    }

    pub(super) async fn read_target_versions(&self, tool_calls: &[ToolCall]) -> ReadTargetVersions {
        // A path alone is not a loop identity. Concurrent edits can make the
        // same read arguments the correct next action, so only arm the guards
        // when the last read still describes the live on-disk bytes. Check at
        // guard time rather than trusting preflight freshness: the file can
        // change while the model request is in flight.
        let mut versions = ReadTargetVersions::default();
        let resolver = crate::tool::ProjectPathResolver::new(&self.project_root).action("read");
        let mut paths_by_target = HashMap::new();
        for tool_call in tool_calls {
            let Some((target, path)) = file_read_target(tool_call) else {
                continue;
            };
            let resolved = match resolver.resolve_existing(&path) {
                Ok(resolved) => resolved,
                Err(_) if tool_call.name == "grep" => {
                    versions.excluded_targets.insert(target);
                    continue;
                }
                Err(_) => {
                    versions.file_targets.insert(target);
                    continue;
                }
            };
            if tool_call.name == "grep" && !resolved.canonical_path().is_file() {
                versions.excluded_targets.insert(target);
                continue;
            }
            versions.file_targets.insert(target.clone());
            paths_by_target.insert(target, resolved.canonical_path().to_path_buf());
        }
        let checks = paths_by_target
            .into_iter()
            .map(|(target, path)| async move {
                let unchanged = self.read_tracker.is_unchanged_since_read(&path).await;
                (target, unchanged)
            });
        for (target, unchanged) in futures::future::join_all(checks).await {
            if unchanged {
                versions.unchanged_targets.insert(target);
            }
        }
        versions
    }
}

pub(super) fn resolve_auto_background_verification_calls(
    tool_calls: &[ToolCall],
    history: &CheckHistory,
    enabled: bool,
    verification_active: bool,
) -> HashSet<String> {
    if !enabled || verification_active {
        return HashSet::new();
    }

    tool_calls
        .iter()
        .filter(|call| call.name == "bash")
        .filter_map(|call| {
            let serde_json::Value::Object(arguments) =
                serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?
            else {
                return None;
            };
            if arguments.contains_key("run_in_background")
                || ["escape_sandbox", "interactive", "parallel"]
                    .iter()
                    .any(|field| {
                        !matches!(
                            arguments.get(*field),
                            None | Some(serde_json::Value::Bool(false))
                        )
                    })
            {
                return None;
            }
            let command = arguments.get("command")?.as_str()?;
            let normalized = crate::tool::normalize_verification_command(command)?;
            (known_slow_verification(&normalized) || history.is_slow(command))
                .then(|| call.id.clone())
        })
        .collect()
}

pub(super) fn known_slow_verification(command: &[String]) -> bool {
    let normalized = command.iter().map(String::as_str).collect::<Vec<_>>();
    matches!(normalized.as_slice(), ["cargo", "test", ..])
        || (matches!(normalized.as_slice(), ["cargo", "clippy", ..])
            && normalized.contains(&"--all-targets"))
        || (matches!(normalized.as_slice(), ["cargo", "build", ..])
            && normalized.contains(&"--release"))
}

pub(super) fn broad_read_target(
    tool_call: &ToolCall,
    project_root: &Path,
) -> Option<(PathBuf, String)> {
    if tool_call.name != "read" {
        return None;
    }
    let arguments = serde_json::from_str::<serde_json::Value>(&tool_call.arguments).ok()?;
    let path = arguments.get("path")?.as_str()?;
    let explicit_narrow_range = arguments
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|limit| limit <= 200);
    if explicit_narrow_range {
        return None;
    }
    let resolved = crate::tool::ProjectPathResolver::new(project_root)
        .action("read")
        .resolve_existing(path)
        .ok()?;
    Some((resolved.canonical_path().to_path_buf(), path.to_string()))
}

pub(super) fn delegated_read_recovery_path(
    tool_call: &ToolCall,
    project_root: &Path,
) -> Option<PathBuf> {
    if broad_read_target(tool_call, project_root).is_some()
        || !matches!(
            tool_call.name.as_str(),
            "read" | "read_region" | "read_symbol" | "symbol_search" | "grep"
        )
    {
        return None;
    }
    let path = tool_argument_string(&tool_call.arguments, "path")?;
    let resolved = crate::tool::ProjectPathResolver::new(project_root)
        .action("read")
        .resolve_existing(&path)
        .ok()?;
    resolved
        .canonical_path()
        .is_file()
        .then(|| resolved.canonical_path().to_path_buf())
}

pub(super) fn delegated_read_reason_is_concrete(tool_call: &ToolCall) -> bool {
    let Some(reason) = tool_argument_string(&tool_call.arguments, "reason") else {
        return false;
    };
    let reason = reason.trim();
    reason.chars().count() >= 12
        && reason
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .count()
            >= 3
}

#[derive(Debug, Default)]
pub(super) struct RepeatedFailureGuard {
    pub(super) turn: usize,
    pub(super) failures: HashMap<String, FailedCallState>,
}

#[derive(Debug, Default)]
pub(super) struct FailedCallState {
    pub(super) failures: usize,
    pub(super) rejections: usize,
    pub(super) last_seen_turn: usize,
}

pub(super) type RepeatedFailureAction = GuardAction<HashMap<String, String>>;

impl RepeatedFailureGuard {
    pub(super) fn action_for(&mut self, tool_calls: &[ToolCall]) -> Option<RepeatedFailureAction> {
        self.turn = self.turn.saturating_add(1);
        self.failures.retain(|_, state| {
            self.turn.saturating_sub(state.last_seen_turn) <= FAILED_CALL_WINDOW
        });

        // A repair and its verification often belong in one model turn. Let
        // that batch run; a successful mutation clears stale failure state,
        // while a failed repair leaves the guard armed for the next turn.
        let has_new_progress_attempt = tool_calls.iter().any(|tool_call| {
            if !failed_call_progress_candidate(tool_call) {
                return false;
            }
            let signature = tool_call_failure_signature(tool_call);
            self.failures
                .get(&signature)
                .is_none_or(|state| state.failures < REPEATED_FAILED_CALL_LIMIT)
        });
        if has_new_progress_attempt {
            return None;
        }

        let mut rejected = HashMap::new();
        let mut rejected_signatures = HashSet::new();
        for tool_call in tool_calls {
            let signature = tool_call_failure_signature(tool_call);
            let Some(state) = self.failures.get_mut(&signature) else {
                continue;
            };
            if state.failures < REPEATED_FAILED_CALL_LIMIT {
                continue;
            }
            if state.rejections >= REPEATED_FAILED_CALL_REJECTION_LIMIT {
                return Some(RepeatedFailureAction::Stop(
                    repeated_failed_call_stop_message(&tool_call.name),
                ));
            }
            if rejected_signatures.insert(signature) {
                state.rejections = state.rejections.saturating_add(1);
                state.last_seen_turn = self.turn;
            }
            rejected.insert(
                tool_call.id.clone(),
                repeated_failed_call_message(&tool_call.name),
            );
        }

        (!rejected.is_empty()).then_some(RepeatedFailureAction::Reject(rejected))
    }

    pub(super) fn observe(&mut self, observations: &[ToolCallObservation], reset: bool) {
        for observation in observations {
            if observation.makes_progress {
                self.failures.clear();
            }
            match observation.status {
                crate::output::ToolExecutionStatus::Succeeded => {
                    self.failures.remove(&observation.signature);
                }
                crate::output::ToolExecutionStatus::Failed => {
                    let state = self
                        .failures
                        .entry(observation.signature.clone())
                        .or_default();
                    state.failures = state.failures.saturating_add(1);
                    state.last_seen_turn = self.turn;
                }
                crate::output::ToolExecutionStatus::Started
                | crate::output::ToolExecutionStatus::Skipped
                | crate::output::ToolExecutionStatus::Interrupted => {}
            }
        }
        if reset {
            self.reset();
        }
    }

    pub(super) fn reset(&mut self) {
        self.turn = 0;
        self.failures.clear();
    }
}

pub(super) fn resolves_plan_finding(tool_call: &ToolCall) -> bool {
    tool_call.name == "plan_findings"
        && serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
            .ok()
            .and_then(|args| {
                args.get("operation")
                    .and_then(serde_json::Value::as_str)
                    .map(|operation| operation == "resolve")
            })
            .unwrap_or(false)
}

impl ToolCallObservation {
    pub(super) fn new(tool_call: &ToolCall, status: crate::output::ToolExecutionStatus) -> Self {
        Self {
            signature: tool_call_failure_signature(tool_call),
            tool_name: tool_call.name.clone(),
            resolves_plan_finding: resolves_plan_finding(tool_call),
            mutates_plan: mutates_plan(tool_call),
            status,
            makes_progress: false,
            progress_reason: None,
            semantic_evidence: None,
            leaves_pending_work: false,
        }
    }

    pub(super) fn observe_result(
        &mut self,
        result: &ToolOutput,
        effect_policy: Option<crate::tool::ToolEffectPolicy>,
    ) {
        match result {
            ToolOutput::BackgroundTaskStarted { task_id, .. } => {
                self.mark_progress(&format!("background task {task_id} started"));
                self.leaves_pending_work = true;
                return;
            }
            ToolOutput::SubagentStarted { subtask_id, .. } => {
                self.mark_progress(&format!("subagent {subtask_id} started"));
                self.leaves_pending_work = true;
                return;
            }
            _ => {}
        }
        if !self.status.is_success() {
            return;
        }
        if let ToolOutput::Edit { diff, .. } = result {
            self.mark_progress(&format!(
                "workspace edit completed: {} file(s), primary {}",
                diff.file_count(),
                diff.path
            ));
            return;
        }
        if let Some(effect) = result.workspace_effect()
            && let Some(reason) = workspace_effect_progress_reason(effect)
        {
            self.mark_progress(&reason);
            return;
        }
        if self.tool_name == "question" {
            self.mark_progress("user decision resolved");
            return;
        }
        if self.resolves_plan_finding {
            self.mark_progress("plan finding resolved");
            return;
        }
        if self.tool_name == "memory_write" {
            self.mark_progress("memory state changed");
            return;
        }
        self.semantic_evidence =
            semantic_evidence_for_result(&self.tool_name, result, effect_policy);
    }

    pub(super) fn mark_progress(&mut self, reason: &str) {
        self.makes_progress = true;
        self.progress_reason = Some(reason.to_string());
        self.semantic_evidence = None;
    }

    pub(super) fn stalled_evidence(&self, seen_evidence: &HashSet<blake3::Hash>) -> String {
        if let Some(evidence) = &self.semantic_evidence {
            return if seen_evidence.contains(&evidence.fingerprint) {
                format!("equivalent {}", evidence.label())
            } else {
                format!("uncredited {}", evidence.label())
            };
        }
        format!("{} {} call", self.status.label(), self.tool_name)
    }
}

pub(super) fn workspace_effect_progress_reason(
    effect: &crate::tool::ToolWorkspaceEffect,
) -> Option<String> {
    match effect {
        crate::tool::ToolWorkspaceEffect::NoMutation => None,
        crate::tool::ToolWorkspaceEffect::AwaitsMerge => {
            Some("changes finished in other worktrees".to_string())
        }
        crate::tool::ToolWorkspaceEffect::ScopedMutation(paths) => Some(format!(
            "delegated workspace change observed: {}",
            summarize_progress_paths(paths)
        )),
        crate::tool::ToolWorkspaceEffect::WindowMutation(paths) => Some(format!(
            "workspace-window change observed: {}",
            summarize_progress_paths(paths)
        )),
        crate::tool::ToolWorkspaceEffect::Unscoped => {
            Some("unscoped delegated workspace change observed".to_string())
        }
    }
}

pub(super) fn summarize_progress_paths(paths: &[String]) -> String {
    const PATH_LIMIT: usize = 4;
    let mut summary = paths
        .iter()
        .take(PATH_LIMIT)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let omitted = paths.len().saturating_sub(PATH_LIMIT);
    if omitted > 0 {
        summary.push_str(&format!(" (+{omitted} more)"));
    }
    if summary.is_empty() {
        "unscoped paths".to_string()
    } else {
        summary
    }
}

impl SemanticEvidence {
    pub(super) fn label(&self) -> String {
        let digest = self
            .fingerprint
            .to_hex()
            .as_str()
            .chars()
            .take(12)
            .collect::<String>();
        format!("{} [{digest}]", self.description)
    }
}

pub(super) fn semantic_evidence_for_result(
    tool_name: &str,
    result: &ToolOutput,
    effect_policy: Option<crate::tool::ToolEffectPolicy>,
) -> Option<SemanticEvidence> {
    let evidence_capable = can_supply_evidence(tool_name, effect_policy);
    if !evidence_capable {
        return None;
    }

    let fingerprint = match result {
        ToolOutput::Read { evidence, .. } | ToolOutput::ReadDelta { evidence, .. } => {
            let observation = evidence.observation();
            let window = observation.window();
            semantic_hash(&[
                tool_name.as_bytes(),
                observation.canonical_path().to_string_lossy().as_bytes(),
                format!(
                    "{}:{:?}:{:?}",
                    window.start_line, window.end_line, window.total_lines
                )
                .as_bytes(),
                observation.visible_digest().as_bytes(),
            ])
        }
        // A reuse is explicit proof that the requested bytes were already in
        // context. Counting it would turn unchanged reads back into progress.
        ToolOutput::ReadReuse { .. } | ToolOutput::MissingPathReuse { .. } => return None,
        ToolOutput::Command {
            stdout,
            stderr,
            exit_code,
            timed_out,
            ..
        } => semantic_hash(&[
            tool_name.as_bytes(),
            normalize_command_evidence_text(stdout).as_bytes(),
            normalize_command_evidence_text(stderr).as_bytes(),
            format!("{exit_code:?}:{timed_out}").as_bytes(),
        ]),
        ToolOutput::Text(text) | ToolOutput::TextWithUsage { text, .. } => {
            semantic_text_fingerprint(tool_name, text)
        }
        ToolOutput::UntrustedContext {
            source, content, ..
        } => {
            let normalized = normalize_semantic_evidence_text(tool_name, content);
            semantic_hash(&[
                tool_name.as_bytes(),
                source.as_bytes(),
                normalized.as_bytes(),
            ])
        }
        ToolOutput::Image { description, .. } => semantic_text_fingerprint(tool_name, description),
        ToolOutput::TrustedContext { .. }
        | ToolOutput::BackgroundTaskStarted { .. }
        | ToolOutput::SubagentStarted { .. }
        | ToolOutput::WaitStarted { .. }
        | ToolOutput::Unchanged(_)
        | ToolOutput::Edit { .. } => return None,
    };
    Some(SemanticEvidence {
        fingerprint,
        description: semantic_evidence_description(tool_name),
    })
}

fn can_supply_evidence(
    tool_name: &str,
    effect_policy: Option<crate::tool::ToolEffectPolicy>,
) -> bool {
    use crate::tool::ToolEffectPolicy;

    matches!(
        effect_policy,
        Some(ToolEffectPolicy::ReadOnly | ToolEffectPolicy::Delegated)
    ) || matches!(
        tool_name,
        "bash"
            | "terminal"
            | "tasks"
            | "peers"
            | "agent"
            | "diagnostics"
            | "webfetch"
            | "websearch"
            | "recall"
    ) || tool_name.starts_with("mcp__")
}

pub(super) fn semantic_text_fingerprint(tool_name: &str, text: &str) -> blake3::Hash {
    let normalized = normalize_semantic_evidence_text(tool_name, text);
    semantic_hash(&[tool_name.as_bytes(), normalized.as_bytes()])
}

/// Hash `parts` with a length prefix on each, so adjacent parts can't
/// shift bytes between each other and collide.
fn semantic_hash(parts: &[&[u8]]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize()
}

pub(super) fn semantic_evidence_description(tool_name: &str) -> String {
    match tool_name {
        "diagnostics" => "diagnostic evidence".to_string(),
        "terminal" => "terminal state".to_string(),
        "tasks" => "background-work state".to_string(),
        "bash" => "command evidence".to_string(),
        "agent" => "delegated evidence".to_string(),
        "read" | "read_region" | "read_symbol" => "file evidence".to_string(),
        _ => format!("{tool_name} evidence"),
    }
}

pub(super) fn normalize_semantic_evidence_text(tool_name: &str, text: &str) -> String {
    if tool_name == "bash" {
        return normalize_command_evidence_text(text);
    }
    if !matches!(tool_name, "terminal" | "tasks") {
        return text.trim().to_string();
    }

    text.lines()
        .map(|line| normalize_state_observation_line(tool_name, line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

pub(super) fn normalize_command_evidence_text(text: &str) -> String {
    static ELAPSED_DURATION: std::sync::OnceLock<Result<regex::Regex, regex::Error>> =
        std::sync::OnceLock::new();
    let Ok(pattern) = ELAPSED_DURATION
        .get_or_init(|| regex::Regex::new(r"\b(?:\d+h\s+)?(?:\d+m\s+)?\d+(?:\.\d+)?(?:ms|s)\b"))
    else {
        return text.trim().to_string();
    };
    pattern.replace_all(text.trim(), "<elapsed>").into_owned()
}

pub(super) fn normalize_state_observation_line(tool_name: &str, line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.starts_with("Elapsed:") {
        return "Elapsed: <elapsed>".to_string();
    }
    if trimmed.starts_with("Output:") && trimmed.ends_with(" chars") {
        return "Output: <count> chars".to_string();
    }
    if tool_name == "tasks" && line.contains('|') {
        let mut columns = line.split('|').map(str::trim).collect::<Vec<_>>();
        match columns.len() {
            // Background Bash task table: duration and byte count are
            // volatile; version/state/output content carry semantic changes.
            7 => {
                columns[3] = "<elapsed>";
                columns[5] = "<count>";
            }
            // Interactive terminal table: raw byte count can change on a
            // redraw while semantic version and normalized screen do not.
            6 => columns[4] = "<count>",
            _ => {}
        }
        return columns.join(" | ");
    }
    if tool_name == "tasks"
        && let Some(start) = line.find("(elapsed ")
        && let Some(relative_end) = line[start..].find(')')
    {
        let end = start.saturating_add(relative_end).saturating_add(1);
        return format!("{}(elapsed <elapsed>){}", &line[..start], &line[end..]);
    }
    line.trim_end().to_string()
}

pub(super) fn approval_fingerprint(call: &ToolCall) -> blake3::Hash {
    blake3::hash(tool_call_failure_signature(call).as_bytes())
}

pub(super) fn tool_call_failure_signature(tool_call: &ToolCall) -> String {
    format!(
        "{}:{}",
        tool_call.name,
        normalized_tool_arguments_for_signature(&tool_call.arguments)
    )
}

pub(super) fn failed_call_progress_candidate(tool_call: &ToolCall) -> bool {
    failed_call_progress_tool_name(&tool_call.name)
        || (tool_call.name == "bash" && bash_file_read_target(tool_call).is_none())
}

pub(super) fn failed_call_progress_tool_name(name: &str) -> bool {
    is_mutation_tool(name) || name == "agent" || name.starts_with("plan_") || name == "question"
}

pub(super) fn repeated_failed_call_message(name: &str) -> String {
    format!(
        "Error: identical `{name}` tool call already failed {REPEATED_FAILED_CALL_LIMIT} times. The prior error is still in context. Do not submit the same call again; change its arguments or approach, repair the cause, ask a focused question if blocked, or finish with the limitation."
    )
}

pub(super) fn repeated_failed_call_stop_message(name: &str) -> String {
    format!(
        "Agent stopped after an identical `{name}` tool-call failure loop: the model repeated the same call after Bonsai returned a bounded-retry rejection."
    )
}

#[derive(Default)]
pub(super) struct RepeatedInspectionGuard {
    pub(super) last_signature: Option<String>,
    pub(super) turns: usize,
    pub(super) rejected_signature: Option<String>,
    pub(super) rejections_by_signature: HashMap<String, usize>,
    /// Recent inspection-only turn signatures (oldest first), capped at
    /// [`INSPECTION_WINDOW`]. Lets an alternating loop trip the counter, not
    /// only byte-identical consecutive repeats.
    pub(super) recent: std::collections::VecDeque<String>,
}

/// Outcome of a read-storm check for one turn. Carries the *set* of stormed
/// targets rather than a single pre-rendered message so the rejection can be
/// matched per tool call: a batch that pairs an over-read file with a fresh one
/// blocks only the over-read target and names *that* file, instead of painting
/// the innocent sibling with the wrong file's storm message.
pub(super) type ReadStormAction = GuardAction<HashSet<String>>;

#[derive(Default)]
pub(super) struct ReadStormGuard {
    pub(super) turns_by_target: HashMap<String, usize>,
    pub(super) retry_after_rejection: HashSet<String>,
    pub(super) rejections_by_target: HashMap<String, usize>,
}

#[derive(Debug, Default)]
pub(super) struct ReadTargetVersions {
    pub(super) file_targets: HashSet<String>,
    pub(super) unchanged_targets: HashSet<String>,
    pub(super) excluded_targets: HashSet<String>,
}

impl ReadTargetVersions {
    pub(super) fn has_changed_or_untracked_file(&self) -> bool {
        self.file_targets
            .iter()
            .any(|target| !self.unchanged_targets.contains(target))
    }

    #[cfg(test)]
    pub(super) fn assume_unchanged(tool_calls: &[ToolCall]) -> Self {
        let file_targets = tool_calls
            .iter()
            .filter_map(file_read_target)
            .map(|(target, _)| target)
            .collect::<HashSet<_>>();
        Self {
            unchanged_targets: file_targets.clone(),
            file_targets,
            excluded_targets: HashSet::new(),
        }
    }
}

impl ReadStormGuard {
    #[cfg(test)]
    pub(super) fn action_for(&mut self, tool_calls: &[ToolCall]) -> Option<ReadStormAction> {
        let versions = ReadTargetVersions::assume_unchanged(tool_calls);
        self.action_for_with_versions(tool_calls, &versions)
    }

    pub(super) fn action_for_with_versions(
        &mut self,
        tool_calls: &[ToolCall],
        versions: &ReadTargetVersions,
    ) -> Option<ReadStormAction> {
        if tool_calls
            .iter()
            .any(|tool_call| is_mutation_tool(&tool_call.name))
        {
            self.turns_by_target.clear();
            self.retry_after_rejection.clear();
            self.rejections_by_target.clear();
            return None;
        }

        let targets = read_storm_targets(tool_calls)
            .difference(&versions.excluded_targets)
            .cloned()
            .collect::<HashSet<_>>();
        self.decay_targets_not_seen(&targets);
        if targets.is_empty() {
            return None;
        }

        // Count every read target this turn, then collect the ones that crossed
        // the limit. Rejecting each over-limit target on its own (not just the
        // single worst) keeps innocent sibling reads in the same batch flowing
        // and lets every rejection name its own file.
        let mut over_limit: Vec<(String, usize)> = Vec::new();
        for target in targets {
            if versions.file_targets.contains(&target)
                && !versions.unchanged_targets.contains(&target)
            {
                self.turns_by_target.insert(target.clone(), 1);
                self.retry_after_rejection.remove(&target);
                self.rejections_by_target.remove(&target);
                continue;
            }
            // A rejection is a circuit breaker, not a terminal state. If the
            // model explicitly retries the target once after seeing the
            // corrective result, admit that call and restart its budget. This
            // preserves an escape hatch for a genuinely necessary missing
            // range or search while still bounding uninterrupted read storms.
            if self.retry_after_rejection.remove(&target) {
                tracing::info!(
                    target: "bonsai::guard",
                    guard = "read_storm",
                    action = "recover",
                    recovery_action = "explicit_retry",
                    read_target = %target,
                    "guard admitted read-storm recovery",
                );
                self.turns_by_target.insert(target, 1);
                continue;
            }
            let turns = self
                .turns_by_target
                .entry(target.clone())
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(1);
            if *turns > READ_STORM_TARGET_TURN_LIMIT {
                over_limit.push((target, *turns));
            }
        }
        if over_limit.is_empty() {
            return None;
        }

        self.reject_storm_targets(over_limit)
    }

    fn reject_storm_targets(
        &mut self,
        over_limit: Vec<(String, usize)>,
    ) -> Option<ReadStormAction> {
        let mut stormed = HashSet::new();
        let mut stop_target = None;
        for (target, _) in over_limit {
            let rejections = self
                .rejections_by_target
                .entry(target.clone())
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(1);
            if *rejections > READ_GUARD_RECOVERY_LIMIT {
                stop_target.get_or_insert_with(|| target.clone());
            }
            // A rejected call returned no file evidence, so keep it at the
            // admission limit and arm one explicit retry. A turn spent
            // following the redirect decays the target normally.
            self.turns_by_target
                .insert(target.clone(), READ_STORM_TARGET_TURN_LIMIT);
            self.retry_after_rejection.insert(target.clone());
            stormed.insert(target);
        }
        if let Some(target) = stop_target {
            return Some(ReadStormAction::Stop(read_storm_stop_message(&target)));
        }
        Some(ReadStormAction::Reject(stormed))
    }

    pub(super) fn decay_targets_not_seen(&mut self, targets: &HashSet<String>) {
        let stale = self
            .turns_by_target
            .keys()
            .filter(|target| !targets.contains(*target))
            .cloned()
            .collect::<Vec<_>>();
        for target in stale {
            // A different inspection is compliance with the rejection's
            // redirect, so a later return to this target starts a new strike
            // instead of consuming the explicit-retry escape hatch.
            self.retry_after_rejection.remove(&target);
            self.rejections_by_target.remove(&target);
            if let Some(count) = self.turns_by_target.get_mut(&target) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.turns_by_target.remove(&target);
                }
            }
        }
    }

    pub(super) fn reset(&mut self) {
        self.turns_by_target.clear();
        self.retry_after_rejection.clear();
        self.rejections_by_target.clear();
    }
}

pub(super) fn read_storm_targets(tool_calls: &[ToolCall]) -> HashSet<String> {
    tool_calls
        .iter()
        .filter_map(read_storm_target)
        .collect::<HashSet<_>>()
}

pub(super) fn read_storm_target(tool_call: &ToolCall) -> Option<String> {
    match tool_call.name.as_str() {
        name if structured_file_read_tool(name) => {
            tool_argument_string(&tool_call.arguments, "path")
                .map(|path| format!("read {}", normalize_inspection_path(&path)))
        }
        "grep" => tool_argument_string(&tool_call.arguments, "path")
            .map(|path| format!("read {}", normalize_inspection_path(&path))),
        "bash" => bash_file_read_target(tool_call),
        "git" => {
            let op = tool_argument_string(&tool_call.arguments, "op")?;
            if op != "diff" && op != "show" {
                return None;
            }
            tool_argument_string(&tool_call.arguments, "path")
                .map(|path| format!("git {op} {}", normalize_inspection_path(&path)))
        }
        _ => None,
    }
}

pub(super) fn file_read_target(tool_call: &ToolCall) -> Option<(String, String)> {
    if structured_file_read_tool(&tool_call.name) || tool_call.name == "grep" {
        let path = tool_argument_string(&tool_call.arguments, "path")?;
        return Some((format!("read {}", normalize_inspection_path(&path)), path));
    }
    let path = bash_file_read_path(tool_call)?;
    Some((format!("read {}", normalize_inspection_path(&path)), path))
}

pub(super) fn structured_file_read_tool(name: &str) -> bool {
    matches!(name, "read" | "read_region" | "read_symbol")
}

pub(super) fn bash_file_read_target(tool_call: &ToolCall) -> Option<String> {
    bash_file_read_path(tool_call).map(|path| format!("read {}", normalize_inspection_path(&path)))
}

pub(super) fn bash_file_read_path(tool_call: &ToolCall) -> Option<String> {
    if tool_call.name != "bash" {
        return None;
    }
    let command = tool_argument_string(&tool_call.arguments, "command")?;
    crate::tool::single_read_path(&command, "")
}

pub(super) fn file_read_inspection_call(tool_call: &ToolCall) -> bool {
    structured_file_read_tool(&tool_call.name) || bash_file_read_target(tool_call).is_some()
}

pub(super) fn normalize_inspection_path(path: &str) -> String {
    let trimmed = path.trim();
    trimmed.strip_prefix("./").unwrap_or(trimmed).to_string()
}

impl RepeatedInspectionGuard {
    #[cfg(test)]
    pub(super) fn action_for(
        &mut self,
        tool_calls: &[ToolCall],
    ) -> Option<RepeatedInspectionAction> {
        let versions = ReadTargetVersions::assume_unchanged(tool_calls);
        self.action_for_with_versions(tool_calls, &versions)
    }

    pub(super) fn action_for_with_versions(
        &mut self,
        tool_calls: &[ToolCall],
        versions: &ReadTargetVersions,
    ) -> Option<RepeatedInspectionAction> {
        if versions.has_changed_or_untracked_file() {
            self.reset();
            return None;
        }
        let Some(signature) = repeated_inspection_signature(tool_calls) else {
            self.reset();
            return None;
        };
        let turn_limit = repeated_inspection_turn_limit(tool_calls);

        // Like the per-path storm guard, one explicit retry of the exact
        // rejected inspection starts a fresh budget. Crossing the same
        // unchanged boundary again proves non-progress and stops with a typed
        // blocker instead of spending the rest of an autonomous run on reads.
        if self.rejected_signature.as_deref() == Some(signature.as_str()) {
            tracing::info!(
                target: "bonsai::guard",
                guard = "repeated_inspection",
                action = "recover",
                recovery_action = "explicit_retry",
                "guard admitted repeated-inspection recovery",
            );
            self.rejected_signature = None;
            self.last_signature = Some(signature.clone());
            self.turns = 1;
            self.recent.clear();
            self.record_recent(signature);
            return None;
        }
        self.rejected_signature = None;

        // A "repeat" is either the same batch as last turn, or a batch the model
        // cycled back to within the recent window — so read↔git alternation
        // counts, not only byte-identical consecutive turns. A
        // genuinely new inspection (exploring a fresh file) resets the counter,
        // so legitimate research never trips.
        let is_repeat = self.last_signature.as_deref() == Some(signature.as_str())
            || self.recent.iter().any(|prev| prev == &signature);
        if is_repeat {
            self.turns = self.turns.saturating_add(1);
        } else {
            self.turns = 1;
            self.rejections_by_signature.clear();
        }
        self.last_signature = Some(signature.clone());
        self.record_recent(signature.clone());

        if self.turns > turn_limit {
            return Some(self.reject_or_stop(
                signature,
                repeated_inspection_loop_message(turn_limit),
                repeated_inspection_stop_message(turn_limit),
            ));
        }
        None
    }

    pub(super) fn reject_or_stop(
        &mut self,
        signature: String,
        rejection_message: String,
        stop_message: String,
    ) -> RepeatedInspectionAction {
        let rejections = self
            .rejections_by_signature
            .entry(signature.clone())
            .or_default();
        if *rejections >= READ_GUARD_RECOVERY_LIMIT {
            return RepeatedInspectionAction::Stop(stop_message);
        }
        *rejections = rejections.saturating_add(1);
        self.rejected_signature = Some(signature);
        RepeatedInspectionAction::Reject(rejection_message)
    }

    pub(super) fn reset(&mut self) {
        self.last_signature = None;
        self.turns = 0;
        self.rejected_signature = None;
        self.rejections_by_signature.clear();
        self.recent.clear();
    }

    pub(super) fn record_recent(&mut self, signature: String) {
        if self.recent.len() >= INSPECTION_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(signature);
    }
}

pub(super) type RepeatedInspectionAction = GuardAction<String>;

/// Tools cheap and side-effect-free enough that several of them should ride
/// one turn: the read-only inspectors plus `todowrite` (one observed run spent
/// whole turns on todo updates, four of them no-ops).
pub(super) fn batchable_single_call_tool(name: &str) -> bool {
    structured_file_read_tool(name) || repeated_inspection_tool(name) || name == "todowrite"
}

/// Only explicit model declarations classify singleton intent. Missing declarations
/// stay unknown instead of being mislabeled as avoidable independent work.
pub(super) fn inspection_declaration(content: &str) -> (InspectionBatchClass, Option<String>) {
    for line in content.lines() {
        for (prefix, classification) in [
            ("Inspection dependency:", InspectionBatchClass::Dependent),
            (
                "Inspection independent:",
                InspectionBatchClass::IndependentSerial,
            ),
        ] {
            if let Some(reason) = line.trim().strip_prefix(prefix) {
                let reason: String = reason.trim().chars().take(512).collect();
                if !reason.is_empty() {
                    return (classification, Some(reason));
                }
            }
        }
    }
    (InspectionBatchClass::Unexplained, None)
}

/// How many consecutive blank turns (no tool calls, no answer text) are
/// re-prompted before the run fails loudly. A blank turn usually means the
/// model spent its entire output on private reasoning and the stream ended
/// before any action (GLM-5.2 died this way: 70k-token
/// thinking marathons, then an empty turn silently treated as success).
/// We re-prompt such a turn ("You did not use a tool…"), capped by a mistake
/// counter, rather than ending it silently as success — ending silently is
/// exactly the failure mode this guards against.
pub(super) const EMPTY_RESPONSE_NUDGE_LIMIT: usize = 2;

pub(super) fn empty_response_nudge_message() -> String {
    "Your previous turn produced no tool calls and no answer text. If you were \
     reasoning, that output was cut off before any action was taken — very long private \
     reasoning can exceed the output limit and is then lost. Do not re-derive the plan in \
     reasoning. Take the next concrete step NOW with tool calls (edit/write/bash/todowrite), \
     keeping private reasoning to a few sentences; verify by running commands, not by proving \
     correctness in your head. If the task is already complete, reply with a short final \
     summary instead. (Automated message — do not respond to it conversationally.)"
        .to_string()
}

/// Semantic circuit breaker for the parent coding lane.
///
/// Durable effects clear the whole evidence epoch. Evidence-only calls reset
/// the stalled-turn streak only when their normalized result fingerprint is
/// new; fingerprints remain remembered across that reset, which makes
/// unchanged reads, equivalent terminal frames, repeated status polls, and
/// syntactically varied commands converge on the same terminal bound.
#[derive(Debug, Default)]
pub(super) struct ImplementationStallGuard {
    pub(super) turns_without_progress: usize,
    pub(super) seen_evidence: HashSet<blake3::Hash>,
    pub(super) evidence_order: VecDeque<blake3::Hash>,
    pub(super) turn_history: Vec<u64>,
    pub(super) recent_stall_evidence: VecDeque<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImplementationStallPhase {
    Nudge,
    Recovery,
    Stop,
}

impl ImplementationStallPhase {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Nudge => "nudge",
            Self::Recovery => "recovery",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug)]
pub(super) struct ImplementationStallTransition {
    pub(super) phase: ImplementationStallPhase,
    pub(super) note: String,
    pub(super) evidence: String,
}

#[derive(Debug, Default)]
pub(super) struct ImplementationStallDecision {
    pub(super) made_progress: bool,
    pub(super) progress_reason: Option<String>,
    pub(super) transition: Option<ImplementationStallTransition>,
}

impl ImplementationStallGuard {
    pub(super) fn observe_turn(
        &mut self,
        observations: &[ToolCallObservation],
    ) -> ImplementationStallDecision {
        let durable_reasons = observations
            .iter()
            .filter(|observation| observation.makes_progress)
            .filter_map(|observation| observation.progress_reason.as_deref())
            .collect::<BTreeSet<_>>();
        if !durable_reasons.is_empty() {
            let reason = durable_reasons.into_iter().collect::<Vec<_>>().join(", ");
            let reason = format_progress_transition_reason(
                &reason,
                self.turns_without_progress,
                "durable progress",
            );
            self.reset();
            return ImplementationStallDecision {
                made_progress: true,
                progress_reason: Some(reason),
                transition: None,
            };
        }

        let novel_evidence = self.admit_novel_evidence(observations);
        if !novel_evidence.is_empty() {
            let reason = format_progress_transition_reason(
                &format!(
                    "new {}",
                    novel_evidence.into_iter().collect::<Vec<_>>().join(", ")
                ),
                self.turns_without_progress,
                "semantic evidence",
            );
            self.turns_without_progress = 0;
            self.recent_stall_evidence.clear();
            return ImplementationStallDecision {
                made_progress: true,
                progress_reason: Some(reason),
                transition: None,
            };
        }

        self.record_stalled_turn(observations)
    }

    /// Remember the turn's evidence fingerprints that were not seen before
    /// (evicting the oldest past the limit) and return their labels. A turn
    /// whose whole evidence set repeats an earlier turn admits nothing.
    fn admit_novel_evidence(&mut self, observations: &[ToolCallObservation]) -> BTreeSet<String> {
        let mut novel_evidence = BTreeSet::new();
        if self.remember_evidence_turn(observations) {
            return novel_evidence;
        }
        for evidence in observations
            .iter()
            .filter_map(|observation| observation.semantic_evidence.as_ref())
        {
            if self.seen_evidence.contains(&evidence.fingerprint) {
                continue;
            }
            if self.seen_evidence.len() >= IMPLEMENTATION_STALL_EVIDENCE_LIMIT
                && let Some(oldest) = self.evidence_order.pop_front()
            {
                self.seen_evidence.remove(&oldest);
            }
            self.seen_evidence.insert(evidence.fingerprint);
            self.evidence_order.push_back(evidence.fingerprint);
            novel_evidence.insert(evidence.label());
        }
        novel_evidence
    }

    /// Count a turn without progress, remember what it saw, and return the
    /// nudge/recovery/stop transition when the count reaches a threshold.
    fn record_stalled_turn(
        &mut self,
        observations: &[ToolCallObservation],
    ) -> ImplementationStallDecision {
        self.turns_without_progress = self.turns_without_progress.saturating_add(1);
        let turn_evidence = observations
            .iter()
            .map(|observation| observation.stalled_evidence(&self.seen_evidence))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        let turn_evidence = if turn_evidence.is_empty() {
            "no completed tool observation".to_string()
        } else {
            turn_evidence
        };
        if self.recent_stall_evidence.back() != Some(&turn_evidence) {
            self.recent_stall_evidence.push_back(turn_evidence);
            while self.recent_stall_evidence.len() > IMPLEMENTATION_STALL_EVIDENCE_HISTORY {
                self.recent_stall_evidence.pop_front();
            }
        }
        let evidence = self.evidence_summary();
        let phase = match self.turns_without_progress {
            IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS => Some(ImplementationStallPhase::Nudge),
            IMPLEMENTATION_STALL_RECOVERY_TURNS => Some(ImplementationStallPhase::Recovery),
            IMPLEMENTATION_STALL_TERMINAL_TURNS => Some(ImplementationStallPhase::Stop),
            _ => None,
        };
        let transition = phase.map(|phase| ImplementationStallTransition {
            phase,
            note: implementation_stall_transition_message(
                phase,
                self.turns_without_progress,
                &evidence,
            ),
            evidence,
        });
        ImplementationStallDecision {
            made_progress: false,
            progress_reason: None,
            transition,
        }
    }

    /// Remember the unordered evidence set in a fixed-size Bloom filter.
    /// False positives conservatively deny progress, but there are no false
    /// negatives for repeated turns before reset. Four probes over 262144 bits
    /// avoid the old deterministic 128-result cliff without unbounded storage.
    pub(super) fn remember_evidence_turn(&mut self, observations: &[ToolCallObservation]) -> bool {
        let fingerprints = observations
            .iter()
            .filter_map(|observation| observation.semantic_evidence.as_ref())
            .map(|evidence| *evidence.fingerprint.as_bytes())
            .collect::<BTreeSet<_>>();
        if fingerprints.is_empty() {
            return false;
        }
        let mut hasher = blake3::Hasher::new();
        for fingerprint in fingerprints {
            hasher.update(&fingerprint);
        }
        let hash = hasher.finalize();
        self.turn_history
            .resize(IMPLEMENTATION_STALL_TURN_HISTORY_WORDS, 0);
        let mut repeated = true;
        for chunk in hash.as_bytes().as_chunks::<8>().0 {
            let position = chunk.iter().fold(0_usize, |value, byte| {
                (value * 256 + usize::from(*byte)) % (IMPLEMENTATION_STALL_TURN_HISTORY_WORDS * 64)
            });
            let word = &mut self.turn_history[position / 64];
            let mask = 1_u64 << (position % 64);
            repeated &= *word & mask != 0;
            *word |= mask;
        }
        repeated
    }

    pub(super) fn reset(&mut self) {
        self.turns_without_progress = 0;
        self.seen_evidence.clear();
        self.evidence_order.clear();
        self.turn_history.clear();
        self.recent_stall_evidence.clear();
    }

    pub(super) fn evidence_summary(&self) -> String {
        if self.recent_stall_evidence.is_empty() {
            return "no completed tool observation".to_string();
        }
        self.recent_stall_evidence
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")
    }
}

pub(super) fn format_progress_transition_reason(
    reason: &str,
    stalled_turns: usize,
    kind: &str,
) -> String {
    if stalled_turns == 0 {
        reason.to_string()
    } else {
        format!("{reason}; reset {stalled_turns} stalled tool turns with {kind}")
    }
}

pub(super) fn implementation_stall_transition_message(
    phase: ImplementationStallPhase,
    turns: usize,
    evidence: &str,
) -> String {
    match phase {
        ImplementationStallPhase::Nudge => format!(
            "Implementation-stall guard: {turns} consecutive tool turns produced no durable \
             semantic progress. Recent evidence: {evidence}. Stop repeating equivalent reads, \
             polls, terminal frames, rejected calls, or no-op commands. Use the evidence already \
             gathered to make the smallest safe edit or resolve one concrete blocker. \
             (Automated message — do not respond to it conversationally.)"
        ),
        ImplementationStallPhase::Recovery => format!(
            "Implementation-stall recovery: {turns} stalled turns have now exhausted the ordinary \
             nudge. Recent evidence: {evidence}. This is the single bounded recovery window: \
             summarize the decisive evidence briefly, then perform one concrete pending action. \
             If that action cannot be performed, finish with the exact blocker and resumable next \
             step. Do not start another survey or status-poll loop. (Automated message — do not \
             respond to it conversationally.)"
        ),
        ImplementationStallPhase::Stop => format!(
            "Implementation-stall terminal: Bonsai stopped this run after {turns} consecutive \
             stalled tool turns, including the bounded recovery window. Recent evidence: \
             {evidence}. No durable workspace change, novel evidence, resolved todo/finding, or \
             background-work transition was observed. Partial workspace and conversation state \
             are preserved and can be resumed with new steering."
        ),
    }
}

pub(super) fn repeated_inspection_signature(tool_calls: &[ToolCall]) -> Option<String> {
    if tool_calls.is_empty()
        || tool_calls
            .iter()
            .any(|tool_call| !repeated_inspection_call(tool_call))
    {
        return None;
    }

    let mut parts = tool_calls
        .iter()
        .map(|tool_call| {
            format!(
                "{}:{}",
                tool_call.name,
                normalized_tool_arguments_for_signature(&tool_call.arguments)
            )
        })
        .collect::<Vec<_>>();
    parts.sort();
    Some(parts.join("\n"))
}

pub(super) fn repeated_inspection_turn_limit(tool_calls: &[ToolCall]) -> usize {
    if tool_calls.iter().all(file_read_inspection_call) {
        STRUCTURED_READ_REPEAT_TURN_LIMIT
    } else {
        REPEATED_INSPECTION_TURN_LIMIT
    }
}

pub(super) fn normalized_tool_arguments_for_signature(arguments: &str) -> String {
    let normalized = normalize_tool_call_arguments_json(arguments);
    serde_json::from_str::<serde_json::Value>(&normalized)
        .ok()
        .and_then(|value| serde_json::to_string(&value).ok())
        .unwrap_or(normalized)
}

pub(super) fn repeated_inspection_call(tool_call: &ToolCall) -> bool {
    repeated_inspection_tool(&tool_call.name) || bash_file_read_target(tool_call).is_some()
}

pub(super) fn repeated_inspection_tool(name: &str) -> bool {
    structured_file_read_tool(name)
        || matches!(
            name,
            "project_info"
                | "glob"
                | "grep"
                | "symbol_search"
                | "git"
                | "diagnostics"
                | "websearch"
        )
}

pub(super) fn repeated_inspection_loop_message(turn_limit: usize) -> String {
    format!(
        "Error: repeated inspection loop detected after {turn_limit} identical read-only tool-call turns. The previous results already reported the current state. Stop re-running the same project_info/read/grep/git checks; take a concrete next step now, ask a focused question if blocked, or provide the final answer with assumptions. One explicit retry is allowed if evidence is genuinely missing; it restarts this inspection budget instead of terminating the run."
    )
}

pub(super) fn repeated_inspection_stop_message(turn_limit: usize) -> String {
    format!(
        "Agent stopped after a repeated inspection loop: one recovery budget was admitted after the first rejection, but the model requested the same unchanged read-only batch more than {turn_limit} additional times without making progress."
    )
}

pub(super) fn read_storm_loop_message(target: &str) -> String {
    format!(
        "Error: repeated read storm detected for {target} after {READ_STORM_TARGET_TURN_LIMIT} prior turns. The current evidence for this target is already in the conversation or restorable through /ctx. Do not immediately request another range from the same file. For a large source file, navigate symbol-first: use `symbol_search` with the file path and a type/function name, then `read_symbol` for that definition; use `grep` once when you need call sites rather than the definition. Example: `symbol_search {{\"path\":\"src/tui/run/event_loop.rs\",\"query\":\"RuntimeEventDrainDeps\"}}`, then `read_symbol {{\"path\":\"src/tui/run/event_loop.rs\",\"query\":\"RuntimeEventDrainDeps\"}}`. Otherwise use the existing evidence, inspect a different target, make a concrete change, ask a focused question if blocked, or provide the final answer. One explicit retry is allowed if missing evidence is essential; it restarts this target's budget instead of terminating the run."
    )
}

pub(super) fn read_storm_stop_message(target: &str) -> String {
    format!(
        "Agent stopped after a repeated read storm for {target}: one recovery budget was admitted after the first rejection, but the model crossed the unchanged-target boundary again without redirecting or making progress."
    )
}
