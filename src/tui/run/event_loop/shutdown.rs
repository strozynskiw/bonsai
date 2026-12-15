//! Clean TUI shutdown: final persistence, background drain, exit stats and
//! termination-signal handling.

use crate::tui::event::CoreAction;

use super::*;

pub(super) fn prepare_termination_shutdown(app: &mut AppState) {
    if !app.session.status.is_terminal() {
        app.session.status = SessionStatus::Interrupted;
        app.session.terminal_reason = None;
    }
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Exiting,
    )));
}

/// Drain the background spawn set after `abort_all` during shutdown.
///
/// Aborting makes *every* outstanding task finish as a cancellation, which is
/// the expected outcome of a normal shutdown; reporting those at error level
/// made clean exits look like crashes (session 119 logged four phantom
/// "panicked during shutdown" errors). Only genuinely unexpected join failures
/// are surfaced at error level, carrying the task id when there is one, so a
/// real panic stays attributable. Cancellation is still traced at debug level:
/// silent by default, but present when someone is diagnosing shutdown.
///
/// Bounded by `BACKGROUND_SPAWNS_DRAIN_TIMEOUT` — a task that ignores
/// cancellation (a blocking body parked in `spawn_blocking`, say) must not be
/// able to hang shutdown.
pub(super) async fn drain_background_spawns(spawns: &mut tokio::task::JoinSet<()>) {
    const BACKGROUND_SPAWNS_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
    let drain_start = Instant::now();
    while let Ok(Some(result)) = tokio::time::timeout(
        BACKGROUND_SPAWNS_DRAIN_TIMEOUT.saturating_sub(drain_start.elapsed()),
        spawns.join_next(),
    )
    .await
    {
        match result {
            Ok(()) => {}
            Err(err) if err.is_cancelled() => {
                tracing::debug!(%err, "background spawn task cancelled during shutdown");
            }
            Err(err) => {
                let task_id = err.id();
                tracing::error!(
                    %err,
                    task_id = ?task_id,
                    "background spawn task failed during shutdown"
                );
            }
        }
    }
}

/// Everything that runs once the frame loop breaks: log shutdown stats,
/// snapshot the final context report, stop background tasks, mark the
/// session complete, restore the terminal, flush final persistence, and
/// drop/close every long-lived handle in an order that keeps each step
/// attributable in the trace. Takes ownership of the handles the loop no
/// longer needs, so this is genuinely their last use.
///
/// `terminal.restore()?` can return early, in which case the steps below it
/// (final persistence, drops, storage close) never run — matching `run`'s
/// prior behavior when this was inline: a restore failure always skipped the
/// rest of teardown rather than trying to limp through it.
pub(super) async fn shutdown_tui(frame_loop: driver::TuiLoop) -> Result<()> {
    let driver::TuiLoop {
        mut terminal,
        mut app,
        agent,
        storage,
        current_session_id,
        background_tasks,
        terminals,
        mut persisted_signatures,
        peer_bus,
        pending_snapshot_flush,
        mut background_spawns,
        ..
    } = frame_loop;
    let shutdown_started_at = Instant::now();
    log_shutdown_stats(current_session_id, &app);
    // Drain all long-lived background spawns before touching any shared
    // state they might still access (terminal, session, peer bus).
    background_spawns.abort_all();
    drain_background_spawns(&mut background_spawns).await;

    run_session_end_hooks(current_session_id, &agent).await;
    let session_end_summary = shutdown_summary(current_session_id, &app, &agent);
    stop_background_work(current_session_id, &mut app, &background_tasks, &terminals).await;
    // A quitting session can never fire its wake subscriptions again — notify
    // waiters now so none stays parked on a session that cleanly exited (the
    // requester-side sweep would catch it anyway, but only after the liveness
    // threshold).
    if let Err(err) = peer_bus.fire_own_wake_subscriptions().await {
        tracing::warn!(
            session_id = %current_session_id,
            error = %format!("{err:#}"),
            "failed to fire peer wake subscriptions on quit"
        );
    }

    record_session_exit(current_session_id, &app, &storage).await;
    let terminal_started_at = Instant::now();
    terminal.restore()?;
    tracing::info!(
        session_id = %current_session_id,
        elapsed_ms = elapsed_ms(terminal_started_at),
        "TUI terminal restore completed"
    );
    if let Some(summary) = session_end_summary {
        println!("{summary}");
        println!("{}", format_resume_hint(current_session_id));
    }

    finish_periodic_flush(
        current_session_id,
        &mut app,
        &agent,
        &mut persisted_signatures,
        pending_snapshot_flush,
    )
    .await;
    persist_final_state(
        current_session_id,
        &mut app,
        &agent,
        &mut persisted_signatures,
        &storage,
    )
    .await;
    release_resources(current_session_id, app, agent, storage, shutdown_started_at).await;
    Ok(())
}

fn log_shutdown_stats(current_session_id: SessionId, app: &AppState) {
    let app_stats = shutdown_app_stats(app);
    tracing::info!(
        session_id = %current_session_id,
        transcript_items = app_stats.transcript_items,
        transcript_text_bytes = app_stats.transcript_text_bytes,
        tool_activities = app_stats.tool_activities,
        tool_text_bytes = app_stats.tool_text_bytes,
        diff_lines = app_stats.diff_lines,
        diff_text_bytes = app_stats.diff_text_bytes,
        queued_inputs = app_stats.queued_inputs,
        plan_sections = app_stats.plan_sections,
        plan_tasks = app_stats.plan_tasks,
        todos = app_stats.todos,
        "TUI shutdown started"
    );
}

async fn run_session_end_hooks(current_session_id: SessionId, agent: &Mutex<Agent>) {
    // SessionEnd: capped independently of any hook's own configured
    // timeout — shutdown must never hang on a misbehaving hook.
    const SESSION_END_HOOK_TIMEOUT: Duration = Duration::from_secs(5);
    let hook_started_at = Instant::now();
    let session_end_hooks = agent.lock().await.hooks().clone();
    match tokio::time::timeout(
        SESSION_END_HOOK_TIMEOUT,
        session_end_hooks.fire(
            crate::hooks::HookEvent::SessionEnd,
            crate::hooks::HookContext::default(),
        ),
    )
    .await
    {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                tracing::warn!(session_id = %current_session_id, %warning, "SessionEnd hook warning");
            }
        }
        Err(_) => {
            tracing::warn!(
                session_id = %current_session_id,
                elapsed_ms = elapsed_ms(hook_started_at),
                "SessionEnd hooks did not finish within the shutdown cap"
            );
        }
    }
    tracing::info!(
        session_id = %current_session_id,
        elapsed_ms = elapsed_ms(hook_started_at),
        "TUI SessionEnd hooks completed"
    );
}

fn shutdown_summary(
    current_session_id: SessionId,
    app: &AppState,
    agent: &Mutex<Agent>,
) -> Option<String> {
    let context_started_at = Instant::now();
    let snapshot = if app.latest_context_report.is_none() {
        agent.try_lock().ok().map(|agent| agent.context_report())
    } else {
        None
    };
    let context_report = app.latest_context_report.as_ref().or(snapshot.as_ref());
    let session_end_summary = context_report.and_then(|report| {
        session_end_usage_summary(current_session_id, &app.provider, &app.model, report)
    });
    tracing::info!(
        session_id = %current_session_id,
        elapsed_ms = elapsed_ms(context_started_at),
        context_entries = context_report.map_or(0, |report| report.entries.len()),
        prompt_estimate_tokens = context_report.map_or(0, |report| report.prompt_estimate_tokens),
        summary_sources = context_report.map_or(0, |report| report.summary_sources.len()),
        compaction_events = context_report.map_or(0, |report| report.compaction_events.len()),
        usage_turns = context_report.map_or(0, |report| report.usage_turns.len()),
        "TUI shutdown context snapshot completed"
    );

    session_end_summary
}

async fn stop_background_work(
    current_session_id: SessionId,
    app: &mut AppState,
    background_tasks: &Arc<BackgroundTaskRegistry>,
    terminals: &Arc<TerminalRegistry>,
) {
    let background_shutdown_started_at = Instant::now();
    let stopped_background_tasks = background_tasks
        .stop_all_running(BACKGROUND_TASK_SHUTDOWN_TIMEOUT)
        .await;
    for task in &stopped_background_tasks {
        let _ = apply_background_task_snapshot(app, task);
    }
    let stopped_terminals = terminals
        .stop_all_running(BACKGROUND_TASK_SHUTDOWN_TIMEOUT)
        .await;
    for terminal in &stopped_terminals {
        let _ = apply_terminal_snapshot(app, terminal);
    }
    if (!stopped_background_tasks.is_empty() || !stopped_terminals.is_empty())
        && app.is_task_list_open()
    {
        refresh_background_task_list(app, background_tasks, terminals).await;
    }
    let still_running = stopped_background_tasks
        .iter()
        .filter(|task| !task.status.is_finished())
        .count();
    // Logged unconditionally (even with nothing to stop): this phase carries a
    // 2s timeout, so it must never be a silent gap when the shutdown drags.
    tracing::info!(
        session_id = %current_session_id,
        stopped = stopped_background_tasks.len().saturating_sub(still_running)
            + stopped_terminals
                .iter()
                .filter(|terminal| terminal.status.is_finished())
                .count(),
        still_running = still_running
            + stopped_terminals
                .iter()
                .filter(|terminal| !terminal.status.is_finished())
                .count(),
        elapsed_ms = elapsed_ms(background_shutdown_started_at),
        "TUI background task shutdown completed"
    );
}

async fn record_session_exit(current_session_id: SessionId, app: &AppState, storage: &Storage) {
    // Record the clean exit *first* — it's a single cheap row update, and it
    // must never be starved by the (potentially slow) snapshot persistence
    // below or skipped by an early return from `terminal.restore()?`. Ordered
    // after the snapshot flush inside one shared 1s budget, a slow flush leaves
    // the row `Active`, which the next launch promotes to `Interrupted` —
    // mis-reporting a genuine clean quit as a crash.
    let (task_outcome, task_reason) = if app.session.status == SessionStatus::Interrupted {
        (
            crate::storage::TaskOutcome::Failed,
            crate::storage::TaskTerminalReason::new(
                crate::storage::TaskTerminalReasonCode::ProcessInterrupted,
                "The Bonsai process ended before the active task completed.",
            ),
        )
    } else {
        (
            crate::storage::TaskOutcome::Cancelled,
            crate::storage::TaskTerminalReason::new(
                crate::storage::TaskTerminalReasonCode::SessionEnded,
                "The session ended before the active task completed.",
            ),
        )
    };
    if let Err(err) = storage
        .finish_active_task_run(current_session_id, task_outcome, Some(&task_reason))
        .await
    {
        tracing::warn!(
            session_id = %current_session_id,
            error = %err,
            "failed to finish active task during TUI shutdown"
        );
    }
    if let Err(err) = storage
        .mark_session_termination(
            current_session_id,
            terminal_session_status(&app.session.status),
            app.session.terminal_reason,
        )
        .await
    {
        tracing::warn!(
            session_id = %current_session_id,
            error = %err,
            "failed to mark persisted session complete"
        );
    }
}

async fn finish_periodic_flush(
    current_session_id: SessionId,
    app: &mut AppState,
    agent: &Arc<Mutex<Agent>>,
    persisted_signatures: &mut PersistedSnapshotSignatures,
    pending_snapshot_flush: Option<tokio::task::JoinHandle<PersistenceFlushResult>>,
) {
    if let Some(mut pending) = pending_snapshot_flush {
        match tokio::time::timeout(FINAL_PERSISTENCE_TIMEOUT, &mut pending).await {
            Ok(Ok(flush)) => apply_persistence_flush_result(
                flush,
                current_session_id,
                app,
                agent,
                persisted_signatures,
            ),
            Ok(Err(error)) => tracing::warn!(
                session_id = %current_session_id,
                error = %error,
                "periodic snapshot task failed during shutdown"
            ),
            Err(_) => {
                pending.abort();
                let _ = pending.await;
                tracing::warn!(
                    session_id = %current_session_id,
                    "timed out waiting for periodic snapshot during shutdown"
                );
            }
        }
    }
}

async fn persist_final_state(
    current_session_id: SessionId,
    app: &mut AppState,
    agent: &Arc<Mutex<Agent>>,
    persisted_signatures: &mut PersistedSnapshotSignatures,
    storage: &Storage,
) {
    let persistence_started_at = Instant::now();
    let final_persistence = persist_changed_snapshots(
        storage,
        current_session_id,
        app,
        agent.clone(),
        persisted_signatures,
    );
    if tokio::time::timeout(FINAL_PERSISTENCE_TIMEOUT, final_persistence)
        .await
        .is_err()
    {
        tracing::warn!(
            session_id = %current_session_id,
            elapsed_ms = elapsed_ms(persistence_started_at),
            "timed out while persisting final session state"
        );
    } else {
        tracing::info!(
            session_id = %current_session_id,
            elapsed_ms = elapsed_ms(persistence_started_at),
            "TUI final persistence completed"
        );
    }

    if let Err(err) = storage
        .retire_clean_lifecycle_session(current_session_id)
        .await
    {
        tracing::warn!(session_id = %current_session_id, error = %err,
            "failed to retire unused session identity");
    }
}

async fn release_resources(
    current_session_id: SessionId,
    app: AppState,
    agent: Arc<Mutex<Agent>>,
    storage: Storage,
    shutdown_started_at: Instant,
) {
    let app_drop_started_at = Instant::now();
    drop(app);
    tracing::info!(
        session_id = %current_session_id,
        elapsed_ms = elapsed_ms(app_drop_started_at),
        total_elapsed_ms = elapsed_ms(shutdown_started_at),
        "TUI app state dropped"
    );
    let agent_refs_before_drop = Arc::strong_count(&agent);
    let agent_drop_started_at = Instant::now();
    drop(agent);
    tracing::info!(
        session_id = %current_session_id,
        strong_refs_before_drop = agent_refs_before_drop,
        elapsed_ms = elapsed_ms(agent_drop_started_at),
        total_elapsed_ms = elapsed_ms(shutdown_started_at),
        "TUI agent handle dropped"
    );

    // Close the SQLite pool explicitly, on a measured await, before returning.
    // Left to an implicit `Drop`, the last-connection WAL checkpoint (seconds on
    // a large WAL) runs untimed after the runtime is gone and stalls process
    // exit invisibly. Here it is bounded, logged, and attributable.
    let storage_close_started_at = Instant::now();
    storage.close().await;
    tracing::info!(
        session_id = %current_session_id,
        elapsed_ms = elapsed_ms(storage_close_started_at),
        total_elapsed_ms = elapsed_ms(shutdown_started_at),
        "TUI storage pool closed"
    );
}

fn elapsed_ms(started_at: Instant) -> u64 {
    started_at.elapsed().as_millis() as u64
}

#[derive(Debug, Default)]
struct ShutdownAppStats {
    pub(super) transcript_items: usize,
    pub(super) transcript_text_bytes: usize,
    pub(super) tool_activities: usize,
    pub(super) tool_text_bytes: usize,
    pub(super) diff_lines: usize,
    pub(super) diff_text_bytes: usize,
    pub(super) queued_inputs: usize,
    pub(super) plan_sections: usize,
    pub(super) plan_tasks: usize,
    pub(super) todos: usize,
}

fn shutdown_app_stats(app: &AppState) -> ShutdownAppStats {
    let mut stats = ShutdownAppStats {
        transcript_items: app.transcript.len(),
        queued_inputs: app.queue.queued_inputs.len(),
        plan_sections: app.plan.sections.len(),
        plan_tasks: app.plan.tasks.len(),
        todos: app.todo.len(),
        ..ShutdownAppStats::default()
    };
    for item in app.transcript.iter() {
        accumulate_transcript_item_stats(item, &mut stats);
    }
    stats
}

fn accumulate_transcript_item_stats(item: &TranscriptItem, stats: &mut ShutdownAppStats) {
    match item {
        TranscriptItem::FollowUpMessage(message) => {
            stats.transcript_text_bytes = stats
                .transcript_text_bytes
                .saturating_add(message.text.len());
        }
        TranscriptItem::UserMessage { text }
        | TranscriptItem::ReviewMessage { text, .. }
        | TranscriptItem::UserImageMessage { text, .. }
        | TranscriptItem::QueuedUserMessage { text, .. }
        | TranscriptItem::AssistantMessage { text }
        | TranscriptItem::ReasoningSummary { text }
        | TranscriptItem::CommandOutput { text, .. }
        | TranscriptItem::Edit { text }
        | TranscriptItem::TodoUpdate { text }
        | TranscriptItem::WorkLog { text }
        | TranscriptItem::PeerMessage { text, .. } => {
            stats.transcript_text_bytes = stats.transcript_text_bytes.saturating_add(text.len());
        }
        TranscriptItem::CompletionReport(report) => {
            stats.transcript_text_bytes = stats
                .transcript_text_bytes
                .saturating_add(report.render_compact().len());
        }
        TranscriptItem::ToolActivity(activity) => {
            accumulate_tool_activity_stats(activity, stats);
        }
        TranscriptItem::ExecutionGroup(group) => {
            for activity in &group.tools {
                accumulate_tool_activity_stats(activity, stats);
            }
        }
        TranscriptItem::Error { error } => {
            stats.transcript_text_bytes = stats
                .transcript_text_bytes
                .saturating_add(error.title.len())
                .saturating_add(error.detail.len());
        }
    }
}

fn accumulate_tool_activity_stats(activity: &ToolActivity, stats: &mut ShutdownAppStats) {
    stats.tool_activities = stats.tool_activities.saturating_add(1);
    stats.tool_text_bytes = stats
        .tool_text_bytes
        .saturating_add(activity.id.len())
        .saturating_add(activity.name.len())
        .saturating_add(activity.arguments.len())
        .saturating_add(activity.result.as_ref().map_or(0, String::len));
    if let Some(diff) = &activity.diff {
        stats.diff_lines = stats.diff_lines.saturating_add(
            diff.hunks
                .iter()
                .map(|hunk| hunk.lines.len())
                .sum::<usize>(),
        );
        stats.diff_text_bytes = stats.diff_text_bytes.saturating_add(
            diff.hunks
                .iter()
                .flat_map(|hunk| hunk.lines.iter())
                .map(|line| line.content.len())
                .sum::<usize>(),
        );
    }
}

/// Arm a flag that flips `true` when the process is asked to terminate via a
/// catchable signal, so the run loop can exit through the normal clean shutdown
/// instead of being killed mid-frame and leaving the session row `Active`.
///
/// Only `SIGTERM` (e.g. `kill`, IDE stop button, system logout) and `SIGHUP`
/// (controlling terminal closed) are handled. `SIGINT` is deliberately *not*
/// handled: the TUI runs in raw mode where Ctrl+C arrives as a key event and is
/// gated behind the in-app "Ctrl+C again to exit" confirmation, so trapping
/// `SIGINT` here would let a single Ctrl+C bypass that prompt on any terminal
/// that leaves `ISIG` enabled.
pub(super) fn install_termination_signal_handler(
    spawns: &mut tokio::task::JoinSet<()>,
) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        // Shared across the TERM and HUP listener tasks: when the first signal
        // arrived, so a repeat can be classified as either a same-moment
        // duplicate or an escalation. A dying pty delivers SIGHUP twice within
        // milliseconds (kernel → foreground pgrp, plus the exiting shell HUPing
        // its jobs), and hard-exiting on that burst would skip the clean
        // shutdown the first signal just requested.
        let first_signal_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
        for kind in [SignalKind::terminate(), SignalKind::hangup()] {
            match signal(kind) {
                Ok(mut stream) => {
                    let flag = flag.clone();
                    let first_signal_at = first_signal_at.clone();
                    spawns.spawn(async move {
                        while stream.recv().await.is_some() {
                            // First catchable signal: request the clean in-loop
                            // shutdown. A repeat after the grace window means
                            // that path is wedged (or a supervisor is
                            // escalating) — registering the handler replaced the
                            // default kill disposition, so swallowing repeats
                            // forever would leave an unkillable process. Exit
                            // hard with the conventional 128+signum code.
                            flag.store(true, Ordering::Relaxed);
                            let mut first = first_signal_at
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            match *first {
                                None => *first = Some(Instant::now()),
                                Some(at) if at.elapsed() > SIGNAL_ESCALATION_GRACE => {
                                    std::process::exit(128 + kind.as_raw_value());
                                }
                                Some(_) => {}
                            }
                        }
                    });
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to install termination signal handler");
                }
            }
        }
    }
    flag
}
