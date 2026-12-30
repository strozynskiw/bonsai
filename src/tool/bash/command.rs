use super::values::{Filled, sets_only_variables};
use super::words::{Contents, Variables, is_name, printed_contents};
use crate::tool::risk::{RiskTier, classify_bash, effective_program_index};

pub(crate) fn extract_cd_target(command: &str) -> Option<String> {
    let command = command.trim();
    if let Some(target) = command.strip_prefix("cd ") {
        let target = target.trim();
        let target = target.split(';').next().unwrap_or(target);
        let target = target.split("&&").next().unwrap_or(target);
        let target = target.trim();
        if !target.is_empty() {
            return Some(target.to_string());
        }
    }
    None
}

/// Return the target and untouched remainder of a simple leading
/// `cd <target> && <command>` form.
///
/// Only a standalone `cd` with one target is accepted. This deliberately does
/// not try to normalize flags, redirects, `;`, or other shell shapes: callers
/// can then erase the directory change without changing the command's meaning.
pub(crate) fn leading_cd_and_remainder(command: &str) -> Option<(String, &str)> {
    let (separator, ShellSeparator::And) = first_shell_separator(command)? else {
        return None;
    };
    let cd_segment = &command[..separator];
    let remainder = command[separator + 2..].trim_start();
    if remainder.is_empty() {
        return None;
    }

    let tokens = tokenize_shell(cd_segment)?;
    match tokens.as_slice() {
        [program, target] if program == "cd" => Some((target.clone(), remainder)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellSeparator {
    And,
    Sequence,
    Pipe,
    Unsupported,
}

/// Find the first top-level shell operator without reading a quoted operator
/// or one inside a command substitution as a separator.
pub(super) fn first_shell_separator(command: &str) -> Option<(usize, ShellSeparator)> {
    let bytes = command.as_bytes();
    let mut index = 0;
    let mut quote = None;
    let mut substitution_depth = 0usize;

    while let Some(&byte) = bytes.get(index) {
        match quote {
            Some(b'\'') => {
                if byte == b'\'' {
                    quote = None;
                }
            }
            Some(b'"') => {
                if byte == b'\\' {
                    index += 1;
                } else if byte == b'"' {
                    quote = None;
                }
            }
            Some(_) => return None,
            None => match byte {
                b'\\' => index += 1,
                b'\'' | b'"' => quote = Some(byte),
                b'$' | b'<' | b'>' if bytes.get(index + 1) == Some(&b'(') => {
                    substitution_depth += 1;
                    index += 1;
                }
                b'(' if substitution_depth > 0 => substitution_depth += 1,
                b')' if substitution_depth > 0 => substitution_depth -= 1,
                b'&' if substitution_depth == 0 => {
                    if bytes.get(index + 1) == Some(&b'&') {
                        return Some((index, ShellSeparator::And));
                    }
                    // This ampersand belongs to a descriptor redirection.
                    if index == 0 || !matches!(bytes[index - 1], b'>' | b'<') {
                        return Some((index, ShellSeparator::Unsupported));
                    }
                }
                b'|' if substitution_depth == 0 => {
                    return Some((
                        index,
                        if bytes.get(index + 1) == Some(&b'|') {
                            ShellSeparator::Unsupported
                        } else {
                            ShellSeparator::Pipe
                        },
                    ));
                }
                b';' if substitution_depth == 0 => {
                    return Some((index, ShellSeparator::Sequence));
                }
                _ => {}
            },
        }
        index += 1;
    }

    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandAnalysis {
    /// The whole command with leading safe env-assignments stripped. Used for
    /// display, persisting an allow-matching rule, and `cd` tracking.
    permission_command: String,
    /// Every command string that must clear the permission rules: the whole
    /// command plus each operator-delimited segment and each command-
    /// substitution body. Evaluated with `PermissionService::check_all` so a
    /// dangerous segment can't hide behind an allowed leading program.
    permission_commands: Vec<String>,
    /// The exact arguments of every simple command. A permission string joins
    /// them with spaces, which loses where a quoted argument starts and ends.
    simple_commands: Vec<SimpleCommand>,
    /// The same commands with the values of the variables the request sets.
    /// Empty when it sets none.
    filled_commands: Vec<SimpleCommand>,
    /// Further commands behind the permission strings. They stand for the same
    /// ones as above, written differently.
    judged_commands: Vec<SimpleCommand>,
    /// Arguments of the commands inside substitutions, for a request that is
    /// not judged as a whole.
    substituted_arguments: Vec<String>,
    tokens: Option<Vec<String>>,
    /// Text a here-document feeds to a program. It runs nothing by itself.
    here_documents: Vec<String>,
    variables: Variables,
    /// The output of another command becomes part of this one.
    substitutes: bool,
    /// Some part could not be read the way the shell reads it.
    opaque: bool,
}

/// The exact words of one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SimpleCommand {
    pub(crate) arguments: Vec<String>,
    /// How each argument was written, in the same order.
    pub(crate) words: Vec<Word>,
    /// Harmless variables set for this command only, taken off its front.
    pub(crate) assignments: Vec<Word>,
}

impl CommandAnalysis {
    /// The strings to check may be incomplete, so none proves the request safe.
    pub(crate) fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// Whether a command in the request exists to remove files.
    pub(crate) fn removes_files(&self) -> bool {
        self.simple_commands.iter().any(|command| {
            let has = |name: &str| command.arguments.iter().any(|word| word == name);
            command
                .arguments
                .iter()
                .map(|word| word.rsplit('/').next().unwrap_or(word))
                .any(|word| match word {
                    "rm" | "rmdir" | "unlink" | "shred" => true,
                    "find" => has("-delete"),
                    "git" => has("clean"),
                    _ => false,
                })
        })
    }

    pub(crate) fn variables(&self) -> &Variables {
        &self.variables
    }

    pub(crate) fn here_documents(&self) -> &[String] {
        &self.here_documents
    }

    pub(crate) fn permission_command(&self) -> &str {
        &self.permission_command
    }

    pub(crate) fn permission_commands(&self) -> &[String] {
        &self.permission_commands
    }

    /// Every simple command in the order the request lists them, followed by
    /// the ones inside its substitutions.
    pub(crate) fn simple_commands(&self) -> &[SimpleCommand] {
        &self.simple_commands
    }

    /// [`Self::simple_commands`] as they run: with the values of the variables
    /// the request sets, once for each value a variable can have.
    pub(crate) fn commands_as_run(&self) -> &[SimpleCommand] {
        if self.filled_commands.is_empty() {
            &self.simple_commands
        } else {
            &self.filled_commands
        }
    }

    /// What may be printed into another command without being seen there:
    /// `f=$(echo .env); cat $f` reads the credentials.
    pub(crate) fn substituted_arguments(&self) -> &[String] {
        &self.substituted_arguments
    }

    /// The exact arguments behind one permission string. A string that covers
    /// several commands has none; each of them has its own.
    pub(crate) fn arguments_of<'a>(
        &'a self,
        permission_command: &'a str,
    ) -> impl Iterator<Item = &'a SimpleCommand> {
        self.simple_commands
            .iter()
            .chain(&self.judged_commands)
            .filter(move |command| command.arguments.join(" ") == permission_command)
    }

    /// Whether a permission string only covers commands that are listed on
    /// their own as well.
    ///
    /// With a substitution it can say more than its parts: they show
    /// `git diff$(echo tool)` as `git diff`.
    pub(crate) fn joins_commands(&self, permission_command: &str) -> bool {
        !self.substitutes
            && !self.simple_commands.is_empty()
            && self.arguments_of(permission_command).next().is_none()
    }

    /// The program token (first word after any env-assignment prefix), or `None`
    /// when the command couldn't be tokenized.
    pub(crate) fn program(&self) -> Option<&str> {
        self.tokens
            .as_deref()
            .and_then(|tokens| tokens.first())
            .map(String::as_str)
    }
}

/// The single in-tree file a read-only `cat`/`head`/`tail` displayed, or `None`
/// when the command is not one of those, reads zero files, or reads several.
/// Context dedup uses this to collapse a repeated identical bash file read to a
/// pointer, the same way it does for the `read` tool. `grep` is deliberately
/// excluded: it is a search, not a file read.
pub(crate) fn single_read_path(command: &str, stdout: &str) -> Option<String> {
    let analysis = analyze_command(command);
    if !matches!(analysis.program(), Some("cat" | "head" | "tail")) {
        return None;
    }
    match extract_read_paths(&analysis, stdout).as_slice() {
        [operand] => Some(operand.path.clone()),
        _ => None,
    }
}

pub(crate) fn analyze_command(command: &str) -> CommandAnalysis {
    let script = Script::read(command);
    let mut opaque = false;
    let mut here_documents = Vec::new();
    let tokens = tokenize_shell(&script.text);
    let stripped_tokens = tokens.as_deref().and_then(strip_env_prefix);
    let permission_command = stripped_tokens
        .as_ref()
        .filter(|tokens| !tokens.is_empty())
        .map(|tokens| tokens.join(" "))
        .unwrap_or_else(|| command.trim().to_string());

    let mut permission_commands = Vec::new();
    let mut simple_commands = Vec::new();
    let mut joined_commands = Vec::new();
    push_unique(&mut permission_commands, permission_command.clone());
    collect_permission_commands(
        command,
        0,
        &mut permission_commands,
        &mut simple_commands,
        &mut joined_commands,
        &mut here_documents,
        &mut opaque,
    );
    let mut substitutes = has_substitution(command);
    let settled = settled_variables(command);
    let filled = Filled::read(&simple_commands, &settled);
    let mut judged = filled.clone();
    let mut substituted_arguments = Vec::new();
    // The whole request would be judged by its first word, and an assignment
    // says nothing. Judge each command with its substitutions in place instead.
    if substitutes && simple_commands.first().is_some_and(sets_only_variables) {
        substitutes = false;
        let outer =
            split_simple_commands(&extract_substitutions(&Script::read(command).text).outer);
        substituted_arguments = simple_commands
            .iter()
            .filter(|command| !outer.contains(command))
            .flat_map(|command| command.arguments.iter().skip(1).cloned())
            .collect();
        joined_commands.extend(simple_commands.iter().cloned());
        judged = Filled::read(&joined_commands, &settled);
    }
    // Rules have to match what runs, so `f=secrets; cat $f` needs a permission
    // for `cat secrets` as well.
    for command in &judged.commands {
        push_unique(&mut permission_commands, command.arguments.join(" "));
    }

    CommandAnalysis {
        permission_command,
        permission_commands,
        variables: Variables::collect(&simple_commands),
        simple_commands,
        filled_commands: filled.commands,
        judged_commands: judged.commands,
        substituted_arguments,
        tokens: stripped_tokens,
        here_documents,
        substitutes,
        opaque: opaque || filled.unclear || judged.unclear,
    }
}

/// Variables a request sets before anything else runs. Every later command
/// sees these values.
fn settled_variables(command: &str) -> Vec<String> {
    let text = Script::read(command).text;
    let mut names = Vec::new();
    // Brackets are gone from `text`, and `(x=1); echo $x` sets nothing.
    if command.replace("$(", "").contains('(') {
        return names;
    }
    let mut rest = text.as_str();
    while let Some((end, separator)) = first_shell_separator(rest) {
        let length = match separator {
            ShellSeparator::And => 2,
            ShellSeparator::Sequence => 1,
            ShellSeparator::Pipe | ShellSeparator::Unsupported => break,
        };
        let commands = split_simple_commands(&extract_substitutions(&rest[..end]).outer);
        if commands.is_empty() || !commands.iter().all(sets_only_variables) {
            break;
        }
        names.extend(
            commands
                .iter()
                .flat_map(|command| &command.arguments)
                .filter_map(|word| Some(word.split_once('=')?.0.to_string())),
        );
        rest = &rest[end + length..];
    }
    names
}

/// A command with its line structure made explicit: unquoted line breaks
/// become `;`, while comments, line continuations and here-document bodies are
/// taken out. Without this a second line would pass as arguments of the first.
/// The brackets of a `( … )` or `{ …; }` group only separate commands too.
#[derive(Debug, Default)]
struct Script {
    text: String,
    here_documents: Vec<String>,
    /// Here-document text in which the shell still runs substitutions.
    expanding: Vec<String>,
    opaque: bool,
}

#[derive(Debug)]
struct HereDocument {
    delimiter: String,
    strips_tabs: bool,
    expands: bool,
}

impl Script {
    fn read(command: &str) -> Self {
        // `$'\''` ends where this quote-only view does not expect it.
        let mut script = Self {
            opaque: command.contains("$'") && command.contains("\\'")
                || command.contains(PRINTED_MARK),
            ..Self::default()
        };
        let chars: Vec<char> = command.chars().collect();
        let mut pending: Vec<HereDocument> = Vec::new();
        let (mut single, mut double) = (false, false);
        // No command has started since the last separator.
        let mut after_separator = true;
        // Open unquoted parentheses, and whether each one groups commands.
        let mut groups: Vec<bool> = Vec::new();
        let mut index = 0;
        while let Some(&ch) = chars.get(index) {
            let next = chars.get(index + 1).copied();
            let quoted = single || double;
            match ch {
                '\\' if !single => {
                    index += 2;
                    if next != Some('\n') {
                        script.text.push(ch);
                        script.text.extend(next);
                        after_separator = false;
                    }
                    continue;
                }
                '$' if !quoted && next == Some('$') => {
                    script.text.push_str("$$");
                    after_separator = false;
                    index += 2;
                    continue;
                }
                // `$"…"` is translated text, and an ordinary string to us.
                '$' if !quoted && next == Some('"') => {
                    index += 1;
                    continue;
                }
                '$' if !quoted && next == Some('\'') => {
                    match read_escaped_string(&chars, index + 2) {
                        Some((end, text)) => {
                            script.text.push('\'');
                            script.text.push_str(&text.replace('\'', "'\\''"));
                            script.text.push('\'');
                            index = end;
                        }
                        None => {
                            script.opaque = true;
                            index += 1;
                        }
                    }
                    after_separator = false;
                    continue;
                }
                '\'' if !double => single = !single,
                '"' if !single => double = !double,
                '#' if !quoted && script.at_word_start() => {
                    while chars.get(index).is_some_and(|ch| *ch != '\n') {
                        index += 1;
                    }
                    continue;
                }
                '<' if !quoted && next == Some('<') => {
                    let operator = if chars.get(index + 2) == Some(&'<') {
                        3
                    } else {
                        2
                    };
                    script.text.extend(&chars[index..index + operator]);
                    index += operator;
                    if operator == 2 && !script.in_arithmetic() {
                        match HereDocument::read(&chars[index..]) {
                            Some(document) => pending.push(document),
                            None => script.opaque = true,
                        }
                    }
                    continue;
                }
                '(' if !quoted => {
                    let group = after_separator && next != Some('(');
                    groups.push(group);
                    if group {
                        script.text.push(' ');
                        index += 1;
                        continue;
                    }
                }
                ')' if !quoted && groups.pop() == Some(true) => {
                    script.text.push(if after_separator { ' ' } else { ';' });
                    after_separator = true;
                    index += 1;
                    continue;
                }
                '{' | '}'
                    if !quoted
                        && after_separator
                        && next.is_none_or(|ch| ch.is_whitespace() || ch == ';') =>
                {
                    script.text.push(' ');
                    index += 1;
                    continue;
                }
                '\n' if !quoted => {
                    script.text.push(if after_separator { ' ' } else { ';' });
                    after_separator = true;
                    index += 1;
                    for document in pending.drain(..) {
                        index = script.take_body(&chars, index, &document);
                    }
                    continue;
                }
                _ => {}
            }
            script.text.push(ch);
            if !quoted && matches!(ch, ';' | '|' | '&') {
                after_separator = true;
            } else if quoted || !ch.is_whitespace() {
                after_separator = false;
            }
            index += 1;
        }
        // A document without its closing line may hide ordinary commands, and
        // an open group is not the whole command.
        script.opaque |= !pending.is_empty() || groups.contains(&true);
        script
    }

    fn at_word_start(&self) -> bool {
        self.text
            .chars()
            .next_back()
            .is_none_or(|ch| ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '('))
    }

    /// `$((1 << n))` shifts bits; it opens no here-document.
    fn in_arithmetic(&self) -> bool {
        self.text
            .rfind("((")
            .is_some_and(|open| self.text.rfind("))").is_none_or(|close| close < open))
    }

    /// Moves one body out of the command and returns where the script goes on.
    fn take_body(&mut self, chars: &[char], start: usize, document: &HereDocument) -> usize {
        let mut body = String::new();
        let mut index = start;
        while index < chars.len() {
            let end = chars[index..]
                .iter()
                .position(|ch| *ch == '\n')
                .map_or(chars.len(), |offset| index + offset);
            let mut line: String = chars[index..end].iter().collect();
            index = (end + 1).min(chars.len());
            // An unescaped backslash joins the next line, which can complete
            // the delimiter or a substitution.
            while document.expands
                && index < chars.len()
                && line.chars().rev().take_while(|ch| *ch == '\\').count() % 2 == 1
            {
                line.pop();
                let next = chars[index..].iter().take_while(|ch| **ch != '\n');
                let length = next.clone().count();
                line.extend(next);
                index = (index + length + 1).min(chars.len());
            }
            let candidate = if document.strips_tabs {
                line.trim_start_matches('\t')
            } else {
                line.as_str()
            };
            if candidate == document.delimiter {
                if document.expands {
                    self.expanding.push(body.clone());
                }
                self.here_documents.push(body);
                return index;
            }
            body.push_str(&line);
            body.push('\n');
        }
        self.opaque = true;
        start
    }
}

impl HereDocument {
    /// Reads the delimiter that follows `<<`. `None` for spellings outside
    /// plain names, whose end the caller could not find reliably.
    fn read(rest: &[char]) -> Option<Self> {
        let mut chars = rest.iter().copied().peekable();
        let strips_tabs = chars.next_if_eq(&'-').is_some();
        while chars.next_if(|ch| matches!(ch, ' ' | '\t')).is_some() {}
        let quote = chars.next_if(|ch| matches!(ch, '\'' | '"' | '\\'));
        let mut delimiter = String::new();
        while let Some(ch) =
            chars.next_if(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        {
            delimiter.push(ch);
        }
        if matches!(quote, Some('\'' | '"')) && chars.next() != quote {
            return None;
        }
        let ends = chars
            .peek()
            .is_none_or(|ch| ch.is_whitespace() || is_control_char(*ch));
        (ends && !delimiter.is_empty()).then_some(Self {
            delimiter,
            strips_tabs,
            expands: quote.is_none(),
        })
    }
}

/// Reads the rest of a `$'…'` string from `start`, returning the position after
/// it and the text its escapes stand for. `None` when that is not plain text.
fn read_escaped_string(chars: &[char], start: usize) -> Option<(usize, String)> {
    let mut text = String::new();
    let mut index = start;
    // Up to `most` digits after the escape, as the character they stand for.
    let number = |from: usize, most: usize, radix: u32| {
        let digits: String = chars
            .iter()
            .skip(from)
            .take(most)
            .take_while(|ch| ch.is_digit(radix))
            .collect();
        let code = u32::from_str_radix(&digits, radix).ok()?;
        let ch = char::from_u32(code).filter(|_| code != 0)?;
        Some((from + digits.len(), ch))
    };
    loop {
        let ch = *chars.get(index)?;
        index += 1;
        match ch {
            '\'' => return Some((index, text)),
            '\\' => {
                let escape = *chars.get(index)?;
                index += 1;
                let plain = match escape {
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'e' | 'E' => '\u{1b}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\u{b}',
                    '\\' | '\'' | '"' | '?' => escape,
                    'x' | 'u' | 'U' | '0'..='7' => {
                        let (from, most, radix) = match escape {
                            'x' => (index, 2, 16),
                            'u' => (index, 4, 16),
                            'U' => (index, 8, 16),
                            _ => (index - 1, 3, 8),
                        };
                        let (end, ch) = number(from, most, radix)?;
                        // A larger byte is only part of a character.
                        if matches!(escape, 'x' | '0'..='7') && !ch.is_ascii() {
                            return None;
                        }
                        index = end;
                        ch
                    }
                    'c' => return None,
                    _ => {
                        text.push('\\');
                        escape
                    }
                };
                text.push(plain);
            }
            _ => text.push(ch),
        }
    }
}

/// Bounds how deep we descend into nested command substitutions when gathering
/// permission strings. The bodies surfaced before the limit are still checked;
/// this only stops runaway recursion on pathological input.
const MAX_SUBSTITUTION_DEPTH: usize = 8;

/// Stands in for a substitution whose body is judged as its own command.
pub(crate) const SUBSTITUTION_PLACEHOLDER: &str = "__subst__";

/// Sets the kinds below apart from ordinary text behind a substitution, as in
/// `$(cat file)plain`. A request that contains it is not read at all.
const PRINTED_MARK: char = '\u{e000}';

/// The same for a command that prints one word and no option, such as
/// `git merge-base`.
pub(crate) const PLAIN_SUBSTITUTION_PLACEHOLDER: &str = "__subst__\u{e000}plain";

/// The same for a command that prints numbers, such as `seq`.
pub(crate) const NUMBER_SUBSTITUTION_PLACEHOLDER: &str = "__subst__\u{e000}number";

/// The same for a command that prints an absolute path, such as `pwd`. It is
/// no option, but a folder name can hold a space and then one.
pub(crate) const PATH_SUBSTITUTION_PLACEHOLDER: &str = "__subst__\u{e000}path";

/// Collect the permission-check strings for `command`: the env-stripped whole,
/// each operator-delimited segment, and — recursively — the body of every
/// command substitution it contains.
fn collect_permission_commands(
    command: &str,
    depth: usize,
    out: &mut Vec<String>,
    simple_commands: &mut Vec<SimpleCommand>,
    joined_commands: &mut Vec<SimpleCommand>,
    here_documents: &mut Vec<String>,
    opaque: &mut bool,
) {
    let script = Script::read(command);
    let Extracted {
        outer,
        joined,
        mut bodies,
    } = extract_substitutions(&script.text);
    for text in &script.expanding {
        // Quotes are ordinary characters inside a here-document.
        bodies.extend(extract_substitutions(&text.replace(['\'', '"'], " ")).bodies);
    }
    *opaque |= script.opaque
        || tokenize_shell(&outer).is_none()
        || builds_program_name(&joined)
        || builds_git_option(&joined)
        || evaluates_a_value(&outer)
        || script
            .expanding
            .iter()
            .any(|text| evaluates_a_value(&text.replace(['\'', '"'], " ")));
    here_documents.extend(script.here_documents);

    if let Some(whole) = permission_string(&outer) {
        push_unique(out, whole);
    }
    for command in split_simple_commands(&outer) {
        push_unique(out, command.arguments.join(" "));
        simple_commands.push(command);
    }
    joined_commands.extend(split_simple_commands(&joined));

    if depth < MAX_SUBSTITUTION_DEPTH {
        for body in bodies {
            collect_permission_commands(
                &body,
                depth + 1,
                out,
                simple_commands,
                joined_commands,
                here_documents,
                opaque,
            );
        }
    } else {
        // Nobody looks at what is nested deeper.
        *opaque |= !bodies.is_empty();
    }
}

/// Whether the shell puts the output of another command into this one.
fn has_substitution(command: &str) -> bool {
    let script = Script::read(command);
    // Quotes are ordinary characters inside a here-document.
    !extract_substitutions(&script.text).bodies.is_empty()
        || script.expanding.iter().any(|text| {
            !extract_substitutions(&text.replace(['\'', '"'], " "))
                .bodies
                .is_empty()
        })
}

fn push_unique(out: &mut Vec<String>, value: String) {
    if !value.is_empty() && !out.contains(&value) {
        out.push(value);
    }
}

/// Env-stripped, re-joined form of a single command (no operator splitting).
/// Returns `None` for an empty/blank command.
fn permission_string(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let joined = tokenize_shell(command)
        .and_then(|tokens| strip_env_prefix(&tokens))
        .filter(|tokens| !tokens.is_empty())
        .map(|tokens| tokens.join(" "))
        .unwrap_or_else(|| trimmed.to_string());
    Some(joined)
}

/// Split a command into its shell segments at the command separators `;`,
/// `&&`, `||`, `|`, `&` (redirections stay within their segment), env-stripping
/// each. Returns an empty vec when the command can't be tokenized (e.g.
/// unbalanced quotes) — the caller still holds the whole-command string.
pub(super) fn split_command_segments(command: &str) -> Vec<String> {
    split_simple_commands(command)
        .iter()
        .map(|command| command.arguments.join(" "))
        .collect()
}

/// [`split_command_segments`] with the arguments of each segment kept apart.
fn split_simple_commands(command: &str) -> Vec<SimpleCommand> {
    let Some(tokens) = tokenize_words(&Script::read(command).text) else {
        return Vec::new();
    };
    let mut segments = Vec::new();
    let mut current = SimpleCommand::default();
    for word in tokens {
        // `2>&1` tokenizes as `2`, `>`, `&`, `1`. The ampersand is a file
        // descriptor duplication in that position, not a background-command
        // separator; retaining it avoids classifying the trailing descriptor as
        // an independent unknown executable.
        let duplicates_descriptor = word.text == "&"
            && current
                .arguments
                .last()
                .is_some_and(|previous| matches!(previous.as_str(), ">" | ">>" | ">|"));
        if !word.quoted && !duplicates_descriptor && is_command_separator(&word.text) {
            finish_segment(&mut current, &mut segments);
            continue;
        }
        current.arguments.push(word.text.clone());
        current.words.push(word);
    }
    finish_segment(&mut current, &mut segments);
    segments
}

fn is_command_separator(token: &str) -> bool {
    matches!(token, ";" | "&&" | "||" | "|" | "&")
}

fn finish_segment(current: &mut SimpleCommand, segments: &mut Vec<SimpleCommand>) {
    let SimpleCommand {
        arguments,
        mut words,
        ..
    } = std::mem::take(current);
    let arguments = strip_env_prefix(&arguments)
        .filter(|arguments| !arguments.is_empty())
        .unwrap_or(arguments);
    if !arguments.join(" ").is_empty() {
        // Only leading assignments were taken off.
        let assignments = words.drain(..words.len() - arguments.len()).collect();
        segments.push(SimpleCommand {
            arguments,
            words,
            assignments,
        });
    }
}

/// Whether a substitution is part of a program's name. `cat$(echo /tool)`
/// runs `cat/tool`, not `cat`.
fn builds_program_name(joined: &str) -> bool {
    split_simple_commands(joined).iter().any(|command| {
        if sets_only_variables(command) {
            return false;
        }
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        words
            .get(effective_program_index(&words))
            .is_some_and(|program| program.contains(SUBSTITUTION_PLACEHOLDER))
    })
}

/// Whether a substitution is part of a Git option's name. A branch can be
/// called `O./tool`, so `git grep -i$(git branch --show-current)` starts it.
fn builds_git_option(joined: &str) -> bool {
    split_simple_commands(joined).iter().any(|command| {
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        words[effective_program_index(&words).min(words.len())..]
            .split_first()
            .is_some_and(|(program, arguments)| {
                program.rsplit('/').next() == Some("git")
                    && arguments.iter().any(|word| {
                        word.starts_with('-')
                            && word
                                .split_once(SUBSTITUTION_PLACEHOLDER)
                                .is_some_and(|(before, _)| !before.contains('='))
                    })
            })
    })
}

/// A command with a placeholder for each substitution.
#[derive(Debug, Default)]
struct Extracted {
    /// Placeholders stand apart from the text around them, so that a flag
    /// such as `--hard$(…)` is still found.
    outer: String,
    /// Placeholders stay attached, as the shell would join the words.
    joined: String,
    bodies: Vec<String>,
}

impl Extracted {
    fn push(&mut self, ch: char) {
        self.outer.push(ch);
        self.joined.push(ch);
    }

    fn push_substitution(&mut self, body: String) {
        let placeholder = match printed_contents(&split_simple_commands(&body)) {
            Contents::Number => NUMBER_SUBSTITUTION_PLACEHOLDER,
            Contents::Plain => PLAIN_SUBSTITUTION_PLACEHOLDER,
            Contents::Spaced => PATH_SUBSTITUTION_PLACEHOLDER,
            Contents::Unknown => SUBSTITUTION_PLACEHOLDER,
        };
        self.bodies.push(body);
        push_placeholder(&mut self.outer, placeholder);
        self.joined.push_str(placeholder);
    }
}

/// Replace each command substitution (`$(...)`, `` `...` ``, `<(...)`, `>(...)`)
/// with a neutral placeholder token and return the placeholder-substituted
/// outer command together with the extracted substitution bodies. Single-quoted
/// spans are treated as literal text (no substitution), matching the shell.
fn extract_substitutions(command: &str) -> Extracted {
    let chars: Vec<char> = command.chars().collect();
    let mut extracted = Extracted::default();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < chars.len() {
        let c = chars[i];

        if c == '\\' && !in_single {
            extracted.push(c);
            if let Some(&next) = chars.get(i + 1) {
                extracted.push(next);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            extracted.push(c);
            i += 1;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            extracted.push(c);
            i += 1;
            continue;
        }

        if !in_single {
            if chars[i..].starts_with(&['$', '(', '(']) {
                if let Some(end) = literal_arithmetic(&chars, i) {
                    extracted.push('0');
                    i = end;
                } else {
                    // Left in place for `evaluates_a_value` to find.
                    for ch in ['$', '(', '('] {
                        extracted.push(ch);
                    }
                    i += 3;
                }
                continue;
            }
            let opens_paren_subst = matches!(c, '$' | '<' | '>') && chars.get(i + 1) == Some(&'(');
            if opens_paren_subst {
                let body_start = i + 2;
                let mut depth = 1usize;
                let mut j = body_start;
                while j < chars.len() {
                    match chars[j] {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                extracted.push_substitution(chars[body_start..j.min(chars.len())].iter().collect());
                i = j + 1;
                continue;
            }
            if c == '`'
                && let Some((end, body)) = backtick_body(&chars, i + 1, in_double)
            {
                extracted.push_substitution(body);
                i = end;
                continue;
            }
        }

        extracted.push(c);
        i += 1;
    }

    extracted
}

/// Read up to the closing backtick, returning the position after it. The shell
/// takes one level of backslashes off, so `\$(…)` inside runs as well.
fn backtick_body(chars: &[char], start: usize, in_double: bool) -> Option<(usize, String)> {
    let mut body = String::new();
    let mut index = start;
    loop {
        match *chars.get(index)? {
            '`' => return Some((index + 1, body)),
            '\\' => {
                let next = *chars.get(index + 1)?;
                if !matches!(next, '$' | '`' | '\\') && !(in_double && next == '"') {
                    body.push('\\');
                }
                body.push(next);
                index += 2;
            }
            ch => {
                body.push(ch);
                index += 1;
            }
        }
    }
}

/// Set the placeholder apart, so that `rm$(…)` does not pass for a program
/// name. In `name=$(…)` it is the value.
fn push_placeholder(outer: &mut String, placeholder: &str) {
    let word = outer
        .rsplit(|ch: char| ch.is_whitespace() || is_control_char(ch))
        .next()
        .unwrap_or_default();
    if is_env_assignment(word) {
        outer.push_str(placeholder);
    } else {
        outer.push_str(&format!(" {placeholder} "));
    }
}

/// The position after `$((…))` at `start` when it holds only numbers.
fn literal_arithmetic(chars: &[char], start: usize) -> Option<usize> {
    let expression = chars.get(start + 3..)?;
    let mut depth = 0usize;
    for (index, ch) in expression.iter().enumerate() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 => {
                return (index > 0 && expression.get(index + 1) == Some(&')'))
                    .then_some(start + 3 + index + 2);
            }
            ')' => depth -= 1,
            _ if ch.is_ascii_digit() || " +-*/%<>=!&|^~?:".contains(*ch) => {}
            _ => return None,
        }
    }
    None
}

/// Whether the shell would evaluate the value of a variable as an expression.
/// Such a value can hold `a[$(command)]`, and the shell runs that command even
/// when the value came from a file: `$((x))`, `${a[x]}`, `${text:x}`, `${!x}`
/// and `${x@P}`.
fn evaluates_a_value(text: &str) -> bool {
    let mut rest = text;
    let (mut single, mut double) = (false, false);
    while let Some(ch) = rest.chars().next() {
        let after = &rest[ch.len_utf8()..];
        rest = after;
        match ch {
            '\\' if !single => {
                let mut skipped = after.chars();
                skipped.next();
                rest = skipped.as_str();
            }
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '$' if !single
                && (after.starts_with("((")
                    || after.starts_with('[')
                    || after.strip_prefix('{').is_some_and(expansion_evaluates)) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// [`evaluates_a_value`] for the text after `${`.
fn expansion_evaluates(expansion: &str) -> bool {
    if expansion.starts_with('!') {
        return true;
    }
    let name = expansion.strip_prefix('#').unwrap_or(expansion);
    // One of the special parameters, as in `${@:n}`, or a name.
    let mut rest = name
        .strip_prefix(['@', '*', '?', '-', '$', '!'])
        .unwrap_or_else(|| {
            name.trim_start_matches(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
        });
    if let Some(subscript) = rest.strip_prefix('[') {
        let Some((index, after)) = subscript.split_once(']') else {
            return true;
        };
        if !matches!(index, "@" | "*") && !index.chars().all(|ch| ch.is_ascii_digit()) {
            return true;
        }
        rest = after;
    }
    if rest.starts_with("@P") {
        return true;
    }
    // `${x:-text}` and its relatives substitute text. Anything else after the
    // colon is an offset.
    rest.strip_prefix(':').is_some_and(|offset| {
        !offset.starts_with(['-', '=', '+', '?'])
            && !offset
                .split('}')
                .next()
                .unwrap_or_default()
                .chars()
                .all(|ch| ch.is_ascii_digit() || " :-".contains(ch))
    })
}

pub(super) fn tokenize_shell(command: &str) -> Option<Vec<String>> {
    Some(
        tokenize_words(command)?
            .into_iter()
            .map(|word| word.text)
            .collect(),
    )
}

/// A shell word. A quoted `|` is an argument, not an operator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Word {
    pub(crate) text: String,
    pub(crate) quoted: bool,
    /// Holds an expansion outside quotes, which can become several words.
    pub(crate) splits: bool,
    /// Holds a `$` the shell acts on.
    pub(crate) expands: bool,
    /// Holds an unquoted brace.
    pub(crate) braces: bool,
    /// Holds an unquoted file name pattern.
    pub(crate) globs: bool,
    /// Starts with an unquoted `name=`. Quoted, it is the name of a program.
    pub(crate) assigns: bool,
}

fn tokenize_words(command: &str) -> Option<Vec<Word>> {
    let operator = |text: String| Word {
        text,
        ..Word::default()
    };
    let mut tokens = Vec::new();
    let mut current = Word::default();
    let mut word_started = false;
    let mut chars = command.chars().peekable();
    let mut in_single_quote = false;
    let mut in_double_quote = false;

    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double_quote => {
                word_started = true;
                current.quoted = true;
                in_single_quote = !in_single_quote;
            }
            '"' if !in_single_quote => {
                word_started = true;
                current.quoted = true;
                in_double_quote = !in_double_quote;
            }
            '\\' if !in_single_quote => {
                word_started = true;
                current.quoted = true;
                current.text.push(chars.next()?);
            }
            ch if ch.is_whitespace() && !in_single_quote && !in_double_quote => {
                if word_started {
                    tokens.push(finish_word(&mut current));
                    word_started = false;
                }
            }
            ch if is_control_char(ch) && !in_single_quote && !in_double_quote => {
                if word_started {
                    tokens.push(finish_word(&mut current));
                    word_started = false;
                }
                if ch == '>' && chars.peek().is_some_and(|next| *next == '|') {
                    let next = chars.next().unwrap_or('|');
                    tokens.push(operator(format!("{ch}{next}")));
                } else if matches!(ch, '&' | '|' | '>')
                    && chars.peek().is_some_and(|next| *next == ch)
                {
                    let next = chars.next().unwrap_or(ch);
                    tokens.push(operator(format!("{ch}{next}")));
                } else {
                    tokens.push(operator(ch.to_string()));
                }
            }
            _ => {
                word_started = true;
                let bare = !in_single_quote && !in_double_quote;
                current.assigns |= ch == '=' && bare && !current.quoted && is_name(&current.text);
                current.expands |= ch == '$' && !in_single_quote;
                current.splits |= ch == '$' && bare;
                current.braces |= ch == '{' && bare;
                current.globs |= matches!(ch, '*' | '?' | '[') && bare;
                current.text.push(ch);
            }
        }
    }

    if in_single_quote || in_double_quote {
        return None;
    }
    if word_started {
        tokens.push(finish_word(&mut current));
    }

    Some(tokens)
}

fn finish_word(current: &mut Word) -> Word {
    let mut word = std::mem::take(current);
    word.splits |= !word.quoted && word.text.contains(SUBSTITUTION_PLACEHOLDER);
    word
}

fn is_control_char(ch: char) -> bool {
    matches!(ch, '|' | '&' | ';' | '<' | '>')
}

/// Normalize a single verification command after stripping only shell wrappers
/// that cannot introduce another command. This is deliberately fail-closed:
/// callers use it only to recognize commands for execution-mode promotion, not
/// to authorize or execute the normalized form.
pub(crate) fn normalize_verification_command(command: &str) -> Option<Vec<String>> {
    if command
        .chars()
        .any(|ch| matches!(ch, '\0' | '\n' | '\r' | '`'))
        || ["$(", "<(", ">("]
            .iter()
            .any(|shape| command.contains(shape))
    {
        return None;
    }

    let tokens = tokenize_shell(command)?;
    if tokens.is_empty()
        || tokens.iter().any(String::is_empty)
        || tokens.iter().any(|token| is_control_operator(token))
    {
        return None;
    }

    let mut index = 0;
    let mut saw_env = false;
    let mut saw_time = false;
    loop {
        while let Some(token) = tokens.get(index).filter(|token| is_env_assignment(token)) {
            if !is_safe_env_assignment(token) {
                return None;
            }
            index += 1;
        }

        match tokens.get(index).map(String::as_str) {
            Some("env") if !saw_env => {
                saw_env = true;
                index += 1;
                let assignment_start = index;
                while let Some(token) = tokens.get(index).filter(|token| is_env_assignment(token)) {
                    if !is_safe_env_assignment(token) {
                        return None;
                    }
                    index += 1;
                }
                if index == assignment_start
                    || tokens
                        .get(index)
                        .is_some_and(|token| token.starts_with('-'))
                {
                    return None;
                }
            }
            Some("time") if !saw_time => {
                saw_time = true;
                index += 1;
                if tokens.get(index).is_some_and(|token| token == "-p") {
                    index += 1;
                }
                if tokens
                    .get(index)
                    .is_some_and(|token| token.starts_with('-'))
                {
                    return None;
                }
            }
            _ => break,
        }
    }

    (index < tokens.len()).then(|| tokens[index..].to_vec())
}

/// A simple command and whether the shell's final status can hide its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerificationShellSegment {
    pub(crate) arguments: Vec<String>,
    pub(crate) piped_input: bool,
    pub(crate) status_masked: bool,
}

/// Recognize common formatter invocations for post-command freshness checks.
pub(super) fn may_format_files(command: &str) -> bool {
    verification_shell_segments(command).is_some_and(|segments| {
        segments.iter().any(|segment| {
            let words: Vec<_> = segment.arguments.iter().map(String::as_str).collect();
            let words = match words.as_slice() {
                ["npx" | "bunx" | "uvx", rest @ ..]
                | ["npm" | "pnpm" | "yarn", "exec", rest @ ..] => rest,
                _ => words.as_slice(),
            };
            match words {
                ["cargo" | "go", "fmt", ..]
                | ["ruff" | "biome", "format", ..]
                | ["rustfmt" | "gofmt" | "black" | "stylua", ..]
                | ["python" | "python3", "-m", "black", ..] => true,
                ["prettier", flags @ ..] => flags.contains(&"--write") || flags.contains(&"-w"),
                _ => false,
            }
        })
    })
}

/// Parse shell sequences and pipelines for verification observation only.
/// Short-circuit alternatives, substitutions and in-shell background jobs
/// are ambiguous without individual process results.
pub(crate) fn verification_shell_segments(command: &str) -> Option<Vec<VerificationShellSegment>> {
    // A shell comment can hide later operands; reject it conservatively even
    // inside quotes rather than treating text after `#` as executed commands.
    if command.contains('#') {
        return None;
    }
    let mut remaining = command;
    let mut segments = Vec::new();
    let mut piped_input = false;
    let mut last_sequence = None;
    while let Some((offset, separator)) = first_shell_separator(remaining) {
        let length = match separator {
            ShellSeparator::And => 2,
            ShellSeparator::Pipe | ShellSeparator::Sequence => 1,
            ShellSeparator::Unsupported => return None,
        };
        let status_masked = separator == ShellSeparator::Pipe;
        if separator == ShellSeparator::Sequence {
            last_sequence = Some(segments.len());
        }
        segments.push(VerificationShellSegment {
            arguments: normalize_verification_segment(&remaining[..offset])?,
            piped_input,
            status_masked,
        });
        piped_input = status_masked;
        remaining = &remaining[offset + length..];
    }
    if let Some(last_sequence) = last_sequence {
        for segment in &mut segments[..=last_sequence] {
            segment.status_masked = true;
        }
    }
    segments.push(VerificationShellSegment {
        arguments: normalize_verification_segment(remaining)?,
        piped_input,
        status_masked: false,
    });
    Some(segments)
}

/// How a command in a script follows the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptLink {
    /// It runs whatever happened before.
    Statement,
    And,
    Or,
    Pipe,
}

/// One simple command of a script. Its words may include redirections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptCommand {
    /// Where it starts in [`ShellScript::text`].
    pub(crate) offset: usize,
    pub(crate) words: Vec<String>,
    pub(crate) link: ScriptLink,
}

/// A script as one line, without comments and here-document bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellScript {
    pub(crate) text: String,
    pub(crate) commands: Vec<ScriptCommand>,
}

/// Split a script to observe the checks in it, never to authorize it.
/// `None` when it starts background jobs or cannot be read reliably.
pub(crate) fn shell_script(command: &str) -> Option<ShellScript> {
    let script = Script::read(command.trim());
    if script.opaque {
        return None;
    }
    let text = script.text;
    let mut commands = Vec::new();
    let mut offset = 0;
    let mut link = ScriptLink::Statement;
    loop {
        let remaining = &text[offset..];
        let separator = first_shell_separator(remaining);
        let end = separator.map_or(remaining.len(), |(end, _)| end);
        commands.push(ScriptCommand {
            offset,
            words: tokenize_shell(&remaining[..end])?,
            link,
        });
        let Some((end, separator)) = separator else {
            break;
        };
        let length;
        (link, length) = match separator {
            ShellSeparator::And => (ScriptLink::And, 2),
            ShellSeparator::Sequence => (ScriptLink::Statement, 1),
            ShellSeparator::Pipe => (ScriptLink::Pipe, 1),
            ShellSeparator::Unsupported if remaining[end..].starts_with("||") => {
                (ScriptLink::Or, 2)
            }
            ShellSeparator::Unsupported => return None,
        };
        offset += end + length;
    }
    Some(ShellScript { text, commands })
}

fn normalize_verification_segment(segment: &str) -> Option<Vec<String>> {
    let trimmed = segment.trim_end();
    let command = if let Some(prefix) = trimmed.strip_suffix("2>&1")
        && prefix.ends_with(char::is_whitespace)
        && !prefix.trim_end().ends_with('\\')
    {
        prefix
    } else {
        // The tokenizer handles trailing separators and escaped spaces.
        segment
    };
    normalize_verification_command(command)
}

fn strip_env_prefix(tokens: &[String]) -> Option<Vec<String>> {
    let mut index = 0;
    while let Some(token) = tokens.get(index).filter(|token| is_env_assignment(token)) {
        if !is_safe_env_assignment(token) {
            return None;
        }
        index += 1;
    }

    if tokens.get(index).is_some_and(|token| token == "env")
        && tokens
            .get(index + 1)
            .is_some_and(|token| is_env_assignment(token))
    {
        index += 1;
        while let Some(token) = tokens.get(index).filter(|token| is_env_assignment(token)) {
            if !is_safe_env_assignment(token) {
                return None;
            }
            index += 1;
        }
    }

    Some(tokens[index..].to_vec())
}

pub(super) fn is_env_assignment(token: &str) -> bool {
    let Some((name, _value)) = token.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

pub(crate) fn is_safe_env_assignment(token: &str) -> bool {
    let Some((name, value)) = token.split_once('=') else {
        return false;
    };
    // These overrides can change which executable or library runs, even when
    // the command itself looks like a routine version check or Cargo build.
    let name = name.to_ascii_uppercase();
    let changes_execution = matches!(
        name.as_str(),
        "PATH"
            | "RUSTC"
            | "RUSTC_WRAPPER"
            | "RUSTC_WORKSPACE_WRAPPER"
            | "CARGO_BUILD_RUSTC"
            | "CARGO_BUILD_RUSTC_WRAPPER"
            | "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"
            // Startup files a shell runs before its command.
            | "BASH_ENV"
            | "ENV"
            // Holds options such as `--pre`.
            | "RIPGREP_CONFIG_PATH"
            | "GIT_EXEC_PATH"
            | "GIT_DIR"
            | "GIT_CONFIG_PARAMETERS"
            | "GIT_TEMPLATE_DIR"
            | "PROMPT_COMMAND"
            | "PYTHONSTARTUP"
            | "PERL5OPT"
            | "RUBYOPT"
    ) || name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || (name.starts_with("CARGO_TARGET_") && name.ends_with("_RUNNER"))
        || loads_code(&name, value)
        || (is_integer_variable(&name) && !value.chars().all(|ch| ch.is_ascii_digit()))
        || (names_helper_program(&name) && !is_inert_helper(value));
    !changes_execution && !env_assignment_value_may_execute(value)
}

/// Whether a build or runtime variable names code to load. The usual values,
/// `RUSTFLAGS='-D warnings'` or `CC=clang`, name none in the project.
fn loads_code(name: &str, value: &str) -> bool {
    match name {
        "CC" | "CXX" | "LD" | "AR" | "HOSTCC" | "HOSTCXX" => {
            value.contains(|ch: char| ch == '/' || ch.is_whitespace())
        }
        "NODE_OPTIONS" => !value.split_whitespace().all(|option| {
            let option = option.split('=').next().unwrap_or(option);
            matches!(
                option,
                "--max-old-space-size"
                    | "--max_old_space_size"
                    | "--no-warnings"
                    | "--openssl-legacy-provider"
                    | "--enable-source-maps"
            )
        }),
        _ if name.ends_with("RUSTFLAGS") || name == "RUSTDOCFLAGS" => {
            ["link", "codegen-backend", "plugin", "@"]
                .iter()
                .any(|part| value.contains(part))
        }
        _ => {
            name.starts_with("CARGO_TARGET_")
                && name.ends_with("_LINKER")
                && value.contains(|ch: char| ch == '/' || ch.is_whitespace())
        }
    }
}

/// Variables Bash keeps as integers: it evaluates whatever they are set to.
fn is_integer_variable(name: &str) -> bool {
    matches!(
        name,
        "RANDOM" | "SRANDOM" | "OPTIND" | "HISTCMD" | "SECONDS" | "LINENO" | "BASHPID"
    )
}

/// Variables that name a program, or a configuration naming one, for Git and
/// other tools to start.
fn names_helper_program(name: &str) -> bool {
    matches!(
        name,
        "PAGER"
            | "MANPAGER"
            | "EDITOR"
            | "VISUAL"
            | "BROWSER"
            | "LESSOPEN"
            | "LESSCLOSE"
            | "SSH_ASKPASS"
            | "GIT_PAGER"
            | "GIT_EDITOR"
            | "GIT_SEQUENCE_EDITOR"
            | "GIT_EXTERNAL_DIFF"
            | "GIT_SSH"
            | "GIT_SSH_COMMAND"
            | "GIT_ASKPASS"
            | "GIT_PROXY_COMMAND"
    ) || name.starts_with("GIT_CONFIG_")
}

/// Helper values that start nothing of the project's choosing, such as the
/// common `GIT_PAGER=cat` and `GIT_EDITOR=true`.
pub(crate) fn is_inert_helper(value: &str) -> bool {
    matches!(
        value,
        "" | "cat" | "less" | "more" | "true" | "false" | ":" | "/dev/null" | "0" | "1"
    )
}

fn env_assignment_value_may_execute(value: &str) -> bool {
    value.contains("$(")
        || value.contains('`')
        || value.contains("<(")
        || value.contains(">(")
        // The output of a command can be anything, and the shell evaluates
        // some variables, such as `RANDOM`, as they are set.
        || value.contains(SUBSTITUTION_PLACEHOLDER)
}

/// A file a bash command read, tagged with whether the read covered the whole
/// file. `cat` shows the entire file (full); `head`/`tail`/`grep` show only a
/// window or the matching lines (partial), so a later whole-file `write` must
/// not treat them as if the model saw everything (P4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadOperand {
    pub(crate) path: String,
    pub(crate) full_coverage: bool,
}

pub(crate) fn extract_read_paths(analysis: &CommandAnalysis, stdout: &str) -> Vec<ReadOperand> {
    let Some(tokens) = analysis.tokens.as_deref() else {
        return Vec::new();
    };
    if tokens.iter().any(|token| is_control_operator(token)) {
        return Vec::new();
    }

    let Some(program) = tokens.first().map(String::as_str) else {
        return Vec::new();
    };

    let (paths, full_coverage) = match program {
        "cat" => (extract_simple_file_operands(&tokens[1..]), true),
        "head" | "tail" => (extract_head_tail_file_operands(&tokens[1..]), false),
        "grep" => (extract_grep_file_operands(&tokens[1..], stdout), false),
        _ => (Vec::new(), true),
    };
    paths
        .into_iter()
        .map(|path| ReadOperand {
            path,
            full_coverage,
        })
        .collect()
}

/// Files that the `cat`, `head` and `tail` parts of a longer command printed,
/// such as `ls; cat notes.md 2>/dev/null`. They count as partly read, because
/// the output of several commands is easily cut.
///
/// A part counts only when it certainly ran: the first of a `;` sequence, or
/// any of the last sequence when the whole command `succeeded`.
pub(crate) fn extract_combined_read_paths(
    analysis: &CommandAnalysis,
    succeeded: bool,
) -> Vec<ReadOperand> {
    let Some(tokens) = analysis.tokens.as_deref().map(without_stderr_redirects) else {
        return Vec::new();
    };
    // Other operators redirect the text elsewhere or make a part optional.
    // After `cd` a relative path would name a different file.
    if tokens
        .iter()
        .any(|token| is_control_operator(token) && !matches!(token.as_str(), "|" | "&&" | ";"))
        || tokens.iter().any(|token| token == "cd" || token == "pushd")
    {
        return Vec::new();
    }
    let mut sequences = tokens.split(|token| token == ";").collect::<Vec<_>>();
    while sequences.last().is_some_and(|last| last.is_empty()) {
        sequences.pop();
    }
    let last = sequences.len().saturating_sub(1);
    sequences
        .iter()
        .enumerate()
        .flat_map(|(index, sequence)| {
            let certain = if succeeded && index == last {
                usize::MAX
            } else {
                1
            };
            sequence.split(|token| token == "&&").take(certain)
        })
        .flat_map(printed_files)
        .map(|path| ReadOperand {
            path,
            full_coverage: false,
        })
        .collect()
}

/// The files whose text reaches the output of one pipeline.
fn printed_files(pipeline: &[String]) -> Vec<String> {
    let mut stages = pipeline.split(|token| token == "|");
    let files = match stages.next() {
        Some([program, operands @ ..]) => match program.as_str() {
            "cat" => extract_simple_file_operands(operands),
            "head" | "tail" => extract_head_tail_file_operands(operands),
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let shown = stages.all(|stage| {
        stage
            .first()
            .is_some_and(|program| matches!(program.as_str(), "head" | "tail"))
    });
    if shown { files } else { Vec::new() }
}

/// Drop `2>/dev/null` and `2>&1`: they do not change what was printed.
fn without_stderr_redirects(tokens: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(tokens.len());
    let mut rest = tokens;
    while let Some((token, after)) = rest.split_first() {
        let words = rest.iter().take(4).map(String::as_str).collect::<Vec<_>>();
        match words.as_slice() {
            ["2", ">", "/dev/null", ..] => rest = &rest[3..],
            ["2", ">", "&", "1"] => rest = &rest[4..],
            _ => {
                kept.push(token.clone());
                rest = after;
            }
        }
    }
    kept
}

/// Whether the command ends in a read-only pipeline into `head`.
///
/// `head` stops once it has enough, which ends the programs before it. Bonsai
/// runs commands with `pipefail`, so that shows as exit 141 although everything
/// asked for was printed. Anything that writes, builds or tests was really cut
/// short, and so was whatever `&&` holds back after an earlier pipeline.
pub(crate) fn ends_in_read_only_head(command: &str) -> bool {
    final_pipeline(command).is_some_and(|pipeline| {
        matches!(pipeline.stages.as_slice(), [_, .., last] if first_word(last) == Some("head"))
            && pipeline.is_read_only()
    })
}

/// Whether exit 1 without an error message means that a search found nothing.
///
/// `grep` and `rg` report that with exit 1 and a real problem with exit 2. The
/// search has to be in the last pipeline, and only `cd` may stand before it in
/// an `&&` list: anything else could have failed instead. A quiet search asks
/// for the exit status itself, so that one is left alone.
pub(crate) fn ends_in_read_only_search(command: &str) -> bool {
    final_pipeline(command).is_some_and(|pipeline| {
        pipeline
            .joined
            .iter()
            .all(|part| first_word(part) == Some("cd"))
            && pipeline.stages.iter().any(|stage| {
                let mut words = stage.split_whitespace();
                let searches = match words.next() {
                    Some("grep" | "egrep" | "fgrep" | "rg") => true,
                    Some("git") => words.next() == Some("grep"),
                    _ => false,
                };
                searches && !words.any(is_quiet_option)
            })
            && pipeline.is_read_only()
    })
}

fn is_quiet_option(word: &str) -> bool {
    match word.strip_prefix('-') {
        Some(long) if long.starts_with('-') => matches!(long, "-quiet" | "-silent"),
        Some(short) => short.contains('q'),
        None => false,
    }
}

fn first_word(text: &str) -> Option<&str> {
    text.split_whitespace().next()
}

/// The pipeline whose exit status a command reports.
struct FinalPipeline<'a> {
    text: &'a str,
    stages: Vec<&'a str>,
    /// Commands that `&&` puts before it.
    joined: Vec<&'a str>,
}

impl FinalPipeline<'_> {
    fn is_read_only(&self) -> bool {
        classify_bash(&analyze_command(self.text)) == RiskTier::ReadOnly
    }
}

/// `None` when the status may come from elsewhere: `||`, a background job,
/// several lines, or a pipeline that `&&` puts in front.
fn final_pipeline(command: &str) -> Option<FinalPipeline<'_>> {
    if command.contains('\n') {
        return None;
    }
    let mut pipeline_start = 0;
    let mut stage_start = 0;
    let mut stages = Vec::new();
    let mut joined = Vec::new();
    while let Some((offset, separator)) = first_shell_separator(&command[stage_start..]) {
        let end = stage_start + offset;
        let stage = command[stage_start..end].trim();
        match separator {
            ShellSeparator::Pipe => {
                stages.push(stage);
                stage_start = end + 1;
            }
            ShellSeparator::And if !stages.is_empty() => return None,
            ShellSeparator::And => {
                joined.push(stage);
                stage_start = end + 2;
                pipeline_start = stage_start;
            }
            ShellSeparator::Sequence => {
                stages.clear();
                joined.clear();
                stage_start = end + 1;
                pipeline_start = stage_start;
            }
            ShellSeparator::Unsupported => return None,
        }
    }
    stages.push(command[stage_start..].trim());
    Some(FinalPipeline {
        text: command[pipeline_start..].trim(),
        stages,
        joined,
    })
}

fn is_control_operator(token: &str) -> bool {
    matches!(
        token,
        "|" | "||" | "&&" | ";" | "<" | ">" | ">>" | ">|" | "&"
    )
}

fn extract_simple_file_operands(tokens: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut after_options = false;
    for token in tokens {
        if token == "--" {
            after_options = true;
            continue;
        }
        if !after_options && token.starts_with('-') {
            continue;
        }
        paths.push(token.clone());
    }
    paths
}

fn extract_head_tail_file_operands(tokens: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut after_options = false;
    let mut skip_next = false;

    for token in tokens {
        if skip_next {
            skip_next = false;
            continue;
        }
        if token == "--" {
            after_options = true;
            continue;
        }
        if !after_options {
            match token.as_str() {
                "-n" | "-c" | "--lines" | "--bytes" => {
                    skip_next = true;
                    continue;
                }
                _ if token.starts_with("--lines=") || token.starts_with("--bytes=") => continue,
                _ if token.starts_with('-') => continue,
                _ if token.starts_with('+') => continue,
                _ => {}
            }
        }
        paths.push(token.clone());
    }

    paths
}

fn extract_grep_file_operands(tokens: &[String], stdout: &str) -> Vec<String> {
    let Some(mut operands) = GrepOperands::parse(tokens) else {
        return Vec::new();
    };
    if operands.recursive {
        operands.paths.extend(extract_grep_output_paths(stdout));
    }
    operands.paths
}

#[derive(Default, Debug)]
struct GrepOperands {
    paths: Vec<String>,
    recursive: bool,
    has_pattern: bool,
}

impl GrepOperands {
    fn parse(tokens: &[String]) -> Option<Self> {
        let mut operands = Self::default();
        let mut tokens = tokens.iter();
        let mut after_options = false;
        while let Some(token) = tokens.next() {
            if !after_options && token == "--" {
                after_options = true;
                continue;
            }
            if !after_options && token.starts_with('-') && token != "-" {
                operands.consume_option(token, &mut tokens)?;
            } else if operands.has_pattern {
                operands.paths.push(token.clone());
            } else {
                operands.has_pattern = true;
            }
        }
        Some(operands)
    }

    fn consume_option(
        &mut self,
        token: &str,
        tokens: &mut std::slice::Iter<'_, String>,
    ) -> Option<()> {
        match token {
            "--recursive" => self.recursive = true,
            "-f" | "--file" => {
                self.paths.push(tokens.next()?.clone());
                self.has_pattern = true;
            }
            "-e" | "--regexp" => {
                tokens.next()?;
                self.has_pattern = true;
            }
            _ if let Some(cluster) = token.strip_prefix('-')
                && grep_short_cluster_has_only_flag_options(cluster) =>
            {
                self.recursive |= cluster.contains(['R', 'r']);
            }
            _ if let Some(path) = token
                .strip_prefix("-f")
                .or_else(|| token.strip_prefix("--file=")) =>
            {
                self.paths.push(path.to_string());
                self.has_pattern = true;
            }
            _ if token.starts_with("-e") || token.starts_with("--regexp=") => {
                self.has_pattern = true
            }
            _ if grep_option_requires_arg(token) => {
                tokens.next()?;
            }
            _ => {}
        }
        Some(())
    }
}

fn grep_short_cluster_has_only_flag_options(cluster: &str) -> bool {
    !cluster.is_empty()
        && cluster.chars().all(|ch| {
            matches!(
                ch,
                'E' | 'F'
                    | 'G'
                    | 'P'
                    | 'R'
                    | 'r'
                    | 'I'
                    | 'i'
                    | 'v'
                    | 'w'
                    | 'x'
                    | 'c'
                    | 'l'
                    | 'L'
                    | 'n'
                    | 'H'
                    | 'h'
                    | 'o'
                    | 'q'
                    | 's'
                    | 'a'
                    | 'b'
                    | 'u'
                    | 'U'
                    | 'Z'
                    | 'z'
                    | 'y'
            )
        })
}

fn grep_option_requires_arg(token: &str) -> bool {
    matches!(
        token,
        "-m" | "--max-count"
            | "-A"
            | "--after-context"
            | "-B"
            | "--before-context"
            | "-C"
            | "--context"
            | "-D"
            | "--devices"
            | "-d"
            | "--directories"
            | "--include"
            | "--exclude"
            | "--exclude-dir"
            | "--label"
    )
}

fn extract_grep_output_paths(stdout: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in stdout.lines() {
        let candidate = line.split_once(':').map_or(line, |(head, _)| head).trim();
        if !candidate.is_empty() {
            paths.push(candidate.to_string());
        }
        let whole_line = line.trim();
        if !whole_line.is_empty() && whole_line != candidate {
            paths.push(whole_line.to_string());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Permission, PermissionService};

    fn read_operands(command: &str) -> Vec<ReadOperand> {
        extract_read_paths(&analyze_command(command), "")
    }

    #[test]
    fn combined_commands_credit_the_files_they_certainly_printed() {
        let shown = |command: &str, succeeded: bool| {
            extract_combined_read_paths(&analyze_command(command), succeeded)
                .into_iter()
                .map(|operand| {
                    assert!(!operand.full_coverage);
                    operand.path
                })
                .collect::<Vec<_>>()
        };
        let looked_around = "ls -la && cat package.json 2>/dev/null; cat index.html 2>/dev/null";
        assert_eq!(shown(looked_around, true), ["index.html"]);
        assert_eq!(
            shown("ls && cat a.rs b.rs | head -50", true),
            ["a.rs", "b.rs"]
        );
        assert!(shown("ls && cat a.rs", false).is_empty());
        assert_eq!(shown("tail -n 5 a.rs 2>&1; false", false), ["a.rs"]);
        for command in [
            "cat a.rs > b.rs",
            "cat a.rs | wc -l",
            "test -f a.rs || cat a.rs",
            "cd sub && cat a.rs",
            "ls; echo cat a.rs",
        ] {
            assert!(shown(command, true).is_empty(), "{command}");
        }
    }

    #[test]
    fn only_a_final_search_may_report_that_nothing_matched() {
        for command in [
            "grep -rn 'account_id' --include='*.py' . | head -100",
            "rg old src",
            "cd src && git grep old",
            "ls; grep -c old a.rs 2>/dev/null",
            "cat a.rs | grep old | wc -l",
        ] {
            assert!(ends_in_read_only_search(command), "{command}");
        }
        for command in [
            "test -f a.rs && grep old a.rs",
            "grep old a.rs; false",
            "grep old a.rs || false",
            "diff a.rs b.rs",
            "echo grep",
            "grep -rq old src",
            "rg --quiet old",
            "cargo test | grep FAILED",
        ] {
            assert!(!ends_in_read_only_search(command), "{command}");
        }
    }

    #[test]
    fn only_a_final_read_only_pipeline_may_be_ended_by_head() {
        for command in [
            "grep -rn 'a|b' src | head -20",
            "ls; grep -rn 'a && b' src 2>/dev/null | sort | head",
            "git log --oneline | head -3; find . -name '*.rs' | head -5",
            "cd src && grep -rn x . | head",
        ] {
            assert!(ends_in_read_only_head(command), "{command}");
        }
        for command in [
            "cargo test | head -40",
            "npm run build 2>&1 | head",
            "cat a | tee b | head",
            "grep x a | head -1 && cat b | head",
            "grep x a | head; exit 141",
            "grep x a || cat b | head",
            "grep x a | wc -l",
            "echo '| head'",
        ] {
            assert!(!ends_in_read_only_head(command), "{command}");
        }
    }

    #[test]
    fn verification_command_normalization_accepts_safe_wrappers() {
        let cases = [
            ("cargo test --locked", vec!["cargo", "test", "--locked"]),
            (
                "RUSTFLAGS='-D warnings' cargo test --locked",
                vec!["cargo", "test", "--locked"],
            ),
            (
                "env CARGO_TERM_COLOR=never cargo clippy --all-targets",
                vec!["cargo", "clippy", "--all-targets"],
            ),
            (
                "time cargo build --release --locked",
                vec!["cargo", "build", "--release", "--locked"],
            ),
            (
                "time -p env RUST_BACKTRACE=1 cargo test",
                vec!["cargo", "test"],
            ),
            (
                "env RUST_BACKTRACE=1 time -p cargo test",
                vec!["cargo", "test"],
            ),
        ];

        for (command, expected) in cases {
            assert_eq!(
                normalize_verification_command(command),
                Some(expected.into_iter().map(str::to_string).collect()),
                "{command}"
            );
        }
    }

    #[test]
    fn verification_command_normalization_rejects_unsafe_or_compound_shapes() {
        for command in [
            "cargo test && echo done",
            "cargo test; echo done",
            "cargo test | cat",
            "cargo test > result.txt",
            "cargo test\necho done",
            "cargo test $(touch .pwned)",
            "cargo test `touch .pwned`",
            "cargo test <(printf input)",
            "env -i FOO=1 cargo test",
            "env FOO=1 -- cargo test",
            "env cargo test",
            "time -o timings cargo test",
            "time --format=%e cargo test",
            "time -p -o timings cargo test",
            "cargo '' test",
            "cargo \"\" test",
            "'' cargo test",
            "\"\" cargo test",
            "time '' cargo test",
            "'cargo test",
            "cargo test \\",
        ] {
            assert_eq!(normalize_verification_command(command), None, "{command}");
        }
    }

    #[test]
    fn verification_shell_parser_tracks_when_success_could_be_masked() {
        let direct = verification_shell_segments("cargo test 2>&1").unwrap();
        assert_eq!(direct[0].arguments, ["cargo", "test"]);
        assert!(!direct[0].status_masked);
        let conjunction = verification_shell_segments("cargo test 2>&1 && cargo check").unwrap();
        assert!(!conjunction.iter().any(|segment| segment.status_masked));
        let pipeline = verification_shell_segments("cargo test 2>&1 | tail -40").unwrap();
        assert!(pipeline[0].status_masked);
        assert!(pipeline[1].piped_input);
        let sequence = verification_shell_segments("cargo test 2>&1 && cargo check; true").unwrap();
        assert!(sequence[0].status_masked);
        assert!(sequence[1].status_masked);
        assert!(!sequence[2].status_masked);
        for command in [
            "cargo test || true",
            "cargo test > result.txt 2>&1",
            "cargo test \\ 2>&1",
            "cargo test 'unclosed 2>&1",
        ] {
            assert_eq!(verification_shell_segments(command), None, "{command}");
        }
    }

    #[test]
    fn cat_marks_full_coverage_but_head_tail_grep_mark_partial() {
        // P4: `cat` shows the whole file (a later write is safe), while
        // head/tail/grep only expose a window or matching lines, so they must
        // not satisfy the whole-file write guard.
        assert_eq!(
            read_operands("cat src/main.rs"),
            vec![ReadOperand {
                path: "src/main.rs".to_string(),
                full_coverage: true,
            }]
        );
        for partial in ["head -5 src/main.rs", "tail -5 src/main.rs"] {
            assert_eq!(
                read_operands(partial),
                vec![ReadOperand {
                    path: "src/main.rs".to_string(),
                    full_coverage: false,
                }],
                "{partial} should be partial coverage"
            );
        }
        assert_eq!(
            read_operands("grep needle src/main.rs"),
            vec![ReadOperand {
                path: "src/main.rs".to_string(),
                full_coverage: false,
            }]
        );
    }

    #[test]
    fn test_extract_cd_target() {
        assert_eq!(extract_cd_target("cd /tmp"), Some("/tmp".to_string()));
        assert_eq!(extract_cd_target("cd /tmp && ls"), Some("/tmp".to_string()));
        assert_eq!(extract_cd_target("cd /tmp; ls"), Some("/tmp".to_string()));
        assert_eq!(extract_cd_target("ls"), None);
    }

    #[test]
    fn leading_cd_and_remainder_accepts_only_simple_and_chains() {
        assert_eq!(
            leading_cd_and_remainder("cd '/tmp/project dir' && cargo fmt --all"),
            Some(("/tmp/project dir".to_string(), "cargo fmt --all"))
        );
        assert_eq!(
            leading_cd_and_remainder("cd /tmp/project && printf 'a && b'"),
            Some(("/tmp/project".to_string(), "printf 'a && b'"))
        );
        assert_eq!(leading_cd_and_remainder("cd /tmp/project; cargo fmt"), None);
        assert_eq!(
            leading_cd_and_remainder("cd -P /tmp/project && cargo fmt"),
            None
        );
        assert_eq!(leading_cd_and_remainder("printf ok && cargo fmt"), None);
    }

    #[test]
    fn command_analysis_strips_leading_env_assignments_for_permission_checks() {
        let service = PermissionService::new();
        let cargo = analyze_command("FOO=1 BAR='two words' cargo test --locked");
        let dangerous = analyze_command("FOO=1 rm -rf /");
        let env_form = analyze_command("env FOO=1 cargo test --locked");
        let unsafe_assignment = analyze_command("X=$(touch${IFS}.pwned) cargo --version");
        let unsafe_env_form = analyze_command("env X=$(touch${IFS}.pwned) cargo --version");

        assert_eq!(cargo.permission_command(), "cargo test --locked");
        assert_eq!(env_form.permission_command(), "cargo test --locked");
        assert_eq!(
            unsafe_assignment.permission_command(),
            "X=$(touch${IFS}.pwned) cargo --version"
        );
        assert_eq!(
            unsafe_env_form.permission_command(),
            "env X=$(touch${IFS}.pwned) cargo --version"
        );
        // Build/test commands intentionally fall through to `Ask`; the active
        // autonomy ceiling, not a built-in Allow rule, decides whether their
        // Low risk can run without a modal.
        assert_eq!(service.check(cargo.permission_command()), Permission::Ask);
        assert_eq!(
            service.check(dangerous.permission_command()),
            Permission::Deny
        );
    }

    #[test]
    fn compound_and_substitution_commands_are_checked_per_segment() {
        let service = PermissionService::new();
        let check = |cmd: &str| service.check_all(analyze_command(cmd).permission_commands());

        // A denied segment can't hide behind an allowed leading program.
        assert_eq!(check("echo ok && rm -rf ~"), Permission::Deny);
        assert_eq!(check("ls; rm -rf ~"), Permission::Deny);
        // Command-substitution bodies are checked too.
        assert_eq!(check("echo $(rm -rf ~)"), Permission::Deny);
        assert_eq!(check("echo `rm -rf ~`"), Permission::Deny);
        // A single-quoted substitution is literal text, so the echo is allowed.
        assert_eq!(check("echo '$(rm -rf ~)'"), Permission::Allow);
        // A confirm-required segment downgrades an otherwise-allowed chain.
        assert_eq!(check("ls && rm file.txt"), Permission::Ask);
        // Plain allowed commands stay allowed.
        assert_eq!(check("ls -la"), Permission::Allow);
        assert_eq!(check("git status"), Permission::Allow);
    }

    #[test]
    fn permission_commands_expose_segments_and_substitution_bodies() {
        let chained = analyze_command("echo x && rm -rf ~");
        assert!(
            chained
                .permission_commands()
                .iter()
                .any(|c| c == "rm -rf ~")
        );

        let substituted = analyze_command("echo $(rm -rf ~)");
        assert!(
            substituted
                .permission_commands()
                .iter()
                .any(|c| c == "rm -rf ~")
        );
    }
}
