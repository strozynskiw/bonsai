//! Built-in slash-command declarations shared by discovery and dispatch.
use super::handlers::common::{self, SharedCommandHandler};
use super::{
    actions::{BusyReadAction, IdleAction, ImmediateAction, SubmitAction},
    persistence_input,
};

/// One advertised command, its compatibility aliases and shared execution policy.
#[derive(Debug)]
pub(crate) struct CommandSpec {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) usage_hint: Option<&'static str>,
    pub(crate) surface: CommandSurface,
    pub(crate) menu: CommandMenu,
    pub(crate) aliases: &'static [&'static str],
    submit: Option<SubmitRoute>,
    idle: &'static [IdleRoute],
    busy_read: Option<BusyReadAction>,
    busy_immediate: Option<ImmediateAction>,
    persistence: Option<persistence_input::PersistenceParser>,
    execution: CommandExecution,
}

#[derive(Debug, Clone, Copy)]
enum BusyPolicy {
    Fixed(BusyCommandBehavior),
    Dynamic(fn(&str) -> BusyCommandBehavior),
}

#[derive(Debug)]
enum CommandExecution {
    Handler {
        handler: SharedCommandHandler,
        busy: BusyPolicy,
    },
    Alias(&'static str),
}

impl CommandSpec {
    fn resolved(&'static self) -> Option<&'static Self> {
        let mut current = self;
        for _ in 0..COMMANDS.len() {
            match current.execution {
                CommandExecution::Handler { .. } => return Some(current),
                CommandExecution::Alias(target) => {
                    current = COMMANDS.iter().find(|spec| spec.name == target)?
                }
            }
        }
        None
    }

    fn implementation(&'static self) -> Option<(SharedCommandHandler, BusyPolicy)> {
        match self.resolved()?.execution {
            CommandExecution::Handler { handler, busy } => Some((handler, busy)),
            CommandExecution::Alias(_) => None,
        }
    }

    pub(in crate::commands) fn shared_handler(&'static self) -> Option<SharedCommandHandler> {
        self.implementation().map(|(handler, _)| handler)
    }

    pub(in crate::commands) fn busy_behavior(&'static self, input: &str) -> BusyCommandBehavior {
        match self.implementation().map(|(_, policy)| policy) {
            Some(BusyPolicy::Fixed(behavior)) => behavior,
            Some(BusyPolicy::Dynamic(classify)) => classify(input),
            None => BusyCommandBehavior::Block,
        }
    }
}

/// What a slash command may do while the agent is mid-run. This is the single
/// declared source of truth for non-idle command behavior: the running
/// composer dispatcher (`handle_running_slash_command`)
/// and the busy-command modal (`submit_busy_command`)
/// both route through [`super::metadata::busy_behavior_for`] and share one pair of executors,
/// so the same input can never behave differently depending on which path
/// catches it. Idle-only capabilities (e.g. `/ctx`'s live preview) stay in the
/// idle dispatcher; any such asymmetry is documented on the arm that declares
/// it in [`super::metadata::busy_behavior_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BusyCommandBehavior {
    /// Safe to serve immediately from cached/lock-free state (status views,
    /// cached reports/pickers). Must never contend for the agent lock, which
    /// the running turn holds until it finishes.
    ReadOnlyNow,
    /// A state change that genuinely needs the idle agent (e.g. switching the
    /// live model): offer to queue it; it runs when the current run ends.
    DeferUntilIdle,
    /// Applies fully mid-run through lock-free state (posture holders,
    /// storage, app mirrors). The user typing it mid-run means it.
    RunNow,
    /// Cannot run mid-run at all (would mutate the live conversation or start
    /// a second run); the modal offers cancel/dismiss.
    Block,
}

/// Where a command works. `bonsai -p` follows it through
/// [`super::metadata::headless_route`]. In the TUI a registered shared handler
/// takes precedence, and this only words the reply of the fallback handler.
#[derive(Debug)]
pub(crate) enum CommandSurface {
    /// Runs in both the TUI and headless (`bonsai -p`), where it is answered
    /// without a model run. Only for commands whose result outlives the process
    /// or is the printed text itself.
    Both,
    /// Starts an agent run on either surface; takes no arguments.
    AgentRun,
    /// TUI-only. Headless callers get `headless_message`. `strict_args` marks
    /// commands that take no arguments: the fallback handler answers any with
    /// a usage error.
    TuiOnly {
        headless_message: &'static str,
        strict_args: bool,
    },
}

/// Where the `/` menu and `/help` show a command. Typed in full, every command
/// works. Each new command has to choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandMenu {
    /// In the short list that `/` alone opens. It has to fit a small terminal.
    Everyday,
    /// Found by typing part of its name or description.
    Search,
    /// Also a setting on another command's screen.
    PartOf(&'static str),
    /// Does the same as another command, so only its own name finds it.
    SameAs(&'static str),
}

const fn both() -> CommandSurface {
    CommandSurface::Both
}

const fn agent_run() -> CommandSurface {
    CommandSurface::AgentRun
}

const fn tui_only(headless_message: &'static str) -> CommandSurface {
    CommandSurface::TuiOnly {
        headless_message,
        strict_args: false,
    }
}

const fn tui_only_no_args(headless_message: &'static str) -> CommandSurface {
    CommandSurface::TuiOnly {
        headless_message,
        strict_args: true,
    }
}

/// Every built-in command, in the order of `docs/slash-commands.md`.
pub(crate) const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/help",
        description: "List commands",
        usage_hint: None,
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: Some(BusyReadAction::Help),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::context::help,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/keys",
        description: "Show keyboard shortcuts",
        usage_hint: None,
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: Some(BusyReadAction::Keys),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::context::keys,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/ctx",
        description: "See and free what fills the context, or set its size",
        usage_hint: Some("[size [200k|automatic]]"),
        surface: both(),
        submit: None,
        idle: &[
            IdleRoute {
                grammar: IdleGrammar::Exact,
                action: IdleAction::Ctx,
                work: IdleWork::Local,
            },
            IdleRoute {
                grammar: IdleGrammar::ExactSuffix(" size"),
                action: IdleAction::ContextSize,
                work: IdleWork::Local,
            },
        ],
        busy_read: Some(BusyReadAction::Ctx),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::context::ctx,
            busy: BusyPolicy::Dynamic(super::busy::ctx),
        },
    },
    CommandSpec {
        name: "/episodes",
        description: "See this chat's tasks and bring back archived ones",
        usage_hint: None,
        surface: tui_only_no_args(
            "/episodes is a TUI command — type /episodes inside the bonsai TUI to see episode lifecycle.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Episodes,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Episodes),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::context::episodes,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/perf",
        description: "Show performance and usage",
        usage_hint: None,
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: Some(BusyReadAction::Perf),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::context::perf,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/cost",
        description: "Show cost and usage, then performance",
        usage_hint: None,
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::SameAs("/perf"),
        aliases: &[],
        execution: CommandExecution::Alias("/perf"),
    },
    CommandSpec {
        name: "/work",
        description: "Inspect session tasks, file changes and results",
        usage_hint: None,
        surface: tui_only_no_args("Use /work in the bonsai TUI."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Work,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Dynamic(super::busy::read_only_without_args),
        },
    },
    CommandSpec {
        name: "/btw",
        description: "Ask about this chat without adding to it, also while the agent works",
        usage_hint: Some("<question>"),
        surface: tui_only(
            "/btw asks about a chat that is open. Use it in the bonsai TUI or web app.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Token,
            action: SubmitAction::SideQuestion,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/find",
        description: "Find text in this chat",
        usage_hint: None,
        surface: tui_only_no_args("Use /find in the bonsai TUI."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Find,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Dynamic(super::busy::read_only_without_args),
        },
    },
    CommandSpec {
        name: "/usage",
        description: "Usage analytics across all projects",
        usage_hint: None,
        surface: tui_only_no_args("/usage is a TUI dashboard — run it inside the bonsai TUI."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Usage,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/doctor",
        description: "Check that bonsai and the tools it needs work",
        usage_hint: Some("[json] [online]"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::doctor,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/bug",
        description: "Prepare a bug report that you check before sending",
        usage_hint: Some("<description of the problem>"),
        surface: both(),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::DescribeBug,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::bug,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::DeferUntilIdle),
        },
    },
    CommandSpec {
        name: "/update",
        description: "Check for the newest release and install it in the background",
        usage_hint: None,
        surface: tui_only_no_args(
            "/update is a TUI command — run `bonsai update` from the CLI instead.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Update,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/whats-new",
        description: "Show what changed in this release",
        usage_hint: None,
        surface: tui_only_no_args("/whats-new is a TUI command."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::WhatsNew,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/new",
        description: "Start a new session",
        usage_hint: None,
        surface: tui_only(
            "Every `bonsai -p` run starts a new session. Add -c to continue the last one.",
        ),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::session::clear,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/clear",
        description: "Clear the conversation",
        usage_hint: None,
        surface: tui_only(
            "Every `bonsai -p` run starts a new session. Add -c to continue the last one.",
        ),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::SameAs("/new"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::session::clear,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/resume",
        description: "Resume a saved session",
        usage_hint: Some("[id]"),
        surface: tui_only("Session persistence commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::resume),
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/rewind",
        description: "Restore code, conversation, or both to before a prompt",
        usage_hint: None,
        surface: both(),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Rewind,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::session::rewind,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/fork",
        description: "Try another approach in a new session, from before a prompt",
        usage_hint: None,
        surface: tui_only_no_args("Use /fork inside the bonsai TUI."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Fork,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/sessions",
        description: "List saved sessions · / filter, Tab recent/archived, a archive/restore",
        usage_hint: Some("[all]"),
        surface: tui_only("Session persistence commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Persistence),
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::sessions),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/rename",
        description: "Rename this chat",
        usage_hint: Some("<title>"),
        surface: tui_only("Session persistence commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::rename),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/forget",
        description: "Delete a saved session",
        usage_hint: Some("<id>"),
        surface: tui_only("Session persistence commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::forget),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/search",
        description: "Search saved messages",
        usage_hint: Some("[query]"),
        surface: tui_only("Session persistence commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::search),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/retry",
        description: "Retry the latest user turn",
        usage_hint: Some("<model-shortcut>"),
        surface: tui_only(
            "/retry currently continues an interactive TUI turn; use it inside the bonsai TUI.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::RawWhitespaceArguments,
            action: IdleAction::Retry,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/goal",
        description: "Set, inspect, pause, resume, or clear the session goal",
        usage_hint: Some("[status|pause|resume|clear|<objective>]"),
        surface: tui_only("Use /goal inside the bonsai TUI."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Token,
            action: SubmitAction::Goal,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Dynamic(super::busy::goal),
        },
    },
    CommandSpec {
        name: "/questions",
        description: "Reopen pending questions without resetting their timeout",
        usage_hint: None,
        surface: tui_only_no_args("Use /questions inside the bonsai TUI."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Questions,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/compact",
        description: "Compact context or preview the compaction plan",
        usage_hint: Some("preview target=<tokens> provider|deterministic"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::context::compact,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/copy",
        description: "Copy selection or focused row",
        usage_hint: Some("all"),
        surface: tui_only(
            "/copy is handled by the TUI: selected text or focused row; /copy all copies the full transcript.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Token,
            action: SubmitAction::Copy,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/select",
        description: "Toggle copy mode: release the mouse for native terminal text selection (Ctrl+G)",
        usage_hint: None,
        surface: tui_only(
            "Copy mode is a TUI-only feature; there is no terminal to release in headless mode.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Select,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/quit",
        description: "Exit bonsai",
        usage_hint: None,
        surface: tui_only("There is nothing to quit: `bonsai -p` exits by itself."),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::session::quit,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/model",
        description: "Switch model",
        usage_hint: Some("<number|model|connection:model>"),
        surface: both(),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Model,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Model),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &["/models"],
        execution: CommandExecution::Handler {
            handler: common::providers::model,
            busy: BusyPolicy::Dynamic(super::busy::model),
        },
    },
    CommandSpec {
        name: "/authorize",
        description: "Choose a provider to authorize",
        usage_hint: Some("[provider]"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Authorize),
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::providers::authorize,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/unauthorize",
        description: "Remove a provider authorization",
        usage_hint: Some("[provider]"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::providers::unauthorize,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/providers",
        description: "Manage providers: add, edit, remove, disable",
        usage_hint: Some("[list|add|edit <id>|remove <id>|disable <id>|enable <id>]"),
        surface: both(),
        submit: Some(SubmitRoute {
            input: SubmitInput::Token,
            action: SubmitAction::Providers,
        }),
        idle: &[IdleRoute {
            grammar: IdleGrammar::RawSpaceArguments,
            action: IdleAction::Providers,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Providers),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::providers::providers,
            busy: BusyPolicy::Dynamic(super::busy::providers),
        },
    },
    CommandSpec {
        name: "/wizard",
        description: "Same as /providers add",
        usage_hint: Some("<provider-id>"),
        surface: tui_only(
            "/wizard is a TUI command — type /wizard inside the bonsai TUI to create or edit a custom provider.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::RawSpaceArguments,
            action: IdleAction::Wizard,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::SameAs("/providers"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/refresh",
        description: "Refresh model catalogs and provider lists",
        usage_hint: None,
        surface: both(),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Refresh,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::providers::refresh,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/mode",
        description: "Switch runtime posture (autonomy, sandbox)",
        usage_hint: None,
        surface: tui_only(
            "/mode opens a picker in the TUI and takes no arguments. To set a level directly, use /autonomy <level>.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Mode,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Mode),
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/autonomy",
        description: "Set how much runs without asking",
        usage_hint: Some("ask|conservative|balanced|auto-accept|yolo|status"),
        surface: tui_only(
            "/autonomy changes a running session. For one `bonsai -p` run, pass --autonomy <level>.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Autonomy,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Autonomy),
        persistence: None,
        menu: CommandMenu::PartOf("/mode"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::autonomy,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/yolo",
        description: "Shortcut for /autonomy yolo (no guardrails)",
        usage_hint: Some("on|off|status"),
        surface: tui_only(
            "/yolo changes a running session. For one `bonsai -p` run, pass --autonomy yolo.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Autonomy,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Autonomy),
        persistence: None,
        menu: CommandMenu::PartOf("/mode"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::yolo,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/sandbox",
        description: "Toggle OS-level command confinement",
        usage_hint: Some("on|off|net auto|net deny|net allow|status [--temporary]"),
        surface: tui_only(
            "/sandbox changes a running session. For `bonsai -p`, set BONSAI_SANDBOX=1 or BONSAI_SANDBOX=0; `bonsai doctor` shows the current state.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Sandbox,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Sandbox),
        busy_immediate: Some(ImmediateAction::Sandbox),
        persistence: None,
        menu: CommandMenu::PartOf("/mode"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::sandbox,
            busy: BusyPolicy::Dynamic(super::busy::sandbox),
        },
    },
    CommandSpec {
        name: "/self-review",
        description: "Gate the self-review pass; `model` pins the reviewer model",
        usage_hint: Some("auto|on|ask|off|status|model"),
        surface: tui_only(
            "/self-review changes a running session. For `bonsai -p`, set BONSAI_SELF_REVIEW.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::SelfReview,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::SelfReview),
        busy_immediate: Some(ImmediateAction::SelfReview),
        persistence: None,
        menu: CommandMenu::PartOf("/mode"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::self_review,
            busy: BusyPolicy::Dynamic(super::busy::self_review),
        },
    },
    CommandSpec {
        name: "/settings",
        description: "Settings: model, work mode, autonomy, self-review, sandbox, theme",
        usage_hint: None,
        surface: tui_only(
            "/settings is a TUI screen — type /settings inside the bonsai TUI to change settings.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Settings,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/smol",
        description: "Short prompt and 7 tools, for small models",
        usage_hint: Some("on|off|status"),
        surface: tui_only("/smol changes a running session. For `bonsai -p`, use --mode smol."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::WorkMode,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::WorkMode),
        busy_immediate: Some(ImmediateAction::WorkMode),
        persistence: None,
        menu: CommandMenu::PartOf("/settings"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::work_mode,
            busy: BusyPolicy::Dynamic(super::busy::work_mode),
        },
    },
    CommandSpec {
        name: "/tiny",
        description: "A few sentences and 4 tools, for very small models",
        usage_hint: Some("on|off|status"),
        surface: tui_only("/tiny changes a running session. For `bonsai -p`, use --mode tiny."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::WorkMode,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::WorkMode),
        busy_immediate: Some(ImmediateAction::WorkMode),
        persistence: None,
        menu: CommandMenu::PartOf("/settings"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::work_mode,
            busy: BusyPolicy::Dynamic(super::busy::work_mode),
        },
    },
    CommandSpec {
        name: "/serenity",
        description: "Use calm transcript presentation",
        usage_hint: Some("on|off|status"),
        surface: tui_only(
            "/serenity is a TUI presentation mode -- type /serenity inside the bonsai TUI to fold tool groups and hide thinking.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Serenity,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Serenity),
        busy_immediate: Some(ImmediateAction::Serenity),
        persistence: None,
        menu: CommandMenu::PartOf("/settings"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Dynamic(super::busy::serenity),
        },
    },
    CommandSpec {
        name: "/add-dir",
        description: "Open a folder outside the project for reading",
        usage_hint: Some("[<folder>|remove <folder>]"),
        surface: tui_only(
            "/add-dir changes a running session. With `bonsai -p`, use --add-dir <folder>.",
        ),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::AddDir),
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::add_dir,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/permissions",
        description: "List or remove permission rules",
        usage_hint: Some("list|remove <id>"),
        surface: tui_only("Permission management is a TUI feature."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Token,
            action: SubmitAction::Permissions,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/start",
        description: "Implement the current plan",
        usage_hint: None,
        surface: tui_only_no_args(
            "/start is a TUI plan-handoff command — open the plan view, draft a plan, then type /start.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Start,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/batch",
        description: "Split a goal, or run the current plan, across parallel agents (experimental)",
        usage_hint: Some("[goal]"),
        surface: tui_only(
            "/batch is a TUI plan command — type /batch <goal> inside the bonsai TUI, review the plan, then start it.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Batch,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/continue",
        description: "Resume plan implementation from the next pending phase",
        usage_hint: None,
        surface: tui_only_no_args(
            "/continue resumes phased plan execution from where it left off.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::ContinuePlan,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/save",
        description: "Save the current plan",
        usage_hint: None,
        surface: tui_only("Plan commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::save),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/discard",
        description: "Discard the current plan (deletes it if saved)",
        usage_hint: None,
        surface: tui_only("Plan commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::discard),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/new-plan",
        description: "Reset the plan canvas (keep chat & context)",
        usage_hint: None,
        surface: tui_only("Plan commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::new_plan),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/plans",
        description: "Open saved plans",
        usage_hint: None,
        surface: tui_only("Plan commands are a TUI feature."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::plans),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/export",
        description: "Export the current plan, or the session transcript, to a file",
        usage_hint: Some("<path> | session [path] [--json] [--reasoning]"),
        surface: tui_only("Plan and session exports are a TUI feature; use `bonsai export`."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::Persistence,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Persistence),
        persistence: Some(persistence_input::export),
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/changes",
        description: "Review recorded edits locally",
        usage_hint: None,
        surface: tui_only_no_args("Use /changes in the bonsai TUI."),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Changes,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Dynamic(super::busy::read_only_without_args),
        },
    },
    CommandSpec {
        name: "/review",
        description: "Review pending changes or ask an external ACP reviewer",
        usage_hint: Some("[external <id>]"),
        surface: tui_only_no_args(
            "/review is a TUI command — type /review inside the bonsai TUI to review pending changes.",
        ),
        submit: None,
        idle: &[
            IdleRoute {
                grammar: IdleGrammar::Exact,
                action: IdleAction::Review,
                work: IdleWork::Model,
            },
            IdleRoute {
                grammar: IdleGrammar::TrimmedArguments,
                action: IdleAction::ExternalReview,
                work: IdleWork::Local,
            },
        ],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Review),
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/security-review",
        description: "Security-review uncommitted changes (read-only)",
        usage_hint: None,
        surface: tui_only_no_args(
            "/security-review is a TUI command — type /security-review inside the bonsai TUI to audit uncommitted changes.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::SecurityReview,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/test",
        description: "Run the configured test verification profile",
        usage_hint: None,
        surface: agent_run(),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Test,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/build",
        description: "Run the configured build verification profile",
        usage_hint: None,
        surface: agent_run(),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Build,
            work: IdleWork::Model,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/finish",
        description: "Commit finished work, and open a pull request if you want",
        usage_hint: None,
        surface: tui_only_no_args(
            "/finish is a TUI command — type /finish inside the bonsai TUI to commit finished work.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Finish,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Everyday,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/commit",
        description: "Same as /finish",
        usage_hint: None,
        surface: tui_only_no_args(
            "/commit is a TUI command — type /commit inside the bonsai TUI to commit finished work.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Finish,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::SameAs("/finish"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/pr",
        description: "Push this chat's branch, fix a failed check or watch for PR feedback",
        usage_hint: None,
        surface: tui_only_no_args(
            "/pr is a TUI command — type /pr inside the bonsai TUI to push a branch and open a draft pull request.",
        ),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::PullRequest,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/pure",
        description: "Chat without tools, for this session",
        usage_hint: Some("on|off|status"),
        surface: tui_only("/pure changes a running session. For `bonsai -p`, use --mode pure."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::Token,
            action: IdleAction::WorkMode,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::WorkMode),
        busy_immediate: Some(ImmediateAction::WorkMode),
        persistence: None,
        menu: CommandMenu::PartOf("/settings"),
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::posture::work_mode,
            busy: BusyPolicy::Dynamic(super::busy::work_mode),
        },
    },
    CommandSpec {
        name: "/agents",
        description: "Browse subagents; create/edit with the composer",
        usage_hint: Some("[new|init]"),
        surface: both(),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Agents,
        }),
        idle: &[
            IdleRoute {
                grammar: IdleGrammar::Exact,
                action: IdleAction::AgentBrowser,
                work: IdleWork::Local,
            },
            IdleRoute {
                grammar: IdleGrammar::ExactSuffix(" new"),
                action: IdleAction::AgentComposer,
                work: IdleWork::Local,
            },
        ],
        busy_read: Some(BusyReadAction::Agents),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::resources::agents,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/subagents",
        description: "Show running subagents (live)",
        usage_hint: None,
        surface: tui_only_no_args(
            "/subagents is a TUI view — type /subagents (or press Alt+S) inside the bonsai TUI to watch running subagents.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Subagents,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &["/subtasks"],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/tasks",
        description: "List or stop background tasks",
        usage_hint: Some("stop <id>"),
        surface: tui_only(
            "Background tasks belong to a running session. Use /tasks inside the bonsai TUI.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Tasks,
        }),
        idle: &[],
        busy_read: Some(BusyReadAction::Tasks),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::tasks,
            busy: BusyPolicy::Dynamic(super::busy::read_only_without_args),
        },
    },
    CommandSpec {
        name: "/peers",
        description: "Show other bonsai sessions in this project (live)",
        usage_hint: None,
        surface: tui_only_no_args(
            "/peers is a TUI view — type /peers inside the bonsai TUI to see the other bonsai sessions in this project.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Peers,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/config",
        description: "Show the layered .bonsai/config.toml view",
        usage_hint: Some("validate|edit [project|global]"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::config,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/mcp",
        description: "Inspect, control, and authorize MCP servers",
        usage_hint: Some("import|tools|enable|disable|reload|auth|callback|revoke <server>"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::mcp,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/hooks",
        description: "Show hook status; enable/disable/test",
        usage_hint: Some("enable|disable|test <name>"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::hooks,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/skills",
        description: "List skills and built-in status; disable/enable built-ins",
        usage_hint: Some("[disable|enable <name>]"),
        surface: both(),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Skills,
        }),
        idle: &[IdleRoute {
            grammar: IdleGrammar::Exact,
            action: IdleAction::Skills,
            work: IdleWork::Local,
        }],
        busy_read: Some(BusyReadAction::Skills),
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::resources::skills,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::ReadOnlyNow),
        },
    },
    CommandSpec {
        name: "/skill",
        description: "Load a skill's instructions into context",
        usage_hint: Some("<name>"),
        surface: tui_only(
            "/skill loads a skill into a running session. With `bonsai -p`, name the skill in your prompt.",
        ),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::resources::skill,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/memory",
        description: "Manage persistent memory entries (toggle, edit, delete)",
        usage_hint: Some("[<name>|forget <name>]"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: Some(BusyReadAction::Memory),
        busy_immediate: Some(ImmediateAction::MemoryForget),
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::memory::memory,
            busy: BusyPolicy::Dynamic(super::busy::memory),
        },
    },
    CommandSpec {
        name: "/remember",
        description: "Save a fact to persistent memory",
        usage_hint: Some("[project] <fact>"),
        surface: both(),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Remember),
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::memory::remember,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/init",
        description: "Create or improve concise project AGENTS.md guidance",
        usage_hint: None,
        surface: tui_only_no_args(
            "/init is a TUI workflow — type /init inside the bonsai TUI to create project-aware AGENTS.md guidance.",
        ),
        submit: None,
        idle: &[
            IdleRoute {
                grammar: IdleGrammar::Exact,
                action: IdleAction::Init,
                work: IdleWork::Model,
            },
            IdleRoute {
                grammar: IdleGrammar::Prefix,
                action: IdleAction::InitWithArgs,
                work: IdleWork::Local,
            },
        ],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/lsp",
        description: "Show or restart servers",
        usage_hint: Some("[restart <path>]"),
        surface: tui_only(
            "Language servers belong to a running session. Use /lsp inside the bonsai TUI.",
        ),
        submit: None,
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::system::lsp,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
    CommandSpec {
        name: "/theme",
        description: "Switch color theme (or export <name>)",
        usage_hint: Some("theme"),
        surface: tui_only("Theme switching is a TUI feature — use /theme inside the bonsai TUI."),
        submit: None,
        idle: &[IdleRoute {
            grammar: IdleGrammar::TrimmedArguments,
            action: IdleAction::Theme,
            work: IdleWork::Local,
        }],
        busy_read: None,
        busy_immediate: Some(ImmediateAction::Theme),
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::RunNow),
        },
    },
    CommandSpec {
        name: "/bonsai",
        description: "Grow a fresh bonsai tree",
        usage_hint: None,
        surface: tui_only_no_args(
            "/bonsai is a TUI decoration — run it inside the bonsai TUI to regrow the tree.",
        ),
        submit: Some(SubmitRoute {
            input: SubmitInput::Exact,
            action: SubmitAction::Bonsai,
        }),
        idle: &[],
        busy_read: None,
        busy_immediate: None,
        persistence: None,
        menu: CommandMenu::Search,
        aliases: &[],
        execution: CommandExecution::Handler {
            handler: common::fallback,
            busy: BusyPolicy::Fixed(BusyCommandBehavior::Block),
        },
    },
];

/// Exact command spelling or a case-insensitive legacy alias. Canonical command
/// dispatch deliberately retains its existing case-sensitive grammar.
pub(in crate::commands) fn dispatch_spec(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| {
        spec.name == name
            || spec
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
    })
}

pub(in crate::commands) fn metadata_spec(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| {
        spec.name.eq_ignore_ascii_case(name)
            || spec
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
    })
}

pub(in crate::commands) fn canonical_legacy_name(name: &str) -> &str {
    COMMANDS
        .iter()
        .find(|spec| {
            spec.aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
        })
        .map_or(name, |spec| spec.name)
}

#[derive(Debug)]
struct NamespaceSpec {
    prefix: &'static str,
    handler: SharedCommandHandler,
    busy: BusyCommandBehavior,
}

const NAMESPACES: &[NamespaceSpec] = &[NamespaceSpec {
    prefix: "/mcp:",
    handler: common::system::mcp_prompt,
    busy: BusyCommandBehavior::Block,
}];

pub(in crate::commands) fn namespace_handler(input: &str) -> Option<SharedCommandHandler> {
    NAMESPACES
        .iter()
        .find(|namespace| input.trim_start().starts_with(namespace.prefix))
        .map(|namespace| namespace.handler)
}

pub(in crate::commands) fn namespace_busy(input: &str) -> Option<BusyCommandBehavior> {
    NAMESPACES
        .iter()
        .find(|namespace| input.trim_start().starts_with(namespace.prefix))
        .map(|namespace| namespace.busy)
}

/// Submit routes run before idle/busy routing and never require the agent lock.
#[derive(Debug)]
struct SubmitRoute {
    input: SubmitInput,
    action: SubmitAction,
}

#[derive(Debug, Clone, Copy)]
enum SubmitInput {
    /// Only the trimmed command and its exact legacy spellings.
    Exact,
    /// All argument forms; the handler owns its argument grammar.
    Token,
}

impl SubmitRoute {
    fn accepts(&self, spec: &CommandSpec, input: &str) -> bool {
        let name = match self.input {
            SubmitInput::Exact => input.trim(),
            SubmitInput::Token => input.split_whitespace().next().unwrap_or_default(),
        };
        name == spec.name || spec.aliases.contains(&name)
    }
}

/// Select the any-state TUI handler using the command's declared input grammar.
pub(crate) fn submit_action(input: &str) -> Option<SubmitAction> {
    COMMANDS.iter().find_map(|spec| {
        let route = spec.submit.as_ref()?;
        route.accepts(spec, input).then_some(route.action)
    })
}

/// A selected idle command, retaining its registered action and parsed argument.
#[derive(Debug, Clone, Copy)]
pub(crate) struct IdleCommand<'a> {
    pub(crate) name: &'static str,
    pub(crate) argument: &'a str,
    pub(crate) action: IdleAction,
    work: IdleWork,
}

impl IdleCommand<'_> {
    /// Whether this route needs the model-work budget gate before dispatch.
    pub(crate) const fn dispatches_model_work(self) -> bool {
        matches!(self.work, IdleWork::Model)
    }
}

#[derive(Debug, Clone, Copy)]
enum IdleWork {
    Local,
    Model,
}

#[derive(Debug)]
struct IdleRoute {
    grammar: IdleGrammar,
    action: IdleAction,
    work: IdleWork,
}

/// Input forms deliberately retain the existing command-specific whitespace rules.
#[derive(Debug, Clone, Copy)]
enum IdleGrammar {
    Exact,
    ExactSuffix(&'static str),
    TrimmedArguments,
    RawWhitespaceArguments,
    RawSpaceArguments,
    Token,
    Prefix,
}

impl IdleGrammar {
    fn priority(self) -> u8 {
        match self {
            Self::Exact | Self::ExactSuffix(_) => 0,
            Self::Prefix => 2,
            _ => 1,
        }
    }

    fn argument<'a>(self, spec: &CommandSpec, input: &'a str) -> Option<&'a str> {
        match self {
            Self::Exact => (input == spec.name
                || spec
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(input)))
            .then_some(""),
            Self::ExactSuffix(suffix) => input
                .strip_prefix(spec.name)
                .filter(|rest| *rest == suffix)
                .map(str::trim),
            Self::TrimmedArguments => {
                let rest = input.trim().strip_prefix(spec.name)?;
                (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
            }
            Self::RawWhitespaceArguments => {
                let rest = input.strip_prefix(spec.name)?;
                (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
            }
            Self::RawSpaceArguments => {
                let rest = input.strip_prefix(spec.name)?;
                (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim())
            }
            Self::Token => {
                if input.split_whitespace().next()? != spec.name {
                    return None;
                }
                input.trim().strip_prefix(spec.name).map(str::trim)
            }
            Self::Prefix => input.strip_prefix(spec.name).map(str::trim),
        }
    }
}

/// Select an idle implementation with exact forms ahead of usage/prefix fallbacks.
pub(crate) fn idle_command(input: &str) -> Option<IdleCommand<'_>> {
    let mut selected = None;
    let mut priority = u8::MAX;
    for spec in COMMANDS {
        let Some(implementation) = spec.resolved() else {
            continue;
        };
        for route in implementation.idle {
            if let Some(argument) = route.grammar.argument(spec, input)
                && route.grammar.priority() < priority
            {
                priority = route.grammar.priority();
                selected = Some(IdleCommand {
                    name: spec.name,
                    argument,
                    action: route.action,
                    work: route.work,
                });
            }
        }
    }
    selected
}

/// Select the cached/lock-free executor using the same aliases as shared dispatch.
pub(crate) fn busy_read_action(input: &str) -> Option<BusyReadAction> {
    dispatch_spec(input.split_whitespace().next()?)?
        .resolved()?
        .busy_read
}

/// Select the immediate executor and its declared autonomy capability.
pub(crate) fn busy_immediate_action(input: &str) -> Option<ImmediateAction> {
    dispatch_spec(input.split_whitespace().next()?)?
        .resolved()?
        .busy_immediate
}

/// Parse persistence input from the command's registered pure argument parser.
pub(crate) fn persistence_command(
    input: &str,
) -> Option<persistence_input::PersistenceCommand<'_>> {
    let trimmed = input.trim();
    let (name, argument) = trimmed
        .split_once(char::is_whitespace)
        .map_or((trimmed, ""), |(name, rest)| (name, rest.trim()));
    let parser = COMMANDS
        .iter()
        .find(|spec| spec.name == name)?
        .resolved()?
        .persistence?;
    Some(parser(argument))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_names_and_legacy_aliases_are_unambiguous_and_have_handlers() {
        assert_eq!(COMMANDS.len(), 79);
        let mut names = std::collections::BTreeMap::new();
        for spec in COMMANDS {
            for name in std::iter::once(&spec.name).chain(spec.aliases) {
                assert!(
                    names.insert(name.to_ascii_lowercase(), spec.name).is_none(),
                    "duplicate command spelling: {name}"
                );
                assert!(
                    metadata_spec(name).is_some(),
                    "undiscoverable spelling: {name}"
                );
                assert!(
                    dispatch_spec(name).unwrap().shared_handler().is_some(),
                    "missing handler: {name}"
                );
            }
            assert!(
                spec.implementation().is_some(),
                "unresolved or cyclic alias: {}",
                spec.name
            );
        }
    }
    #[test]
    fn submit_routes_preserve_any_state_argument_and_case_boundaries() {
        for (command, action) in [
            ("/work", SubmitAction::Work),
            ("/changes", SubmitAction::Changes),
            ("/find", SubmitAction::Find),
        ] {
            assert_eq!(submit_action(command), Some(action));
            let with_args = format!("{command} extra");
            assert_eq!(submit_action(&with_args), None);
            assert_eq!(
                super::super::busy_behavior_for(&with_args),
                BusyCommandBehavior::Block
            );
        }
        assert_eq!(submit_action("/goal status"), Some(SubmitAction::Goal));
        assert_eq!(submit_action("/questions extra"), None);
        for input in [
            "/goal",
            "/goal pause",
            " /goal status",
            "/copy nonsense",
            "/questions",
            " /questions ",
            "/subtasks",
            "/tasks",
            "/providers add custom",
        ] {
            assert!(
                submit_action(input).is_some(),
                "missing submit route: {input}"
            );
        }
        for input in [
            "/questions extra",
            "/tasks extra",
            "/agents new",
            "/skills extra",
            "/SUBTASKS",
            "/GOAL",
            "/goalposts",
            "/providers-new",
            "hello world",
        ] {
            assert!(
                submit_action(input).is_none(),
                "unexpected submit route: {input}"
            );
        }
        for spec in COMMANDS.iter().filter(|spec| spec.submit.is_some()) {
            let matching_routes = COMMANDS
                .iter()
                .filter(|candidate| {
                    candidate
                        .submit
                        .as_ref()
                        .is_some_and(|route| route.accepts(candidate, spec.name))
                })
                .count();
            assert_eq!(
                matching_routes, 1,
                "ambiguous submit handler: {}",
                spec.name
            );
        }
    }
    #[test]
    fn persistence_arguments_stay_borrowed_and_respect_token_boundaries() {
        use super::persistence_input::PersistenceCommand::*;
        for (input, expected) in [
            ("/export session", ExportSession("")),
            ("/export session.txt", ExportPlan("session.txt")),
            ("/export session  path --json", ExportSession("path --json")),
            ("/sessions all", DiagnosticSessions),
            (" /sessions allx ", Sessions),
            ("/search  words with  spaces ", Search("words with  spaces")),
        ] {
            assert_eq!(persistence_command(input), Some(expected), "{input}");
        }
    }

    #[test]
    fn idle_grammar_preserves_whitespace_aliases_and_usage_fallbacks() {
        for (input, name, argument, model_work) in [
            ("/MODELS", "/model", "", false),
            ("/retry\tf", "/retry", "f", true),
            ("/retry\u{2003}f", "/retry", "f", true),
            (" /theme\tdark ", "/theme", "dark", false),
            (" /sandbox\tstatus ", "/sandbox", "status", false),
            ("/wizard local", "/wizard", "local", false),
            ("/providers add local", "/providers", "add local", false),
            ("/agents new", "/agents", "new", false),
            ("/init", "/init", "", true),
            ("/initfoo", "/init", "foo", false),
            ("/init help", "/init", "help", false),
            (" /sessions\tall ", "/sessions", "all", false),
        ] {
            let selected =
                idle_command(input).unwrap_or_else(|| panic!("missing idle route for {input}"));
            assert_eq!(
                (
                    selected.name,
                    selected.argument,
                    selected.dispatches_model_work()
                ),
                (name, argument, model_work),
                "{input}"
            );
        }
        for input in [
            "/model ",
            " /models",
            "/MODEL",
            "/models next",
            "/wizard\tlocal",
            "/providers\tlist",
            "/agents new ",
            " /initfoo",
            "/retryfoo",
            "/themepark",
        ] {
            assert!(
                idle_command(input).is_none(),
                "unexpected idle route for {input}"
            );
        }
    }

    #[test]
    fn every_declared_idle_route_has_one_selected_handler() {
        for spec in COMMANDS {
            let implementation = spec.resolved().unwrap();
            for route in implementation.idle {
                let input = match route.grammar {
                    IdleGrammar::Exact => spec.name.to_string(),
                    IdleGrammar::ExactSuffix(suffix) => format!("{}{suffix}", spec.name),
                    IdleGrammar::Prefix => format!("{}typo", spec.name),
                    _ => format!("{} argument", spec.name),
                };
                let selected = idle_command(&input).unwrap();
                assert_eq!(selected.action, route.action, "{input}");
                assert_eq!(selected.name, spec.name, "idle route shadowed: {input}");
                let matches = COMMANDS
                    .iter()
                    .flat_map(|candidate| {
                        candidate
                            .resolved()
                            .unwrap()
                            .idle
                            .iter()
                            .map(move |route| (candidate, route))
                    })
                    .filter(|(candidate, other)| {
                        other.grammar.priority() == route.grammar.priority()
                            && other.grammar.argument(candidate, &input).is_some()
                    })
                    .count();
                assert_eq!(matches, 1, "ambiguous idle route: {input}");
            }
            if implementation.persistence.is_some() {
                assert!(
                    idle_command(spec.name).is_some(),
                    "missing persistence idle handler: {}",
                    spec.name
                );
                assert!(
                    busy_immediate_action(spec.name).is_some(),
                    "missing persistence busy handler: {}",
                    spec.name
                );
                assert!(
                    persistence_command(spec.name).is_some(),
                    "missing persistence parser: {}",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn supported_busy_inputs_have_a_handler_for_their_declared_capability() {
        let inputs = COMMANDS.iter().map(|spec| spec.name.to_string()).chain(
            [
                "/goal status",
                "/goal finish the task",
                "/sandbox status",
                "/sandbox off",
                "/self-review status",
                "/self-review off",
                "/pure on",
                "/smol on",
                "/serenity off",
                "/memory 1",
                "/memory forget 1",
                "/remember verified fact",
                "/providers list",
                "/permissions list",
                "/theme dark",
                "/sessions all",
                "/models",
                "/MODELS",
                "/subtasks",
            ]
            .into_iter()
            .map(str::to_string),
        );
        for input in inputs {
            match super::super::busy_behavior_for(&input) {
                BusyCommandBehavior::ReadOnlyNow => assert!(
                    busy_read_action(&input).is_some() || submit_action(&input).is_some(),
                    "missing cached/any-state handler: {input}"
                ),
                BusyCommandBehavior::RunNow => assert!(
                    busy_immediate_action(&input).is_some() || submit_action(&input).is_some(),
                    "missing immediate/any-state handler: {input}"
                ),
                BusyCommandBehavior::DeferUntilIdle | BusyCommandBehavior::Block => {}
            }
        }
    }
}
