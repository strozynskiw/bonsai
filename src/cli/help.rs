//! Local help pages. The same command paths and option names drive completions.
use std::fmt::Write as _;

pub(crate) fn help_text() -> &'static str {
    concat!(
        "bonsai ",
        env!("CARGO_PKG_VERSION"),
        r#"

Usage: bonsai [options] ["<first message>"]
       bonsai <command> [options]

Start here
  bonsai                         Start a terminal chat
  bonsai "fix the failing test"  Start with one quoted, multi-word task
  bonsai -c [id]                 Resume the latest or a specific session
  bonsai -p "<prompt>"           Print one answer and exit
  bonsai sessions                List this project's session IDs
  bonsai web                     Open the browser already signed in
  bonsai ui                      Open the desktop app
  bonsai trust                   Review trust for this folder in a terminal

More commands
  Projects      work issue, review, recheck, recovery, export
  Integrations  serve, acp, completions
  Diagnostics   doctor, bug, update, model-catalog, eval

Help
  bonsai help <command>        Show options and examples, e.g. bonsai help web
  bonsai help tui              Terminal options, folders and accessibility
  bonsai help print            Print options, checks, limits and exit codes
  -h, --help                   Show this page or add to a command
  -V, --version                Show the installed version"#
    )
}

pub(crate) type Options = &'static [(&'static str, &'static str)];

#[derive(Debug)]
pub(crate) struct Page {
    pub(crate) path: &'static str,
    usage: &'static str,
    pub(crate) summary: &'static str,
    groups: &'static [Options],
    examples: &'static str,
}

impl Page {
    pub(crate) fn options(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        self.groups.iter().flat_map(|group| group.iter().copied())
    }

    pub(crate) fn text(&self) -> String {
        let mut text = if self.path == "acp" {
            crate::acp::USAGE.to_owned()
        } else {
            format!("Usage: bonsai {}\n\n{}", self.usage, self.summary)
        };
        let mut children = children(self.path).peekable();
        if children.peek().is_some() {
            text.push_str("\n\nCommands");
            for (name, child) in children {
                let _ = write!(text, "\n  {name:<18} {}", child.summary);
            }
            let _ = write!(
                text,
                "\n  See bonsai help {} <command> for options.",
                self.path
            );
        }
        if !self.groups.is_empty() {
            text.push_str("\n\nOptions");
            let width = self
                .options()
                .map(|(name, _)| name.len())
                .max()
                .unwrap_or_default();
            for (name, explanation) in self.options() {
                let mut label = name;
                for line in explanation.lines() {
                    let _ = write!(text, "\n  {label:<width$}  {line}");
                    label = "";
                }
            }
        }
        match self.path {
            "tui" => text.push_str(TUI_NOTES),
            "print" => text.push_str(PRINT_NOTES),
            _ => {}
        }
        text.push_str(if self.examples.contains('\n') {
            "\n\nExamples"
        } else {
            "\n\nExample"
        });
        for example in self.examples.lines() {
            let _ = write!(text, "\n  bonsai {example}");
        }
        text
    }
}

pub(crate) fn children(parent: &str) -> impl Iterator<Item = (&'static str, &'static Page)> + '_ {
    PAGES.iter().filter_map(move |page| {
        let (prefix, name) = page.path.rsplit_once(' ').unwrap_or(("", page.path));
        (prefix == parent && !matches!(name, "tui" | "print")).then_some((name, page))
    })
}

/// Match only a complete command path. A flag value such as the literal
/// description in "bug --description --help" still belongs to the parser.
pub(crate) fn requested(args: &[String]) -> Option<&'static Page> {
    let path = match args {
        [path @ .., flag] if matches!(flag.as_str(), "-h" | "--help") => path,
        [help, path @ ..] if help == "help" => path,
        _ => return None,
    };
    PAGES.iter().find(|page| match path {
        [word] if matches!(word.as_str(), "-p" | "--print") => page.path == "print",
        [word] if matches!(word.as_str(), "-c" | "--continue") => page.path == "tui",
        _ => page
            .path
            .split_ascii_whitespace()
            .eq(path.iter().map(String::as_str)),
    })
}

const TUI_NOTES: &str = r#"

One quoted, multi-word prompt goes to the model after setup. The terminal
stays open for follow-ups. Run bonsai sessions to find a session ID.
A second session in a Git checkout normally gets its own worktree.
Use /authorize in the terminal to connect a provider.

Optional env bootstrap
  BONSAI_PROVIDER=<id> selects a provider. Set its *_API_KEY, *_MODEL or
  *_BASE_URL in your shell. See docs/configuration.md for more settings.

Install from source
  cargo install --git https://github.com/strozynskiw/bonsai --locked"#;

const PRINT_NOTES: &str = r#"

Omit the prompt or use - to read stdin. Use --print=<text> for a leading dash.
Mutating runs normally use a trusted Git worktree. Inspect the result with
bonsai recovery inspect <id> before merging.
BONSAI_PROVIDER chooses a fresh session's provider. BONSAI_AUTONOMY sets
the default approval level. BONSAI_SELF_REVIEW accepts auto, on, ask or off.

For agents
  --report brief writes one JSON line with status, exit_code, session_id,
  recovery_id, worktree, base_commit, changed_files, verification, summary,
  blocker and cost_micros. The transcript stays in the session store.
  Status is succeeded, failed, blocked or budget_exhausted.
  If blocked, answer with bonsai -c <session_id> -p "<answer>" and the same
  flags to resume in the original worktree.

Exit codes
  0 completed     1 runtime failure   2 usage     3 auth/config
  4 blocked       124 timeout         130 SIGINT  143 SIGTERM"#;

const CONTINUE: Options = &[(
    "-c, --continue [id]",
    "Resume the latest session or one by ID",
)];
const WORKSPACE: Options = &[
    ("--isolation <mode>", "auto, worktree or off"),
    ("--add-dir <folder>", "Allow extra read access, repeatable"),
];
const DISPLAY: Options = &[
    ("--reduced-motion", "Freeze animations and keep timers"),
    (
        "--screen-reader",
        "Use a linear transcript without mouse capture",
    ),
];
const PRINT: Options = &[
    ("-p, --print [<prompt>|-]", "Print one answer and exit"),
    ("--output-format <format>", "text, json or stream-json"),
    (
        "--output-schema <file>",
        "Answer with JSON that matches this JSON Schema",
    ),
    (
        "--autonomy <level>",
        "ask, conservative, balanced, auto-accept, yolo",
    ),
    ("--yolo", "Shortcut for --autonomy yolo"),
    ("--model <id>", "Override the model for this run"),
    ("--effort <level>", EFFORT),
    ("--mode <mode>", "Prompt size: full, smol, tiny, pure"),
    (
        "--append-system-prompt <text>",
        "Append instructions to the system prompt",
    ),
    (
        "--prompt-budget",
        "Estimate tokens as JSON without a model call",
    ),
    ("--max-turns <n>", "Cap agent turns"),
    ("--unlimited-turns", "Remove the saved turn limit"),
    ("--timeout <seconds>", "Limit the whole run"),
    ("--unlimited-time", "Remove the saved run time limit"),
    ("--max-generation-seconds <n>", "Limit each generation"),
    ("--max-output-chars <n>", "Cap streamed characters"),
    ("--max-tool-seconds <n>", "Limit each tool call"),
    (
        "--wait-for-limit <seconds>",
        "Wait once for a usage limit to reset",
    ),
    (
        "--report <mode>",
        "full or brief (brief replaces --output-format)",
    ),
    ("--verify <command>", "Check the result, repeatable"),
    (
        "--verify-retries <n>",
        "Retry after failed checks, default 0",
    ),
    (
        "--scope <glob>",
        "Restrict writes to matching paths, repeatable",
    ),
    (
        "--summary-max-chars <n>",
        "Limit the brief summary, default 1200",
    ),
    ("--blocker-exit", "Exit 4 if a caller decision is needed"),
];
const EFFORT: &str =
    "default, off, on, minimal, low, medium,\nhigh, xhigh, max, ultra or budget:<tokens>";
const LISTEN: Options = &[
    (
        "--bind <ip:port>",
        "Listen on a literal address, default 127.0.0.1:0",
    ),
    ("--agents <n>", "Load 1 to 8 sessions at once, default 3"),
    (
        "--allow-host <host>",
        "Allow an additional Host header, repeatable",
    ),
    (
        "--allow-origin <origin>",
        "Allow an exact scheme://authority, repeatable",
    ),
    (
        "--tls-cert <pem>",
        "TLS certificate file, requires --tls-key",
    ),
    (
        "--tls-key <pem>",
        "TLS private key file, requires --tls-cert",
    ),
    ("--allow-remote", "Permit non-loopback binding with TLS"),
];
const REPORT: Options = &[
    ("--format <format>", "md (markdown) or json"),
    ("-o, --output <path>", "Write to a file instead of stdout"),
];
const JSON: Options = &[("--json", "Write JSON to stdout")];
const EVAL: Options = &[
    ("--suite <path>", "Read a suite TOML file"),
    ("--mode mock|live|replay", "Use mock by default"),
    (
        "--record-provider-streams <dir>",
        "Save private provider streams in live mode",
    ),
    (
        "--replay-dir <dir>",
        "Read recorded fixtures in replay mode",
    ),
    ("--provider <id>", "Choose the live provider"),
    ("--model <id>", "Choose the live model"),
    ("--effort <level>", EFFORT),
    ("--task <id>", "Run only this task"),
    ("--seed <n>", "Override the suite seed"),
    ("--out <dir>", "Set the parent directory for run reports"),
    (
        "--baseline <path>",
        "Check for regressions against this baseline",
    ),
    (
        "--qualification",
        "Require the complete language and LSP matrix",
    ),
    (
        "--fail-on-task-failure",
        "Exit with an error on task or budget failure",
    ),
];
const IMPORT: Options = &[
    ("--result <path>", "Read the benchmark result"),
    ("--out <path>", "Write the imported result"),
];

const fn page(
    path: &'static str,
    usage: &'static str,
    summary: &'static str,
    groups: &'static [Options],
    examples: &'static str,
) -> Page {
    Page {
        path,
        usage,
        summary,
        groups,
        examples,
    }
}

pub(crate) const PAGES: &[Page] = &[
    page(
        "tui",
        r#"[options] ["<first message>"]"#,
        "Start or resume an interactive terminal session.",
        &[CONTINUE, WORKSPACE, DISPLAY],
        "\"fix the failing test\"\n-c 52 --add-dir ../docs",
    ),
    page(
        "print",
        r#"[-c [id]] -p ["<prompt>"|-] [options]"#,
        "Run one non-interactive task.",
        &[PRINT, CONTINUE, WORKSPACE],
        "-p \"Explain the latest change\" --output-format json\n-p \"Fix the build\" --report brief --verify \"cargo check\" --blocker-exit",
    ),
    page(
        "help",
        "help [command]",
        "Show an overview or the options for one command.",
        &[],
        "help web\nhelp serve token mint",
    ),
    page(
        "version",
        "version",
        "Show the installed version. You can also use -V or --version.",
        &[],
        "version",
    ),
    page(
        "trust",
        "trust",
        "Review trust for the current folder in a local terminal.\nType trust to allow project code to run. Press Enter to leave trust unchanged.",
        &[],
        "trust",
    ),
    page(
        "web",
        "web [options]",
        "Start the web UI and open a signed-in browser window.",
        &[
            &[("--no-open", "Print a one-time sign-in link instead")],
            LISTEN,
        ],
        "web\nweb --no-open --bind 127.0.0.1:8080",
    ),
    page(
        "ui",
        "ui [--history-json]",
        "Open the desktop app in this workspace.",
        &[&[(
            "--history-json",
            "Print local project history instead of opening the app",
        )]],
        "ui\nui --history-json",
    ),
    page(
        "serve",
        "serve [options]",
        "Start the HTTP and SSE server and print its address and token file.",
        &[
            LISTEN,
            &[(
                "--desktop-setup",
                "Reserved for the desktop shell, used alone",
            )],
        ],
        "serve\nserve --agents 2",
    ),
    page(
        "serve token",
        "serve token <command>",
        "Manage server access tokens.",
        &[],
        "serve token mint --output client.token --scope read",
    ),
    page(
        "serve token mint",
        "serve token mint --output <path> [options]",
        "Create a scoped access token.",
        &[&[
            ("--output <path>", "Write the token to this file (required)"),
            ("--ttl <seconds>", "Lifetime from 1 to 86400, default 3600"),
            (
                "--scope <scope>",
                "read, control, respond, artifacts or providers, repeatable",
            ),
            ("--session <id>", "Restrict access to a session, repeatable"),
        ]],
        "serve token mint --output client.token --scope read --ttl 600",
    ),
    page(
        "serve token revoke",
        "serve token revoke <id>",
        "Revoke a token by ID.",
        &[],
        "serve token revoke \"$TOKEN_ID\"",
    ),
    page(
        "acp",
        "acp",
        "Run Agent Client Protocol v1 over stdio.",
        &[],
        "acp",
    ),
    page(
        "sessions",
        "sessions [options]",
        "List this project's sessions, newest first.",
        &[
            &[("--limit <n>", "Show up to n sessions, default 20")],
            JSON,
        ],
        "sessions\nsessions --limit 5 --json",
    ),
    page(
        "export",
        "export <session-id> [options]",
        "Write a redacted session transcript.",
        &[REPORT, &[("--reasoning", "Include recorded reasoning")]],
        "export 52\nexport 52 --format json -o session.json",
    ),
    page(
        "recheck",
        "recheck [session-id] [options]",
        "Repeat checks for a finished change on a clean copy.",
        &[
            &[
                ("--all", "Run all checks instead of choosing"),
                (
                    "--check <name|command>",
                    "Select a check by name or command, repeatable",
                ),
            ],
            REPORT,
        ],
        "recheck\nrecheck 52 --all --format json",
    ),
    page(
        "work",
        "work issue <number|url> [options]",
        "Start a coding session from a GitHub issue using gh.",
        &[WORKSPACE, DISPLAY],
        "work issue 42",
    ),
    page(
        "work issue",
        "work issue <number|url> [options]",
        "Use a new worktree unless isolation is off.",
        &[WORKSPACE, DISPLAY],
        "work issue 42 --add-dir ../docs",
    ),
    page(
        "review",
        "review --pr <number|url> [--model <id>]",
        "Review a GitHub pull request and check findings.",
        &[&[
            ("--pr <number|url>", "Choose a pull request"),
            ("--model <id>", "Override the review model"),
        ]],
        "review --pr 52\nreview external",
    ),
    page(
        "review external",
        "review external [reviewer-id] [options]",
        "List reviewers or preview a read-only ACP review.",
        &[&[
            ("--scope <scope>", "changes, staged or last"),
            (
                "--approve <code>",
                "Authorize the preview before --question",
            ),
            (
                "--question <text>",
                "Ask a specific question, put this option last",
            ),
        ]],
        "review external\nreview external local --scope staged",
    ),
    page(
        "recovery",
        "recovery <command>",
        "Inspect or finish an isolated worktree using its recovery ID.",
        &[],
        "recovery list\nrecovery diff 123-test --stat",
    ),
    page(
        "recovery list",
        "recovery list",
        "List recovery worktrees and IDs.",
        &[],
        "recovery list",
    ),
    page(
        "recovery inspect",
        "recovery inspect <id>",
        "Show details for a recovery worktree.",
        &[],
        "recovery inspect 123-test",
    ),
    page(
        "recovery diff",
        "recovery diff <id> [options]",
        "Show the changes in a recovery worktree.",
        &[&[
            ("--stat", "Show a summary instead of the patch"),
            ("--path <file>", "Limit the diff to a file, repeatable"),
        ]],
        "recovery diff 123-test --stat\nrecovery diff 123-test --path src/main.rs",
    ),
    page(
        "recovery merge",
        "recovery merge <id>",
        "Apply the result to the source checkout.",
        &[],
        "recovery merge 123-test",
    ),
    page(
        "recovery keep",
        "recovery keep <id> [branch]",
        "Keep the work on a branch.",
        &[],
        "recovery keep 123-test draft",
    ),
    page(
        "recovery discard",
        "recovery discard <id>",
        "Discard the worktree and its changes.",
        &[],
        "recovery discard 123-test",
    ),
    page(
        "doctor",
        "doctor [--json] [--online | --gc]",
        "Check configuration and local tools offline by default.",
        &[
            &[
                ("--online", "Also run online diagnostics"),
                (
                    "--gc",
                    "Clean up stale locks, old backups and generated output locally",
                ),
            ],
            JSON,
        ],
        "doctor\ndoctor --json",
    ),
    page(
        "bug",
        "bug --description <text> [--include-log]",
        "Build a local support bundle.",
        &[&[
            ("-d, --description <text>", "Describe what happened"),
            ("--include-log", "Include the log in the bundle"),
        ]],
        "bug -d \"The terminal stopped refreshing\"",
    ),
    page(
        "update",
        "update [--check]",
        "Install the newest signed release.",
        &[&[("--check", "Report available updates without installing")]],
        "update --check\nupdate",
    ),
    page(
        "completions",
        "completions bash|zsh|fish",
        "Print a shell completion script.",
        &[],
        "completions bash\ncompletions fish",
    ),
    page(
        "model-catalog",
        "model-catalog <command>",
        "Validate or refresh provider and model metadata.",
        &[],
        "model-catalog check models-dev.json\nmodel-catalog refresh",
    ),
    page(
        "model-catalog check",
        "model-catalog check <models-dev.json>",
        "Validate a Models.dev JSON file.",
        &[],
        "model-catalog check models-dev.json",
    ),
    page(
        "model-catalog refresh",
        "model-catalog refresh",
        "Refresh the catalog and connected model listings.",
        &[],
        "model-catalog refresh",
    ),
    page(
        "eval",
        "eval [options]",
        "Run an evaluation suite and write a report.",
        &[EVAL, JSON],
        "eval --mode mock\neval --mode replay --replay-dir fixtures",
    ),
    page(
        "eval adapter",
        "eval adapter <command>",
        "Run or import a pinned external benchmark contract.",
        &[],
        "eval adapter run --request request.json",
    ),
    page(
        "eval adapter run",
        "eval adapter run --request <path> [options]",
        "Run an external benchmark request.",
        &[
            &[
                ("--request <path>", "Read the benchmark request"),
                ("--out <dir>", "Choose the output directory"),
                ("--force", "Run again even if a matching result exists"),
            ],
            JSON,
        ],
        "eval adapter run --request request.json --json",
    ),
    page(
        "eval adapter import-harbor",
        "eval adapter import-harbor --result <path> --out <path> [--json]",
        "Import a Harbor benchmark result.",
        &[IMPORT, JSON],
        "eval adapter import-harbor --result result.json --out report.json",
    ),
    page(
        "eval adapter import-scorecard",
        "eval adapter import-scorecard --result <path> --out <path>",
        "Import an offline scorecard.",
        &[IMPORT],
        "eval adapter import-scorecard --result result.json --out scorecard.json",
    ),
    page(
        "eval adapter compare",
        "eval adapter compare --candidate <scorecard> --out <baseline>",
        "Compare a candidate scorecard with a baseline.",
        &[&[
            ("--candidate <scorecard>", "Read the candidate scorecard"),
            ("--out <baseline>", "Read the baseline to compare against"),
        ]],
        "eval adapter compare --candidate scorecard.json --out baseline.json",
    ),
];
