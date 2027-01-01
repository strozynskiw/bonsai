/// Top-level workspace views. Agent is the default conversation view; Plan
/// splits into chat (left) and the plan canvas (right).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Agent,
    Plan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Transcript,
    /// The visible TODO section in the agent-view sidebar.
    Todo,
    Input,
    /// The plan canvas. Only meaningful in `View::Plan`; the run loop
    /// falls back to `Transcript` when the user toggles to the agent view.
    Plan,
    Modal,
}

use std::sync::Arc;
use std::time::Instant;

use crate::commands::inventory::ProviderOption;
use crate::interaction::QuestionOption;
use crate::output::ToolCallStart;
use crate::provider::ReasoningSelection;
use crate::storage::SavedPlanId;
use crate::tui::pickers::ModelOption;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionSource {
    Composer,
    Queue,
}

/// Routing is fixed before a budget confirmation. The slash-command
/// label can differ from both the resolved prompt and its summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSubmission {
    pub route: SubmissionRoute,
    pub content: crate::tui::app::ComposerSubmission,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmissionRoute {
    Composer(String),
    /// A literal first message, never a local shortcut.
    LaunchPrompt,
    CustomPrompt,
    /// Have the planning agent split a goal into tasks for several agents.
    SplitGoal,
    Queue(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerModal {
    AuthorizeProviderPicker {
        /// First visible row, reconciled against the rendered height.
        offset: std::cell::Cell<usize>,
        providers: Vec<ProviderOption>,
        query: String,
        cursor: usize,
    },
    UnauthorizeProviderPicker {
        /// First visible row, reconciled against the rendered height.
        offset: std::cell::Cell<usize>,
        providers: Vec<ProviderOption>,
        query: String,
        cursor: usize,
    },
    ModelPicker {
        state: crate::tui::app::ModelPickerState,
        entries: Vec<ModelOption>,
    },
    History(HistoryPicker),
    PromptHistory {
        query: crate::tui::filter::Filter<256>,
        cursor: usize,
    },
    SessionPicker(crate::tui::session_picker::SessionPicker),
    PlanPicker {
        plans: Vec<crate::storage::SavedPlanSummary>,
        query: String,
        cursor: usize,
    },
    PlanOpenChoice {
        plan: crate::storage::SavedPlanSummary,
        cursor: usize,
    },
    StartPlanChoice {
        /// The ways this plan can be started, in the order shown.
        modes: &'static [StartPlanMode],
        cursor: usize,
    },
    BudgetWarning {
        submission: Box<ResolvedSubmission>,
        usage: crate::run_budget::SessionBudgetUsage,
        cursor: usize,
    },
    ReviewScopePicker {
        cursor: usize,
    },
    /// `/finish` and `/pr`: commit, then push on a separate yes.
    Finish(Box<crate::tui::finish::FinishForm>),
    RewindPicker {
        checkpoints: Vec<(i64, String)>,
        cursor: usize,
    },
    ForkPicker {
        checkpoints: Vec<(i64, String)>,
        cursor: usize,
        /// This session has its own worktree, whose changes a fork leaves out.
        isolated: bool,
    },
    ThemePicker {
        cursor: usize,
        original_theme: String,
    },
    ModePicker {
        rows: Vec<ModeRow>,
        cursor: usize,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerModal {
    AgentBrowser {
        rows: Vec<crate::tui::agent_composer::AgentBrowserRow>,
        cursor: usize,
    },
    ProviderManager {
        /// First visible row, reconciled against the rendered height.
        offset: std::cell::Cell<usize>,
        rows: Vec<crate::commands::inventory::ProviderEntry>,
        filter: String,
        searching: bool,
        cursor: usize,
    },
    ProviderDetail {
        detail: Box<crate::tui::provider_manager::ProviderDetail>,
    },
    SkillManager {
        rows: Vec<crate::tui::skill_manager::SkillRow>,
        cursor: usize,
    },
    MemoryManager {
        rows: Vec<crate::memory::entry::MemoryEntry>,
        cursor: usize,
    },
    PermissionsManager {
        rows: Vec<crate::tui::permissions_manager::PermissionRuleRow>,
        filter: String,
        searching: bool,
        cursor: usize,
    },
    Settings {
        rows: Vec<SettingsRow>,
        cursor: usize,
    },
    McpServers {
        rows: Vec<crate::tui::mcp::McpServerRow>,
        cursor: usize,
    },
    SandboxStatus {
        cursor: usize,
    },
    Doctor {
        report: Box<crate::doctor::DoctorReport>,
        cursor: usize,
    },
    TaskList {
        tasks: Vec<crate::background::BackgroundTaskSnapshot>,
        cursor: usize,
    },
    PeerList {
        peers: Vec<crate::peer::PeerOverview>,
        cursor: usize,
    },
    SubtaskList {
        subtasks: Vec<crate::subagent::SubagentSnapshot>,
        cursor: usize,
        pane: SubtaskListPane,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WizardModal {
    Onboarding {
        step: crate::onboarding::FirstRunStep,
        cursor: usize,
    },
    LocalModelWizard {
        state: Box<crate::tui::local_model_wizard::LocalModelWizardState>,
    },
    MemoryAddWizard {
        state: Box<crate::tui::memory_manager::MemoryAddWizardState>,
    },
    AgentComposer {
        state: Box<crate::tui::agent_composer::AgentComposerState>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmModal {
    Unauthorize {
        provider_id: String,
        display_name: String,
    },
    PlanDelete {
        plan: crate::storage::SavedPlanSummary,
    },
    SessionDelete {
        session: Box<crate::storage::SessionSummary>,
    },
    PlanDiscard {
        saved_plan_id: crate::storage::SavedPlanId,
        title: String,
    },
    ProviderRemove {
        connection_id: String,
        display_name: String,
        disable_builtin: bool,
    },
    AgentDelete {
        name: String,
        path: std::path::PathBuf,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailModal {
    Inspect(Box<crate::tui::inspect::Inspection>),
    PlainText {
        title: &'static str,
        lines: Vec<String>,
    },
    WhatsNew {
        releases: Vec<crate::whats_new::ReleaseNotes>,
    },
    SideQuestion(Box<crate::tui::side_question::SideQuestionText>),
    Help,
    SavedSearch(crate::tui::filter::Filter),
    CommandHelp,
    ToolDetail {
        tool_id: String,
    },
    BlockDetail {
        item_index: usize,
    },
    PlanFindingDetail {
        index: usize,
    },
    DiffPreview {
        tool_id: String,
    },
    ApiKeyPrompt {
        provider_id: String,
        form: crate::tui::app::ProviderAuthForm,
    },
    BusyCommand {
        input: String,
        rows: Vec<BusyCommandRow>,
        cursor: usize,
    },
    PermissionPrompt {
        scope: crate::interaction::ApprovalScope,
        request_id: u64,
        command: String,
        origin: Option<String>,
    },
    SandboxEscalationPrompt {
        request_id: u64,
        command: String,
        origin: Option<String>,
        kind: crate::interaction::SandboxEscalationKind,
    },
    WebDomainPrompt {
        request_id: u64,
        url: String,
        host: String,
        redirected_from: Option<String>,
        origin: Option<String>,
    },
    ExtensionToolPrompt {
        request_id: u64,
        id: String,
        server: String,
        capabilities: Vec<String>,
        args_preview: String,
    },
    HookTrustPrompt {
        request_id: u64,
        name: String,
        event: String,
        action_kind: String,
        action_preview: String,
    },
    QuestionPrompt {
        request_id: u64,
        prompt: String,
        header: Option<String>,
        options: Vec<QuestionOption>,
        multiple: bool,
        origin: Option<String>,
        cursor: usize,
        reveal_cursor: bool,
        selected: Vec<bool>,
    },
    Context(Box<crate::tui::app::ContextInspector>),
    Episodes {
        rows: Vec<crate::context_view::EpisodeReport>,
        cursor: usize,
    },
    PerfReport {
        title: String,
        lines: Vec<String>,
    },
    UsageDashboard {
        dashboard: Box<crate::storage::UsageDashboard>,
        tab: UsageTab,
    },
    Refresh {
        sources: Vec<crate::commands::RefreshSourceState>,
        cursor: usize,
        generation: u64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalKind {
    Picker(PickerModal),
    Manager(ManagerModal),
    Wizard(WizardModal),
    Confirm(ConfirmModal),
    Detail(DetailModal),
}
/// AllowProject / Deny decision shape. Keys, mouse dismissal, and the runtime
/// responder are generic over this; only the outcome mapping and the sandbox
/// audit banner are family-specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptFamily {
    Permission,
    SandboxEscalation,
    WebDomain,
    ExtensionTool,
    HookTrust,
}

impl PromptFamily {
    /// The prompt family a modal belongs to, if it is one of the five
    /// approval prompts. `None` for every other modal kind.
    pub fn of_modal(kind: &ModalKind) -> Option<Self> {
        Some(match kind {
            ModalKind::Detail(DetailModal::PermissionPrompt { .. }) => Self::Permission,
            ModalKind::Detail(DetailModal::SandboxEscalationPrompt { .. }) => {
                Self::SandboxEscalation
            }
            ModalKind::Detail(DetailModal::WebDomainPrompt { .. }) => Self::WebDomain,
            ModalKind::Detail(DetailModal::ExtensionToolPrompt { .. }) => Self::ExtensionTool,
            ModalKind::Detail(DetailModal::HookTrustPrompt { .. }) => Self::HookTrust,
            _ => return None,
        })
    }
}

/// The decision tiers an approval prompt offers. Sandbox escalation has no
/// project tier (escapes are never persisted) — its keymap never emits
/// `AllowProject`/`DenyProject`, and the responder maps a stray one to the
/// fail-safe deny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptDecision {
    AllowOnce,
    AllowSession,
    AllowSimilar,
    AllowProject,
    /// Persist a per-project *deny* ("Never") so the request is refused
    /// automatically next time. Offered only by the project-scoped families.
    DenyProject,
    /// Look at each command of a group on its own.
    AskSeparately,
    Deny,
}

/// A second, deliberate keypress is required before changing future permissions
/// or rewinding a session. The underlying dialog remains open for inspection.
#[derive(Debug)]
pub(crate) enum PendingConfirmation {
    /// Only this request's failed tool result can carry the explanation.
    Denial {
        request: u64,
        explanation: crate::tui::filter::Filter,
    },
    Project {
        family: PromptFamily,
        decision: PromptDecision,
        request: u64,
    },
    Rewind {
        id: i64,
        mode: crate::recovery::rewind::RewindMode,
        summary: String,
    },
}

/// Tabs of the `/usage` dashboard, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageTab {
    Activity,
    Models,
    Cost,
    Sessions,
    Tools,
    Cache,
}

impl UsageTab {
    pub const ALL: [Self; 6] = [
        Self::Activity,
        Self::Models,
        Self::Cost,
        Self::Sessions,
        Self::Tools,
        Self::Cache,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Activity => "Activity",
            Self::Models => "Models",
            Self::Cost => "Cost",
            Self::Sessions => "Sessions",
            Self::Tools => "Tools",
            Self::Cache => "Cache",
        }
    }

    /// The tab `steps` positions away, wrapping in both directions.
    pub fn cycled(self, steps: i8) -> Self {
        let len = Self::ALL.len() as i8;
        let index = Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default() as i8;
        Self::ALL[(index + steps).rem_euclid(len) as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtaskListPane {
    List,
    Detail,
}

impl SubtaskListPane {
    pub const fn toggled(self) -> Self {
        match self {
            Self::List => Self::Detail,
            Self::Detail => Self::List,
        }
    }
}

impl ModalKind {
    /// Return the tool request and its timer label. Hook trust has no tool
    /// result, and sandbox decisions never reset a permission timer.
    pub(crate) fn denial_target(&self) -> Option<(u64, Option<&str>)> {
        match self {
            Self::Detail(DetailModal::PermissionPrompt {
                request_id,
                command,
                ..
            }) => Some((*request_id, Some(command))),
            Self::Detail(DetailModal::WebDomainPrompt {
                request_id, url, ..
            }) => Some((*request_id, Some(url))),
            Self::Detail(DetailModal::ExtensionToolPrompt { request_id, id, .. }) => {
                Some((*request_id, Some(id)))
            }
            Self::Detail(DetailModal::SandboxEscalationPrompt { request_id, .. }) => {
                Some((*request_id, None))
            }
            _ => None,
        }
    }

    pub(crate) fn is_confirmation(&self) -> bool {
        matches!(
            self,
            Self::Confirm(_)
                | Self::Picker(PickerModal::History(HistoryPicker {
                    confirming: true,
                    ..
                }))
        )
    }

    pub(crate) fn plain_text(title: &'static str, text: &str) -> Self {
        Self::Detail(DetailModal::PlainText {
            title,
            lines: text.lines().map(str::to_owned).collect(),
        })
    }

    pub(crate) fn perf_report(title: impl Into<String>, text: &str) -> Self {
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        if lines.is_empty() {
            lines.push("No performance data is available yet.".to_string());
        }
        Self::Detail(DetailModal::PerfReport {
            title: title.into(),
            lines,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyCommandRow {
    pub action: BusyCommandAction,
    pub label: &'static str,
    pub description: &'static str,
}

impl BusyCommandRow {
    pub fn queue() -> Self {
        Self {
            action: BusyCommandAction::QueueDeferred,
            label: "Queue for next run",
            description: "Apply after the current run finishes",
        }
    }

    pub fn open_read_only() -> Self {
        Self {
            action: BusyCommandAction::OpenReadOnly,
            label: "Open read-only view",
            description: "Inspect without touching the active run",
        }
    }

    pub fn cancel_current_run() -> Self {
        Self {
            action: BusyCommandAction::CancelCurrentRun,
            label: "Cancel current run",
            description: "Stop the active run, then decide again",
        }
    }

    pub fn dismiss() -> Self {
        Self {
            action: BusyCommandAction::Dismiss,
            label: "Dismiss",
            description: "Leave the current run untouched",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyCommandAction {
    QueueDeferred,
    OpenReadOnly,
    CancelCurrentRun,
    Dismiss,
}

/// Static axis definition backing the `/mode` picker. Each axis declares a
/// header label and one or more (key, axis_id, values) tuples that map onto
/// `ModeRow::Header` / `ModeRow::Value` rows. New axes are added here (and a
/// handler in `runtime_actions`); the picker widget, keymap, and reducer
/// don't need other changes.
#[derive(Debug)]
pub(crate) struct ModeAxisDef {
    pub header: &'static str,
    pub values: &'static [ModeValueDef],
}

/// One cyclable value row inside a `ModeAxisDef`.
#[derive(Debug)]
pub(crate) struct ModeValueDef {
    pub key: &'static str,
    pub axis: ModeAxisId,
    pub values: &'static [&'static str],
}

pub(crate) const MODE_AXES: &[ModeAxisDef] = &[
    ModeAxisDef {
        header: "Autonomy",
        values: &[ModeValueDef {
            key: "level",
            axis: ModeAxisId::Autonomy,
            values: &["ask", "conservative", "balanced", "auto-accept", "yolo"],
        }],
    },
    ModeAxisDef {
        header: "Self-review",
        values: &[ModeValueDef {
            key: "mode",
            axis: ModeAxisId::SelfReview,
            values: &["auto", "off", "ask", "on"],
        }],
    },
    ModeAxisDef {
        header: "Sandbox",
        values: &[
            ModeValueDef {
                key: "confinement",
                axis: ModeAxisId::SandboxConfinement,
                values: &["off", "on"],
            },
            ModeValueDef {
                key: "network",
                axis: ModeAxisId::SandboxNetwork,
                values: crate::sandbox::NetworkMode::LABELS,
            },
        ],
    },
];

/// Identifies which posture axis a `ModeRow::Value` writes through when the
/// user cycles it. The runtime-action dispatch uses this to pick the matching
/// holder (autonomy → `YoloMode`, sandbox → `CommandSandbox`) without coupling
/// the picker to any concrete setter signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeAxisId {
    Autonomy,
    SelfReview,
    SandboxConfinement,
    SandboxNetwork,
}

/// A single row in the `/mode` picker. Headers are axis labels and never
/// cycle; values carry the cycle order and the user's current position in it.
/// Adding a new axis means adding a `ModeAxisId` variant and the
/// corresponding entries in `MODE_AXES` — the picker doesn't need any other
/// changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeRow {
    Header(&'static str),
    Value {
        axis: ModeAxisId,
        /// Display label for the value row (e.g. `level`, `confinement`).
        key: &'static str,
        /// Cycle order. `current` indexes into this array; `cycled()` advances
        /// it modulo `values.len()`.
        values: &'static [&'static str],
        current: usize,
        /// Optional inline note shown after the value (e.g. `no backend`,
        /// `unenforced`). Not cyclable.
        note: Option<&'static str>,
    },
}

impl ModeRow {
    /// Whether this row is a selectable, cyclable value rather than an axis
    /// header. Navigation skips headers so the cursor only ever rests on a
    /// value the user can actually change.
    pub fn is_value(&self) -> bool {
        matches!(self, Self::Value { .. })
    }

    /// Advance `current` modulo `values.len()` for a `Value` row; `Header`
    /// rows are unchanged. Returns a fresh row with the new index so the
    /// picker can be reseeded on close/reopen.
    pub fn cycled(self, delta: i16) -> Self {
        match self {
            Self::Header(_) => self,
            Self::Value {
                axis,
                key,
                values,
                current,
                note,
            } => {
                let len = values.len() as i32;
                if len == 0 {
                    return self;
                }
                let delta = i32::from(delta);
                let next = (current as i32 + delta).rem_euclid(len) as usize;
                Self::Value {
                    axis,
                    key,
                    values,
                    current: next,
                    note,
                }
            }
        }
    }
}

/// Identifies a setting shown in the `/settings` screen, so the runtime
/// dispatch can apply a cycle (or open a picker) through the right holder
/// without the picker knowing any setter signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingId {
    Autonomy,
    SelfReview,
    WorkMode,
    Serenity,
    /// Vim editing in the composer.
    VimMode,
    /// Opt-in redacted lifecycle JSONL for `/bug` support bundles.
    SupportLog,
    HistoryCleanup,
    BudgetTurns,
    BudgetRunTime,
    BudgetGenerationTime,
    BudgetOutput,
    BudgetToolTime,
    BudgetParallelSubagents,
    BudgetSessionBilledTokens,
    BudgetSessionTurns,
    BudgetSessionOutput,
    BudgetSessionTime,
    BudgetSessionCost,
    AlertSessionBilledTokens,
    AlertSessionTurns,
    AlertSessionTime,
    AlertSessionCost,
    SandboxConfinement,
    SandboxNetwork,
    /// Default storage for newly entered provider credentials.
    CredentialStorage,
    /// Opens the model picker on activate.
    Model,
    /// Opens the theme picker on activate.
    Theme,
}

/// A row in `/settings`: a label, a collapsible section, a live choice, or a
/// link to a dedicated picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsRow {
    Header(&'static str),
    Section {
        label: &'static str,
        expanded: bool,
    },
    Choice {
        id: SettingId,
        key: &'static str,
        values: &'static [&'static str],
        current: usize,
        /// Inline caveat shown after the value (e.g. `no backend`); not cycled.
        note: Option<String>,
    },
    Action {
        id: SettingId,
        key: &'static str,
        /// Current value shown to the right (e.g. the model name / theme).
        value: String,
    },
}

impl SettingsRow {
    /// Whether this row begins a section of settings.
    pub fn is_header(&self) -> bool {
        matches!(self, Self::Header(_) | Self::Section { .. })
    }

    /// Whether the cursor may rest here when the row is visible.
    pub fn is_selectable(&self) -> bool {
        !matches!(self, Self::Header(_))
    }

    /// The `SettingId` for a choice or picker link.
    pub fn id(&self) -> Option<SettingId> {
        match self {
            Self::Header(_) | Self::Section { .. } => None,
            Self::Choice { id, .. } | Self::Action { id, .. } => Some(*id),
        }
    }

    /// Advance a `Choice` row's `current` modulo its values; other rows are
    /// unchanged. Returns a fresh row so the picker can update in place.
    pub fn cycled(self, delta: i16) -> Self {
        match self {
            Self::Choice {
                id,
                key,
                values,
                current,
                note,
            } => {
                let len = values.len() as i32;
                if len == 0 {
                    return Self::Choice {
                        id,
                        key,
                        values,
                        current,
                        note,
                    };
                }
                let next = (current as i32 + i32::from(delta)).rem_euclid(len) as usize;
                Self::Choice {
                    id,
                    key,
                    values,
                    current: next,
                    note,
                }
            }
            other => other,
        }
    }

    /// The cycled value label for a `Choice`, if this is one.
    pub fn choice_label(&self) -> Option<&'static str> {
        match self {
            Self::Choice {
                values, current, ..
            } => values.get(*current).copied(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanOpenMode {
    CleanContext,
    ResumeSourceSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartPlanMode {
    CleanContext,
    KeepContext,
    /// An agent for each task instead of one for the whole plan.
    Parallel,
}

impl StartPlanMode {
    pub const ONE_AGENT: &'static [Self] = &[Self::CleanContext, Self::KeepContext];
    pub const ALL: &'static [Self] = &[Self::CleanContext, Self::KeepContext, Self::Parallel];

    pub fn label(self) -> &'static str {
        match self {
            Self::CleanContext => "Start clean",
            Self::KeepContext => "Keep context",
            Self::Parallel => "In parallel",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::CleanContext => "Plan only",
            Self::KeepContext => "Plan + current transcript",
            Self::Parallel => "One agent per task (experimental)",
        }
    }
}

impl PlanOpenMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::CleanContext => "Load clean",
            Self::ResumeSourceSession => "Load session",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::CleanContext => "Plan only",
            Self::ResumeSourceSession => "Plan + transcript",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderRunSelection {
    pub provider: String,
    pub model: String,
    pub reasoning: ReasoningSelection,
}

impl From<&crate::session::SessionStore> for ProviderRunSelection {
    fn from(store: &crate::session::SessionStore) -> Self {
        Self {
            provider: store.provider_label().to_owned(),
            model: store.current_session().model.clone(),
            reasoning: store.current_session().reasoning,
        }
    }
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    AssistantDelta(String),
    AssistantDone,
    ReasoningDelta(String),
    /// A provider attempt is about to stream; marks the retraction floor for
    /// a possible `AttemptDiscarded` and breaks streamed-cell merging so the
    /// attempt's output lives in its own transcript cells.
    AttemptStarted,
    /// The streaming attempt was abandoned (retryable failure, generation
    /// budget, or terminal error): withdraw its streamed cells so a retry's
    /// re-stream cannot splice into abandoned text.
    AttemptDiscarded,
    /// The completed attempt's answer was held back by the run loop
    /// (truncation, finalization, a pending question, …): withdraw its
    /// streamed answer cells but keep its reasoning.
    AssistantRetracted,
    Thinking(String),
    ToolStarted {
        id: String,
        name: String,
        arguments: String,
        started_at: Instant,
        /// Authoritative wall-clock start in epoch ms, captured at emission.
        started_at_ms: i64,
    },
    ToolCallsStarted {
        calls: Vec<ToolCallStart>,
        started_at: Instant,
        /// Shared authoritative wall-clock start for the emitted batch.
        started_at_ms: i64,
    },
    ToolOutput {
        id: String,
        output: String,
        updated_at: Instant,
    },
    ToolResult {
        id: String,
        result: Box<crate::protocol::ToolResult>,
        observed_at: Instant,
        observed_at_ms: i64,
    },
    /// Ordered output fence used by lifecycle-sensitive tool completions.
    /// Applying it acknowledges that every prior event reached the reducer.
    OutputDeliveryBarrier(crate::output::OutputDeliveryMarker),
    /// Paths observed changing after an unstructured mutation such as Bash.
    WorkspaceChanged {
        paths: Vec<String>,
    },
    QueuedUserMessageSent {
        id: u64,
        text: String,
    },
    ContextUpdated(Box<crate::agent::ContextReport>),
    /// An immediate confirmation that should not be retained in the transcript.
    TransientStatus(String),
    Status(String),
    /// A context-compaction status; the app collapses consecutive ones.
    CompactionStatus(String),
    Error(UiError),
    Interrupted,
}

/// How an agent run ended, carried on [`RunEvent::Finished`]. An
/// interrupted run must be distinguishable from a clean finish *from the event
/// itself*: inferring it from UI state raced with `UiEvent::Interrupted`
/// (which resets the state to Idle first), making Ctrl+C on a phased run look
/// like a successful phase and auto-advance to the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRunOutcome {
    Completed,
    Incomplete(crate::agent::CompletionGuardFailure),
    Failed,
    Interrupted,
    BudgetExhausted(crate::run_budget::RunBudgetExhaustion),
    Waiting(crate::agent::WaitReason),
}

impl AgentRunOutcome {
    /// The one short, plain sentence the transcript shows for this run end, or
    /// `None` when the run should stay silent.
    ///
    /// Copy for every run end lives here so the TUI never leaks guard
    /// internals: `CompletionGuardFailure::detail` still reaches storage and
    /// the headless surface, but not the transcript. Exhaustive over the enum
    /// so a new variant fails to compile until it gets a line.
    pub(crate) fn status_line(&self) -> Option<String> {
        let line = match self {
            // A normal finish and a run that merely paused (peer, subagent,
            // background work, fresh plan) are not run ends the user needs
            // narrated.
            Self::Completed | Self::Waiting(_) => return None,
            Self::Interrupted => "Run interrupted.",
            Self::BudgetExhausted(reason) => {
                return Some(format!("Budget exhausted: {reason}."));
            }
            Self::Failed => "Agent stopped after repeated tool failures.",
            Self::Incomplete(failure) => match failure.outcome {
                crate::agent::CompletionFailureOutcome::Cancelled => {
                    "Agent stopped: reported cancellation."
                }
                crate::agent::CompletionFailureOutcome::Blocked => {
                    crate::agent::CompletionGap::blocker_message(&failure.gaps)
                        .unwrap_or("Agent stopped: unresolved blocker.")
                }
                crate::agent::CompletionFailureOutcome::Unverified => {
                    if failure
                        .gaps
                        .contains(&crate::agent::CompletionGap::TestPassUnconfirmed)
                    {
                        "No passing test result for the current files · run /test to verify."
                    } else if failure
                        .gaps
                        .contains(&crate::agent::CompletionGap::VerificationStale)
                    {
                        "Checks outdated · run /test on the current files."
                    } else {
                        "Requested checks not confirmed · run /test or the requested command."
                    }
                }
                crate::agent::CompletionFailureOutcome::Failed => {
                    if let Some(count) = crate::agent::CompletionGap::open_task_count(&failure.gaps)
                    {
                        let noun = if count == 1 { "task" } else { "tasks" };
                        return Some(format!(
                            "Stopped with {count} open {noun} · /work lists them"
                        ));
                    }
                    match failure.gaps.iter().find_map(|gap| match gap {
                        crate::agent::CompletionGap::ImplementationStall(turns) => Some(*turns),
                        _ => None,
                    }) {
                        Some(turns) => {
                            return Some(format!(
                                "Agent stopped after {turns} turns without progress."
                            ));
                        }
                        None => crate::agent::CompletionGap::unfinished_message(&failure.gaps)
                            .unwrap_or("Agent stopped with work still unfinished."),
                    }
                }
            },
        };
        Some(line.to_string())
    }
}

/// Notifications from asynchronous tasks, grouped by the state they update.
#[derive(Debug, Clone)]
pub enum RuntimeEvent {
    Run(RunEvent),
    Command(CommandEvent),
    Modal(ModalEvent),
    Peer(PeerEvent),
    Workspace(WorkspaceEvent),
    Update(UpdateEvent),
    TaskPanicked(UiError),
}

/// Lifecycle and model selection for a foreground agent run.
#[derive(Debug, Clone)]
pub enum RunEvent {
    Started,
    CompletionReport(Box<crate::completion_report::CompletionReport>),
    Finished(Result<AgentRunOutcome, UiError>),
    /// A `!` command ended. Its card already shows the outcome; an error means
    /// the command never started.
    ShellFinished(Result<(), UiError>),
    /// A run dispatch applied the persona's own model (per-mode `/model` entry
    /// or a custom agent's `model:`); update the provider/model/reasoning
    /// mirrors so the composer meta line names the model actually serving the
    /// run.
    PersonaModelApplied(Box<ProviderRunSelection>),
    /// The selection is durable even if the command's waiter was cancelled.
    ModelCommitted {
        session_id: crate::storage::SessionId,
        selection: Box<ProviderRunSelection>,
    },
}

/// Command results and changes to the shared catalog or task list.
#[derive(Debug, Clone)]
pub enum CommandEvent {
    McpPromptDraft {
        generation: u64,
        text: String,
    },
    Finished(Box<CommandOutcomeEvent>),
    CatalogReloaded {
        model_catalog: Arc<crate::model_catalog::ModelCatalog>,
        registry: Arc<crate::provider::ProviderRegistry>,
        outcome: Box<CommandOutcomeEvent>,
    },
    BackgroundTaskRemovalFinished {
        task_id: String,
        error: Option<UiError>,
    },
}

/// Asynchronous replies scoped to an open modal and its request generation.
#[derive(Debug, Clone)]
pub enum ModalEvent {
    /// Background work behind the `/finish` form is done.
    Finish {
        request_id: u64,
        update: crate::tui::finish::FinishUpdate,
    },
    WizardFetchFinished {
        request_id: u64,
        result: Result<crate::tui::local_model_wizard::WizardFetchOutcome, UiError>,
    },
    /// A background agent-composer description-extension call finished. Guarded by
    /// `request_id` against a stale reply landing in a reused modal.
    ComposerDescriptionExtended {
        request_id: u64,
        result: Result<String, UiError>,
    },
    /// The answer to a `/btw` question, or why there is none.
    SideQuestionAnswered {
        request_id: u64,
        result: Result<String, crate::agent::side_question::SideQuestionError>,
    },
    /// One source in a `/refresh` cycle finished. `generation` must match the
    /// open `ModalKind::Refresh` generation; stale events are dropped.
    RefreshSourceCompleted {
        generation: u64,
        index: usize,
        source: crate::commands::RefreshSourceState,
    },
    /// Every source in a `/refresh` cycle has settled; the modal can mark the
    /// refresh as finished if its generation still matches.
    RefreshAllSourcesCompleted { generation: u64 },
}

/// Peer deliveries and live status changes consumed by the event loop.
#[derive(Debug, Clone)]
pub enum PeerEvent {
    /// The peer watcher claimed inter-agent messages addressed to this session
    /// (peers P2); render them as blue chat messages. Only emitted non-empty.
    MessagesArrived(Vec<crate::storage::LeasedPeerMessage>),
    /// The live-peer set/claims/changed-files changed since the last poll
    /// (peers P5); refresh the `/peers` view if it is open. Only emitted on an
    /// actual change.
    OverviewChanged(Vec<crate::peer::PeerOverview>),
    /// The count of peer messages that have arrived but not yet been injected
    /// into the agent (parked, awaiting the next turn) changed. Drives the
    /// composer "peers waiting" badge; self-heals to 0 once a turn drains them.
    /// Only emitted on an actual change.
    InboxChanged(usize),
}

/// Repository observations from background watchers.
#[derive(Debug, Clone)]
pub enum WorkspaceEvent {
    /// The async repository-map build finished; inject it into the agent's
    /// context. Carries the rendered, non-empty map.
    RepoMapReady(String),
    /// Project prompts read after automatic history cleanup.
    PromptHistory(Vec<(crate::storage::SessionId, String)>),
    /// The git branch changed since the last poll (e.g. the user ran
    /// `git checkout` in another terminal). Carries the new branch, or `None`
    /// when the working copy left a branch (detached HEAD) or the repo went
    /// away. Only emitted on an actual change.
    BranchChanged(Option<String>),
}

/// Startup notices and explicit self-update results.
#[derive(Debug, Clone)]
pub enum UpdateEvent {
    /// The startup self-update task staged a new binary or found an update it
    /// could not install. Rendered as a persistent composer-meta hint; sent at
    /// most once per session.
    Notice(String),
    /// A `/update` background run finished; render the outcome as a transcript
    /// status/error row. `staged_notice` additionally arms the persistent
    /// composer-meta hint (the same surface as the startup check) when a
    /// binary was staged or an update exists that could not be installed.
    CommandFinished {
        message: String,
        kind: CommandOutputKind,
        staged_notice: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct UiError {
    pub title: String,
    pub detail: String,
}

impl UiError {
    pub(crate) const INVALID_REQUEST: &str = "Provider rejected the request";
    pub(crate) const AFTER_TOOLS: &str = "Provider failed after tool use";
    pub(crate) const SAVE_GUIDANCE: &str =
        "Edits may still be on disk. Review your files and run /doctor before retrying.";

    /// Terminal errors become durable transcript rows. Keep database
    /// diagnostics, including nested causes and trigger messages, out of both.
    pub(crate) fn session_save_failed() -> Self {
        Self::new("Session progress not saved", Self::SAVE_GUIDANCE)
    }

    pub(crate) fn session_save_reason() -> String {
        let message = Self::session_save_failed();
        format!("{}. {}", message.title, message.detail)
    }

    pub fn new(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum CommandOutcomeEvent {
    Applied {
        /// A canceled command can finish after its replacement starts. Tag
        /// asynchronous results with the generation active at dispatch.
        generation: Option<u64>,
        clear_transcript: bool,
        messages: Vec<CommandOutputEvent>,
        provider: Option<Box<ProviderRunSelection>>,
        context_report: Option<Box<crate::agent::ContextReport>>,
        quit: bool,
        open_modal: Option<ModalKind>,
    },
}

impl CommandOutcomeEvent {
    pub(in crate::tui) fn failed(generation: u64, text: String) -> Self {
        Self::Applied {
            generation: Some(generation),
            clear_transcript: false,
            messages: vec![CommandOutputEvent {
                kind: CommandOutputKind::Error,
                text,
            }],
            provider: None,
            context_report: None,
            quit: false,
            open_modal: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommandOutputEvent {
    pub kind: CommandOutputKind,
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum ModelPickerAction {
    InputChar(char),
    InputBackspace,
    Move(i16),
    MovePane(i16),
    AssignShortcut(crate::model_role::ModelShortcutKey),
    Submit,
}
#[derive(Debug, Clone)]
pub enum PlanPickerAction {
    InputChar(char),
    InputBackspace,
    Move(i16),
    Submit,
    DeleteSelected,
}
#[derive(Debug, Clone)]
pub enum AgentComposerAction {
    InputChar(char),
    Backspace,
    Paste(String),
    Move(i16),
    Toggle(i16),
    Back,
    NextPage,
    Submit,
    ExtendDescription,
    OpenModelPicker,
    DeleteModel,
    Cursor(crate::tui::agent_composer::CursorMotion),
    DeleteForward,
    InsertNewline,
}
#[derive(Debug, Clone)]
pub enum LocalModelWizardAction {
    InputChar(char),
    MoveTextCursor(i16),
    Backspace,
    Paste(String),
    MoveField(i16),
    MoveModel(i16),
    Toggle,
    CycleChoice(i16),
    Submit,
    Back,
}
#[derive(Debug, Clone)]
pub enum ProviderManagerAction {
    Move(i16),
    BeginSearch,
    SearchChar(char),
    SearchBackspace,
    SearchExit,
    ClearFilter,
    Add,
    Edit,
    ShowDetail,
    Remove,
}
#[derive(Debug, Clone)]
pub enum PermissionsManagerAction {
    Move(i16),
    Delete,
    BeginSearch,
    SearchChar(char),
    SearchBackspace,
    SearchExit,
    ClearFilter,
}
#[derive(Debug, Clone)]
pub enum MemoryAddWizardAction {
    MoveField(i16),
    InputChar(char),
    Backspace,
    CycleValue(i16),
    ToggleValue,
    Submit,
    Back,
}

/// Actions local to infrequently used modal families. Keeping these under one
/// top-level action avoids expanding `AppAction` for every key in a modal that
/// has its own state and runtime effects.
#[derive(Debug, Clone)]
pub enum ModalControlAction {
    McpServers(McpServersAction),
    Sandbox(SandboxAction),
    ThemePicker(ThemePickerAction),
    BusyCommand(BusyCommandModalAction),
    ModePicker(ModePickerAction),
}

#[derive(Debug, Clone)]
pub enum McpServersAction {
    Move(i16),
    Toggle,
    Reload,
    Authorize,
}

#[derive(Debug, Clone)]
pub enum SandboxAction {
    Move(i16),
    Toggle,
}

#[derive(Debug, Clone)]
pub enum ThemePickerAction {
    Move(i16),
    /// Use the selected theme while the terminal has this background.
    UseFor(crate::tui::theme::auto::Background),
    Submit,
    Cancel,
}

#[derive(Debug, Clone)]
pub enum BusyCommandModalAction {
    Move(i16),
    Submit,
}

#[derive(Debug, Clone)]
pub enum ModePickerAction {
    /// Move the `/mode` picker cursor. Delta is clamped against the rows
    /// length. On `Header` rows, Enter/Right jump to the next value row of
    /// the same axis instead of cycling.
    Move(i16),
    /// Cycle the focused `/mode` value row by `delta` (positive = forward).
    /// On `Header` rows this is a no-op; runtime handlers can also use it
    /// to advance the value at a specific axis when invoked programmatically.
    Cycle(i16),
}

impl From<McpServersAction> for ModalControlAction {
    fn from(action: McpServersAction) -> Self {
        Self::McpServers(action)
    }
}

impl From<SandboxAction> for ModalControlAction {
    fn from(action: SandboxAction) -> Self {
        Self::Sandbox(action)
    }
}

impl From<ThemePickerAction> for ModalControlAction {
    fn from(action: ThemePickerAction) -> Self {
        Self::ThemePicker(action)
    }
}

impl From<BusyCommandModalAction> for ModalControlAction {
    fn from(action: BusyCommandModalAction) -> Self {
        Self::BusyCommand(action)
    }
}

impl From<ModePickerAction> for ModalControlAction {
    fn from(action: ModePickerAction) -> Self {
        Self::ModePicker(action)
    }
}

#[derive(Debug, Clone)]
pub enum AppAction {
    Core(CoreAction),
    Input(InputAction),
    Scroll(ScrollAction),
    Transcript(TranscriptAction),
    Context(ContextAction),
    Modal(ModalAction),
    Effect(EffectAction),
    ExecutionGroup(ExecutionGroupAction),
    Picker(PickerAction),
}

/// Actions handled by the core reducer.
#[derive(Debug, Clone)]
pub enum CoreAction {
    Tick,
    /// `/bonsai` — reseed and regrow the decorative trees (welcome screen and
    /// todo sidebar).
    ReplantBonsai,
    /// Toggle "copy mode": release mouse capture so the terminal handles native
    /// click-drag text selection, or re-enable in-app mouse (scroll/click). The
    /// run loop reconciles the terminal to `AppState::mouse_capture`.
    ToggleMouseCapture,
    ToggleView,
    SetView(View),
    /// Cycle the approval level along the confined ladder (Alt+M). The shared
    /// holder is updated in `runtime_actions`, which mirrors it via
    /// `SetApprovalLevel`.
    CycleApprovalLevel,
    /// Set the approval level directly. The enforcement holder is driven
    /// separately by the dispatcher; this only mirrors it into view state.
    SetApprovalLevel(crate::tool::ApprovalLevel),
    /// Mirror the live agent's work mode into view state.
    SetWorkModes(crate::work_mode::WorkModes),
    /// Toggle the TUI-only calm transcript presentation.
    SetSerenityMode(bool),
    ImplementPlan,
    SetShutdownNotice(Option<String>),
    SetTaskState(TaskState),
    CommandOutput {
        kind: CommandOutputKind,
        text: String,
    },
    /// Render an inter-agent chat message (peers P2) as a blue message in the
    /// conversation flow. `session_id` is the other end; `outgoing` marks a
    /// message this session sent.
    PeerMessage {
        source_message_id: Option<i64>,
        delivery_receipt: Option<crate::storage::PeerDeliveryReceipt>,
        session_id: i64,
        outgoing: bool,
        text: String,
    },
    /// Update the parked-inbox count shown in the composer meta line (peers): the
    /// number of peer messages awaiting injection on the next turn.
    PeerInboxChanged {
        count: usize,
    },
    #[cfg(test)]
    ProviderModelChanged {
        provider: String,
        model: String,
        reasoning: ReasoningSelection,
    },
    SetFocus(Focus),

    Agent(UiEvent),
    Runtime(RuntimeEvent),
}

/// Actions handled by the input reducer.
#[derive(Debug, Clone)]
pub enum InputAction {
    DraftNextStep,
    PreviewPaste,
    RestoreUnsent,
    EditRejected,
    InputChar(char),
    Backspace,
    /// A key for Vim editing, sent only while that is turned on.
    Vim(crate::tui::app::VimKey),
    ComposerUndo,
    ComposerRedo,
    ClearInput,
    SubmitInput(String),
    SubmitCommandInput(String),
    Queue(QueueAction),
    InsertNewline,
    PasteText(String),
    /// Read the system clipboard and paste its image (preferred) or text into
    /// the composer. Intercepted in the event loop (it needs clipboard + model
    /// catalog access) rather than handled purely in the reducer.
    PasteFromClipboard,
    /// Insert an already-encoded pasted image as an `[Image N]` chip.
    PasteImage {
        base64: String,
        byte_len: usize,
        width: u32,
        height: u32,
    },
    HistoryPrev,
    HistoryNext,
    CompleteInputTo(String),
    CompleteInputRange {
        start: usize,
        end: usize,
        replacement: String,
    },
    CursorLeft,
    CursorRight,
    CursorUp,
    CursorDown,
    CursorStart,
    CursorEnd,
    CursorWordLeft,
    CursorWordRight,
    DeleteForward,
    DeleteWordBack,
    DeleteToLineStart,
    DeleteToLineEnd,
    CompletionMove(i16),
    CompletionDismiss,
    ExtendCursorLeft,
    ExtendCursorRight,
    ExtendCursorUp,
    ExtendCursorDown,
    ExtendCursorStart,
    ExtendCursorEnd,
    ComposerClick {
        char_index: usize,
        kind: crate::tui::app::SelectionKind,
        column: u16,
        row: u16,
    },
    ComposerDrag {
        char_index: usize,
    },
    ComposerSelectAll,
}

/// Changes to follow-up inputs and deferred commands.
#[derive(Debug, Clone)]
pub enum QueueAction {
    SteerInput {
        id: u64,
        /// Placeholder text shown in the transcript's queued row.
        text: String,
        /// Composer snapshot (buffer + chip payloads) for withdraw-restore.
        content: crate::tui::app::ComposerContent,
        mode: crate::agent::AgentMode,
    },
    QueueNextInput {
        id: u64,
        /// Placeholder text shown in the transcript's queued row.
        text: String,
        /// Composer snapshot (buffer + chip payloads) for withdraw-restore.
        content: crate::tui::app::ComposerContent,
        mode: crate::agent::AgentMode,
    },
    /// Turn an already-queued message into the foreground replacement.
    PromoteQueuedInputToSteer {
        id: u64,
    },
    QueueDeferredCommand {
        input: String,
        label: String,
    },
    QueueDeferredModelSelection {
        input: String,
        label: String,
        selection: crate::tui::pickers::ModelSelection,
    },
    RemoveDeferredCommand {
        id: u64,
    },
    CancelQueuedInput {
        id: u64,
    },
    CancelFocusedQueuedInput,
    WithdrawQueuedInput,
    DropQueuedInput,
}

/// Actions handled by the scroll reducer.
#[derive(Debug, Clone)]
pub enum ScrollAction {
    /// Page-scroll the composer. The sign is interpreted as up/down; the
    /// body height is resolved in the reducer so the keymap doesn't have
    /// to know the live layout (completion popover changes the body).
    ComposerPage(i16),
    /// Set the composer scroll to an absolute visual row. Used by
    /// Ctrl+Home/Ctrl+End and the (future) mouse-wheel "jump" path.
    SetComposerScroll(u16),
    /// Shift+PageUp/PageDown: scroll one page AND extend the text selection
    /// by moving the cursor one page. The sign is up/down.
    ExtendComposerByPage(i16),
    ScrollCurrent(i16),
    SetCurrentScroll(usize),
    ScrollTop,
    ScrollBottom,
    ScrollSidebar(i16),
    /// Resume following the live phase and its active or first pending task.
    FollowSidebar,
    MoveSidebarLink {
        down: bool,
    },
    SetSidebarScroll(u16),
    /// Browse phases in the todo card while it has focus. Sign = direction;
    /// `i16::MIN`/`MAX` jump to the first/last phase. No wrap; inert unless the
    /// plan has multiple phases.
    MoveTodoPhase(i16),
    ScrollPlan(i16),
    SetPlanScroll(u16),
    ScrollModal(i16),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ToolTab {
    #[default]
    Results,
    Command,
    Access,
    Raw,
}

impl ToolTab {
    pub(crate) const ALL: [Self; 4] = [Self::Results, Self::Command, Self::Access, Self::Raw];
}

/// Actions handled by the transcript reducer.
#[derive(Debug, Clone)]
pub enum TranscriptAction {
    Inspect(crate::tui::inspect::Action),
    MoveTranscriptFocus(i16),
    FocusTranscriptFirst,
    FocusTranscriptLast,
    OpenFocusedDetail,
    OpenToolDetail(String),
    SelectToolTab(ToolTab),
    ToolFind(crate::tui::tool_find::Action),
    /// Open the findings detail modal at the most-severe finding.
    OpenPlanFindings,
    /// Move between findings within the open findings modal (clamped).
    CyclePlanFinding(i16),
    /// From the findings modal, jump to the focused finding's source tool card
    /// if its evidence id still resolves in the transcript; no-op otherwise.
    OpenFindingEvidence,
    OpenDiffPreview(String),
    TranscriptClick {
        position: crate::tui::app::TranscriptPosition,
        kind: crate::tui::app::SelectionKind,
        extend: bool,
        column: u16,
        row: u16,
    },
    TranscriptDrag {
        position: crate::tui::app::TranscriptPosition,
        scroll_delta: i16,
    },
    PlanClick {
        position: crate::tui::app::PlanPosition,
        kind: crate::tui::app::SelectionKind,
        column: u16,
        row: u16,
    },
    PlanDrag {
        position: crate::tui::app::PlanPosition,
        scroll_delta: i16,
    },
    /// Move the transcript selection caret by N rendered lines, extending
    /// the selection. Negative = up, positive = down. Wraps across item
    /// boundaries.
    ExtendTranscriptCursor(i16),
    /// Select the whole transcript (anchor = (0, 0), caret = last).
    TranscriptSelectAll,
    /// The left mouse button was released. Finalizes a pointer-driven text
    /// selection by copying it once (see the transcript reducer), so the copy
    /// notice fires on release rather than on every drag tick.
    PointerSelectionEnd,
    ClearSelection,
    /// A click landed inside a modal body. `kind` encodes single/double/triple.
    ModalClick {
        offset: usize,
        kind: crate::tui::app::SelectionKind,
        column: u16,
        row: u16,
    },
    /// A drag (left button held) landed inside a modal body.
    ModalDrag {
        offset: usize,
    },
}

/// Actions handled by the context reducer.
#[derive(Debug, Clone)]
pub enum ContextAction {
    OpenContextModal,
    OpenEpisodesModal,
    OpenContextPreviewModal(Box<crate::agent::ContextReport>),
    RefreshContextModal(Box<crate::agent::ContextReport>),
    ContextMove(i16),
    ContextToggleSelected,
    ContextPinSelected,
    ContextDropSelected,
    ContextStubSelected,
    ContextRestoreSelected,
    ContextToggleView,
    ContextPreviousView,
    /// Tick or untick the selected overview row.
    ContextTickSelected,
    /// Tick the rows the overview's hint names.
    ContextTickHinted,
    ContextUndo,
    ContextCompact,
    ContextClick {
        row_index: usize,
    },
    ContextExpandSelected,
    ContextCollapseSelected,
}

/// Only agent questions opt into alternatives. A note keeps its original
/// selections even when a hidden prompt is rebuilt with the cursor at zero.
#[derive(Debug, Clone, Default)]
pub enum QuestionMode {
    #[default]
    Fixed,
    Choose,
    Other,
    Note(Vec<usize>),
}

impl QuestionMode {
    pub(crate) fn editing(&self) -> bool {
        matches!(self, Self::Other | Self::Note(_))
    }
}

/// Actions handled by the modal reducer.
#[derive(Debug, Clone)]
pub enum ModalAction {
    /// Copy the whole answer of a `/btw` question.
    CopySideAnswer,
    EditSavedSearch(crate::tui::filter::Edit),
    FilterHelp(crate::tui::filter::Edit),
    MoveHelp(i16),
    InsertHelpCommand,
    EpisodesMove(i16),
    DraftEpisodeRecall,
    OpenTaskList,
    RefreshTaskList {
        tasks: Vec<crate::background::BackgroundTaskSnapshot>,
    },
    TaskListMove(i16),
    TaskListDeleteSelected,
    SetTaskListStatus(Option<String>),
    OpenPeerList {
        peers: Vec<crate::peer::PeerOverview>,
    },
    RefreshPeerList {
        peers: Vec<crate::peer::PeerOverview>,
    },
    PeerListMove(i16),
    DoctorMove(i16),
    OpenUsageDashboard {
        dashboard: Box<crate::storage::UsageDashboard>,
    },
    /// Move the selection in the `/refresh` modal.
    RefreshMove(i16),
    /// Close the `/refresh` modal.
    RefreshClose,
    /// Replace the source at `index` in the open `/refresh` modal. Stale iff
    /// `generation` doesn't match the modal's generation.
    RefreshSourceUpdate {
        generation: u64,
        index: usize,
        source: crate::commands::RefreshSourceState,
    },
    /// Mark the `/refresh` modal as finished (every source settled).
    RefreshFinished {
        generation: u64,
    },
    /// Cycle the `/usage` tab by the given step (wraps both ways).
    UsageDashboardCycleTab(i8),
    UsageDashboardSelectTab(UsageTab),
    OpenSubtaskList,
    RefreshSubtaskList {
        subtasks: Vec<crate::subagent::SubagentSnapshot>,
    },
    SubtaskListMove(i16),
    SubtaskListSetPane(SubtaskListPane),
    SubtaskListTogglePane,
    /// Clear the selected `/subagents` agent's model override so its next run
    /// inherits the default (session) model again.
    SubtaskClearModelOverride,
    OpenModal(ModalKind),
    CloseModal,
    OnboardingMove(i16),
    OnboardingSubmit,
    /// Text typed on the trust screen, kept for the composer behind it.
    OnboardingType(char),
    /// `/memory`: move the exact-row selection.
    MemoryManagerMove(i16),
    /// Toggle the selected memory entry enabled/disabled.
    MemoryManagerToggleEnabled,
    /// Delete the selected memory entry.
    MemoryManagerDelete,
    /// Open the add-memory wizard from the manager.
    MemoryManagerAdd,
    /// Edit the selected memory entry in the wizard (prefilled, identity kept).
    MemoryManagerEdit,
    /// Move between wizard fields.
    MemoryAddWizard(MemoryAddWizardAction),
    /// `/settings`: move the cursor between selectable rows (skips headers).
    SettingsMove(i16),
    /// A decision on one of the approval prompts (permission, sandbox
    /// escalation, web domain, extension tool, hook trust). The five prompt
    /// families share the AllowOnce / AllowSession / AllowProject / Deny
    /// shape; `family` names the prompt and `decision` names the tier.
    /// `tui::runtime_actions` maps the tier onto the family's outcome type
    /// (`PermissionDecision`, or `EscalationDecision` for sandbox escapes).
    PromptDecision {
        family: PromptFamily,
        decision: PromptDecision,
    },
    ExplainDenial,
    DenialEdit(crate::tui::filter::Edit),
    SubmitDenial(u64),
    ResetPermissionToolTimer {
        command: String,
        /// Supplied by the caller so the reducer stays a pure, clock-free
        /// state transition.
        at: std::time::Instant,
    },
    QuestionReply(QuestionMode),
    QuestionMove(i16),
    QuestionToggle,
    /// Edit the typed answer to a question without options.
    QuestionEdit(crate::tui::filter::Edit),
    QuestionSubmit,
    QuestionCancel,
    Controls(ModalControlAction),
}

/// Runtime-only requests consumed before reduction.
#[derive(Debug, Clone)]
pub enum EffectAction {
    AnswerConfirmation(bool),
    ReturnToPickerParent,
    UseCodingModel,
    ChooseModel,
    /// `/refresh` — open the live refresh-status modal and spawn the async
    /// driver. Runtime handler (`runtime_actions`) owns the spawn.
    StartRefresh,
    /// Open the model picker to override the selected `/subagents` agent's model.
    SubtaskOverrideModel,
    OnboardingSkip,
    SubmitSavedSearch,
    PlanDiscardConfirmSubmit,
    Finish(crate::tui::finish::FinishInput),
    /// Move in the rewind or the fork list.
    CheckpointMove(i16),
    RewindSubmit(crate::recovery::rewind::RewindMode),
    ForkSubmit,
    AgentBrowserAdd,
    AgentBrowserEdit,
    AgentBrowserDelete,
    AgentBrowserToggleEnabled,
    /// Remove the selected custom provider / disable the selected built-in
    /// (or re-enable a disabled built-in directly).
    ProviderRemoveConfirmSubmit,
    ProviderRemoveConfirmCancel,
    /// Enable/disable the selected built-in skill (writes `.disabled`, reloads).
    SkillManagerToggleDisabled,
    /// Load the selected skill's body into the conversation, or unload it if it
    /// is already loaded.
    SkillManagerToggleLoaded,
    /// Cycle the selected `Choice` setting by `delta` and apply it live.
    SettingsCycle(i16),
    /// Activate the selected row: open the model/theme picker for an `Action`,
    /// or cycle forward for a `Choice`.
    SettingsActivate,
    AgentDeleteConfirmSubmit,
    AgentDeleteConfirmCancel,
}

/// Actions handled by the execution group reducer.
#[derive(Debug, Clone)]
pub enum ExecutionGroupAction {
    OpenExecutionGroup { group_id: u64 },
    ToggleExecutionGroup { group_id: u64 },
    ExecutionGroupMoveSelection { delta: i16 },
    ClearExecutionGroupSelection,
    OpenSelectedExecutionGroupTool,
    OpenSelectedExecutionGroupDiff,
}

/// Actions handled by the picker reducer.
#[derive(Debug, Clone)]
pub enum PickerAction {
    ApiKeyInputChar(char),
    ApiKeyInputBackspace,
    ApiKeyInputSubmit,
    ApiKeyInputPaste(String),
    ApiKeyInputMoveField(i16),
    ApiKeyOriginCycle(i16),
    ApiKeyPersistenceToggle,
    AuthorizeProviderPickerMove(i16),
    /// Append a typed character to the authorize picker's filter (resets cursor).
    AuthorizeProviderPickerInputChar(char),
    /// Delete the last character of the authorize picker's filter.
    AuthorizeProviderPickerInputBackspace,
    AuthorizeProviderPickerSubmit,
    UnauthorizeProviderPickerMove(i16),
    /// Append a typed character to the unauthorize picker's filter (resets cursor).
    UnauthorizeProviderPickerInputChar(char),
    /// Delete the last character of the unauthorize picker's filter.
    UnauthorizeProviderPickerInputBackspace,
    UnauthorizeProviderPickerSubmit,
    UnauthorizeConfirmSubmit,
    ModelPicker(ModelPickerAction),
    History(HistoryAction),
    EditPromptFilter(crate::tui::filter::Edit),
    MovePrompt(i16),
    RecallPrompt,
    SessionBrowse(crate::tui::session_picker::BrowserAction),
    SessionToggleArchive,
    SessionPickerSubmit,
    SessionPickerDeleteSelected,
    SessionDeleteConfirmSubmit,
    PlanPicker(PlanPickerAction),
    PlanOpenChoiceMove(i16),
    PlanOpenChoiceSubmit,
    StartPlanChoiceMove(i16),
    StartPlanChoiceSubmit,
    BudgetWarningMove(i16),
    BudgetWarningSubmit,
    PlanDeleteConfirmSubmit,
    ReviewScopePickerMove(i16),
    ReviewScopePickerSubmit,
    LocalModelWizard(LocalModelWizardAction),
    AgentBrowserMove(i16),
    /// `/providers` manager: move the list selection.
    ProviderManager(ProviderManagerAction),
    /// Close the provider detail view and return to the manager list.
    ProviderDetailBack,
    /// Skills manager (`/skills`): move the list selection (resets detail scroll).
    SkillManagerMove(i16),
    /// `/permissions`: move the selection over the filtered rule list.
    PermissionsManager(PermissionsManagerAction),
    AgentComposer(AgentComposerAction),
    SetActiveSavedPlan(Option<SavedPlanId>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Idle,
    Running,
    Cancelling,
    Command,
    /// A `!` command from the composer is running.
    Shell,
    Exiting,
}

impl TaskState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Command => "command",
            Self::Shell => "shell",
            Self::Exiting => "exiting",
        }
    }

    pub fn is_busy(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutputKind {
    Status,
    Error,
    /// A context-compaction status; rendered like `Status` but kept as a
    /// distinct kind so consecutive rows collapse instead of piling up.
    CompactionStatus,
}

impl CommandOutputKind {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Error => "command_error",
            Self::CompactionStatus => "compaction_status",
        }
    }

    pub fn message_role(self) -> &'static str {
        match self {
            Self::Status | Self::CompactionStatus => "system",
            Self::Error => "error",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Error => "command error",
            Self::CompactionStatus => "context compacted",
        }
    }
}

impl DetailModal {
    pub(crate) fn context(report: crate::agent::ContextReport) -> Self {
        Self::Context(Box::new(crate::tui::app::ContextInspector::new(report)))
    }
}

/// Project groups ordered by their most recently updated task.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryPicker {
    pub projects: Vec<crate::tui::session_picker::HistoryProject>,
    pub parent: crate::tui::session_picker::SessionPosition,
    pub project: Option<usize>,
    pub cursor: usize,
    pub confirming: bool,
    pub notice: String,
}

impl HistoryPicker {
    /// The open project’s sessions, or None in the project list.
    pub fn selected_project(&self) -> Option<&[crate::storage::HistoryEntry]> {
        Some(&self.projects.get(self.project?)?.entries)
    }

    pub fn row_count(&self) -> usize {
        self.selected_project()
            .map_or(self.projects.len(), <[_]>::len)
    }

    /// The exact rows covered by a deletion at the current cursor.
    pub fn targets(&self) -> &[crate::storage::HistoryEntry] {
        match self.selected_project() {
            Some(entries) => entries
                .get(self.cursor)
                .map(std::slice::from_ref)
                .unwrap_or_default(),
            None => self
                .projects
                .get(self.cursor)
                .map(|project| project.entries.as_slice())
                .unwrap_or_default(),
        }
    }
}

/// Navigation and confirmed deletion in the project history picker.
#[derive(Debug, Clone, Copy)]
pub enum HistoryAction {
    Open,
    Sessions,
    Move(i16),
    Enter,
    Back,
    Delete,
    Confirm,
}

#[cfg(test)]
mod tests {
    use super::{AgentRunOutcome, CommandOutputKind};
    use crate::agent::{CompletionFailureOutcome, CompletionGap, CompletionGuardFailure};

    fn incomplete(outcome: CompletionFailureOutcome, gaps: Vec<CompletionGap>) -> AgentRunOutcome {
        AgentRunOutcome::Incomplete(CompletionGuardFailure {
            outcome,
            gaps,
            // Technical guard copy: `status_line` must never surface it.
            detail: "Completion rejected: 1 todo(s) pending; review missing.".to_string(),
        })
    }

    #[test]
    fn command_output_kind_db_strings_and_labels_are_stable() {
        assert_eq!(CommandOutputKind::Status.as_db_str(), "status");
        assert_eq!(CommandOutputKind::Status.message_role(), "system");
        assert_eq!(CommandOutputKind::Status.label(), "status");
        assert_eq!(CommandOutputKind::Error.as_db_str(), "command_error");
        assert_eq!(CommandOutputKind::Error.message_role(), "error");
        assert_eq!(CommandOutputKind::Error.label(), "command error");
        assert_eq!(
            CommandOutputKind::CompactionStatus.as_db_str(),
            "compaction_status"
        );
        assert_eq!(CommandOutputKind::CompactionStatus.message_role(), "system");
        assert_eq!(
            CommandOutputKind::CompactionStatus.label(),
            "context compacted"
        );
    }

    #[test]
    fn normal_and_paused_runs_stay_silent() {
        assert_eq!(AgentRunOutcome::Completed.status_line(), None);
        // A wait is not a run end: printing a line would read as a stop.
        assert_eq!(
            AgentRunOutcome::Waiting(crate::agent::WaitReason::StartNewPlan).status_line(),
            None
        );
    }

    #[test]
    fn interrupted_run_reports_the_interrupt() {
        assert_eq!(
            AgentRunOutcome::Interrupted.status_line().as_deref(),
            Some("Run interrupted.")
        );
    }

    #[test]
    fn budget_line_keeps_the_typed_reason_verbatim() {
        let reason = crate::run_budget::RunBudgetExhaustion::MaxTurns { limit: 25 };
        assert_eq!(
            AgentRunOutcome::BudgetExhausted(reason).status_line(),
            Some(format!("Budget exhausted: {reason}."))
        );
    }

    #[test]
    fn failed_run_reports_repeated_tool_failures() {
        assert_eq!(
            AgentRunOutcome::Failed.status_line().as_deref(),
            Some("Agent stopped after repeated tool failures.")
        );
    }

    #[test]
    fn guard_rejection_lines_follow_the_typed_outcome() {
        assert_eq!(
            incomplete(
                CompletionFailureOutcome::Unverified,
                vec![CompletionGap::TestPassUnconfirmed],
            )
            .status_line()
            .as_deref(),
            Some("No passing test result for the current files · run /test to verify.")
        );
        let cases = [
            (
                CompletionFailureOutcome::Cancelled,
                "Agent stopped: reported cancellation.",
            ),
            (
                CompletionFailureOutcome::Blocked,
                "Agent stopped: unresolved blocker.",
            ),
            (
                CompletionFailureOutcome::Unverified,
                "Requested checks not confirmed · run /test or the requested command.",
            ),
        ];
        for (outcome, expected) in cases {
            assert_eq!(
                incomplete(outcome, vec![CompletionGap::VerificationMissing])
                    .status_line()
                    .as_deref(),
                Some(expected),
                "unexpected copy for {outcome:?}"
            );
        }
    }

    #[test]
    fn stop_lines_distinguish_missing_changes_from_denied_actions() {
        let missing = CompletionGap::WorkspaceMutationMissing;
        assert_eq!(
            incomplete(
                CompletionFailureOutcome::Failed,
                vec![missing.clone(), CompletionGap::VerificationMissing]
            )
            .status_line()
            .as_deref(),
            Some("Bonsai could not confirm the requested workspace change.")
        );
        assert_eq!(
            incomplete(
                CompletionFailureOutcome::Blocked,
                vec![
                    missing,
                    CompletionGap::PermissionDenied("private command".into())
                ]
            )
            .status_line()
            .as_deref(),
            Some("An action was denied. No workspace change was confirmed.")
        );
    }

    #[test]
    fn implementation_stall_line_interpolates_the_gap_count() {
        assert_eq!(
            incomplete(
                CompletionFailureOutcome::Failed,
                vec![
                    CompletionGap::ReviewMissing,
                    CompletionGap::ImplementationStall(18),
                ],
            )
            .status_line()
            .as_deref(),
            Some("Agent stopped after 18 turns without progress.")
        );
    }

    #[test]
    fn unfinished_status_counts_open_tasks_and_keeps_other_failures_distinct() {
        assert_eq!(
            incomplete(
                CompletionFailureOutcome::Failed,
                vec![CompletionGap::PendingTodos(1)],
            )
            .status_line()
            .as_deref(),
            Some("Stopped with 1 open task · /work lists them")
        );
        assert_eq!(
            incomplete(
                CompletionFailureOutcome::Failed,
                vec![
                    CompletionGap::PendingTodos(2),
                    CompletionGap::InProgressTodos(1)
                ],
            )
            .status_line()
            .as_deref(),
            Some("Stopped with 3 open tasks · /work lists them")
        );
        // An empty gap list must not degrade into an empty line.
        assert_eq!(
            incomplete(CompletionFailureOutcome::Failed, Vec::new())
                .status_line()
                .as_deref(),
            Some("Agent stopped with work still unfinished.")
        );
    }
}
