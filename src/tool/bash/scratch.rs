//! New temp folders inside a request.
//!
//! `tmp=$(mktemp -d)` makes an empty folder with a name nobody knows before.
//! The other checks only see `$tmp`, which could be anything, so they ask about
//! `cd "$tmp"` and `rm -rf "$tmp"`. This module writes the same request with a
//! plain path instead. It is used only for the approval, never to run anything,
//! and only when the variable is sure to hold that folder wherever it is read.

use std::sync::LazyLock;

use regex::Regex;

/// Requests with more temp folders than this ask as before.
const MAX_FOLDERS: usize = 4;

/// Shell variables that change by themselves.
const LIVE_NAMES: &[&str] = &[
    "_",
    "COPROC",
    "DIRSTACK",
    "LINENO",
    "MAPFILE",
    "OLDPWD",
    "OPTARG",
    "OPTIND",
    "PIPESTATUS",
    "PWD",
    "RANDOM",
    "REPLY",
    "SECONDS",
];

/// `name=$(mktemp -d)`, with a template that names one new folder in the temp
/// folder or the working directory.
static ASSIGNMENT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let name = r"[A-Za-z0-9._-]*X{3,}[A-Za-z0-9._-]*";
    let folder = r"(?:\$\{TMPDIR:-/tmp\}/|\$TMPDIR/|/tmp/|\./)?";
    pattern(&format!(
        r#"\b([A-Za-z_][A-Za-z0-9_]*)=("?)\$\(mktemp -d(?: -t [A-Za-z0-9._][A-Za-z0-9._-]*| {folder}[A-Za-z0-9._]{name}| "{folder}[A-Za-z0-9._]{name}")?\)("?)(?: *\|\| *exit(?: [0-9]+)?)?"#
    ))
});

/// Removing exactly one new folder, as a command of its own.
static REMOVAL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let folder = r#"(?:"/tmp/bonsai-new-folder-[0-9]"|/tmp/bonsai-new-folder-[0-9])"#;
    let inner = r"(?:'/tmp/bonsai-new-folder-[0-9]'|/tmp/bonsai-new-folder-[0-9])";
    let remove = r"rm -(?:r|R|rf|fr|Rf|fR) (?:-- )?";
    pattern(&format!(
        r#"(^|;|\n|&&|\|\||\()([ \t]*)(?:{remove}{folder}|trap (?:'{remove}{folder}'|"{remove}{inner}")(?: EXIT| INT| TERM| HUP)+)([ \t]*)(;|\n|&&|\|\||\)|$)"#
    ))
});

/// Ways to move files into a folder instead of copying them. Removing the
/// folder would then remove the only copy.
static MOVES: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)\b(?:mv|move|rename|rsync|zip)\b|remove|separate-git-dir"));

/// Syntax that can keep an assignment from taking effect.
static CONDITION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(r"\b(?:if|then|else|elif|for|while|until|do|case|select|function)\b|<<")
});

fn pattern(text: &str) -> Option<Regex> {
    Regex::new(text).ok()
}

/// `command` with a plain path in the temp folder in place of every variable
/// that surely holds a new folder, and without the removal of these folders.
/// `None` when there is none, or when any doubt is left.
pub(super) fn with_new_folders(command: &str) -> Option<String> {
    // An unquoted path would fall apart at a space.
    if std::env::temp_dir()
        .to_str()
        .is_none_or(|path| path.contains(char::is_whitespace))
    {
        return None;
    }
    let mut text = command.replace("\\\n", " ");
    let mut folders = 0;
    while let Some(next) = follow_first(&text, folders) {
        folders += 1;
        if folders > MAX_FOLDERS {
            return None;
        }
        text = next;
    }
    (folders > 0).then(|| without_removals(text))
}

/// Follow the first variable that surely holds a new folder.
fn follow_first(text: &str, index: usize) -> Option<String> {
    ASSIGNMENT.as_ref()?.captures_iter(text).find_map(|found| {
        let (whole, name) = (found.get(0)?, found.get(1)?.as_str());
        let quotes_match = found.get(2)?.as_str() == found.get(3)?.as_str();
        let (before, after) = (&text[..whole.start()], &text[whole.end()..]);
        if !quotes_match || !is_certain(name, before, after) {
            return None;
        }
        let after = fill(after, name, &format!("/tmp/bonsai-new-folder-{index}"))?;
        Some(format!("{before}mktemp -d{after}"))
    })
}

/// Whether every use of `name` sees the value assigned between the two parts.
fn is_certain(name: &str, before: &str, after: &str) -> bool {
    let assigns = format!("{name}=");
    let appends = format!("{name}+=");
    if LIVE_NAMES.contains(&name)
        || name.starts_with("BASH")
        || [before, after].iter().any(|text| {
            text.contains(&assigns) || text.contains(&appends) || is_set_elsewhere(text, name)
        })
        || mentions(before, name)
    {
        return false;
    }
    let after = after.trim_start_matches([' ', '\t']);
    if !(after.is_empty() || after.starts_with([';', '\n']) || after.starts_with("&&")) {
        return false;
    }
    // It could be text in quotes or a comment, or belong to the command before.
    if before.contains(['\\', '#'])
        || before.matches('"').count() % 2 == 1
        || before.matches('\'').count() % 2 == 1
    {
        return false;
    }
    // Inside brackets, a loop or a condition it may not happen, or not here.
    let plain = before
        .replace("$(", "")
        .replace("${", "")
        .replace("&&", ";")
        .replace(">&", "")
        .replace("&>", "");
    if plain.contains(['(', '{', '|', '&', '`'])
        || CONDITION
            .as_ref()
            .is_none_or(|condition| condition.is_match(before))
    {
        return false;
    }
    let lead = before.trim_end_matches([' ', '\t']);
    if lead.trim_end().ends_with("&&") {
        // It runs only if everything in front works, as does what follows
        // behind another `&&`.
        let end = end_of_chain(after);
        !mentions(&after[end..], name)
    } else {
        lead.is_empty() || lead.ends_with([';', '\n'])
    }
}

/// Where the commands joined by `&&` stop. Text in quotes can only make this
/// come too early.
fn end_of_chain(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut joined = false;
    while index < bytes.len() {
        match (bytes[index], bytes.get(index + 1)) {
            (b'&', Some(b'&')) => {
                joined = true;
                index += 2;
                continue;
            }
            (b'\n', _) if joined => {}
            (b';' | b'\n', _) | (b'|', Some(b'|')) => return index,
            (b'&', _) if index == 0 || bytes[index - 1] != b'>' => return index,
            (byte, _) if !byte.is_ascii_whitespace() => joined = false,
            _ => {}
        }
        index += 1;
    }
    index
}

/// Whether a builtin such as `read` could give `name` another value.
fn is_set_elsewhere(text: &str, name: &str) -> bool {
    const SETTERS: &[&str] = &[
        "for",
        "select",
        "read",
        "mapfile",
        "readarray",
        "getopts",
        "printf",
        "unset",
        "declare",
        "typeset",
        "local",
        "export",
        "readonly",
        "let",
        "wait",
        "eval",
        "source",
    ];
    let words: Vec<&str> = text
        .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$' | '{')))
        .collect();
    words.iter().any(|word| SETTERS.contains(word)) && words.contains(&name)
}

fn mentions(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(at, _)| {
        text[..at].ends_with(['$', '{', '!', '#'])
            && !text[at + name.len()..].starts_with(is_name_part)
    })
}

/// `text` with `folder` for `$name` and `${name}`. Any other form, such as
/// `${name%/*}`, stands for something else.
fn fill(text: &str, name: &str, folder: &str) -> Option<String> {
    let mut filled = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        let (plain, variable) = rest.split_at(at);
        filled.push_str(plain);
        let inside = &variable[1..];
        let (bare, end) = match inside.strip_prefix('{') {
            Some(inside) => (inside, "}"),
            None => (inside, ""),
        };
        let found = bare
            .trim_start_matches(['!', '#'])
            .strip_prefix(name)
            .filter(|next| !next.starts_with(is_name_part));
        let Some(next) = found else {
            filled.push('$');
            rest = inside;
            continue;
        };
        if plain.ends_with('\\') || !bare.starts_with(name) {
            return None;
        }
        filled.push_str(folder);
        rest = next.strip_prefix(end)?;
    }
    filled.push_str(rest);
    Some(filled)
}

fn is_name_part(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// Nothing older than the request is in a new folder, so removing all of it is
/// no loss, unless files were moved there.
fn without_removals(mut text: String) -> String {
    let (Some(removal), Some(moves)) = (REMOVAL.as_ref(), MOVES.as_ref()) else {
        return text;
    };
    // The shell reads `m""v` and `m\v` as `mv`.
    if moves.is_match(&text) || moves.is_match(&text.replace(['"', '\'', '\\'], "")) {
        return text;
    }
    // Two in a row share the separator between them.
    loop {
        let next = removal.replace(&text, "${1}${2}true${3}${4}").into_owned();
        if next == text {
            return text;
        }
        text = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_folder_is_followed_to_all_its_uses() {
        for (command, expected) in [
            (
                "tmp=$(mktemp -d); cp a \"$tmp/\"; cd \"$tmp\" && sh a; rm -rf \"$tmp\"",
                "mktemp -d; cp a \"/tmp/bonsai-new-folder-0/\"; cd \"/tmp/bonsai-new-folder-0\" && sh a; true",
            ),
            (
                "make && d=\"$(mktemp -d)\" && trap 'rm -rf \"$d\"' EXIT && (cd ${d} && ls)",
                "make && mktemp -d && true && (cd /tmp/bonsai-new-folder-0 && ls)",
            ),
            (
                "a=$(mktemp -d)\nb=$(mktemp -d) || exit 1\nrm -r $a; rm -r -- \"$b\"",
                "mktemp -d\nmktemp -d\ntrue; true",
            ),
            (
                "d=$(mktemp -d \"${TMPDIR:-/tmp}/x.XXXXXX\") && ls $d $dir",
                "mktemp -d && ls /tmp/bonsai-new-folder-0 $dir",
            ),
            (
                "d=$(mktemp -d ./.t.XXXXXX); touch $d/a",
                "mktemp -d; touch /tmp/bonsai-new-folder-0/a",
            ),
        ] {
            assert_eq!(with_new_folders(command).as_deref(), Some(expected));
        }
    }

    #[test]
    fn any_doubt_about_the_value_leaves_the_request_alone() {
        for command in [
            "ls",
            "tmp=$(mktemp); cat $tmp",
            "tmp=$(mktemp -d /etc/x.XXXXXX); ls $tmp",
            "tmp=$(mktemp -d ../x.XXXXXX); ls $tmp",
            "tmp=$(mktemp -d link/x.XXXXXX); ls $tmp",
            "tmp=$(mktemp -d -p src); ls $tmp",
            "rm -rf \"$tmp\"; tmp=$(mktemp -d)",
            "echo \"; tmp=$(mktemp -d)\"; rm -rf \"$tmp\"",
            "ls # a; tmp=$(mktemp -d)\nrm -rf \"$tmp\"",
            "echo \\; tmp=$(mktemp -d); rm -rf \"$tmp\"",
            "false && tmp=$(mktemp -d); rm -rf \"$tmp\"",
            "false && tmp=$(mktemp -d) || rm -rf \"$tmp\"",
            "false &&\ntmp=$(mktemp -d)\nrm -rf \"$tmp\"",
            "false || tmp=$(mktemp -d); rm -rf \"$tmp\"",
            "(tmp=$(mktemp -d)); rm -rf \"$tmp\"",
            "if false; then\ntmp=$(mktemp -d)\nfi\nrm -rf \"$tmp\"",
            "f() {\ntmp=$(mktemp -d)\n}\nrm -rf \"$tmp\"",
            "tmp=$(mktemp -d) & rm -rf \"$tmp\"",
            "tmp=$(mktemp -d) | cat; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d) ls; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); tmp=src; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); tmp+=/../src; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); read tmp; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); for tmp in src; do rm -rf \"$tmp\"; done",
            "tmp=$(mktemp -d); unset tmp; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); rm -rf \"${tmp%/*}\"",
            "tmp=$(mktemp -d); rm -rf \"${!tmp}\"",
            "OLDPWD=$(mktemp -d); cd src; rm -rf \"$OLDPWD\"",
        ] {
            assert_eq!(with_new_folders(command), None, "{command}");
        }
    }

    #[test]
    fn only_the_whole_folder_is_removed_and_never_moved_files() {
        for command in [
            "tmp=$(mktemp -d); rm -rf \"$tmp\"/*",
            "tmp=$(mktemp -d); rm -rf \"$tmp/a\"",
            "tmp=$(mktemp -d); rm -rf \"$tmp\" src",
            "tmp=$(mktemp -d); rm -rf src \"$tmp\"",
            "tmp=$(mktemp -d); ls | xargs rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); mv src \"$tmp\"; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); m\"\"v src \"$tmp\"; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); m\\v src \"$tmp\"; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); rsync --remove-source-files -a src \"$tmp\"; rm -rf \"$tmp\"",
            "tmp=$(mktemp -d); trap 'rm -rf \"$tmp\" src' EXIT",
        ] {
            let text = with_new_folders(command).unwrap();
            assert!(text.contains("rm -rf"), "{text}");
        }
    }
}
