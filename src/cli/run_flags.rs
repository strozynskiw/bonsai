//! Interactive and print launch options. Parse operands first, then validate
//! the selected mode and apply its defaults.

use super::{CliMode, Flag, ResumeTarget, set_optional_string};
use crate::headless::{
    HeadlessConfig, ManagedRunOptions, OutputFormat, OutputSchema, PromptSource, ReportMode,
};
use crate::recovery::RecoveryMode;
use crate::tool::ApprovalLevel;
use anyhow::Context as _;
use std::time::Duration;

#[derive(Default)]
struct RunFlags<'a> {
    resume: Option<ResumeTarget>,
    print_prompt: Option<PromptSource>,
    /// `-p` came without a prompt, which may still follow other flags.
    prompt_may_follow: bool,
    interactive_prompt: Option<String>,
    output_format: Option<OutputFormat>,
    output_schema: Option<String>,
    headless_only_seen: Option<&'a str>,
    autonomy: Option<ApprovalLevel>,
    yolo_seen: bool,
    model: Option<String>,
    reasoning: Option<crate::provider::ReasoningSelection>,
    max_turns: Option<usize>,
    unlimited_turns: bool,
    unlimited_time: bool,
    max_generation_duration: Option<Duration>,
    max_streamed_chars: Option<usize>,
    max_tool_duration: Option<Duration>,
    wait_for_limit: Option<Duration>,
    append_system_prompt: Option<String>,
    add_dirs: Vec<String>,
    work_mode: Option<crate::work_mode::WorkMode>,
    prompt_budget: bool,
    timeout: Option<Duration>,
    isolation: Option<RecoveryMode>,
    reduced_motion: bool,
    screen_reader: bool,
    tui_only_seen: Option<&'a str>,
    report: Option<ReportMode>,
    verify: Vec<String>,
    verify_retries: Option<usize>,
    scope: Vec<String>,
    summary_max_chars: Option<usize>,
    blocker_exit: bool,
}

pub(super) fn parse(args: &[String]) -> anyhow::Result<CliMode> {
    let mut flags = RunFlags::default();
    let mut args = args.iter().map(String::as_str).peekable();
    while let Some(arg) = args.next() {
        match arg {
            "-c" | "--continue" => {
                // A zero or negative operand stays in the input for diagnostics.
                let id = args
                    .peek()
                    .and_then(|next| next.parse::<i64>().ok())
                    .filter(|id| *id > 0);
                flags.resume = Some(if let Some(id) = id {
                    args.next();
                    ResumeTarget::Session(id)
                } else {
                    ResumeTarget::Latest
                });
            }
            "-p" | "--print" => {
                let next = args.next_if(|next| *next == "-" || !next.starts_with('-'));
                let prompt = match next {
                    None | Some("-") => PromptSource::Stdin,
                    Some(text) => PromptSource::Inline(text.to_owned()),
                };
                set_print_prompt(&mut flags.print_prompt, prompt)?;
                flags.prompt_may_follow = next.is_none();
            }
            "--screen-reader" | "--reduced-motion" => {
                let slot = if arg == "--screen-reader" {
                    &mut flags.screen_reader
                } else {
                    &mut flags.reduced_motion
                };
                set_once(slot, arg)?;
                flags.tui_only_seen = Some(arg);
            }
            "--help" | "-h" | "--version" | "-V" => {
                anyhow::bail!("{arg} cannot be combined with other arguments.")
            }
            _ => flags.apply(arg, &mut args)?,
        }
    }
    flags.finish()
}

/// A bare word is either a misspelled command or a prompt without `-p`.
fn unknown_command(word: &str) -> anyhow::Error {
    let nearest = super::help::children("")
        .map(|(command, _)| (strsim::levenshtein(word, command), command))
        .min()
        .filter(|(distance, command)| *distance <= 2 && *distance + 1 < command.len());
    match nearest {
        Some((_, command)) => {
            anyhow::anyhow!("Unknown command: {word}. Did you mean `bonsai {command}`?")
        }
        None => anyhow::anyhow!(
            "Unknown command: {word}. To send a prompt, use `bonsai -p \"<prompt>\"`. See --help for commands."
        ),
    }
}

fn set_once(slot: &mut bool, flag: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!*slot, "{flag} can only be provided once.");
    *slot = true;
    Ok(())
}

impl<'a> RunFlags<'a> {
    fn apply(
        &mut self,
        arg: &'a str,
        args: &mut impl Iterator<Item = &'a str>,
    ) -> anyhow::Result<()> {
        let option = Flag::parse(arg);
        let flag = option.name;
        let mut value = |expected: &str| option.value(args, expected);
        match flag {
            // An attached dash is literal text, even though a separate dash means stdin.
            "--print" => {
                return set_print_prompt(
                    &mut self.print_prompt,
                    PromptSource::Inline(value("a prompt.")?.to_owned()),
                );
            }
            "--isolation" => {
                return set_isolation(&mut self.isolation, value("one of: auto, worktree, off.")?);
            }
            "--add-dir" => {
                let folder = value("a folder.")?;
                anyhow::ensure!(!folder.trim().is_empty(), "{flag} requires a folder.");
                self.add_dirs.push(from_here(folder)?);
                return Ok(());
            }
            "--output-format" => {
                self.output_format = Some(parse_output_format(value(
                    "one of: text, json, stream-json.",
                )?)?)
            }
            "--output-schema" => {
                set_optional_string(&mut self.output_schema, flag, value("a JSON Schema file.")?)?
            }
            "--report" => set_report(&mut self.report, value("one of: full, brief.")?)?,
            "--verify" => push_non_empty(&mut self.verify, flag, value("a shell command.")?)?,
            "--verify-retries" => {
                set_verify_retries(&mut self.verify_retries, value("a non-negative integer.")?)?
            }
            "--scope" => push_non_empty(&mut self.scope, flag, value("a path or glob.")?)?,
            "--summary-max-chars" => set_positive_usize(
                &mut self.summary_max_chars,
                flag,
                value("a positive integer.")?,
            )?,
            "--autonomy" => set_autonomy(
                &mut self.autonomy,
                value("one of: ask, conservative, balanced, auto-accept, yolo.")?,
            )?,
            "--model" => set_optional_string(&mut self.model, flag, value("a model id.")?)?,
            "--mode" => set_work_mode(
                &mut self.work_mode,
                value("one of: full, smol, tiny, pure.")?,
            )?,
            "--effort" => set_reasoning(&mut self.reasoning, value("a reasoning level.")?)?,
            "--max-turns" => set_max_turns(&mut self.max_turns, value("a positive integer.")?)?,
            "--max-generation-seconds" => set_positive_duration(
                &mut self.max_generation_duration,
                flag,
                value("a positive integer.")?,
            )?,
            "--max-output-chars" => set_positive_usize(
                &mut self.max_streamed_chars,
                flag,
                value("a positive integer.")?,
            )?,
            "--max-tool-seconds" => set_positive_duration(
                &mut self.max_tool_duration,
                flag,
                value("a positive integer.")?,
            )?,
            "--wait-for-limit" => set_positive_duration(
                &mut self.wait_for_limit,
                flag,
                value("a positive integer.")?,
            )?,
            "--append-system-prompt" => set_optional_string(
                &mut self.append_system_prompt,
                flag,
                value("non-empty text.")?,
            )?,
            "--timeout" => set_timeout(&mut self.timeout, value("a positive second count.")?)?,
            "--yolo" if option.inline.is_none() => set_once(&mut self.yolo_seen, flag)?,
            "--blocker-exit" if option.inline.is_none() => set_once(&mut self.blocker_exit, flag)?,
            "--unlimited-turns" if option.inline.is_none() => {
                set_once(&mut self.unlimited_turns, flag)?
            }
            "--unlimited-time" if option.inline.is_none() => {
                set_once(&mut self.unlimited_time, flag)?
            }
            "--prompt-budget" if option.inline.is_none() => {
                set_once(&mut self.prompt_budget, flag)?
            }
            _ if arg.starts_with('-') => {
                anyhow::bail!("Unknown argument: {arg}. Use --help for supported arguments.")
            }
            // `-p --autonomy balanced "the task"`: the flag had no prompt yet.
            _ if self.prompt_may_follow => {
                self.prompt_may_follow = false;
                self.print_prompt = None;
                set_print_prompt(&mut self.print_prompt, PromptSource::Inline(arg.to_owned()))?;
            }
            _ if self.print_prompt.is_some() => {
                anyhow::bail!("Unexpected argument: {arg}. Put the whole prompt in quotes.")
            }
            // The shell already separated the arguments. Require a whole
            // task in one argument so a misspelled command stays an error.
            _ if arg.split_whitespace().nth(1).is_some() => {
                anyhow::ensure!(
                    self.interactive_prompt.is_none(),
                    "Put the whole prompt in one quoted argument."
                );
                self.interactive_prompt = Some(arg.to_owned());
                return Ok(());
            }
            _ if self.resume == Some(ResumeTarget::Latest) => {
                anyhow::bail!("Not a session id: {arg}. `bonsai sessions` lists them.")
            }
            _ => return Err(unknown_command(arg)),
        }
        self.headless_only_seen.get_or_insert(flag);
        Ok(())
    }

    fn finish(mut self) -> anyhow::Result<CliMode> {
        if self.yolo_seen && self.autonomy.replace(ApprovalLevel::Yolo).is_some() {
            anyhow::bail!("--yolo cannot be combined with --autonomy.");
        }
        let Some(prompt) = self.print_prompt else {
            if let Some(flag) = self.headless_only_seen {
                anyhow::bail!("{flag} is only valid with -p/--print.");
            }
            return Ok(CliMode::Run {
                prompt: self.interactive_prompt,
                resume: self.resume,
                isolation: self.isolation.unwrap_or(RecoveryMode::Parallel),
                add_dirs: self.add_dirs,
                accessibility: crate::tui::accessibility::TuiAccessibility::new(
                    self.reduced_motion,
                    self.screen_reader,
                ),
            });
        };
        anyhow::ensure!(
            self.interactive_prompt.is_none(),
            "An interactive prompt cannot be combined with -p/--print."
        );
        if let Some(flag) = self.tui_only_seen {
            anyhow::bail!("{flag} is only valid in interactive TUI mode.");
        }
        if self.unlimited_turns && self.max_turns.is_some() {
            anyhow::bail!("--unlimited-turns conflicts with --max-turns.");
        }
        if self.unlimited_time && self.timeout.is_some() {
            anyhow::bail!("--unlimited-time conflicts with --timeout.");
        }
        let report = self.report.unwrap_or_default();
        if report == ReportMode::Brief && self.output_format.is_some() {
            anyhow::bail!("--report brief replaces --output-format; pass only one of them.");
        }
        if self.output_schema.is_some()
            && (report == ReportMode::Brief || self.summary_max_chars.is_some())
        {
            anyhow::bail!(
                "--output-schema cannot be combined with --report brief or --summary-max-chars, which ask for a written summary."
            );
        }
        if self.verify_retries.is_some() && self.verify.is_empty() {
            anyhow::bail!("--verify-retries requires at least one --verify command.");
        }
        crate::tool::write_scope::WriteScope::new(std::path::Path::new("."), &self.scope)?;
        // A schema that cannot be checked is refused before any model call.
        let output_schema = self
            .output_schema
            .as_deref()
            .map(OutputSchema::load)
            .transpose()?;
        Ok(CliMode::Print {
            config: HeadlessConfig {
                prompt,
                output_schema,
                output_format: self.output_format.unwrap_or(OutputFormat::Text),
                resume: self.resume,
                autonomy: self.autonomy,
                model: self.model,
                reasoning: self.reasoning,
                max_turns: self.max_turns,
                unlimited_turns: self.unlimited_turns,
                unlimited_time: self.unlimited_time,
                max_generation_duration: self.max_generation_duration,
                max_streamed_chars: self.max_streamed_chars,
                max_tool_duration: self.max_tool_duration,
                wait_for_limit: self.wait_for_limit,
                append_system_prompt: self.append_system_prompt,
                add_dirs: self.add_dirs,
                work_mode: self.work_mode,
                prompt_budget: self.prompt_budget,
                timeout: self.timeout,
                isolation: self.isolation.unwrap_or_default(),
                managed: ManagedRunOptions {
                    report,
                    verify: self.verify,
                    verify_retries: self.verify_retries.unwrap_or(0),
                    scope: self.scope,
                    summary_max_chars: self.summary_max_chars,
                    blocker_exit: self.blocker_exit,
                },
            },
        })
    }
}

/// Name `folder` from the root: the project can be another folder than the one
/// the program was started in.
fn from_here(folder: &str) -> anyhow::Result<String> {
    if folder == "~" || folder.starts_with("~/") {
        return Ok(folder.to_owned());
    }
    std::path::absolute(folder)
        .with_context(|| format!("Cannot find the folder {folder}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("The path of {folder} is not valid text."))
}

fn set_work_mode(slot: &mut Option<crate::work_mode::WorkMode>, value: &str) -> anyhow::Result<()> {
    let mode = crate::work_mode::WorkMode::parse(value).ok_or_else(|| {
        anyhow::anyhow!("Invalid --mode '{value}'. Expected one of: full, smol, tiny, pure.")
    })?;
    if slot.replace(mode).is_some() {
        anyhow::bail!("--mode can only be provided once.");
    }
    Ok(())
}

fn set_reasoning(
    slot: &mut Option<crate::provider::ReasoningSelection>,
    value: &str,
) -> anyhow::Result<()> {
    let reasoning = crate::provider::ReasoningSelection::parse(value).ok_or_else(|| {
        anyhow::anyhow!(
            "Invalid --effort '{}'. Expected one of: default, off, on, minimal, low, medium, high, xhigh, max, ultra.",
            value
        )
    })?;
    if slot.replace(reasoning).is_some() {
        anyhow::bail!("--effort can only be provided once.");
    }
    Ok(())
}

fn set_print_prompt(slot: &mut Option<PromptSource>, prompt: PromptSource) -> anyhow::Result<()> {
    if matches!(&prompt, PromptSource::Inline(text) if text.trim().is_empty()) {
        anyhow::bail!("-p/--print requires a non-empty prompt.");
    }
    if slot.replace(prompt).is_some() {
        anyhow::bail!("-p/--print can only be provided once.");
    }
    Ok(())
}

fn set_autonomy(slot: &mut Option<ApprovalLevel>, value: &str) -> anyhow::Result<()> {
    let level = ApprovalLevel::parse(value).ok_or_else(|| {
        anyhow::anyhow!(
            "Invalid --autonomy '{}'. Expected one of: ask, conservative, balanced, auto-accept, yolo.",
            value
        )
    })?;
    if slot.replace(level).is_some() {
        anyhow::bail!("--autonomy can only be provided once.");
    }
    Ok(())
}

fn set_max_turns(slot: &mut Option<usize>, value: &str) -> anyhow::Result<()> {
    set_positive_usize(slot, "--max-turns", value)
}

fn set_positive_usize(slot: &mut Option<usize>, flag: &str, value: &str) -> anyhow::Result<()> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!("Invalid {flag} '{value}'. Expected a positive integer."))?;
    if parsed == 0 {
        anyhow::bail!("{flag} must be greater than 0.");
    }
    if slot.replace(parsed).is_some() {
        anyhow::bail!("{flag} can only be provided once.");
    }
    Ok(())
}

fn set_positive_duration(
    slot: &mut Option<Duration>,
    flag: &str,
    value: &str,
) -> anyhow::Result<()> {
    let seconds = value.parse::<u64>().map_err(|_| {
        anyhow::anyhow!("Invalid {flag} '{value}'. Expected a positive second count.")
    })?;
    if seconds == 0 {
        anyhow::bail!("{flag} must be greater than 0.");
    }
    if slot.replace(Duration::from_secs(seconds)).is_some() {
        anyhow::bail!("{flag} can only be provided once.");
    }
    Ok(())
}

fn set_timeout(slot: &mut Option<Duration>, value: &str) -> anyhow::Result<()> {
    set_positive_duration(slot, "--timeout", value)
}

fn set_isolation(slot: &mut Option<RecoveryMode>, value: &str) -> anyhow::Result<()> {
    let mode = RecoveryMode::parse(value).ok_or_else(|| {
        anyhow::anyhow!("Invalid --isolation '{value}'. Expected one of: auto, worktree, off.")
    })?;
    if slot.replace(mode).is_some() {
        anyhow::bail!("--isolation can only be provided once.");
    }
    Ok(())
}

fn set_report(slot: &mut Option<ReportMode>, value: &str) -> anyhow::Result<()> {
    let mode = ReportMode::parse(value).ok_or_else(|| {
        anyhow::anyhow!("Invalid --report value: {value}. Expected full or brief.")
    })?;
    if slot.replace(mode).is_some() {
        anyhow::bail!("--report can only be provided once.");
    }
    Ok(())
}

fn push_non_empty(values: &mut Vec<String>, flag: &str, value: &str) -> anyhow::Result<()> {
    if value.trim().is_empty() {
        anyhow::bail!("{flag} requires a non-empty value.");
    }
    values.push(value.to_string());
    Ok(())
}

fn set_verify_retries(slot: &mut Option<usize>, value: &str) -> anyhow::Result<()> {
    let retries = value.parse::<usize>().map_err(|_| {
        anyhow::anyhow!("Invalid --verify-retries value: {value}. Expected a non-negative integer.")
    })?;
    if slot.replace(retries).is_some() {
        anyhow::bail!("--verify-retries can only be provided once.");
    }
    Ok(())
}

fn parse_output_format(value: &str) -> anyhow::Result<OutputFormat> {
    OutputFormat::parse(value).ok_or_else(|| {
        anyhow::anyhow!(
            "Invalid --output-format '{}'. Expected one of: text, json, stream-json.",
            value
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_word_gets_a_useful_hint() {
        let error = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            parse(&args).unwrap_err().to_string()
        };
        assert!(error(&["sesions"]).ends_with("Did you mean `bonsai sessions`?"));
        assert!(error(&["server"]).ends_with("Did you mean `bonsai serve`?"));
        for prompt in ["fix", "run", "add", "explain"] {
            let hint = error(&[prompt, "the", "tests"]);
            assert!(hint.contains("To send a prompt, use `bonsai -p"), "{hint}");
        }
        assert!(error(&["-p", "fix", "the", "tests"]).ends_with("Put the whole prompt in quotes."));
        for args in [
            &["-p", "--yolo", "fix", "the tests"][..],
            &["-p", "-", "--yolo", "fix it"][..],
        ] {
            assert!(error(args).ends_with("Put the whole prompt in quotes."));
        }
        assert!(error(&["-p", "--yolo", " "]).ends_with("requires a non-empty prompt."));
        assert!(error(&["-c", "abc"]).starts_with("Not a session id: abc."));
        assert!(error(&["--nope"]).starts_with("Unknown argument: --nope."));
    }
}
