use super::*;
use crate::goal::{GoalCommand, GoalService, GoalState};
use crate::tui::event::{CoreAction, InputAction};

/// Refresh the render-only goal mirror without taking the running agent lock.
pub(super) async fn sync_goal_snapshot(
    app: &mut AppState,
    tasks: &TaskController,
    goal: &GoalService,
    storage: &Storage,
) -> bool {
    let Some(record) = goal.try_snapshot() else {
        return false;
    };
    let elapsed = match (&record, app.session.id) {
        (Some(record), Some(session_id)) => {
            let live_run = match tasks.live_task_runtime() {
                crate::tui::task::LiveTaskRuntime::Inactive => None,
                crate::tui::task::LiveTaskRuntime::PendingIdentity => {
                    let same_goal = app
                        .session_goal
                        .as_ref()
                        .is_some_and(|goal| goal.id == record.id);
                    let changed = app.session_goal.as_ref() != Some(record)
                        || (!same_goal && !app.activity.goal_elapsed.is_zero());
                    if !same_goal {
                        app.activity.goal_elapsed = std::time::Duration::ZERO;
                    }
                    app.session_goal = Some(record.clone());
                    return changed;
                }
                crate::tui::task::LiveTaskRuntime::Running(id, elapsed) => Some((id, elapsed)),
            };
            match storage
                .goal_elapsed_ms(session_id, &record.id, live_run)
                .await
            {
                Ok(ms) => std::time::Duration::from_millis(ms),
                Err(error) => {
                    tracing::warn!(%error, "failed to refresh goal timer");
                    return false;
                }
            }
        }
        _ => std::time::Duration::ZERO,
    };
    let changed =
        app.session_goal != record || app.activity.goal_elapsed.as_secs() != elapsed.as_secs();
    app.session_goal = record;
    app.activity.goal_elapsed = elapsed;
    changed
}

/// Deliver a follow-up at the next normal model boundary, preserving the run.
pub(super) fn send_running_follow_up(app: &mut AppState, tasks: &TaskController) {
    let Some(queued) = app.last_queued_input() else {
        return;
    };
    let id = queued.id;
    let submission = queued.content.submission();
    if let Err(error) = tasks.queue_agent_message(QueuedUserMessage {
        id,
        display_text: queued.text.clone(),
        transcript_text: submission.transcript_text,
        input: submission.input,
    }) {
        // A shell command takes no messages, and completion can win the race.
        // Keep the exact input for idle dispatch and say when it goes out.
        tracing::debug!(?error, "follow-up retained for the next foreground run");
        app.set_queued_delivery(id, crate::tui::app::FollowUpDelivery::NextTurn);
    }
}

pub(super) fn command_input(submission: &crate::tui::app::ComposerSubmission) -> String {
    let display = submission.display_text.trim();
    if GoalCommand::parse(display).is_some() {
        submission.input.text.trim().to_string()
    } else {
        display.to_string()
    }
}

pub(super) async fn handle_goal_command(
    command: GoalCommand<'_>,
    app: &mut AppState,
    tasks: &TaskController,
    goal: &GoalService,
) -> Result<()> {
    match command {
        GoalCommand::Status => {
            let text = goal_status(app, goal).await;
            push_command_message(app, CommandOutputKind::Status, &text);
        }
        GoalCommand::Set(objective) => {
            let record = goal.set(objective).await?;
            retire_queued_goal_input(app, tasks);
            if tasks.is_busy() {
                tasks.interrupt_foreground();
            }
            goal.request_start();
            push_command_message(
                app,
                CommandOutputKind::Status,
                &format!("Goal set: {}", record.objective),
            );
        }
        GoalCommand::Pause | GoalCommand::Clear => {
            goal.cancel_start();
            if let Some(record) = goal.snapshot().await {
                if matches!(command, GoalCommand::Pause) && record.state != GoalState::Active {
                    push_command_message(
                        app,
                        CommandOutputKind::Status,
                        &format!("Goal remains {}.", record.state.label()),
                    );
                    return Ok(());
                }
                goal.transition(&record.id, GoalState::Paused, Some("Paused by user."))
                    .await?;
                if record.state == GoalState::Active && tasks.is_busy() {
                    tasks.interrupt_foreground();
                }
            }
            if matches!(command, GoalCommand::Clear) {
                goal.clear().await?;
                retire_queued_goal_input(app, tasks);
            }
            push_command_message(
                app,
                CommandOutputKind::Status,
                if matches!(command, GoalCommand::Clear) {
                    "Goal cleared; history retained."
                } else {
                    "Goal paused."
                },
            );
        }
        GoalCommand::Resume => {
            let record = goal
                .snapshot()
                .await
                .context("No goal to resume. Use /goal <objective>.")?;
            if record.state == GoalState::Active && tasks.is_busy() {
                push_command_message(app, CommandOutputKind::Status, "Goal is already running.");
                return Ok(());
            }
            goal.transition(&record.id, GoalState::Active, None).await?;
            goal.request_start();
            push_command_message(app, CommandOutputKind::Status, "Goal resumed.");
        }
    }
    let record = goal.snapshot().await;
    if app.session_goal.as_ref().map(|goal| &goal.id) != record.as_ref().map(|goal| &goal.id) {
        app.activity.goal_elapsed = std::time::Duration::ZERO;
    }
    app.session_goal = record;
    Ok(())
}
async fn goal_status(app: &AppState, goal: &GoalService) -> String {
    match goal.snapshot().await {
        None => "No session goal. Use /goal <objective>.".to_string(),
        Some(record) => {
            let progress = app.latest_context_report.as_ref().map(|report| format!(
                        "\nSession usage: {} input + {} output tokens; cost {}.\nProgress: {} pending todo item(s). See /ctx, /cost and /tasks for evidence and limits.",
                        report.session_prompt_tokens, report.session_completion_tokens,
                        crate::tui::widgets::sidebar::optional_cost_micros(report.session_cost_micros),
                        app.todo.iter().filter(|item| !matches!(item.status, crate::todo::TodoStatus::Completed | crate::todo::TodoStatus::Cancelled)).count(),
                    )).unwrap_or_default();
            let budget = app.run_budget;
            let limit = |value: Option<u64>| {
                value.map_or_else(|| "none".to_string(), |value| value.to_string())
            };
            let limits = format!(
                "\nLimits: run turns {}; run time {}s; session turns {}; tokens {}; time {}s; cost {} µUSD.",
                budget
                    .max_turns
                    .map_or_else(|| "default".into(), |value| value.to_string()),
                limit(budget.max_run_seconds),
                limit(budget.max_session_turns.map(|value| value as u64)),
                limit(budget.max_session_billed_tokens),
                limit(budget.max_session_active_seconds),
                limit(budget.max_session_cost_micros)
            );
            format!(
                "Goal {} · {}\n{}{}{}{}\nPursuing: {}\nQuestion timeout: {}s; /questions reopens pending questions.",
                record.id,
                record.state.label(),
                record.objective,
                record
                    .reason
                    .as_ref()
                    .map(|reason| format!("\nStop reason: {reason}"))
                    .unwrap_or_default(),
                progress,
                limits,
                AppState::format_elapsed_label(app.activity.goal_elapsed),
                record.question_timeout_seconds,
            )
        }
    }
}

fn retire_queued_goal_input(app: &mut AppState, tasks: &TaskController) {
    let queued = app
        .queue
        .queued_inputs
        .iter()
        .map(|input| (input.id, input.content.submission().transcript_text))
        .collect::<Vec<_>>();
    for (id, text) in queued {
        let _ = tasks.cancel_agent_message(id);
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelQueuedInput { id },
        )));
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!("Queued message retired with the previous goal: {text}"),
        );
    }
}

/// Starts only an explicit set/resume request, once the previous foreground run
/// has released its lock. Opening a session alone never arms this path.
pub(super) async fn maybe_start_goal(
    app: &mut AppState,
    tasks: &mut TaskController,
    goal: &GoalService,
    agent: &Arc<Mutex<Agent>>,
    sink: &SharedSink,
) -> bool {
    if tasks.is_busy() || app.task_state.is_busy() {
        return false;
    }
    let Some(record) = goal.take_requested_start().await else {
        return false;
    };
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        "Working toward session goal".into(),
    ))));
    let queued = app
        .queue
        .queued_inputs
        .iter()
        .map(|input| {
            let submission = input.content.submission();
            QueuedUserMessage {
                id: input.id,
                display_text: input.text.clone(),
                transcript_text: submission.transcript_text,
                input: submission.input,
            }
        })
        .collect();
    if let Err(error) = tasks.start_agent_run_with_queued(
        agent.clone(),
        crate::agent::UserInput::from_text(&record.objective),
        sink.clone(),
        app.persona.active_persona.clone(),
        queued,
    ) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(error),
        )));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_objective_uses_expanded_paste_payload() {
        let submission = crate::tui::app::ComposerSubmission {
            display_text: "/goal [Text 1]".into(),
            transcript_text: "/goal Implement export\nPreserve CSV and JSON formats".into(),
            input: crate::agent::UserInput::from_text(
                "/goal Implement export\nPreserve CSV and JSON formats",
            ),
        };
        assert_eq!(command_input(&submission), submission.input.text);
    }
}
