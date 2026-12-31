//! Arguments that make a harmless-looking program write a file, start another
//! program or print a secret: `sort -o`, `git grep -O`, `sed '1e …'`.
//!
//! These checks can only raise a tier. They work on the exact arguments of a
//! simple command, because a quoted `|` or a space inside a `sed` script means
//! nothing once the words are joined.

use super::super::bash::command::{
    CommandAnalysis, SUBSTITUTION_PLACEHOLDER, SimpleCommand, Word, is_inert_helper,
    is_safe_env_assignment,
};
use super::super::bash::loopback::LoopbackRead;
use super::super::bash::values::sets_only_variables;
use super::super::bash::words::{Variables, strip_placeholder};
use super::{
    RiskTier, checked_out_name, dangerous_redirect_target, effective_program_index,
    executable_basename, file_write_targets, has_flag, introduces_command, is_descriptor,
    is_env_assignment_word, is_workspace_path, looks_like_sensitive_path, names_credentials,
    path_operands, stream_arguments,
};
use crate::verification_scheduler::is_secret_environment_name;

/// The tier the arguments behind one permission string call for.
pub(in crate::tool) fn arguments_tier(
    analysis: &CommandAnalysis,
    segment: &str,
) -> Option<RiskTier> {
    calls(analysis, segment)
        .filter_map(|call| {
            [
                call.started_program(),
                call.hidden_option(),
                call.write(),
                call.secret_read(),
            ]
            .into_iter()
            .flatten()
            .max()
        })
        .max()
}

/// Whether a permission string only sets ordinary variables of the shell. That
/// changes nothing by itself: what a later command does with the values is
/// judged with the values filled in.
///
/// Variables the shell evaluates or that choose a program take only numbers.
/// `RANDOM=x` makes the shell evaluate the value of `x`.
pub(super) fn only_sets_variables(analysis: &CommandAnalysis, segment: &str) -> bool {
    let mut commands = analysis.arguments_of(segment).peekable();
    commands.peek().is_some()
        && commands.all(|command| {
            sets_only_variables(command)
                && command
                    .arguments
                    .iter()
                    .skip_while(|word| introduces_command(word))
                    .all(|word| {
                        sets_number(word)
                            || word
                                .split_once('=')
                                .is_some_and(|(name, _)| !is_guarded_variable(name))
                    })
        })
}

fn sets_number(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, value)| {
        is_env_assignment_word(word)
            && is_safe_env_assignment(word)
            && !changes_shell(name)
            && !value.is_empty()
            && value.chars().all(|ch| ch.is_ascii_digit())
    })
}

/// Variables that change how the shell and later programs behave.
fn changes_shell(name: &str) -> bool {
    matches!(
        name,
        "HOME"
            | "XDG_CONFIG_HOME"
            | "IFS"
            | "PS0"
            | "PS4"
            | "PWD"
            | "OLDPWD"
            | "CDPATH"
            | "TMPDIR"
            | "GLOBIGNORE"
            | "EXECIGNORE"
            | "SHELLOPTS"
            | "BASHOPTS"
            | "POSIXLY_CORRECT"
            | "FCEDIT"
            | "HISTFILE"
            // Zsh ties these to the variables in capitals.
            | "path"
            | "cdpath"
            | "fpath"
            | "module_path"
    ) || name.starts_with("BASH_")
}

/// Variables that point a tool at other code or settings. An assignment reaches
/// the tool when the variable is already part of the environment.
fn redirects_tool(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    matches!(
        name.as_str(),
        "PYTHONPATH"
            | "PYTHONHOME"
            | "NODE_PATH"
            | "PERL5LIB"
            | "RUBYLIB"
            | "CLASSPATH"
            | "GOFLAGS"
            | "MAKEFLAGS"
            | "GNUMAKEFLAGS"
            | "MAKEFILES"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "GIT_WORK_TREE"
            | "GIT_INDEX_FILE"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_SYSTEM"
    ) || name.starts_with("NPM_CONFIG_")
        || name.starts_with("GIT_CONFIG_")
}

/// Variables that nothing but a trusted value may reach: the shell evaluates
/// them, or they choose which program runs.
fn is_guarded_variable(name: &str) -> bool {
    changes_shell(name)
        || redirects_tool(name)
        || !is_safe_env_assignment(&format!("{name}=./linker"))
}

/// The tier of the files that options and scripts write, on its own.
pub(super) fn written_file_tier(analysis: &CommandAnalysis, segment: &str) -> Option<RiskTier> {
    calls(analysis, segment)
        .filter_map(|call| call.write())
        .max()
}

/// Whether an argument or a variable makes the command run something else.
pub(super) fn starts_program(analysis: &CommandAnalysis, segment: &str) -> bool {
    calls(analysis, segment).any(|call| call.started_program() == Some(RiskTier::Destructive))
}

/// Whether every command behind a permission string has a form that only
/// lists or shows something, although its program can also change things.
pub(super) fn only_lists(analysis: &CommandAnalysis, segment: &str) -> bool {
    let mut calls = analysis
        .arguments_of(segment)
        .map(|command| {
            Call::read(command, analysis.variables()).is_some_and(|call| call.only_lists())
        })
        .peekable();
    calls.peek().is_some() && calls.all(|only_lists| only_lists)
}

fn calls<'a>(analysis: &'a CommandAnalysis, segment: &'a str) -> impl Iterator<Item = Call<'a>> {
    analysis
        .arguments_of(segment)
        .filter_map(|command| Call::read(command, analysis.variables()))
}

/// One simple command with its wrappers and redirects taken off.
#[derive(Debug)]
struct Call<'a> {
    /// Assignments and wrapper options in front of the program.
    prefix: Vec<&'a str>,
    program: &'a str,
    /// Found through `PATH`, not selected by a path such as `./tar`.
    by_name: bool,
    arguments: Vec<&'a str>,
    /// How each argument was written, in the same order.
    written: Vec<&'a Word>,
    /// The same for the words in front of the program.
    written_prefix: &'a [Word],
    inputs: Vec<&'a str>,
    /// Files that `>` and its variants write.
    outputs: Vec<&'a str>,
    variables: &'a Variables,
    /// `{name[index]}>file` stores a descriptor in an array element.
    indexes_descriptor: bool,
}

impl<'a> Call<'a> {
    fn read(command: &'a SimpleCommand, variables: &'a Variables) -> Option<Self> {
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        let index = effective_program_index(&words);
        let selected = words.get(index)?;
        let (written, inputs, outputs) = without_redirects(&command.words[index + 1..]);
        Some(Self {
            prefix: words[..index].to_vec(),
            program: match executable_basename(selected) {
                // It searches with `rg`, whose options can do more.
                "grep" if index > 0 && words[index - 1] == "rtk" => "rg",
                program => program,
            },
            by_name: !selected.contains('/'),
            arguments: written.iter().map(|word| word.text.as_str()).collect(),
            written,
            written_prefix: &command.words[..index],
            inputs,
            outputs,
            variables,
            indexes_descriptor: words.windows(2).any(|pair| {
                stores_in_element(pair[0]) && matches!(pair[1], "<" | ">" | ">>" | ">|")
            }),
        })
    }

    /// The program followed by its arguments, as [`path_operands`] expects.
    fn words(&self) -> Vec<&'a str> {
        std::iter::once(self.program)
            .chain(self.arguments.iter().copied())
            .collect()
    }

    fn has_option(&self, name: &str, shortest: usize) -> bool {
        self.arguments
            .iter()
            .any(|argument| is_long_option(argument, name, shortest))
    }

    /// Exact forms only: an unknown option, or an argument the shell puts
    /// together, leaves the usual tier in place.
    fn only_lists(&self) -> bool {
        // `xargs` adds arguments nobody has seen.
        let plain = self
            .prefix
            .iter()
            .all(|word| introduces_command(word) || is_env_assignment_word(word));
        let visible = self
            .written
            .iter()
            .all(|word| !(word.splits || word.expands || word.braces || word.globs));
        if !plain || !visible || !self.by_name {
            return false;
        }
        let is_operand = |argument: &&str| !argument.starts_with('-');
        match (self.program, self.arguments.as_slice()) {
            // `host:file` would start a remote shell.
            ("tar", [flags, archive]) => {
                let flags = flags.strip_prefix('-').unwrap_or(flags);
                flags.contains('t')
                    && flags.ends_with('f')
                    && flags.chars().all(|flag| "tvzjJf".contains(flag))
                    && is_operand(archive)
                    && !archive.contains(':')
            }
            ("unzip", ["-l" | "-v" | "-t", files @ ..]) | ("gzip", ["-l", files @ ..]) => {
                !files.is_empty() && files.iter().all(is_operand)
            }
            // `jobs -x`, `getconf -v` and macOS's `arch` start a program.
            ("jobs" | "arch", []) => true,
            ("getconf", [name]) => is_operand(name),
            // `-K` closes connections and `-D` writes a file.
            ("ss", flags) => flags.iter().all(|argument| {
                argument.strip_prefix('-').is_some_and(|cluster| {
                    cluster
                        .chars()
                        .all(|flag| "tulnpaexosimrwH46".contains(flag))
                })
            }),
            ("curl", arguments) => LoopbackRead::parse(arguments).is_some(),
            ("pip" | "pip3", ["list" | "freeze"]) => true,
            ("pip" | "pip3", ["show", names @ ..]) => names.iter().all(is_operand),
            ("git", arguments) => GitCall::read(arguments).is_some_and(|git| git.only_lists()),
            _ => false,
        }
    }

    /// Another program this command starts.
    fn started_program(&self) -> Option<RiskTier> {
        let overridden = self
            .prefix
            .iter()
            .any(|word| is_env_assignment_word(word) && !is_safe_env_assignment(word));
        if overridden || self.evaluates_operand() {
            return Some(RiskTier::Destructive);
        }
        let starts = match self.program {
            "sort" => self.has_option("--compress-program", 5),
            "rg" => self.has_option("--hostname-bin", 14),
            // Everything after `--` belongs to the test binary.
            "cargo" => self
                .arguments
                .iter()
                .take_while(|argument| **argument != "--")
                .any(|argument| is_long_option(argument, "--config", 8)),
            "go" => self.arguments.iter().any(|argument| {
                let name = argument.split('=').next().unwrap_or(argument);
                matches!(
                    name.trim_start_matches('-'),
                    "exec" | "toolexec" | "vettool"
                ) && name.starts_with('-')
            }),
            "npm" | "pnpm" | "yarn" | "bun" => self.has_option("--script-shell", 14),
            // These evaluate an array subscript, substitutions included, even
            // when single quotes kept the shell from doing so.
            "test" | "[" | "[[" | "printf" | "read" | "unset" => self
                .arguments
                .iter()
                .any(|argument| argument.contains("[$(") || argument.contains("[`")),
            "git" => return self.git_started_program(),
            "sed" => return SedCall::read(&self.arguments).tier,
            _ => false,
        };
        starts.then_some(RiskTier::Destructive)
    }

    /// An argument that may turn out to be an option, for programs with an
    /// option that starts another program or writes a file.
    fn hidden_option(&self) -> Option<RiskTier> {
        let has_such_option = matches!(
            self.program,
            "sort"
                | "rg"
                | "find"
                | "fd"
                | "git"
                | "sed"
                | "cargo"
                | "go"
                | "npm"
                | "pnpm"
                | "yarn"
                | "bun"
                | "tree"
                | "uniq"
                | "date"
                | "hostname"
                | "file"
        );
        if !has_such_option {
            return None;
        }
        let end = self.options_end();
        let options = self.written.iter().copied().take(end);
        let from_file_names = |word: &Word| {
            word.globs && !word.braces && !word.splits && !self.variables.holds_foreign_text(word)
        };
        let mut previous = "";
        let mut tier = None;
        for word in options.chain(self.written_prefix) {
            // The parts of `-$(…)` stand apart.
            let joined =
                matches!(previous, "-" | "--") && word.text.starts_with(SUBSTITUTION_PLACEHOLDER);
            previous = &word.text;
            if joined || self.variables.hides_option(word) {
                tier = tier.max(Some(if from_file_names(word) {
                    RiskTier::High
                } else {
                    RiskTier::Destructive
                }));
            }
        }
        if self.program == "sed" && self.has_foreign_script() {
            tier = Some(RiskTier::Destructive);
        }
        tier.max(self.takes_options_from_input(end).then_some(RiskTier::High))
    }

    /// Where the arguments that can be options end: at a `--` that is not the
    /// value of the option before it, as it is in `git grep -e -- $x`.
    fn options_end(&self) -> usize {
        const FLAGS: &[&str] = &[
            "--all",
            "--cached",
            "--follow",
            "--name-only",
            "--name-status",
            "--no-pager",
            "--numstat",
            "--oneline",
            "--patch",
            "--quiet",
            "--shortstat",
            "--staged",
            "--stat",
            "-l",
            "-p",
            "-q",
            "-u",
        ];
        let takes_no_value = |word: &str| {
            !word.starts_with('-')
                || word.contains('=')
                || is_plain_number(word)
                || FLAGS.contains(&word)
        };
        // `find` has no `--`.
        (0..self.arguments.len())
            .find(|&index| {
                self.arguments[index] == "--"
                    && self.program != "find"
                    && (index == 0 || takes_no_value(self.arguments[index - 1]))
            })
            .unwrap_or(self.arguments.len())
    }

    /// Whether `xargs` can pass an input line on as an option.
    fn takes_options_from_input(&self, options_end: usize) -> bool {
        if !self.prefix.contains(&"xargs") {
            return false;
        }
        let replaced = self.prefix.iter().find_map(|word| {
            let token = word
                .strip_prefix("-I")
                .or_else(|| word.strip_prefix("--replace="))?;
            Some(if token.is_empty() { "{}" } else { token })
        });
        match replaced {
            Some(token) => self.arguments[..options_end].iter().any(|word| {
                word.split_once(token).is_some_and(|(before, _)| {
                    before.is_empty() || (before.starts_with('-') && !before.contains('='))
                })
            }),
            None => options_end == self.arguments.len(),
        }
    }

    /// A `sed` script can run commands, so all of it has to be visible.
    fn has_foreign_script(&self) -> bool {
        let mut scripts = Vec::new();
        for (index, word) in self.written.iter().enumerate() {
            let text = word.text.as_str();
            if is_long_option(text, "--expression", 4)
                || (text.starts_with('-') && !text.starts_with("--") && text.contains('e'))
            {
                scripts.push(*word);
                scripts.extend(self.written.get(index + 1).copied());
            }
        }
        if scripts.is_empty() {
            let mut operands = self
                .written
                .iter()
                .copied()
                .filter(|word| !word.text.starts_with('-'));
            // The first operand can be the length that belongs to `-l`.
            if self.arguments.iter().any(|word| word.contains('l')) {
                scripts.extend(operands.by_ref().take(1));
            }
            scripts.extend(operands.next());
        }
        scripts
            .iter()
            .any(|word| self.variables.holds_foreign_text(word))
    }

    /// Whether file names in the workspace can take the place of a word that
    /// `test` or `printf` reads as an option.
    fn matches_option(&self, word: &Word) -> bool {
        word.globs && word.text.starts_with(['*', '?', '[', '-']) && {
            let end = word.text.trim_end_matches(['*', '?', ']', 'v', '-']);
            end.len() < word.text.len() || word.text.ends_with(['*', '?'])
        }
    }

    /// Builtins that evaluate an operand as an expression, or as the name of
    /// an array element. A value such as `a[$(command)]` then runs a command.
    fn evaluates_operand(&self) -> bool {
        let builds_name = |word: &str| !is_literal(word) || word.contains(['[', '{', '*', '?']);
        let names_variable = |word: &str| builds_name(word) || is_guarded_variable(word);
        let sets_variable = || {
            self.arguments
                .windows(2)
                .any(|pair| pair[0] == "-v" && names_variable(pair[1]))
        };
        let splits = || {
            self.written
                .iter()
                .any(|word| word.splits && !is_plain_number(&word.text))
        };
        self.indexes_descriptor
            || match self.program {
                // Unlike `[`, this compares expressions, not numbers.
                "[[" => {
                    sets_variable()
                        || self.arguments.iter().enumerate().any(|(index, word)| {
                            matches!(*word, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge")
                                && [index.checked_sub(1), Some(index + 1)]
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|side| self.arguments.get(side))
                                    .any(|operand| !is_plain_number(operand))
                        })
                }
                // Without quotes a value can bring its own `-v name`.
                "test" | "[" => {
                    sets_variable()
                        || splits()
                        || self.written.iter().any(|word| {
                            self.matches_option(word) || word.braces && word.text.contains(',')
                        })
                        || !test_operators_are_literal(&self.arguments)
                }
                // The first word can be `-vname`, whole or in part.
                "printf" => {
                    sets_variable()
                        || self.arguments.first().is_some_and(|first| {
                            first.starts_with(['$', '_']) && !is_literal(first)
                                || first.starts_with('-') && builds_name(first)
                                || first.strip_prefix("-v").is_some_and(names_variable)
                        })
                        || self.written.first().is_some_and(|first| {
                            self.matches_option(first)
                                || first.braces && first.text.starts_with('{')
                        })
                }
                "read" => {
                    self.arguments.iter().any(|word| names_variable(word))
                        // `-raNAME` joins the option and the name.
                        || short_option(&self.arguments, 'a', "dinNptu")
                            .is_some_and(names_variable)
                }
                "for" => self
                    .arguments
                    .first()
                    .is_some_and(|name| is_guarded_variable(name)),
                _ => false,
            }
    }

    fn git_started_program(&self) -> Option<RiskTier> {
        let git = GitCall::read(&self.arguments)?;
        let has_option = |name, shortest| {
            git.rest
                .iter()
                .any(|arg| is_long_option(arg, name, shortest))
        };
        let has_word = |words: &[&str]| git.rest.iter().any(|arg| words.contains(arg));
        let tier = match git.subcommand {
            "grep"
                if has_option("--open-files-in-pager", 4)
                    || short_option(&git.rest, 'O', "efmABC").is_some() =>
            {
                Some(RiskTier::Destructive)
            }
            "rebase"
                if has_option("--exec", 4) || short_option(&git.rest, 'x', "sXC").is_some() =>
            {
                Some(RiskTier::Destructive)
            }
            // Runs the diff programs the configuration names.
            "log" | "show" | "whatchanged" if has_option("--ext-diff", 4) => Some(RiskTier::High),
            // Later commands, even `git status`, would start this program.
            "config"
                if !has_word(&["--get", "--get-all", "--get-regexp", "--list", "-l", "get"])
                    && git
                        .rest
                        .windows(2)
                        .any(|pair| git_setting_starts_program(pair[0], pair[1])) =>
            {
                Some(RiskTier::High)
            }
            _ => None,
        };
        git.tier.max(tier)
    }

    /// A file that an option or a script writes.
    fn write(&self) -> Option<RiskTier> {
        let words = self.words();
        let target = self.option_target(&words);
        if target.is_some() {
            return target.and_then(dangerous_redirect_target);
        }
        let tier = match self.program {
            "file" if has_flag(&words, 'C', "compile") => RiskTier::Medium,
            // The clock and the host name belong to the whole computer.
            "date" if self.has_option("--set", 4) => RiskTier::High,
            "date" if short_option(&self.arguments, 's', "dfrI").is_some() => RiskTier::High,
            "hostname"
                if self
                    .arguments
                    .iter()
                    .any(|argument| !argument.starts_with('-') || *argument == "-F") =>
            {
                RiskTier::High
            }
            "go" if self.arguments.first() == Some(&"env")
                && self
                    .arguments
                    .iter()
                    .any(|argument| matches!(*argument, "-w" | "-u")) =>
            {
                RiskTier::High
            }
            "git" => return GitCall::read(&self.arguments)?.write(),
            "sed" => return SedCall::read(&self.arguments).written,
            _ => return None,
        };
        Some(tier)
    }

    /// The file an option or a second operand names as the output.
    fn option_target(&self, words: &[&'a str]) -> Option<&'a str> {
        match self.program {
            "sort" => option_value(&self.arguments, 'o', "kStT", "--output"),
            "tree" => option_value(&self.arguments, 'o', "LIP", "--output"),
            "uniq" => path_operands(
                words,
                &['f', 's', 'w'],
                &["skip-fields", "skip-chars", "check-chars"],
            )
            .get(1)
            .copied(),
            _ => None,
        }
    }

    /// Whether the first operand is a search text or a script, not a file.
    fn starts_with_pattern(&self) -> bool {
        matches!(
            self.program,
            "grep" | "egrep" | "fgrep" | "rg" | "sed" | "jq" | "fd"
        ) && !self.arguments.iter().any(|argument| {
            matches!(*argument, "--files" | "--from-file")
                || ["--regexp", "--file", "--expression"]
                    .iter()
                    .any(|option| argument.starts_with(option))
                || (argument.starts_with('-')
                    && !argument.starts_with("--")
                    && argument.contains(['e', 'f']))
        })
    }

    /// Credentials that would end up in the conversation.
    fn secret_read(&self) -> Option<RiskTier> {
        let reads = match self.program {
            "echo" | "printf" => self.arguments.iter().any(|word| prints_secret(word)),
            // The BSD form of `ps e` adds every process's environment.
            "ps" => self.arguments.first().is_some_and(|flags| {
                flags.contains('e') && flags.chars().all(|flag| "aAcefhjlmrSTuvwxX".contains(flag))
            }),
            "git" => GitCall::read(&self.arguments).is_some_and(|git| git.reads_secret()),
            "sed" => SedCall::read(&self.arguments).reads_secret,
            // The copy would no longer look like credentials.
            "cp" | "mv" | "ln" => self.arguments.iter().any(|word| names_credentials(word)),
            // A filter such as `.api.key` is no path.
            "jq" => self.arguments.iter().any(|word| {
                names_credentials(word)
                    && (word.contains('/') || word.starts_with(".env") || !word.starts_with('.'))
            }),
            "diff" | "cmp" | "comm" | "paste" | "join" | "column" | "tac" | "rev" | "fold"
            | "fmt" | "expand" | "unexpand" | "zcat" => {
                self.arguments.iter().any(|word| names_credentials(word))
            }
            program if stream_arguments(program).is_some() => {
                self.arguments.iter().any(|word| names_credentials(word))
            }
            _ => false,
        };
        (reads || self.inputs.iter().any(|input| names_credentials(input)))
            .then_some(RiskTier::High)
    }
}

/// The parts of one simple command that name files, for checks that look at
/// the file system.
#[derive(Debug)]
pub(in crate::tool) struct Operation<'a> {
    /// Wrappers in front of the program, with their options.
    pub(in crate::tool) prefix: Vec<&'a str>,
    pub(in crate::tool) program: &'a str,
    pub(in crate::tool) arguments: Vec<&'a str>,
    /// Files and folders the command creates, changes or removes.
    pub(in crate::tool) writes: Vec<String>,
    /// Files whose text the command can show.
    pub(in crate::tool) reads: Vec<&'a str>,
}

impl<'a> Operation<'a> {
    pub(in crate::tool) fn read(
        analysis: &'a CommandAnalysis,
        command: &'a SimpleCommand,
    ) -> Option<Self> {
        let call = Call::read(command, analysis.variables())?;
        let words = call.words();
        let mut writes = call.outputs.clone();
        writes.extend(call.option_target(&words));
        writes.extend(file_write_targets(call.program, &words));
        if call.program == "git" {
            writes.extend(GitCall::read(&call.arguments).and_then(|git| git.new_folder()));
        }
        let mut writes: Vec<String> = writes.into_iter().map(str::to_owned).collect();
        if call.program == "sed" {
            writes.extend(SedCall::read(&call.arguments).outputs);
        }
        let mut reads = call.inputs.clone();
        if shows_files(call.program) {
            reads.extend(
                call.arguments
                    .iter()
                    .copied()
                    .filter(|argument| !argument.starts_with('-'))
                    .skip(usize::from(call.starts_with_pattern())),
            );
        }
        Some(Self {
            prefix: call.prefix,
            program: call.program,
            arguments: call.arguments,
            writes,
            reads,
        })
    }

    /// The name `git checkout <name>` switches to, or the file it restores.
    pub(in crate::tool) fn checked_out_name(&self) -> Option<&'a str> {
        let git = (self.program == "git")
            .then(|| GitCall::read(&self.arguments))
            .flatten()
            .filter(|git| git.subcommand == "checkout")?;
        checked_out_name(&git.rest)
    }
}

/// The request a `curl` command makes to a server on this computer, if it does
/// nothing else.
pub(in crate::tool) fn loopback_read(analysis: &CommandAnalysis) -> Option<LoopbackRead> {
    let [command] = analysis.simple_commands() else {
        return None;
    };
    let call = Call::read(command, analysis.variables())?;
    (call.program == "curl"
        && command.assignments.is_empty()
        && call.prefix.is_empty()
        && call.inputs.is_empty()
        && call.outputs.is_empty()
        && call.only_lists())
    .then(|| LoopbackRead::parse(&call.arguments))
    .flatten()
}

/// Programs that print what is in the files they are given.
fn shows_files(program: &str) -> bool {
    stream_arguments(program).is_some()
        || matches!(
            program,
            "find"
                | "fd"
                | "sed"
                | "diff"
                | "cmp"
                | "comm"
                | "column"
                | "paste"
                | "join"
                | "tac"
                | "rev"
                | "fold"
                | "fmt"
                | "expand"
                | "unexpand"
                | "zcat"
        )
}

/// Split redirects off, returning the files that are read and written. A
/// quoted `>` is an ordinary argument, as in `sort -t '>' -u`.
fn without_redirects(words: &[Word]) -> (Vec<&Word>, Vec<&str>, Vec<&str>) {
    let (mut arguments, mut inputs) = (Vec::<&Word>::new(), Vec::new());
    let mut outputs = Vec::new();
    let mut index = 0;
    while let Some(word) = words.get(index) {
        let operator = if word.quoted { "" } else { word.text.as_str() };
        match (operator, words.get(index + 1)) {
            ("<", Some(target)) => {
                inputs.push(target.text.as_str());
                index += 2;
            }
            (">" | ">>" | ">|", Some(target)) => {
                // `2>&1` is four words.
                let duplicates = !target.quoted && target.text == "&";
                let file = if duplicates {
                    words
                        .get(index + 2)
                        .filter(|word| !is_descriptor(&word.text))
                } else {
                    Some(target)
                };
                outputs.extend(file.map(|word| word.text.as_str()));
                index += if duplicates { 3 } else { 2 };
                if arguments
                    .last()
                    .is_some_and(|last| matches!(last.text.as_str(), "0" | "1" | "2"))
                {
                    arguments.pop();
                }
            }
            _ => {
                arguments.push(word);
                index += 1;
            }
        }
    }
    (arguments, inputs, outputs)
}

/// `--name`, `--name=value` or an abbreviation of at least `shortest` bytes.
fn is_long_option(argument: &str, name: &str, shortest: usize) -> bool {
    let given = argument.split('=').next().unwrap_or(argument);
    given.len() >= shortest && name.starts_with(given)
}

/// The value attached to a short option, alone or at the end of a cluster.
/// `valued` lists the options that take the rest of a cluster themselves.
fn short_option<'a>(arguments: &[&'a str], name: char, valued: &str) -> Option<&'a str> {
    arguments.iter().find_map(|argument| {
        let cluster = argument.strip_prefix('-')?;
        if cluster.starts_with('-') {
            return None;
        }
        let (index, found) = cluster
            .char_indices()
            .find(|(_, option)| *option == name || valued.contains(*option))?;
        (found == name).then(|| &cluster[index + found.len_utf8()..])
    })
}

/// The value of an option that names a file.
fn option_value<'a>(
    arguments: &[&'a str],
    short: char,
    valued: &str,
    long: &str,
) -> Option<&'a str> {
    arguments.iter().enumerate().find_map(|(index, argument)| {
        let next = || arguments.get(index + 1).copied();
        if is_long_option(argument, long, 3) {
            return match argument.split_once('=') {
                Some((_, value)) => Some(value),
                None => next(),
            };
        }
        match short_option(&[*argument], short, valued)? {
            "" => next(),
            value => Some(value),
        }
    })
}

/// Whether text printed by the shell expands a variable that holds a secret.
/// `${NAME:+set}` and `${#NAME}` only tell whether it is there.
fn prints_secret(word: &str) -> bool {
    word.split('$').skip(1).any(|expansion| {
        let braced = expansion.strip_prefix('{');
        let name = braced.unwrap_or(expansion);
        let end = name
            .find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .unwrap_or(name.len());
        let (name, rest) = name.split_at(end);
        let only_tests = braced.is_some() && (rest.starts_with(":+") || rest.starts_with('+'));
        // Lowercase names are loop variables such as `$token`.
        !only_tests
            && name.chars().any(|ch| ch.is_ascii_uppercase())
            && is_secret_environment_name(name)
    })
}

/// Whether a word ends like `{name[index]}`. A list such as `{a,b[1]}` has a
/// comma before the index.
fn stores_in_element(word: &str) -> bool {
    word.ends_with("]}")
        && word
            .split('[')
            .next()
            .is_some_and(|name| !name.contains(','))
}

/// Whether a word is written out, without any expansion.
fn is_literal(word: &str) -> bool {
    !word.contains('$') && !word.contains(SUBSTITUTION_PLACEHOLDER)
}

/// Whether `[` finds its operators written out. In `[ "$a" "$b" ]` the first
/// value could be `-v`, which evaluates the second.
fn test_operators_are_literal(arguments: &[&str]) -> bool {
    let arguments = match arguments {
        [arguments @ .., "]"] => arguments,
        arguments => arguments,
    };
    arguments
        .split(|word| matches!(*word, "-a" | "-o"))
        .all(|condition| {
            let start = condition.iter().take_while(|word| **word == "!").count();
            match &condition[start..] {
                [] | [_] => true,
                [operator, _] | [_, operator, _] => is_literal(operator),
                words => words.iter().all(|word| is_literal(word)),
            }
        })
}

/// Digits, or an expansion the shell itself fills with a number.
fn is_plain_number(word: &str) -> bool {
    let digits = word.strip_prefix('-').unwrap_or(word);
    let counts = word
        .strip_prefix("${#")
        .and_then(|name| name.strip_suffix('}'))
        .is_some_and(|name| {
            let name = name.strip_suffix("[@]").unwrap_or(name);
            name.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        });
    counts
        || matches!(word, "$?" | "$#" | "$$" | "$!")
        || (!digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()))
}

/// A Git command split at its subcommand.
#[derive(Debug)]
struct GitCall<'a> {
    /// What the options in front of the subcommand call for.
    tier: Option<RiskTier>,
    /// No option chooses another repository or changes a setting.
    unmodified: bool,
    subcommand: &'a str,
    rest: Vec<&'a str>,
}

impl<'a> GitCall<'a> {
    fn read(arguments: &[&'a str]) -> Option<Self> {
        let mut tier = None;
        let mut index = 0;
        loop {
            let argument = *arguments.get(index)?;
            let next = arguments.get(index + 1).copied();
            index += 1;
            let found = match argument {
                "-c" => {
                    index += 1;
                    let setting = next?;
                    let (key, value) = setting.split_once('=').unwrap_or((setting, "true"));
                    git_setting_starts_program(key, value).then_some(RiskTier::Destructive)
                }
                "-C" | "--namespace" => {
                    index += 1;
                    None
                }
                // Another repository brings its own configuration.
                "--git-dir" | "--work-tree" => {
                    index += 1;
                    (!is_workspace_path(next?)).then_some(RiskTier::High)
                }
                _ if argument.starts_with("--config-env")
                    || argument.starts_with("--exec-path=") =>
                {
                    Some(RiskTier::Destructive)
                }
                _ if argument.starts_with("--git-dir=") || argument.starts_with("--work-tree=") => {
                    argument
                        .split_once('=')
                        .is_some_and(|(_, path)| !is_workspace_path(path))
                        .then_some(RiskTier::High)
                }
                _ if argument.starts_with('-') => None,
                subcommand => {
                    return Some(Self {
                        tier,
                        unmodified: matches!(arguments[..index - 1], [] | ["--no-pager"]),
                        subcommand,
                        rest: arguments[index..].to_vec(),
                    });
                }
            };
            tier = tier.max(found);
        }
    }

    fn only_lists(&self) -> bool {
        let known = |flags: &[&str], prefixes: &[&str]| {
            self.rest.iter().all(|argument| {
                !argument.starts_with('-')
                    || flags.contains(argument)
                    || prefixes.iter().any(|prefix| argument.starts_with(prefix))
            })
        };
        let has = |flags: &[&str]| self.rest.iter().any(|argument| flags.contains(argument));
        let operands = self
            .rest
            .iter()
            .filter(|argument| !argument.starts_with('-'))
            .count();
        const REF_FILTERS: &[&str] = &[
            "--contains",
            "--no-contains",
            "--merged",
            "--no-merged",
            "--points-at",
        ];
        if !self.unmodified {
            return false;
        }
        match self.subcommand {
            "show-ref" | "for-each-ref" | "check-ignore" | "check-attr" | "version" => true,
            "diff-tree" | "diff-index" | "diff-files" => !self.rest.iter().any(|argument| {
                is_long_option(argument, "--output", 4) || is_long_option(argument, "--ext-diff", 4)
            }),
            // A second name would move the ref.
            "symbolic-ref" => operands == 1 && known(&["--short", "-q", "--quiet"], &[]),
            // A second word would be the new value.
            "config" => {
                operands == 1
                    && self.rest.first() != Some(&"edit")
                    && known(
                        &[
                            "--global",
                            "--local",
                            "--system",
                            "--show-origin",
                            "--show-scope",
                        ],
                        &[],
                    )
            }
            "branch" => {
                (has(&["--list", "-l", "--show-current"]) || has(REF_FILTERS))
                    && known(
                        &[
                            REF_FILTERS,
                            &["--list", "-l", "--show-current", "-r", "-a", "-v", "-vv"],
                        ]
                        .concat(),
                        &["--sort=", "--format="],
                    )
            }
            "tag" => {
                (has(&["--list", "-l"]) || has(REF_FILTERS))
                    && known(
                        &[REF_FILTERS, &["--list", "-l", "-n"]].concat(),
                        &["--sort=", "--format="],
                    )
            }
            "rev-list" => known(
                &[
                    "--count",
                    "--all",
                    "--oneline",
                    "--left-right",
                    "--cherry-pick",
                    "--no-merges",
                    "--merges",
                    "--first-parent",
                    "--reverse",
                    "--",
                ],
                &["--max-count=", "--skip=", "--since=", "--until="],
            ),
            "remote" => matches!(self.rest.as_slice(), ["get-url", name] if !name.starts_with('-')),
            "notes" => matches!(self.rest.as_slice(), ["list", ..]),
            "bisect" => self.rest == ["log"],
            "submodule" => self.rest == ["status"],
            _ => false,
        }
    }

    fn write(&self) -> Option<RiskTier> {
        let has = |name, shortest| {
            self.rest
                .iter()
                .any(|argument| is_long_option(argument, name, shortest))
        };
        match self.subcommand {
            "diff" | "log" | "show" | "whatchanged" if has("--output", 4) => Some(RiskTier::High),
            // The only record of commits no branch points at.
            "reflog"
                if matches!(
                    self.rest.first().copied(),
                    Some("expire" | "delete" | "drop")
                ) =>
            {
                Some(RiskTier::Destructive)
            }
            "worktree"
                if self.rest.first() == Some(&"remove") && has_flag(&self.rest, 'f', "force") =>
            {
                Some(RiskTier::Destructive)
            }
            "switch" if has("--discard-changes", 5) => Some(RiskTier::Destructive),
            "branch" if has("--edit-description", 4) || has("--unset-upstream", 4) => {
                Some(RiskTier::Medium)
            }
            _ => None,
        }
    }

    /// The folder a new checkout or repository goes to.
    fn new_folder(&self) -> Option<&'a str> {
        let words: Vec<&'a str> = match (self.subcommand, self.rest.as_slice()) {
            ("worktree", ["add", rest @ ..]) => {
                std::iter::once("add").chain(rest.iter().copied()).collect()
            }
            ("worktree", ["move", _, folder, ..]) => return Some(folder),
            ("init", rest) => std::iter::once("init")
                .chain(rest.iter().copied())
                .collect(),
            _ => return None,
        };
        path_operands(
            &words,
            &['b', 'B'],
            &["reason", "initial-branch", "template", "separate-git-dir"],
        )
        .first()
        .copied()
    }

    /// Settings that hold a token or a password.
    fn names_secret_setting(&self) -> bool {
        self.subcommand == "config"
            && self.rest.iter().any(|argument| {
                let name = argument.to_ascii_lowercase();
                ["extraheader", "token", "password", "secret"]
                    .iter()
                    .any(|part| name.contains(part))
            })
    }

    fn reads_secret(&self) -> bool {
        if self.names_secret_setting() {
            return true;
        }
        let shows_content = match self.subcommand {
            "show" | "diff" | "blame" | "cat-file" | "grep" => true,
            "log" => self
                .rest
                .iter()
                .any(|argument| matches!(*argument, "-p" | "-u" | "--patch")),
            _ => false,
        };
        // These two read any file, not only what the repository holds.
        let outside = self.rest.iter().any(|argument| {
            is_long_option(argument, "--no-index", 7) || is_long_option(argument, "--contents", 6)
        });
        // `HEAD:.env` names a file inside a revision.
        shows_content
            && self
                .rest
                .iter()
                .flat_map(|argument| argument.split([':', '=']))
                .any(|part| names_credentials(part) || (outside && looks_like_sensitive_path(part)))
    }
}

/// Git settings whose value Git runs as a program or reads more settings from.
fn git_setting_starts_program(key: &str, value: &str) -> bool {
    const NAMES: &[&str] = &[
        "core.pager",
        "core.editor",
        "core.fsmonitor",
        "core.hookspath",
        "core.sshcommand",
        "core.askpass",
        "core.gitproxy",
        "core.alternaterefscommand",
        "sequence.editor",
        "diff.external",
        "interactive.difffilter",
        "include.path",
        "uploadpack.packobjectshook",
    ];
    const SECTIONS: &[&str] = &["alias.", "pager.", "includeif.", "filter."];
    const ENDINGS: &[&str] = &[
        ".command",
        ".cmd",
        ".textconv",
        ".driver",
        ".program",
        ".helper",
        ".uploadpack",
        ".receivepack",
        ".vcs",
    ];
    let key = key.to_ascii_lowercase();
    !is_inert_helper(value)
        && (NAMES.contains(&key.as_str())
            || SECTIONS.iter().any(|section| key.starts_with(section))
            || (key.contains('.') && ENDINGS.iter().any(|ending| key.ends_with(ending))))
}

/// What the scripts and files of a `sed` call amount to.
#[derive(Debug, Default)]
struct SedCall {
    tier: Option<RiskTier>,
    written: Option<RiskTier>,
    /// The files behind `written`.
    outputs: Vec<String>,
    reads_secret: bool,
}

impl SedCall {
    fn read(arguments: &[&str]) -> Self {
        let mut scripts = Vec::new();
        let mut operands = Vec::new();
        let mut call = Self::default();
        let mut index = 0;
        while let Some(argument) = arguments.get(index).copied() {
            index += 1;
            let is_script = is_long_option(argument, "--expression", 4);
            if is_script || is_long_option(argument, "--file", 4) {
                let value = match argument.split_once('=') {
                    Some((_, value)) => value,
                    None => {
                        index += 1;
                        arguments.get(index - 1).copied().unwrap_or_default()
                    }
                };
                scripts.push(is_script.then_some(value));
            } else if argument.starts_with("--") || argument == "-" || !argument.starts_with('-') {
                if !argument.starts_with("--") {
                    operands.push(argument);
                }
            } else {
                let options = &argument[1..];
                // `-i` takes the rest of its cluster as a suffix.
                let Some((at, option)) = options
                    .char_indices()
                    .find(|(_, option)| matches!(option, 'e' | 'f' | 'l' | 'i'))
                else {
                    continue;
                };
                if option == 'i' {
                    continue;
                }
                let mut value = &options[at + 1..];
                if value.is_empty() {
                    value = arguments.get(index).copied().unwrap_or_default();
                    index += 1;
                }
                match option {
                    'e' => scripts.push(Some(value)),
                    'f' => scripts.push(None),
                    _ => {}
                }
            }
        }
        if scripts.is_empty() && !operands.is_empty() {
            scripts.push(Some(operands.remove(0)));
        }
        for script in scripts {
            match script.map(|script| SedScript::new(script).run(&mut call)) {
                Some(Some(())) => {}
                // A script file, or a script this reader does not follow.
                Some(None) | None => call.tier = call.tier.max(Some(RiskTier::High)),
            }
        }
        call.reads_secret |= operands.iter().any(|operand| names_credentials(operand));
        call
    }
}

/// Walks a `sed` script command by command.
#[derive(Debug)]
struct SedScript<'a> {
    rest: &'a str,
}

impl<'a> SedScript<'a> {
    fn new(script: &'a str) -> Self {
        Self { rest: script }
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.rest.chars().next()?;
        self.rest = &self.rest[ch.len_utf8()..];
        Some(ch)
    }

    /// Record what each command does, or `None` when the script is unclear.
    fn run(&mut self, call: &mut SedCall) -> Option<()> {
        loop {
            self.skip_address()?;
            let Some(command) = self.next() else {
                return Some(());
            };
            match command {
                's' => {
                    let delimiter = self.next()?;
                    self.skip_pattern(delimiter)?;
                    self.skip_text(delimiter)?;
                    self.substitute_flags(call);
                }
                'y' => {
                    let delimiter = self.next()?;
                    self.skip_text(delimiter)?;
                    self.skip_text(delimiter)?;
                }
                'e' => call.tier = Some(RiskTier::Destructive),
                'w' | 'W' => self.write(call),
                'r' | 'R' => {
                    let path = self.line();
                    call.reads_secret |= names_credentials(path.trim());
                }
                'a' | 'i' | 'c' => self.skip_added_text(),
                'b' | 't' | 'T' | ':' => {
                    let end = self.rest.find([';', '\n', '}']).unwrap_or(self.rest.len());
                    self.rest = &self.rest[end..];
                }
                '#' => {
                    self.line();
                }
                '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'l' | 'n' | 'N' | 'p' | 'P' | 'q'
                | 'Q' | 'x' | 'z' | 'F' | 'v' => {}
                _ => return None,
            }
        }
    }

    /// Skip separators, blocks and line selection up to the next command.
    fn skip_address(&mut self) -> Option<()> {
        while let Some(ch) = self.rest.chars().next() {
            // A line number from `$(…)`, whose command is judged on its own.
            if let Some((_, rest)) = strip_placeholder(self.rest) {
                self.rest = rest;
                continue;
            }
            match ch {
                '$' => {
                    self.next();
                    self.skip_variable();
                }
                '/' => {
                    self.next();
                    self.skip_pattern('/')?;
                    self.skip_pattern_flags();
                }
                '\\' => {
                    self.next();
                    let delimiter = self.next()?;
                    self.skip_pattern(delimiter)?;
                    self.skip_pattern_flags();
                }
                ';' | '{' | '}' | ',' | '~' | '+' | '!' => {
                    self.next();
                }
                _ if ch.is_ascii_digit() || ch.is_whitespace() => {
                    self.next();
                }
                _ => break,
            }
        }
        Some(())
    }

    /// `"${start},${end}p"`: a shell variable that holds a line number. One
    /// letter is left alone, since `$p` prints the last line.
    fn skip_variable(&mut self) {
        let braced = self.rest.strip_prefix('{');
        let name = braced.unwrap_or(self.rest);
        let end = name
            .find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .unwrap_or(name.len());
        let after = &name[end..];
        match braced {
            Some(_) if end > 1 && after.starts_with('}') => self.rest = &after[1..],
            None if end > 1 && after.starts_with(',') => self.rest = after,
            _ => {}
        }
    }

    fn skip_pattern_flags(&mut self) {
        self.rest = self.rest.trim_start_matches(['I', 'M']);
    }

    /// Skip a regular expression, in which `[/]` does not end it.
    fn skip_pattern(&mut self, delimiter: char) -> Option<()> {
        loop {
            match self.next()? {
                ch if ch == delimiter => return Some(()),
                '\\' => {
                    self.next()?;
                }
                '[' => {
                    self.rest = self.rest.strip_prefix('^').unwrap_or(self.rest);
                    self.rest = self.rest.strip_prefix(']').unwrap_or(self.rest);
                    self.rest = &self.rest[self.rest.find(']')? + 1..];
                }
                _ => {}
            }
        }
    }

    fn skip_text(&mut self, delimiter: char) -> Option<()> {
        loop {
            match self.next()? {
                ch if ch == delimiter => return Some(()),
                '\\' => {
                    self.next()?;
                }
                _ => {}
            }
        }
    }

    fn substitute_flags(&mut self, call: &mut SedCall) {
        while let Some(flag) = self.rest.chars().next() {
            match flag {
                'g' | 'p' | 'i' | 'I' | 'm' | 'M' | '0'..='9' => {
                    self.next();
                }
                'e' => {
                    self.next();
                    call.tier = Some(RiskTier::Destructive);
                }
                'w' => {
                    self.next();
                    self.write(call);
                    return;
                }
                _ => return,
            }
        }
    }

    fn write(&mut self, call: &mut SedCall) {
        let target = self.line().trim();
        call.written = call.written.max(dangerous_redirect_target(target));
        call.outputs.push(target.to_owned());
    }

    /// Text for `a`, `i` and `c` ends at a line break without a backslash.
    fn skip_added_text(&mut self) {
        while self.line().ends_with('\\') {}
    }

    /// Take the rest of the line.
    fn line(&mut self) -> &'a str {
        let (line, rest) = self.rest.split_once('\n').unwrap_or((self.rest, ""));
        self.rest = rest;
        line
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::bash::command::analyze_command;
    use super::super::{RiskTier, bash_writes_files, classify_bash, floor_reason};

    fn tier(command: &str) -> RiskTier {
        classify_bash(&analyze_command(command))
    }

    fn assert_all(expected: RiskTier, commands: &[&str]) {
        for command in commands {
            assert_eq!(tier(command), expected, "{command}");
        }
    }

    #[test]
    fn options_that_start_a_program_always_ask() {
        assert_all(
            RiskTier::Destructive,
            &[
                "sort --compress-program=./x list",
                "sort --comp ./x list",
                "rg --hostname-bin ./x foo",
                "cargo check --config 'build.rustc-wrapper=\"./x\"'",
                "cargo test --config=x.toml",
                "go test -exec ./x ./...",
                "go build -toolexec=./x",
                "go vet -vettool=./x",
                "npm run build --script-shell=./x",
                "echo ${name@P}",
                "for ((i=0; i<x; i++)); do echo $i; done",
                "[ 'a[$(rm -rf x)]' -eq 0 ]",
                "printf -v 'a[$(rm -rf x)]' y",
                "git status && sort --compress-program=./x list",
                "echo \"$(sort --compress-program=./x list)\"",
            ],
        );
        // The same words are harmless elsewhere.
        assert_all(RiskTier::Low, &["cargo test -- --config", "go test ./..."]);
        assert_all(
            RiskTier::ReadOnly,
            &[
                "rg --hidden foo",
                "[ \"${a[0]}\" -eq 0 ]",
                "rg -- '-exec' src",
            ],
        );
    }

    #[test]
    fn variables_that_start_a_program_always_ask() {
        assert_all(
            RiskTier::Destructive,
            &[
                "GIT_EXTERNAL_DIFF=./x git diff",
                "GIT_PAGER=./x git log",
                "GIT_PAGER='cat ; id' git log",
                "env GIT_PAGER='cat ls ; id' git log",
                "PAGER=./x git log",
                "BASH_ENV=./x ls",
                "GIT_SSH_COMMAND='sh -c id' git fetch",
                "GIT_CONFIG_COUNT=2 git status",
                "RIPGREP_CONFIG_PATH=x rg foo",
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=./x cargo test",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "GIT_PAGER=cat git log",
                "PAGER= git log",
                "GIT_CONFIG_GLOBAL=/dev/null git status",
            ],
        );
        assert_eq!(tier("GIT_EDITOR=true git rebase --continue"), RiskTier::Low);
        assert_eq!(tier("RUSTFLAGS='-D warnings' cargo test"), RiskTier::Low);
    }

    #[test]
    fn git_arguments_are_judged_by_what_git_does_with_them() {
        assert_all(
            RiskTier::Destructive,
            &[
                "git -c core.pager='sh -c id' log",
                "git -c core.pager='cat log ; id' log",
                "git -c diff.external=./x diff",
                "git -c core.fsmonitor=./x status",
                "git --exec-path=. status",
                "git grep -O'sh -c id' foo",
                "git grep -nO./x foo",
                "git grep --open-files-in-pager=./x foo",
                "git rebase --exec 'rm x' main",
                "git rebase -x 'rm x' main",
                "git reflog expire --all",
                "git worktree remove --force ../x",
                "git switch --discard-changes main",
            ],
        );
        assert_all(
            RiskTier::High,
            &[
                "git --git-dir=/tmp/other status",
                "git --work-tree ../other status",
                "git log --ext-diff",
                "git diff --outpu src/main.rs",
                "git config core.hooksPath ./x",
                "git config --global alias.st '!id'",
                "git pull --upload-pack=./x origin",
                "git show HEAD:.env",
                "git diff --no-index /etc/passwd /dev/null",
                "git blame --contents /etc/shadow x",
                "git log -p -- .env",
            ],
        );
        assert_all(RiskTier::Medium, &["git branch --edit-description"]);
        assert_all(RiskTier::Medium, &["git config pull.rebase true"]);
        assert_all(
            RiskTier::ReadOnly,
            &[
                "git -c core.pager=cat log",
                "git -c color.ui=always diff",
                "git --git-dir=.git status",
                "git -C sub status",
                "git grep -o foo",
                "git grep -n -e TODO src",
                "git log --oneline -- .env",
                "git show HEAD:src/main.rs",
                "git diff --output-indicator-new=x",
                "git config --get core.pager",
                "git reflog",
            ],
        );
    }

    #[test]
    fn options_that_write_a_file_rate_the_file() {
        assert_all(
            RiskTier::Medium,
            &[
                "sort -o out in",
                "sort -uoout in",
                "sort --out=out in",
                "sort -t '>' -o out in",
                "tree -o out",
                "uniq in out",
                "uniq -f 1 in out",
                "file -C -m magic",
                "sed -n '/a/w out' in",
            ],
        );
        assert_all(
            RiskTier::High,
            &[
                "sort -o ~/.bashrc in",
                "uniq in /opt/out",
                "tree -o /opt/out",
                "sed 's/a/b/w /opt/out' in",
                "find . -fprint out",
                "find . -fls out",
                "date -s 2020-01-01",
                "hostname other",
                "go env -w GOFLAGS=x",
                "echo x > .git/hooks/pre-commit",
                "cp x .git/hooks/pre-commit",
                "echo x >> .git/config",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "sort -k2 -t o in",
                "sort -u in 2>/dev/null",
                "git diff --name-only | sort -u",
                "uniq -c in",
                "uniq -f 1 in",
                "uniq -c in 2>&1",
                "tree -L 2 src",
                "date +%s",
                "date -d '2 days ago' +%F",
                "date -Iseconds",
                "hostname",
                "hostname 2>/dev/null",
                "go env GOPATH",
            ],
        );
        assert_all(RiskTier::Medium, &["echo x > .github/note"]);
        assert!(bash_writes_files(&analyze_command("ls | sort -o out")));
        assert!(!bash_writes_files(&analyze_command("ls | sort")));
    }

    #[test]
    fn sed_scripts_are_followed_command_by_command() {
        assert_all(
            RiskTier::Destructive,
            &[
                "sed -n '1e rm -rf x' in",
                "sed 's/a/b/e' in",
                "sed 's/a/b/ge' in",
                // Single quotes keep this from being a variable.
                "sed '$eid x' in",
                "sed '1p ; e id' in",
                "sed -e p -e '/x/I e id' in",
                "sed -n '/[/]/{p;e id\n}' in",
                "sed -i.bak '1e id' in",
                "sed 'a text\ne id' in",
            ],
        );
        assert_all(RiskTier::High, &["sed -f script in", "sed 's/a' in"]);
        assert_all(RiskTier::High, &["sed -n p .env", "sed 'r .env' in"]);
        assert_all(
            RiskTier::ReadOnly,
            &[
                "sed -n '1,20p' in",
                "sed -n '/pattern/,/end/p' in",
                "sed -n '/we e/p' in",
                "sed 's/we/e w/g' in",
                "sed 's|a|b|;s,c,d,' in",
                "sed -E 's/(a|b)[/]/\\1/g; /^$/d' in",
                "sed '$!N;$!D' in",
                "sed '$d' in",
                "sed -e ':a' -e 'N;$!ba' -e 's/\\n/ /g' in",
                "sed '/x/a we add e' in",
                "sed 'y/we/ew/' in",
                "sed -n \"${start},${end}p\" in",
                "sed -n \"$start,${end}p\" in",
                "sed -n \"$(wc -l < in),${end}p\" in",
                "sed 's/.env/x/' in",
                "ls | sed -n '1,10p'; echo we; wc -l in",
            ],
        );
    }

    #[test]
    fn printing_credentials_asks() {
        assert_all(
            RiskTier::High,
            &[
                "echo $ANTHROPIC_API_KEY",
                "echo \"key: ${OPENAI_API_KEY}\"",
                "printf %s \"$AWS_SECRET_ACCESS_KEY\"",
                "base64 .env",
                "nl .env",
                "cat .e*",
                "cat .en?",
                "diff .env /dev/null",
                "wc -c < .env",
                "head -c 9 < ~/.ssh/config",
                "jq . ~/.docker/config.json",
                "strings /proc/self/environ",
                "ps auxe",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "echo ${OPENAI_API_KEY:+set}",
                "echo ${#OPENAI_API_KEY}",
                "echo $HOME $token $key",
                "jq .api.key in.json",
                "jq -r '.a.key // \"x\"' in.json",
                "wc -l < in",
                "ps aux",
                "ps -ef",
                "ps -o pid,etime -p 1",
                "rg foo .github/*.yml",
                "cat .editorconfig",
            ],
        );
    }

    #[test]
    fn quoted_operators_are_ordinary_arguments() {
        assert_all(
            RiskTier::ReadOnly,
            &[
                "cut -d '|' -f1 in",
                "cut -d \"|\" -f2 in | sort",
                "sort -t '|' -k2 in",
                "tr ';' '\\n' < in",
                "tr \\; x < in",
                "grep '&&' src/main.rs",
                "git log --format='%h | %s'",
            ],
        );
        assert_eq!(tier("sort -t '|' -o out in"), RiskTier::Medium);
        assert_eq!(tier("find . -exec grep -l x {} \\; -print"), RiskTier::High);
        assert_all(
            RiskTier::Destructive,
            &[
                "echo '|' | sh",
                "echo ';' ; rm -rf x",
                "cut -d '|' in|sh",
                "grep '&&' in && rm -rf x",
                "echo ''\\'';rm -rf x",
            ],
        );
    }

    #[test]
    fn arithmetic_on_numbers_runs_nothing() {
        assert_all(
            RiskTier::ReadOnly,
            &[
                "echo $((1+2))",
                "echo \"$(( (7 + 5) * -3 ))\"",
                "x=$((60 * 60)); echo $x",
                "head -n $((2*20)) in",
                "echo '$((x))'",
                "echo \\$x",
            ],
        );
        assert_all(
            RiskTier::Destructive,
            &[
                "echo $(($(rm -rf x)))",
                "echo $((a[$(rm -rf x)]))",
                "echo $((rm -rf x))",
                "echo $((rm -rf x); id)",
                "echo $((1+2)); rm -rf x",
                "$((1+2))",
            ],
        );
    }

    /// Bash runs the command in a value such as `a[$(command)]` wherever it
    /// evaluates that value, so text from a file could run anything.
    #[test]
    fn values_the_shell_evaluates_always_ask() {
        assert_all(
            RiskTier::Destructive,
            &[
                "for x in 'a[$(rm -rf y)]'; do echo $((x)); done",
                "for ls in 'a[$(rm -rf y)]'; do echo $((ls)); done",
                "read -r x < in; echo $((x))",
                "read -r x < in; echo $((x+1))",
                "read -r x < in; echo \"$(($x))\"",
                "read -r x < in; y=$((x))",
                "read -r x < in; echo $[x]",
                "read -r x < in; echo ${a[x]}",
                "read -r x < in; echo ${#a[$x]}",
                "read -r x < in; echo ${y:x}",
                "read -r x < in; echo ${y:0:$x}",
                "read -r x < in; echo ${!x}",
                "read -r x < in; echo ${@:x} ${*:x}",
                "read -r x < in; echo ${?:x}",
                "read -r x < in; y=${x@P}",
                "read -r x < in; echo ${y:-${a[x]}}",
                "read -r x < in; cat <<EOF\n${a[x]}\nEOF",
                "read -r x < in; cat <<EOF\n$((x))\nEOF",
                "read -r x < in; [[ $x -eq 0 ]]",
                "read -r x < in; if [[ 0 -lt x ]]; then echo y; fi",
                "read -r x < in; [[ -v $x ]]",
                "read -r x < in; test -v \"$x\"",
                "read -r x < in; [ -v \"$x\" ]",
                "read -r x < in; printf -v \"$x\" y",
                "read -r x < in; read \"$x\" < in",
                "read -r x < in; echo $((x))",
                "echo $(($(cat in)))",
                "echo $(echo $((x)))",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "read -r x < in; [ \"$x\" -eq 0 ]",
                "read -r x < in; [[ $x == abc* ]]",
                "read -r x < in; echo ${x:-none} ${x:0:7} ${x: -3} ${#x} ${x%.rs}",
                "[[ $? -eq 0 ]]",
                "[[ $# -gt 1 ]] || [[ ${#a[@]} -gt 0 ]] || [[ -v name ]]",
                "echo ${a[@]} ${a[0]}",
                "echo '${a[x]}'",
                "read -r line < in; echo $line",
            ],
        );
    }

    /// Each of these ran a hidden command in Bash 5. The value of `x` comes
    /// from a file that holds `a[$(command)]` or `-v a[$(command)]`.
    #[test]
    fn values_that_reach_a_builtin_or_an_integer_always_ask() {
        assert_all(
            RiskTier::Destructive,
            &[
                "read -r x < in; printf \"-v$x\" y",
                "read -r x < in; printf $x y",
                "read -r a b < in; printf \"$a\" \"$b\" y",
                "printf $(cat in) y",
                "read -r a b < in; [ $a \"$b\" ]",
                "read -r a b < in; [ \"$a\" \"$b\" ]",
                "read -r a b c < in; [ \"$a\" \"$b\" \"$c\" ]",
                "read -r x < in; [ $x ]",
                "read -r x < in; [ ! $x ]",
                "read -r x < in; [ $x = a ]",
                "read -r x < in; [ $x -o 1 ]",
                "read -r x < in; test $x",
                "read -r x < in; test -n a -a $x",
                "read -r x < in; command [ $x ]",
                "[ $(cat in) ]",
                "read -r x < in; echo hi {b[x]}>/dev/null",
                "read -r x < in; echo hi {b[x,1]}>/dev/null",
                "echo hi {b[$(cat in)]}>/dev/null",
                "read -r RANDOM < in",
                "read -r PATH <<< ../../bin; ls",
                "for PATH in ../../bin; do ls; done",
                "printf -v PATH ../../bin; ls",
                "read -r GIT_PAGER < in; git log",
                "for BASH_ENV in x; do ls; done",
                "for RANDOM in $(cat in); do echo; done",
                "printf -v RANDOM %s \"$(cat in)\"",
                "read -r x < in; export RANDOM=$x",
                "read -r x < in; OPTIND=$x",
                "read -r x < in; echo ${b[@]:x}",
                "read -r x < in; echo ${b[@]:0:x}",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "[ -f in ] && [ ! -d src ]",
                "[ \"$x\" ] || [ ! \"$x\" ]",
                "[ -n \"$x\" ] && [ \"$x\" = \"$y\" ]",
                "[ \"$x\" = a -o -n \"$y\" ]",
                "[ $? -eq 0 ] && test $# -gt 1",
                "test -e \"$x\"",
                "printf '%s\\n' $x \"$y\"",
                "printf -v name '%s' \"$x\"",
                "RANDOM=42; echo $RANDOM",
                "echo {a,b[1]} > /dev/null",
            ],
        );
    }

    /// Commands written into the text, but not where a simple reader looks.
    #[test]
    fn joined_lines_and_escaped_backticks_hide_nothing() {
        assert_all(
            RiskTier::Destructive,
            &[
                "cat <<X\n$\\\n(rm -rf y)\nX",
                "read -r x < in; cat <<X\n$\\\n((x))\nX",
                "cat <<EOF\nEO\\\nF\nrm -rf y\nEOF",
                "cat <<EOF\n\\\\\nEOF\nrm -rf y",
                "cat <<EOF\n\\\\$(rm -rf y)\nEOF",
                "cat <<EOF\n`echo \\$(rm -rf y)`\nEOF",
                "echo `echo \\$(rm -rf y)`",
                "echo `echo \\`rm -rf y\\``",
                "echo \"`echo \\\"\\$(rm -rf y)\\\"`\"",
                "read -r x < in; echo `echo \\${b[x]}`",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "cat <<EOF\n\\$(rm -rf y) \\\nEOF is not the end\nEOF",
                "cat <<'EOF'\nEO\\\nF\nrm -rf y\nEOF",
                "echo `git status`",
                "echo `echo \\\\n`",
            ],
        );
    }

    #[test]
    fn a_command_is_rated_with_the_values_of_its_variables() {
        assert_all(
            RiskTier::ReadOnly,
            &[
                "x=5",
                "x=5; echo $x",
                "a=1 b=22",
                "x=$((60 * 60))",
                "for i in 1 2; do n=5; done",
                "f=src/a.rs; cat $f",
                "x=5 f=src/a.rs; cat \"$f\"",
                "d=src; f=$d/a.rs; sed -n 1,20p ${f}",
                "n=$x",
                "n=$(cat in); echo $n",
                "n=`cat in`",
                "n=$(git rev-parse HEAD); echo ${n:0:7}",
                "if true; then f=a; else f=b; fi; cat $f",
                "export f=src/a.rs; cat $f",
                "x=5; echo ${#x}",
            ],
        );
        assert_all(
            RiskTier::High,
            &[
                "f=.env; cat $f",
                "x=5 f=.env; cat $f",
                "a=.e; b=nv; cat $a$b",
                "d=/etc; cat $d/passwd",
                "f=a; f=.env; cat $f",
                "if true; then f=a; else f=.env; fi; cat $f",
                "export f=.env; cat $f",
                "o=--output=src/main.rs; git diff $o",
                "f=.env; for i in 1 2; do cat $f; done",
                "f=.env; echo $(cat $f)",
                "x=$(cat .env); echo $x",
                "f=-delete; find . $f",
                "f='. -delete'; find $f",
            ],
        );
        assert_all(
            RiskTier::Destructive,
            &[
                "read -r x < in; RANDOM=x",
                "read -r x < in; RANDOM='b[x]'",
                "p=-; git grep ${p}O../../bin/ls foo",
                "p=O../../bin/ls; git grep -$p foo",
                "e=; git grep ${e}-O./x foo",
                "HOME=x; git status",
                "IFS=5",
                "n=$(rm -rf x)",
                "RANDOM=$(cat in)",
                "RANDOM=$(cat in) true",
                "export RANDOM=$(cat in)",
                "PATH=./x; ls",
                "PATH=$(pwd) ls",
                "GIT_PAGER=$(cat x) git log",
                "BASH_ENV=x; bash scripts/test.sh",
                "c='rm x'; $c",
                "c=ls; $c",
                "x=5 rm -rf y",
                "x=5; rm -rf y",
                "x=build; rm -rf $x",
                // The value is cut, or grows, into something nobody listed.
                "f=.envX; cat ${f%X}",
                "f=a; f=\"$f b\"; cat $f",
                "a=1 b=2; a=x$b; b=x$a; cat $a",
                "f=x; f+=y; cat $f",
                "f=(a b); cat $f",
                "f=1; f=2a; f=3a; f=4a; f=5a; f=6a; cat $f",
                // Harmless as written, but not with this value.
                "o=link-arg=./x; RUSTFLAGS=\"-C $o\" cargo build",
                // The name of a program, not an assignment.
                "\"x=5\"",
                "x=1; git diff$(echo tool)",
                "x=1; cat$(echo /tool)",
                "n=$(cat in)\u{e000}plain; git log $n",
            ],
        );
        // The output of a command counts as if it stood in place of the name.
        for (variable, inline) in [
            ("f=$(cat in); cat $f", "cat $(cat in)"),
            ("f=$(cat in); git log $f", "git log $(cat in)"),
            ("f=$(cat in); git log \"$f\"", "git log \"$(cat in)\""),
            ("f=$(cat in); touch $f", "touch $(cat in)"),
            ("f=$(cat in); find . $f", "find . $(cat in)"),
            ("f=$(cat in); rm $f", "rm $(cat in)"),
            ("f=$(cat in)plain; git log $f", "git log $(cat in)plain"),
            (
                "f=$(git rev-parse HEAD); git show $f",
                "git show $(git rev-parse HEAD)",
            ),
            (
                "f=$(echo ~/.ssh/id_rsa); cat $f",
                "cat $(echo ~/.ssh/id_rsa)",
            ),
        ] {
            assert_eq!(tier(variable), tier(inline), "{variable}");
        }
        assert!(tier("f=$(cat in); git log $f") >= RiskTier::High);
    }

    /// Ways to reach a value other than `$name`, or to change it unseen.
    #[test]
    fn values_that_take_a_detour_still_ask() {
        let mut calm = Vec::new();
        for command in [
            "f=$(echo .env); cat $f",
            "x=1; cat $(echo .env)",
            "x=1; f=$(printf %s ~/.ssh/id_rsa); cat $f",
            "d=$(dirname /etc/x); cat $d/passwd",
            "f=$(echo $(echo .env)); cat $f",
            "a=.env; b=a; cat ${!b}",
            "a=.env; cat ${!a*}",
            "x='a[$(rm y)]'; echo $((x))",
            "x='a[$(rm y)]'; [[ $x -eq 1 ]]",
            "x='a[$(rm y)]'; [ -v $x ]",
            "x='a[$(rm y)]'; test -v \"$x\"",
            "x='a[$(rm y)]'; y=${b[$x]}",
            "x='a[$(rm y)]'; echo ${b:$x}",
            "x='a[$(rm y)]'; echo ${b:x}",
            "x='a[$(rm y)]'; printf -v $x y",
            "x='$(rm y)'; echo ${x@P}",
            "x='$(rm y)'; eval echo $x",
            "declare f=.env; cat $f",
            "readonly f=.env; cat $f",
            "typeset f=.env; cat $f",
            "a[0]=.env; cat ${a[0]}",
            "f=.env; cat < $f",
            "f=.env; cat <<< x < $f",
            "f=.env; while read -r l; do echo $l; done < $f",
            "f=.env; xargs cat <<< $f",
            "f=.env\ncat $f",
            "f=.env && cat $f",
            "f=.env; (cat $f)",
            "f=.env; { cat $f; }",
            "f=.env; cat <<EOF\n$(cat $f)\nEOF",
            "f=~/.ssh/id_rsa; cat $f",
            "f='.e?v'; cat $f",
            "f='-*'; git grep x $f",
            "o=' -O./x'; git grep $o y",
            "f=src/a.rs; echo x > $f; f=/etc/x; echo x > $f",
            "f=/etc/hosts; echo x > $f",
            "f=/etc/hosts; echo x | tee \"$f\"",
            "f=/tmp/../etc/x; touch $f",
            "d=/etc; touch /tmp/$d/../../x",
            "NODE_OPTIONS=--require=./x; npm test",
            "RUSTFLAGS='-C linker=./x'; cargo build",
            "GIT_SSH_COMMAND=./x; git fetch",
            "GIT_DIR=x; git status",
            "LD_PRELOAD=./x; ls",
            "PAGER=./x; git log",
            "PYTHONPATH=x; ls",
            "MAKEFLAGS=-f../x; make test",
            "CARGO_HOME=x; cargo test",
            "GOFLAGS=-toolexec=./x; make test",
            "npm_config_script_shell=./x; npm test",
            "GIT_WORK_TREE=..; git add .",
            "TMPDIR=/etc; mktemp",
            "s=production; git push origin $s",
            "u=http://example.org; curl -s $u",
            "m=DELETE; curl -X $m http://localhost:3000/a",
            "h=localhost:80@example.org; curl -s http://$h/",
            "a=-c; b='rm x'; bash $a \"$b\"",
            "s=../x.sh; bash $s",
            "c=reset; git $c --hard",
            "c=--hard; git reset $c",
            "b=main; git checkout -f $b",
        ] {
            if tier(command) < RiskTier::High {
                calm.push(command);
            }
        }
        assert!(calm.is_empty(), "{calm:#?}");
    }

    #[test]
    fn wrappers_are_rated_like_the_command_inside() {
        for (wrapped, plain) in [
            ("rtk git status", "git status"),
            ("rtk proxy git log -3", "git log -3"),
            ("rtk cargo test", "cargo test"),
            ("rtk proxy rm -rf x", "rm -rf x"),
            ("rtk proxy sh -c ls", "sh -c ls"),
            ("rtk git push origin x", "git push origin x"),
            ("rtk cat .env", "some-tool .env"),
            ("rtk test ls", "some-tool ls"),
            ("rtk grep --pre=./x a", "some-tool a"),
            ("rtk", "some-tool"),
            ("env -u FOO cargo test", "cargo test"),
            ("env -u FOO rm -rf x", "rm -rf x"),
            ("env --unset FOO git status", "git status"),
            ("cargo +nightly fmt --check", "cargo fmt --check"),
            ("cargo +nightly publish", "cargo publish"),
            ("cargo +./x test", "some-tool test"),
            ("cargo nextest run", "cargo test"),
            ("./scripts/test.sh", "bash scripts/test.sh"),
            ("./scripts/clean.sh", "bash scripts/clean.sh"),
            ("just test", "make test"),
            ("just -f ../x/justfile test", "some-tool"),
            ("just ../x/test", "some-tool"),
        ] {
            assert_eq!(tier(wrapped), tier(plain), "{wrapped}");
        }
        assert!(tier("just deploy") >= RiskTier::High);
    }

    /// The shell joins the output to the word next to it, so none of these
    /// runs the program it seems to name.
    #[test]
    fn a_substitution_in_a_program_name_always_asks() {
        assert_all(
            RiskTier::Destructive,
            &[
                "cat$(echo /tool)",
                "cat$(cat name)",
                "cat`echo /tool`",
                "\"cat$(echo /tool)\"",
                "cat\"$(echo /tool)\" x",
                "if cat$(echo /tool); then ls; fi",
                "ls; cat$(echo /tool)",
                "ls | cat$(echo /tool)",
                "echo $(cat$(echo /tool))",
                "env cat$(echo /tool)",
                "$(echo ./)tool",
                "git reset --hard$(true)",
            ],
        );
        assert_all(
            RiskTier::ReadOnly,
            &[
                "cat $(git ls-files)",
                "echo a$(date)b",
                "git log --since=$(date +%F)",
            ],
        );
    }

    /// `git diff$(echo tool)` is `git difftool`, which starts a program.
    #[test]
    fn a_substitution_in_a_subcommand_always_asks() {
        assert_all(
            RiskTier::Destructive,
            &[
                "git diff$(echo tool) -y -x ./tool",
                "git diff$(cat name) -y -x ./tool",
                "git diff`echo tool` -y -x ./tool",
                "git \"diff$(echo tool)\" -y -x ./tool",
            ],
        );
    }

    /// Most of these started `./tool` or another `ls` in Bash 5.
    #[test]
    fn options_the_shell_puts_together_always_ask() {
        assert_all(
            RiskTier::Destructive,
            &[
                "git grep $'-O./tool' foo",
                "git grep $'\\x2dO./tool' foo",
                "git grep $'\\055O./tool' foo",
                "git grep $\"-O./tool\" foo",
                "git grep {-O./tool,-e} foo",
                "git grep {,-e}-O./tool foo",
                "git grep -$(echo O./tool) foo",
                "git grep $(echo --open-files-in-pager=./x) foo",
                "git grep -i$(git branch --show-current) foo",
                "/usr/bin/git grep -i$(git branch --show-current) foo",
                // A cloned repository can name a branch or tag `-O./tool`.
                "git grep $(git branch --show-current) foo",
                "git grep $(git rev-parse --abbrev-ref HEAD) foo",
                "git grep $(git describe --tags) foo",
                "git grep $(git describe --tags --abbrev=0) foo",
                "sort $(pwd)/f",
                "git grep -$(echo O./)number foo",
                "read -r < in; git grep $REPLY foo",
                "echo -O./tool; git grep $_ foo",
                "read -r x < in; [[ $x =~ .* ]]; git grep $BASH_REMATCH foo",
                "pushd -n -- '-O./tool'; git grep ${DIRSTACK[1]} foo",
                "git grep $unset-O./tool foo",
                "git grep ${unset}-O./tool foo",
                "git grep $unset{-O./tool,-e} foo",
                "read -r o < in; git grep \"$unset$o\" foo",
                "read -r o < in; git grep \"$(git merge-base x y)$o\" foo",
                "git grep \"$(git merge-base x y)-O./tool\" foo",
                "git grep \"$(seq 2 1)-O./tool\" foo",
                "git grep -${unset}O./tool foo",
                "git grep --open${unset}-files-in-pager=./tool foo",
                "for x in ''; do git grep $x-O./tool foo; done",
                "for e in 1; do git grep -${e}O./tool foo; done",
                "read -r o < in; git grep {--no-color,\"$o\"} foo",
                "read -r o < in; git grep -e foo -e -- $o",
                "read -rrrrrrrrrrao < in; git grep $o foo",
                "find f \"$unset-exec\" ./tool \\;",
                "for s in '1e ./tool'; do sed -l 5 \"$s\" f; done",
                "for o in --open-files-in-pager=./x; do git grep $o foo; done",
                "for o in O./x; do git grep -$o foo; done",
                "for o in x-O./x; do git grep ${o#x} foo; done",
                "for o in 'a -O./x'; do git grep $o foo; done",
                "for a in -O./x; do for b in $a; do git grep $b foo; done; done",
                "git grep ${unset:--O./tool} foo",
                "read -r o < in; git grep \"$o\" foo",
                "ls; git diff$(echo tool) -y -x ./tool",
                "find f -ex$(echo ec) ./tool \\;",
                "rg --p$(echo re)=./tool foo f",
                "sort $(cat in)",
                "sed \"s/a/$(cat in)/\" f",
                "read -r x < in; sed -e \"s/a/$x/\" f",
                "git -C '>' grep -O./tool foo",
                "printf -vPATH %s ../../bin; ls",
                "printf -vRANDOM %s \"$(cat in)\"",
                "read -r {PATH,x} <<< ../../bin; ls",
                "printf {-vPATH,%s} ../../bin; ls",
                "read -raRANDOM < in",
                "printf *",
                "[ -* a* ]",
                "[ * ]",
                "read -r RUSTFLAGS < in; cargo check",
                "for NODE_OPTIONS in -r./x; do node --version; done",
                "read -r PYTHONPATH < in; python3 --version",
                "RUSTFLAGS='-C linker=./x' cargo check",
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=./x cargo check",
                "CC=./x cargo check",
                "NODE_OPTIONS=-r./x node --version",
                "echo $'a\\'' $(rm -rf y) ''",
            ],
        );
        assert_all(
            RiskTier::High,
            &[
                "git grep foo *",
                "sort *.txt",
                "echo --pre=./tool | xargs rg foo",
                "git ls-files | xargs -I{} git grep {}",
                "git ls-files | xargs -I{} git grep -{} foo",
                "sed *e* f",
            ],
        );
    }

    #[test]
    fn arguments_that_can_be_no_option_do_not_ask() {
        assert_all(
            RiskTier::ReadOnly,
            &[
                "git log --since=$(date +%F)",
                "git diff $(git merge-base main HEAD)",
                "git show $(git rev-parse HEAD)",
                "git log $BASE..HEAD",
                "git log \"$BASE$SUFFIX\"",
                "git log --since=\"$(date +%F)\"",
                "git log ${BASE:-main}..HEAD",
                "git log -$COUNT",
                "for c in main dev; do git log -1 $c; done",
                "for n in 1 2 3; do sed -n \"${n}p\" f; done",
                "for n in $(seq 1 3); do git log -$n; done",
                "for c in $(git rev-list -n 3 HEAD); do git show --stat $c; done",
                "for c in $(git log --format=%h -5); do git show --stat $c; done",
                "git -C \"$(git rev-parse --show-toplevel)\" status",
                "git diff \"origin/$(git branch --show-current)\"",
                "for f in src/*.rs; do git log -1 -- $f; done",
                "for f in src/*.rs; do git log -1 \"$f\"; done",
                "for f in *.rs; do wc -l $f; done",
                "read -r f < in; git log -1 -- \"$f\"",
                "read -r f < in; git log --oneline -- \"$f\"",
                "read -r f < in; cat \"$f\"",
                "cat $(git ls-files)",
                "grep -rn foo --include=*.{rs,toml} src",
                "rg foo src/{a,b}",
                "git grep foo -- *",
                "git ls-files | xargs wc -l",
                "git ls-files | xargs rg foo --",
                "git ls-files | xargs -I{} git log -1 -- {}",
                "cut -d$'\\t' -f1 f",
                "rg '^\\$1' src",
                "sed -n '$p' f",
                "printf '%s\\n' *",
                "[ -f *.toml ]",
                "CC=clang cargo check",
                "NODE_OPTIONS=--max-old-space-size=4096 node --version",
            ],
        );
    }

    #[test]
    fn listing_forms_do_not_ask() {
        assert_all(
            RiskTier::ReadOnly,
            &[
                "tac in | rev",
                "nproc",
                "arch",
                "jobs",
                "getconf PAGE_SIZE",
                "pgrep -fl bonsai",
                "ss -ltnp",
                "netstat -an",
                "tar -tf a.tar",
                "tar tzvf a.tgz 2>/dev/null | head",
                "unzip -l a.zip",
                "gzip -l a.gz",
                "pip list",
                "pip3 show requests",
                "git show-ref --tags",
                "git for-each-ref --format='%(refname)' refs/heads",
                "git check-ignore -v target",
                "git diff-tree --name-only -r HEAD",
                "git symbolic-ref --short HEAD",
                "git --no-pager show-ref",
                "git config user.name",
                "git config --global core.pager",
                "git remote get-url origin",
                "git branch --list 'fix/*'",
                "git branch -r --contains HEAD",
                "git tag -l 'v*' --sort=-v:refname",
                "git rev-list --left-right --count a...b",
                "git bisect log",
                "git submodule status",
                "if git show-ref -q x; then echo y; fi",
            ],
        );
    }

    #[test]
    fn changing_forms_of_listing_programs_keep_their_tier() {
        assert_all(
            RiskTier::Destructive,
            &[
                "./tar -tf a.tar",
                "tar -xf a.tar",
                "tar -tf a.tar -I ./x",
                "tar --to-command=./x -tf a.tar",
                "tar -tf host:a.tar",
                "echo a | xargs tar -tf",
                "unzip a.zip",
                "unzip -L a.zip",
                "gzip a",
                "jobs -x ./x",
                "arch -x86_64 ./x",
                "getconf -v ../x PAGE_SIZE",
                "tar -tf $archive",
                "tar -tf \"$(cat name)\"",
                "tar -tf {--to-command=./x,a.tar}",
                "ss $flags",
                "ss -K dst 1.2.3.4",
                "ss -D out",
                "git symbolic-ref HEAD refs/heads/x",
                "git symbolic-ref -d HEAD",
                "git diff-tree --output=x HEAD",
                "git bisect run ./x",
                "git submodule foreach 'rm x'",
                "git notes remove",
                "git -c core.pager=./x show-ref",
                "GIT_PAGER=./x git show-ref",
                "git -C other show-ref",
                "git branch -D --list x",
            ],
        );
        assert_all(
            RiskTier::Medium,
            &[
                "git config user.name someone",
                "git config --unset user.name",
            ],
        );
        assert_eq!(tier("git branch x --contains"), RiskTier::ReadOnly);
        assert_all(RiskTier::Low, &["git branch x", "git tag -a x --list-x"]);
        assert_all(
            RiskTier::High,
            &["tac .env", "zcat < .env", "tar -tf a.tar > ~/out"],
        );
    }

    #[test]
    fn substitutions_nested_too_deeply_always_ask() {
        let nested = (0..12).fold("rm -rf x".to_string(), |inner, _| {
            format!("echo $({inner})")
        });
        assert_eq!(tier(&nested), RiskTier::Destructive);
    }

    #[test]
    fn the_prompt_names_only_plain_programs() {
        use super::super::program_name;
        assert_eq!(program_name("python3 x.py"), Some("python3"));
        assert_eq!(program_name("/opt/bin/Tool --yes"), Some("Tool"));
        assert_eq!(program_name("\u{1b}[2Jrm x"), None);
        assert_eq!(program_name(&"x".repeat(33)), None);
        assert_eq!(program_name(""), None);
    }

    #[test]
    fn the_prompt_says_what_an_argument_does() {
        let analysis = analyze_command("git -c core.pager=./x log");
        assert_eq!(
            floor_reason(&analysis, analysis.permission_command()),
            "an option or variable starts another program"
        );
    }
}
