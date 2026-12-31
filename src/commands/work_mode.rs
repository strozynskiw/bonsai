//! `/smol`, `/tiny` and `/pure`: shortcuts to one choice, how much bonsai
//! sends along with each request.

use crate::work_mode::{WorkMode, WorkModes};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switch {
    /// The bare command.
    Toggle,
    On,
    Off,
    Status,
}

/// One of the mode commands with its argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkModeCommand {
    mode: WorkMode,
    switch: Switch,
}

impl WorkModeCommand {
    pub(crate) fn is_status(self) -> bool {
        self.switch == Switch::Status
    }

    /// The state after this command. Status leaves it alone.
    pub(crate) fn apply(self, mut modes: WorkModes) -> WorkModes {
        match self.switch {
            Switch::On => modes.enter(self.mode),
            Switch::Off => modes.leave(self.mode),
            Switch::Toggle if modes.active() == self.mode => modes.leave(self.mode),
            Switch::Toggle => modes.enter(self.mode),
            Switch::Status => {}
        }
        modes
    }

    pub(crate) fn message(self, modes: WorkModes) -> String {
        let WorkModeCommand { mode, .. } = self;
        let state = if modes.active() == mode { "on" } else { "off" };
        let opening = if self.is_status() {
            format!("{} mode is {state}.", mode.label())
        } else {
            format!("{} mode {state}.", mode.label())
        };
        format!("{opening} {}", describe(modes))
    }
}

/// What this session uses, and what the next one starts with when it differs.
pub(crate) fn describe(modes: WorkModes) -> String {
    let active = modes.active();
    let current = format!("This session: {} ({})", active.label(), active.summary());
    if active == modes.saved() {
        format!("{current}. New sessions start the same way.")
    } else {
        format!("{current}. New sessions: {}.", modes.saved().label())
    }
}

pub(crate) fn parse_work_mode_command(input: &str) -> Result<WorkModeCommand, String> {
    let name = input.split_whitespace().next().unwrap_or_default();
    let mode = name
        .strip_prefix('/')
        .and_then(WorkMode::parse)
        .filter(|mode| *mode != WorkMode::Full)
        .ok_or_else(|| "Use /smol, /tiny or /pure.".to_string())?;
    let command = format!("/{}", mode.as_str());
    let usage = format!("Usage: {command} [on|off|status]");
    let switch = match super::command_args(input, &command, &usage)?.as_slice() {
        [] => Switch::Toggle,
        ["on"] => Switch::On,
        ["off"] => Switch::Off,
        ["status"] => Switch::Status,
        _ => return Err(usage),
    };
    Ok(WorkModeCommand { mode, switch })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &str, modes: WorkModes) -> WorkModes {
        parse_work_mode_command(input).unwrap().apply(modes)
    }

    #[test]
    fn every_command_switches_its_own_mode() {
        for mode in [WorkMode::Smol, WorkMode::Tiny, WorkMode::Pure] {
            let name = mode.as_str();
            let on = run(&format!("/{name}"), WorkModes::default());
            assert_eq!(on.active(), mode);
            assert_eq!(run(&format!("/{name} on"), on), on);
            assert_eq!(run(&format!("/{name} status"), on), on);
            assert_eq!(run(&format!("/{name}"), on), WorkModes::default());
            assert_eq!(run(&format!("/{name} off"), on), WorkModes::default());
            assert_eq!(
                parse_work_mode_command(&format!("/{name} maybe")),
                Err(format!("Usage: /{name} [on|off|status]"))
            );
        }
        assert!(parse_work_mode_command("/full").is_err());
    }

    #[test]
    fn messages_name_this_session_and_the_next_one() {
        let saved = run("/smol on", WorkModes::default());
        let command = parse_work_mode_command("/pure on").unwrap();
        let modes = command.apply(saved);
        assert_eq!(
            command.message(modes),
            "Pure mode on. This session: Pure (no tools, chat only). New sessions: SMOL."
        );
        let back = parse_work_mode_command("/pure off").unwrap();
        assert_eq!(
            back.message(back.apply(modes)),
            "Pure mode off. This session: SMOL (7 tools and a short prompt). New sessions start the same way."
        );
    }
}
