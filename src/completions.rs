//! Generate offline shell completions from the CLI help catalog.
use std::fmt::Write as _;

use crate::cli::help::{PAGES, Page, children};

/// Shells with first-party completion output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl CompletionShell {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }
}

/// Render a completion script without consulting user configuration or the network.
pub(crate) fn render(shell: CompletionShell) -> String {
    let mut pages: Vec<_> = PAGES
        .iter()
        .filter(|page| !matches!(page.path, "print" | "tui"))
        .collect();
    // Try the longest command first, so "serve token mint" wins over "serve".
    pages.sort_by_key(|page| std::cmp::Reverse(page.path.len()));
    match shell {
        CompletionShell::Fish => fish(&pages),
        CompletionShell::Bash | CompletionShell::Zsh => bash_or_zsh(shell, &pages),
    }
}

fn root_words() -> Vec<&'static str> {
    children("")
        .map(|(name, _)| name)
        .chain(["-V", "--version"])
        .collect()
}

fn words(page: &Page) -> Vec<&'static str> {
    match page.path {
        "help" => children("")
            .map(|(name, _)| name)
            .chain(["tui", "print"])
            .collect(),
        "completions" => vec!["bash", "zsh", "fish"],
        path => children(path).map(|(name, _)| name).collect(),
    }
}

fn flags(page: &Page) -> impl Iterator<Item = &'static str> + '_ {
    page.options().flat_map(|(syntax, _)| {
        syntax
            .split_ascii_whitespace()
            .take_while(|word| word.starts_with('-'))
            .map(|word| word.trim_end_matches(','))
    })
}

const VALUES: &[(&str, &str)] = &[
    ("--output-format", "text json stream-json"),
    ("--autonomy", "ask conservative balanced auto-accept yolo"),
    ("--isolation", "auto worktree off"),
    (
        "--effort",
        "default off on minimal low medium high xhigh max ultra",
    ),
    ("--mode", "mock live replay"),
    ("--report", "full brief"),
    ("--format", "md markdown json"),
];

fn bash_or_zsh(shell: CompletionShell, pages: &[&Page]) -> String {
    let mut script = String::from(if shell == CompletionShell::Bash {
        BASH
    } else {
        ZSH
    });
    if shell == CompletionShell::Zsh {
        script.push_str(
            "  if (( CURRENT == 2 )) && [[ \"$PREFIX\" != -* ]]; then\n    local -a commands=(\n",
        );
        for (name, page) in children("") {
            let description = page
                .summary
                .lines()
                .next()
                .unwrap_or_default()
                .replace('\'', "'\\''");
            let _ = writeln!(script, "      '{name}:{description}'");
        }
        script.push_str("    )\n    _describe 'bonsai command' commands\n    return\n  fi\n");
    }
    let mut start = root_words();
    let mut print = Vec::new();
    for page in PAGES
        .iter()
        .filter(|page| matches!(page.path, "print" | "tui"))
    {
        for flag in flags(page) {
            if page.path == "print" {
                print.push(flag);
            }
            if !start.contains(&flag) {
                start.push(flag);
            }
        }
    }
    script.push_str("  case \"$line \" in\n");
    for page in pages {
        let nested = children(page.path)
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        if !nested.is_empty() {
            let _ = writeln!(
                script,
                "    'help {} '*) choices='{}' ;;",
                page.path,
                nested.join(" ")
            );
        }
    }
    for page in pages {
        let options: Vec<_> = words(page).into_iter().chain(flags(page)).collect();
        let _ = writeln!(
            script,
            "    '{} '*) choices='{}' ;;",
            page.path,
            options.join(" ")
        );
    }
    let _ = writeln!(
        script,
        "    '-p '*|'--print '*|'--print='*|*' -p '*|*' --print '*) choices='{}' ;;",
        print.join(" ")
    );
    let _ = writeln!(script, "    *) choices='{}' ;;\n  esac", start.join(" "));
    script.push_str("  choices=\"$choices -h --help\"\n  case \"$prev\" in\n");
    for (flag, values) in VALUES {
        let _ = writeln!(script, "    {flag}) choices='{values}' ;;");
    }
    script.push_str("  esac\n");
    if shell == CompletionShell::Bash {
        script.push_str("  COMPREPLY=( $(compgen -W \"$choices\" -- \"$cur\") )\n}\ncomplete -F _bonsai bonsai\n");
    } else {
        script.push_str("  compadd -- ${=choices}\n}\ncompdef _bonsai bonsai\n");
    }
    script
}

const BASH: &str = r#"_bonsai() {
  local cur prev line choices
  cur="${COMP_WORDS[COMP_CWORD]}"
  prev="${COMP_WORDS[COMP_CWORD-1]:-}"
  line="${COMP_WORDS[*]:1:COMP_CWORD-1}"
"#;

const ZSH: &str = r#"#compdef bonsai
_bonsai() {
  local prev="$words[CURRENT-1]" line="" choices
  if (( CURRENT > 2 )); then
    line="${(j: :)words[2,CURRENT-1]}"
  fi
"#;

fn fish(pages: &[&Page]) -> String {
    let mut script = String::from(
        "function __fish_bonsai_at\n    set -l words (commandline -opc)\n    set -l line (string join ' ' -- $words[2..-1])\n    switch \"$line \"\n",
    );
    // Complete just the next word of the topic after "help". A parent
    // command's flags do not apply to a help request.
    script.push_str(
        "        case 'help *'\n            test \"$argv[1]\" = \"$line\"\n            return\n",
    );
    for page in pages.iter().filter(|page| page.path != "help") {
        let _ = writeln!(
            script,
            "        case '{} *'\n            test \"$argv[1]\" = '{}'\n            return",
            page.path, page.path
        );
    }
    script.push_str(
        r#"        case '-p *' '--print *' '--print=*' '* -p *' '* --print *'
            contains -- print $argv
            return
    end
    contains -- root $argv
end
complete -c bonsai -f
complete -c bonsai -s h -l help -d 'Show help'
complete -c bonsai -n '__fish_bonsai_at root' -s V -l version -d 'Show version'
"#,
    );
    for (name, page) in children("") {
        let description = page
            .summary
            .lines()
            .next()
            .unwrap_or_default()
            .replace('\'', "\\'");
        let _ = writeln!(
            script,
            "complete -c bonsai -n 'test (count (commandline -opc)) -eq 1' -a {name} -d '{description}'"
        );
    }
    for page in PAGES {
        let condition = match page.path {
            "tui" => "root".to_string(),
            "print" => "root print".to_string(),
            command => format!("\"{command}\""),
        };
        let prefix = format!("complete -c bonsai -n '__fish_bonsai_at {condition}'");
        let names = words(page);
        if !names.is_empty() {
            let _ = writeln!(script, "{prefix} -a '{}'", names.join(" "));
        }
        let topics: Vec<_> = children(page.path).map(|(name, _)| name).collect();
        if !topics.is_empty() {
            let _ = writeln!(
                script,
                "complete -c bonsai -n '__fish_bonsai_at \"help {}\"' -a '{}'",
                page.path,
                topics.join(" ")
            );
        }
        for (syntax, _) in page.options() {
            let mut line = prefix.clone();
            for word in syntax.split_ascii_whitespace() {
                if let Some(long) = word.strip_prefix("--") {
                    let _ = write!(line, " -l {long}");
                    if let Some((_, values)) = VALUES.iter().find(|(flag, _)| *flag == word) {
                        let _ = write!(line, " -xa '{values}'");
                        break;
                    }
                } else if let Some(short) = word.strip_prefix('-') {
                    let _ = write!(line, " -s {}", short.trim_end_matches(','));
                } else if !word.starts_with('[') {
                    line.push_str(
                        if matches!(word, "<pem>" | "<path>" | "<dir>" | "<folder>") {
                            " -rF"
                        } else {
                            " -x"
                        },
                    );
                }
            }
            let _ = writeln!(script, "{line}");
        }
    }
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shell_covers_the_stable_top_level_surface() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
        ] {
            let script = render(shell);
            for token in [
                "sessions",
                "work",
                "export",
                "web",
                "ui",
                "eval",
                "model-catalog",
                "doctor",
                "trust",
                "update",
                "recovery",
                "completions",
                "serve",
                "acp",
                "review",
                "external",
                "bug",
            ] {
                assert!(script.contains(token), "{shell:?} omits {token}");
            }
            for option in [
                "output-format",
                "autonomy",
                "isolation",
                "reduced-motion",
                "screen-reader",
            ] {
                assert!(script.contains(option), "{shell:?} omits --{option}");
            }
            assert!(script.ends_with('\n'));
        }
    }

    #[test]
    fn command_help_completes_nested_topics() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
        ] {
            let script = render(shell);
            for (topic, subcommands) in [
                ("help serve token", "mint revoke"),
                ("help work", "issue"),
                ("help eval adapter", "import-scorecard"),
            ] {
                assert!(
                    script
                        .lines()
                        .any(|line| line.contains(topic) && line.contains(subcommands)),
                    "{shell:?} omits {topic}"
                );
            }
        }
    }

    #[test]
    fn command_help_options_are_available_in_all_shells() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
        ] {
            let script = render(shell);
            for name in [
                "recheck",
                "help",
                "no-open",
                "history-json",
                "gc",
                "tls-cert",
                "mint",
                "replay-dir",
                "import-scorecard",
                "verify-retries",
                "prompt-budget",
                "add-dir",
                "include-log",
                "approve",
                "agents",
                "unlimited-time",
            ] {
                assert!(script.contains(name), "{shell:?} omits {name}");
            }
        }
    }

    #[test]
    fn every_documented_flag_has_a_shell_completion() {
        let bash = render(CompletionShell::Bash);
        let zsh = render(CompletionShell::Zsh);
        let fish = render(CompletionShell::Fish);
        for page in PAGES {
            for flag in flags(page) {
                let declaration = match flag.strip_prefix("--") {
                    Some(long) => format!(" -l {long}"),
                    None => format!(" -s {}", &flag[1..]),
                };
                assert!(
                    bash.contains(flag) && zsh.contains(flag) && fish.contains(&declaration),
                    "{} omits {flag}",
                    page.path
                );
            }
        }
    }

    #[test]
    fn shell_names_parse_strictly() {
        assert_eq!(CompletionShell::parse("bash"), Some(CompletionShell::Bash));
        assert_eq!(CompletionShell::parse("zsh"), Some(CompletionShell::Zsh));
        assert_eq!(CompletionShell::parse("fish"), Some(CompletionShell::Fish));
        assert_eq!(CompletionShell::parse("Bash"), None);
    }
}
