//! What a word of a command may turn into once the shell has expanded it.
//!
//! `git grep $x foo` starts a program when `x` holds `-O./tool`. The value can
//! come from a file, a file name or the output of a command, so none of it is
//! visible in the request. This module tells which words are safe from that.

use std::collections::HashMap;

use super::command::{
    NUMBER_SUBSTITUTION_PLACEHOLDER, PATH_SUBSTITUTION_PLACEHOLDER, PLAIN_SUBSTITUTION_PLACEHOLDER,
    SUBSTITUTION_PLACEHOLDER, SimpleCommand, Word,
};
use super::values::sets_only_variables;

/// What is known about the text a word or a variable ends up with, from the
/// most to the least certain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Contents {
    Number,
    /// One argument that is no option.
    Plain,
    /// Starts like no option, but holds a space an option can follow.
    Spaced,
    /// Anything, options included.
    Unknown,
}

/// The variables a request sets itself. All others come from the environment
/// the user started bonsai in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Variables(HashMap<String, Contents>);

impl Variables {
    pub(super) fn collect(commands: &[SimpleCommand]) -> Self {
        let mut variables = Self::default();
        // A loop can go over the variable of a loop that is listed later.
        loop {
            let before = variables.clone();
            // The values of plain assignments are filled in instead, and each
            // result is judged on its own.
            for command in commands
                .iter()
                .filter(|command| !sets_only_variables(command))
            {
                variables.record(&command.words);
            }
            if variables == before {
                return variables;
            }
        }
    }

    fn record(&mut self, words: &[Word]) {
        for word in words {
            if let Some((name, value)) = word.text.split_once('=')
                && is_name(name)
            {
                let contents = self.contents_of(&Word {
                    text: value.to_string(),
                    splits: false,
                    braces: false,
                    // Used without quotes, the value matches file names.
                    globs: value.contains(['*', '?', '[']),
                    ..word.clone()
                });
                self.set(name, contents);
            }
            // `${name:=value}` sets the variable it reads.
            if word.expands {
                for (at, _) in word.text.match_indices("${") {
                    let inside = &word.text[at + 2..];
                    let name = leading_name(inside);
                    if inside[name.len()..].starts_with([':', '='])
                        && inside[name.len()..]
                            .trim_start_matches(':')
                            .starts_with('=')
                    {
                        self.set(name, Contents::Unknown);
                    }
                }
            }
        }
        for (index, word) in words.iter().enumerate() {
            let rest = &words[index + 1..];
            match word.text.as_str() {
                "for" | "select" if !word.quoted => {
                    let Some(name) = rest.first() else { continue };
                    let list = rest
                        .get(1)
                        .filter(|word| word.text == "in")
                        .map(|_| &rest[2..]);
                    let contents = list.map_or(Contents::Unknown, |list| {
                        list.iter()
                            .map(|word| self.contents_of(word))
                            .max()
                            .unwrap_or(Contents::Number)
                    });
                    self.set(&name.text, contents);
                    return;
                }
                "read" | "mapfile" | "readarray" | "getopts" | "printf" => {
                    for name in rest {
                        // `-vname` and `-aname` join the option and the name.
                        let text = name.text.trim_start_matches('-');
                        for start in 0..text.len() {
                            if name.text.starts_with('-') || start == 0 {
                                self.set(text.get(start..).unwrap_or_default(), Contents::Unknown);
                            }
                        }
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    fn set(&mut self, name: &str, contents: Contents) {
        if is_name(name) {
            let known = self.0.entry(name.to_string()).or_insert(contents);
            *known = (*known).max(contents);
        }
    }

    /// What each argument that a word becomes may hold.
    pub(crate) fn contents_of(&self, word: &Word) -> Contents {
        let text = word.text.trim();
        let parts = if word.expands || text.contains(SUBSTITUTION_PLACEHOLDER) {
            self.expansions(word)
        } else {
            Vec::new()
        };
        let head = &text[..parts.first().map_or(text.len(), |part| part.start)];
        // The rest of the word still decides which option this is.
        let open_option = head.starts_with('-') && !head.contains('=');
        let lists_value = word.braces
            && text.starts_with('{')
            && parts
                .iter()
                .any(|part| part.contents > Contents::Number && !part.from_environment);
        let unknown = lists_value
            || uncovers_option(word, &parts)
            || parts.iter().any(|part| {
                (word.splits && part.contents >= Contents::Spaced)
                    || (open_option && part.contents > Contents::Number && !part.from_environment)
            });
        if unknown || text.starts_with('-') || matches_option(word) {
            return Contents::Unknown;
        }
        let spaced = word.globs
            || parts.iter().any(|part| part.contents >= Contents::Spaced)
            || text
                .split_whitespace()
                .skip(1)
                .any(|part| part.starts_with('-'));
        if spaced {
            Contents::Spaced
        } else if is_number(text)
            || (!parts.is_empty()
                && head.is_empty()
                && parts.len() == 1
                && parts[0].end == text.len()
                && parts[0].contents == Contents::Number)
        {
            Contents::Number
        } else {
            Contents::Plain
        }
    }

    /// Whether expansion can make an option of a word that shows none, or
    /// another option of one that does.
    pub(crate) fn hides_option(&self, word: &Word) -> bool {
        let written = Word {
            text: word.text.trim().trim_start_matches('-').trim().to_string(),
            ..word.clone()
        };
        if !word.text.trim().starts_with('-') {
            return self.contents_of(word) == Contents::Unknown;
        }
        matches_option(word)
            || self.expansions(&written).iter().any(|part| {
                let open = !written.text[..part.start].contains('=');
                // In `-${x}O./tool` the rest is an option once `x` is empty.
                let continues = part.end < written.text.len();
                (word.splits && part.contents >= Contents::Spaced)
                    || (open
                        && (continues
                            || part.contents > Contents::Number && !part.from_environment))
            })
    }

    /// Whether a word holds text from outside the request.
    pub(crate) fn holds_foreign_text(&self, word: &Word) -> bool {
        self.expansions(word)
            .iter()
            .any(|part| part.contents > Contents::Number && !part.from_environment)
    }

    fn expansions(&self, word: &Word) -> Vec<Expansion> {
        let text = word.text.trim();
        let mut parts = Vec::new();
        let mut index = 0;
        while let Some(rest) = text.get(index..).filter(|rest| !rest.is_empty()) {
            if let Some((contents, after)) = strip_placeholder(rest) {
                let end = text.len() - after.len();
                parts.push(Expansion::new(index, end, contents));
                index = end;
            } else if word.expands && rest.starts_with('$') {
                let part = self.variable(index, &rest[1..]);
                index = part.as_ref().map_or(index + 1, |part| part.end);
                parts.extend(part);
            } else {
                index += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
        parts
    }

    /// Reads the variable after a `$` at `start`.
    fn variable(&self, start: usize, rest: &str) -> Option<Expansion> {
        if let Some(inside) = rest.strip_prefix('{') {
            let length = inside.find('}').unwrap_or(inside.len());
            let end = (start + 2 + length + 1).min(start + 1 + rest.len());
            let inside = &inside[..length];
            if inside.starts_with('#') {
                return Some(Expansion::new(start, end, Contents::Number));
            }
            let name = leading_name(inside);
            let operation = &inside[name.len()..];
            let mut part = Expansion {
                end,
                ..self.lookup(start, name)
            };
            let default = operation
                .strip_prefix(':')
                .unwrap_or(operation)
                .strip_prefix(['-', '+']);
            let harmless = match default {
                Some(text) => !text.starts_with('-') && !text.contains(['$', '`', ' ', '\t', '{']),
                None => {
                    operation.is_empty()
                        || operation.starts_with('%')
                        // Cutting the front off can uncover an option.
                        || (part.from_environment
                            && operation.starts_with(['#', '^', ','])
                            || operation
                                .strip_prefix(':')
                                .is_some_and(|offset| offset.starts_with(|ch: char| ch.is_ascii_digit()))
                                && part.from_environment)
                }
            };
            if !harmless {
                part.contents = Contents::Unknown;
                part.from_environment = false;
            }
            return Some(part);
        }
        let first = rest.chars().next()?;
        match first {
            '?' | '#' | '$' | '!' => Some(Expansion::new(start, start + 2, Contents::Number)),
            '@' | '*' | '0'..='9' => Some(Expansion::new(start, start + 2, Contents::Unknown)),
            _ => {
                let name = leading_name(rest);
                (!name.is_empty()).then(|| Expansion {
                    end: start + 1 + name.len(),
                    ..self.lookup(start, name)
                })
            }
        }
    }

    fn lookup(&self, start: usize, name: &str) -> Expansion {
        let known = self.0.get(name).copied();
        let foreign = !is_name(name) || set_by_shell(name);
        Expansion {
            start,
            end: start,
            contents: if foreign {
                Contents::Unknown
            } else {
                known.unwrap_or(Contents::Plain)
            },
            from_environment: known.is_none() && !foreign,
        }
    }
}

/// One expansion inside a word, by byte position in its trimmed text.
#[derive(Debug, Clone, Copy)]
struct Expansion {
    start: usize,
    end: usize,
    contents: Contents,
    from_environment: bool,
}

impl Expansion {
    fn new(start: usize, end: usize, contents: Contents) -> Self {
        Self {
            start,
            end,
            contents,
            from_environment: false,
        }
    }
}

/// Takes a substitution's placeholder off the front of a text, with what the
/// substitution prints.
pub(crate) fn strip_placeholder(text: &str) -> Option<(Contents, &str)> {
    [
        (Contents::Number, NUMBER_SUBSTITUTION_PLACEHOLDER),
        (Contents::Plain, PLAIN_SUBSTITUTION_PLACEHOLDER),
        (Contents::Spaced, PATH_SUBSTITUTION_PLACEHOLDER),
        (Contents::Unknown, SUBSTITUTION_PLACEHOLDER),
    ]
    .into_iter()
    .find_map(|(contents, placeholder)| Some((contents, text.strip_prefix(placeholder)?)))
}

/// Variables the shell fills with text from earlier commands, such as the last
/// argument in `$_` or the line `read` stores in `REPLY`.
fn set_by_shell(name: &str) -> bool {
    matches!(
        name,
        "_" | "REPLY" | "MAPFILE" | "OPTARG" | "DIRSTACK" | "COPROC" | "PIPESTATUS"
    ) || name.starts_with("BASH_")
}

/// Whether a brace list or a file name pattern can produce an option.
fn matches_option(word: &Word) -> bool {
    let text = word.text.as_str();
    let open_until = |mark: usize| text.starts_with('-') && !text[..mark].contains('=');
    // Only lists and ranges expand; `{}` stays as it is.
    let braces = word.braces
        && (text.contains(',') || text.contains(".."))
        && text.find('{').is_some_and(|mark| {
            open_until(mark)
                || (mark == 0 && ["{-", ",-", "}-"].iter().any(|shape| text.contains(shape)))
        });
    let globs = word.globs
        && text
            .find(['*', '?', '['])
            .is_some_and(|mark| mark == 0 || open_until(mark));
    braces || globs
}

/// Whether a word is an option once the expansions in front are empty, as in
/// `$unset-O./tool` or `"$unset$(cat file)"`.
fn uncovers_option(word: &Word, parts: &[Expansion]) -> bool {
    let text = word.text.trim();
    let mut start = 0;
    for part in parts {
        // A placeholder has spaces around it that the shell does not add.
        let between = text.get(start..part.start).unwrap_or_default();
        if !between.trim().is_empty() {
            break;
        }
        if part.contents == Contents::Unknown {
            return true;
        }
        start = part.end;
        let rest = text.get(start..).unwrap_or_default().trim_start();
        if rest.starts_with('-')
            || matches_option(&Word {
                text: rest.to_string(),
                ..word.clone()
            })
        {
            return true;
        }
    }
    false
}

/// What the output of a command holds. A commit, a date or a number cannot be
/// an option. A branch or tag can: a cloned repository may call one `-O./tool`.
/// A folder name can hold a space and then an option.
pub(super) fn printed_contents(commands: &[SimpleCommand]) -> Contents {
    let [command] = commands else {
        return Contents::Unknown;
    };
    if command.words.iter().any(|word| {
        word.expands
            || word.globs
            || word.braces
            || word.text.contains(SUBSTITUTION_PLACEHOLDER)
            || word.text.contains('`')
    }) {
        return Contents::Unknown;
    }
    let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
    if prints_numbers(&words) {
        Contents::Number
    } else if prints_plain_words(&words) {
        Contents::Plain
    } else if matches!(
        words.as_slice(),
        ["pwd"] | ["git", "rev-parse", "--show-toplevel"]
    ) {
        Contents::Spaced
    } else {
        Contents::Unknown
    }
}

fn prints_numbers(words: &[&str]) -> bool {
    match words {
        ["wc", "-l" | "-c" | "-w", "<", _] => true,
        ["seq", numbers @ ..] => numbers.iter().all(|word| is_number(word)),
        _ => false,
    }
}

fn prints_plain_words(words: &[&str]) -> bool {
    let options_are = |words: &[&str], known: &[&str]| {
        words
            .iter()
            .all(|word| !word.starts_with('-') || known.contains(word))
    };
    match words {
        ["date"] => true,
        ["mktemp", rest @ ..] => options_are(rest, &["-d", "-q", "-dq", "-qd", "-t"]),
        ["date", format] | ["date", "-u", format] => prints_date(format),
        ["git", "merge-base", rest @ ..] => options_are(rest, &["--fork-point", "--octopus"]),
        ["git", "rev-parse", rest @ ..] => {
            options_are(rest, &["--short", "--verify", "-q", "--quiet"])
        }
        ["git", "rev-list", rest @ ..] => rest.iter().all(|word| selects_commits(word)),
        ["git", "log", rest @ ..] => {
            let prints_hash = |word: &&str| matches!(*word, "--format=%h" | "--format=%H");
            rest.iter().any(prints_hash)
                && rest
                    .iter()
                    .all(|word| prints_hash(word) || selects_commits(word))
        }
        _ => false,
    }
}

/// An argument that only decides which commits are listed.
fn selects_commits(word: &str) -> bool {
    let option = word.trim_start_matches('-');
    !word.starts_with('-')
        || is_number(option)
        || matches!(
            word,
            "-n" | "--all" | "--reverse" | "--no-merges" | "--count"
        )
        || option.split_once('=').is_some_and(|(name, value)| {
            matches!(name, "max-count" | "max-parents" | "skip") && is_number(value)
        })
}

/// `+%F`, `+%Y-%m-%d`: nothing but conversions and separators.
fn prints_date(format: &str) -> bool {
    let Some(format) = format.strip_prefix("+%") else {
        return false;
    };
    let mut converts = true;
    format.chars().all(|ch| {
        let known = if converts {
            ch.is_ascii_alphabetic() && !matches!(ch, 'n' | 't')
        } else {
            matches!(ch, '%' | '-' | '_' | ':' | '.' | 'T' | 'Z')
        };
        converts = !converts && ch == '%';
        known
    })
}

pub(super) fn is_number(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| ch.is_ascii_digit())
}

pub(in crate::tool) fn is_name(text: &str) -> bool {
    !text.is_empty() && leading_name(text).len() == text.len()
}

/// The variable name a text starts with, or an empty string.
pub(super) fn leading_name(text: &str) -> &str {
    if text.starts_with(|ch: char| ch.is_ascii_digit()) {
        return "";
    }
    let end = text
        .find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .unwrap_or(text.len());
    &text[..end]
}
