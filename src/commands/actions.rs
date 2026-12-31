//! Surface-independent action IDs. The catalog owns spelling and grammar.
//! Each executor accepts only the capabilities available at its dispatch point.

/// Available in any task state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitAction {
    Agents,
    Bonsai,
    Changes,
    Find,
    Work,
    Copy,
    Goal,
    Peers,
    Permissions,
    Providers,
    Questions,
    Refresh,
    Select,
    Skills,
    Subagents,
    Tasks,
    Update,
    Usage,
    WhatsNew,
}

/// Executed only after idle admission and any model-work gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleAction {
    AgentBrowser,
    AgentComposer,
    Autonomy,
    Batch,
    Build,
    ContextSize,
    ContinuePlan,
    Ctx,
    DescribeBug,
    Episodes,
    ExternalReview,
    Finish,
    #[cfg(unix)]
    Fork,
    Init,
    InitWithArgs,
    Mode,
    Model,
    Persistence,
    Providers,
    PullRequest,
    Retry,
    Review,
    #[cfg(unix)]
    Rewind,
    Sandbox,
    SecurityReview,
    SelfReview,
    Serenity,
    Settings,
    Skills,
    Start,
    Test,
    Theme,
    Wizard,
    WorkMode,
}

/// Cached, lock-free actions during a running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BusyReadAction {
    Agents,
    Ctx,
    Episodes,
    Help,
    Keys,
    Memory,
    Model,
    Perf,
    Persistence,
    Providers,
    Sandbox,
    SelfReview,
    Serenity,
    Skills,
    Tasks,
    WorkMode,
}

/// Immediate actions during a running turn. Only autonomy receives the live mode holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImmediateAction {
    AddDir,
    Authorize,
    Autonomy,
    MemoryForget,
    Mode,
    Persistence,
    Remember,
    Review,
    Sandbox,
    SelfReview,
    Serenity,
    Theme,
    WorkMode,
}
