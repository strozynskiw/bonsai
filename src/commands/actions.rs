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
    Pure,
    Retry,
    Review,
    Rewind,
    Sandbox,
    SecurityReview,
    SelfReview,
    Serenity,
    Settings,
    Skills,
    Smol,
    Start,
    Test,
    Theme,
    Wizard,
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
    Pure,
    Sandbox,
    SelfReview,
    Serenity,
    Skills,
    Smol,
    Tasks,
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
    Pure,
    Remember,
    Review,
    Sandbox,
    SelfReview,
    Serenity,
    Smol,
    Theme,
}
