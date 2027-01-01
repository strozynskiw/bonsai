//! Grouped sub-state of [`AppState`](super::AppState).

use crate::commands::inventory::ProviderOption;
use crate::tui::pickers::ModelOption;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::storage::{SavedPlanId, SessionId, SessionStatus};

use ratatui::text::Line;

use super::{
    CopyNotice, DeferredCommand, Focus, InlineToolSelection, LastMouseClick, ModalSelection,
    PhaseAdvance, PlanExecution, PlanSelection, QueuedInput, SessionHint, SessionToast,
    TranscriptSelection,
};

/// Scroll offsets, follow flags and pending scroll requests.
pub(crate) struct ScrollState {
    pub(crate) transcript_scroll: usize,
    /// Last measured viewport minus two rows of reading overlap.
    pub(crate) transcript_page_rows: i16,
    pub(crate) sidebar_scroll: u16,
    pub(crate) sidebar_nav: crate::tui::widgets::sidebar::Navigation,
    pub(crate) plan_scroll: u16,
    pub(crate) composer_scroll: u16,
    pub(crate) composer_follow: bool,
    pub(crate) pending_composer_page: Option<i16>,
    pub(crate) pending_composer_extend: Option<i16>,
    /// The last frame was too short to draw the composer, so typing, paste
    /// and Enter must not touch the (invisible) draft.
    pub(crate) composer_hidden: bool,
    pub(crate) transcript_autoscroll: bool,
    /// Count of assistant replies the user had already seen the last time the
    /// transcript was sitting at the bottom. Frozen the moment they scroll up
    /// so [`AppState::unseen_message_count`] can report how many new replies
    /// arrived while they were reading back — drives the jump-to-latest pill.
    pub(crate) transcript_seen_messages: usize,
    pub(crate) scroll_transcript_focus_into_view: bool,
    /// Follow the current task through resizes until the user scrolls.
    /// A new checklist or phase resumes following.
    pub(crate) sidebar_follow: bool,
}

/// Queued follow-up inputs, deferred commands and peer/background wait bookkeeping.
pub(crate) struct QueueState {
    pub(crate) cancelled_followups: BTreeMap<u64, String>,
    pub(crate) queued_inputs: Vec<QueuedInput>,
    /// Recently withdrawn queue IDs, retained long enough to detect a late
    /// acknowledgement from the running agent.
    pub(crate) removed_queued_input_ids: VecDeque<u64>,
    pub(crate) next_queued_input_id: u64,
    pub(crate) deferred_commands: Vec<DeferredCommand>,
    pub(crate) next_deferred_command_id: u64,
    /// Peer messages that have arrived but await injection on the next turn
    /// (peers). Drives the composer "peers waiting" badge; self-heals to 0 once
    /// a turn drains the inbox.
    pub(crate) pending_peer_inbox: usize,
    /// UI delivery leases awaiting the same transaction that persists their
    /// transcript items. Keyed by durable message id for replay deduplication.
    pub(crate) pending_peer_delivery_receipts: BTreeMap<i64, crate::storage::PeerDeliveryReceipt>,
    /// The peer this session's last run parked on (`wake_when_done`), if the
    /// park is still pending. Structured state for the wake sweep and tests —
    /// the "Waiting for peer #N" phase string is display only.
    pub(crate) waiting_for_peer: Option<crate::agent::PeerWait>,
    /// Exact process-local wait whose claimed version may resume this run.
    pub(crate) waiting_for_background_work: Option<crate::background_wake::BackgroundWorkWait>,
}

/// Phased plan execution state and one-shot plan hand-off flags.
#[derive(Default)]
pub(crate) struct PlanRunState {
    /// When a phased plan is being implemented, which phase is currently
    /// running. `None` for flat plans or when no plan run is in flight.
    pub(crate) plan_execution: Option<PlanExecution>,
    /// Set by the `AgentFinished` reducer when a phased run terminates, then
    /// consumed by the event loop to auto-advance to the next phase or halt.
    pub(crate) phase_advance: Option<PhaseAdvance>,
    /// Set by the `AgentFinished` reducer when the coding agent asks to start a
    /// fresh plan, then consumed by the event loop after it protects and clears
    /// the old canvas. `None` on any other finish.
    pub(crate) pending_start_new_plan: bool,
    /// Armed by the fresh-plan transition and cleared by the first idle frame
    /// that can see whether the planning agent actually wrote a draft. A canvas
    /// that is still empty at that point means the turn produced no plan, which
    /// used to pass silently: the previous canvas was already saved and cleared.
    pub(crate) fresh_plan_awaiting_draft: bool,
    /// One-shot authority for the literal natural-language confirmations
    /// `go`/`continue` to enter the existing `/start` plan handoff. It is armed
    /// only by a completed planning run and never applies to permission,
    /// destructive, privileged, or external-action prompts.
    pub(crate) pending_safe_plan_start_confirmation: bool,
    /// The plan was drafted to be split between several agents, so that is how
    /// `/start` and a plain `go` offer to carry it out.
    pub(crate) split_goal: bool,
    /// Which phase the todo card shows. `None` follows the active execution
    /// phase; `Some(i)` means the user parked the view on phase `i` (Left/Right).
    /// Reset to `None` whenever the model rewrites the todo list.
    pub(crate) todo_phase_view: Option<usize>,
    /// The phase the todo card rests on once `plan_execution` clears (a phased
    /// run finished all phases, halted, or was interrupted). Without it the card
    /// would snap back to Phase 1 the instant execution ends; instead it holds
    /// the phase that was last active so the user still sees where work stopped.
    /// Reset when a fresh phased run starts.
    pub(crate) resting_todo_phase: Option<usize>,
    /// The task list was finished before the latest request, so the sidebar
    /// leaves it out. It stays in the chat and `/work`. Reset when the model
    /// rewrites the list.
    pub(crate) todo_finished_earlier: bool,
}

/// A tab stores only its viewport, never a second copy of the tool output.
#[derive(Clone, Copy, Default)]
pub(crate) struct ToolTabPosition {
    pub(crate) scroll: u16,
    pub(crate) body: Option<ratatui::layout::Rect>,
}

impl ModalUiState {
    /// A tab switch or an interrupt can precede the next draw. Keep the
    /// previous dimensions until the tab has actually rendered again.
    pub(super) fn remember_tool_position(&mut self) {
        let position = &mut self.tool_positions[self.tool_tab as usize];
        position.scroll = self.modal_scroll;
        if let Some(body) = self.modal_body_rect.take() {
            position.body = Some(body);
        }
    }
}

/// Modal body state: scroll, selection, render caches and picker hand-offs.
#[derive(Default)]
pub(crate) struct ModalUiState {
    pub(crate) side_question: Option<crate::tui::side_question::SideQuestionView>,
    /// Set from the same terminal dimensions as the rendered decision.
    pub(crate) decision_obscured: bool,
    pub(crate) picker_parent: Option<Box<crate::tui::event::ModalKind>>,
    pub(crate) help_filter: crate::tui::filter::Filter,
    pub(crate) help_cursor: Option<usize>,
    pub(crate) confirmation: Option<crate::tui::event::PendingConfirmation>,
    /// Questions the user put aside that still wait for an answer.
    pub(crate) hidden_questions: std::collections::BTreeSet<u64>,
    /// The typed answer and the question it belongs to, so hiding a question
    /// to look something up keeps the text.
    pub(crate) question_answer: (u64, crate::tui::filter::Filter),
    pub(crate) question_mode: crate::tui::event::QuestionMode,
    /// Text typed while a question is open went to the draft. Its Enter was
    /// meant for the message, so the question waits for a deliberate choice.
    pub(crate) typed_at_question: bool,
    pub(crate) modal_return_focus: Option<Focus>,
    /// Only the rendered split view navigates aligned rows. Narrow windows
    /// and screen readers show the unified patch even when split is preferred.
    pub(crate) split_patch_visible: std::cell::Cell<bool>,
    pub(crate) review_drafts: crate::tui::inspect::ReviewDrafts,
    pub(crate) last_patch: Option<crate::tui::inspect::Bookmark>,
    pub(crate) workspace_scan: Option<crate::tui::inspect::Scan>,
    pub(crate) suspended_inspection: Option<Box<crate::tui::inspect::Inspection>>,
    pub(super) suspended_tool: Option<Box<super::tool_activity::SuspendedTool>>,
    pub(crate) tool_tab: crate::tui::event::ToolTab,
    pub(crate) tool_find: Option<crate::tui::tool_find::ToolFind>,
    pub(crate) tool_paused: bool,
    /// Only the bounded preview displaced while the user was reading it.
    pub(crate) paused_output: Option<String>,
    pub(crate) tool_positions: [ToolTabPosition; crate::tui::event::ToolTab::ALL.len()],
    pub(crate) tool_tab_targets:
        std::cell::Cell<[ratatui::layout::Rect; crate::tui::event::ToolTab::ALL.len()]>,
    pub(crate) modal_scroll: u16,
    pub(crate) usage_offsets: [u16; crate::tui::event::UsageTab::ALL.len()],
    /// Active text selection inside the modal body. `None` when no selection
    /// is in progress. Cleared on scroll, modal close, and modal switch.
    pub(crate) modal_selection: Option<ModalSelection>,
    /// Unwrapped body lines cached at render time so the mouse handler can
    /// resolve screen coordinates to grapheme offsets without re-generating
    /// content. Populated by `render_scrollable_modal` / `render_detail_pane`.
    /// Interior-mutable because the draw path only holds `&AppState`.
    pub(crate) modal_body_lines: std::cell::RefCell<Vec<Line<'static>>>,
    /// The body-area rect cached at render time. The mouse handler reads this
    /// instead of recomputing the layout (which would need the exact
    /// header/footer line counts that only the renderer knows).
    pub(crate) modal_body_rect: std::cell::Cell<Option<ratatui::layout::Rect>>,
}

/// Session-scoped presentation/policy flags mirrored from the agent or settings.
pub(crate) struct ModeFlags {
    /// The live agent's work mode, mirrored for the status line and settings.
    pub(crate) work_modes: crate::work_mode::WorkModes,
    /// TUI-only calm presentation mode: suppress reasoning rows and fold tool
    /// groups by default without changing provider reasoning.
    pub(crate) serenity_mode: bool,
    /// The global config sets Vim editing, for the note in `/settings`.
    pub(crate) vim_mode_configured: bool,
    /// Mirror of the opt-in support lifecycle log preference, for the
    /// `/settings` row; the live gate is `crate::logging`'s atomic.
    pub(crate) support_log_enabled: bool,
    /// Mirror of the saved choice, for the `/settings` row.
    pub(crate) history_cleanup: crate::storage::HistoryCleanup,
    /// Freeze decorative animation while keeping real timers and expiry ticks live.
    pub(crate) reduced_motion: bool,
    /// Render a labelled, linear transcript for assistive terminal readers.
    pub(crate) screen_reader_mode: bool,
    /// Desired mouse-capture state (the "copy mode" toggle). `true` = in-app
    /// mouse (scroll/click) is live; `false` = capture released so the terminal
    /// handles native click-drag selection. The run loop reconciles the real
    /// terminal to this flag; the meta line shows a marker while it is off.
    pub(crate) mouse_capture: bool,
    /// Self-review-before-done policy, mirrored from the live agent for `/mode`.
    pub(crate) self_review_mode: crate::self_review::SelfReviewMode,
    /// The autonomy / approval level (mirrors the shared `YoloMode` holder).
    /// Set via `/autonomy`, `/yolo`, or Alt+M; surfaced in the status bar.
    pub(crate) approval_level: crate::tool::ApprovalLevel,
}

impl RunActivity {
    pub(crate) fn work_changed(&mut self) {
        self.work_revision = self.work_revision.wrapping_add(1);
    }
}

pub(super) enum CheckNotice {
    Summary(crate::verification::VerificationRunStatus, &'static str),
    Unconfirmed(String),
}

/// Timing and progress of the current (or last finished) agent run.
#[derive(Default)]
pub(crate) struct RunActivity {
    /// Volatile retry state. Never persist attachment bytes for recovery.
    pub(crate) submitted: Option<super::ComposerContent>,
    pub(crate) rejected: Option<super::ComposerContent>,
    pub(super) submitted_recovery: Option<super::composer::RecoveryId>,
    pub(super) rejected_recovery: Option<super::composer::RecoveryId>,
    /// Snapshot invalidation for jobs, checks and tasks outside the transcript.
    pub(crate) work_revision: u64,
    pub(crate) checks: Vec<crate::tui::inspect::Check>,
    pub(crate) reported_check: Option<(Option<SessionId>, u64, &'static str)>,
    pub(super) check_summary: Option<CheckNotice>,
    pub(crate) started_at: Option<Instant>,
    pub(crate) completed_elapsed: Option<Duration>,
    /// Live reading of the run's timing ledger, shown beside the run timer.
    ///
    /// `None` when nothing is charging or when the runtime wired no ledger. It
    /// exists because the run timer is wall time and the session budget is not:
    /// an operator watching a prompt wait open can see the compute clock stand
    /// still while wall time keeps moving.
    pub(crate) session_clock_label: Option<String>,
    /// What the window title still has to tell a user who looked away.
    pub(crate) notice: Option<crate::tui::attention::Attention>,
    pub(crate) goal_elapsed: Duration,
    pub(crate) phase: Option<String>,
    /// Tool calls currently executing in this turn, in `started_at` order.
    /// More than one entry means the agent is running concurrent tool calls.
    pub(crate) active_tools: Vec<(String, Instant)>,
    /// First-prompt title, pending provider acceptance.
    pub(crate) pending_title: Option<String>,
    /// The header can recover a blocked outcome without replaying a warning.
    pub(crate) incomplete: Option<crate::agent::CompletionFailureOutcome>,
    /// Suppress duplicate warnings within the same run.
    pub(super) last_incomplete_line: Option<String>,
}

/// Transient status-line notices, toasts and hints (never persisted).
#[derive(Default)]
pub(crate) struct Notices {
    pub(crate) project_reload_pending: bool,
    pub(crate) task_list_status: Option<String>,
    pub(crate) shutdown: Option<String>,
    /// Self-update hint ("updated to vX — restart to apply" / "update vX
    /// available — …") shown in the composer meta line in place of the
    /// version tag. Set once by the startup update task; never cleared, and
    /// never written to the transcript.
    pub(crate) update: Option<String>,
    /// Auto-expiring orientation banner for an actionable session-lifecycle hint
    /// (e.g. "Interrupted session found. Use /resume…"). Ephemeral UI only —
    /// never persisted into the transcript, so resumes don't accumulate notices.
    pub(crate) session_hint: Option<SessionHint>,
    pub(crate) copy: Option<CopyNotice>,
    /// Auto-expiring confirmation toast for a completed session-lifecycle action
    /// (e.g. "Resumed session #9."). Ephemeral UI only — cleared on a tick window
    /// like `notices.copy`, never written to the transcript.
    pub(crate) session_toast: Option<SessionToast>,
}

/// Identity and status of the live session shown in the header.
pub(crate) struct SessionInfo {
    pub(crate) id: Option<SessionId>,
    /// Status of the live session, shown next to the id in the header so the user
    /// can always see which session they're in. The live session is always
    /// `Active`; transient "resumed" wording rides on `session_toast` instead.
    pub(crate) status: SessionStatus,
    pub(crate) terminal_reason: Option<crate::run_budget::RunBudgetExhaustion>,
    pub(crate) name: String,
    pub(crate) summary: String,
    pub(crate) saved_plan_id: Option<SavedPlanId>,
    /// Open this session in a fresh launch once this one has shut down.
    pub(crate) reopen: Option<SessionId>,
}

/// Transcript/plan selections, focused transcript item and pointer gesture state.
#[derive(Default)]
pub(crate) struct SelectionState {
    pub(crate) plan: Option<PlanSelection>,
    pub(crate) transcript: Option<TranscriptSelection>,
    pub(crate) transcript_focus: Option<usize>,
    pub(crate) group_tool: Option<InlineToolSelection>,
    pub(crate) last_click: Option<LastMouseClick>,
    /// True while a left-button pointer selection gesture is in progress
    /// (between mouse-down and mouse-up). Gates the copy-on-release so stray
    /// mouse-ups — e.g. after clicking a tool card — don't re-copy a stale
    /// selection.
    pub(crate) pointer_selecting: bool,
}

/// Registries shared by the runtime and UI, with pending refresh state.
pub(crate) struct AgentResources {
    /// `/btw` works while a run holds the agent.
    pub(crate) side_questions: std::sync::Arc<crate::agent::side_question::SideQuestions>,
    /// Shared custom-agent registry, so the reducer/renderer can resolve a custom
    /// persona's view / color / name live (the composer hot-swaps it).
    pub(crate) custom_agents: crate::resource::agent::SharedAgentRegistry,
    /// Shared skill registry handle, so `/skills` can snapshot rows without the
    /// agent lock — a running turn holds that lock for its entire duration.
    pub(crate) skills: crate::resource::skill::SharedSkillRegistry,
    /// Custom slash commands (`.bonsai/commands/*.md`). Re-scanned on every
    /// slash submit and `/help`, so edited files apply without a restart.
    pub(crate) custom_commands: crate::resource::command::SharedCommandRegistry,
    /// Shortcuts of the main view, with the changes from the global config.
    pub(crate) keys: crate::tui::keymap::bindings::KeyBindings,
    /// Shared built-in subagent settings, so `/agents` browser rows build
    /// without the agent lock (same hot-swap handle the resolver reads).
    pub(crate) builtin_subagents: crate::subagent::SharedBuiltinSubagentSettings,
    /// Mirror of the agent's loaded-skills set (see [`super::AppState::refresh_agent_mirrors`]):
    /// read by the lock-free `/skills` row builders. A skill the running turn
    /// loads via the `skill` tool shows up at the next turn boundary.
    pub(crate) loaded_skills: std::collections::BTreeSet<String>,
    /// A skill enable/disable happened while a run held the agent lock: the
    /// shared registry is already swapped (the `skill` tool sees it live), but
    /// the prompt's Skills index still needs `Agent::reload_skills` at the next
    /// lock boundary.
    pub(crate) skills_index_refresh_pending: bool,
    /// Same deferral for the prompt's Subagents index after a mid-run agent
    /// edit (`Agent::refresh_agents_index` at the next lock boundary).
    pub(crate) agents_index_refresh_pending: bool,
    /// Live per-agent subagent model overrides (set from `/subagents`). Shared with
    /// the provider factory: written here by the model picker, read there when a
    /// subagent is minted. Also read by the `/subagents` renderer for the badge.
    pub(crate) subagent_model_overrides: crate::subagent::SubagentModelOverrides,
    pub(crate) extensions: Option<std::sync::Arc<crate::extension::status::ExtensionRegistry>>,
    pub(crate) mcp_loading: usize,
    pub(crate) mcp_hub: Option<std::sync::Arc<crate::mcp::McpHub>>,
}

/// Streaming attempt boundaries and execution groups.
#[derive(Debug)]
pub(crate) struct StreamState {
    /// Transcript index where the currently streaming provider attempt's
    /// cells begin (set by `UiEvent::AttemptStarted`). Bounds the removal on
    /// `UiEvent::AttemptDiscarded` so retraction can never eat committed
    /// cells from an earlier model call.
    pub(crate) attempt_stream_floor: Option<usize>,
    /// Forces the next streamed reasoning/assistant delta to open a fresh
    /// transcript cell instead of merging into a trailing cell left by an
    /// earlier (committed) model call, so a retraction removes whole cells.
    pub(crate) stream_cell_break: bool,
    pub(crate) expanded_execution_groups: HashSet<u64>,
    pub(crate) next_execution_group_id: u64,
    pub(crate) active_execution_group_id: Option<u64>,
}

/// Location displayed by the current workspace.
#[derive(Debug)]
pub(crate) struct WorkspaceInfo {
    pub(crate) cwd: String,
    /// Absolute project root, set by the run loop after construction. Used to
    /// display tool paths under it as root-relative (`src/foo.rs`) instead of the
    /// full absolute path. Empty until set (e.g. in tests) — paths show as-is.
    pub(crate) project_root: std::path::PathBuf,
    pub(crate) trusted: bool,
    pub(crate) branch: Option<String>,
}

/// Lookup rows available without acquiring the agent lock.
#[derive(Debug)]
pub(crate) struct CachedChoices {
    /// Whether at least one provider is authorized, refreshed with the provider
    /// choices to drive the welcome screen's authorize-first guidance.
    pub(crate) has_authorized_provider: bool,
    /// Provider metadata and authorization from the latest session snapshot.
    pub(crate) provider_choices: Vec<ProviderOption>,
    /// Mirror of cached models across all authorized providers, used by the keymap.
    pub(crate) cached_model_choices: Vec<ModelOption>,
    /// Recent non-active persisted sessions for synchronous command completion.
    pub(crate) session_choices: Vec<crate::storage::SessionSummary>,
}

/// Guided setup and its outstanding command.
#[derive(Debug, Default)]
pub(crate) struct OnboardingState {
    /// Active guided-setup checkpoint, retained while provider/model submodals
    /// temporarily replace the onboarding modal.
    pub(crate) first_run_step: Option<crate::onboarding::FirstRunStep>,
    /// The project was explicitly kept restricted before setup asked.
    pub(crate) workspace_restricted: bool,
    /// Apply this explicit decision once the current runtime is idle.
    pub(crate) saved_trust: Option<crate::workspace_trust::WorkspaceTrust>,
    /// Only an unchanged command-line draft can be submitted automatically.
    /// Keep its literal meaning even after setup or authorization is dismissed.
    pub(crate) launch_prompt: Option<String>,
    /// Session that requested automatic submission. Taken on the first attempt.
    pub(crate) launch_in: Option<SessionId>,
    /// The composer holds a task that is sent as soon as nothing is open and
    /// the active provider is connected. Closing the provider list keeps the
    /// text and drops this.
    pub(crate) send_when_connected: bool,
    /// The last key on the trust screen was text, so the next Enter most
    /// likely ends a message and must not choose anything.
    pub(crate) typing: bool,
}

/// Subagent rows and model selections mirrored from live tasks.
#[derive(Debug, Default)]
pub(crate) struct DelegationState {
    /// Cached snapshot of subagent runs, refreshed from the registry by
    /// the run loop so the `/subagents` modal renders without an async lock.
    pub(crate) subtasks: Vec<crate::subagent::SubagentSnapshot>,
    /// Latest effective delegated model by launching `agent` call id. Retained
    /// when registry publication races ahead of the tool-start UI event.
    pub(crate) delegated_models: std::collections::HashMap<String, String>,
}

/// Selected and currently running personas.
#[derive(Debug, Default)]
pub(crate) struct PersonaState {
    /// The persona the agent will use on the next dispatch: a built-in mode or an
    /// enabled custom agent. Cycled by Shift+Tab (`ToggleView`) and set by `SetView` /
    /// `/review`. Single source of truth — read `active_mode()` for the built-in
    /// mode (custom personas map to a neutral built-in for view/keymap purposes).
    pub(crate) active_persona: crate::agent::ActivePersona,
    /// Mirror of the persona the in-flight run was dispatched with (see
    /// [`TaskController::active_agent_persona`]), refreshed once per frame by
    /// the event loop. `None` while idle. When it differs from
    /// `active_persona`, the composer meta line renders the transition
    /// (`Running → Selected`) so a mid-run mode switch reads as "next run",
    /// never as an interruption of the current one.
    pub(crate) running_persona: Option<crate::agent::ActivePersona>,
}

impl std::fmt::Debug for AgentResources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentResources")
            .field("loaded_skill_count", &self.loaded_skills.len())
            .field("mcp_loading", &self.mcp_loading)
            .finish_non_exhaustive()
    }
}

impl Default for AgentResources {
    fn default() -> Self {
        Self {
            custom_agents: crate::resource::agent::shared_registry(
                crate::resource::agent::AgentRegistry::empty(),
            ),
            skills: crate::resource::skill::shared_registry(
                crate::resource::skill::SkillRegistry::empty(),
            ),
            custom_commands: crate::resource::command::SharedCommandRegistry::empty(),
            keys: Default::default(),
            builtin_subagents: crate::subagent::SharedBuiltinSubagentSettings::default(),
            side_questions: Default::default(),
            loaded_skills: std::collections::BTreeSet::new(),
            skills_index_refresh_pending: false,
            agents_index_refresh_pending: false,
            subagent_model_overrides: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            extensions: None,
            mcp_loading: 0,
            mcp_hub: None,
        }
    }
}

impl Default for StreamState {
    fn default() -> Self {
        Self {
            attempt_stream_floor: None,
            stream_cell_break: false,
            expanded_execution_groups: HashSet::new(),
            next_execution_group_id: 1,
            active_execution_group_id: None,
        }
    }
}

impl Default for ModeFlags {
    fn default() -> Self {
        Self {
            work_modes: Default::default(),
            serenity_mode: false,
            vim_mode_configured: false,
            support_log_enabled: false,
            history_cleanup: crate::storage::HistoryCleanup::Off,
            reduced_motion: false,
            screen_reader_mode: false,
            mouse_capture: true,
            self_review_mode: crate::self_review::SelfReviewMode::default(),
            approval_level: crate::tool::ApprovalLevel::default(),
        }
    }
}

impl Default for ScrollState {
    fn default() -> Self {
        Self {
            transcript_scroll: 0,
            transcript_page_rows: 8,
            sidebar_scroll: 0,
            sidebar_nav: Default::default(),
            plan_scroll: 0,
            composer_scroll: 0,
            composer_follow: true,
            pending_composer_page: None,
            pending_composer_extend: None,
            composer_hidden: false,
            transcript_autoscroll: true,
            transcript_seen_messages: 0,
            scroll_transcript_focus_into_view: false,
            sidebar_follow: true,
        }
    }
}

impl Default for QueueState {
    fn default() -> Self {
        Self {
            queued_inputs: Vec::new(),
            cancelled_followups: BTreeMap::new(),
            removed_queued_input_ids: VecDeque::new(),
            next_queued_input_id: 1,
            deferred_commands: Vec::new(),
            next_deferred_command_id: 1,
            pending_peer_inbox: 0,
            pending_peer_delivery_receipts: BTreeMap::new(),
            waiting_for_peer: None,
            waiting_for_background_work: None,
        }
    }
}

impl Default for CachedChoices {
    fn default() -> Self {
        Self {
            // Optimistic default: tests and most sessions have a provider; the
            // TUI bootstrap overwrites this from the session store before the
            // first frame.
            has_authorized_provider: true,
            provider_choices: Vec::new(),
            cached_model_choices: Vec::new(),
            session_choices: Vec::new(),
        }
    }
}

impl Default for SessionInfo {
    fn default() -> Self {
        Self {
            id: None,
            status: SessionStatus::Active,
            terminal_reason: None,
            name: String::new(),
            summary: String::new(),
            saved_plan_id: None,
            reopen: None,
        }
    }
}
