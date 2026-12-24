//! Recognizes a composer draft that is a shell command.
//!
//! The submit path, the composer cue and completion share this one rule, so a
//! draft that looks like a command always runs as one.

/// The command in a `!command` draft, trimmed. A lone `!` gives an empty
/// command. Only a `!` in the first column counts: a leading space sends the
/// text to the model.
pub(crate) fn command(draft: &str) -> Option<&str> {
    draft.strip_prefix('!').map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::command;

    #[test]
    fn only_a_leading_bang_marks_a_command() {
        assert_eq!(command("!ls -la"), Some("ls -la"));
        assert_eq!(command("!  ls\n"), Some("ls"));
        assert_eq!(command("!"), Some(""));
        assert_eq!(command("! \n"), Some(""));
        assert_eq!(command(" !ls"), None);
        assert_eq!(command("run !ls"), None);
        assert_eq!(command("/help"), None);
        assert_eq!(command(""), None);
    }
}
