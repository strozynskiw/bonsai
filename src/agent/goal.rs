use super::*;
use crate::goal::GoalState;
use async_openai::types::chat::ChatCompletionRequestSystemMessageContent;

const RETIRED: &str = "Harness note: The earlier session goal is no longer active. Treat earlier goal directives as history and follow the current user request.";

const GOAL_DELEGATION: &str = "\n\nHonor requests to work solo. Keep small, serial, overlapping \
    or tightly coupled work local. For substantial independent scopes, use one foreground `agent` call \
    with `tasks` only if the time saved justifies extra tokens and review within session limits. \
    Give each task a unique id, an enabled Subagents name and a focused prompt. Use `after` for dependencies. \
    Prefer read-only helpers and make changes here. Reserve the `batch` writer for user-approved plans. \
    Use authorized custom writers only with disjoint `paths` in isolated worktrees when separate delivery \
    is acceptable. Leave merges for user review. Inspect results before retrying and verify the whole outcome. \
    A refusal, pending merge or failed combined check leaves the goal unfinished.";

fn activation(id: &str, objective: &str, timeout: u64) -> String {
    format!(
        "Harness note: Active session goal ({id}):\n{objective}\n\n\
             Keep this full objective through compaction. New user messages are steering, \
             clarification, or status requests unless /goal explicitly replaces the objective. \
             Continue actionable work within the existing run and session limits; inspect current \
             files, todo state, and verification evidence before repeating work. A progress report \
             is not completion. Finish only when the entire objective and required checks are \
             satisfied. When satisfied, call goal_complete alone with evidence before the final \
             answer. A progress response is not a completion claim. Otherwise continue work or \
             report the remaining blocker or exhausted limit. Ask questions \
             with the question tool, put the recommended option first, and continue independent \
             work when possible. Goal questions default to that recommendation after {timeout} seconds. \
             A timeout never grants a permission or sandbox approval.",
    )
}

fn named_goal(message: &ChatCompletionRequestMessage) -> Option<&str> {
    if let ChatCompletionRequestMessage::User(user) = message
        && user.name.as_deref() == MessageProvenance::Goal.wire_name()
        && let ChatCompletionRequestUserMessageContent::Text(text) = &user.content
    {
        return Some(text);
    }
    None
}

fn recovery_note(message: &ChatCompletionRequestMessage) -> bool {
    matches!(message, ChatCompletionRequestMessage::System(system)
        if system.name.as_deref() == MessageProvenance::Harness.wire_name()
        && matches!(&system.content, ChatCompletionRequestSystemMessageContent::Text(text)
            if text.starts_with("Harness note: The active goal is not complete (")))
}

pub(super) fn generated(message: &ChatCompletionRequestMessage) -> bool {
    named_goal(message).is_some() || recovery_note(message)
}

// Pre-provenance saves used unnamed user messages. Even an exact match
// could be a paste. Never remove the text or let it satisfy a live lease.
pub(super) fn legacy_note(message: &ChatCompletionRequestMessage) -> bool {
    let ChatCompletionRequestMessage::User(user) = message else {
        return false;
    };
    if user.name.is_none()
        && let ChatCompletionRequestUserMessageContent::Text(text) = &user.content
        && let Some(rest) = text.strip_prefix("Harness note: Active session goal (")
        && let Some((id, body)) = rest.split_once("):\n")
        && let Ok(uuid) = uuid::Uuid::parse_str(id)
        && uuid.get_version_num() == 7
        && let Some((objective, _)) =
            body.rsplit_once("\n\nKeep this full objective through compaction.")
    {
        return !objective.is_empty() && *text == activation(id, objective, 60);
    }
    false
}

#[derive(Debug)]
pub(super) enum GoalContext {
    Inactive,
    Active(usize),
    Clarified(usize),
    Missing(String),
}

impl GoalContext {
    pub(super) fn supersedes(&self, index: usize, message: &ChatCompletionRequestMessage) -> bool {
        if named_goal(message).is_some() {
            return !matches!(self, Self::Active(i) | Self::Clarified(i) if *i == index);
        }
        recovery_note(message) && !matches!(self, Self::Active(i) if *i < index)
    }
}

impl Agent {
    fn can_offer_goal_delegation(&self) -> bool {
        if self.execution_lane.kind != ExecutionLaneKind::Parent
            || self.active_persona.builtin() != Some(AgentMode::Coding)
            || self
                .active_run_tool_schema
                .as_ref()
                .is_some_and(|schema| !schema.names().iter().any(|name| name == "agent"))
            || self
                .project_context
                .as_ref()
                .is_some_and(|context| context.agents_index.is_empty())
            || !self
                .tool_registry_for_current_task()
                .get("agent")
                .is_some_and(|tool| {
                    tool.effect_policy() == crate::tool::ToolEffectPolicy::Delegated
                })
        {
            return false;
        }

        // Even the shortest path needs delegation, a standalone completion claim and an answer.
        let budget = self.remaining_child_budget();
        let second = budget.share(1, 2);
        (self.budget.unlimited_turns || self.budget.max_iterations >= 3)
            && self
                .budget
                .max_session_turns
                .is_none_or(|limit| limit.saturating_sub(self.usage.session_turn_count()) >= 3)
            && budget.width.is_some_and(|width| width >= 2)
            && second.billed_tokens != Some(0)
            && second.cost_micros != Some(0)
    }

    // Look up the latest applicable row once per projection. Never rewrite a
    // stored message or treat a named goal as a new human request.
    pub(super) fn goal_context(&self, messages: &[ChatCompletionRequestMessage]) -> GoalContext {
        let active = self
            .goal_run_lease
            .as_ref()
            .filter(|lease| !lease.is_invalidated())
            .map(|lease| {
                let goal = &lease.record;
                let mut note = activation(&goal.id, &goal.objective, goal.question_timeout_seconds);
                if self.can_offer_goal_delegation() {
                    note.push_str(GOAL_DELEGATION);
                }
                note
            });
        for (index, message) in messages.iter().enumerate().rev() {
            if let Some(text) = named_goal(message) {
                if active.as_deref() == Some(text) {
                    return GoalContext::Active(index);
                }
                if active.is_none() && text == RETIRED {
                    return GoalContext::Clarified(index);
                }
            } else if legacy_note(message) {
                // A later old-style message needs current direction after it.
                return GoalContext::Missing(active.unwrap_or_else(|| RETIRED.into()));
            }
        }
        active.map_or(GoalContext::Inactive, GoalContext::Missing)
    }

    pub(super) fn ensure_goal_context(&mut self) {
        let text = match self.goal_context(&self.messages) {
            GoalContext::Inactive => return,
            GoalContext::Missing(text) => text,
            GoalContext::Active(index) | GoalContext::Clarified(index) => {
                let message = &self.messages[index];
                if !self.message_has_control(index, message, |state| {
                    state.drop_next_turn || state.stubbed
                }) {
                    return;
                }
                message_content_string(message)
            }
        };
        self.push_message(provenance_message(MessageProvenance::Goal, &text));
    }

    pub(super) async fn refresh_goal_context(&mut self) -> Result<bool> {
        if let Some(lease) = self.goal_run_lease.as_ref() {
            let Some(goal) = self.goal.snapshot_for_run(lease).await else {
                return Ok(false);
            };
            if let Some(interaction) = &self.interaction {
                interaction.set_goal_question_timeout(Some(goal.question_timeout_seconds));
            }
        }
        self.ensure_goal_context();
        Ok(true)
    }

    pub(crate) async fn finish_goal_run(
        &self,
        lease: &crate::goal::GoalRunLease,
        result: &Result<AgentRunResult>,
    ) -> Result<()> {
        let (state, reason) = match result {
            Ok(AgentRunResult::Completed(_)) => (GoalState::Complete, None),
            Ok(AgentRunResult::Interrupted(_)) => (
                GoalState::Paused,
                Some(crate::goal::FOREGROUND_INTERRUPTED.to_string()),
            ),
            Ok(AgentRunResult::Incomplete { failure, .. }) => {
                if failure.outcome == crate::agent::CompletionFailureOutcome::Failed
                    && crate::agent::only_goal_continuation_gaps(&failure.gaps)
                {
                    (GoalState::Paused, Some(crate::goal::GOAL_STAGNATED.into()))
                } else {
                    (GoalState::Blocked, Some(format!("{failure:?}")))
                }
            }
            Ok(AgentRunResult::Waiting(_)) => (
                GoalState::Active,
                Some("Waiting for an external dependency.".to_string()),
            ),
            Err(error) => {
                let state = match error.downcast_ref::<crate::run_budget::RunBudgetExhaustion>() {
                    Some(
                        crate::run_budget::RunBudgetExhaustion::ProviderRateLimit { .. }
                        | crate::run_budget::RunBudgetExhaustion::ProviderQuota,
                    ) => GoalState::UsageLimited,
                    Some(_) => GoalState::BudgetLimited,
                    None => GoalState::Blocked,
                };
                (state, Some(format!("{error:#}")))
            }
        };
        self.goal
            .transition_for_run(lease, state, reason.as_deref())
            .await
    }
}
