//! Recognize requested checks and classify observed commands and their output.

mod go;

use super::*;
use crate::tool::ScriptLink;
use crate::util::shell::{executable_name, shell_name};

/// Recognize only unambiguous imperative requests for conventionally named
/// shell checks. Quoted prose, conditional, and negative language stays unclassified.
pub(super) fn requested_shell_checks(prompt: &str) -> HashSet<(String, String)> {
    let Some(words) = direct_check_request_words(prompt) else {
        return HashSet::new();
    };
    let mut checks = HashSet::new();
    for index in 0..words.len().saturating_sub(2) {
        if !words[index].eq_ignore_ascii_case("run") {
            continue;
        }
        if index > 0 {
            let previous = words[index - 1]
                .trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase();
            let direct_question = previous == "you"
                && index >= 2
                && ["can", "could", "would"]
                    .iter()
                    .any(|word| words[index - 2].eq_ignore_ascii_case(word));
            if !matches!(previous.as_str(), "and" | "then" | "please") && !direct_question {
                continue;
            }
        }
        let mut shell = words[index + 1];
        let mut script = words[index + 2].trim_end_matches([',', '.', ';', ':', '?']);
        if let Some(unquoted_shell) = shell.strip_prefix('`') {
            let Some(unquoted_script) = script.strip_suffix('`') else {
                continue;
            };
            shell = unquoted_shell;
            script = unquoted_script;
        } else if let Some(quoted_script) = script.strip_prefix('`') {
            let Some(unquoted_script) = quoted_script.strip_suffix('`') else {
                continue;
            };
            script = unquoted_script;
        }
        if let Some(check) = direct_shell_check(&format!("{shell} {script}")) {
            checks.insert(check);
        }
    }
    checks
}

fn direct_check_request_words(prompt: &str) -> Option<Vec<&str>> {
    if prompt.contains(['\'', '"', '\n', '\r']) || prompt.contains("```") {
        return None;
    }
    if prompt.contains('?')
        && !["can you ", "could you ", "would you ", "please "]
            .iter()
            .any(|prefix| prompt.trim_start().to_ascii_lowercase().starts_with(prefix))
    {
        return None;
    }
    let words = prompt.split_whitespace().collect::<Vec<_>>();
    if words.iter().any(|word| {
        matches!(
            word.trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase()
                .as_str(),
            "not"
                | "no"
                | "never"
                | "without"
                | "unless"
                | "if"
                | "when"
                | "only"
                | "avoid"
                | "forbid"
                | "forbidden"
                | "prohibit"
                | "except"
                | "hypothetically"
                | "how"
                | "whether"
                | "why"
                | "what"
        )
    }) {
        return None;
    }
    Some(words)
}

pub(super) fn requested_cargo_checks(prompt: &str) -> HashSet<String> {
    let lower = prompt.to_ascii_lowercase();
    // An explicit compile-only request can be followed by a clarification that
    // tests must not run. Keep that distinct from a prohibition on commands.
    let cleaned = if lower.contains("cargo test") && lower.contains("--no-run") {
        lower.replace("do not run the tests", "")
    } else {
        lower
    };
    let Some(words) = direct_check_request_words(&cleaned) else {
        return HashSet::new();
    };
    let mut checks = HashSet::new();
    for index in 0..words.len().saturating_sub(2) {
        if !words[index].eq_ignore_ascii_case("run") {
            continue;
        }
        if index > 0 {
            let previous = words[index - 1]
                .trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase();
            let direct_question = previous == "you"
                && index >= 2
                && ["can", "could", "would"]
                    .iter()
                    .any(|word| words[index - 2].eq_ignore_ascii_case(word));
            let comma_after_directive = words[index - 1].ends_with(',')
                && words[..index].iter().any(|word| {
                    matches!(
                        word.trim_matches(|c: char| !c.is_ascii_alphabetic())
                            .to_ascii_lowercase()
                            .as_str(),
                        "fix"
                            | "implement"
                            | "update"
                            | "change"
                            | "edit"
                            | "build"
                            | "repair"
                            | "inspect"
                            | "review"
                            | "read"
                    )
                });
            if !matches!(previous.as_str(), "and" | "then" | "please")
                && !direct_question
                && !comma_after_directive
            {
                continue;
            }
        }
        let cargo = words[index + 1].trim_start_matches('`');
        let subcommand = words[index + 2].trim_end_matches([',', '.', ';', ':', '?', '`']);
        if cargo == "cargo" && matches!(subcommand, "test" | "check" | "build") {
            let no_run = subcommand == "test"
                && words[index + 3..]
                    .iter()
                    .take_while(|word| !matches!(**word, "and" | "then" | "&&" | "--"))
                    .any(|word| word.trim_matches(['`', '.', ',', ';', '?']) == "--no-run");
            checks.insert(if no_run { "test--no-run" } else { subcommand }.to_string());
        }
    }
    checks
}

/// Recognize a pair of checks governed by the same explicit `run` directive.
pub(super) fn coordinated_requested_checks(
    prompt: &str,
) -> (HashSet<(String, String)>, HashSet<String>) {
    let Some(words) = direct_check_request_words(prompt) else {
        return (HashSet::new(), HashSet::new());
    };
    let explicit_cargo = requested_cargo_checks(prompt);
    let explicit_scripts = requested_shell_checks(prompt);
    let mut scripts = HashSet::new();
    let mut cargo = HashSet::new();
    for index in 0..words.len().saturating_sub(2) {
        if !words[index].eq_ignore_ascii_case("run") {
            continue;
        }
        let first = words[index + 1].trim_matches('`');
        let second = words[index + 2].trim_end_matches([',', '.', ';', ':', '?', '`']);
        if first == "cargo"
            && (explicit_cargo.contains(second)
                || (second == "test" && explicit_cargo.contains("test--no-run")))
        {
            let mut connector = index + 3;
            while words
                .get(connector)
                .is_some_and(|word| word.trim_matches('`').starts_with('-'))
            {
                connector += 1;
            }
            if words
                .get(connector)
                .is_some_and(|word| matches!(*word, "and" | "&&"))
                && let (Some(shell), Some(script)) =
                    (words.get(connector + 1), words.get(connector + 2))
                && !words
                    .get(connector + 3)
                    .is_some_and(|word| word.starts_with('-'))
                && !has_optional_qualifier(&words[connector + 3..])
                && let Some(check) = direct_shell_check(&format!(
                    "{} {}",
                    shell.trim_matches('`'),
                    script.trim_end_matches([',', '.', ';', ':', '?', '`'])
                ))
            {
                scripts.insert(check);
            }
        } else if let Some(check) = direct_shell_check(&format!("{first} {second}"))
            && explicit_scripts.contains(&check)
            && words
                .get(index + 3)
                .is_some_and(|word| matches!(*word, "and" | "&&"))
            && words
                .get(index + 4)
                .is_some_and(|word| word.trim_matches('`') == "cargo")
            && let Some(subcommand) = words.get(index + 5)
            && !has_optional_qualifier(&words[index + 6..])
        {
            let subcommand = subcommand.trim_end_matches([',', '.', ';', ':', '?', '`']);
            if matches!(subcommand, "test" | "check" | "build") {
                let no_run = subcommand == "test"
                    && words[index + 6..]
                        .iter()
                        .take_while(|word| !matches!(**word, "and" | "then" | "&&" | "--"))
                        .any(|word| word.trim_matches(['`', '.', ',', ';', '?']) == "--no-run");
                cargo.insert(if no_run { "test--no-run" } else { subcommand }.to_string());
            }
        }
    }
    (scripts, cargo)
}

fn has_optional_qualifier(words: &[&str]) -> bool {
    words.iter().take(3).any(|word| {
        word.trim_matches(|character: char| !character.is_ascii_alphabetic())
            .eq_ignore_ascii_case("optional")
    })
}

#[derive(Debug)]
struct VerificationShell {
    segments: Vec<crate::tool::VerificationShellSegment>,
    output_end: Option<String>,
    follow_up: FollowUp,
}

/// What else shares the command's exit status with the checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowUp {
    None,
    /// Something joined by `&&`. Overall success still proves that the checks
    /// passed, but a failure alone does not say whose it was.
    OtherCommand,
}

impl VerificationShell {
    fn primary_check(&self) -> Option<usize> {
        self.segments
            .iter()
            .rposition(|segment| {
                classify_verification_check(&segment.arguments)
                    .is_some_and(|(kind, _)| kind == VerificationKind::Test)
            })
            .or_else(|| {
                self.segments
                    .iter()
                    .rposition(|segment| verification_check_format(&segment.arguments).is_some())
            })
    }

    /// Whether the command could not have succeeded without this part, given
    /// that a pipeline fails with any of its commands.
    fn decides_the_status(&self, index: usize) -> bool {
        self.segments[index..]
            .iter()
            .zip(self.segments[index + 1..].iter().map(Some).chain([None]))
            .find(|(_, next)| !next.is_some_and(|next| next.piped_input))
            .is_some_and(|(last, _)| !last.status_masked)
    }

    fn can_observe_at(&self, index: usize) -> bool {
        let segment = &self.segments[index];
        !segment.status_masked
            || self.primary_check() == Some(index)
                && verification_check_format(&segment.arguments)
                    .is_some_and(VerificationOutput::can_confirm_masked_status)
    }
}

/// Programs that cannot end the shell or change what a later word means.
const INSPECTION: &[&str] = &[
    "cat", "diff", "echo", "egrep", "file", "find", "git", "grep", "head", "ls", "pwd", "rg",
    "sort", "stat", "tail", "tree", "uniq", "wc",
];

/// Drop the commands that only look around before the first check, such as
/// `grep -rn old src; echo ---; npm test`. Tells whether `&&` joins the last of
/// them to the check.
///
/// Nothing is dropped unless the check ends the command: only then does the
/// exit status say that it ran and passed.
fn drop_leading_inspection(segments: &mut Vec<crate::tool::VerificationShellSegment>) -> FollowUp {
    let Some(first) = segments
        .iter()
        .position(|segment| verification_check_format(&segment.arguments).is_some())
    else {
        return FollowUp::None;
    };
    let (leading, rest) = segments.split_at(first);
    let inspects = leading.iter().all(|segment| {
        segment
            .arguments
            .first()
            .is_some_and(|program| INSPECTION.contains(&program.as_str()))
    });
    let ends_the_command = rest.iter().enumerate().all(|(index, segment)| {
        !segment.status_masked || rest.get(index + 1).is_some_and(|next| next.piped_input)
    });
    let Some(last) = leading.last() else {
        return FollowUp::None;
    };
    if !inspects || !ends_the_command || rest[0].piped_input {
        return FollowUp::None;
    }
    let joined = if last.status_masked {
        FollowUp::None
    } else {
        FollowUp::OtherCommand
    };
    segments.drain(..first);
    joined
}

/// An exact configured check followed only by a diff review. The shell's
/// zero exit status proves the check passed. Never infer that from the diff
/// text, which could itself contain a copy of a test summary.
pub(super) fn configured_check_before_diff<'a>(
    command: &'a str,
    config: &crate::config::VerificationConfig,
) -> Option<&'a str> {
    let (check, review) = command.split_once("&&")?;
    let check = check.trim_matches([' ', '\t']);
    if !matches!(
        review.trim_matches([' ', '\t']),
        "git diff" | "git diff --check" | "git diff --check && git diff"
    ) || !check
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" \t_./-".contains(&b))
    {
        return None;
    }
    if !config.contains_command(check) {
        return None;
    }
    // A configured compound command is a separate check in its own right.
    let full = command_key(command);
    if config
        .test
        .iter()
        .chain(&config.build)
        .flatten()
        .any(|entry| command_key(entry) == full)
    {
        return None;
    }
    // Inspect the actual program before any wrapper or assignment stripping.
    // In particular, a shell keyword like coproc can report success early.
    let script = crate::tool::shell_script(check)?;
    let [only] = script.commands.as_slice() else {
        return None;
    };
    let words = &only.words;
    let [program, path, ..] = words.as_slice() else {
        return None;
    };
    let direct_script = words.len() == 2
        && matches!(
            program.as_str(),
            "node" | "sh" | "bash" | "python" | "python3"
        )
        && !path.starts_with('-');
    (direct_script || verification_check_format(words) == Some(VerificationOutput::ExitStatus))
        .then_some(check)
}

/// A check that ends a command which may have edited files first, such as a
/// rewriting script followed by the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CheckAfterEdits {
    /// The check alone. It can be run again without repeating the edits.
    pub(super) command: String,
    failure: FailureOwner,
}

/// Whose failure a non-zero exit status can report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureOwner {
    Check,
    /// An earlier command can also have ended the script.
    Unclear,
}

impl CheckAfterEdits {
    /// Find the check in `command`. `None` unless the exit status can only be
    /// zero when the check ran and passed, and nothing follows it that could
    /// change what it saw.
    pub(super) fn find(command: &str) -> Option<Self> {
        let script = crate::tool::shell_script(command)?;
        let statement = script
            .commands
            .iter()
            .rposition(|command| command.link == ScriptLink::Statement)?;
        let first = statement
            + script.commands[statement..].iter().position(|command| {
                // Settings such as `CI=1` may come before the program.
                let program = command.words.iter().position(|word| !word.contains('='));
                program.is_some_and(|program| {
                    verification_check_format(&command.words[program..]).is_some()
                })
            })?;
        let leading = &script.commands[..first];
        let (check, link) = (&script.commands[first], script.commands[first].link);
        if leading.is_empty()
            || !matches!(link, ScriptLink::Statement | ScriptLink::And)
            || !leading.iter().all(leaves_the_shell_alone)
        {
            return None;
        }
        // `${name:?}` ends the shell when the variable is missing.
        let before = &script.text[..check.offset];
        if before.contains("${") && before.contains('?') {
            return None;
        }
        let command = script.text[check.offset..].trim().to_string();
        let shell = verification_segments(&command)?;
        if shell.follow_up != FollowUp::None || shell.output_end.is_some() {
            return None;
        }
        let stops_early = leading
            .iter()
            .any(|command| command.words.first().is_some_and(|word| word == "set"));
        let failure = if link == ScriptLink::And || stops_early {
            FailureOwner::Unclear
        } else {
            FailureOwner::Check
        };
        Some(Self { command, failure })
    }

    pub(super) fn outcome(
        &self,
        result: &ToolOutput,
        status: ToolExecutionStatus,
    ) -> (VerificationCheckStatus, Option<i32>) {
        let (check, exit_code) = verification_check_outcome(&self.command, result, status);
        if check == VerificationCheckStatus::Failed
            && self.failure == FailureOwner::Unclear
            && let ToolOutput::Command { stdout, stderr, .. } = result
            && !check_reports_failure(&self.command, stdout, stderr)
        {
            return (VerificationCheckStatus::Pending, exit_code);
        }
        (check, exit_code)
    }
}

/// Whether the shell goes on in the same way after this command: it neither
/// ends it, nor moves it to another folder, nor redefines a later word.
///
/// Programs qualify because they run outside the shell. The list keeps out
/// shell keywords, builtins, assignments and functions, whatever they do.
fn leaves_the_shell_alone(command: &crate::tool::ScriptCommand) -> bool {
    const EDITORS: &[&str] = &[
        "awk", "black", "cargo", "chmod", "cp", "gofmt", "mkdir", "mv", "node", "patch", "perl",
        "prettier", "printf", "python", "python3", "rm", "ruby", "ruff", "rustfmt", "sed", "tee",
        "touch", "true",
    ];
    let Some((program, options)) = command.words.split_first() else {
        return false;
    };
    if program == "set" {
        return !options.is_empty()
            && options.iter().all(|option| {
                option == "pipefail"
                    || option.strip_prefix('-').is_some_and(|flags| {
                        !flags.is_empty() && flags.chars().all(|flag| "euxo".contains(flag))
                    })
            });
    }
    // The output of an earlier check could be mistaken for the last one's.
    verification_check_format(&command.words).is_none()
        && (INSPECTION.contains(&program.as_str()) || EDITORS.contains(&program.as_str()))
}

/// A final search may ignore "no matches". Only drop its fallback when
/// separate statements print a literal boundary and run the search. Keep
/// both statements so the check still needs evidence before that boundary.
fn before_search_mask(command: &str) -> Option<&str> {
    if !command.contains("||") {
        return None;
    }
    let command = command.trim();
    let script = crate::tool::shell_script(command)?;
    let [_, filters @ .., marker, search, mask] = script.commands.as_slice() else {
        return None;
    };
    if script.text != command
        || !only_output_filters(filters)
        || marker.link != ScriptLink::Statement
        || verification_output_marker(&marker.words).is_none()
        || search.link != ScriptLink::Statement
        || !matches!(search.words.first()?.as_str(), "grep" | "egrep" | "rg")
        || mask.link != ScriptLink::Or
        || mask.words != ["true"]
    {
        return None;
    }
    command.get(..mask.offset)?.strip_suffix("||")
}

fn verification_segments(command: &str) -> Option<VerificationShell> {
    let command = before_search_mask(command).unwrap_or(command);
    let mut segments = crate::tool::verification_shell_segments(command)?;
    let joined = drop_leading_inspection(&mut segments);
    let mut masked_check = false;
    let mut last_output_marker = None;
    for (index, segment) in segments.iter().enumerate() {
        let arguments = &segment.arguments;
        let check = verification_check_format(arguments).is_some();
        let marker = if segment.piped_input {
            None
        } else {
            verification_output_marker(arguments)
        };
        let harmless = if segment.piped_input {
            verification_output_filter(arguments)
        } else {
            arguments.as_slice() == ["true"]
                || marker.is_some()
                || !masked_check && arguments.first().is_some_and(|word| word == "echo")
        };
        if !check && !harmless {
            // A literal separator allows a diagnostic after the check. Its
            // output cannot contribute evidence for the preceding test.
            if let Some(output_end) = last_output_marker {
                segments.truncate(index);
                return Some(VerificationShell {
                    segments,
                    output_end: Some(output_end),
                    follow_up: joined,
                });
            }
            let is_check = |segment: &crate::tool::VerificationShellSegment| {
                verification_check_format(&segment.arguments).is_some()
            };
            if masked_check
                || segment.piped_input
                || !segments[..index].iter().any(is_check)
                || segments[index..].iter().any(is_check)
            {
                return None;
            }
            segments.truncate(index);
            return Some(VerificationShell {
                segments,
                output_end: None,
                follow_up: FollowUp::OtherCommand,
            });
        }
        last_output_marker = marker.filter(|_| masked_check).map(str::to_string);
        masked_check |= check && segment.status_masked;
    }
    Some(VerificationShell {
        segments,
        output_end: None,
        follow_up: joined,
    })
}

fn verification_output_marker(arguments: &[String]) -> Option<&str> {
    let [echo, line] = arguments else {
        return None;
    };
    let (bar, label) = line.split_once(' ').unwrap_or((line, ""));
    (echo == "echo"
        && bar.len() >= 3
        && bar.bytes().all(|byte| matches!(byte, b'-' | b'=' | b'_'))
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" :-_".contains(&byte)))
    .then_some(line)
}

fn only_output_filters(commands: &[crate::tool::ScriptCommand]) -> bool {
    commands.iter().all(|command| {
        command.link == ScriptLink::Pipe && verification_output_filter(&command.words)
    })
}

fn verification_output_filter(arguments: &[String]) -> bool {
    let [program, options @ ..] = arguments else {
        return false;
    };
    match program.as_str() {
        "cat" | "tee" => options.is_empty(),
        "head" | "tail" => match options {
            [] => true,
            [count] => count.strip_prefix('-').is_some_and(decimal_count),
            [flag, count] => flag == "-n" && decimal_count(count),
            _ => false,
        },
        "grep" | "rg" => match options {
            [pattern] => !pattern.starts_with('-'),
            [flag, _] => matches!(flag.as_str(), "-E" | "-F" | "-e"),
            [flag, marker, _] => matches!(flag.as_str(), "-E" | "-F") && marker == "--",
            _ => false,
        },
        _ => false,
    }
}

fn decimal_count(count: &str) -> bool {
    !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit())
}

pub(in crate::agent) fn command_has_cargo_check(command: &str, expected: &str) -> bool {
    verification_segments(command).is_some_and(|shell| {
        shell.segments.iter().enumerate().any(|(index, segment)| {
            if !shell.can_observe_at(index) {
                return false;
            }
            let arguments = &segment.arguments;
            if expected == "test--no-run" {
                cargo_test_no_run_segment(arguments)
            } else {
                arguments.first().is_some_and(|word| word == "cargo")
                    && arguments.get(1).is_some_and(|word| word == expected)
                    && classify_verification_check(arguments).is_some()
            }
        })
    })
}

/// Whether a pass of `passed` is also one of `required`, on the same files and
/// in the same folder.
///
/// Models rarely write a check the way the project does. This recognizes one
/// that is a part of a longer command, and a `cargo test` that differs only in
/// notation. Anything that may select other tests or another build is another
/// check.
pub(super) fn is_pass_of(passed: &str, required: &str, workspace: DefaultMembers) -> bool {
    if command_key(passed) == command_key(required) {
        return true;
    }
    if let Some(test) = TestAlternative::parse(passed) {
        return test.attributable() && command_key(test.primary) == command_key(required);
    }
    // Parsing drops assignments, and `RUSTFLAGS=…` makes another build.
    if passed.contains('=') || required.contains('=') {
        return false;
    }
    let Some(required) = crate::tool::verification_shell_segments(required) else {
        return false;
    };
    let [required] = required.as_slice() else {
        return false;
    };
    let required_tests = CargoTests::read(&required.arguments, workspace);
    verification_segments(passed).is_some_and(|shell| {
        shell.output_end.is_none()
            && shell.follow_up == FollowUp::None
            && shell.segments.iter().enumerate().any(|(index, segment)| {
                shell.decides_the_status(index)
                    && (segment.arguments == required.arguments
                        || required_tests.is_some()
                            && CargoTests::read(&segment.arguments, workspace) == required_tests)
            })
    })
}

/// Whether `command` runs `required` and no other check, so that a failure is
/// one of `required` as well.
pub(super) fn is_run_of(command: &str, required: &str, workspace: DefaultMembers) -> bool {
    if command_key(command) == command_key(required) {
        return true;
    }
    let checks = verification_segments(command).map_or(0, |shell| {
        shell
            .segments
            .iter()
            .filter(|segment| verification_check_format(&segment.arguments).is_some())
            .count()
    });
    checks == 1 && is_pass_of(command, required, workspace)
}

/// Which packages of a workspace `cargo test` runs when it names none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DefaultMembers {
    /// All of them, so that `--workspace` changes nothing.
    All,
    /// Some, or this is not known.
    Some,
}

impl DefaultMembers {
    pub(super) fn of(root: &Path) -> Self {
        let manifest = std::fs::read_to_string(root.join("Cargo.toml"))
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok());
        let all = manifest.is_some_and(|manifest| {
            !manifest.contains_key("package")
                && manifest
                    .get("workspace")
                    .and_then(toml::Value::as_table)
                    .is_some_and(|workspace| !workspace.contains_key("default-members"))
        });
        if all { Self::All } else { Self::Some }
    }
}

/// What a `cargo test` runs, whatever the order of its flags and whatever it
/// prints.
#[derive(Debug, PartialEq, Eq)]
struct CargoTests<'a> {
    whole_workspace: bool,
    packages: BTreeSet<&'a str>,
    flags: BTreeSet<&'a str>,
}

impl<'a> CargoTests<'a> {
    /// `None` for another program, and for arguments that are not known here.
    fn read(arguments: &'a [String], workspace: DefaultMembers) -> Option<Self> {
        const SELECTING: &[&str] = &[
            "--all-features",
            "--all-targets",
            "--frozen",
            "--locked",
            "--no-default-features",
            "--offline",
            "--release",
        ];
        const PRINTING: &[&str] = &["--no-fail-fast", "--quiet", "--verbose", "-q", "-v"];
        let mut words = arguments.iter().map(String::as_str);
        if (words.next(), words.next()) != (Some("cargo"), Some("test")) {
            return None;
        }
        let mut tests = Self {
            whole_workspace: false,
            packages: BTreeSet::new(),
            flags: BTreeSet::new(),
        };
        while let Some(word) = words.next() {
            match word {
                "--workspace" | "--all" => tests.whole_workspace = true,
                "-p" | "--package" => {
                    tests.packages.insert(words.next()?);
                }
                flag if SELECTING.contains(&flag) => {
                    tests.flags.insert(flag);
                }
                flag if PRINTING.contains(&flag) => {}
                _ => return None,
            }
        }
        // `--workspace` wins over the packages that are named next to it.
        if tests.whole_workspace && !tests.packages.is_empty() {
            return None;
        }
        if workspace == DefaultMembers::All && tests.packages.is_empty() {
            tests.whole_workspace = true;
        }
        Some(tests)
    }
}

fn cargo_test_no_run_segment(segment: &[String]) -> bool {
    segment.first().is_some_and(|word| word == "cargo")
        && segment.get(1).is_some_and(|word| word == "test")
        && segment
            .iter()
            .skip(2)
            .take_while(|word| word.as_str() != "--")
            .any(|word| word == "--no-run")
        && !segment.iter().skip(2).any(|word| {
            matches!(
                word.as_str(),
                "--help" | "-h" | "--version" | "-V" | "--list"
            )
        })
}

pub(in crate::agent) fn command_has_shell_check(
    command: &str,
    expected: &(String, String),
) -> bool {
    verification_segments(command).is_some_and(|shell| {
        shell.segments.iter().enumerate().any(|(index, segment)| {
            shell.can_observe_at(index)
                && direct_shell_check(&segment.arguments.join(" ")).as_ref() == Some(expected)
        })
    })
}

/// Restrict inferred checks to one direct shell invocation, with no arguments
/// or shell operators. The actual result and workspace binding are still required.
pub(in crate::agent) fn direct_shell_check(command: &str) -> Option<(String, String)> {
    let words = command.split_whitespace().collect::<Vec<_>>();
    let [shell, script] = words.as_slice() else {
        return None;
    };
    if !matches!(*shell, "sh" | "bash") {
        return None;
    }
    let script = script.strip_prefix("./").unwrap_or(script);
    let path = Path::new(script);
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        || !script
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
    {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !name.ends_with(".sh")
        || !(name == "check.sh"
            || name == "test.sh"
            || name.starts_with("check_")
            || name.starts_with("check-")
            || name.starts_with("test_")
            || name.starts_with("test-"))
    {
        return None;
    }
    Some((shell.to_string(), script.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerificationOutput {
    /// Runner help, version or discovery output cannot prove a configured test.
    Informational,
    ExitStatus,
    CargoBuild,
    CargoTest,
    GoTest,
    Unittest,
    Pytest,
    NodeTest,
    PackageTest,
}

impl VerificationOutput {
    fn can_confirm_masked_status(self) -> bool {
        matches!(
            self,
            Self::CargoBuild | Self::CargoTest | Self::Unittest | Self::Pytest
        )
    }

    fn needs_summary(self) -> bool {
        matches!(self, Self::Unittest | Self::Pytest | Self::NodeTest)
    }
}

/// Observe only a named test file. Project scripts and whole-suite commands
/// keep their configured meaning. Never infer a pass from a compound script.
enum FileTest {
    Minitest,
    Prove(String),
    Masked,
}

fn file_test(command: &str) -> Option<FileTest> {
    // Keep a quoted executable path intact. Only a literal first word can
    // name the runner, and the shell parser must agree on that word below.
    let command = command.trim_start();
    let binary = match command.chars().next()? {
        quote @ ('\'' | '"') => {
            let (path, rest) = command[1..].split_once(quote)?;
            if !rest.starts_with(char::is_whitespace) || path.contains(['$', '`', '\r', '\n']) {
                return None;
            }
            path
        }
        _ => command.split_ascii_whitespace().next()?,
    };
    let name = executable_name(binary);
    let runner = name.as_ref();
    if !matches!(runner, "ruby" | "prove") {
        return None;
    }
    let script = crate::tool::shell_script(command)?;
    let (first, rest) = script.commands.split_first()?;
    let mut args = first.words.iter().map(String::as_str);
    if args.next()? != binary {
        return None;
    }
    let file = match (runner, args.next()?) {
        ("ruby", "-Ilib" | "-Itest") | ("prove", "-l") => args.next()?,
        (_, file) => file,
    };
    if args.next().is_some()
        || file.starts_with('-')
        || !file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
        || !Path::new(file.strip_prefix("./").unwrap_or(file))
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let name = file.rsplit('/').next()?;
    let test = match runner {
        "ruby"
            if name.ends_with("_test.rb") || name.starts_with("test_") && name.ends_with(".rb") =>
        {
            FileTest::Minitest
        }
        "prove" if name.ends_with(".t") => FileTest::Prove(file.to_owned()),
        _ => return None,
    };
    if rest.is_empty() {
        return Some(test);
    }
    // A configured && chain defines its own check. Other links can mask
    // the file's status even when a plausible summary survives.
    rest.iter()
        .any(|next| next.link != ScriptLink::And)
        .then_some(FileTest::Masked)
}

// Minitest prints the timing line just before successful counts. Failure
// details may intervene, so read failures independently of that line.
fn minitest_summary(stdout: &str, stderr: &str) -> VerificationCheckStatus {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let mut result = None;
    for stream in [stdout, stderr] {
        let mut timed = false;
        for line in stream
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            if line.ends_with(" skips") {
                let mut fields = line.split(", ");
                let mut count =
                    |label: &str| fields.next()?.strip_suffix(label)?.parse::<u64>().ok();
                let counts = (
                    count(" runs"),
                    count(" assertions"),
                    count(" failures"),
                    count(" errors"),
                    count(" skips"),
                );
                let passed = match counts {
                    (_, _, Some(n), _, _) | (_, _, _, Some(n), _) if n > 0 => return Failed,
                    (Some(runs), Some(assertions), Some(0), Some(0), Some(skips)) => {
                        timed && runs > skips && assertions > 0 && fields.next().is_none()
                    }
                    _ => false,
                };
                result = Some(if passed && result.is_none() {
                    Passed
                } else {
                    Pending
                });
            }
            timed = line.starts_with("Finished in ")
                && line.contains(" runs/s, ")
                && line.ends_with(" assertions/s.");
        }
    }
    result.unwrap_or(Pending)
}

// A headline alone says nothing about which test ran or whether it had cases.
fn prove_summary(file: &str, stdout: &str, stderr: &str) -> VerificationCheckStatus {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let mut result = None;
    for stream in [stdout, stderr] {
        let mut lines = stream
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty());
        if lines.clone().any(|line| line == "Result: FAIL") {
            return Failed;
        }
        if !lines
            .clone()
            .any(|line| line.starts_with("Result: ") || line.starts_with("Files="))
        {
            continue;
        }
        let passed = lines.next().and_then(|line| line.strip_prefix(file)) == Some(" .. ok")
            && lines.next() == Some("All tests successful.")
            && lines
                .next()
                .and_then(|line| line.strip_prefix("Files=1, Tests="))
                .and_then(|rest| rest.split_once(','))
                .and_then(|(count, _)| count.parse::<u64>().ok())
                .is_some_and(|count| count > 0)
            && lines.next() == Some("Result: PASS")
            && lines.next().is_none();
        result = Some(if passed && result.is_none() {
            Passed
        } else {
            Pending
        });
    }
    result.unwrap_or(Pending)
}

/// A shell alternative has one exit code for two possible executions. Keep the
/// full command for workspace identity and permissions. Only its first test
/// can supply positive evidence.
struct TestAlternative<'a> {
    primary: &'a str,
    arguments: Vec<String>,
    format: VerificationOutput,
    fallback: Option<VerificationOutput>,
    discarded: bool,
    separate: bool,
}

impl<'a> TestAlternative<'a> {
    fn parse(command: &'a str) -> Option<Self> {
        fn test(command: &str) -> Option<(Vec<String>, VerificationOutput)> {
            let segments = crate::tool::verification_shell_segments(command)?;
            let [segment]: [crate::tool::VerificationShellSegment; 1] = segments.try_into().ok()?;
            let (VerificationKind::Test, format) = classify_verification_check(&segment.arguments)?
            else {
                return None;
            };
            Some((segment.arguments, format))
        }

        if !command.contains("||") {
            return None;
        }
        let command = command.trim();
        let script = crate::tool::shell_script(command)?;
        let [_, second] = script.commands.as_slice() else {
            return None;
        };
        if second.link != ScriptLink::Or || script.text != command || command.contains('#') {
            return None;
        }
        // Split at the parsed operator. A quoted argument can itself contain ||.
        let (left, right) = command.split_at_checked(second.offset)?;
        let left = left.strip_suffix("||")?.trim_end();
        let right = right.trim_start();
        let silenced = left.strip_suffix(" >/dev/null 2>&1");
        let (arguments, format) = test(silenced.unwrap_or(left))?;
        let fallback = match right {
            "true" | ":" | "exit 0" => None,
            _ => Some(test(right)?.1),
        };
        let primary = silenced
            .or_else(|| left.strip_suffix(" 2>&1"))
            .unwrap_or(left)
            .trim_end();
        Some(Self {
            primary,
            arguments,
            format,
            fallback,
            discarded: silenced.is_some(),
            separate: left.ends_with(" 2>&1") && !right.ends_with("2>&1"),
        })
    }

    // A shell success alone cannot establish that the left side passed.
    // Neither a mask nor an indistinguishable test can stand in for it.
    fn attributable(&self) -> bool {
        !self.discarded
            && self.format.can_confirm_masked_status()
            && self.fallback.is_some_and(|other| {
                if self.format == other {
                    self.format == VerificationOutput::Unittest && self.separate
                } else {
                    other.can_confirm_masked_status()
                }
            })
    }

    fn result(&self, stdout: &str, stderr: &str) -> VerificationCheckStatus {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        if self.discarded {
            return Pending;
        }
        let summary = verification_output_summary(self.format, &self.arguments, stdout, stderr);
        if summary == Some(Failed) {
            return Failed;
        }
        if summary != Some(Passed) || !self.attributable() {
            return Pending;
        }
        // unittest writes reports to stderr. Only the first invocation
        // redirected that stream to stdout. Never accept a second report.
        match self.fallback {
            Some(other) if other == self.format && stderr.is_empty() => Passed,
            Some(other)
                if other != self.format
                    && verification_output_summary(other, &[], stdout, stderr).is_none() =>
            {
                Passed
            }
            _ => Pending,
        }
    }
}

/// A discarded or masked command still deserves an explanation when it ran.
/// Never use the mask itself to identify an effective test command.
pub(super) fn masked_test_attempt(command: &str) -> bool {
    TestAlternative::parse(command).is_some_and(|test| test.fallback.is_none())
}

impl VerificationCheckRecord {
    /// Only the first command ran unconditionally. The complete invocation
    /// stays on the record for freshness checks and links to the tool output.
    pub(crate) fn primary_test(&self) -> Option<&str> {
        TestAlternative::parse(&self.command)
            // Even when a mask prevents positive credit, this attempt must
            // supersede an earlier pass of the same check in Finish.
            .filter(|test| self.status != VerificationCheckStatus::Passed || test.attributable())
            .map(|test| test.primary)
    }
}

impl VerificationRunRecord {
    /// Explain an attempted test whose successful shell exit might belong to
    /// another command. Skipped and denied attempts keep their own reasons.
    pub(crate) fn unconfirmed_fallback(&self) -> Option<String> {
        if self.status != VerificationRunStatus::Incomplete || self.terminal_reason_kind.is_some() {
            return None;
        }
        let check = self.checks.iter().find(|check| {
            check.status == VerificationCheckStatus::Pending && check.exit_code == Some(0)
        })?;
        let command = crate::util::ansi::strip_terminal_controls(
            TestAlternative::parse(&check.command)?.primary,
        );
        let command = crate::verification::one_line(&crate::redact::redact(&command));
        let mut label: String = command.chars().take(100).collect();
        if label.len() < command.len() {
            label.push('…');
        }
        Some(format!(
            "Unconfirmed · {label} · the fallback can hide the test result."
        ))
    }
}

const MAKE_TEST: &str = "make test";

pub(super) fn observed_verification_kind(command: &str) -> Option<VerificationKind> {
    if TestAlternative::parse(command).is_some_and(|test| test.fallback.is_some()) {
        return Some(VerificationKind::Test);
    }
    // Match before shell normalization. Even an assignment such as
    // MAKEFLAGS=-n could turn the same goal into a dry run.
    if command == MAKE_TEST
        || matches!(
            file_test(command),
            Some(FileTest::Minitest | FileTest::Prove(_))
        )
    {
        return Some(VerificationKind::Test);
    }
    let mut result = None;
    for segment in verification_segments(command)?.segments {
        if let Some((kind, _)) = classify_verification_check(&segment.arguments) {
            if kind == VerificationKind::Test {
                return Some(kind);
            }
            result = Some(kind);
        }
    }
    result
}

fn classify_verification_check(
    arguments: &[String],
) -> Option<(VerificationKind, VerificationOutput)> {
    runner_invocation(arguments).filter(|(_, output)| *output != VerificationOutput::Informational)
}

// Keep informational invocations identifiable for configured checks, even
// though they must never register as tests the agent decided to run.
fn runner_invocation(arguments: &[String]) -> Option<(VerificationKind, VerificationOutput)> {
    use VerificationKind::{Build, Test};
    use VerificationOutput::{
        CargoBuild, CargoTest, ExitStatus, GoTest, NodeTest, PackageTest, Pytest,
    };

    let (binary, arguments) = arguments.split_first()?;
    let name = executable_name(binary);
    // Compare the original filename so a double extension such as
    // npm.cmd.exe never counts as a package manager shim.
    let program = match shell_name(binary) {
        shim if shim.eq_ignore_ascii_case("npm.cmd") => "npm",
        shim if shim.eq_ignore_ascii_case("pnpm.cmd") => "pnpm",
        shim if shim.eq_ignore_ascii_case("yarn.cmd") => "yarn",
        shim if shim.eq_ignore_ascii_case("bun.cmd") => "bun",
        _ => name.as_ref(),
    };
    let args = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    let informational = args.iter().position(|arg| {
        // Go listings emit a normal package result. Keep the runner
        // identifiable so even a configured --list command stays unverified.
        if *arg == "--list" && program == "go" && args.first() == Some(&"test") {
            return false;
        }
        matches!(
            *arg,
            "--help" | "-h" | "--version" | "-V" | "--list" | "--collect-only" | "--collectonly"
        )
    });
    if informational.is_none() && args.contains(&"--no-run") {
        return None;
    }
    // The Windows Python launcher accepts an optional -3 or -3.N before
    // interpreter flags. Never scan past a script name for a later -m.
    let args = match (program, args.as_slice()) {
        ("py", [version, rest @ ..])
            if *version == "-3" || version.strip_prefix("-3.").is_some_and(decimal_count) =>
        {
            rest
        }
        (_, args) => args,
    };
    let (kind, output) = match (program, args) {
        ("cargo", ["test", ..]) => (Test, CargoTest),
        ("go", ["test", ..]) => (Test, GoTest),
        ("pytest" | "py.test", _) => (Test, Pytest),
        ("cargo", ["nextest", "run", ..] | ["bench", ..])
        | ("deno", ["test", ..])
        | ("python" | "python3", ["-m", "doctest", ..]) => (Test, ExitStatus),
        ("npm" | "pnpm" | "yarn" | "bun", ["test", ..] | ["run", "test", ..]) => {
            (Test, PackageTest)
        }
        ("node", ["--test", ..]) => (Test, NodeTest),
        ("node", [script, ..]) if is_direct_node_test(script) => (Test, PackageTest),
        ("cargo", ["build" | "check" | "clippy" | "doc", ..]) => (Build, CargoBuild),
        ("go", ["build" | "vet", ..])
        | ("npm" | "pnpm" | "yarn" | "bun", ["run", "build" | "lint", ..])
        | ("deno", ["check" | "lint", ..])
        | ("python" | "python3", ["-m", "build" | "compileall", ..]) => (Build, ExitStatus),
        ("cargo", ["fmt", args @ ..]) if args.contains(&"--check") => (Build, ExitStatus),
        ("python" | "python3" | "py", _) => (Test, python_test_output(args)?),
        _ => return None,
    };
    if let Some(flag) = informational {
        // A project script owns its arguments, including forwarded flags.
        if kind != Test
            || output == PackageTest
                && (program == "node" || arguments[..flag].iter().any(|arg| arg == "--"))
        {
            return None;
        }
        return Some((kind, VerificationOutput::Informational));
    }
    Some((kind, output))
}

// Only consume interpreter options. A script, -c or -- can own its
// own -m argument, and -X and -W each consume a value.
fn python_test_output(mut args: &[&str]) -> Option<VerificationOutput> {
    loop {
        args = match args {
            ["-m", "unittest", ..] => return Some(VerificationOutput::Unittest),
            ["-m", "pytest", ..] => return Some(VerificationOutput::Pytest),
            ["-X" | "-W", _, rest @ ..] => rest,
            [flag, rest @ ..] if flag.starts_with("-X") || flag.starts_with("-W") => rest,
            [flag, rest @ ..]
                if flag.strip_prefix('-').is_some_and(|options| {
                    !options.is_empty() && options.chars().all(|c| "BEIOPsSu".contains(c))
                }) =>
            {
                rest
            }
            _ => return None,
        };
    }
}

// Direct scripts count only when their file name explicitly identifies a test.
// This observes an executed check; it neither authorizes execution nor proves a pass.
fn is_direct_node_test(script: &str) -> bool {
    let name = script.rsplit('/').next().unwrap_or(script);
    ["js", "mjs", "cjs"].iter().any(|extension| {
        name == format!("test.{extension}")
            || name.ends_with(&format!(".test.{extension}"))
            || name.ends_with(&format!(".spec.{extension}"))
    })
}

pub(super) fn shared_verification_job_key(result: &ToolOutput) -> Option<String> {
    let ToolOutput::Command { rendered, .. } = result else {
        return None;
    };
    rendered.lines().find_map(|line| {
        let rest = line
            .trim()
            .strip_prefix(crate::verification_scheduler::SHARED_VERIFICATION_MARKER)?;
        rest.split_whitespace()
            .find_map(|field| field.strip_prefix("job="))
            .map(str::to_string)
    })
}

pub(super) fn verification_check_outcome(
    command: &str,
    result: &ToolOutput,
    status: ToolExecutionStatus,
) -> (VerificationCheckStatus, Option<i32>) {
    match result {
        ToolOutput::Command {
            exit_code,
            timed_out,
            ..
        } if *timed_out => (VerificationCheckStatus::TimedOut, *exit_code),
        ToolOutput::Command {
            stdout,
            stderr,
            exit_code,
            ..
        } if *exit_code == Some(0) && status.is_success() => {
            (observed_check_output(command, stdout, stderr), *exit_code)
        }
        ToolOutput::Command {
            stdout,
            stderr,
            exit_code,
            ..
        } => (failed_check_output(command, stdout, stderr), *exit_code),
        _ if status.is_success() && TestAlternative::parse(command).is_some() => {
            (VerificationCheckStatus::Pending, None)
        }
        _ if status.is_success() => (VerificationCheckStatus::Passed, None),
        _ => (VerificationCheckStatus::Failed, None),
    }
}

/// Who failed when the command did. Only the check's own summary can blame it
/// for a failure that a later command may have caused.
fn failed_check_output(command: &str, stdout: &str, stderr: &str) -> VerificationCheckStatus {
    use VerificationCheckStatus::{Failed, Pending};

    let Some(shell) = verification_segments(command) else {
        return Failed;
    };
    if shell.follow_up == FollowUp::None || check_reports_failure(command, stdout, stderr) {
        Failed
    } else {
        Pending
    }
}

/// Whether a check in `command` said itself that it failed.
fn check_reports_failure(command: &str, stdout: &str, stderr: &str) -> bool {
    verification_segments(command).is_some_and(|shell| {
        shell.segments.iter().any(|segment| {
            verification_check_format(&segment.arguments).is_some_and(|format| {
                verification_output_summary(format, &segment.arguments, stdout, stderr)
                    == Some(VerificationCheckStatus::Failed)
            })
        })
    })
}

pub(super) fn observed_run_status(check: VerificationCheckStatus) -> VerificationRunStatus {
    match check {
        VerificationCheckStatus::Pending => VerificationRunStatus::Incomplete,
        VerificationCheckStatus::Passed => VerificationRunStatus::Passed,
        VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut => {
            VerificationRunStatus::Failed
        }
    }
}

fn verification_check_format(arguments: &[String]) -> Option<VerificationOutput> {
    runner_invocation(arguments)
        .map(|(_, format)| format)
        .or_else(|| {
            (cargo_test_no_run_segment(arguments)
                || direct_shell_check(&arguments.join(" ")).is_some())
            .then_some(VerificationOutput::ExitStatus)
        })
}

const MAKE_FLAGS: [&str; 3] = ["MAKEFLAGS", "MFLAGS", "GNUMAKEFLAGS"];

/// The shell also sees settings from [worktree.env], which are absent from
/// the parent process even when both run in the same project.
pub(super) fn checkout_overrides_check(
    command: &str,
    sandbox: &crate::sandbox::CommandSandbox,
) -> bool {
    if command == MAKE_TEST {
        return MAKE_FLAGS
            .iter()
            .any(|key| sandbox.sets_checkout_variable(key));
    }
    sandbox.sets_checkout_variable("GOFLAGS")
        && verification_segments(command).is_some_and(|shell| {
            shell.segments.iter().any(|segment| {
                verification_check_format(&segment.arguments) == Some(VerificationOutput::GoTest)
            })
        })
}

/// A summary can establish the primary check without establishing an
/// earlier one. Never replay or report the entire inferred sequence as a
/// pass in that case. An exact configured command defines its own check.
pub(super) fn masked_prior_check(
    command: &str,
    config: &crate::config::VerificationConfig,
) -> bool {
    if !command.contains(';') || config.contains_command(command) {
        return false;
    }
    verification_segments(command).is_some_and(|shell| {
        let primary = shell.primary_check();
        shell.segments.iter().enumerate().any(|(index, segment)| {
            Some(index) != primary
                && verification_check_format(&segment.arguments).is_some()
                && !shell.decides_the_status(index)
        })
    })
}

/// A zero exit from a replay only counts when the runner confirms the check.
/// Use the command the tool actually ran and account for checkout-specific flags.
pub(crate) fn checkout_check_status(
    tool: &dyn crate::tool::Tool,
    command: &str,
    stdout: &str,
    stderr: &str,
    sandbox: &crate::sandbox::CommandSandbox,
) -> VerificationCheckStatus {
    let rewritten = tool.verification_command_rewrite(command);
    let command = rewritten.as_deref().unwrap_or(command);
    match observed_check_output(command, stdout, stderr) {
        VerificationCheckStatus::Passed if checkout_overrides_check(command, sandbox) => {
            VerificationCheckStatus::Pending
        }
        status => status,
    }
}

pub(super) fn observed_check_output(
    command: &str,
    stdout: &str,
    stderr: &str,
) -> VerificationCheckStatus {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    match file_test(command) {
        Some(FileTest::Minitest) => return minitest_summary(stdout, stderr),
        Some(FileTest::Prove(file)) => return prove_summary(&file, stdout, stderr),
        Some(FileTest::Masked) => return Pending,
        None => {}
    }

    // Make can exit zero without running a recipe, or after ignoring a
    // failure. A silent result cannot distinguish a check from a no-op.
    if command == MAKE_TEST {
        // Make reads options from its environment, including dry runs,
        // touch-only updates and ignored failures. Do not guess its mode.
        if MAKE_FLAGS
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|flags| !flags.is_empty()))
        {
            return Pending;
        }
        let skipped = stdout.lines().chain(stderr.lines()).any(|line| {
            line.contains("Nothing to be done for")
                || line.contains("is up to date.")
                || line.contains("is up-to-date.")
                || line.trim_end().ends_with("(ignored)")
        });
        if skipped || (stdout.trim().is_empty() && stderr.trim().is_empty()) {
            return Pending;
        }
        return Passed;
    }

    let Some(shell) = verification_segments(command) else {
        if let Some(test) = TestAlternative::parse(command) {
            return test.result(stdout, stderr);
        }
        // A configured command can explicitly discard a runner's failed exit.
        // Never infer success from the fallback. Keep ordinary project scripts
        // and genuine alternative commands on their own exit-status contract.
        if command.contains("||")
            && let Some(script) = crate::tool::shell_script(command)
            && let Some((check, rest)) = script.commands.split_first()
            && let Some(format) = verification_check_format(&check.words)
            && let Some(mask) = rest.iter().position(|fallback| {
                fallback.link == ScriptLink::Or
                    && (fallback.words == ["true"]
                        || fallback.words == [":"]
                        || fallback.words == ["exit", "0"])
            })
        {
            // With other commands the output cannot be attributed to the
            // runner. A configured check still needs evidence of success.
            if mask + 1 != rest.len() || !only_output_filters(&rest[..mask]) {
                return Pending;
            }
            return match verification_output_summary(format, &check.words, stdout, stderr) {
                Some(Failed) => Failed,
                _ => Pending,
            };
        }
        return Passed;
    };
    let (stdout, stderr) = if let Some(marker) = &shell.output_end {
        let boundary = format!("\n{marker}\n");
        // A second copy could put an apparent pass before the real verdict.
        if stdout.lines().filter(|line| *line == marker).count() != 1 {
            return Pending;
        }
        let Some((before, _)) = stdout.split_once(&boundary) else {
            return Pending;
        };
        (before, "")
    } else {
        (stdout, stderr)
    };
    let primary_index = shell.primary_check();
    let mut primary_status = Passed;
    for (index, segment) in shell.segments.iter().enumerate() {
        let Some(format) = verification_check_format(&segment.arguments) else {
            continue;
        };
        // An informational prefix such as `pytest --version && pytest`
        // supplies no evidence. Judge the actual test on its own output.
        if format == VerificationOutput::Informational && primary_index != Some(index) {
            continue;
        }
        if format == VerificationOutput::GoTest && go::overridden(command) {
            primary_status = Pending;
        }
        let summary = verification_output_summary(format, &segment.arguments, stdout, stderr);
        if summary == Some(Failed) {
            return Failed;
        }
        // An explicit empty suite cannot be rescued by a later command.
        // Node output never substitutes for the runner's own exit status.
        if summary == Some(Pending) {
            primary_status = Pending;
        }
        // Cargo can use a quiet custom harness. Keep an unmasked exit
        // meaningful when there is no libtest summary to attribute.
        let cargo_summary = format == VerificationOutput::CargoTest && summary.is_some();
        if (segment.status_masked || format.needs_summary() || cargo_summary)
            && primary_index == Some(index)
        {
            // A shared summary cannot identify which of two invocations of
            // the same runner emitted it.
            let same_format = shell
                .segments
                .iter()
                .filter(|other| verification_check_format(&other.arguments) == Some(format))
                .count();
            if summary.is_none()
                || same_format > 1
                || (segment.status_masked && !format.can_confirm_masked_status())
            {
                primary_status = Pending;
            }
        }
    }
    primary_status
}

fn verification_output_summary(
    format: VerificationOutput,
    arguments: &[String],
    stdout: &str,
    stderr: &str,
) -> Option<VerificationCheckStatus> {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let summarize: fn(&str) -> Option<VerificationCheckStatus> = match format {
        VerificationOutput::Informational => return Some(Pending),
        VerificationOutput::ExitStatus => return None,
        VerificationOutput::GoTest => return Some(go::summary(arguments, stdout, stderr)),
        VerificationOutput::CargoBuild => {
            |line| (line.starts_with("Finished ") && line.contains("profile")).then_some(Passed)
        }
        VerificationOutput::CargoTest => |line| {
            line.strip_prefix("test result: ")
                .and_then(|summary| summary.split_once(". "))
                .and_then(|(status, counts)| {
                    let passed = counts.split_whitespace().next()?.parse::<u64>().ok()?;
                    match status {
                        "ok" if passed == 0 => Some(Pending),
                        "ok" => Some(Passed),
                        "FAILED" => Some(Failed),
                        _ => None,
                    }
                })
        },
        VerificationOutput::Unittest => return unittest_summary(stdout, stderr),
        VerificationOutput::NodeTest | VerificationOutput::PackageTest => {
            return node_test_summary(arguments, stdout, stderr);
        }
        VerificationOutput::Pytest => pytest_output_summary,
    };
    // Cargo emits one summary per test binary and doctest target. Empty
    // siblings do not erase a positive count. A failure still wins below.
    let preserve = if format == VerificationOutput::CargoTest {
        Passed
    } else {
        Pending
    };
    let mut result = None;
    for line in stdout.lines().chain(stderr.lines()).map(str::trim) {
        if matches!(
            format,
            VerificationOutput::CargoBuild | VerificationOutput::CargoTest
        ) && (line.starts_with("error:") || line.starts_with("error["))
        {
            return Some(Failed);
        }
        let summary = summarize(line);
        if summary == Some(Failed) {
            return summary;
        }
        if result != Some(preserve) {
            result = summary.or(result);
        }
    }
    result
}

// Pair the count with its actual result in the same stream. A second
// report (possibly from a diff) makes a positive count ambiguous.
fn unittest_summary(stdout: &str, stderr: &str) -> Option<VerificationCheckStatus> {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let mut result = None;
    for stream in [stdout, stderr] {
        let mut lines = stream
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .peekable();
        while let Some(line) = lines.next() {
            let Some(count) = line
                .strip_prefix("Ran ")
                .and_then(|rest| rest.split_once(' '))
                .filter(|(_, rest)| rest.starts_with("test in ") || rest.starts_with("tests in "))
                .and_then(|(count, _)| count.parse::<u64>().ok())
            else {
                continue;
            };
            let verdict = lines.peek().copied().unwrap_or_default();
            if verdict.starts_with("FAILED (") {
                return Some(Failed);
            }
            result = Some(
                if result.is_none() && unittest_skips(verdict).is_some_and(|skips| skips < count) {
                    Passed
                } else {
                    Pending
                },
            );
        }
    }
    result
}

fn unittest_skips(verdict: &str) -> Option<u64> {
    if verdict == "OK" {
        return Some(0);
    }
    let fields = verdict.strip_prefix("OK (")?.strip_suffix(')')?;
    let mut skipped = None;
    for field in fields.split(',') {
        let (key, value) = field.trim().split_once('=')?;
        let count = value.parse::<u64>().ok()?;
        match key {
            "skipped" if skipped.is_none() => skipped = Some(count),
            "expected failures" => {}
            _ => return None,
        }
    }
    Some(skipped.unwrap_or(0))
}

fn node_test_selector(arg: &str) -> bool {
    matches!(
        arg.split_once('=').map_or(arg, |(flag, _)| flag),
        "--test-only" | "--test-name-pattern" | "--test-skip-pattern"
    )
}

// With a selector Node can count a file as a passing test even when none
// of its tests matched. Require a named success in the same reporter output.
fn node_pass_name(line: &str) -> Option<&str> {
    if line.contains(" # TODO") || line.contains(" # SKIP") {
        return None;
    }
    let name = if let Some(spec) = line.strip_prefix("✔ ") {
        spec.rsplit_once(" (").map_or(spec, |(name, _)| name)
    } else {
        let (number, name) = line.strip_prefix("ok ")?.split_once(" - ")?;
        number.parse::<u64>().ok()?;
        name
    };
    (!name.is_empty()).then_some(name)
}

// TAP and spec use the same adjacent counters with different prefixes.
// Ordinary package scripts can use an entirely different runner, so only
// interpret a recognizable Node header, never an isolated "pass" line.
fn node_test_summary(
    arguments: &[String],
    stdout: &str,
    stderr: &str,
) -> Option<VerificationCheckStatus> {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let mut result = None;
    let mut announced = false;
    let mut filtered = arguments.iter().map(String::as_str).any(node_test_selector);
    let mut matched = false;
    let mut file_passes = 0;
    for stream in [stdout, stderr] {
        let mut lines = stream.lines().map(str::trim);
        while let Some(line) = lines.next() {
            if line == "> node --test" || line.starts_with("> node --test ") {
                announced = true;
                filtered |= line.split_whitespace().any(node_test_selector);
            }
            if filtered && let Some(name) = node_pass_name(line) {
                if matches!(
                    name.rsplit_once('.'),
                    Some((_, "js" | "cjs" | "mjs" | "ts" | "cts" | "mts"))
                ) {
                    file_passes += 1;
                } else {
                    matched = true;
                }
            }
            let Some((marker @ ("#" | "ℹ"), total)) = line.split_once(" tests ") else {
                continue;
            };
            let mut rest = lines.clone();
            let mut read = |key: &str| {
                rest.next()?
                    .strip_prefix(marker)?
                    .strip_prefix(key)?
                    .parse::<u64>()
                    .ok()
            };
            if read(" suites ").is_none() {
                continue;
            }
            let [pass, fail, cancelled, skipped, todo] =
                [" pass ", " fail ", " cancelled ", " skipped ", " todo "].map(read);
            if fail.is_some_and(|n| n > 0) || cancelled.is_some_and(|n| n > 0) {
                return Some(Failed);
            }
            let executed = total
                .parse::<u64>()
                .ok()
                .and_then(|n| n.checked_sub(skipped?))
                .and_then(|n| n.checked_sub(todo?));
            let complete = (!filtered || matched)
                && pass.is_some_and(|n| n > file_passes)
                && pass == executed
                && fail == Some(0)
                && cancelled == Some(0);
            result = Some(if complete && result.is_none() {
                Passed
            } else {
                Pending
            });
        }
    }
    result.or(announced.then_some(Pending))
}

fn pytest_output_summary(line: &str) -> Option<VerificationCheckStatus> {
    use VerificationCheckStatus::{Failed, Passed};

    let (counts, elapsed) = line.trim_matches('=').trim().rsplit_once(" in ")?;
    elapsed.strip_suffix('s')?.parse::<f64>().ok()?;
    let mut result = None;
    for field in counts.split(',').map(str::trim) {
        let (count, label) = field.split_once(' ')?;
        if count.parse::<u64>().ok()? == 0 {
            continue;
        }
        match label {
            "failed" | "error" | "errors" => return Some(Failed),
            "passed" | "xpassed" => result = Some(Passed),
            "skipped" | "xfailed" | "deselected" if result.is_none() => {
                result = Some(VerificationCheckStatus::Pending)
            }
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISCOVERY: &str = "python3 -m unittest discover -s tests -v";
    const PARSER: &str = "python3 -m unittest tests.test_parser -v";
    const THREE_PASSED: &str = "Ran 3 tests in 0.001s\n\nOK\n";

    #[test]
    fn search_after_tests_uses_only_the_report_before_the_marker() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        let command = r#"python3 -m unittest discover -s tests -v 2>&1 | tail -5; echo "--- leftover:"; grep -rn "format_money" . --exclude-dir=.git || true"#;
        assert_eq!(
            observed_verification_kind(command),
            Some(VerificationKind::Test)
        );
        let passed = "Ran 34 tests in 0.003s\n\nOK\n";
        let failed = "Ran 34 tests in 0.003s\n\nFAILED (failures=1)\n";
        for (report, search, expected) in [
            (passed, "", Passed),
            (passed, failed, Passed),
            (failed, passed, Failed),
            ("", passed, Pending),
            ("OK\n", passed, Pending),
            ("Ran 0 tests in 0.000s\nNO TESTS RAN\n", "", Pending),
            ("Ran 1 test in 0.1s\nOK\n--- leftover:\n", passed, Pending),
            ("Ran 0 tests in 0.000s\nOK\n", "", Pending),
        ] {
            let output = format!("{report}--- leftover:\n{search}");
            assert_eq!(observed_check_output(command, &output, ""), expected);
        }
        assert_eq!(observed_check_output(command, passed, ""), Pending);
    }

    #[test]
    fn search_after_tests_cannot_hide_a_runner_mask() {
        use VerificationCheckStatus::{Failed, Pending};

        let pipeline = format!("{DISCOVERY} 2>&1 | tail -5");
        for command in [
            format!("{pipeline} || true"),
            format!("{pipeline} || true; echo ---; grep -rn old . || true"),
            format!("{pipeline} && grep -rn old . || true"),
            format!("{pipeline}; grep -rn old . || true"),
            format!("{pipeline}; echo ---; {PARSER} || true"),
            format!("echo OK; {pipeline}; echo ---; grep -rn old . || true"),
            format!("{pipeline}; echo \"--- $label\"; grep -rn old . || true"),
        ] {
            assert_eq!(observed_verification_kind(&command), None, "{command}");
        }
        let masked = format!("{pipeline} || true");
        assert_eq!(observed_check_output(&masked, THREE_PASSED, ""), Pending);
        assert_eq!(
            observed_check_output(&masked, "Ran 1 test in 0.1s\nFAILED (errors=1)", ""),
            Failed
        );
    }

    #[test]
    fn search_after_tests_configured_commands_must_not_hide_the_runner() {
        use VerificationCheckStatus::Pending;

        let pipeline = format!("{DISCOVERY} 2>&1 | tail -5");
        for command in [
            format!("{pipeline} || true; echo ---; grep -rn old . || true"),
            format!("{DISCOVERY} || true; echo ---; grep -rn old . || true"),
            format!("{pipeline} && grep -rn old . || true"),
            format!("{pipeline}; grep -rn old . || true"),
            format!("{pipeline}; echo ---; {PARSER} || true"),
        ] {
            assert_eq!(observed_verification_kind(&command), None, "{command}");
            for output in ["", THREE_PASSED] {
                assert_eq!(
                    observed_check_output(&command, output, ""),
                    Pending,
                    "{command}"
                );
            }
        }
    }

    #[test]
    fn fallback_tests_credit_only_the_primary_check() {
        let command = format!("{DISCOVERY} 2>&1 || {PARSER}");
        assert_eq!(
            observed_verification_kind(&command),
            Some(VerificationKind::Test)
        );
        assert_eq!(
            observed_check_output(&command, THREE_PASSED, ""),
            VerificationCheckStatus::Passed
        );
        assert!(is_pass_of(&command, DISCOVERY, DefaultMembers::Some));
        assert!(!is_pass_of(&command, PARSER, DefaultMembers::Some));
        assert!(!is_pass_of(
            &command,
            "python3 -m unittest discover",
            DefaultMembers::Some
        ));
        assert_eq!(
            observed_check_output("pytest -q || python -m unittest", "3 passed in 0.02s", ""),
            VerificationCheckStatus::Passed
        );
    }

    #[test]
    fn fallback_tests_need_an_attributable_nonempty_summary() {
        use VerificationCheckStatus::{Failed, Pending};

        let command = format!("{DISCOVERY} 2>&1 || {PARSER}");
        for (out, err) in [
            ("", THREE_PASSED),
            ("", ""),
            ("Ran 0 tests in 0.001s\nOK", ""),
            ("Ran 1 test in 0.001s\nOK (skipped=1)", ""),
            (THREE_PASSED, THREE_PASSED),
            ("python: unavailable", THREE_PASSED),
        ] {
            assert_eq!(
                observed_check_output(&command, out, err),
                Pending,
                "{out} {err}"
            );
        }
        for command in [
            format!("{DISCOVERY} || {PARSER}"),
            format!("{DISCOVERY} 2>&1 || true"),
            format!("{DISCOVERY} >/dev/null 2>&1 || {PARSER}"),
        ] {
            assert!(
                !is_pass_of(&command, DISCOVERY, DefaultMembers::Some),
                "{command}"
            );
            assert_eq!(observed_check_output(&command, THREE_PASSED, ""), Pending);
        }
        let failure = "Ran 1 test in 0.001s\nFAILED (errors=1)";
        assert_eq!(
            observed_check_output(&command, failure, THREE_PASSED),
            Failed
        );
        for command in [
            format!("{DISCOVERY} || {PARSER}"),
            format!("{DISCOVERY} 2>&1 || {PARSER} 2>&1"),
            "pytest -q || pytest tests".into(),
            "pytest -q || python -m unittest".into(),
        ] {
            assert_eq!(
                observed_check_output(&command, THREE_PASSED, ""),
                Pending,
                "{command}"
            );
        }
        assert_eq!(
            observed_check_output("pytest -q || pytest tests", "3 passed in 0.02s", ""),
            Pending
        );
        for command in [
            format!("{DISCOVERY} 2>&1 || true"),
            format!("{DISCOVERY} 2>&1 || {PARSER} && false"),
            format!("{DISCOVERY} 2>&1 || {PARSER} # later"),
            format!("{DISCOVERY} 2>&1 || echo '{PARSER}'"),
            format!("{DISCOVERY} 2>&1 || {PARSER} | cat"),
        ] {
            assert_eq!(observed_verification_kind(&command), None, "{command}");
        }
    }

    #[test]
    fn a_success_fallback_cannot_confirm_a_runner() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        let failure = "Ran 1 test in 0.001s\nFAILED (errors=1)";
        for suffix in ["true", ":", "exit 0"] {
            let command = format!("python3 -B -m unittest missing || {suffix}");
            assert_eq!(observed_check_output(&command, "", failure), Failed);
            assert_eq!(observed_check_output(&command, "", ""), Pending);
            assert_eq!(observed_verification_kind(&command), None);
        }
        for command in [
            "printf '%s' 'python3 -m unittest || true'",
            "python3 -m unittest || sh other.sh",
            "sh custom.sh || true",
        ] {
            assert_eq!(
                observed_check_output(command, "", failure),
                Passed,
                "{command}"
            );
        }
    }

    #[test]
    fn file_tests_need_a_single_named_test_and_an_unmasked_exit() {
        use VerificationCheckStatus::{Passed, Pending};

        for (command, project) in [
            ("ruby -Ilib test/test_pages.rb", "ruby test/all_test.rb"),
            ("ruby test/pages_test.rb", "rake test"),
            ("prove -l t/export.t", "prove -l"),
            ("prove t/export.t", "prove -r t"),
        ] {
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test)
            );
            assert!(is_pass_of(command, command, DefaultMembers::Some));
            assert!(!is_pass_of(command, project, DefaultMembers::Some));
            for suffix in ["; true", " || true", " | tail -4"] {
                let masked = format!("{command}{suffix}");
                assert_eq!(observed_verification_kind(&masked), None, "{masked}");
                assert_eq!(observed_check_output(&masked, "", ""), Pending, "{masked}");
            }
        }
        for command in [
            "ruby -c test/test_pages.rb",
            "ruby -e 'puts 1' test/test_pages.rb",
            "ruby -Ilib test/test_pages.rb --help",
            "ruby -Ilib script.rb",
            "prove --dry t/export.t",
            "prove -l t/export.t --version",
            "prove -l t/*.t",
            "echo 'prove -l t/export.t'",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
        // Other explicit project commands keep their own exit-status contract.
        for command in [
            "ruby smoke.rb",
            "prove -l",
            "prove -l t/export.t && ruby smoke.rb",
        ] {
            assert_eq!(observed_verification_kind(command), None);
            assert_eq!(observed_check_output(command, "", ""), Passed);
        }
    }

    #[test]
    fn file_tests_require_evidence_for_quoted_runners() {
        use VerificationCheckStatus::{Passed, Pending};

        let minitest = "Finished in 0.001s, 1000.0 runs/s, 1000.0 assertions/s.\r\n\
                        1 runs, 1 assertions, 0 failures, 0 errors, 0 skips\r\n";
        let prove = "t/export.t .. ok\nAll tests successful.\n\
                     Files=1, Tests=1,  0 wallclock secs\nResult: PASS\n";
        for (command, output, empty) in [
            (
                r#""C:/Program Files (x86)/Ruby.ExE" -Ilib test/test_pages.rb"#,
                minitest,
                "0 runs, 0 assertions, 0 failures, 0 errors, 0 skips",
            ),
            (
                r"'C:\QA tools\ruby.exe' test/pages_test.rb",
                minitest,
                "1 runs, 0 assertions, 0 failures, 0 errors, 1 skips",
            ),
            (
                r#""C:/Perl tools/Prove.EXE" -l t/export.t"#,
                prove,
                "t/export.t .. skipped: offline\nFiles=1, Tests=0\nResult: NOTESTS",
            ),
        ] {
            assert_eq!(
                observed_check_output(command, empty, ""),
                Pending,
                "{command}"
            );
            assert_eq!(
                observed_check_output(command, output, ""),
                Passed,
                "{command}"
            );
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test)
            );
            let masked = format!("{command} || true");
            assert_eq!(observed_verification_kind(&masked), None);
            assert_eq!(observed_check_output(&masked, output, ""), Pending);
        }
        for command in [
            r#""C:/QA tools/myruby.exe" test/test_pages.rb"#,
            r#""C:/QA tools/prove.exe" -l t/*.t"#,
            r#""C:/QA tools/ruby.exe" -c test/test_pages.rb"#,
            r#""C:/QA tools/ruby.exe" test/test_pages.rb --help"#,
            r#""$TOOLS/ruby.exe" test/test_pages.rb"#,
            r#"echo "C:/QA tools/prove.exe" -l t/export.t"#,
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn file_tests_require_minitest_execution_and_assertions() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        let command = "ruby -Ilib test/test_pages.rb";
        let time = "Finished in 0.000258s, 7751.9384 runs/s, 11627.9076 assertions/s.";
        let counts = "2 runs, 3 assertions, 0 failures, 0 errors, 0 skips";
        let output = format!("# Running:\n\n..\n\n{time}\n\n{counts}\n");
        let check = |out: &str, err: &str| observed_check_output(command, out, err);
        assert_eq!(check(&output, ""), Passed);
        assert_eq!(
            observed_check_output(&format!("{command} || true"), &output, ""),
            Pending
        );
        assert_eq!(check(&output.replace("0 skips", "1 skips"), ""), Passed);
        assert_eq!(
            check(&output.replace("0 failures", "1 failures"), ""),
            Failed
        );
        assert_eq!(
            check(
                &output,
                "1 runs, 0 assertions, 0 failures, 1 errors, 0 skips"
            ),
            Failed
        );
        assert_eq!(check(time, counts), Pending);
        assert_eq!(check(&output, &output), Pending);
        for inconclusive in [
            "",
            counts,
            "Result: PASS",
            &output.replace("0 skips", "2 skips"),
            &output.replace("3 assertions", "0 assertions"),
            &format!("{time}\n0 runs, 0 assertions, 0 failures, 0 errors, 0 skips"),
        ] {
            assert_eq!(check(inconclusive, ""), Pending, "{inconclusive}");
        }
    }

    #[test]
    fn file_tests_require_prove_to_report_the_named_file_and_a_positive_count() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        let command = "prove -l t/export.t";
        let counts = "Files=1, Tests=3,  0 wallclock secs ( 0.02 CPU)";
        let output = format!("t/export.t .. ok\nAll tests successful.\n{counts}\nResult: PASS\n");
        let check = |out: &str, err: &str| observed_check_output(command, out, err);
        assert_eq!(check(&output, ""), Passed);
        assert_eq!(
            observed_check_output(&format!("{command} || true"), &output, ""),
            Pending
        );
        assert_eq!(check(&output, "Result: FAIL"), Failed);
        assert_eq!(check(&output.replace("PASS", "FAIL"), ""), Failed);
        assert_eq!(check(counts, "Result: PASS"), Pending);
        assert_eq!(check(&output, &output), Pending);
        for inconclusive in [
            "",
            "All tests successful.\nResult: PASS",
            "t/export.t .. skipped: no database\nFiles=1, Tests=0\nResult: NOTESTS",
            &output.replace("export.t", "other.t"),
            &output.replace("Tests=3", "Tests=0"),
            &output.replace("Files=1", "Files=2"),
            &output.replace("Result: PASS", ""),
        ] {
            assert_eq!(check(inconclusive, ""), Pending, "{inconclusive}");
        }
    }

    #[test]
    fn grouped_test_targets_have_one_attributable_summary() {
        use VerificationCheckStatus::{Passed, Pending};

        for (runner, left, right, stdout, stderr) in [
            (
                "python3 -B -m unittest",
                "tests.test_parse",
                "tests.test_report",
                "",
                "Ran 2 tests in 0.001s\nOK\n",
            ),
            (
                "node --test",
                "tests/parse.test.mjs",
                "tests/report.test.mjs",
                "# tests 2\n# suites 0\n# pass 2\n# fail 0\n# cancelled 0\n# skipped 0\n# todo 0\n",
                "",
            ),
        ] {
            let grouped = format!("{runner} {left} {right}");
            assert_eq!(
                observed_check_output(&grouped, stdout, stderr),
                Passed,
                "{grouped}"
            );

            // One surviving summary cannot cover both invocations. Two
            // summaries in shared output still lack command boundaries.
            let chained = format!("{runner} {left} && {runner} {right}");
            for count in [1, 2] {
                assert_eq!(
                    observed_check_output(&chained, &stdout.repeat(count), &stderr.repeat(count)),
                    Pending,
                    "{chained} with {count} summaries"
                );
            }
        }
    }

    #[test]
    fn empty_suites_require_cargo_tests_across_the_invocation() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        let empty = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
        let ignored = "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out";
        let filtered = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out";
        let pass = "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out";
        let fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out";
        let cargo = "cargo test --locked --workspace";
        for (command, stdout, stderr, status) in [
            ("cargo test -p empty", empty, "", Pending),
            (cargo, &format!("{ignored}\n{empty}\n{empty}"), "", Pending),
            ("cargo test missing_name", filtered, "", Pending),
            ("cargo test | tail -10", ignored, "", Pending),
            (cargo, &format!("{pass}\n{empty}\n{empty}"), "", Passed),
            (cargo, &format!("{empty}\n{pass}"), ignored, Passed),
            (cargo, ignored, pass, Passed),
            (cargo, pass, fail, Failed),
            (cargo, &format!("{fail}\n{pass}"), "", Failed),
            (cargo, pass, "error: doctest failed", Failed),
            ("cargo test -p a && cargo test -p b", empty, pass, Pending),
            ("cargo test -p a && cargo test", "", "", Passed),
            ("cargo test | tail -10", "", "", Pending),
            ("cargo test --no-run", "", "Finished `test` profile", Passed),
            ("cargo build", "", "Finished `dev` profile", Passed),
        ] {
            assert_eq!(
                observed_check_output(command, stdout, stderr),
                status,
                "{command}: {stdout} {stderr}"
            );
        }
    }

    #[test]
    fn windows_runner_names_require_the_same_test_evidence() {
        use VerificationCheckStatus::{Passed, Pending};

        for (command, empty) in [
            (
                r#""C:/QA tools/PyThOn.ExE" -B -m unittest"#,
                "Ran 0 tests in 0.001s\nOK\n",
            ),
            ("python3.exe -m unittest", "Ran 0 tests in 0.001s\nOK\n"),
            (
                "Ruby.Exe -Ilib test/test_pages.rb",
                "0 runs, 0 assertions, 0 failures, 0 errors, 0 skips",
            ),
            (
                "prove.exe -l t/export.t",
                "Files=1, Tests=0\nResult: NOTESTS",
            ),
            ("NODE.EXE --test", "# tests 0\n# pass 0\n# fail 0\n"),
            ("go.exe test ./...", "?  example.org/app\t[no test files]\n"),
            (
                "Cargo.Exe test",
                "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
            ),
        ] {
            assert_eq!(
                observed_check_output(command, empty, ""),
                Pending,
                "{command}"
            );
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test),
                "{command}"
            );
        }

        assert_eq!(
            observed_check_output("python.exe -m unittest", "", "Ran 1 test in 0.001s\nOK\n"),
            Passed
        );
        assert_eq!(
            observed_verification_kind("GO.EXE build ./..."),
            Some(VerificationKind::Build)
        );
        for name in ["Python", "python.exe.cmd", "python.exe.exe", "mypython.exe"] {
            assert_eq!(
                observed_verification_kind(&format!("{name} -m unittest")),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn windows_python_launcher_requires_test_evidence() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        for command in [
            "py -m unittest",
            "py.exe -3 -m unittest discover",
            r#""C:/QA tools/Py.ExE" -3.12 -B -m unittest"#,
        ] {
            assert_eq!(
                observed_check_output(command, "", "Ran 0 tests in 0.000s\r\n\r\nOK\r\n"),
                Pending,
                "{command}"
            );
            assert_eq!(observed_check_output(command, "", ""), Pending, "{command}");
            assert_eq!(
                observed_check_output(command, "", "Ran 1 test in 0.001s\nOK\n"),
                Passed,
                "{command}"
            );
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test),
                "{command}"
            );
        }

        let command = "PY.EXE -3.11 -m pytest";
        assert_eq!(
            observed_check_output(command, "1 skipped in 0.02s", ""),
            Pending
        );
        assert_eq!(
            observed_check_output(command, "1 failed in 0.02s", ""),
            Failed
        );
        assert_eq!(
            observed_check_output(command, "1 passed in 0.02s", ""),
            Passed
        );
        for command in [
            "py.exe run.py -m unittest",
            "py -3. -m unittest",
            "py -3.bad -m pytest",
            "py -3 -m unittest --help",
            "python.exe -3 -m unittest",
            "mypy.exe -m unittest",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn python_interpreter_flags_still_require_test_evidence() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        for command in [
            r#""C:/QA tools/Py.ExE" -3.12 -X utf8 -B -m unittest discover"#,
            "python.exe -Xutf8 -m unittest",
            "python3 -IB -X utf8=1 -m unittest",
            "python3 -u -W ignore -Xutf8 -m unittest",
            "python3 -Wignore -B -m unittest",
        ] {
            assert_eq!(
                observed_check_output(command, "", "Ran 0 tests in 0.001s\r\n\r\nOK\r\n"),
                Pending,
                "{command}"
            );
            assert_eq!(
                observed_check_output(command, "", "Ran 2 tests in 0.001s\nOK (skipped=2)\n"),
                Pending,
                "{command}"
            );
            assert_eq!(
                observed_check_output(command, "", "Ran 1 test in 0.001s\nOK\n"),
                Passed,
                "{command}"
            );
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test)
            );
        }
        let pytest = "py -3 -B -X utf8 -m pytest";
        assert_eq!(
            observed_check_output(pytest, "1 skipped in 0.02s", ""),
            Pending
        );
        assert_eq!(
            observed_check_output(pytest, "1 failed in 0.02s", ""),
            Failed
        );
        assert_eq!(
            observed_check_output(pytest, "1 passed in 0.02s", ""),
            Passed
        );
        for command in [
            "py -3 -X utf8 run.py -m unittest",
            "python -X utf8 -c pass -m unittest",
            "python -X -m unittest",
            "python -W -m unittest",
            "python -B -- -m pytest",
            "python -I -m unittest --help",
            "python -X utf8 -m pytest --collect-only",
            "python -X utf8 -m custom -m pytest",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn empty_suites_require_python_test_execution() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        for (summary, expected) in [
            ("Ran 0 tests in 0.001s\nOK", Pending),
            ("Ran 2 tests in 0.001s\nOK (skipped=2)", Pending),
            ("Ran 2 tests in 0.001s\nOK (skipped=1)", Passed),
            (
                "Ran 2 tests in 0.001s\nOK (skipped=1, expected failures=1)",
                Passed,
            ),
            ("Ran 2 tests in 0.001s\nOK (skipped=", Pending),
            (
                "Ran 2 tests in 0.001s\nFAILED (failures=1, skipped=1)",
                Failed,
            ),
        ] {
            assert_eq!(
                observed_check_output("python3 -m unittest", "", summary),
                expected,
                "{summary}"
            );
        }
        for (summary, expected) in [
            ("", Pending),
            ("no tests ran in 0.01s", Pending),
            ("=== 2 skipped in 0.07s ===", Pending),
            ("1 passed, 1 skipped in 0.03s", Passed),
            ("1 failed, 1 skipped in 0.05s", Failed),
            ("1 passed, 1 error in 0.03s", Failed),
            ("1 passed, 1 skipped in", Pending),
        ] {
            assert_eq!(
                observed_check_output("pytest -q", summary, ""),
                expected,
                "{summary}"
            );
        }
    }

    #[test]
    fn informational_runner_invocations_do_not_verify_configured_tests() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        for command in [
            "/usr/bin/python3 -B -m unittest --help",
            "py.exe -3.12 -m unittest discover -h",
            "python -m pytest --collect-only tests",
            "pytest --collectonly -q",
            "py.test --version",
            "cargo test -- --list",
            "node --test --help",
            "npm.cmd test --help",
            "npm test --help -- pattern",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
            assert_eq!(
                observed_check_output(command, "usage: runner", ""),
                Pending,
                "{command}"
            );
        }
        assert_eq!(
            observed_check_output("pytest --version && pytest", "2 passed in 0.1s", ""),
            Passed
        );
        assert_eq!(
            observed_check_output("pytest --collect-only", "2 passed in 0.1s", ""),
            Pending
        );
        assert_eq!(
            observed_check_output("python -m unittest -h || true", "", ""),
            Pending
        );
        assert_eq!(
            observed_check_output("pytest -q && python -m unittest -h", "1 failed in 0.1s", ""),
            Failed
        );
        for command in [
            "python cli.py --help",
            "node help.js --version",
            "node parser.test.js --help",
            "npm test -- --version",
            "npm run check-docs -- --help",
            "cargo test --no-run",
            "cargo test test_prints_help",
        ] {
            assert_eq!(observed_check_output(command, "", ""), Passed, "{command}");
        }
    }

    #[test]
    fn windows_package_launchers_check_node_results() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        let empty = "> node --test\r\n# tests 0\r\n# suites 0\r\n# pass 0\r\n# fail 0\r\n# cancelled 0\r\n# skipped 0\r\n# todo 0\r\n";
        for command in [
            "npm.cmd test",
            r#""C:/Program Files/nodejs/NpM.CmD" run test"#,
            "pnpm.cmd test",
            "YARN.CMD run test",
            "bun.exe run test",
            "bun run test",
        ] {
            assert_eq!(
                observed_check_output(command, empty, ""),
                Pending,
                "{command}"
            );
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test),
                "{command}"
            );
            assert_eq!(
                observed_check_output(command, "custom suite OK", ""),
                Passed
            );
        }
        let failed = "# tests 1\n# suites 0\n# pass 0\n# fail 1\n";
        assert_eq!(observed_check_output("npm.cmd test", "", failed), Failed);
        assert_eq!(
            observed_verification_kind("PNPM.CMD run build"),
            Some(VerificationKind::Build)
        );
        for command in [
            "NPM test",
            "mynpm.cmd test",
            "npm.cmd.exe test",
            "npm.exe.cmd test",
            "node.cmd --test",
            "npm.cmd run smoke",
            "npm.cmd test --help",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn empty_suites_check_node_tap_and_spec_without_assuming_every_script_is_node() {
        use VerificationCheckStatus::{Failed, Passed, Pending};
        for marker in ["#", "ℹ"] {
            for (tests, pass, fail, skipped, expected) in [
                (0, 0, 0, 0, Pending),
                (2, 0, 0, 2, Pending),
                (2, 1, 0, 1, Passed),
                (2, 0, 1, 1, Failed),
            ] {
                let output = format!(
                    "{marker} tests {tests}\n{marker} suites 0\n{marker} pass {pass}\n{marker} fail {fail}\n{marker} cancelled 0\n{marker} skipped {skipped}\n{marker} todo 0\n{marker} duration_ms 14.8"
                );
                for command in ["node --test", "npm test", "npm run test"] {
                    assert_eq!(
                        observed_check_output(command, &output, ""),
                        expected,
                        "{command} {output}"
                    );
                }
                if expected == Passed {
                    // A filtered log cannot upgrade an exit-status-only check.
                    assert_eq!(
                        observed_check_output("node --test | tail -10", &output, ""),
                        Pending
                    );
                }
            }
        }
        for output in ["", "# pass 1", "ℹ tests 2\nℹ suites 0\nℹ pass 1"] {
            assert_eq!(observed_check_output("node --test", output, ""), Pending);
        }
        for output in ["", "tests 0", "✓ suite OK", "# tests 0\n# note to self"] {
            assert_eq!(observed_check_output("npm test", output, ""), Passed);
        }
    }

    #[test]
    fn filtered_node_tests_must_match_more_than_a_file_placeholder() {
        use VerificationCheckStatus::{Failed, Passed, Pending};

        // Node 24 exits zero when nothing matches. The TAP zero-length plan
        // is followed by a synthetic success named after the file.
        for (marker, placeholder, matched) in [
            (
                "#",
                "1..0\n# Subtest: filtered.test.js\nok 1 - filtered.test.js",
                "ok 1 - match",
            ),
            ("ℹ", "✔ filtered.test.js (35.37ms)", "✔ match (0.33ms)"),
        ] {
            let counts = |pass, fail| {
                format!(
                    "{marker} tests {}\n{marker} suites 0\n{marker} pass {pass}\n{marker} fail {fail}\n{marker} cancelled 0\n{marker} skipped 0\n{marker} todo 0",
                    pass + fail
                )
            };
            let summary = counts(1, 0);
            let empty = format!("{placeholder}\n{summary}");
            for command in [
                "node --test --test-name-pattern=missing filtered.test.js",
                "node --test --test-skip-pattern . filtered.test.js",
                "node --test --test-only",
            ] {
                assert_eq!(
                    observed_check_output(command, &empty, ""),
                    Pending,
                    "{command}"
                );
                assert_eq!(observed_check_output(command, &summary, ""), Pending);
                assert_eq!(observed_check_output(command, &counts(0, 1), ""), Failed);
            }
            // A suite wrapper also prints a success even if its only child
            // skipped. It cannot turn the other file's placeholder into a pass.
            let suite = if marker == "#" {
                "ok 1 - first # SKIP\nok 2 - whole"
            } else {
                "﹣ first (0.32ms) # SKIP\n✔ whole (0.91ms)"
            };
            let skipped = format!(
                "{placeholder}\n{suite}\n{marker} tests 2\n{marker} suites 1\n{marker} pass 1\n{marker} fail 0\n{marker} cancelled 0\n{marker} skipped 1\n{marker} todo 0"
            );
            assert_eq!(
                observed_check_output("node --test --test-name-pattern=first", &skipped, ""),
                Pending
            );
            let command = "node --test --test-name-pattern=match";
            assert_eq!(
                observed_check_output(command, &format!("{matched}\n{summary}"), ""),
                Passed
            );
            assert_eq!(
                observed_check_output(
                    command,
                    &format!("{matched}\n{placeholder}\n{}", counts(2, 0)),
                    ""
                ),
                Passed
            );
            assert_eq!(
                observed_check_output(
                    "npm test",
                    &format!("> node --test --test-only\n{empty}"),
                    ""
                ),
                Pending
            );
            // Without a selector, a file with top-level assertions is a valid test.
            assert_eq!(
                observed_check_output("node --test filtered.test.js", &empty, ""),
                Passed
            );
        }
    }

    #[test]
    fn make_test_requires_a_single_unambiguous_goal() {
        for command in [
            "make",
            "make check",
            "make test-deploy",
            "make test install",
            "make -C other test",
            "make -n test",
            "make test --dry-run",
            "make -q test",
            "make -t test",
            "MAKEFLAGS=-n make test",
            "make test || true",
            "make test | tail -1",
            "echo 'make test'",
            "cd other && make test",
            "make test && echo done",
            "./make test",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
        assert_eq!(
            observed_verification_kind("make test"),
            Some(VerificationKind::Test)
        );
    }

    // A real process boundary keeps the global environment of parallel tests intact.
    #[test]
    fn make_test_with_inherited_dry_run_flags_is_inconclusive() {
        const CHILD: &str = "BONSAI_TEST_MAKE_DRY_RUN";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(
                observed_check_output("make test", "./check\n", ""),
                VerificationCheckStatus::Pending
            );
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("make_test_with_inherited_dry_run_flags_is_inconclusive")
            .env(CHILD, "1")
            .env("MAKEFLAGS", "n")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn make_test_does_not_certify_an_idle_target_or_ignored_failure() {
        use VerificationCheckStatus::Pending;
        for output in [
            "",
            "make: Nothing to be done for 'test'.",
            "make: 'test' is up to date.",
            "make: \x60test' is up to date.",
            "make: [test] Error 1 (ignored)",
        ] {
            assert_eq!(
                observed_check_output("make test", output, ""),
                Pending,
                "{output}"
            );
            assert_eq!(
                observed_check_output("make test", "", output),
                Pending,
                "{output}"
            );
        }
    }

    #[test]
    fn an_escaped_final_space_matches_the_equivalent_quoted_argument() {
        let required = r"cargo test -- invoice\ ";
        assert!(is_pass_of(
            "cargo test -- 'invoice '",
            required,
            DefaultMembers::Some
        ));
        assert!(!is_pass_of(
            "cargo test -- invoice",
            required,
            DefaultMembers::Some
        ));
        // Custom project scripts need the original command, even when two
        // spellings appear to pass equivalent arguments.
        assert!(!is_pass_of(
            "python verify.py 'invoice '",
            r"python verify.py invoice\ ",
            DefaultMembers::Some
        ));
    }

    #[test]
    fn results_keep_significant_whitespace_distinct() {
        for (observed, required) in [
            (r"python verify.py invoice\", r"python verify.py invoice\ "),
            (r"python verify.py a\ b", r"python verify.py a\  b"),
            ("python verify.py one two", "python verify.py one\ntwo"),
        ] {
            assert!(
                !is_pass_of(observed, required, DefaultMembers::Some),
                "{required:?}"
            );
            assert!(
                !is_run_of(observed, required, DefaultMembers::Some),
                "{required:?}"
            );
            assert!(is_pass_of(required, required, DefaultMembers::Some));
        }
    }

    #[test]
    fn a_pass_counts_for_the_same_check_written_differently() {
        use DefaultMembers::{All, Some};
        for (passed, required, workspace) in [
            ("cargo  test --locked", "cargo test --locked", Some),
            ("npm run check:all", "npm run check:all", Some),
            // The order of flags, and what only changes the output.
            (
                "cargo test --offline -q --locked --no-fail-fast",
                "cargo test --locked --offline",
                Some,
            ),
            ("cargo test -p a --package b", "cargo test -p b -p a", Some),
            ("cargo test --workspace", "cargo test", All),
            ("cargo test", "cargo test --all", All),
            // One part of a command that succeeded as a whole.
            ("cargo test -p a && cargo test", "cargo test", Some),
            ("cargo test -p a && cargo test", "cargo test -p a", Some),
            ("cargo test 2>&1 | tail -60", "cargo test", Some),
            ("cargo test && echo done", "cargo test", Some),
            ("npm test 2>&1 | tail -20", "npm test", Some),
            ("npm run lint && npm test", "npm test", Some),
        ] {
            assert!(
                is_pass_of(passed, required, workspace),
                "{passed} | {required}"
            );
        }
    }

    #[test]
    fn a_pass_of_something_else_does_not_count() {
        use DefaultMembers::{All, Some};
        for (passed, required, workspace) in [
            // The root package alone, or members that were chosen.
            ("cargo test --workspace", "cargo test", Some),
            ("cargo test", "cargo test --workspace", Some),
            ("cargo test -p a", "cargo test", All),
            ("cargo test --workspace", "cargo test -p a", All),
            ("cargo test -p a", "cargo test -p a -p b", All),
            // Other tests or another build.
            ("cargo test", "cargo test --locked", All),
            ("cargo test --release", "cargo test", All),
            ("cargo test --lib", "cargo test", All),
            ("cargo test parser", "cargo test", All),
            ("cargo test --workspace --exclude a", "cargo test", All),
            ("cargo test -- --skip slow", "cargo test", All),
            ("cargo test --no-run", "cargo test", All),
            ("RUSTFLAGS=-Awarnings cargo test", "cargo test", All),
            ("cargo nextest run", "cargo test", All),
            ("npm test", "cargo test", All),
            // Its failure would not have shown, or files may have changed since.
            ("cargo test; echo done", "cargo test", All),
            ("cargo test | tail -5; echo done", "cargo test", All),
            ("cargo test || true", "cargo test", All),
            ("cargo test && cargo fmt", "cargo test", All),
            ("cd crates/a && cargo test", "cargo test", All),
        ] {
            assert!(
                !is_pass_of(passed, required, workspace),
                "{passed} | {required}"
            );
        }
    }

    #[test]
    fn a_failure_belongs_to_a_check_that_ran_alone() {
        let is_run = |command| is_run_of(command, "cargo test", DefaultMembers::All);
        for command in [
            "cargo test",
            "cargo test --workspace 2>&1 | tail -20",
            "cargo test -q && echo passed",
        ] {
            assert!(is_run(command), "{command}");
        }
        for command in [
            "cargo test -p a && cargo test",
            "cargo clippy && cargo test",
        ] {
            assert!(!is_run(command), "{command}");
        }
    }

    #[test]
    fn only_a_workspace_without_a_choice_runs_every_member() {
        for (manifest, members) in [
            ("[workspace]\nmembers = [\"a\"]\n", DefaultMembers::All),
            (
                "[workspace]\nmembers = [\"a\", \"b\"]\ndefault-members = [\"a\"]\n",
                DefaultMembers::Some,
            ),
            (
                "[package]\nname = \"top\"\n[workspace]\nmembers = [\"a\"]\n",
                DefaultMembers::Some,
            ),
            ("[package]\nname = \"alone\"\n", DefaultMembers::Some),
            ("not a manifest", DefaultMembers::Some),
        ] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join("Cargo.toml"), manifest).unwrap();
            assert_eq!(DefaultMembers::of(root.path()), members, "{manifest}");
        }
    }
}
