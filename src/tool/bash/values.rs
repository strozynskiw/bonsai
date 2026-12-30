//! Puts the values a request gives its own variables in place of `$name`.
//!
//! `f=src/a.rs; cat $f` reads the same file as `cat src/a.rs`, and with
//! `f=.env` it reads the credentials. Each command is therefore judged a
//! second time as it runs, with the values filled in. The result can only add
//! to what the command as written already calls for.

use std::collections::{BTreeMap, BTreeSet};

use super::command::{SimpleCommand, Word, is_env_assignment, is_safe_env_assignment};
use super::words::{is_number, leading_name};
use crate::tool::risk::{effective_program_index, introduces_command};

/// More possible values, or combinations of them, are not followed.
const MAX_VALUES: usize = 4;
const MAX_VARIANTS: usize = 16;

/// The commands of a request as they run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Filled {
    /// Every command in order, once for each combination of values. Empty when
    /// the request sets no variable.
    pub(super) commands: Vec<SimpleCommand>,
    /// A value could not be followed.
    pub(super) unclear: bool,
}

/// Values by variable name, in the order they are given.
type Values = BTreeMap<String, Vec<String>>;

impl Filled {
    /// `settled` are the variables that surely have their value before any
    /// other command runs.
    pub(super) fn read(commands: &[SimpleCommand], settled: &[String]) -> Self {
        let Some(values) = collect(commands) else {
            return Self {
                commands: Vec::new(),
                unclear: true,
            };
        };
        if values.is_empty() {
            return Self::default();
        }
        let changed_later = names_set_by_builtins(commands);
        let mut filled = Self::default();
        for command in commands {
            if sets_only_variables(command) {
                filled.commands.push(command.clone());
                continue;
            }
            let program = program(command);
            // Which folder the next commands run in has to be certain.
            if matches!(program, "cd" | "pushd" | "popd")
                && references(command).any(|part| {
                    values.contains_key(part.name)
                        && (!settled.iter().any(|name| name == part.name)
                            || values[part.name].len() > 1
                            || changed_later.contains(part.name))
                })
            {
                filled.commands.push(command.clone());
                continue;
            }
            // `${name%.rs}` cuts a value into something else. That is harmless
            // for a number, and when the result is only printed.
            let prints = matches!(program, "echo" | "printf")
                && !command
                    .arguments
                    .iter()
                    .any(|word| matches!(word.as_str(), ">" | ">>" | ">|" | "<"));
            let varies = !prints
                && references(command)
                    .filter(|part| !part.whole)
                    .filter_map(|part| values.get(part.name))
                    .flatten()
                    .any(|value| !is_number(value));
            let choices = (!varies)
                .then(|| choices(references(command), &values))
                .flatten();
            let Some(choices) = choices else {
                filled.unclear = true;
                return filled;
            };
            filled
                .commands
                .extend(choices.iter().map(|choice| fill_command(command, choice)));
        }
        filled
    }
}

/// Whether a command does nothing but set variables of the shell.
pub(crate) fn sets_only_variables(command: &SimpleCommand) -> bool {
    let mut words = behind_syntax(command).peekable();
    words.peek().is_some() && words.all(|word| word.assigns)
}

/// The words of a command behind `then`, `do` and the like.
fn behind_syntax(command: &SimpleCommand) -> impl Iterator<Item = &Word> {
    command
        .words
        .iter()
        .skip_while(|word| !word.quoted && introduces_command(&word.text))
}

fn program(command: &SimpleCommand) -> &str {
    let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
    let index = effective_program_index(&words);
    command.arguments.get(index).map_or("", String::as_str)
}

/// The values every variable can have, or `None` when there are too many.
fn collect(commands: &[SimpleCommand]) -> Option<Values> {
    let mut values = Values::new();
    loop {
        let mut changed = false;
        for command in commands {
            let words: Vec<&Word> = if sets_only_variables(command) {
                behind_syntax(command).collect()
            } else if program(command) == "export" {
                command
                    .words
                    .iter()
                    .filter(|word| is_env_assignment(&word.text))
                    .collect()
            } else {
                continue;
            };
            for word in words {
                let Some((name, value)) = word.text.split_once('=') else {
                    continue;
                };
                let value = Word {
                    text: value.to_string(),
                    splits: false,
                    ..word.clone()
                };
                let texts: Vec<String> = choices(references_in(&value).into_iter(), &values)?
                    .iter()
                    .map(|choice| fill_text(&value, choice).concat())
                    .collect();
                let known = values.entry(name.to_string()).or_default();
                for text in texts {
                    // One number stands for all of them.
                    let counts = is_number(&text) && known.iter().any(|known| is_number(known));
                    if !counts && !known.contains(&text) {
                        known.push(text);
                        changed = true;
                    }
                    if known.len() > MAX_VALUES {
                        return None;
                    }
                }
            }
        }
        if !changed {
            return Some(values);
        }
    }
}

/// Variables that builtins such as `read` set to something else as well.
fn names_set_by_builtins(commands: &[SimpleCommand]) -> BTreeSet<&str> {
    commands
        .iter()
        .filter(|command| {
            command.arguments.iter().any(|word| {
                matches!(
                    word.as_str(),
                    "for"
                        | "select"
                        | "read"
                        | "mapfile"
                        | "readarray"
                        | "getopts"
                        | "printf"
                        | "unset"
                )
            })
        })
        .flat_map(|command| &command.arguments)
        .flat_map(|word| {
            // `-raNAME` joins the option and the name.
            let text = word.trim_start_matches('-');
            text.char_indices().map(|(start, _)| &text[start..])
        })
        .filter(|name| !name.is_empty() && leading_name(name).len() == name.len())
        .collect()
}

/// One `$name` or `${name…}` inside a word.
#[derive(Debug, Clone, Copy)]
struct Reference<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    /// Stands for the value itself, not for a part or a variation of it.
    whole: bool,
}

fn references(command: &SimpleCommand) -> impl Iterator<Item = Reference<'_>> {
    command
        .assignments
        .iter()
        .chain(&command.words)
        .flat_map(references_in)
}

fn references_in(word: &Word) -> Vec<Reference<'_>> {
    let text = word.text.as_str();
    let mut found = Vec::new();
    if !word.expands {
        return found;
    }
    for (start, _) in text.match_indices('$') {
        let rest = &text[start + 1..];
        if let Some(inside) = rest.strip_prefix('{') {
            let length = inside.find('}').unwrap_or(inside.len());
            let inside = &inside[..length];
            // `${#name}` is only the length.
            let name = leading_name(inside);
            if !name.is_empty() {
                found.push(Reference {
                    start,
                    end: (start + 2 + length + 1).min(text.len()),
                    name,
                    whole: name.len() == inside.len(),
                });
            }
        } else {
            let name = leading_name(rest);
            if !name.is_empty() {
                found.push(Reference {
                    start,
                    end: start + 1 + name.len(),
                    name,
                    whole: true,
                });
            }
        }
    }
    found
}

type Choice<'a> = BTreeMap<&'a str, &'a str>;

/// Every combination of values for the variables that are used.
fn choices<'a>(
    used: impl Iterator<Item = Reference<'a>>,
    values: &'a Values,
) -> Option<Vec<Choice<'a>>> {
    let names: BTreeSet<&str> = used.map(|part| part.name).collect();
    let mut choices = vec![Choice::new()];
    for (name, values) in names
        .into_iter()
        .filter_map(|name| values.get_key_value(name))
    {
        choices = choices
            .iter()
            .flat_map(|choice| {
                values.iter().map(move |value| {
                    let mut choice = choice.clone();
                    choice.insert(name.as_str(), value.as_str());
                    choice
                })
            })
            .collect();
        if choices.len() > MAX_VARIANTS {
            return None;
        }
    }
    Some(choices)
}

fn fill_command(command: &SimpleCommand, choice: &Choice<'_>) -> SimpleCommand {
    let fill = |words: &[Word]| -> Vec<Word> {
        words
            .iter()
            .flat_map(|word| fill_word(word, choice))
            .collect()
    };
    let assignments = fill(&command.assignments);
    let mut words = fill(&command.words);
    // `RUSTFLAGS="-C $x" cargo build` was harmless as written. With an unsafe
    // value the assignment has to be judged as well.
    let overrides = assignments
        .iter()
        .any(|word| is_env_assignment(&word.text) && !is_safe_env_assignment(&word.text));
    if overrides {
        words.splice(0..0, assignments.iter().cloned());
    }
    SimpleCommand {
        arguments: words.iter().map(|word| word.text.clone()).collect(),
        words,
        assignments,
    }
}

/// A word with its values, as the one or more words the shell makes of it.
fn fill_word(word: &Word, choice: &Choice<'_>) -> Vec<Word> {
    if !references_in(word)
        .iter()
        .any(|part| part.whole && choice.contains_key(part.name))
    {
        return vec![word.clone()];
    }
    let globs = word.globs
        || (word.splits
            && references_in(word).iter().any(|part| {
                choice
                    .get(part.name)
                    .is_some_and(|value| value.contains(['*', '?', '[']))
            }));
    fill_text(word, choice)
        .into_iter()
        .map(|text| Word {
            text,
            // An operator in a value is text.
            quoted: true,
            globs,
            ..word.clone()
        })
        .collect()
}

/// The text of [`fill_word`]. Without quotes, spaces in a value split it.
fn fill_text(word: &Word, choice: &Choice<'_>) -> Vec<String> {
    let text = word.text.as_str();
    let mut parts = vec![String::new()];
    let mut end = 0;
    let push = |parts: &mut Vec<String>, text: &str| {
        if let Some(last) = parts.last_mut() {
            last.push_str(text);
        }
    };
    for part in references_in(word) {
        let Some(value) = choice.get(part.name).filter(|_| part.whole) else {
            continue;
        };
        push(&mut parts, &text[end..part.start]);
        end = part.end;
        if word.splits {
            for (index, piece) in value.split(char::is_whitespace).enumerate() {
                if index > 0 {
                    parts.push(String::new());
                }
                push(&mut parts, piece);
            }
        } else {
            push(&mut parts, value);
        }
    }
    push(&mut parts, &text[end..]);
    if word.splits && !word.quoted {
        parts.retain(|part| !part.is_empty());
    }
    parts
}
