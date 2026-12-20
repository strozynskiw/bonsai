//! `/autonomy` — the single command for the session's approval level: how much
//! the agent does without asking, from `ask` (prompt on every risky action) to
//! `yolo` (no guardrails). Replaces the previous `/mode` + `/auto-approve` pair;
//! `/yolo` remains as a one-word alias for the top level.

use crate::tool::ApprovalLevel;

pub(crate) const AUTONOMY_USAGE: &str =
    "Usage: /autonomy [ask|conservative|balanced|auto-accept|yolo|status]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutonomyCommandRequest {
    Set(ApprovalLevel),
    Status,
}

pub(crate) fn parse_autonomy_command(
    input: &str,
) -> std::result::Result<AutonomyCommandRequest, String> {
    let args = super::command_args(input, "/autonomy", AUTONOMY_USAGE)?;
    match args.as_slice() {
        [] | ["status"] => Ok(AutonomyCommandRequest::Status),
        [level] => ApprovalLevel::parse(level)
            .map(AutonomyCommandRequest::Set)
            .ok_or_else(|| AUTONOMY_USAGE.to_string()),
        _ => Err(AUTONOMY_USAGE.to_string()),
    }
}

pub(crate) fn autonomy_set_message(level: ApprovalLevel) -> String {
    format!("Autonomy set to {}.", level.label())
}

pub(crate) fn autonomy_status_message(
    level: ApprovalLevel,
    sandbox: Option<&crate::sandbox::CommandSandbox>,
) -> String {
    let mut status = format!("Autonomy is {}.", level.label());
    if let Some(sandbox) = sandbox {
        status.push_str(&format!(
            " Bash {} · {}",
            level.for_bash(sandbox.is_active()).label(),
            sandbox.network_summary()
        ));
        let effective = level.for_bash(sandbox.is_active());
        if effective.prefers_sandbox_variants() && sandbox.is_active() {
            if sandbox.auto_https_enabled() {
                status.push_str(" · Selected anonymous HTTPS reads, GitHub and npm lookups, and remote Git references can feed offline filters. Isolated Git and locked Cargo fetches can run separately.");
            } else if sandbox.auto_https_available()
                && sandbox.network_mode() == crate::sandbox::NetworkMode::Deny
            {
                status.push_str(" · /sandbox net auto enables selected anonymous HTTPS reads.");
            }
            status.push_str(" · Enter reuses listed variants, including scoped sandbox exceptions. A allows once.");
        } else if effective.prefers_variants() {
            status.push_str(" · Enter reuses listed command variants. A allows once.");
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_levels_status_and_aliases() {
        assert_eq!(
            parse_autonomy_command("/autonomy"),
            Ok(AutonomyCommandRequest::Status)
        );
        assert_eq!(
            parse_autonomy_command("/autonomy status"),
            Ok(AutonomyCommandRequest::Status)
        );
        assert_eq!(
            parse_autonomy_command("/autonomy auto-accept"),
            Ok(AutonomyCommandRequest::Set(ApprovalLevel::AutoAccept))
        );
        // input aliases carried over for muscle memory
        assert_eq!(
            parse_autonomy_command("/autonomy default"),
            Ok(AutonomyCommandRequest::Set(ApprovalLevel::Ask))
        );
        assert_eq!(
            parse_autonomy_command("/autonomy yolo"),
            Ok(AutonomyCommandRequest::Set(ApprovalLevel::Yolo))
        );
        assert!(parse_autonomy_command("/autonomy bogus").is_err());
        assert!(parse_autonomy_command("/autonomy a b").is_err());
    }

    #[test]
    fn messages_name_the_level() {
        assert_eq!(
            autonomy_set_message(ApprovalLevel::Balanced),
            "Autonomy set to balanced."
        );
    }
}
