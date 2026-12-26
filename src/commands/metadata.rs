pub(crate) use super::registry::{
    BusyCommandBehavior, COMMANDS, CommandMenu, CommandSpec as CommandMetadata, CommandSurface,
};
use crate::model_role::ModelShortcutKey;

pub(crate) fn command_description(name: &str) -> Option<&'static str> {
    command_metadata(name).map(|command| command.description)
}

pub(crate) fn command_surface(name: &str) -> Option<&'static CommandSurface> {
    command_metadata(name).map(|command| &command.surface)
}

pub(crate) fn command_usage_hint(name: &str) -> Option<&'static str> {
    command_metadata(name).and_then(|command| command.usage_hint)
}

pub(crate) fn command_completion_preview(name: &str) -> Option<String> {
    let description = command_description(name)?;
    match command_usage_hint(name) {
        // Hints that already carry their own brackets (`[provider]`,
        // `[status|pause]`) are shown as-is; bare hints (`<path>`) get wrapped.
        Some(hint) if hint.starts_with('[') => Some(format!("{description} {hint}")),
        Some(hint) => Some(format!("{description} [{hint}]")),
        None => Some(description.to_string()),
    }
}

pub(crate) fn busy_behavior_for(input: &str) -> BusyCommandBehavior {
    super::busy::classify(input)
}

/// Map legacy command spellings to their canonical name, so renames don't
/// break muscle memory. Completion and /help advertise only canonical names.
pub(crate) fn canonical_command_name(name: &str) -> &str {
    super::registry::canonical_legacy_name(name)
}

/// Whether `name` (with its leading `/`) is taken by bonsai itself: a listed
/// command, a legacy alias, or a one-letter model shortcut. Custom commands
/// with such a name are rejected so they can never override a built-in.
pub(crate) fn is_builtin_command(name: &str) -> bool {
    command_metadata(name).is_some()
        || canonical_command_name(name) != name
        || ModelShortcutKey::from_command(name).is_some()
}

/// What `bonsai -p` does with a prompt that is a built-in command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadlessRoute {
    /// Answered in this process, without an agent run.
    Local,
    /// Starts an agent run of its own.
    AgentRun,
    /// Only makes sense in a running session; the text says what to do instead.
    Explain(&'static str),
}

/// Route `input` by the surface its command declares. `None` when it does not
/// name a built-in command.
pub(crate) fn headless_route(input: &str) -> Option<HeadlessRoute> {
    if super::registry::namespace_handler(input).is_some() {
        return Some(HeadlessRoute::Local);
    }
    let mut words = input.split_whitespace();
    let name = words.next()?;
    let Some(spec) = super::registry::dispatch_spec(name) else {
        return super::model_switch::ModelCommand::parse(input).map(|_| HeadlessRoute::Local);
    };
    Some(match spec.surface {
        CommandSurface::Both => HeadlessRoute::Local,
        CommandSurface::AgentRun if words.next().is_some() => {
            HeadlessRoute::Explain("/test and /build take no arguments.")
        }
        CommandSurface::AgentRun => HeadlessRoute::AgentRun,
        CommandSurface::TuiOnly {
            headless_message, ..
        } => HeadlessRoute::Explain(headless_message),
    })
}

/// The reply to a command nobody defines, naming the likeliest typo.
pub(crate) fn unknown_command_message(name: &str) -> String {
    let hint = closest_command(name)
        .map(|name| format!(". Did you mean {name}?"))
        .unwrap_or_default();
    format!("Unknown command: {name}{hint}")
}

fn command_metadata(name: &str) -> Option<&'static CommandMetadata> {
    super::registry::metadata_spec(name)
}

/// The advertised command a mistyped `name` most likely meant.
pub(crate) fn closest_command(name: &str) -> Option<&'static str> {
    let typed = name.to_ascii_lowercase();
    // Two slips are only a typo in a longer name; `/xy` is just unknown.
    let allowed = if typed.chars().count() >= 6 { 2 } else { 1 };
    COMMANDS
        .iter()
        .map(|spec| (typo_distance(&typed, spec.name), spec.name))
        .filter(|(distance, _)| *distance <= allowed)
        // `/modle` is one slip from both `/mode` and `/model`; swapped letters
        // are likelier than an extra one.
        .min_by_key(|(distance, name)| (*distance, name.len().abs_diff(typed.len())))
        .map(|(_, name)| name)
}

/// Edits that turn `left` into `right`: insert, delete, replace, or swap two
/// neighbors.
fn typo_distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut two_back = vec![0; right.len() + 1];
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for i in 1..=left.len() {
        let mut current = vec![i; right.len() + 1];
        for j in 1..=right.len() {
            let replaced = previous[j - 1] + usize::from(left[i - 1] != right[j - 1]);
            current[j] = replaced.min(previous[j] + 1).min(current[j - 1] + 1);
            if i > 1 && j > 1 && left[i - 1] == right[j - 2] && left[i - 2] == right[j - 1] {
                current[j] = current[j].min(two_back[j - 2] + 1);
            }
        }
        two_back = std::mem::replace(&mut previous, current);
    }
    previous[right.len()]
}

pub fn complete_command(prefix: &str) -> Option<String> {
    if !prefix.starts_with('/') {
        return None;
    }
    let lower_prefix = prefix.to_lowercase();
    let matches: Vec<String> = COMMANDS
        .iter()
        .map(|command| command.name)
        .filter(|name| name.to_lowercase().starts_with(&lower_prefix))
        .map(str::to_string)
        .collect();
    if matches.is_empty() {
        return None;
    }
    if let [single] = matches.as_slice() {
        return Some(single.clone());
    }
    let mut matches = matches;
    matches.sort();
    let common = longest_common_prefix_owned(&matches);
    // Extend to the common prefix when it is longer than what the user typed, or
    // normalize the case of an exact-but-differently-cased prefix (e.g. `/C` ->
    // `/c`); otherwise echo the prefix back so the popover stays open.
    if common.len() > prefix.len() || common != prefix {
        Some(common)
    } else {
        Some(prefix.to_string())
    }
}

/// Given candidate strings already filtered to those matching `arg`, return the
/// completion to apply: the sole match, or the longest common prefix when it
/// extends past `arg`. `None` when there is nothing to add (no matches, or the
/// common prefix is no longer than what the user already typed).
pub(crate) fn complete_from_matches(mut matches: Vec<String>, arg: &str) -> Option<String> {
    matches.sort();
    matches.dedup();
    match matches.as_slice() {
        [] => None,
        [single] => Some(single.clone()),
        _ => {
            let common = longest_common_prefix_owned(&matches);
            (common.len() > arg.len()).then_some(common)
        }
    }
}

fn longest_common_prefix_owned(strings: &[String]) -> String {
    if strings.is_empty() {
        return String::new();
    }
    let first = &strings[0];
    let mut len = first.chars().count();
    for s in &strings[1..] {
        let s_chars = s.chars().count();
        len = len.min(s_chars);
        for (i, (a, b)) in first.chars().zip(s.chars()).enumerate() {
            if a != b {
                len = len.min(i);
                break;
            }
        }
    }
    first.chars().take(len).collect()
}

#[cfg(test)]
mod tests {
    use super::closest_command;

    #[test]
    fn typos_name_the_closest_command() {
        assert_eq!(closest_command("/modle"), Some("/model"));
        assert_eq!(closest_command("/HELP"), Some("/help"));
        assert_eq!(closest_command("/autnomy"), Some("/autonomy"));
        assert_eq!(closest_command("/zzz"), None);
        assert_eq!(closest_command("/deploy-staging"), None);
    }
}
