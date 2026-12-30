#[cfg(test)]
use super::ctrl_c::CTRL_C_EXIT_WINDOW;
use super::ctrl_c::{
    CtrlCAction, CtrlCExitPrompt, CtrlCExitPromptKind, clear_ctrl_c_prompt,
    clear_stale_ctrl_c_prompt, clears_ctrl_c_prompt, next_ctrl_c_action, set_ctrl_c_prompt,
};
use crate::persistence::derive_chat_title;
use crate::tui::event::{
    CommandEvent, PeerEvent, ResolvedSubmission, RunEvent, SubmissionRoute, SubmissionSource,
    UpdateEvent, WorkspaceEvent,
};
use crate::tui::event::{
    ContextAction, CoreAction, InputAction, ModalAction, PickerAction, ScrollAction,
    TranscriptAction,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;

use super::*;
use background::*;
pub(in crate::tui) use background::{
    open_background_task_list, start_delete_selected_background_task,
};
use scroll::*;
use terminal_input::TerminalInput;

const BACKGROUND_AGENT_WAKE_DELAY: Duration = Duration::from_millis(350);
const PEER_WAIT_RECHECK_DELAY: Duration = Duration::from_secs(10 * 60);
const BACKGROUND_TASK_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const PERSISTENCE_FLUSH_INTERVAL: Duration = Duration::from_millis(500);
const FINAL_PERSISTENCE_TIMEOUT: Duration = Duration::from_millis(1000);
const EVENT_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const ACTIVE_REDRAW_INTERVAL: Duration = Duration::from_millis(100);
const IDLE_REDRAW_INTERVAL: Duration = Duration::from_secs(1);
/// Cadence for continuing a pointer selection held beyond a text viewport edge.
/// This stays below the active redraw interval so the selection tracks the
/// pointer without making an idle terminal redraw unnecessarily often.
const SELECTION_AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(50);
const TERMINAL_FAST_EMPTY_POLL: Duration = Duration::from_millis(5);
const TERMINAL_FAST_EMPTY_POLL_LIMIT: u8 = 16;
/// Consecutive full-length empty polls that *burned CPU instead of sleeping*
/// before the terminal is declared dead. 10 polls ≈ 0.5s of spin — long enough
/// that a transient scheduler hiccup can't trip it, short enough that a dead
/// tty can't peg a core for more than an eyeblink.
const TERMINAL_BUSY_EMPTY_POLL_LIMIT: u8 = 10;
/// How long after the first SIGTERM/SIGHUP a repeat signal is still treated as
/// a duplicate of the same event rather than an escalation. Past this window a
/// repeat hard-exits the process: the graceful path was asked and had ample
/// time (the shutdown phases cap out around 4s combined), so it is wedged.
#[cfg(unix)]
const SIGNAL_ESCALATION_GRACE: Duration = Duration::from_secs(5);
/// Pre-poll frame work that starves input long enough for a user to feel the
/// app hang. 10 poll periods: genuine hitches (GC, one slow flush) stay under
/// it; anything over it deserves a named warning in the log.
const SLOW_FRAME_WARN_THRESHOLD: Duration = Duration::from_millis(500);
/// How often the branch watcher re-reads `git HEAD`. The branch only changes
/// when the user runs `git checkout`/`switch` (typically from another terminal),
/// so a couple of seconds keeps the header honest without polling git hard.
const BRANCH_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// How long the very first turn-start waits for a still-running repo-map build.
/// The map lives in the byte-stable cacheable prefix, so applying it *before*
/// the first request avoids the one mid-session prefix shift that costs the
/// provider prompt cache; past this bound the turn proceeds without the map
/// (one shift later, as before).
const REPO_MAP_FIRST_TURN_WAIT: Duration = Duration::from_millis(750);

fn keyring_recovery_notice(registry: &ProviderRegistry, sessions: &SessionStore) -> Option<String> {
    let mut providers = registry
        .all()
        .iter()
        .filter_map(|factory| {
            let id = factory.metadata().id.as_ref();
            let session = sessions.session_if_present(id)?;
            (!factory.is_authorized(session) && session.unavailable_keyring_credential())
                .then(|| id.to_string())
        })
        .collect::<Vec<_>>();
    providers.sort();
    (!providers.is_empty()).then(|| format!(
        "Could not read the OS credential store for {}. Unlock it or restore access, then restart Bonsai; saved credential references were retained.",
        providers.join(", ")
    ))
}

/// Wake authority is attached to durable message identities, never to sticky
/// aggregate booleans. The current durable agent inbox is re-read at decision
/// time, which removes authority as soon as the exact message is acknowledged.
#[derive(Debug)]
struct PendingPeerWake {
    deadline: Instant,
    messages: BTreeMap<i64, crate::storage::PeerMessage>,
}

#[derive(Debug, Clone, Copy)]
struct PendingPeerWaitRecheck {
    wait: crate::agent::PeerWait,
    deadline: Instant,
}

#[derive(Debug, Clone, Copy)]
struct PendingSelectionAutoScroll {
    mouse: crossterm::event::MouseEvent,
    due_at: Instant,
}

impl PendingPeerWaitRecheck {
    fn new(wait: crate::agent::PeerWait, now: Instant) -> Self {
        Self {
            wait,
            deadline: now + PEER_WAIT_RECHECK_DELAY,
        }
    }
}

impl PendingPeerWake {
    fn merge(&mut self, messages: impl IntoIterator<Item = crate::storage::PeerMessage>) {
        let mut merged = false;
        for message in messages {
            if message.kind == crate::storage::PeerMessageKind::WakeRequest {
                continue;
            }
            self.messages.insert(message.id, message);
            merged = true;
        }
        if merged {
            self.deadline = Instant::now() + BACKGROUND_AGENT_WAKE_DELAY;
        }
    }

    fn from_messages(
        messages: impl IntoIterator<Item = crate::storage::PeerMessage>,
    ) -> Option<Self> {
        let mut pending = Self {
            deadline: Instant::now() + BACKGROUND_AGENT_WAKE_DELAY,
            messages: BTreeMap::new(),
        };
        pending.merge(messages);
        (!pending.messages.is_empty()).then_some(pending)
    }

    fn message_ids(&self) -> Vec<i64> {
        self.messages.keys().copied().collect()
    }
}

#[derive(Debug, Default)]
struct TerminalInputHealth {
    fast_empty_polls: u8,
    busy_empty_polls: u8,
}

impl TerminalInputHealth {
    fn record_poll(&mut self, has_event: bool, elapsed: Duration, cpu_spent: Duration) -> bool {
        if has_event {
            self.fast_empty_polls = 0;
            self.busy_empty_polls = 0;
            return false;
        }

        if elapsed <= TERMINAL_FAST_EMPTY_POLL {
            self.fast_empty_polls = self.fast_empty_polls.saturating_add(1);
        } else {
            self.fast_empty_polls = 0;
        }

        // A healthy empty poll *sleeps* for its timeout (cpu ≈ 0). When the tty
        // fd hits EOF because the terminal died without a catchable signal
        // (e.g. its tmux server was SIGKILLed), mio reports the fd permanently
        // readable and crossterm burns the entire timeout re-reading EOF — an
        // empty poll whose CPU time tracks its wall time. Wall clock alone
        // cannot see this (it looks exactly like idle), which is how orphaned
        // sessions spun at 100% CPU for hours; classify by CPU share instead
        // (≥75% of the wait spent on-CPU).
        if elapsed > TERMINAL_FAST_EMPTY_POLL && cpu_spent * 4 >= elapsed * 3 {
            self.busy_empty_polls = self.busy_empty_polls.saturating_add(1);
        } else {
            self.busy_empty_polls = 0;
        }

        self.fast_empty_polls >= TERMINAL_FAST_EMPTY_POLL_LIMIT
            || self.busy_empty_polls >= TERMINAL_BUSY_EMPTY_POLL_LIMIT
    }
}

/// CPU time consumed so far by the calling thread, read around the terminal
/// poll to tell a sleeping wait from the dead-tty EOF spin. `None` when the
/// clock is unavailable; the caller treats that as zero CPU, degrading the
/// spin detector to disabled rather than risking a false positive.
#[cfg(unix)]
fn thread_cpu_time() -> Option<Duration> {
    let ts = nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).ok()?;
    Some(Duration::new(
        ts.tv_sec().max(0) as u64,
        ts.tv_nsec().clamp(0, 999_999_999) as u32,
    ))
}

// Without a per-thread CPU clock, poll errors and repeated fast empty polls
// still detect disconnection. Wall time alone cannot distinguish sleep from spin.
#[cfg(not(unix))]
fn thread_cpu_time() -> Option<Duration> {
    None
}

/// Consecutive pre-poll hangup readings before the terminal is declared gone.
/// 3 checks ≈ 150ms at the 50ms frame cadence — enough to shrug off a spurious
/// reading, fast enough that a dead tty never gets a chance to spin.
#[cfg(unix)]
const TTY_HANGUP_CONSECUTIVE_LIMIT: u8 = 3;
/// Once the frame loop can handle disconnects, allow it to cancel live work
/// before the last-resort watchdog fires.
#[cfg(unix)]
const TTY_WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);

/// Watch a real PTY descriptor even when crossterm reads /dev/tty because
/// stdin was redirected. On macOS polling the /dev/tty alias reports POLLNVAL
/// even while the controlling terminal is healthy.
#[cfg(unix)]
#[derive(Clone)]
struct TtyHangupWatch {
    tty: Option<Arc<std::os::fd::OwnedFd>>,
    consecutive_hangups: u8,
}

#[cfg(unix)]
impl TtyHangupWatch {
    fn open() -> Self {
        use std::io::IsTerminal;
        use std::os::fd::AsFd;

        let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
        let tty = [stdin.as_fd(), stdout.as_fd(), stderr.as_fd()]
            .into_iter()
            .find(|fd| {
                fd.is_terminal()
                    && !nix::unistd::ttyname(fd).is_ok_and(|path| path == Path::new("/dev/tty"))
            })
            .and_then(|fd| fd.try_clone_to_owned().ok())
            .map(Arc::new);
        Self {
            tty,
            consecutive_hangups: 0,
        }
    }

    /// The startup keyboard probe can block before the first frame. Keep an
    /// independent fallback until the frame loop hands off to bounded teardown.
    fn spawn_watchdog_thread(&self) -> std::sync::mpsc::Sender<Duration> {
        use std::sync::mpsc::RecvTimeoutError;

        let (sender, receiver) = std::sync::mpsc::channel();
        if self.tty.is_some() {
            let mut watch = self.clone();
            std::thread::spawn(move || {
                let mut interval = EVENT_POLL_TIMEOUT;
                loop {
                    match receiver.recv_timeout(interval) {
                        Ok(next) => interval = next,
                        Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) if watch.poll_hangup() => {
                            tracing::warn!("terminal disconnected and the TUI did not shut down");
                            std::process::exit(129);
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                }
            });
        }
        sender
    }

    /// One zero-timeout liveness check (~1µs). Returns `true` once the tty has
    /// reported hangup [`TTY_HANGUP_CONSECUTIVE_LIMIT`] times in a row.
    fn poll_hangup(&mut self) -> bool {
        use std::os::fd::AsFd;

        let Some(tty) = &self.tty else {
            return false;
        };
        // POLLIN interest is required: Linux reports POLLHUP/POLLERR even for
        // an empty interest set, but macOS reports nothing at all unless some
        // event was requested (verified empirically on a closed-master pty:
        // empty mask → no revents; POLLIN mask → POLLIN|POLLHUP). Polling
        // never consumes input, and only the hangup/error bits are examined
        // below, so pending keystrokes neither trip this check nor get eaten.
        let mut fds = [nix::poll::PollFd::new(
            tty.as_fd(),
            nix::poll::PollFlags::POLLIN,
        )];
        let hung_up = match nix::poll::poll(&mut fds, nix::poll::PollTimeout::ZERO) {
            Ok(0) => false,
            Ok(_) => fds[0].revents().is_some_and(|revents| {
                revents.intersects(
                    nix::poll::PollFlags::POLLHUP
                        | nix::poll::PollFlags::POLLERR
                        | nix::poll::PollFlags::POLLNVAL,
                )
            }),
            // EINTR or the like: not evidence either way.
            Err(_) => false,
        };
        if hung_up {
            self.consecutive_hangups = self.consecutive_hangups.saturating_add(1);
        } else {
            self.consecutive_hangups = 0;
        }
        self.consecutive_hangups >= TTY_HANGUP_CONSECUTIVE_LIMIT
    }
}

fn terminal_event_requests_immediate_redraw(event: &Event) -> bool {
    matches!(event, Event::Resize(_, _))
}

/// Pointer motion arrives as a `Moved` flood under crossterm's all-motion
/// mouse capture, and nothing in the UI renders hover state (`map_mouse`
/// ignores `Moved` entirely). These events are dropped before they can
/// request a redraw — otherwise merely moving the mouse across the screen
/// multiplies the refresh rate far past the constant redraw cadence.
fn terminal_event_is_pointer_motion(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            ..
        })
    )
}

fn redraw_interval(active_work: bool) -> Duration {
    if active_work {
        ACTIVE_REDRAW_INTERVAL
    } else {
        IDLE_REDRAW_INTERVAL
    }
}

/// Whether *any* asynchronous work is in flight, so the periodic redraw runs at
/// the active (10 FPS) cadence rather than the 1s idle one. The main-agent
/// `task_state` alone is not enough: background tasks, detached subagents, and
/// interactive terminals keep animating spinners and elapsed timers on screen
/// while the agent is idle, and at the idle cadence those tick only once a
/// second (visibly janky). The app-side mirrors of these (`app.background_tasks`
/// / `app.delegation.subtasks`) are refreshed only while their modal is open, so the live
/// answer has to come from the registries. Called at most once per drawn frame
/// (≤10×/sec); each registry lock is short-held and uncontended.
async fn any_task_active(
    app: &AppState,
    tasks: &TaskController,
    subagents: &crate::subagent::SubagentRegistry,
    background_tasks: &BackgroundTaskRegistry,
    terminals: &TerminalRegistry,
) -> bool {
    app.task_state.is_busy()
        || app.resources.mcp_loading > 0
        || tasks.is_busy()
        || subagents.has_active_detached()
        || background_tasks.has_running().await
        || terminals.has_running().await
}

fn should_draw_frame(redraw_requested: bool, now: Instant, next_redraw_at: Instant) -> bool {
    redraw_requested || now >= next_redraw_at
}

fn subagent_event_requests_redraw(
    event: crate::subagent::SubagentEvent,
    subtask_list_open: bool,
) -> bool {
    subtask_list_open || matches!(event, crate::subagent::SubagentEvent::Finished)
}

fn draw_tui_frame(terminal: &mut TerminalSession, app: &mut AppState) -> Result<()> {
    // Reconcile the terminal's real mouse capture to the desired copy-mode
    // state before drawing. Idempotent (no-op unless they diverge) and
    // best-effort — a failed toggle must not abort the frame.
    if terminal.mouse_capture() != app.modes.mouse_capture
        && let Err(err) = terminal.set_mouse_capture(app.modes.mouse_capture)
    {
        tracing::debug!(%err, "failed to reconcile mouse capture to copy-mode flag");
    }

    terminal
        .terminal_mut()
        .draw(|frame| draw_app_frame(frame, app))?;
    terminal.record_first_frame();

    // A title that cannot be set must not stop the frame.
    let _ = terminal.set_title(crate::tui::view::terminal_title(app));
    Ok(())
}

fn draw_app_frame(frame: &mut ratatui::Frame, app: &mut AppState) {
    // Terminal::draw auto-resizes before calling us. A separate size query
    // can race that resize and apply an old scroll offset to new line wraps.
    let area = frame.area();
    app.scroll.composer_hidden = !crate::tui::layout::composer_visible(area);
    clamp_scrolls(app, area);
    crate::tui::view::draw(frame, app);
}

fn should_auto_open_plan_findings(
    app: &AppState,
    previous_finding_count: usize,
    next_finding_count: usize,
    active_agent_mode: Option<AgentMode>,
) -> bool {
    matches!(app.view, View::Agent)
        && matches!(active_agent_mode, Some(AgentMode::Review))
        && next_finding_count > previous_finding_count
}

/// Apply the selected persona's model while idle so the composer meta line
/// shows the model the next run will use. Busy states skip — dispatch applies
/// the model when the run starts (`TaskController::spawn_agent_task`).
async fn apply_idle_persona_model(
    app: &mut AppState,
    tasks: &TaskController,
    redraw_requested: &mut bool,
) {
    if app.task_state.is_busy() || tasks.is_busy() {
        return;
    }
    let Some(deps) = tasks.persona_model_deps() else {
        return;
    };
    if let Some(selection) =
        crate::tui::task::apply_persona_model(deps, &app.persona.active_persona, app.session.id)
            .await
    {
        app.reduce(AppAction::Core(CoreAction::Runtime(RuntimeEvent::Run(
            RunEvent::PersonaModelApplied(Box::new(selection)),
        ))));
        *redraw_requested = true;
    }
}

fn sync_plan_store_snapshot(
    app: &mut AppState,
    plan: &crate::plan::PlanDoc,
    active_agent_mode: Option<AgentMode>,
    plan_edited: &mut bool,
) -> bool {
    if plan.revision == app.plan.revision {
        return false;
    }

    let previous_finding_count = app.plan.findings.len();
    let next_finding_count = plan.findings.len();
    let auto_open_findings = should_auto_open_plan_findings(
        app,
        previous_finding_count,
        next_finding_count,
        active_agent_mode,
    );

    app.plan = plan.clone();
    // A revision authored by a planning run arms the plan-ready snap in
    // `show_plan_top_when_ready`; auto-follow keeps the newest edit visible
    // until that run ends.
    *plan_edited |= matches!(active_agent_mode, Some(AgentMode::Planning));
    // Plan content changed (new task, new section, etc.) — follow it to the
    // bottom so the user always sees the latest edit. The render path clamps
    // this against the viewport's max_scroll, so over-shooting is safe.
    app.reduce(AppAction::Scroll(ScrollAction::SetPlanScroll(u16::MAX)));

    if auto_open_findings {
        app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
        app.reduce(AppAction::Core(CoreAction::SetFocus(Focus::Plan)));
    }
    true
}

/// Snap the plan canvas back to its top once a planning run finishes.
///
/// While the planner writes, every revision auto-follows the canvas to the
/// bottom so the newest edit stays visible. A finished plan is read top-down and
/// leads with its summary, so leaving the view parked on the tail hides exactly
/// the part that matters.
///
/// `plan_edited` is armed by [`sync_plan_store_snapshot`] when a planning run
/// actually changed the plan and consumed here on the first idle frame after
/// that run, so the snap fires once per authored plan instead of on every idle
/// frame (a manual scroll afterwards must survive) and never because of a
/// planning turn that left the canvas untouched. The active view is deliberately
/// not consulted: the plan pane may be hidden while the planner works, and it
/// should still open on the summary.
fn show_plan_top_when_ready(
    app: &mut AppState,
    active_agent_mode: Option<AgentMode>,
    busy: bool,
    plan_edited: &mut bool,
) -> bool {
    if busy {
        // Another persona's run took over (plan implementation, goal
        // continuation, a detour): its edits belong to auto-follow, so a stale
        // arm must not snap the canvas when *that* run ends.
        if matches!(active_agent_mode, Some(mode) if mode != AgentMode::Planning) {
            *plan_edited = false;
        }
        return false;
    }
    if !std::mem::take(plan_edited) || app.plan.is_empty() || app.scroll.plan_scroll == 0 {
        return false;
    }
    app.reduce(AppAction::Scroll(ScrollAction::SetPlanScroll(0)));
    true
}

/// Adopt the todo store's list when the model has rewritten it, resetting the
/// browse state to follow the active phase again. Uses `try_lock` so a
/// foreground command holding the store can't wedge the loop. Returns whether
/// anything changed. One of `run`'s per-frame phases.
fn sync_todo_snapshot(app: &mut AppState, todo_store: &SharedTodoStore) -> bool {
    let Ok(guard) = todo_store.try_lock() else {
        return false;
    };
    // Only re-clone when the todo list actually changed; the common idle frame
    // leaves it untouched and pays no allocation.
    if guard.todos() == app.todo.as_slice() {
        return false;
    }
    app.todo = guard.todos().to_vec();
    app.activity.work_changed();
    app.plan_run.todo_finished_earlier = false;
    // The model rewrote the list: stop browsing, follow the active phase again,
    // and bring its in-progress item into view at clamp time (resolved once the
    // sidebar size is known).
    app.plan_run.todo_phase_view = None;
    app.scroll.sidebar_follow = true;
    true
}

/// Refresh provider authorization and model completions when session or catalog
/// data changes. Uses `try_lock` so a foreground command already holding
/// the session lock cannot block the event loop and wedge Ctrl+C. Returns
/// whether anything changed. One of `run`'s per-frame phases.
fn refresh_cached_model_choices(
    app: &mut AppState,
    session_store: &Arc<Mutex<SessionStore>>,
    registry: &Arc<ProviderRegistry>,
    model_catalog: &Arc<crate::model_catalog::ModelCatalog>,
    last_model_cache_signature: &mut Option<u64>,
) -> bool {
    let Ok(guard) = session_store.try_lock() else {
        return false;
    };
    let signature = cached_model_signature(&guard, model_catalog);
    if Some(signature) == *last_model_cache_signature {
        return false;
    }
    app.sync_cached_model_choices(&guard, registry, Some(model_catalog));
    *last_model_cache_signature = Some(signature);
    true
}

/// Mirror the frame's run status: publish working/idle into the heartbeat's
/// shared flag (so concurrent sessions see availability without a message
/// round-trip), and mirror the in-flight run's persona for the composer meta
/// line (rendering the pending `Running → Selected` switch instead of silently
/// relabeling a run still executing under its dispatch-time persona). Returns
/// whether the persona changed (a redraw is needed). One of `run`'s per-frame
/// phases.
fn mirror_run_status(
    app: &mut AppState,
    tasks: &TaskController,
    subagents: &crate::subagent::SubagentRegistry,
    busy_flag: &crate::storage::SharedBusyFlag,
) -> bool {
    busy_flag.store(
        app.task_state.is_busy() || tasks.is_busy() || subagents.has_running(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let running_persona = tasks.active_agent_persona().cloned();
    if app.persona.running_persona != running_persona {
        app.persona.running_persona = running_persona;
        return true;
    }
    false
}

/// Snapshot both registries even if /tasks and /subagents were never opened.
async fn prepare_inspection(
    action: &AppAction,
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    subagents: &crate::subagent::SubagentRegistry,
) {
    use crate::tui::{event::TranscriptAction, inspect::Action};
    if matches!(
        action,
        AppAction::Transcript(TranscriptAction::Inspect(Action::Open(_) | Action::Refresh))
    ) {
        app.delegation.subtasks = subagents.list();
        refresh_background_task_list(app, &deps.background_tasks, &deps.terminals).await;
    }
}

/// Handle a terminal mouse event for the frame: clear any pending Ctrl+C prompt,
/// map the event to an action against the current layout, and apply it (opening
/// the context modal with a live preview when that's the mapped action). One of
/// `run`'s terminal-event handlers.
async fn handle_mouse_event(
    mouse: crossterm::event::MouseEvent,
    app: &mut AppState,
    ctrl_c_prompt: &mut Option<CtrlCExitPrompt>,
    terminal: &mut TerminalSession,
    deps: &RuntimeActionDeps,
    tasks: &TaskController,
    subagents: &crate::subagent::SubagentRegistry,
) -> Result<Option<crossterm::event::MouseEvent>> {
    clear_ctrl_c_prompt(app, ctrl_c_prompt);
    let area = terminal.terminal_mut().size()?.into();
    let Some(action) = map_mouse(mouse, app, area) else {
        return Ok(None);
    };
    let selection_scroll_before = selection_auto_scroll_surface(&action)
        .map(|surface| (surface, selection_surface_scroll(app, surface)));
    if matches!(action, AppAction::Context(ContextAction::OpenContextModal)) {
        open_context_modal_with_preview(app, deps.agent.clone(), tasks.is_busy(), true).await;
    } else {
        prepare_inspection(&action, app, deps, subagents).await;
        apply_action_with_task_side_effects(action, app, tasks);
    }
    let progressed = selection_scroll_before
        .is_some_and(|(surface, before)| selection_surface_scroll(app, surface) != before);
    Ok(progressed.then_some(mouse))
}

#[derive(Debug, Clone, Copy)]
enum SelectionAutoScrollSurface {
    Transcript,
    Plan,
}

fn selection_auto_scroll_surface(action: &AppAction) -> Option<SelectionAutoScrollSurface> {
    match action {
        AppAction::Transcript(TranscriptAction::TranscriptDrag { scroll_delta, .. })
            if *scroll_delta != 0 =>
        {
            Some(SelectionAutoScrollSurface::Transcript)
        }
        AppAction::Transcript(TranscriptAction::PlanDrag { scroll_delta, .. })
            if *scroll_delta != 0 =>
        {
            Some(SelectionAutoScrollSurface::Plan)
        }
        _ => None,
    }
}

fn selection_surface_scroll(app: &AppState, surface: SelectionAutoScrollSurface) -> usize {
    match surface {
        SelectionAutoScrollSurface::Transcript => app.current_scroll(),
        SelectionAutoScrollSurface::Plan => usize::from(app.scroll.plan_scroll),
    }
}

#[cfg(test)]
mod selection_auto_scroll_tests {
    use crate::tui::event::TranscriptAction;

    use super::*;
    use crate::tui::app::{PlanPosition, TranscriptPosition};

    #[test]
    fn identifies_only_edge_drag_actions() {
        let transcript_edge = AppAction::Transcript(TranscriptAction::TranscriptDrag {
            position: TranscriptPosition {
                item: 0,
                grapheme: 0,
                width: 80,
            },
            scroll_delta: 1,
        });
        let transcript_in_view = AppAction::Transcript(TranscriptAction::TranscriptDrag {
            position: TranscriptPosition {
                item: 0,
                grapheme: 0,
                width: 80,
            },
            scroll_delta: 0,
        });
        let plan_edge = AppAction::Transcript(TranscriptAction::PlanDrag {
            position: PlanPosition {
                line: 0,
                grapheme: 0,
                width: 80,
            },
            scroll_delta: -1,
        });

        assert!(matches!(
            selection_auto_scroll_surface(&transcript_edge),
            Some(SelectionAutoScrollSurface::Transcript)
        ));
        assert!(selection_auto_scroll_surface(&transcript_in_view).is_none());
        assert!(matches!(
            selection_auto_scroll_surface(&plan_edge),
            Some(SelectionAutoScrollSurface::Plan)
        ));
    }
}

/// Handle a bracketed-paste event for the frame: route it to the active modal's
/// paste path, recover a clipboard image when an empty paste arrives over the
/// composer (some terminals send that for image-only clipboards), or insert the
/// text into the composer. One of `run`'s terminal-event handlers.
fn handle_paste_event(
    text: String,
    app: &mut AppState,
    ctrl_c_prompt: &mut Option<CtrlCExitPrompt>,
    registry: &Arc<ProviderRegistry>,
    model_catalog: &Arc<crate::model_catalog::ModelCatalog>,
) {
    clear_ctrl_c_prompt(app, ctrl_c_prompt);
    if matches!(
        app.modal,
        Some(ModalKind::Detail(
            crate::tui::event::DetailModal::ApiKeyPrompt { .. }
        ))
    ) {
        app.reduce(AppAction::Picker(PickerAction::ApiKeyInputPaste(text)));
    } else if matches!(
        app.modal,
        Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::LocalModelWizard { .. }
        ))
    ) {
        app.reduce(AppAction::Picker(PickerAction::LocalModelWizard(
            crate::tui::event::LocalModelWizardAction::Paste(text),
        )));
    } else if matches!(
        app.modal,
        Some(ModalKind::Wizard(
            crate::tui::event::WizardModal::AgentComposer { .. }
        ))
    ) {
        app.reduce(AppAction::Picker(PickerAction::AgentComposer(
            crate::tui::event::AgentComposerAction::Paste(text),
        )));
    } else if let Some(modal) = &mut app.modal {
        use crate::tui::event::{DetailModal, PickerModal};
        use crate::tui::filter::Edit;
        use crate::tui::session_picker::BrowserAction;

        // A pasted line belongs only to a visible, active filter. Never let
        // the rest of the paste reach shortcuts or the composer underneath.
        if app.modal_ui.decision_obscured {
            return;
        }
        if let Some(crate::tui::event::PendingConfirmation::Denial { explanation, .. }) =
            &app.modal_ui.confirmation
        {
            // A partial paste could reverse the user's instruction. Accept
            // a complete single line or leave the previous text untouched.
            if !crate::interaction::valid_single_line_reply(&text)
                || text.len() + explanation.text.len() > crate::interaction::MAX_TEXT_ANSWER_BYTES
            {
                app.set_copy_notice(
                    format!(
                        "Use one line up to {} bytes.",
                        crate::interaction::MAX_TEXT_ANSWER_BYTES
                    ),
                    crate::tui::app::CopyNoticeKind::Error,
                );
            } else if let Some(kind) = crate::redact::first_secret(&text) {
                app.set_copy_notice(
                    format!("Refused paste: looks like a live {}.", kind.label()),
                    crate::tui::app::CopyNoticeKind::Error,
                );
            } else {
                app.reduce(AppAction::Modal(ModalAction::DenialEdit(Edit::Paste(text))));
            }
            return;
        }
        match modal {
            ModalKind::Detail(DetailModal::Inspect(state)) => state.paste(&text),
            ModalKind::Detail(DetailModal::ToolDetail { .. })
                if app.modal_ui.tool_find.is_some() =>
            {
                app.reduce(crate::tui::tool_find::Action::Edit(Edit::Paste(text)).into());
            }
            ModalKind::Detail(DetailModal::SavedSearch(query)) => {
                query.edit(Edit::Paste(text));
            }
            ModalKind::Detail(DetailModal::CommandHelp) => {
                app.reduce(AppAction::Modal(ModalAction::FilterHelp(Edit::Paste(text))));
            }
            ModalKind::Detail(DetailModal::QuestionPrompt { options, .. })
                if options.is_empty() || app.modal_ui.question_mode.editing() =>
            {
                // A partial note could reverse the intended answer.
                if app.modal_ui.question_mode.editing()
                    && (!crate::interaction::valid_single_line_reply(&text)
                        || text.len() + app.modal_ui.question_answer.1.text.len()
                            > crate::interaction::MAX_TEXT_ANSWER_BYTES)
                {
                    app.set_copy_notice(
                        format!(
                            "Use one line up to {} bytes.",
                            crate::interaction::MAX_TEXT_ANSWER_BYTES
                        ),
                        crate::tui::app::CopyNoticeKind::Error,
                    );
                } else if let Some(kind) = crate::redact::first_secret(&text) {
                    app.set_copy_notice(
                        format!("Refused paste: looks like a live {}.", kind.label()),
                        crate::tui::app::CopyNoticeKind::Error,
                    );
                } else {
                    app.reduce(AppAction::Modal(ModalAction::QuestionEdit(Edit::Paste(
                        text,
                    ))));
                }
            }
            ModalKind::Picker(PickerModal::Finish(form)) if form.editing() => {
                form.input(crate::tui::finish::FinishInput::Text(
                    crate::tui::finish::TextInput(Edit::Paste(text)),
                ));
            }
            ModalKind::Picker(PickerModal::PromptHistory { .. }) => {
                if crate::redact::first_secret(&text).is_none() {
                    app.reduce(AppAction::Picker(PickerAction::EditPromptFilter(
                        Edit::Paste(text),
                    )));
                }
            }
            ModalKind::Picker(PickerModal::SessionPicker(picker)) if picker.editing() => {
                let edit = BrowserAction::Change(Edit::Paste(text));
                app.reduce(AppAction::Picker(PickerAction::SessionBrowse(edit)));
            }
            _ => {}
        }
    } else if !app.scroll.composer_hidden {
        // Only a visible composer may receive an unclaimed paste.
        if matches!(app.focus, Focus::Input) && text.trim().is_empty() {
            // Some terminals send an empty bracketed paste for a clipboard image.
            crate::tui::runtime_actions::paste_from_clipboard(app, registry, Some(model_catalog));
        } else {
            app.reduce(AppAction::Input(InputAction::PasteText(text)));
        }
    }
}

/// Replace the active foreground turn only after Enter has queued a message.
/// The newest queued message becomes the steer; the current composer draft is
/// never submitted by Escape. Detached subagents keep running.
fn steer_active_run(app: &mut AppState, tasks: &TaskController) -> bool {
    if !matches!(app.task_state, TaskState::Running) {
        return false;
    }

    let Some(queued_id) = app.last_queued_input().map(|queued| queued.id) else {
        return false;
    };
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::PromoteQueuedInputToSteer { id: queued_id },
    )));

    tasks.interrupt_foreground();
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Cancelling,
    )));
    push_transient_notice(
        app,
        "Steering with all queued messages; background subagents continue",
    );
    true
}

/// Reap a completed task without dispatching its successor in the same frame.
///
/// `spawn_agent_task` sends `AgentFinished` before its join handle completes,
/// but the event-loop can observe the completed handle before it drains that
/// event. Starting queued work here would let the old completion event land on
/// the replacement run and reset its UI state to idle. The next frame drains
/// runtime events first and only then uses the normal idle dispatch path.
async fn reap_finished_task(app: &mut AppState, tasks: &mut TaskController) -> bool {
    if tasks.poll_finished().await.is_none() {
        return false;
    }
    if matches!(app.task_state, TaskState::Cancelling) {
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Interrupted)));
    }
    app.mark_run_finished(Instant::now());
    true
}

/// Each Ctrl+C performs one step. Stop work, arm exit, then confirm.
/// Returns true only on confirmation, when the caller should leave the loop.
fn handle_ctrl_c(
    app: &mut AppState,
    tasks: &mut TaskController,
    ctrl_c_prompt: &mut Option<CtrlCExitPrompt>,
    subagents: &crate::subagent::SubagentRegistry,
    runner: Option<&crate::tool::SubagentRunner>,
) -> bool {
    let now = Instant::now();
    let has_running_subagents = subagents.has_active_detached();
    // Esc promotes the last entry and takes all older entries with it. The
    // old run can already be idle before that replacement starts.
    let pending_steer = app
        .queue
        .queued_inputs
        .iter()
        .rposition(|input| input.delivery == FollowUpDelivery::Steer);
    let has_pending_work = has_running_subagents || pending_steer.is_some();
    match next_ctrl_c_action(app.task_state, has_pending_work, *ctrl_c_prompt, now) {
        CtrlCAction::ConfirmExit => {
            tracing::info!(
                task_state = ?app.task_state,
                "ctrl+c: exit confirmed; breaking run loop"
            );
            tasks.abort();
            clear_ctrl_c_prompt(app, ctrl_c_prompt);
            app.clear_run_timer();
            app.reduce(AppAction::Core(CoreAction::SetTaskState(
                TaskState::Exiting,
            )));
            return true;
        }
        action @ (CtrlCAction::CancelRun | CtrlCAction::CancelShell) => {
            let queued_ids = app.queued_input_ids();
            if !queued_ids.is_empty() {
                let restore = app
                    .resources
                    .keys
                    .label(crate::tui::keymap::bindings::KeyAction::RestoreMessage);
                push_command_message(
                    app,
                    CommandOutputKind::Status,
                    &format!(
                        "{} unsent · {restore} to restore the latest available draft.",
                        queued_ids.len()
                    ),
                );
            }
            if let Err(err) = tasks.cancel_agent_messages(&queued_ids) {
                app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Error(err))));
            }
            app.interrupt_queued_input();
            tasks.cancel();
            tracing::info!("ctrl+c: cancelling running task");
            // A shell command keeps its state until it reports back, so it
            // never marks the session's last agent run as interrupted.
            if action == CtrlCAction::CancelRun {
                app.reduce(AppAction::Core(CoreAction::SetTaskState(
                    TaskState::Cancelling,
                )));
            }
            set_ctrl_c_prompt(app, ctrl_c_prompt, CtrlCExitPromptKind::Cancelling, now);
        }
        CtrlCAction::CancelPending => {
            tasks.cancel();
            if let Some(last) = pending_steer {
                app.interrupt_queued_prefix(last + 1);
                let restore = app
                    .resources
                    .keys
                    .label(crate::tui::keymap::bindings::KeyAction::RestoreMessage);
                app.set_session_toast(format!(
                    "Steering cancelled. Press {restore} to restore the latest unsent draft."
                ));
            }
            if has_running_subagents && let Some(runner) = runner {
                runner.cancel_all_running();
            }
            tracing::info!("ctrl+c: cancelling pending work");
            set_ctrl_c_prompt(app, ctrl_c_prompt, CtrlCExitPromptKind::Cancelling, now);
        }
        CtrlCAction::CancelCommand => {
            tasks.abort();
            // Invalidate any command spawned on a raw `tokio::spawn`
            // (auth/model/local-model): `abort` doesn't reach those, so bump the
            // generation to drop their late, stale `CommandFinished` instead of
            // letting it flip provider/model after we go idle.
            app.invalidate_pending_commands();
            app.clear_run_timer();
            app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
            clear_ctrl_c_prompt(app, ctrl_c_prompt);
        }
        CtrlCAction::ArmExit => {
            tracing::info!(task_state = ?app.task_state, "ctrl+c: armed exit prompt");
            set_ctrl_c_prompt(app, ctrl_c_prompt, CtrlCExitPromptKind::Exit, now);
        }
    }
    false
}

/// The terminal submit path: a leading-`/` runs as a command task, otherwise the
/// composer content starts an agent run (after a vision gate that rejects images
/// on a non-vision model). Returns `true` only when the vision gate aborted (the
/// caller `continue`s and skips the completion poll); `false` when a run or
/// command started and the frame should fall through to `poll_finished`.
/// Extracted from `run`'s Submit handling via the `RuntimeActionDeps` bundle.
async fn submit_and_start_run(
    resolved: ResolvedSubmission,
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: Arc<RuntimeActionDeps>,
    repo_map: &mut RepoMapInjector,
) -> bool {
    if app.queue.waiting_for_peer.is_some() {
        if let Some(peer_bus) = deps.peer_bus.as_ref()
            && let Err(err) = peer_bus.cancel_own_wake_subscriptions().await
        {
            tracing::warn!(%err, "failed to cancel peer wait before a new turn");
        }
        app.queue.waiting_for_peer = None;
    }
    if let Some(wait) = app.queue.waiting_for_background_work.take()
        && let Some(session_id) = *deps.active_session_id.lock().await
        && let Err(err) = deps
            .storage
            .cancel_background_wakes(session_id, wait.requester_generation)
            .await
    {
        tracing::warn!(%err, "failed to cancel background-work wait before a new turn");
    }
    let ResolvedSubmission {
        route,
        content: mut submission,
    } = resolved;
    let (source, input) = match &route {
        SubmissionRoute::Composer(input) => (SubmissionSource::Composer, input.as_str()),
        SubmissionRoute::Queue(input) => (SubmissionSource::Queue, input.as_str()),
        SubmissionRoute::CustomPrompt | SubmissionRoute::LaunchPrompt => {
            (SubmissionSource::Composer, submission.display_text.trim())
        }
        SubmissionRoute::SplitGoal => {
            app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
            app.plan_run.split_goal = true;
            let command = submission.display_text.trim();
            let goal = command.strip_prefix("/batch").unwrap_or(command);
            (SubmissionSource::Composer, goal.trim())
        }
    };
    let typed = matches!(route, SubmissionRoute::Composer(_));
    if typed && take_safe_plan_start_confirmation(app, input) {
        let plan_exists = !deps.plan_store.lock().await.is_empty() || !app.plan.is_empty();
        if plan_exists {
            app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
                input.to_string(),
            )));
        }
        if plan_exists && app.plan_run.split_goal {
            run_plan_in_parallel(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                deps.plan_store.clone(),
            )
            .await;
            return false;
        }
        if plan_exists {
            let _ = implement_plan_with_context(
                app,
                tasks,
                deps.agent.clone(),
                deps.sink.clone(),
                deps.todo_store.clone(),
                deps.plan_store.clone(),
                crate::agent::PlanContextMode::Clean,
            )
            .await;
            return false;
        }
    }
    if typed && input.starts_with('/') {
        app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
        app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
            input.to_string(),
        )));
        app.reduce(AppAction::Core(CoreAction::SetTaskState(
            TaskState::Command,
        )));
        let command_deps = CommandTaskDeps {
            agent: deps.agent.clone(),
            session_store: deps.session_store.clone(),
            project_root: deps.project_root.to_path_buf(),
            registry: deps.registry.clone(),
            model_catalog: deps.model_catalog.clone(),
            storage: Some(deps.storage.clone()),
            credential_persistence: app.credential_persistence,
            active_mode: app.persona.active_persona.builtin(),
        };
        if let Err(err) =
            tasks.start_command(input.to_string(), app.command_generation(), command_deps)
        {
            app.reduce(AppAction::Core(CoreAction::Runtime(
                RuntimeEvent::TaskPanicked(err),
            )));
        }
        return false;
    }
    // Vision gate: an attached image on a model that can't see images aborts the
    // submit and leaves the composer intact rather than silently dropping it.
    if submission.input.has_images()
        && !crate::model_resolution::model_supports_vision(
            &deps.registry,
            Some(&deps.model_catalog),
            &app.provider,
            &app.model,
        )
    {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "This model can't see images — remove the [Image N] chip or switch models.",
        );
        return true;
    }
    // Plan view routes prompts to the planning agent; the agent view talks to the
    // coding agent.
    let persona = app.persona.active_persona.clone();
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    // The transcript (and recall history) get the paste-expanded text — the chat
    // shows what was pasted, not the `[Text N]` placeholder. The compact `input`
    // keeps labeling the status line.
    let transcript_text = submission.transcript_text.trim().to_string();
    submission.input.checkpoint_position = Some(
        app.transcript
            .iter()
            .filter(|item| item.counts_toward_checkpoint())
            .count(),
    );
    app.record_submission(source, transcript_text.clone());
    let phase = app.active_mode().run_status_label();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        format!("{phase}: {}", summarize_input(input)),
    ))));
    // Never use expanded attachments as a fallback title. Wait for the
    // outcome so rejected prompts don't become the saved session name.
    app.activity.pending_title = app
        .session
        .summary
        .trim()
        .is_empty()
        .then(|| derive_chat_title(input))
        .flatten();
    sync_agent_self_review_mode(app.modes.self_review_mode, &deps.agent).await;
    if let Some(report) = repo_map.apply_before_turn(&deps.agent).await {
        app.latest_context_report = Some(report);
    }
    let pr_files = app
        .repair
        .as_ref()
        .filter(|repair| Some(repair.session) == app.session.id)
        .map(|repair| &repair.paths);
    tasks.set_repair_scope(&deps.project_root, pr_files);
    if let Err(err) = tasks.start_agent_run(
        deps.agent.clone(),
        submission.input,
        deps.sink.clone(),
        persona,
    ) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
    }
    false
}

async fn session_budget_usage_for_alert(
    agent: &Arc<tokio::sync::Mutex<crate::agent::Agent>>,
    tasks: &TaskController,
) -> crate::run_budget::SessionBudgetUsage {
    let active_run_ms = tasks
        .reconcile_session_activity()
        .await
        .ok()
        .flatten()
        .map_or(0, |activity| activity.active_run_ms);
    agent
        .lock()
        .await
        .session_budget_usage()
        .with_session_wall_ms(active_run_ms)
}

/// What the active run is charging right now, for the header beside the timer.
///
/// Compute and waiting are reported separately and only when non-zero. The run
/// timer beside it is wall time, and the whole point of showing this is that the
/// two clocks disagree exactly while a permission prompt or a question is open:
/// wall keeps moving, compute stands still, waiting grows.
fn session_clock_label(snapshot: Option<crate::timing::TimingSnapshot>) -> Option<String> {
    let snapshot = snapshot?;
    let compute_ms = u64::try_from(snapshot.active_compute_ms.max(0)).unwrap_or(0);
    let waiting_ms = u64::try_from(snapshot.waiting_ms.max(0)).unwrap_or(0);
    if compute_ms == 0 && waiting_ms == 0 {
        return None;
    }
    let clock =
        |ms: u64| crate::tui::app::AppState::format_elapsed_label(Duration::from_millis(ms));
    Some(match (compute_ms, waiting_ms) {
        (0, waiting) => format!("wait {}", clock(waiting)),
        (compute, 0) => format!("compute {}", clock(compute)),
        (compute, waiting) => format!("compute {} · wait {}", clock(compute), clock(waiting)),
    })
}

fn compact_command_dispatches_model_work(input: &str) -> bool {
    let mut parts = input.split_whitespace();
    if parts.next() != Some("/compact") {
        return false;
    }
    !parts.any(|argument| matches!(argument, "preview" | "deterministic" | "offline"))
}

fn submitted_input_dispatches_model_work(input: &str) -> bool {
    if matches!(
        crate::goal::GoalCommand::parse(input),
        Some(crate::goal::GoalCommand::Set(_) | crate::goal::GoalCommand::Resume)
    ) {
        return true;
    }
    if !input.starts_with('/') {
        return true;
    }
    idle_slash_command(input).is_some_and(IdleSlashCommand::dispatches_model_work)
        || compact_command_dispatches_model_work(input)
}

async fn open_budget_warning_if_reached(
    app: &mut AppState,
    tasks: &TaskController,
    agent: &Arc<tokio::sync::Mutex<crate::agent::Agent>>,
    submission: ResolvedSubmission,
) -> Option<ResolvedSubmission> {
    let usage = session_budget_usage_for_alert(agent, tasks).await;
    if !usage.has_reached_alert() {
        return Some(submission);
    }
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::BudgetWarning {
            submission: Box::new(submission),
            usage,
            cursor: 0,
        },
    ))));
    None
}

fn take_budget_warning_submission(app: &mut AppState) -> Option<ResolvedSubmission> {
    if !matches!(
        app.modal,
        Some(ModalKind::Picker(
            crate::tui::event::PickerModal::BudgetWarning { .. }
        ))
    ) {
        return None;
    }
    let pending = app.modal.take();
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    match pending {
        Some(ModalKind::Picker(crate::tui::event::PickerModal::BudgetWarning {
            submission,
            cursor: 1,
            ..
        })) => Some(*submission),
        _ => None,
    }
}

fn take_safe_plan_start_confirmation(app: &mut AppState, input: &str) -> bool {
    let armed = std::mem::take(&mut app.plan_run.pending_safe_plan_start_confirmation);
    armed
        && matches!(
            input.trim().to_ascii_lowercase().as_str(),
            "go" | "continue"
        )
}

fn provider_selection_to_persist(
    app: &AppState,
    event: &RuntimeEvent,
) -> Option<ProviderRunSelection> {
    let RuntimeEvent::Command(CommandEvent::Finished(command)) = event else {
        return None;
    };
    let CommandOutcomeEvent::Applied {
        generation,
        provider,
        ..
    } = command.as_ref();
    if generation.is_some_and(|generation| generation != app.command_generation()) {
        return None;
    }
    // Explicit model switches publish the committed selection before the
    // command outcome. Other commands can still change provider settings.
    provider
        .as_deref()
        .filter(|selection| {
            selection.provider != app.provider
                || selection.model != app.model
                || selection.reasoning != app.reasoning
        })
        .cloned()
}

/// Whether prompts can reach the selected provider. Unknown providers are left
/// to the run itself, which explains the problem.
fn active_provider_connected(
    app: &AppState,
    session: &SessionStore,
    registry: &ProviderRegistry,
) -> bool {
    registry
        .get(&app.provider)
        .is_none_or(|factory| factory.is_authorized(session.session(&app.provider)))
}

/// Keep a task in the composer while the selected provider cannot take it, and
/// open the list that connects one. Returns whether the task was held.
async fn hold_until_connected(
    app: &mut AppState,
    submission: &ResolvedSubmission,
    deps: &RuntimeActionDeps,
) -> bool {
    if matches!(&submission.route, SubmissionRoute::Composer(input) if input.starts_with('/')) {
        return false;
    }
    let providers = {
        let session = deps.session_store.lock().await;
        if active_provider_connected(app, &session, &deps.registry) {
            return false;
        }
        crate::commands::authorize_provider_choices(&deps.registry, &session)
    };
    if providers.iter().any(|provider| provider.authorized) {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Choose a connected model. Your task is sent right after.",
        );
        open_cached_model_picker(
            app,
            deps.session_store.clone(),
            deps.registry.clone(),
            deps.model_catalog.clone(),
        )
        .await;
    } else {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Connect a provider. Your task is sent right after.",
        );
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
            crate::tui::event::PickerModal::AuthorizeProviderPicker {
                providers,
                query: String::new(),
                cursor: 0,
                offset: Default::default(),
            },
        ))));
    }
    app.onboarding.send_when_connected = app.modal.is_some();
    true
}

/// Consume a first message only when setup has actually finished. Dismissing
/// setup or editing the draft leaves it for the user to submit manually.
fn take_launch_prompt(app: &mut AppState, tasks: &TaskController, session: SessionId) -> bool {
    if app.modal.is_some() || !matches!(app.task_state, TaskState::Idle) || tasks.is_busy() {
        return false;
    }
    app.onboarding.launch_in.take() == Some(session)
        && app.onboarding.first_run_step.is_none()
        && app.is_launch_prompt()
}

/// Once nothing is open or running, a held task is either ready to send or
/// goes back to being a draft. Returns whether to submit the composer.
fn send_held_task(
    app: &mut AppState,
    tasks: &TaskController,
    session_store: &Arc<Mutex<SessionStore>>,
    registry: &ProviderRegistry,
) -> bool {
    if !app.onboarding.send_when_connected
        || app.modal.is_some()
        || !matches!(app.task_state, TaskState::Idle)
        || tasks.is_busy()
    {
        return false;
    }
    let Ok(session) = session_store.try_lock() else {
        return false;
    };
    app.onboarding.send_when_connected = false;
    active_provider_connected(app, &session, registry)
}

/// The first provider is connected: show what the project may do.
async fn continue_first_run(
    app: &mut AppState,
    registry: &ProviderRegistry,
    session_store: &Arc<Mutex<SessionStore>>,
) {
    use crate::onboarding::FirstRunStep;
    if app.onboarding.first_run_step != Some(FirstRunStep::Provider) || app.modal.is_some() {
        return;
    }
    let connected = {
        let session = session_store.lock().await;
        registry.all().iter().any(|factory| {
            let provider_id = factory.metadata().id.as_ref();
            factory.is_authorized(session.session(provider_id))
        })
    };
    if connected {
        crate::tui::runtime_actions::open_first_run_step(app, FirstRunStep::Safety);
    }
}

fn runtime_event_is_stale_command(app: &AppState, event: &RuntimeEvent) -> bool {
    let outcome = match event {
        RuntimeEvent::Command(CommandEvent::Finished(outcome))
        | RuntimeEvent::Command(CommandEvent::CatalogReloaded { outcome, .. }) => outcome,
        _ => return false,
    };
    let CommandOutcomeEvent::Applied { generation, .. } = outcome.as_ref();
    generation.is_some_and(|generation| generation != app.command_generation())
}

async fn persist_provider_selection(
    storage: &Storage,
    session_id: SessionId,
    selection: Option<ProviderRunSelection>,
) {
    let Some(selection) = selection else {
        return;
    };
    if let Err(err) = storage
        .set_session_run_selection(
            session_id,
            &selection.provider,
            &selection.model,
            selection.reasoning,
        )
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            provider = %selection.provider,
            model = %selection.model,
            error = %err,
            "failed to persist active session model selection"
        );
    }
}

/// Build the repository map on a blocking thread (tree walk + tree-sitter) and
/// hand it back through `runtime_sender` so startup is never blocked on it. A
/// non-empty map arrives as `WorkspaceEvent::RepoMapReady`; an empty map (no Rust
/// sources) or a build failure is silently dropped from the event path.
///
/// The returned watch resolves to `Some` for *every* outcome — empty maps and
/// failures included — so [`RepoMapInjector::apply_before_turn`]'s bounded
/// first-turn wait returns as soon as the build settles instead of timing out
/// on repos that have no map.
fn spawn_repo_map_build(
    project_root: std::path::PathBuf,
    runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
) -> tokio::sync::watch::Receiver<Option<String>> {
    let (map_sender, map_watch) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        if let Err(panic) = std::panic::AssertUnwindSafe(async {
            match tokio::task::spawn_blocking(move || crate::tool::build_repo_map(&project_root))
                .await
            {
                Ok(map) => {
                    let _ = map_sender.send(Some(map.clone()));
                    if !map.is_empty() {
                        let _ = runtime_sender
                            .send(RuntimeEvent::Workspace(WorkspaceEvent::RepoMapReady(map)));
                    }
                }
                Err(err) => {
                    let _ = map_sender.send(Some(String::new()));
                    tracing::warn!(error = %err, "repo map build task failed");
                }
            }
        })
        .catch_unwind()
        .await
        {
            tracing::error!(?panic, "repo map build panicked");
        }
    });
    map_watch
}

/// Hands the async-built repo map to the agent. The map is stashed from
/// `WorkspaceEvent::RepoMapReady` and normally applied from the per-frame idle
/// poll; turn-start sites drain it deterministically so a ready map lands in
/// the cacheable prefix *before* the request that could cache it, instead of
/// shifting the prefix between turns.
struct RepoMapInjector {
    /// Map stashed from `WorkspaceEvent::RepoMapReady` until the agent is free.
    pending: Option<String>,
    /// Resolves to `Some` when the async build settles (see
    /// [`spawn_repo_map_build`]).
    watch: tokio::sync::watch::Receiver<Option<String>>,
    /// The bounded build-wait runs once, on the first turn-start only.
    first_turn_wait_done: bool,
    /// Set once a non-empty map reached the agent; later calls skip the
    /// re-apply (and its map clone) that `set_repo_map` would no-op anyway.
    applied: bool,
}

impl RepoMapInjector {
    fn new(watch: tokio::sync::watch::Receiver<Option<String>>) -> Self {
        Self {
            pending: None,
            watch,
            first_turn_wait_done: false,
            applied: false,
        }
    }

    /// Stash a map from `WorkspaceEvent::RepoMapReady`; applied below via
    /// try_lock so a running turn never blocks the loop on the agent mutex.
    fn stash(&mut self, map: String) {
        self.pending = Some(map);
    }

    /// Per-frame idle site: inject a stashed map as soon as the agent is free.
    /// `try_lock` so a running turn never stalls the loop; the per-frame poll
    /// (≤50ms) retries on the next tick when the lock is contended. Returns a
    /// fresh context report when the map was applied.
    fn try_apply_when_idle(
        &mut self,
        agent: &Arc<Mutex<Agent>>,
    ) -> Option<crate::agent::ContextReport> {
        self.pending.as_ref()?;
        let Ok(mut guard) = agent.try_lock() else {
            return None;
        };
        let map = self.pending.take()?;
        guard.set_repo_map(map);
        self.applied = true;
        Some(guard.context_report())
    }

    /// Turn-start site: apply whatever map is ready before the run task takes
    /// the agent. On the very first turn only, bound-wait for a still-running
    /// build (`REPO_MAP_FIRST_TURN_WAIT`); when the build is slower than that,
    /// proceed without the map. Callers run at idle, so awaiting the agent
    /// lock is immediate. Returns a fresh context report when the map was
    /// applied.
    async fn apply_before_turn(
        &mut self,
        agent: &Arc<Mutex<Agent>>,
    ) -> Option<crate::agent::ContextReport> {
        if self.applied {
            return None;
        }
        if !self.first_turn_wait_done {
            self.first_turn_wait_done = true;
            if self.watch.borrow().is_none() {
                let _ = tokio::time::timeout(
                    REPO_MAP_FIRST_TURN_WAIT,
                    self.watch.wait_for(|map| map.is_some()),
                )
                .await;
            }
        }
        let map = self
            .pending
            .take()
            .or_else(|| self.watch.borrow().clone().filter(|map| !map.is_empty()))?;
        let mut guard = agent.lock().await;
        guard.set_repo_map(map);
        self.applied = true;
        Some(guard.context_report())
    }
}

/// Poll the current git branch on an interval and push *changes* back through
/// `runtime_sender` as `WorkspaceEvent::BranchChanged`. The branch is read once at
/// startup, but the user can `git checkout`/`switch` from another terminal mid
/// session — without this, the header would show a stale branch for the rest of
/// the run. `git_branch()` is a blocking `Command`, so each poll runs on the
/// blocking pool to keep the async runtime free. An unchanged branch emits
/// nothing; the task ends when the receiver is gone (app shutting down).
fn spawn_branch_watcher(
    project_root: std::path::PathBuf,
    initial: Option<String>,
    runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
    spawns: &mut tokio::task::JoinSet<()>,
) {
    spawns.spawn(async move {
        let mut current = initial;
        let mut ticker = tokio::time::interval(BRANCH_REFRESH_INTERVAL);
        // The first tick fires immediately; drop it so the first real poll
        // happens one interval after startup (the branch is already known).
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let root = project_root.clone();
            let next = match tokio::task::spawn_blocking(move || git_branch(&root)).await {
                Ok(branch) => branch,
                Err(err) => {
                    tracing::warn!(error = %err, "branch watcher poll failed");
                    continue;
                }
            };
            if next != current {
                current = next.clone();
                if runtime_sender
                    .send(RuntimeEvent::Workspace(WorkspaceEvent::BranchChanged(next)))
                    .is_err()
                {
                    break;
                }
            }
        }
    });
}

/// Poll the shared store for inter-agent messages addressed to this session
/// and emit them as [`PeerEvent::MessagesArrived`]. The claim
/// is exactly-once (`delivered_ui_at_ms` guard), so a message renders a single
/// blue chat message no matter how pollers race. Interval matches the branch
/// watcher; ends when the receiver is gone.
/// Sweep verdict for this session's pending waits (pure, unit-tested): which
/// waited-on targets can no longer fire their wake and must be expired.
/// A target *missing* from the live-peer set (crashed or exited without
/// firing) expires immediately. A target *present but idle* two consecutive
/// ticks expires too — an idle target has no run whose end could fire the
/// wake (it parked itself, or its fire was lost); this is also what breaks
/// 3+-party wake cycles, since a parked session heartbeats idle. The two-tick
/// debounce absorbs the run-finished → done-notice-claimed race. A working
/// target resets its counter.
fn expired_wake_targets(
    waiting_on: &[crate::storage::SessionId],
    live_working: &std::collections::HashMap<crate::storage::SessionId, bool>,
    idle_ticks: &mut std::collections::HashMap<crate::storage::SessionId, u8>,
) -> Vec<crate::storage::SessionId> {
    // Waits that resolved on their own (fired, or expired elsewhere) must not
    // leave stale counters behind.
    idle_ticks.retain(|target, _| waiting_on.contains(target));
    let mut expired = Vec::new();
    for target in waiting_on {
        match live_working.get(target) {
            None => {
                idle_ticks.remove(target);
                expired.push(*target);
            }
            Some(true) => {
                idle_ticks.remove(target);
            }
            Some(false) => {
                let ticks = idle_ticks.entry(*target).or_insert(0);
                *ticks += 1;
                if *ticks >= 2 {
                    idle_ticks.remove(target);
                    expired.push(*target);
                }
            }
        }
    }
    expired
}

fn spawn_peer_watcher(
    peer_bus: Arc<crate::peer::PeerBus>,
    runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
    spawns: &mut tokio::task::JoinSet<()>,
) {
    const PEER_POLL_INTERVAL: Duration = Duration::from_secs(2);
    spawns.spawn(async move {
        let mut ticker = tokio::time::interval(PEER_POLL_INTERVAL);
        ticker.tick().await;
        // Last overview snapshot, so `PeersChanged` fires only on an actual
        // change (branch-watcher discipline) — an idle heartbeat every tick
        // must not repaint the `/peers` view.
        let mut last_overview: Option<Vec<crate::peer::PeerOverview>> = None;
        // Last parked-inbox count, so the composer badge only repaints on an
        // actual change.
        let mut last_pending: Option<usize> = None;
        // Consecutive idle observations per waited-on target (the sweep's
        // two-tick debounce state).
        let mut idle_ticks: std::collections::HashMap<crate::storage::SessionId, u8> =
            std::collections::HashMap::new();
        loop {
            ticker.tick().await;
            if runtime_sender.is_closed() {
                break;
            }
            // Stranded-waiter sweep: expire waits whose target can no longer
            // fire them, *before* the inbox claim so the synthesized done
            // notice is delivered on this same tick.
            match peer_bus.wake_relationships().await {
                Ok(relationships) if !relationships.waiting_on.is_empty() => {
                    let live_working = match peer_bus.live_peers().await {
                        Ok(peers) => peers
                            .into_iter()
                            .map(|peer| (peer.id, peer.working))
                            .collect(),
                        Err(err) => {
                            tracing::debug!(
                                error = %format!("{err:#}"),
                                "peer liveness read failed; skipping wake sweep"
                            );
                            continue;
                        }
                    };
                    for target in expired_wake_targets(
                        &relationships.waiting_on,
                        &live_working,
                        &mut idle_ticks,
                    ) {
                        match peer_bus.expire_wake_subscription(target).await {
                            Ok(true) => {
                                tracing::info!(%target, "expired unfireable peer wake");
                            }
                            Ok(false) => {}
                            Err(err) => {
                                tracing::debug!(
                                    error = %format!("{err:#}"),
                                    %target,
                                    "peer wake expiry failed"
                                );
                            }
                        }
                    }
                }
                Ok(_) => idle_ticks.clear(),
                Err(err) => {
                    tracing::debug!(%err, "wake relationship read failed");
                }
            }
            match peer_bus.claim_ui_undelivered().await {
                Ok(messages) if !messages.is_empty() => {
                    if runtime_sender
                        .send(RuntimeEvent::Peer(PeerEvent::MessagesArrived(messages)))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(%err, "peer watcher poll failed");
                }
            }
            // Presence snapshot for the `/peers` view.
            if let Ok(overview) = peer_bus.overview().await
                && last_overview.as_ref() != Some(&overview)
            {
                last_overview = Some(overview.clone());
                if runtime_sender
                    .send(RuntimeEvent::Peer(PeerEvent::OverviewChanged(overview)))
                    .is_err()
                {
                    break;
                }
            }
            // Parked-inbox badge: messages that arrived but await injection on
            // the next turn. Drops back to 0 once a turn drains them.
            if let Ok(pending) = peer_bus.pending_inbox_count().await {
                let pending = pending.max(0) as usize;
                if last_pending != Some(pending) {
                    last_pending = Some(pending);
                    if runtime_sender
                        .send(RuntimeEvent::Peer(PeerEvent::InboxChanged(pending)))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
}

/// Whether a due peer wake may pass the policy brakes (pure, unit-tested).
/// A *solicited* wake — the arming batch carried a done notice, which only
/// ever exists for a park this session entered itself via `wake_when_done` —
/// resumes in-flight work rather than starting new work, so it bypasses the
/// autonomy gate, the hop cap (enforced at subscription creation instead;
/// refusing here would strand an already-parked waiter forever), and the
/// wake budget (parks bound it naturally). Every tool call after the resume
/// is still approval-gated. Unsolicited wakes keep every brake.
fn peer_wake_gate_allows(solicited: bool, approval: crate::tool::ApprovalLevel, hop: i64) -> bool {
    solicited
        || (approval >= crate::tool::ApprovalLevel::Balanced && hop < crate::peer::MAX_PEER_HOPS)
}

fn peer_wake_authority(
    messages: &[crate::storage::PeerMessage],
    waiting_for_peer: Option<crate::agent::PeerWait>,
) -> Option<(i64, bool)> {
    let hop = messages.iter().map(|message| message.hop_count).max()?;
    let solicited = waiting_for_peer.is_some_and(|wait| {
        messages.iter().any(|message| {
            message.kind == crate::storage::PeerMessageKind::DoneNotice
                && message.from_session_id == wait.session_id
                && message.wake_subscription_id == Some(wait.subscription_id)
        })
    });
    // A done notice is automatic-wake authority only for the exact current
    // subscription. Never downgrade a stale completion into an unsolicited wake.
    if messages
        .iter()
        .any(|message| message.kind == crate::storage::PeerMessageKind::DoneNotice)
        && !solicited
    {
        return None;
    }
    Some((hop, solicited))
}

fn update_peer_wait_recheck(
    pending: &mut Option<PendingPeerWaitRecheck>,
    event: &RuntimeEvent,
    now: Instant,
) {
    match event {
        RuntimeEvent::Run(RunEvent::Finished(Ok(crate::tui::event::AgentRunOutcome::Waiting(
            crate::agent::WaitReason::Peer(wait),
        )))) => *pending = Some(PendingPeerWaitRecheck::new(*wait, now)),
        RuntimeEvent::Run(RunEvent::Started) | RuntimeEvent::Run(RunEvent::Finished(_)) => {
            *pending = None
        }
        _ => {}
    }
}

async fn maybe_recheck_peer_wait(
    pending: &mut Option<PendingPeerWaitRecheck>,
    app: &AppState,
    tasks: &TaskController,
    peer_bus: &Arc<crate::peer::PeerBus>,
) {
    let Some(recheck) = *pending else {
        return;
    };
    if app.queue.waiting_for_peer != Some(recheck.wait)
        || app.task_state.is_busy()
        || tasks.is_busy()
    {
        *pending = None;
        return;
    }
    if Instant::now() < recheck.deadline {
        return;
    }

    match peer_bus.recheck_wake_subscription(recheck.wait).await {
        Ok(true) => {
            *pending = None;
            tracing::info!(
                target = %recheck.wait.session_id,
                subscription_id = recheck.wait.subscription_id,
                "resuming peer wait for periodic recheck"
            );
        }
        Ok(false) => *pending = None,
        Err(err) => {
            tracing::debug!(
                error = %format!("{err:#}"),
                target = %recheck.wait.session_id,
                subscription_id = recheck.wait.subscription_id,
                "peer wake recheck failed"
            );
        }
    }
}

/// Start a turn on the idle agent because peer messages arrived,
/// mirroring [`maybe_start_background_wake`] with the anti-loop brakes on top:
/// the policy gate ([`peer_wake_gate_allows`]), the actionable-inbox re-check
/// (never start a turn with nothing left to inject), and — for unsolicited
/// wakes — the rolling-hour wake budget.
async fn maybe_start_peer_wake(
    pending_peer_wake: &mut Option<PendingPeerWake>,
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    peer_bus: &Arc<crate::peer::PeerBus>,
) -> bool {
    let Some(deadline) = pending_peer_wake.as_ref().map(|pending| pending.deadline) else {
        return false;
    };
    if Instant::now() < deadline {
        return false;
    }
    // A busy agent keeps the wake pending: the loop-top injection already
    // delivers the messages into the running turn, and the arming stays live
    // in case that turn ends before the claim happens.
    if app.task_state.is_busy() || tasks.is_busy() {
        return false;
    }

    let message_ids = pending_peer_wake
        .as_ref()
        .map(PendingPeerWake::message_ids)
        .unwrap_or_default();
    let durable_messages = match peer_bus.pending_agent_messages_by_id(&message_ids).await {
        Ok(messages) => messages,
        Err(err) => {
            tracing::debug!(%err, "peer wake inbox read failed");
            return false;
        }
    };
    if durable_messages.is_empty() {
        *pending_peer_wake = None;
        return false;
    }
    let Some((pending_hop, solicited)) =
        peer_wake_authority(&durable_messages, app.queue.waiting_for_peer)
    else {
        *pending_peer_wake = None;
        return false;
    };
    if !peer_wake_gate_allows(solicited, app.modes.approval_level, pending_hop) {
        *pending_peer_wake = None;
        return false;
    }
    if !agent.lock().await.goal.automatic_work_allowed().await {
        return false;
    }
    if !solicited && !peer_bus.try_consume_wake_slot() {
        *pending_peer_wake = None;
        return false;
    }

    *pending_peer_wake = None;
    if !solicited
        && app.queue.waiting_for_peer.is_some()
        && let Err(err) = peer_bus.cancel_own_wake_subscriptions().await
    {
        tracing::warn!(%err, "failed to cancel peer wait before an unrelated peer wake");
    }
    app.queue.waiting_for_peer = None;
    peer_bus.begin_turn(crate::peer::TurnOrigin::PeerWake { hop: pending_hop });
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(Instant::now());
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        "Peer messages arrived; resuming agent".to_string(),
    ))));
    // Resume under the session's live persona (see the background-wake site):
    // a hardcoded Coding here would flip a plan-view session into a mutating
    // coding run on a mere peer message.
    if let Err(err) = tasks.start_agent_resume(agent, sink, app.active_mode()) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
    }
    true
}

/// Handles a `/clear` or `/new` rotation needs besides the app state.
#[derive(Clone, Copy)]
struct SessionRotationDeps<'a> {
    storage: &'a Storage,
    active_session_id: &'a SharedActiveSessionId,
    project_root: &'a Path,
    plan_store: &'a SharedPlanStore,
    agent: &'a Arc<Mutex<Agent>>,
}

/// If `command` clears the transcript (`/clear`, `/new`), flush the outgoing
/// session's dirty app snapshots, clear the plan, rotate to a fresh persisted
/// session, and reset the snapshot signatures. Shared by the top-of-loop
/// `CommandFinished` handling and the `CatalogReloaded`-derived `CommandFinished`
/// so neither path can clear the in-app transcript without also rotating the
/// persisted session — otherwise a `clear_transcript: true` catalog-reload
/// outcome would strand the outgoing session's edits.
async fn rotate_persisted_session_on_clear(
    command: &mut CommandOutcomeEvent,
    tasks: &TaskController,
    rotation: SessionRotationDeps<'_>,
    app: &mut AppState,
    current_session_id: &mut SessionId,
    persisted_signatures: &mut PersistedSnapshotSignatures,
) {
    let SessionRotationDeps {
        storage,
        active_session_id,
        project_root,
        plan_store,
        agent,
    } = rotation;
    let CommandOutcomeEvent::Applied {
        clear_transcript,
        messages,
        context_report,
        provider,
        ..
    } = command;
    if !*clear_transcript {
        return;
    }
    // A failed command still needs normal generation and idle handling, but
    // must not clear the transcript or announce success in the reducer.
    let mut reject = |app: &mut AppState, error| {
        *clear_transcript = false;
        messages.clear();
        *provider = None;
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Error(error))));
    };
    if tasks.session_activity_is_active().await {
        reject(
            app,
            UiError::new(
                "Session still active",
                "Wait for running subagents to finish or cancel them before rotating the session.",
            ),
        );
        return;
    }

    let mut agent_guard = agent.lock().await;
    let Ok(boundary) = persist_before_session_rotation(
        storage,
        *current_session_id,
        app,
        &mut agent_guard,
        persisted_signatures,
    )
    .await
    else {
        reject(app, UiError::session_save_failed());
        return;
    };
    match rotate_persisted_session(
        storage,
        *current_session_id,
        project_root,
        app,
        boundary.as_ref(),
        None,
    )
    .await
    {
        Ok((next_id, cache_key)) => {
            clear_canvas_plan(app, plan_store).await;
            *current_session_id = next_id;
            // Rotation already published the heartbeat and attached recovery.
            *active_session_id.lock().await = Some(next_id);
            install_rotated_agent(&mut agent_guard, storage, next_id, &cache_key).await;
            *context_report = Some(Box::new(agent_guard.context_report()));
            drop(agent_guard);
            if let Ok(Some(active_session_summary)) = storage.session_summary(next_id).await {
                app.set_session_identity(
                    next_id,
                    active_session_summary.name,
                    active_session_summary.summary,
                );
            } else {
                app.clear_session_identity();
            }
            refresh_session_completion_choices(app, storage, project_root, next_id).await;
            persisted_signatures.reset_to(
                &app.transcript
                    .iter()
                    .map(crate::protocol::TranscriptItem::from)
                    .collect::<Vec<_>>(),
                &app.plan,
                &app.todo,
            );
        }
        Err(_) => reject(app, UiError::session_save_failed()),
    }
}

/// Read-only/shared handles [`drain_runtime_events_for_frame`] needs but never
/// reassigns, grouped so the call site isn't fourteen positional arguments.
/// One agent-lock boundary (command completion / turn end — the lock is free
/// again): apply any prompt-index refreshes deferred by `/skills` and
/// `/agents` edits made while a run held the lock, then re-read the status-bar
/// mirrors.
async fn sync_agent_state_at_lock_boundary(app: &mut AppState, agent: &Arc<Mutex<Agent>>) {
    let mut agent = agent.lock().await;
    if app.resources.skills_index_refresh_pending {
        app.resources.skills_index_refresh_pending = false;
        agent.refresh_skills_index();
    }
    if app.resources.agents_index_refresh_pending {
        app.resources.agents_index_refresh_pending = false;
        agent.refresh_agents_index();
    }
    app.refresh_agent_mirrors(&agent);
}

struct RuntimeEventDrainDeps<'a> {
    storage: &'a Storage,
    agent: &'a Arc<Mutex<Agent>>,
    active_session_id: &'a SharedActiveSessionId,
    project_root: &'a Path,
    plan_store: &'a SharedPlanStore,
    session_store: &'a Arc<Mutex<SessionStore>>,
    background_tasks: &'a Arc<BackgroundTaskRegistry>,
    terminals: &'a Arc<TerminalRegistry>,
    peer_bus: &'a Arc<crate::peer::PeerBus>,
    memory: &'a Option<Arc<crate::memory::MemoryService>>,
}

impl<'a> RuntimeEventDrainDeps<'a> {
    fn rotation(&self) -> SessionRotationDeps<'a> {
        SessionRotationDeps {
            storage: self.storage,
            active_session_id: self.active_session_id,
            project_root: self.project_root,
            plan_store: self.plan_store,
            agent: self.agent,
        }
    }
}

/// Mutable loop state bundled for [`drain_runtime_events_for_frame`].
struct RuntimeDrainState<'a> {
    ui_receiver: &'a mut mpsc::UnboundedReceiver<UiEvent>,
    deferred_ui_event: &'a mut Option<UiEvent>,
    current_session_id: &'a mut SessionId,
    persisted_signatures: &'a mut PersistedSnapshotSignatures,
    model_catalog: &'a mut Arc<crate::model_catalog::ModelCatalog>,
    registry: &'a mut Arc<ProviderRegistry>,
    last_model_cache_signature: &'a mut Option<u64>,
    pending_peer_wake: &'a mut Option<PendingPeerWake>,
    pending_peer_wait_recheck: &'a mut Option<PendingPeerWaitRecheck>,
    repo_map: &'a mut RepoMapInjector,
    background_spawns: &'a mut tokio::task::JoinSet<()>,
}

/// Drain every `RuntimeEvent` enqueued so far this frame. Each event either
/// short-circuits with its own side effect (repo-map ready, a peer message,
/// a catalog reload) or falls through to the generic `Runtime` reducer path.
/// A `CatalogReloaded` outcome additionally routes through the same
/// clear/rotate handling as a bare `CommandFinished`, so `/clear`'s
/// session rotation can never be skipped depending on which path produced it.
async fn drain_runtime_events_for_frame(
    runtime_receiver: &mut mpsc::UnboundedReceiver<RuntimeEvent>,
    app: &mut AppState,
    tasks: &TaskController,
    state: RuntimeDrainState<'_>,
    deps: RuntimeEventDrainDeps<'_>,
) -> bool {
    let mut changed = false;
    while let Ok(mut event) = runtime_receiver.try_recv() {
        // Cancellation invalidates only the matching command generation. Peer,
        // background, and other runtime events remain queued and are handled.
        if runtime_event_is_stale_command(app, &event) {
            continue;
        }
        let command_finished = matches!(
            event,
            RuntimeEvent::Command(CommandEvent::Finished(_) | CommandEvent::CatalogReloaded { .. })
        );
        update_peer_wait_recheck(state.pending_peer_wait_recheck, &event, Instant::now());
        changed = true;
        // /clear and /new reset the conversation and rotate to a fresh
        // persisted session; the plan canvas belongs to it.
        if let RuntimeEvent::Command(CommandEvent::Finished(command)) = &mut event {
            rotate_persisted_session_on_clear(
                command,
                tasks,
                deps.rotation(),
                app,
                state.current_session_id,
                state.persisted_signatures,
            )
            .await;
        }
        if matches!(event, RuntimeEvent::Run(RunEvent::Started)) {
            // The task controller opens the durable active-time segment before
            // invoking the agent, so timeout selection sees canonical usage.
            continue;
        }
        if let RuntimeEvent::Workspace(WorkspaceEvent::RepoMapReady(map)) = event {
            state.repo_map.stash(map);
            continue;
        }
        if let RuntimeEvent::Peer(event) = event {
            apply_peer_event(app, event, deps.memory, state.pending_peer_wake);
            continue;
        }
        if let RuntimeEvent::Run(RunEvent::Finished(result)) = &event {
            // Completion travels on a separate channel. Never reconcile running
            // tools or close the group ahead of their already queued results.
            let files = flush_finished_run_output(app, state.ui_receiver, state.deferred_ui_event);
            record_changed_files(deps.storage, *state.current_session_id, files);
            if let Some(title) = app.activity.pending_title.take()
                && (result.is_ok()
                    || matches!(result, Err(error) if error.title == UiError::AFTER_TOOLS))
            {
                maybe_seed_session_title(app, deps.storage, title).await;
            }
            // Wake-on-done: this session's run just finished; if
            // no queued input immediately continues the work, notify every
            // subscriber. Single-shot claims make a double fire impossible.
            if app.queue.queued_inputs.is_empty() {
                let bus = deps.peer_bus.clone();
                state.background_spawns.spawn(async move {
                    match bus.fire_own_wake_subscriptions().await {
                        Ok(requesters) if !requesters.is_empty() => {
                            tracing::debug!(
                                count = requesters.len(),
                                "fired peer wake subscriptions"
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::debug!(%err, "wake-subscription firing failed");
                        }
                    }
                });
            }
            // Fall through: AgentFinished still drives the normal reducer path.
        }
        if matches!(event, RuntimeEvent::Run(RunEvent::ShellFinished(_))) {
            // Same channel order as a run: show the result, then go idle.
            flush_finished_run_output(app, state.ui_receiver, state.deferred_ui_event);
        }
        let refresh_after_task_removal = matches!(
            event,
            RuntimeEvent::Command(CommandEvent::BackgroundTaskRemovalFinished { .. })
        );
        if let RuntimeEvent::Command(CommandEvent::CatalogReloaded {
            model_catalog: next_model_catalog,
            registry: next_registry,
            outcome,
        }) = event
        {
            *state.model_catalog = next_model_catalog;
            *state.registry = next_registry;
            *state.last_model_cache_signature = None;
            refresh_cached_model_choices(
                app,
                deps.session_store,
                state.registry,
                state.model_catalog,
                state.last_model_cache_signature,
            );
            let mut event = RuntimeEvent::Command(CommandEvent::Finished(outcome));
            // A catalog-reload outcome that clears the transcript must rotate
            // the persisted session on the same path as a bare
            // CommandFinished — otherwise it would clear the in-app transcript
            // without flushing/rotating and strand the outgoing edits.
            if let RuntimeEvent::Command(CommandEvent::Finished(command)) = &mut event {
                rotate_persisted_session_on_clear(
                    command,
                    tasks,
                    deps.rotation(),
                    app,
                    state.current_session_id,
                    state.persisted_signatures,
                )
                .await;
            }
            let provider_selection = provider_selection_to_persist(app, &event);
            app.reduce(AppAction::Core(CoreAction::Runtime(event)));
            sync_agent_state_at_lock_boundary(app, deps.agent).await;
            persist_provider_selection(deps.storage, *state.current_session_id, provider_selection)
                .await;
            if command_finished {
                continue_first_run(app, state.registry, deps.session_store).await;
            }
            continue;
        }
        let provider_selection = provider_selection_to_persist(app, &event);
        // Command completion and turn end are the two moments agent-owned
        // state can have changed behind the mirrors' back.
        let sync_mirrors = matches!(
            event,
            RuntimeEvent::Command(CommandEvent::Finished(_))
                | RuntimeEvent::Run(RunEvent::Finished(_) | RunEvent::ShellFinished(_))
        );
        app.reduce(AppAction::Core(CoreAction::Runtime(event)));
        if sync_mirrors {
            sync_agent_state_at_lock_boundary(app, deps.agent).await;
        }
        persist_provider_selection(deps.storage, *state.current_session_id, provider_selection)
            .await;
        if command_finished {
            continue_first_run(app, state.registry, deps.session_store).await;
        }
        if refresh_after_task_removal && app.is_task_list_open() {
            refresh_background_task_list(app, deps.background_tasks, deps.terminals).await;
        }
    }
    changed
}

fn apply_peer_event(
    app: &mut AppState,
    event: PeerEvent,
    memory: &Option<Arc<crate::memory::MemoryService>>,
    pending_peer_wake: &mut Option<PendingPeerWake>,
) {
    match event {
        PeerEvent::MessagesArrived(messages) => {
            // Inter-agent chat: each claimed message renders as
            // a blue incoming message in the conversation flow. Agent-side
            // injection is a separate claim at the loop top of the next
            // turn, so display never blocks on the agent.
            //
            // A wake_request FYI ("peer parked waiting on you; no reply
            // needed") renders and injects but never *arms* a wake — starting
            // a turn just to read it would spend the peer turn the ask/ack
            // protocol exists to avoid. A done notice marks the wake
            // *solicited*: it resumes a park this session entered itself, so
            // the gate brakes don't apply (see peer_wake_gate_allows).
            let wake_worthy_messages = messages
                .iter()
                .filter(|message| {
                    !matches!(
                        message.kind,
                        crate::storage::PeerMessageKind::WakeRequest
                            | crate::storage::PeerMessageKind::MemoryRefresh
                    )
                })
                .map(|delivery| delivery.message.clone())
                .collect::<Vec<_>>();
            for delivery in messages {
                if delivery.message.kind == crate::storage::PeerMessageKind::MemoryRefresh {
                    if let Some(memory) = memory {
                        memory.apply_refresh(delivery.message.id);
                        if let Some(ModalKind::Manager(
                            crate::tui::event::ManagerModal::MemoryManager { rows, cursor },
                        )) = app.modal.as_mut()
                        {
                            let selected = rows
                                .get(*cursor)
                                .map(|entry| (entry.tier, entry.name.clone()));
                            *rows = memory.store().entries();
                            *cursor = selected
                                .and_then(|(tier, name)| {
                                    rows.iter()
                                        .position(|entry| entry.tier == tier && entry.name == name)
                                })
                                .unwrap_or(0)
                                .min(rows.len().saturating_sub(1));
                        }
                    }
                    app.queue
                        .pending_peer_delivery_receipts
                        .insert(delivery.message.id, delivery.receipt);
                    continue;
                }
                let mut text = delivery.message.body;
                crate::redact::redact_in_place(&mut text);
                app.reduce(AppAction::Core(CoreAction::PeerMessage {
                    source_message_id: Some(delivery.message.id),
                    delivery_receipt: Some(delivery.receipt),
                    session_id: delivery.message.from_session_id.as_i64(),
                    outgoing: false,
                    text,
                }));
            }
            if !wake_worthy_messages.is_empty() {
                // Arm the gated auto-wake: the debounce gives a
                // burst of messages one wake instead of several.
                if let Some(pending) = pending_peer_wake.as_mut() {
                    pending.merge(wake_worthy_messages);
                } else {
                    *pending_peer_wake = PendingPeerWake::from_messages(wake_worthy_messages);
                }
            }
        }
        PeerEvent::OverviewChanged(peers) => {
            // Live-refresh the `/peers` view if it is open.
            if app.is_peer_list_open() {
                app.reduce(AppAction::Modal(ModalAction::RefreshPeerList { peers }));
            }
        }
        PeerEvent::InboxChanged(count) => {
            // Surface the parked-inbox badge in the composer meta line.
            app.reduce(AppAction::Core(CoreAction::PeerInboxChanged { count }));
        }
    }
}

/// Starts the long-lived background watchers and one-shot startup tasks.
/// None of them block the first frame; failures are logged and non-fatal.
fn spawn_startup_background_tasks(
    project_root: &std::path::Path,
    branch: &Option<String>,
    peer_bus: &Arc<crate::peer::PeerBus>,
    storage: &crate::storage::Storage,
    update_config: &crate::config::UpdateConfig,
    runtime_sender: &mpsc::UnboundedSender<RuntimeEvent>,
    background_spawns: &mut tokio::task::JoinSet<()>,
) {
    // Keep the header's branch label in sync with `git checkout`/`switch` made
    // outside the app; the initial value was read once into `branch` above.
    spawn_branch_watcher(
        project_root.to_path_buf(),
        branch.clone(),
        runtime_sender.clone(),
        background_spawns,
    );
    // Inter-agent message watcher: claims inbound messages every
    // couple of seconds and surfaces them as blue chat messages.
    spawn_peer_watcher(peer_bus.clone(), runtime_sender.clone(), background_spawns);
    // Boot-time retention for the message bus; failures are non-fatal.
    {
        let storage = storage.clone();
        background_spawns.spawn(async move {
            if let Err(err) = storage.purge_stale_peer_state().await {
                tracing::debug!(%err, "peer message purge failed");
            }
        });
    }
    // Native self-update: check for a newer signed release in the background
    // and surface at most one composer-meta notice. Startup is never blocked
    // and failures stay silent (debug log only). The config clone outlives the
    // block so `/update` reuses it without taking the agent lock.
    {
        let bonsai_home = storage.home_dir().to_path_buf();
        let update_config = update_config.clone();
        let update_sender = runtime_sender.clone();
        background_spawns.spawn(async move {
            let outcome = crate::update::run_startup_update(&bonsai_home, &update_config).await;
            tracing::debug!(?outcome, "startup self-update finished");
            if let Some(notice) = crate::update::startup_notice(&outcome) {
                let _ = update_sender.send(RuntimeEvent::Update(UpdateEvent::Notice(notice)));
            }
        });
    }
}

/// Persisted preferences and onboarding state read before the first frame.
struct StartupSettings {
    credential_persistence: crate::session::CredentialPersistence,
    first_run_step: Option<crate::onboarding::FirstRunStep>,
    serenity_mode: bool,
    vim_mode: bool,
    support_log_enabled: bool,
    history_cleanup: crate::storage::HistoryCleanup,
}

async fn load_startup_settings(
    storage: &crate::storage::Storage,
    session_store: &Arc<Mutex<SessionStore>>,
    registry: &ProviderRegistry,
) -> Result<StartupSettings> {
    let credential_persistence_preference = storage.credential_persistence().await?;
    let credential_persistence = credential_persistence_preference.unwrap_or_default();
    let first_run_progress = storage.first_run_progress().await?;
    let has_authorized_provider = {
        let session = session_store.lock().await;
        registry.all().iter().any(|factory| {
            let provider_id = factory.metadata().id.as_ref();
            factory.is_authorized(session.session(provider_id))
        })
    };
    let first_run_step = crate::onboarding::initial_step(
        first_run_progress,
        credential_persistence_preference.is_some(),
        has_authorized_provider,
    );
    if first_run_step.is_some() {
        storage
            .mark_first_run_checkpoint(crate::onboarding::FirstRunCheckpoint::Started)
            .await?;
    }
    // Presentation preference, restored before the first frame like the
    // theme; a read failure degrades to the normal view rather than failing
    // startup.
    let serenity_mode = storage.serenity_mode().await.unwrap_or(false);
    let vim_mode = storage.vim_mode().await.unwrap_or(false);
    // Arm the opt-in lifecycle log as early as possible: the tracing layer is
    // already installed, so flipping the gate is all "enabled" means.
    let support_log_enabled = storage.support_log_enabled().await.unwrap_or(false);
    let history_cleanup = storage.history_cleanup().await.unwrap_or_default();
    crate::logging::set_support_log_enabled(support_log_enabled);
    Ok(StartupSettings {
        credential_persistence,
        first_run_step,
        serenity_mode,
        vim_mode,
        support_log_enabled,
        history_cleanup,
    })
}

/// Surfaces keyring recovery and config diagnostics once, up front.
async fn push_startup_notices(
    app: &mut AppState,
    registry: &ProviderRegistry,
    session_store: &Arc<Mutex<SessionStore>>,
    agent: &Arc<Mutex<Agent>>,
) {
    if let Some(notice) = keyring_recovery_notice(registry, &*session_store.lock().await) {
        push_command_message(app, CommandOutputKind::Status, &notice);
    }

    // Config diagnostics: a broken `.bonsai/config.toml` entry never
    // fails startup, but it must not fail *silently* either — surface it once,
    // up front, alongside the pointer to `/config validate` for detail.
    let config_diagnostics = agent.lock().await.config().diagnostics.clone();
    if !config_diagnostics.is_empty() {
        let lines: Vec<String> = config_diagnostics.iter().map(ToString::to_string).collect();
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!(
                "config: {} diagnostic(s) — see /config validate\n{}",
                lines.len(),
                lines.join("\n")
            ),
        );
    }
}

pub(super) async fn run(runtime: TuiRuntime) -> Result<Option<SessionId>> {
    let mut startup = crate::startup::StartupTimer::new("tui-surface");
    let TuiRuntime {
        mut agent,
        add_dirs,
        workspace_trust,
        run_budget,
        run_session,
        session_store,
        registry,
        todo_store,
        plan_store,
        interaction_rx,
        interaction,
        storage,
        model_catalog,
        resume,
        active_session_id,
        background_tasks,
        terminals,
        background_wakes,
        subagents,
        subagent_model_overrides,
        permissions,
        domain_permissions,
        peer_bus,
        commands,
        project_root,
        session_project_root,
        recovery_id,
        issue,
        prompt,
        accessibility,
    } = runtime;
    #[cfg(unix)]
    let tty_hangup_watch = TtyHangupWatch::open();
    #[cfg(unix)]
    let watchdog = tty_hangup_watch.spawn_watchdog_thread();
    let terminal = TerminalSession::enter(accessibility.screen_reader)?;
    #[cfg(unix)]
    let _ = watchdog.send(TTY_WATCHDOG_INTERVAL);
    startup.record("terminal_setup");
    let cwd = session_project_root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "workspace".to_string());
    let branch = git_branch(&project_root);
    let path_search = match crate::tui::path_search::PathSearch::start(project_root.clone()) {
        Ok(search) => Some(search),
        Err(err) => {
            tracing::warn!(error = %err, "failed to initialize fff path completion");
            None
        }
    };

    // Restore the persisted theme before the first frame renders.
    let theme = {
        let session_store = session_store.lock().await;
        session_store.theme.clone()
    };
    if !theme.is_empty() {
        crate::tui::theme::set_theme(&theme);
    }

    let (ui_sender, ui_receiver) = mpsc::unbounded_channel();
    let (runtime_sender, runtime_receiver) = mpsc::unbounded_channel();
    let mut background_spawns = tokio::task::JoinSet::new();
    // Build the repository map off the startup path: a large repo's tree walk
    // must never block the first frame. It is injected into the agent's context
    // via `WorkspaceEvent::RepoMapReady` once ready.
    let repo_map_watch = spawn_repo_map_build(project_root.clone(), runtime_sender.clone());
    let update_config = agent.config().update.clone();
    spawn_startup_background_tasks(
        &project_root,
        &branch,
        &peer_bus,
        &storage,
        &update_config,
        &runtime_sender,
        &mut background_spawns,
    );
    let StartupSettings {
        credential_persistence,
        first_run_step,
        serenity_mode,
        vim_mode,
        support_log_enabled,
        history_cleanup,
    } = load_startup_settings(&storage, &session_store, &registry).await?;
    let mut app = {
        let guard = session_store.lock().await;
        let provider = guard.current_kind_id().to_string();
        let model = guard.current_session().model.clone();
        let reasoning = guard.current_session().reasoning;
        let session_file = SessionStore::path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|err| format!("<unavailable: {err:#}>"));
        let authorized_provider_ids = registry
            .all()
            .iter()
            .filter_map(|factory| {
                let id = factory.metadata().id.as_ref();
                factory.is_authorized(guard.session(id)).then_some(id)
            })
            .collect::<Vec<_>>()
            .join(",");
        tracing::info!(
            provider = %provider,
            model = %model,
            session_file = %session_file,
            authorized_provider_ids = %authorized_provider_ids,
            provider_state = %guard.provider_state_summary(),
            "starting TUI with persisted provider"
        );
        let mut app = AppState::new(&provider, model, cwd, branch);
        app.reasoning = reasoning;
        app.modes.serenity_mode = serenity_mode;
        let configured = agent.config().vim_mode;
        app.modes.vim_mode_configured = configured.is_some();
        app.composer.set_vim(configured.unwrap_or(vim_mode));
        app.modes.support_log_enabled = support_log_enabled;
        app.modes.history_cleanup = history_cleanup;
        app.modes.reduced_motion = accessibility.reduced_motion;
        app.modes.screen_reader_mode = accessibility.screen_reader;
        // Seed the copy-mode flag from the terminal's real capture state (off in
        // screen-reader mode, on otherwise); the loop reconciles the two after
        // every toggle from here on.
        app.modes.mouse_capture = terminal.mouse_capture();
        app.run_budget = run_budget;
        app.credential_persistence = credential_persistence;
        if let Some(form) = app.auth_form_mut() {
            form.credential_persistence = credential_persistence;
        }
        trust::bind_resources(&mut app, &agent, commands, subagent_model_overrides);
        app
    };
    // Canonicalized so it matches the resolved absolute paths tools emit, letting
    // tool cards render project paths root-relative (`src/foo.rs`).
    app.workspace.project_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.clone());
    if let Some(path_search) = path_search {
        app.set_path_search(path_search);
    }
    let mut current_session_id = {
        let guard = session_store.lock().await;
        storage
            .start_lifecycle_session(
                &session_project_root,
                guard.current_kind_id(),
                &guard.current_session().model,
                guard.current_session().reasoning,
            )
            .await?
    };
    let conversation_cache_key = storage.conversation_cache_key(current_session_id).await?;
    let goal_service = agent.goal.clone();
    goal_service
        .bind(storage.clone(), current_session_id)
        .await?;
    agent.set_conversation_cache_key(&conversation_cache_key);
    agent.set_execution_lane(crate::agent::ExecutionLane::parent(
        current_session_id.to_string(),
    ));
    // Correlates this process's log file (keyed by pid + start-millis) with
    // the DB session id, so `bonsai.db` forensics and log tailing meet.
    tracing::info!(
        target: "bonsai::session",
        session_id = %current_session_id,
        "session attached to this process log"
    );
    storage
        .register_peer_execution_root(current_session_id, &app.workspace.project_root)
        .await?;
    crate::storage::activate_session_heartbeat(&storage, &active_session_id, current_session_id)
        .await?;
    // Liveness heartbeat: lets concurrent bonsai processes in this project root
    // tell a live peer session from a crash leftover. The explicit
    // activation above handles the first stamp; this task keeps it fresh. The
    // busy flag (mirrored per frame below) rides along so peers see
    // working vs idle.
    let busy_flag: crate::storage::SharedBusyFlag = Default::default();
    crate::storage::spawn_heartbeat_writer(
        storage.clone(),
        active_session_id.clone(),
        busy_flag.clone(),
    );
    // Now that the new session row exists, promote any leftover `Active` rows for
    // this project to `Interrupted`: those are prior runs that never exited
    // cleanly. A clean quit leaves the prior row `Completed`, so it is skipped
    // here and produces no hint. The new session is excluded by id.
    let interrupted_sessions = match storage
        .promote_active_sessions_to_interrupted(&session_project_root, current_session_id, 5)
        .await
    {
        Ok(sessions) => sessions,
        Err(err) => {
            tracing::warn!(error = %err, "failed to check interrupted sessions");
            Vec::new()
        }
    };
    if let Some(issue) = &issue {
        storage
            .record_session_issue(current_session_id, &issue.address)
            .await?;
        storage
            .seed_session_summary(current_session_id, &issue.title)
            .await?;
        app.composer.draft_issue_request(issue);
        // After a trust question, sending is the user's next step.
        app.onboarding.send_when_connected =
            first_run_step.is_some() || !workspace_trust.needs_prompt();
    }
    set_session_identity_or_default(
        &mut app,
        &storage,
        current_session_id,
        &session_project_root,
    )
    .await;
    refresh_session_completion_choices(
        &mut app,
        &storage,
        &session_project_root,
        current_session_id,
    )
    .await;
    if let Some(recovery_id) = recovery_id.as_ref() {
        if storage
            .recovery_point(recovery_id)
            .await?
            .session_id
            .is_none()
        {
            storage
                .attach_recovery_session(recovery_id, current_session_id)
                .await?;
        }
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Status(format!(
            "Working in a separate copy of the project. Your files change only when you apply it: `bonsai recovery inspect {recovery_id}`."
        )))));
    }
    tracing::info!(
        session_id = %current_session_id,
        database = %storage.db_path().display(),
        "started persisted session"
    );
    let last_model_cache_signature = {
        let guard = session_store.lock().await;
        app.sync_cached_model_choices(&guard, &registry, Some(&model_catalog));
        Some(cached_model_signature(&guard, &model_catalog))
    };
    let yolo_mode = agent.yolo_mode();
    app.modes.approval_level = yolo_mode.level();
    app.sandbox = Some(agent.sandbox());
    app.read_folders = agent.read_folders().clone();
    // Cloned out before the agent disappears behind its mutex: memory UI
    // (busy-path /memory, manager actions) must reach the service without the
    // agent lock, which a running turn holds for its entire duration.
    let memory = agent.memory().cloned();
    // A fresh window has no usage to restore. Warm its local tokenizer on
    // the blocking pool without holding the agent lock across the first frame.
    let initial_tokenizer = resume.is_none().then(|| agent.warm_local_tokenizer());
    let subagent_runner = agent.subagent_runner_handle();
    let agent = Arc::new(Mutex::new(agent));
    let sink: SharedSink = Arc::new(TuiSink {
        sender: ui_sender.clone(),
        completion_evidence: crate::completion_report::CompletionEvidenceCollector::default(),
    });
    let mut tasks = TaskController::new(runtime_sender.clone());
    tasks.set_max_run_duration(run_budget.max_run_duration());
    tasks.configure_session_runtime_budget(
        storage.clone(),
        active_session_id.clone(),
        run_budget.max_session_active_duration(),
        subagents.clone(),
    );
    tasks.set_run_session(run_session);
    // The controller writes timing to storage; the run's ledger lives on this
    // agent. Sharing it is what lets a panicked run still hand over the
    // intervals it opened before the task row goes terminal.
    tasks.set_timing_agent(agent.clone());
    tasks.set_persona_model_deps(crate::tui::task::PersonaModelDeps {
        agent: agent.clone(),
        session_store: session_store.clone(),
        registry: registry.clone(),
        model_catalog: model_catalog.clone(),
        custom_agents: app.resources.custom_agents.clone(),
    });
    let termination_requested = install_termination_signal_handler(&mut background_spawns);
    let background_events = background_tasks.subscribe();
    let terminal_events = terminals.subscribe();
    let background_wake_events = background_wakes.subscribe();
    let pending_background_work_wakes = Vec::new();
    let subagent_events = subagents.subscribe();
    let pending_background_wake: Option<Instant> = None;
    // Peer auto-wake: armed when inbound peer messages arrive while
    // the agent may be idle; carries the highest hop among them for the
    // anti-loop brake.
    let pending_peer_wake: Option<PendingPeerWake> = None;
    let pending_peer_wait_recheck: Option<PendingPeerWaitRecheck> = None;
    // Holds the async-built repo map until the agent is free to take the lock,
    // and drains it deterministically at turn-start sites.
    let repo_map = RepoMapInjector::new(repo_map_watch);
    let ctrl_c_prompt: Option<CtrlCExitPrompt> = None;
    let deferred_ui_event = None;
    let terminal_input = TerminalInput::default();
    let terminal_input_health = TerminalInputHealth::default();
    let next_persistence_flush = Instant::now();
    let redraw_requested = true;
    let next_redraw_at = Instant::now();
    let next_goal_refresh_at = Instant::now();
    let pending_selection_auto_scroll: Option<PendingSelectionAutoScroll> = None;
    // Armed by `sync_plan_store_snapshot` when a planning run edits the canvas,
    // so its finish can snap the plan back to the summary at the top.
    let plan_edited_pending = false;
    let last_active_persona = app.persona.active_persona.clone();
    let mut persisted_signatures = PersistedSnapshotSignatures {
        transcript: transcript_signature(app.transcript.as_slice()),
        plan: plan_signature(&app.plan),
        todo: todo_signature(&app.todo),
        context: 0,
        context_controls: 0,
        usage: 0,
        verification: 0,
        self_review: 0,
        episodes: 0,
        read_folders: 0,
    };
    let pending_snapshot_flush: Option<tokio::task::JoinHandle<PersistenceFlushResult>> = None;
    // Cheap dirty check so an unchanged interval never captures, clones, spawns,
    // or writes (#171). The gate resets itself when the active session rotates.
    let snapshot_flush_gate = SnapshotFlushGate::new(current_session_id);
    let fresh_session = current_session_id;
    if let Some(target) = resume {
        let mut persistence = PersistenceCommandState {
            current_session_id: &mut current_session_id,
            signatures: &mut persisted_signatures,
        };
        let deps = PersistenceCommandDeps {
            storage: &storage,
            agent: agent.clone(),
            memory: memory.clone(),
            session_store: session_store.clone(),
            registry: registry.clone(),
            model_catalog: model_catalog.clone(),
            todo_store: todo_store.clone(),
            plan_store: plan_store.clone(),
            project_root: &session_project_root,
            active_session_id: active_session_id.clone(),
        };
        match target {
            crate::cli::ResumeTarget::Latest => {
                resume_latest_prior_session(
                    &mut app,
                    deps,
                    &mut persistence,
                    "No prior sessions for this project. Starting new session.",
                    OtherCheckout::Refuse,
                )
                .await?;
            }
            crate::cli::ResumeTarget::Session(id) => {
                resume_session(
                    crate::storage::SessionId::from_raw(id),
                    &mut app,
                    deps,
                    &mut persistence,
                )
                .await?;
            }
        }
    } else if !interrupted_sessions.is_empty() {
        // Actionable orientation hint, kept as an ephemeral banner rather than
        // a persisted transcript row so it can't pile up across resumes.
        app.set_session_hint(format_interrupted_sessions(&interrupted_sessions));
    }
    // Only now: a requested session can itself be old enough to remove, and
    // opening it above is what protects it.
    {
        let storage = storage.clone();
        app.composer.begin_prompt_history_load();
        let project = session_project_root.clone();
        let sender = runtime_sender.clone();
        background_spawns.spawn(async move {
            if let Err(err) = storage.clean_up_history().await {
                tracing::debug!(%err, "session cleanup failed");
            }
            let prompts = storage
                .recent_project_prompts(&project)
                .await
                .unwrap_or_else(|err| {
                    tracing::debug!(%err, "prompt history unavailable");
                    Vec::new()
                });
            let _ = sender.send(RuntimeEvent::Workspace(WorkspaceEvent::PromptHistory(
                prompts,
            )));
        });
    }

    push_startup_notices(&mut app, &registry, &session_store, &agent).await;

    // A refused resume leaves the temporary session active. Don't send
    // the user's task into that different conversation.
    if let Some(prompt) = prompt {
        app.composer.set_text(prompt.clone());
        app.onboarding.launch_prompt = Some(prompt);
        if resume.is_none() || current_session_id != fresh_session {
            app.onboarding.launch_in = Some(current_session_id);
        } else {
            push_command_message(
                &mut app,
                CommandOutputKind::Status,
                "No session resumed. Your message is kept as a draft.",
            );
        }
    }

    // Restoring a session clears modals and invalidates outstanding answers
    // from the previous conversation. Ask only after the switch has settled,
    // before allowing release notes to claim an otherwise empty screen.
    let startup_trust = if let Some(step) = first_run_step {
        app.onboarding.workspace_restricted = !workspace_trust.needs_prompt()
            && workspace_trust.state() == crate::workspace_trust::WorkspaceTrust::Restricted;
        crate::tui::runtime_actions::open_first_run_step(&mut app, step);
        None
    } else if workspace_trust.needs_prompt() {
        Some(workspace_trust.prompt_after_startup(interaction.clone(), &session_project_root))
    } else {
        None
    };
    if app.onboarding.launch_prompt.is_none()
        && first_run_step.is_none()
        && !workspace_trust.needs_prompt()
        && app.modal.is_none()
    {
        let releases = crate::whats_new::take_unseen(&storage).await;
        if !releases.is_empty() {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
                crate::tui::event::DetailModal::WhatsNew { releases },
            ))));
        }
    }

    let action_deps = Arc::new(RuntimeActionDeps {
        interaction: interaction.clone(),
        runtime_sender: runtime_sender.clone(),
        agent: agent.clone(),
        memory: memory.clone(),
        yolo_mode: yolo_mode.clone(),
        session_store: session_store.clone(),
        permissions: permissions.clone(),
        domain_permissions: domain_permissions.clone(),
        registry: registry.clone(),
        model_catalog: model_catalog.clone(),
        storage: storage.clone(),
        project_root: project_root.clone(),
        session_project_root: session_project_root.clone(),
        active_session_id: active_session_id.clone(),
        todo_store: todo_store.clone(),
        plan_store: plan_store.clone(),
        sink: sink.clone(),
        background_tasks: background_tasks.clone(),
        terminals: terminals.clone(),
        peer_bus: Some(peer_bus.clone()),
    });
    let mut frame_loop = driver::TuiLoop {
        startup_trust,
        add_dirs,
        action_deps,
        agent,
        session_store,
        registry,
        todo_store,
        plan_store,
        interaction_rx,
        interaction,
        storage,
        model_catalog,
        active_session_id,
        background_tasks,
        terminals,
        subagents,
        subagent_runner,
        peer_bus,
        project_root,
        session_project_root,
        terminal,
        ui_receiver,
        runtime_receiver,
        background_spawns,
        update_config,
        app,
        current_session_id,
        goal_service,
        busy_flag,
        last_model_cache_signature,
        memory,
        sink,
        tasks,
        termination_requested,
        background_events,
        terminal_events,
        background_wake_events,
        pending_background_work_wakes,
        subagent_events,
        pending_background_wake,
        pending_peer_wake,
        pending_peer_wait_recheck,
        repo_map,
        initial_tokenizer,
        ctrl_c_prompt,
        last_typed: None,
        deferred_ui_event,
        terminal_input,
        terminal_input_health,
        #[cfg(unix)]
        tty_hangup_watch,
        next_persistence_flush,
        redraw_requested,
        next_redraw_at,
        next_goal_refresh_at,
        pending_selection_auto_scroll,
        plan_edited_pending,
        last_active_persona,
        persisted_signatures,
        pending_snapshot_flush,
        snapshot_flush_gate,
        attention: crate::tui::attention::AttentionTracker::default(),
        notify: crate::tui::attention::NotifyMode::from_env(),
    };
    let result = frame_loop.drive().await;
    // Once out of the input loop, let the bounded shutdown finish. Killing
    // Bonsai during the TERM grace period would leave its children behind.
    #[cfg(unix)]
    drop(watchdog);
    if result.is_err() {
        // A terminal write can fail before the next hangup check.
        frame_loop.tasks.abort();
        prepare_termination_shutdown(&mut frame_loop.app);
    }
    // A terminal that is going away must not come back in another session.
    let reopen = frame_loop
        .app
        .session
        .reopen
        .filter(|_| !frame_loop.termination_requested.load(Ordering::Relaxed));
    result.and(shutdown_tui(frame_loop).await).map(|()| reopen)
}

/// Seed the current session's title from the user's first prompt when no title
/// exists yet, so the `/sessions` list shows more than the project name. The
/// agent's `set_session_title` tool can still refine it later; this only fills
/// the gap when the agent never sets one (common for non-Claude models).
async fn maybe_seed_session_title(app: &mut AppState, storage: &Storage, title: String) {
    if !app.session.summary.trim().is_empty() {
        return;
    }
    let Some(session_id) = app.session.id else {
        return;
    };
    // A name may have been saved since the prompt was sent. Read back the
    // winner so the header and the session picker always agree.
    if let Err(err) = storage.seed_session_summary(session_id, &title).await {
        tracing::warn!(session_id = %session_id, error = %err, "failed to seed session title");
        return;
    }
    match storage.session_summary(session_id).await {
        Ok(Some(saved)) => app.session.summary = saved.summary,
        Ok(None) => {}
        Err(err) => tracing::warn!(%session_id, %err, "failed to read session title"),
    }
}

fn record_changed_files(storage: &Storage, session_id: SessionId, changed_files: Vec<String>) {
    if !changed_files.is_empty() {
        // Record off the frame path; the upsert is tiny and low-frequency
        // (one batch per finished edit/write tool).
        let storage = storage.clone();
        tokio::spawn(async move {
            if let Err(panic) = std::panic::AssertUnwindSafe(async {
                if let Err(err) = storage
                    .record_session_file_changes(session_id, &changed_files)
                    .await
                {
                    tracing::debug!(%err, "file-change ledger write failed");
                }
            })
            .catch_unwind()
            .await
            {
                tracing::error!(?panic, "file-change ledger write panicked");
            }
        });
    }
}

fn flush_finished_run_output(
    app: &mut AppState,
    receiver: &mut mpsc::UnboundedReceiver<UiEvent>,
    deferred: &mut Option<UiEvent>,
) -> Vec<String> {
    let mut files = Vec::new();
    loop {
        apply_ui_events_for_frame(app, receiver, deferred, &mut files);
        if deferred.is_none() {
            return files;
        }
    }
}

fn apply_ui_events_for_frame(
    app: &mut AppState,
    ui_receiver: &mut mpsc::UnboundedReceiver<UiEvent>,
    deferred_ui_event: &mut Option<UiEvent>,
    changed_files: &mut Vec<String>,
) -> bool {
    // A tool-start is either the per-call `ToolStarted` (headless/recording sinks)
    // or the batched `ToolCallsStarted` the TUI sink emits; match both so the
    // one-frame deferral below fires for the batched path too, not just the
    // (now production-dead) single-call one.
    let is_tool_start = |event: &UiEvent| {
        matches!(
            event,
            UiEvent::ToolStarted { .. } | UiEvent::ToolCallsStarted { .. }
        )
    };
    // Successful edit/write diffs feed the cross-session changed-files ledger
    // so live peers can see what this session touched.
    let collect_changed_file = |event: &UiEvent, changed_files: &mut Vec<String>| match event {
        UiEvent::ToolResult { result, .. }
            if result.status == crate::output::ToolExecutionStatus::Succeeded =>
        {
            if let Some(diff) = result.diff() {
                changed_files.extend(diff.files().map(|file| file.path.clone()));
            }
        }
        UiEvent::WorkspaceChanged { paths } => {
            changed_files.extend(paths.iter().cloned());
        }
        _ => {}
    };
    let mut saw_tool_start = false;
    let mut changed = false;
    if let Some(event) = deferred_ui_event.take() {
        saw_tool_start = is_tool_start(&event);
        collect_changed_file(&event, changed_files);
        app.reduce(AppAction::Core(CoreAction::Agent(event)));
        changed = true;
    }

    while let Ok(event) = ui_receiver.try_recv() {
        let is_tool_start = is_tool_start(&event);
        if saw_tool_start && !is_tool_start {
            *deferred_ui_event = Some(event);
            break;
        }
        collect_changed_file(&event, changed_files);
        app.reduce(AppAction::Core(CoreAction::Agent(event)));
        changed = true;
        saw_tool_start |= is_tool_start;
    }
    changed
}

fn apply_interaction_request(
    app: &mut AppState,
    interaction_rx: &mut mpsc::UnboundedReceiver<InteractionRequest>,
) -> bool {
    if matches!(
        app.modal,
        Some(
            ModalKind::Wizard(crate::tui::event::WizardModal::Onboarding { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::PermissionPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::SandboxEscalationPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::WebDomainPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::ExtensionToolPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::HookTrustPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt { .. })
        )
    ) {
        return false;
    }

    let Ok(request) = interaction_rx.try_recv() else {
        return false;
    };

    match request {
        InteractionRequest::Permission {
            scope,
            request_id,
            command,
            origin,
        } => {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::PermissionPrompt {
                    scope,
                    request_id,
                    command: command.clone(),
                    origin,
                }),
                crate::tui::app::ModalReturn::Caller,
            );
            app.reduce(AppAction::Modal(ModalAction::ResetPermissionToolTimer {
                command,
                at: std::time::Instant::now(),
            }));
        }
        InteractionRequest::SandboxEscalation {
            request_id,
            command,
            origin,
            kind,
        } => {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::SandboxEscalationPrompt {
                    request_id,
                    command,
                    origin,
                    kind,
                }),
                crate::tui::app::ModalReturn::Caller,
            );
        }
        InteractionRequest::WebDomain {
            request_id,
            url,
            host,
            redirected_from,
            origin,
        } => {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::WebDomainPrompt {
                    request_id,
                    url: url.clone(),
                    host,
                    redirected_from,
                    origin,
                }),
                crate::tui::app::ModalReturn::Caller,
            );
            app.reduce(AppAction::Modal(ModalAction::ResetPermissionToolTimer {
                command: url,
                at: std::time::Instant::now(),
            }));
        }
        InteractionRequest::ExtensionTool {
            request_id,
            id,
            server,
            capabilities,
            args_preview,
        } => {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::ExtensionToolPrompt {
                    request_id,
                    id: id.clone(),
                    server,
                    capabilities,
                    args_preview,
                }),
                crate::tui::app::ModalReturn::Caller,
            );
            app.reduce(AppAction::Modal(ModalAction::ResetPermissionToolTimer {
                command: id,
                at: std::time::Instant::now(),
            }));
        }
        InteractionRequest::HookTrust {
            request_id,
            name,
            event,
            action_kind,
            action_preview,
        } => {
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::HookTrustPrompt {
                    request_id,
                    name: name.clone(),
                    event,
                    action_kind,
                    action_preview,
                }),
                crate::tui::app::ModalReturn::Caller,
            );
            app.reduce(AppAction::Modal(ModalAction::ResetPermissionToolTimer {
                command: name,
                at: std::time::Instant::now(),
            }));
        }
        InteractionRequest::Question {
            request_id,
            prompt,
            header,
            options,
            multiple,
            allow_custom,
            origin,
        } => {
            // Multi-select checkboxes open in each option's declared default
            // state, so a review-style question (/bug's section picker) can
            // start with its recommended set checked.
            let selected = options.iter().map(|option| option.preselected).collect();
            app.open_modal(
                ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
                    reveal_cursor: false,
                    request_id,
                    prompt,
                    header,
                    options,
                    multiple,
                    origin,
                    cursor: 0,
                    selected,
                }),
                crate::tui::app::ModalReturn::Caller,
            );
            if !allow_custom {
                app.modal_ui.question_mode = crate::tui::event::QuestionMode::Fixed;
            } else if !app.modal_ui.question_mode.editing() {
                app.modal_ui.question_mode = crate::tui::event::QuestionMode::Choose;
            }
        }
    }
    true
}

fn apply_action_with_task_side_effects(
    action: AppAction,
    app: &mut AppState,
    tasks: &TaskController,
) {
    match action {
        AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelQueuedInput { id },
        )) => {
            if let Err(err) = tasks.cancel_agent_message(id) {
                app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Error(err))));
            }
            app.reduce(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::CancelQueuedInput { id },
            )));
        }
        AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelFocusedQueuedInput,
        )) => {
            if let Some(id) = app.focused_queued_input_id() {
                if let Err(err) = tasks.cancel_agent_message(id) {
                    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Error(err))));
                }
                app.reduce(AppAction::Input(InputAction::Queue(
                    crate::tui::event::QueueAction::CancelQueuedInput { id },
                )));
            }
        }
        AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::WithdrawQueuedInput,
        )) => {
            if let Some(id) = app.last_queued_input().map(|queued| queued.id) {
                if let Err(err) = tasks.cancel_agent_message(id) {
                    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Error(err))));
                }
                app.reduce(AppAction::Input(InputAction::Queue(
                    crate::tui::event::QueueAction::WithdrawQueuedInput,
                )));
            }
        }
        other => app.reduce(other),
    }
}

#[derive(Debug)]
struct DeferredCommandDeps<'a> {
    registry: Arc<ProviderRegistry>,
    model_catalog: Arc<ModelCatalog>,
    storage: Option<&'a crate::storage::Storage>,
}

async fn start_next_deferred_command_if_idle(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    session_store: Arc<Mutex<SessionStore>>,
    project_root: &Path,
    deps: DeferredCommandDeps<'_>,
) -> bool {
    // A confirmed fresh plan must save the current canvas before a deferred
    // command such as `/new-plan` can clear it.
    if !matches!(app.task_state, TaskState::Idle)
        || tasks.is_busy()
        || app.plan_run.pending_start_new_plan
    {
        return false;
    }
    let Some(command) = app.queue.deferred_commands.first().cloned() else {
        return false;
    };

    match command.payload.clone() {
        crate::tui::app::DeferredCommandPayload::SlashCommand => {
            let input = command.input.clone();
            app.reduce(AppAction::Core(CoreAction::SetTaskState(
                TaskState::Command,
            )));
            let command_deps = CommandTaskDeps {
                agent,
                session_store,
                project_root: project_root.to_path_buf(),
                registry: deps.registry,
                model_catalog: deps.model_catalog,
                storage: deps.storage.cloned(),
                credential_persistence: app.credential_persistence,
                active_mode: app.persona.active_persona.builtin(),
            };
            if let Err(err) = tasks.start_command(input, app.command_generation(), command_deps) {
                app.reduce(AppAction::Core(CoreAction::Runtime(
                    RuntimeEvent::TaskPanicked(err),
                )));
                return false;
            }
            app.reduce(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::RemoveDeferredCommand { id: command.id },
            )));
        }
        crate::tui::app::DeferredCommandPayload::ModelSelection(selection) => {
            switch_model_selection(
                selection,
                app,
                agent,
                session_store,
                deps.registry,
                deps.model_catalog,
                tasks.runtime_sender(),
            );
            app.reduce(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::RemoveDeferredCommand { id: command.id },
            )));
        }
    }
    true
}

/// Fold the live todo list's completed items into the plan canvas so completed
/// work survives a halt: `/continue` reseeds todos from the plan's task `done`
/// flags, and without this sync every task of the halted phase — including ones
/// the agent finished — came back pending. Returns the updated plan for the
/// caller's `app.plan` mirror, or `None` when nothing was completed.
async fn fold_completed_todos_into_plan(
    todo_store: &SharedTodoStore,
    plan_store: &SharedPlanStore,
) -> Option<crate::plan::PlanDoc> {
    let completed: Vec<String> = {
        let store = todo_store.lock().await;
        store
            .todos()
            .iter()
            .filter(|item| item.status == crate::todo::TodoStatus::Completed)
            .map(|item| item.content.clone())
            .collect()
    };
    if completed.is_empty() {
        return None;
    }
    let mut plan = plan_store.lock().await;
    let mut editor = plan.edit();
    for content in &completed {
        editor.check_task(content);
    }
    Some(plan.clone())
}

/// After a phased plan's run finishes, advance to the next pending phase or
/// halt. Mirrors `start_pending_queued_run_if_idle`: only acts when truly idle,
/// and is driven from the `poll_finished` site. Returns `true` when it started
/// the next phase's run so the caller skips the queued-run start.
async fn maybe_advance_plan_phase(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    todo_store: SharedTodoStore,
    plan_store: SharedPlanStore,
    repo_map: &mut RepoMapInjector,
) -> bool {
    if !matches!(app.task_state, TaskState::Idle) || tasks.is_busy() {
        return false;
    }
    if matches!(
        app.modal,
        Some(ModalKind::Picker(
            crate::tui::event::PickerModal::BudgetWarning { .. }
        ))
    ) {
        return false;
    }
    let Some(advance) = app.plan_run.phase_advance.take() else {
        return false;
    };
    let Some(execution) = app.plan_run.plan_execution else {
        return false;
    };
    let current = execution.phase_index;

    if matches!(advance, PhaseAdvance::Halt) {
        // Preserve the position: fold the live todo list's completed items back
        // into the plan canvas before halting, so `/continue`'s
        // first-pending-phase scan resumes exactly where work stopped instead
        // of re-running tasks that already finished. Without this a halt at a
        // phase boundary (or mid-phase stop) left every task of the current
        // phase pending on the canvas — observed live as a run that completed
        // and verified its whole final phase, then was told to redo it.
        if let Some(plan) = fold_completed_todos_into_plan(&todo_store, &plan_store).await {
            app.plan = plan;
        }
        app.clear_plan_execution();
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "Phase execution halted — type /continue to resume from the first pending phase."
                .to_string(),
        }));
        return false;
    }

    // Mark the finished phase complete on the shared canvas (and its mirror) so
    // progress persists, then find the next phase that still has pending work.
    let plan = {
        let mut plan = plan_store.lock().await;
        plan.edit().mark_phase_done(current);
        plan.clone()
    };
    app.plan = plan.clone();

    let Some(next) = plan.next_phase_with_pending(Some(current)) else {
        app.clear_plan_execution();
        return false;
    };

    // Seed only the next phase's todos and kick off its run — the phased
    // equivalent of implement_plan's flat handoff.
    let todos = plan.phase_todo_items(next);
    {
        let mut store = todo_store.lock().await;
        if todos.is_empty() {
            store.clear();
        } else {
            store.set_todos(todos.clone());
        }
    }
    app.todo = todos;
    app.plan_run.plan_execution = Some(PlanExecution { phase_index: next });
    // Auto-advance follows the new active phase and scrolls its in-progress
    // item into view, even if the user had been browsing another phase.
    app.plan_run.todo_phase_view = None;
    app.plan_run.resting_todo_phase = None;
    app.scroll.sidebar_follow = true;

    let next_name = plan
        .phases
        .get(next)
        .map(|phase| phase.name.clone())
        .unwrap_or_default();
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        format!("Implementing {next_name}"),
    ))));
    sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
    if let Some(report) = repo_map.apply_before_turn(&agent).await {
        app.latest_context_report = Some(report);
    }
    if let Err(err) = tasks.start_implement_plan_with_context(
        agent,
        plan,
        sink,
        Some(next),
        crate::agent::PlanContextMode::Keep,
    ) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
        app.plan_run.plan_execution = None;
        return false;
    }
    true
}

struct NewPlanContext<'a> {
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    repo_map: &'a mut RepoMapInjector,
    storage: &'a Storage,
    current_session_id: SessionId,
    plan_store: SharedPlanStore,
}

/// Consume a confirmed fresh-plan transition while idle. Saving happens before
/// clearing, so validation or storage failures leave the previous canvas and
/// coding persona intact; the deferred continuation is then discarded.
async fn maybe_start_new_plan(
    app: &mut AppState,
    tasks: &mut TaskController,
    context: NewPlanContext<'_>,
) -> bool {
    let NewPlanContext {
        agent,
        sink,
        repo_map,
        storage,
        current_session_id,
        plan_store,
    } = context;
    if !matches!(app.task_state, TaskState::Idle)
        || tasks.is_busy()
        || !app.plan_run.pending_start_new_plan
    {
        return false;
    }

    app.plan_run.pending_start_new_plan = false;
    match protect_canvas_before_new_plan(app, storage, current_session_id, &plan_store).await {
        Ok(()) => {
            app.plan_run.fresh_plan_awaiting_draft = true;
            app.reduce(AppAction::Core(CoreAction::SetView(
                crate::tui::event::View::Plan,
            )));
            let persona = app.persona.active_persona.clone();
            app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
            app.reduce(AppAction::Core(CoreAction::SetTaskState(
                TaskState::Running,
            )));
            app.mark_run_started(std::time::Instant::now());
            app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
                "Starting a new plan on the canvas".to_string(),
            ))));
            sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
            if let Some(report) = repo_map.apply_before_turn(&agent).await {
                app.latest_context_report = Some(report);
            }
            if let Err(err) = tasks.start_persona_switch_continuation(agent, sink, persona) {
                app.plan_run.fresh_plan_awaiting_draft = false;
                app.reduce(AppAction::Core(CoreAction::Runtime(
                    RuntimeEvent::TaskPanicked(err),
                )));
                return false;
            }
            true
        }
        Err(err) => {
            app.reduce(AppAction::Core(CoreAction::CommandOutput {
                kind: CommandOutputKind::Error,
                text: format!("Could not save the current plan before starting a new one: {err:#}"),
            }));
            false
        }
    }
}

/// Report a fresh-plan transition that produced no draft.
///
/// `maybe_start_new_plan` clears the canvas and re-dispatches under the planning
/// persona, but the planning turn is unconstrained: it can research for several
/// minutes and answer in chat, or come back with no canvas tool at all (session
/// 407: the persona had been flipped back to coding, so `plan_replace_draft` was
/// not in the tool list). Either way the previous canvas is already saved and
/// gone, so staying silent leaves an empty plan the user cannot tell apart from
/// one still being drafted. The flag is armed by the transition and consumed by
/// the first idle frame that can see the result.
///
/// A run that ended by parking on a peer or background work reports `Idle` too,
/// and the parked work can still write the draft, so those waits hold the verdict.
async fn maybe_report_empty_fresh_plan(
    app: &mut AppState,
    tasks: &mut TaskController,
    plan_store: &SharedPlanStore,
) -> bool {
    if !app.plan_run.fresh_plan_awaiting_draft
        || !matches!(app.task_state, TaskState::Idle)
        || tasks.is_busy()
        || app.queue.waiting_for_peer.is_some()
        || app.queue.waiting_for_background_work.is_some()
    {
        return false;
    }

    // The planning turn writes through the shared store; the app's copy is the
    // input fallback (see `open_start_plan_choice`), so either one being
    // non-empty means a draft exists.
    let stored = plan_store.lock().await;
    let drafted = !stored.is_empty();
    drop(stored);
    app.plan_run.fresh_plan_awaiting_draft = false;
    if drafted || !app.plan.is_empty() {
        return false;
    }

    app.reduce(AppAction::Core(CoreAction::CommandOutput {
        kind: CommandOutputKind::Status,
        text: "The plan turn ended without writing to the canvas — it is still empty. \
               Any earlier plan was saved to the plan library (/plans). Ask for the draft again, \
               or check that the plan agent is the one running (Shift+Tab shows its name in the \
               meta line)."
            .to_string(),
    }));
    true
}

async fn start_pending_queued_run_if_idle(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    repo_map: &mut RepoMapInjector,
    registry: &ProviderRegistry,
    model_catalog: &crate::model_catalog::ModelCatalog,
) -> bool {
    if !matches!(app.task_state, TaskState::Idle) || tasks.is_busy() {
        return false;
    }
    // A warning holds exactly one submission. Never replace it with the
    // next queued message on a subsequent frame.
    if app.first_queued_input().is_none() || app.modal.is_some() {
        return false;
    }

    let goal = agent.lock().await.goal.clone();
    if goal.start_requested() {
        return false;
    }
    if let Some(record) = goal.snapshot().await
        && !matches!(
            record.state,
            crate::goal::GoalState::Active | crate::goal::GoalState::Complete
        )
    {
        // Esc with staged steering replaces the foreground turn while keeping
        // its objective. A real pause holds the queue until explicit resume.
        if record.state == crate::goal::GoalState::Paused
            && record.reason.as_deref() == Some(crate::goal::FOREGROUND_INTERRUPTED)
            && app
                .queue
                .queued_inputs
                .iter()
                .any(|input| input.delivery == FollowUpDelivery::Steer)
        {
            if let Err(error) = goal
                .transition(&record.id, crate::goal::GoalState::Active, None)
                .await
            {
                push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
                return false;
            }
        } else {
            return false;
        }
    }

    let warning_submission = app.first_queued_input().map(|queued| {
        let id = queued.id;
        (id, queued.content.submission())
    });
    if let Some((id, submission)) = warning_submission
        && open_budget_warning_if_reached(
            app,
            tasks,
            &agent,
            ResolvedSubmission {
                route: SubmissionRoute::Queue(super::goal::command_input(&submission)),
                content: submission,
            },
        )
        .await
        .is_none()
    {
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelQueuedInput { id },
        )));
        return false;
    }

    // A steer takes the whole queue with it: every queued message enters the
    // chat in FIFO order in the same run, instead of leaving older Enter-queued
    // work pending behind the urgent instruction for a later run.
    let mut queued_messages = app
        .queue
        .queued_inputs
        .iter()
        .map(|queued| {
            let submission = queued.content.submission();
            // An empty snapshot (defensive: content should always mirror the
            // queued text) falls back to the display text so the promoted
            // transcript row never goes blank.
            let transcript_text = if submission.transcript_text.trim().is_empty() {
                queued.text.clone()
            } else {
                submission.transcript_text
            };
            QueuedUserMessage {
                id: queued.id,
                display_text: queued.text.clone(),
                transcript_text,
                input: submission.input,
            }
        })
        .collect::<Vec<_>>();
    if !crate::model_resolution::model_supports_vision(
        registry,
        Some(model_catalog),
        &app.provider,
        &app.model,
    ) {
        let blocked_ids = queued_messages
            .iter()
            .filter(|message| message.input.has_images())
            .map(|message| message.id)
            .collect::<Vec<_>>();
        if !blocked_ids.is_empty() {
            for id in &blocked_ids {
                app.reduce(AppAction::Input(InputAction::Queue(
                    crate::tui::event::QueueAction::CancelQueuedInput { id: *id },
                )));
            }
            push_command_message(
                app,
                CommandOutputKind::Error,
                "This model can't see images — pending image message not sent.",
            );
            queued_messages.retain(|message| !blocked_ids.contains(&message.id));
        }
    }
    if queued_messages.is_empty() {
        return false;
    }
    // Pop the primary message out of the pre-seed list: it opens the run via
    // `begin_run`, so leaving it in `queued_messages` would deliver it a
    // second time when the run loop drains the queue channel (duplicate
    // transcript row + duplicate model input).
    let queued = queued_messages.remove(0);

    app.reduce(AppAction::Core(CoreAction::Agent(
        UiEvent::QueuedUserMessageSent {
            id: queued.id,
            text: queued.transcript_text.clone(),
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    let persona = app.persona.active_persona.clone();
    let phase = app.active_mode().run_status_label();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        format!("{phase}: {}", summarize_input(&queued.display_text)),
    ))));
    // The first queued message is the run's opening turn; expand its snapshot to
    // the model payload (chips spliced in, images attached).
    let primary_input = queued.input;
    sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
    if let Some(report) = repo_map.apply_before_turn(&agent).await {
        app.latest_context_report = Some(report);
    }
    if let Err(err) =
        tasks.start_agent_run_with_queued(agent, primary_input, sink, persona, queued_messages)
    {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
    }
    true
}

/// Build the wizard state for `/wizard [provider-id]`: a create flow that
/// adopts a running local server when one answers, or a prefilled edit flow
/// when the id names an existing wizard-managed provider.
pub(in crate::tui) async fn local_model_wizard_state_for_input(
    input: &str,
    model_catalog: &crate::model_catalog::ModelCatalog,
    home_dir: &std::path::Path,
    credential_persistence: crate::session::CredentialPersistence,
) -> Result<crate::tui::local_model_wizard::LocalModelWizardState, String> {
    let argument = input.strip_prefix("/wizard").unwrap_or_default().trim();
    if argument.is_empty() {
        let mut state = crate::tui::local_model_wizard::LocalModelWizardState::with_persistence(
            credential_persistence,
        );
        let connections = model_catalog.connections();
        let taken_ids: Vec<String> = connections
            .iter()
            .map(|connection| connection.id.to_string())
            .collect();
        let known_base_urls: Vec<String> = connections
            .iter()
            .map(|connection| connection.default_base_url.to_string())
            .collect();
        state.taken_ids = taken_ids.clone();
        if let Some(found) =
            crate::tui::local_model_wizard::discover_local_endpoint(known_base_urls).await
        {
            state.apply_discovered_endpoint(found, &taken_ids);
        }
        return Ok(state);
    }
    crate::tui::local_model_wizard::wizard_state_for_provider_id(
        argument,
        model_catalog,
        home_dir,
        credential_persistence,
    )
}

mod background;
mod driver;
mod scroll;
mod shell;
mod shutdown;
mod slash;
mod trust;

use shell::submit_shell_draft;
#[cfg(test)]
use shutdown::drain_background_spawns;
use shutdown::{install_termination_signal_handler, prepare_termination_shutdown, shutdown_tui};
use slash::{ToplevelCommandCtx, handle_idle_slash_command, handle_toplevel_submit_command};

#[cfg(test)]
mod tests;
