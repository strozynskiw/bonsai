mod question_result;

pub(crate) use question_result::{CompletedQuestion, QuestionAnswerSource, QuestionIdentity};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::timing::{SharedTimingLedger, TimingCategory, TimingLane, TimingSpan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    /// Whether the option's checkbox starts checked in a `multiple` question.
    /// Ignored for single-select questions (the cursor is the selection).
    pub preselected: bool,
}

impl QuestionOption {
    pub fn new(label: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: description.into(),
            preselected: false,
        }
    }
}

/// Scope offered by the engine. A session answer never implies a project rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalScope {
    ExactCommand,
    /// Optional, separately selected session grant. S/P/N stay exact.
    CommandFamily(&'static str),
    /// The prompt explicitly recommends reusing this family on Enter.
    SuggestedFamily(&'static str),
    Files,
    /// Showing exact credential files to the model.
    FileRead,
    Once,
    /// Exactly these commands, once each. The number says how many are listed.
    Group(usize),
    HttpsRead,
    /// The recommended answer covers this resource for the conversation.
    SuggestedHttpsRead,
}

impl ApprovalScope {
    pub(crate) fn family(self) -> Option<&'static str> {
        match self {
            Self::CommandFamily(detail) | Self::SuggestedFamily(detail) => Some(detail),
            _ => None,
        }
    }

    pub(crate) fn recommends_reuse(self) -> bool {
        matches!(self, Self::SuggestedFamily(_) | Self::SuggestedHttpsRead)
    }

    pub(crate) fn session(self) -> bool {
        !matches!(self, Self::Once | Self::Group(_))
    }

    pub(crate) fn project(self) -> bool {
        matches!(
            self,
            Self::ExactCommand | Self::CommandFamily(_) | Self::SuggestedFamily(_) | Self::Files
        )
    }

    pub(crate) fn accepts(self, decision: &PermissionDecision) -> bool {
        match decision {
            PermissionDecision::AllowOnce | PermissionDecision::Deny => true,
            PermissionDecision::AskSeparately => matches!(self, Self::Group(_)),
            PermissionDecision::AllowMatching => self.session(),
            PermissionDecision::AllowSimilar => self.family().is_some(),
            PermissionDecision::AllowForProject | PermissionDecision::DenyForProject => {
                self.project()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum InteractionRequest {
    Permission {
        scope: ApprovalScope,
        request_id: u64,
        command: String,
        origin: Option<String>,
    },
    /// Approval to run a single command OUTSIDE the OS sandbox. This is the
    /// enforcement floor — never auto-approved, regardless of autonomy level.
    SandboxEscalation {
        request_id: u64,
        command: String,
        origin: Option<String>,
        kind: SandboxEscalationKind,
    },
    /// Approval to fetch from a web domain (WebSearch/WebFetch). Reuses
    /// [`PermissionDecision`] for the outcome (once / session / project / deny).
    WebDomain {
        request_id: u64,
        /// The full URL being fetched, shown for context.
        url: String,
        /// The host the rule would apply to (e.g. `example.com`).
        host: String,
        /// The previously approved host when this prompt is for a cross-domain
        /// redirect hop — surfaced so the user sees they are approving a *new*
        /// domain reached via redirect, not the one they originally allowed.
        redirected_from: Option<String>,
        origin: Option<String>,
    },
    Question {
        request_id: u64,
        prompt: String,
        header: Option<String>,
        /// The choices. A question without any asks for a typed answer
        /// ([`InteractionAnswer::Text`]).
        options: Vec<QuestionOption>,
        multiple: bool,
        /// Only the agent's question tool accepts alternatives and notes.
        /// Decision prompts and structured MCP forms require exact options.
        allow_custom: bool,
        origin: Option<String>,
    },
    /// Approval to run one namespaced extension tool call (MCP tools and
    /// hooks). Reuses [`PermissionDecision`] for the outcome, like
    /// [`Self::WebDomain`].
    ExtensionTool {
        request_id: u64,
        /// The dotted display id, e.g. `"mcp.github.create_issue"`.
        id: String,
        /// The owning extension's name, e.g. `"github"`, shown for context.
        server: String,
        /// Declared capability labels (`"read"`, `"write"`, …), or empty when
        /// undeclared.
        capabilities: Vec<String>,
        /// A short, pre-redacted first-line preview of the call's arguments.
        args_preview: String,
    },
    /// One-time trust approval for a project-config hook's `shell`/`http`
    /// action. Load-time, not per-fire — asked once when the hook
    /// engine is built, not on every event it matches. Reuses
    /// [`PermissionDecision`] for the outcome, like [`Self::ExtensionTool`].
    HookTrust {
        request_id: u64,
        name: String,
        /// The lifecycle event this hook fires on, e.g. `"PreToolUse"`.
        event: String,
        /// `"shell"` or `"http"`.
        action_kind: String,
        /// The command or URL, shown for context.
        action_preview: String,
    },
}

/// Maximum extra access allowed by a classified sandbox session grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxAccess {
    /// Lift only the process network restriction and retain the write boundary.
    Network,
    /// Run the approved inspection outside the sandbox.
    Outside,
}

/// Whether a sandbox-escalation prompt approves only the confinement bypass or
/// also replaces an ordinary command-permission prompt that would otherwise
/// appear immediately before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxEscalationKind {
    SandboxOnly,
    /// Ordinary command authorization already succeeded. Only the displayed
    /// variants can reuse this specific additional capability.
    Family {
        access: SandboxAccess,
        detail: &'static str,
    },
    CommandAndSandbox,
    /// Destructive actions cannot inherit a session-wide approval.
    DestructiveCommandAndSandbox,
}

impl SandboxEscalationKind {
    pub(crate) fn session(self) -> bool {
        self != Self::DestructiveCommandAndSandbox
    }

    pub(crate) fn combined(self) -> bool {
        matches!(
            self,
            Self::CommandAndSandbox | Self::DestructiveCommandAndSandbox
        )
    }

    pub(crate) fn accepts(self, decision: &EscalationDecision) -> bool {
        match decision {
            EscalationDecision::AllowSimilar => matches!(self, Self::Family { .. }),
            EscalationDecision::AllowForSession => self.session(),
            EscalationDecision::AllowOnce | EscalationDecision::Deny => true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PermissionDecision {
    /// Run this once; add no rule.
    AllowOnce,
    /// "Always for session" — add an in-memory rule for matching commands.
    AllowMatching,
    /// Approve variants only within the concrete command family offered.
    AllowSimilar,
    /// "Always for project" — persist a rule for matching commands so it
    /// survives restarts.
    AllowForProject,
    /// "Never for project" — persist a *deny* rule for matching commands so the
    /// action is refused automatically on future runs, without re-prompting.
    /// The symmetric counterpart to [`Self::AllowForProject`]; attacks the
    /// decision-fatigue trap of an approval prompt that only remembers "yes".
    DenyForProject,
    /// Settle nothing yet and ask about each command of the group on its own.
    AskSeparately,
    Deny,
}

/// User's response to a sandbox-escape prompt. Unlike [`PermissionDecision`]
/// there is no project/global option — escapes are never persisted, so the
/// enforcement floor is never permanently lowered.
#[derive(Debug, Clone)]
pub enum EscalationDecision {
    /// Run this once, outside the sandbox; remember nothing.
    AllowOnce,
    /// Run it and remember this exact command for the rest of the session, so
    /// an identical escape does not re-prompt.
    AllowForSession,
    /// Apply only the additional access named by an offered family prompt.
    AllowSimilar,
    /// Refuse; the command is aborted.
    Deny,
}

/// Longest typed answer, in bytes. The same limit as the terminal's one-line
/// editor, so every surface accepts the same answers.
pub(crate) const MAX_TEXT_ANSWER_BYTES: usize = 512;

#[derive(Debug, Clone)]
pub enum InteractionAnswer {
    Choices(Vec<usize>),
    /// The note supplements the selected indices. It is never a choice ID.
    Annotated {
        choices: Vec<usize>,
        note: String,
    },
    /// The question deadline elapsed; this is an assumption, not user consent.
    Recommended(usize),
    /// A typed alternative or an answer to a question without options.
    /// Only a dedicated text field may accept an empty answer.
    Text(String),
}

#[derive(Debug, Clone)]
pub enum InteractionOutcome {
    /// Refuse this action once and send feedback with its tool reply.
    DenyAndExplain(String),
    Permission(PermissionDecision),
    SandboxEscalation(EscalationDecision),
    Question(Option<InteractionAnswer>),
}

#[derive(Debug, Default)]
pub(crate) struct PermissionDenials {
    pub(crate) user: Vec<String>,
    /// The ones of `user` that came with something to do instead.
    pub(crate) redirected: Vec<String>,
    /// Tool ids whose permission gate needed a prompt but had no human to ask.
    pub(crate) unavailable: Vec<String>,
}

impl PermissionDenials {
    fn add(&mut self, subject: String, redirected: bool) {
        if redirected {
            self.redirected.push(subject.clone());
        }
        self.user.push(subject);
    }
}

/// One nonblank line, bounded like typed answers on every surface.
pub(crate) fn valid_single_line_reply(text: &str) -> bool {
    text.len() <= MAX_TEXT_ANSWER_BYTES
        && !text.trim().is_empty()
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

impl InteractionRequest {
    /// Resolve feedback to the same one-shot refusal each policy already
    /// understands. A question or startup trust decision has no tool reply.
    pub(crate) fn explained_denial(&self) -> Option<InteractionOutcome> {
        match self {
            Self::Permission { .. } | Self::WebDomain { .. } | Self::ExtensionTool { .. } => {
                Some(InteractionOutcome::Permission(PermissionDecision::Deny))
            }
            Self::SandboxEscalation { .. } => Some(InteractionOutcome::SandboxEscalation(
                EscalationDecision::Deny,
            )),
            Self::Question { .. } | Self::HookTrust { .. } => None,
        }
    }
}

tokio::task_local! {
    static PERMISSION_DENIALS: std::cell::RefCell<PermissionDenials>;
}

/// How the user could still let a refused action through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalRemedy {
    /// An edit or a command.
    RoutineWork,
    /// Something every level judges by this risk alone.
    Risk(crate::tool::RiskTier),
    /// Leaving the sandbox, which every level asks about.
    LeaveSandbox,
    /// The network inside a sandbox that is set to block it.
    SandboxNetwork,
}

/// Only the permission gate can mark a failure as non-retryable. Tool output
/// (including a command printing this same message) is never such evidence.
pub(crate) fn unavailable_permission(kind: &str, subject: &str, remedy: ApprovalRemedy) -> String {
    use crate::tool::{ApprovalLevel, RiskTier};
    if let Some(id) = crate::tool::current_tool_call_id() {
        let _ = PERMISSION_DENIALS.try_with(|batch| batch.borrow_mut().unavailable.push(id));
    }
    let prompt = match remedy {
        ApprovalRemedy::LeaveSandbox => "Sandbox escape",
        ApprovalRemedy::SandboxNetwork => "Sandbox network",
        ApprovalRemedy::RoutineWork | ApprovalRemedy::Risk(_) => "Permission",
    };
    let user = match remedy {
        ApprovalRemedy::RoutineWork => {
            "The user can approve a matching rule in the TUI or run again with --autonomy balanced for routine edits and tests.".to_owned()
        }
        // Never point at `yolo`. It lifts far more than this one action.
        ApprovalRemedy::Risk(tier) => ApprovalLevel::ALL
            .into_iter()
            .find(|level| tier != RiskTier::Destructive && level.auto_approves(tier))
            .map_or_else(
                || "The user can approve it in the TUI.".to_owned(),
                |level| {
                    format!(
                        "The user can allow it for the project in the TUI or run again with --autonomy {}.",
                        level.label()
                    )
                },
            ),
        ApprovalRemedy::LeaveSandbox => {
            "No autonomy level allows this. The user can approve it in the TUI.".to_owned()
        }
        ApprovalRemedy::SandboxNetwork => {
            "The sandbox blocks the network at every autonomy level. The user can allow it with /sandbox in the TUI.".to_owned()
        }
    };
    let levels = ApprovalLevel::ALL.map(ApprovalLevel::label).join(", ");
    format!(
        "{prompt} prompt unavailable in noninteractive mode for {kind}: {subject}. \
         Do not retry this action. Use a permitted alternative or report the blocker. \
         {user} Valid --autonomy or BONSAI_AUTONOMY levels: {levels}."
    )
}

/// Run `operation` as one tool call. Returns its error, and whether the run
/// would count the call as refused for lack of an approver.
#[cfg(test)]
pub(crate) async fn refusal_without_approver<T: std::fmt::Debug>(
    operation: impl std::future::Future<Output = anyhow::Result<T>>,
) -> (String, bool) {
    let context = crate::tool::AuthorizationCallContext::new(
        "call".into(),
        std::sync::Arc::new(crate::output::StdoutSink),
    );
    let ((result, _), denials) = observe_permission_denials(
        crate::tool::with_authorization_call_context(context, operation),
    )
    .await;
    let refusal = result.expect_err("nobody can approve this").to_string();
    (refusal, denials.unavailable == ["call"])
}

/// Return refusals observed by the interactions in this tool batch.
/// The scope keeps a response from one tool batch out of other runs.
pub(crate) async fn observe_permission_denials<T>(
    operation: impl std::future::Future<Output = T>,
) -> (T, PermissionDenials) {
    PERMISSION_DENIALS
        .scope(std::cell::RefCell::default(), async {
            let result = operation.await;
            (result, PERMISSION_DENIALS.with(|denials| denials.take()))
        })
        .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionStatus {
    Cancelled,
    Noninteractive,
}

#[derive(Clone)]
pub struct InteractionService {
    conversation_revision: Arc<AtomicU64>,
    session_rules: Arc<std::sync::OnceLock<[crate::permissions::PermissionManager; 2]>>,
    approval_locks: Arc<Mutex<BTreeMap<String, std::sync::Weak<Mutex<()>>>>>,
    question_results: Arc<Mutex<QuestionResults>>,
    question_changed: Arc<Notify>,
    goal_question_timeout: Arc<AtomicU64>,
    /// The user's own `[questions] timeout_seconds`; 0 waits for the answer.
    question_timeout: Arc<AtomicU64>,
    sender: mpsc::UnboundedSender<InteractionRequest>,
    pending: Arc<Mutex<PendingState>>,
    noninteractive: bool,
    /// The active run's timing ledger, when it has one.
    ///
    /// Every interactive prompt passes through here, whichever tool asked for
    /// it, so this is the one place that can report *what the run was waiting
    /// for* rather than only how long the tool call took. Without it, an
    /// unanswered permission prompt looks like an active tool process.
    timing: Option<SharedTimingLedger>,
}

#[derive(Default)]
struct QuestionResults {
    active: usize,
    completed: Vec<CompletedQuestion>,
}

struct InteractionWait {
    ledger: SharedTimingLedger,
    span: TimingSpan,
}

impl Drop for InteractionWait {
    fn drop(&mut self) {
        self.ledger.end(self.span);
    }
}

#[derive(Default)]
struct PendingState {
    next_request_id: u64,
    responders: BTreeMap<u64, oneshot::Sender<InteractionOutcome>>,
    questions: BTreeMap<u64, InteractionRequest>,
}

impl PendingState {
    fn next_request_id(&mut self) -> u64 {
        let mut candidate = self.next_request_id.max(1);
        while self.responders.contains_key(&candidate) {
            candidate = candidate.checked_add(1).unwrap_or(1);
        }
        self.next_request_id = candidate.checked_add(1).unwrap_or(1);
        candidate
    }
}

impl InteractionService {
    pub(crate) fn bind_rules(&self, managers: [crate::permissions::PermissionManager; 2]) {
        let _ = self.session_rules.set(managers);
    }

    pub(crate) fn conversation_revision(&self) -> u64 {
        self.conversation_revision.load(Ordering::Acquire)
    }

    pub(crate) fn clear_session_rules(&self) {
        self.conversation_revision.fetch_add(1, Ordering::Release);
        if let Some(managers) = self.session_rules.get() {
            for manager in managers {
                manager.clear_session();
            }
        }
    }

    /// Serialize only identical decisions. Callers must evaluate the current
    /// policy after acquiring this guard and release it before executing.
    pub(crate) async fn approval_lock(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mut locks = self.approval_locks.lock().await;
        locks.retain(|_, entry| entry.strong_count() > 0);
        let gate = locks
            .get(key)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| {
                let gate = Arc::new(Mutex::new(()));
                locks.insert(key.to_owned(), Arc::downgrade(&gate));
                gate
            });
        drop(locks);
        let started = std::time::Instant::now();
        let guard = gate.lock_owned().await;
        tracing::debug!(
            queue_ms = started.elapsed().as_millis(),
            "approval gate acquired"
        );
        guard
    }

    pub fn new() -> (Self, mpsc::UnboundedReceiver<InteractionRequest>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                conversation_revision: Arc::default(),
                session_rules: Arc::default(),
                approval_locks: Arc::default(),
                question_results: Arc::new(Mutex::new(QuestionResults::default())),
                question_changed: Arc::new(Notify::new()),
                goal_question_timeout: Arc::new(AtomicU64::new(0)),
                question_timeout: Arc::new(AtomicU64::new(0)),
                sender: tx,
                pending: Arc::new(Mutex::new(PendingState::default())),
                noninteractive: false,
                timing: None,
            },
            rx,
        )
    }

    pub fn noninteractive() -> Self {
        let (tx, _rx) = mpsc::unbounded_channel();
        Self {
            conversation_revision: Arc::default(),
            session_rules: Arc::default(),
            approval_locks: Arc::default(),
            question_results: Arc::new(Mutex::new(QuestionResults::default())),
            question_changed: Arc::new(Notify::new()),
            goal_question_timeout: Arc::new(AtomicU64::new(0)),
            question_timeout: Arc::new(AtomicU64::new(0)),
            sender: tx,
            pending: Arc::new(Mutex::new(PendingState::default())),
            noninteractive: true,
            timing: None,
        }
    }

    /// Attach the active run's ledger so prompts record their own wait.
    #[must_use]
    pub fn with_timing(mut self, timing: SharedTimingLedger) -> Self {
        self.timing = Some(timing);
        self
    }

    /// The ledger this service records prompt waits on, when a runtime wired one.
    ///
    /// Read-only: a snapshot is a cheap mutex read of already-closed intervals, so
    /// a surface can show what a run is charging without waiting on the agent
    /// lock a live run holds for its whole duration.
    pub(crate) fn timing(&self) -> Option<&SharedTimingLedger> {
        self.timing.as_ref()
    }

    /// Category and bounded labels for one prompt's wait interval.
    fn wait_labels(request: &InteractionRequest) -> (TimingCategory, &'static str, &str) {
        match request {
            InteractionRequest::Permission { scope, .. } => {
                let label = match scope {
                    ApprovalScope::HttpsRead | ApprovalScope::SuggestedHttpsRead => "HTTPS read",
                    ApprovalScope::Files => "file change",
                    ApprovalScope::FileRead => "credential file",
                    ApprovalScope::Once => "one-time approval",
                    ApprovalScope::Group(_) => "group of commands",
                    ApprovalScope::ExactCommand => "permission",
                    ApprovalScope::CommandFamily(_) | ApprovalScope::SuggestedFamily(_) => {
                        "command with session variants"
                    }
                };
                (TimingCategory::PermissionWait, label, "")
            }
            InteractionRequest::SandboxEscalation { .. } => {
                (TimingCategory::PermissionWait, "sandbox escape", "")
            }
            InteractionRequest::WebDomain { host, .. } => {
                (TimingCategory::PermissionWait, "web domain", host)
            }
            InteractionRequest::ExtensionTool { id, .. } => {
                (TimingCategory::PermissionWait, "extension tool", id)
            }
            InteractionRequest::HookTrust { name, .. } => {
                (TimingCategory::PermissionWait, "hook trust", name)
            }
            InteractionRequest::Question { prompt, .. } => {
                (TimingCategory::UserWait, "question", prompt)
            }
        }
    }

    /// Open a wait interval for a prompt that has just been delivered.
    ///
    /// Waits are attributed to the parent lane. A delegated child shares this
    /// service and the run's ledger, so a child's prompt currently lands in the
    /// parent's wait total; separating that needs the child's lane to travel
    /// with the request, which today it does not.
    fn begin_wait(&self, request: &InteractionRequest) -> Option<InteractionWait> {
        let ledger = self.timing.as_ref()?;
        let (category, owner, reason) = Self::wait_labels(request);
        Some(InteractionWait {
            ledger: ledger.clone(),
            span: ledger.begin(category, TimingLane::Parent, Some(owner), Some(reason)),
        })
    }

    pub(crate) fn is_noninteractive(&self) -> bool {
        self.noninteractive
    }

    /// Number of unresolved permission/question responders owned by this
    /// service. Completion gates use this authoritative state instead of
    /// inferring pending user input from assistant prose.
    pub(crate) async fn pending_count(&self) -> usize {
        self.pending
            .lock()
            .await
            .responders
            .values()
            .filter(|sender| !sender.is_closed())
            .count()
    }

    pub(crate) fn set_goal_question_timeout(&self, seconds: Option<u64>) {
        self.goal_question_timeout
            .store(seconds.unwrap_or(0), Ordering::Relaxed);
    }

    pub(crate) fn goal_question_timeout(&self) -> Option<u64> {
        match self.goal_question_timeout.load(Ordering::Relaxed) {
            0 => None,
            seconds => Some(seconds),
        }
    }

    /// Let every question assume its recommendation after `seconds`, also
    /// outside a goal. Approvals never look at this.
    pub(crate) fn set_question_timeout(&self, seconds: Option<u64>) {
        self.question_timeout
            .store(seconds.unwrap_or(0), Ordering::Relaxed);
    }

    pub(crate) fn question_timeout(&self) -> Option<u64> {
        match self.question_timeout.load(Ordering::Relaxed) {
            0 => None,
            seconds => Some(seconds),
        }
    }

    /// Pending question snapshots let the UI reopen a dismissed prompt without
    /// restarting its deadline or inventing a second responder.
    pub(crate) async fn pending_questions(&self) -> Vec<InteractionRequest> {
        let pending = self.pending.lock().await;
        pending
            .questions
            .iter()
            .filter(|(id, _)| {
                pending
                    .responders
                    .get(id)
                    .is_some_and(|sender| !sender.is_closed())
            })
            .map(|(_, request)| request.clone())
            .collect()
    }

    pub(crate) async fn is_pending(&self, id: u64) -> bool {
        self.pending
            .lock()
            .await
            .responders
            .get(&id)
            .is_some_and(|sender| !sender.is_closed())
    }

    pub(crate) async fn request_question(
        &self,
        build: impl FnOnce(u64) -> InteractionRequest,
        timeout_seconds: Option<u64>,
        recommended: usize,
    ) -> Result<InteractionOutcome, InteractionStatus> {
        self.request_inner(
            build,
            None,
            timeout_seconds.map(|seconds| (Duration::from_secs(seconds), recommended)),
            true,
        )
        .await
    }

    /// Ask without parking the tool loop. The coordinator consumes the answer
    /// at its next safe boundary and waits for it before claiming completion.
    pub(crate) async fn spawn_question(
        &self,
        build: impl FnOnce(u64) -> InteractionRequest + Send + 'static,
        timeout_seconds: Option<u64>,
        recommended: usize,
        render: impl FnOnce(Result<InteractionOutcome, InteractionStatus>) -> String + Send + 'static,
    ) -> Result<u64, InteractionStatus> {
        if self.noninteractive {
            return Err(InteractionStatus::Noninteractive);
        }
        let conversation = self.conversation_revision();
        self.question_results.lock().await.active += 1;
        let service = self.clone();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let mut id = 0;
            let mut question = String::new();
            let outcome = service
                .request_inner(
                    |request_id| {
                        id = request_id;
                        let _ = tx.send(request_id);
                        let request = build(request_id);
                        if let InteractionRequest::Question { prompt, .. } = &request {
                            question = prompt.clone();
                        }
                        request
                    },
                    None,
                    timeout_seconds.map(|seconds| (Duration::from_secs(seconds), recommended)),
                    false,
                )
                .await;
            let source = QuestionAnswerSource::of(&outcome);
            let result = CompletedQuestion {
                identity: QuestionIdentity {
                    conversation,
                    request: id,
                },
                question,
                answer: render(outcome),
                source,
            };
            let mut results = service.question_results.lock().await;
            results.active = results.active.saturating_sub(1);
            results.completed.push(result);
            drop(results);
            service.question_changed.notify_one();
        });
        rx.await.map_err(|_| InteractionStatus::Cancelled)
    }

    pub(crate) async fn take_question_results(&self) -> Vec<CompletedQuestion> {
        let mut results = self.question_results.lock().await;
        let conversation = self.conversation_revision();
        std::mem::take(&mut results.completed)
            .into_iter()
            .filter(|result| result.identity.conversation == conversation)
            .collect()
    }

    pub(crate) async fn has_question_work(&self) -> bool {
        let results = self.question_results.lock().await;
        results.active > 0 || !results.completed.is_empty()
    }

    pub(crate) async fn wait_question_results(
        &self,
        cancellation: &CancellationToken,
    ) -> Vec<CompletedQuestion> {
        let mut wait = None;
        loop {
            let changed = self.question_changed.notified();
            {
                let mut results = self.question_results.lock().await;
                if !results.completed.is_empty() || results.active == 0 {
                    let conversation = self.conversation_revision();
                    return std::mem::take(&mut results.completed)
                        .into_iter()
                        .filter(|result| result.identity.conversation == conversation)
                        .collect();
                }
            }
            if wait.is_none() {
                wait = self.timing.as_ref().map(|ledger| InteractionWait {
                    ledger: ledger.clone(),
                    span: ledger.begin(
                        TimingCategory::UserWait,
                        TimingLane::Parent,
                        Some("questions"),
                        Some("Waiting for pending question answers"),
                    ),
                });
            }
            tokio::select! {
                () = changed => {},
                () = cancellation.cancelled() => return Vec::new(),
            }
        }
    }

    /// Only questions are cancelled; approval responders are never answered
    /// by this path or by a question deadline.
    pub(crate) async fn cancel_questions(&self) {
        let mut pending = self.pending.lock().await;
        let questions = std::mem::take(&mut pending.questions);
        for id in questions.keys() {
            pending.responders.remove(id);
        }
    }

    pub async fn request(
        &self,
        build: impl FnOnce(u64) -> InteractionRequest,
    ) -> Result<InteractionOutcome, InteractionStatus> {
        self.request_inner(build, None, None, true).await
    }

    /// Submit an interaction request and stop waiting if `cancellation_token`
    /// fires, removing the pending responder before returning.
    pub async fn request_with_cancellation(
        &self,
        build: impl FnOnce(u64) -> InteractionRequest,
        cancellation_token: CancellationToken,
    ) -> Result<InteractionOutcome, InteractionStatus> {
        self.request_inner(build, Some(cancellation_token), None, true)
            .await
    }

    async fn request_inner(
        &self,
        build: impl FnOnce(u64) -> InteractionRequest,
        cancellation_token: Option<CancellationToken>,
        question_timeout: Option<(Duration, usize)>,
        record_wait: bool,
    ) -> Result<InteractionOutcome, InteractionStatus> {
        if self.noninteractive {
            return Err(InteractionStatus::Noninteractive);
        }
        let conversation = self.conversation_revision();
        let (tx, rx) = oneshot::channel();
        let mut pending = self.pending.lock().await;
        let request_id = pending.next_request_id();
        let request = build(request_id);
        // Timeout defaults are only permitted for the question tool. Approval
        // requests always retain their explicit permission path.
        let question_timeout = if matches!(request, InteractionRequest::Question { .. }) {
            pending.questions.insert(request_id, request.clone());
            question_timeout
        } else {
            None
        };
        pending.responders.insert(request_id, tx);
        drop(pending);
        // From here the user has been asked and the run is blocked until they
        // answer, cancel, or the prompt dies with the UI. That whole stretch is
        // one wait interval, attributed to the prompt rather than to the tool
        // call that asked for it.
        let started = std::time::Instant::now();
        let (scope, escalation) = match &request {
            InteractionRequest::Permission { scope, .. } => (Some(*scope), None),
            InteractionRequest::SandboxEscalation { kind, .. } => (None, Some(*kind)),
            _ => (None, None),
        };
        let wait = record_wait.then(|| self.begin_wait(&request)).flatten();
        let permission_subject = Self::permission_subject(&request);
        let explained_denial = request.explained_denial();
        let mut outcome = if self.sender.send(request).is_err() {
            self.remove_pending(request_id).await;
            Err(InteractionStatus::Cancelled)
        } else {
            let cancellation_token = cancellation_token.unwrap_or_default();
            let deadline = async {
                match question_timeout {
                    Some((duration, _)) => tokio::time::sleep(duration).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                outcome = rx => match outcome {
                    Ok(outcome) => Ok(outcome),
                    Err(_) => {
                        self.remove_pending(request_id).await;
                        Err(InteractionStatus::Cancelled)
                    }
                },
                () = cancellation_token.cancelled() => {
                    self.remove_pending(request_id).await;
                    Err(InteractionStatus::Cancelled)
                },
                () = deadline => {
                    self.remove_pending(request_id).await;
                    Ok(InteractionOutcome::Question(Some(InteractionAnswer::Recommended(
                        question_timeout.map_or(0, |(_, index)| index),
                    ))))
                }
            }
        };
        self.remove_pending(request_id).await;
        if conversation != self.conversation_revision() {
            outcome = Err(InteractionStatus::Cancelled);
        }
        let mut explanation = None;
        if let Ok(InteractionOutcome::DenyAndExplain(text)) = &outcome {
            outcome = match explained_denial {
                Some(denial) if valid_single_line_reply(text) => {
                    explanation = Some(crate::redact::redact(text.trim()).into_owned());
                    Ok(denial)
                }
                _ => Err(InteractionStatus::Cancelled),
            };
        }
        if let Ok(InteractionOutcome::Permission(answer)) = &outcome
            && !scope.unwrap_or(ApprovalScope::ExactCommand).accepts(answer)
        {
            outcome = Err(InteractionStatus::Cancelled);
        }
        if let (Some(kind), Ok(InteractionOutcome::SandboxEscalation(answer))) =
            (escalation, &outcome)
            && !kind.accepts(answer)
        {
            outcome = Err(InteractionStatus::Cancelled);
        }
        tracing::debug!(
            request_id,
            ?scope,
            ?escalation,
            wait_ms = started.elapsed().as_millis(),
            "interaction resolved"
        );
        drop(wait);
        if matches!(
            outcome,
            Ok(InteractionOutcome::Permission(
                PermissionDecision::Deny | PermissionDecision::DenyForProject
            ) | InteractionOutcome::SandboxEscalation(EscalationDecision::Deny))
        ) {
            let redirected = explanation.is_some();
            crate::tool::record_tool_denial(request_id, explanation);
            if let Some(subject) = permission_subject {
                PERMISSION_DENIALS.with(|denials| denials.borrow_mut().add(subject, redirected));
            }
        }
        outcome
    }
    fn permission_subject(request: &InteractionRequest) -> Option<String> {
        PERMISSION_DENIALS
            .try_with(|_| {
                let subject: &str = match request {
                    InteractionRequest::Permission { command, .. } => {
                        crate::approval_review::Review::without_explanation(
                            command
                                .split_once("\n\n[Diff preview]")
                                .map_or(command.as_str(), |(subject, _)| subject),
                        )
                    }
                    InteractionRequest::SandboxEscalation { command, .. } => command,
                    InteractionRequest::WebDomain { host, .. } => host,
                    InteractionRequest::ExtensionTool { id, .. } => id,
                    InteractionRequest::HookTrust { name, .. } => name,
                    InteractionRequest::Question { .. } => return None,
                };
                Some(crate::redact::redact(subject).chars().take(160).collect())
            })
            .ok()
            .flatten()
    }

    /// Report a refusal that an earlier prompt for several commands gave.
    /// Only one of them carries the explanation, but it covers them all.
    pub(crate) fn note_grouped_denial(
        request_id: u64,
        command: &str,
        explanation: Option<String>,
        redirected: bool,
    ) {
        crate::tool::record_tool_denial(request_id, explanation);
        let subject = crate::redact::redact(command).chars().take(160).collect();
        let _ =
            PERMISSION_DENIALS.try_with(|denials| denials.borrow_mut().add(subject, redirected));
    }

    async fn remove_pending(&self, request_id: u64) {
        let mut pending = self.pending.lock().await;
        pending.responders.remove(&request_id);
        pending.questions.remove(&request_id);
    }

    pub async fn respond(
        &self,
        request_id: u64,
        outcome: InteractionOutcome,
    ) -> Result<(), InteractionStatus> {
        let mut pending = self.pending.lock().await;
        pending.questions.remove(&request_id);
        if let Some(responder) = pending.responders.remove(&request_id) {
            if responder.send(outcome).is_err() {
                return Err(InteractionStatus::Cancelled);
            }
            return Ok(());
        }
        Err(InteractionStatus::Cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn pending_background_question_does_not_exclude_independent_work_from_time_budget() {
        let ledger = Arc::new(crate::timing::TimingLedger::system(
            crate::timing::TimingPolicy::ActiveCompute,
        ));
        let (service, mut rx) = InteractionService::new();
        let service = service.with_timing(ledger.clone());
        service
            .spawn_question(
                |request_id| InteractionRequest::Question {
                    request_id,
                    prompt: "Pick".into(),
                    header: None,
                    options: vec![QuestionOption::new("A", ""), QuestionOption::new("B", "")],
                    multiple: false,
                    allow_custom: false,
                    origin: None,
                },
                Some(60),
                0,
                |_| "resolved".into(),
            )
            .await
            .unwrap();
        let _ = rx.recv().await.unwrap();
        assert_eq!(ledger.snapshot().open_interval_count, 0);
        let waiter = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .wait_question_results(&CancellationToken::new())
                    .await
            }
        });
        tokio::task::yield_now().await;
        assert_eq!(ledger.snapshot().open_interval_count, 1);
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(
            ledger.snapshot().open_interval_count,
            0,
            "steering drops the wait future and must close its timing interval"
        );
        service.cancel_questions().await;
        let _ = service
            .wait_question_results(&CancellationToken::new())
            .await;
    }

    #[tokio::test]
    async fn completed_question_identity_is_single_use_and_does_not_cross_conversations() {
        let (service, mut prompts) = InteractionService::new();
        let id = service
            .spawn_question(
                |request_id| InteractionRequest::Question {
                    request_id,
                    prompt: "Which format?".into(),
                    header: None,
                    options: vec![
                        QuestionOption::new("CSV", ""),
                        QuestionOption::new("JSON", ""),
                    ],
                    multiple: false,
                    allow_custom: false,
                    origin: None,
                },
                None,
                0,
                |_| "Selected: CSV".into(),
            )
            .await
            .unwrap();
        let _ = prompts.recv().await.unwrap();
        service
            .respond(
                id,
                InteractionOutcome::Question(Some(InteractionAnswer::Choices(vec![0]))),
            )
            .await
            .unwrap();
        let results = service
            .wait_question_results(&CancellationToken::new())
            .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].identity.request, id);
        assert_eq!(
            results[0].identity.conversation,
            service.conversation_revision()
        );
        assert_eq!(results[0].question, "Which format?");
        assert_eq!(results[0].answer, "Selected: CSV");
        assert!(service.take_question_results().await.is_empty());
        assert!(
            service
                .respond(id, InteractionOutcome::Question(None))
                .await
                .is_err()
        );

        let old = service
            .spawn_question(
                |request_id| InteractionRequest::Question {
                    request_id,
                    prompt: "Old question".into(),
                    header: None,
                    options: vec![
                        QuestionOption::new("CSV", ""),
                        QuestionOption::new("JSON", ""),
                    ],
                    multiple: false,
                    allow_custom: false,
                    origin: None,
                },
                None,
                0,
                |_| "Old answer".into(),
            )
            .await
            .unwrap();
        let _ = prompts.recv().await.unwrap();
        service
            .respond(
                old,
                InteractionOutcome::Question(Some(InteractionAnswer::Choices(vec![0]))),
            )
            .await
            .unwrap();
        service.clear_session_rules();
        assert!(
            service
                .wait_question_results(&CancellationToken::new())
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_late_approval_cannot_cross_a_conversation_switch() {
        let (service, mut rx) = InteractionService::new();
        let request = service.request(|request_id| InteractionRequest::Permission {
            request_id,
            command: "echo old".into(),
            origin: None,
            scope: ApprovalScope::ExactCommand,
        });
        let answer = async {
            let Some(InteractionRequest::Permission { request_id, .. }) = rx.recv().await else {
                panic!("expected approval")
            };
            service.clear_session_rules();
            service
                .respond(
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::AllowMatching),
                )
                .await
                .unwrap();
        };
        let (response, ()) = tokio::join!(request, answer);
        assert!(matches!(response, Err(InteractionStatus::Cancelled)));
    }

    #[tokio::test(start_paused = true)]
    async fn goal_timeout_never_answers_permission_or_sandbox_requests() {
        let (service, mut rx) = InteractionService::new();
        service.set_goal_question_timeout(Some(1));
        for sandbox in [false, true] {
            let cancellation = CancellationToken::new();
            let prompt = tokio::spawn({
                let service = service.clone();
                let cancellation = cancellation.clone();
                async move {
                    service
                        .request_with_cancellation(
                            |request_id| {
                                if sandbox {
                                    InteractionRequest::SandboxEscalation {
                                        request_id,
                                        command: "deploy".into(),
                                        origin: None,
                                        kind: SandboxEscalationKind::SandboxOnly,
                                    }
                                } else {
                                    InteractionRequest::Permission {
                                        scope: crate::interaction::ApprovalScope::ExactCommand,
                                        request_id,
                                        command: "deploy".into(),
                                        origin: None,
                                    }
                                }
                            },
                            cancellation,
                        )
                        .await
                }
            });
            let _ = rx.recv().await.unwrap();
            tokio::time::advance(Duration::from_secs(3600)).await;
            assert!(
                !prompt.is_finished(),
                "goal timeout must never authorize an action"
            );
            assert_eq!(service.pending_count().await, 1);
            cancellation.cancel();
            assert!(matches!(
                prompt.await.unwrap(),
                Err(InteractionStatus::Cancelled)
            ));
        }
    }

    #[tokio::test]
    async fn permission_waits_are_recorded_on_the_run_ledger() {
        let ledger: crate::timing::SharedTimingLedger = std::sync::Arc::new(
            crate::timing::TimingLedger::system(crate::timing::TimingPolicy::ActiveCompute),
        );
        let (service, mut rx) = InteractionService::new();
        let service = service.with_timing(ledger.clone());
        let prompt = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::Permission {
                        scope: crate::interaction::ApprovalScope::ExactCommand,
                        request_id: id,
                        command: "rm -rf /tmp/x".to_string(),
                        origin: None,
                    })
                    .await
            }
        });
        let request = rx.recv().await.expect("request");
        let request_id = match &request {
            InteractionRequest::Permission { request_id, .. } => *request_id,
            _ => panic!("expected permission request"),
        };
        assert!(
            service
                .respond(
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::AllowOnce),
                )
                .await
                .is_ok()
        );
        prompt.await.expect("join").expect("ok");

        // The prompt is a wait, not work: it is counted once, closed, and kept
        // out of the active-compute clock a budget consumes.
        let snapshot = ledger.snapshot();
        assert_eq!(snapshot.categories.len(), 1);
        let row = &snapshot.categories[0];
        assert_eq!(row.category, crate::timing::TimingCategory::PermissionWait);
        assert_eq!(row.interval_count, 1);
        assert_eq!(row.open_count, 0);
        assert_eq!(row.latest_owner.as_deref(), Some("permission"));
        assert_eq!(snapshot.active_compute_ms, 0);
        assert_eq!(snapshot.open_interval_count, 0);
    }

    #[tokio::test]
    async fn permission_prompt_returns_decision() {
        let (service, mut rx) = InteractionService::new();
        let handle = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::Permission {
                        scope: crate::interaction::ApprovalScope::ExactCommand,
                        request_id: id,
                        command: "rm -rf /tmp/x".to_string(),
                        origin: None,
                    })
                    .await
            }
        });
        let request = rx.recv().await.expect("request");
        let request_id = match &request {
            InteractionRequest::Permission { request_id, .. } => *request_id,
            _ => panic!("expected permission request"),
        };
        assert!(
            service
                .respond(
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::AllowOnce),
                )
                .await
                .is_ok()
        );
        let outcome = handle.await.unwrap().expect("ok");
        assert!(matches!(
            outcome,
            InteractionOutcome::Permission(PermissionDecision::AllowOnce)
        ));
    }

    #[tokio::test]
    async fn sandbox_escalation_returns_decision() {
        let (service, mut rx) = InteractionService::new();
        let handle = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::SandboxEscalation {
                        request_id: id,
                        command: "curl https://example.com".to_string(),
                        origin: None,
                        kind: SandboxEscalationKind::SandboxOnly,
                    })
                    .await
            }
        });
        let request_id = match rx.recv().await.expect("request") {
            InteractionRequest::SandboxEscalation { request_id, .. } => request_id,
            _ => panic!("expected sandbox escalation request"),
        };
        assert!(
            service
                .respond(
                    request_id,
                    InteractionOutcome::SandboxEscalation(EscalationDecision::AllowForSession),
                )
                .await
                .is_ok()
        );
        let outcome = handle.await.unwrap().expect("ok");
        assert!(matches!(
            outcome,
            InteractionOutcome::SandboxEscalation(EscalationDecision::AllowForSession)
        ));
    }

    #[tokio::test]
    async fn web_domain_prompt_returns_decision() {
        let (service, mut rx) = InteractionService::new();
        let handle = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::WebDomain {
                        request_id: id,
                        url: "https://example.com/page".to_string(),
                        host: "example.com".to_string(),
                        redirected_from: None,
                        origin: None,
                    })
                    .await
            }
        });
        let request_id = match rx.recv().await.expect("request") {
            InteractionRequest::WebDomain { request_id, .. } => request_id,
            _ => panic!("expected web domain request"),
        };
        assert!(
            service
                .respond(
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::AllowForProject),
                )
                .await
                .is_ok()
        );
        let outcome = handle.await.unwrap().expect("ok");
        assert!(matches!(
            outcome,
            InteractionOutcome::Permission(PermissionDecision::AllowForProject)
        ));
    }

    #[tokio::test]
    async fn extension_tool_prompt_returns_decision() {
        let (service, mut rx) = InteractionService::new();
        let handle = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::ExtensionTool {
                        request_id: id,
                        id: "mcp.github.create_issue".to_string(),
                        server: "github".to_string(),
                        capabilities: vec!["write".to_string()],
                        args_preview: "{\"title\":\"bug\"}".to_string(),
                    })
                    .await
            }
        });
        let request_id = match rx.recv().await.expect("request") {
            InteractionRequest::ExtensionTool { request_id, .. } => request_id,
            _ => panic!("expected extension tool request"),
        };
        assert!(
            service
                .respond(
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::AllowForProject),
                )
                .await
                .is_ok()
        );
        let outcome = handle.await.unwrap().expect("ok");
        assert!(matches!(
            outcome,
            InteractionOutcome::Permission(PermissionDecision::AllowForProject)
        ));
    }

    #[tokio::test]
    async fn deny_and_explain_keeps_simultaneous_answers_with_their_own_gate() {
        use crate::tool::{AuthorizationCallContext, with_authorization_call_context};
        let (service, mut prompts) = InteractionService::new();
        let call = |id: &str| {
            AuthorizationCallContext::new(id.into(), Arc::new(crate::output::StdoutSink))
        };
        let edit = service.request(|request_id| InteractionRequest::Permission {
            scope: ApprovalScope::Files,
            request_id,
            command: "edit".into(),
            origin: None,
        });
        let sandbox = service.request(|request_id| InteractionRequest::SandboxEscalation {
            kind: SandboxEscalationKind::SandboxOnly,
            request_id,
            command: "check".into(),
            origin: None,
        });
        let answer = async {
            let first = prompts.recv().await.unwrap();
            let second = prompts.recv().await.unwrap();
            for request in [second, first] {
                let (id, text) = match request {
                    InteractionRequest::Permission { request_id, .. } => {
                        (request_id, "  Explain first  ".into())
                    }
                    InteractionRequest::SandboxEscalation { request_id, .. } => (
                        request_id,
                        format!("Offline only ghp_{}", "a1B2c3D4e5".repeat(4)),
                    ),
                    _ => panic!("unexpected prompt"),
                };
                service
                    .respond(id, InteractionOutcome::DenyAndExplain(text))
                    .await
                    .unwrap();
                assert!(
                    service
                        .respond(
                            id,
                            InteractionOutcome::Permission(PermissionDecision::AllowOnce)
                        )
                        .await
                        .is_err()
                );
            }
        };
        let ((edit, first), (sandbox, second), ()) = tokio::join!(
            with_authorization_call_context(call("a"), edit),
            with_authorization_call_context(call("b"), sandbox),
            answer
        );
        assert!(matches!(
            edit,
            Ok(InteractionOutcome::Permission(PermissionDecision::Deny))
        ));
        assert!(matches!(
            sandbox,
            Ok(InteractionOutcome::SandboxEscalation(
                EscalationDecision::Deny
            ))
        ));
        assert_eq!(first.unwrap().explanation.as_deref(), Some("Explain first"));
        assert_eq!(
            second.unwrap().explanation.as_deref(),
            Some("Offline only [REDACTED:GitHub token]")
        );
    }

    #[tokio::test]
    async fn concurrent_permission_prompts_keep_independent_responders() {
        let (service, mut rx) = InteractionService::new();
        let first = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::Permission {
                        scope: crate::interaction::ApprovalScope::ExactCommand,
                        request_id: id,
                        command: "sleep 1".to_string(),
                        origin: None,
                    })
                    .await
            }
        });
        let second = tokio::spawn({
            let service = service.clone();
            async move {
                service
                    .request(|id| InteractionRequest::Permission {
                        scope: crate::interaction::ApprovalScope::ExactCommand,
                        request_id: id,
                        command: "sleep 2".to_string(),
                        origin: None,
                    })
                    .await
            }
        });

        let first_id = match rx.recv().await.expect("first request") {
            InteractionRequest::Permission { request_id, .. } => request_id,
            _ => panic!("expected first permission request"),
        };
        let second_id = match rx.recv().await.expect("second request") {
            InteractionRequest::Permission { request_id, .. } => request_id,
            _ => panic!("expected second permission request"),
        };

        assert_ne!(first_id, second_id);
        service
            .respond(
                second_id,
                InteractionOutcome::Permission(PermissionDecision::Deny),
            )
            .await
            .expect("second response should be delivered");
        service
            .respond(
                first_id,
                InteractionOutcome::Permission(PermissionDecision::AllowOnce),
            )
            .await
            .expect("first response should still be deliverable");

        assert!(matches!(
            first.await.expect("first task should finish"),
            Ok(InteractionOutcome::Permission(
                PermissionDecision::AllowOnce
            ))
        ));
        assert!(matches!(
            second.await.expect("second task should finish"),
            Ok(InteractionOutcome::Permission(PermissionDecision::Deny))
        ));
    }

    #[tokio::test]
    async fn question_prompt_can_be_cancelled_by_drop() {
        let (service, rx) = InteractionService::new();
        drop(rx);
        let result = service
            .request(|id| InteractionRequest::Question {
                request_id: id,
                prompt: "pick".to_string(),
                header: None,
                options: vec![QuestionOption {
                    label: "Yes".to_string(),
                    description: "".to_string(),
                    preselected: false,
                }],
                multiple: false,
                allow_custom: false,
                origin: None,
            })
            .await;
        assert_eq!(result.err(), Some(InteractionStatus::Cancelled));
    }

    #[tokio::test]
    async fn noninteractive_request_fails_without_sending_prompt() {
        let service = InteractionService::noninteractive();
        let result = service
            .request(|id| InteractionRequest::Question {
                request_id: id,
                prompt: "pick".to_string(),
                header: None,
                options: vec![QuestionOption {
                    label: "Yes".to_string(),
                    description: String::new(),
                    preselected: false,
                }],
                multiple: false,
                allow_custom: false,
                origin: None,
            })
            .await;

        assert_eq!(result.err(), Some(InteractionStatus::Noninteractive));
    }
}
