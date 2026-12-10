//! Harness profiles: which prompt, tool surface and runtime steering layers
//! the agent runs with (#265).
//!
//! `Full` is today's harness. `Lean` is the benchmark-gated simplification
//! target, and `Pure` the minimal reference agent. Profiles change *what the
//! model sees*, never the safety boundary: permissions, sandbox, write scope
//! and untrusted-content framing are identical in every profile.

use std::fmt;
use std::str::FromStr;

/// Environment variable that selects the startup profile on every surface.
pub(crate) const HARNESS_PROFILE_ENV: &str = "BONSAI_HARNESS_PROFILE";

/// The harness variant an agent runs with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) enum HarnessProfile {
    /// Current production harness: full persona, full tool surface, all steering.
    #[default]
    Full,
    /// Slim persona and tool surface, report-only steering.
    Lean,
    /// Minimal reference coding agent.
    Pure,
}

/// An unrecognized profile name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown harness profile '{0}'; expected one of: full, lean, pure")]
pub(crate) struct UnknownHarnessProfile(pub(crate) String);

/// Built-in coding tools the `lean` profile leaves out. Everything else —
/// the core tools, user MCP servers and extensions — stays. Each entry is a
/// hypothesis that Tier A ablation confirms or rejects.
pub(crate) const LEAN_DROPPED_TOOLS: &[&str] = &[
    "apply_patch",
    "diagnostics",
    "git",
    "memory_write",
    "peers",
    "project_info",
    "read_region",
    "read_symbol",
    "set_session_title",
    "start_new_plan",
    "symbol_search",
];

impl HarnessProfile {
    /// Every profile, in declaration order.
    pub(crate) const ALL: [Self; 3] = [Self::Full, Self::Lean, Self::Pure];

    /// Stable lowercase name used on the CLI, in env vars and in reports.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Lean => "lean",
            Self::Pure => "pure",
        }
    }

    /// Read the startup profile from `BONSAI_HARNESS_PROFILE`.
    ///
    /// # Errors
    ///
    /// Returns [`UnknownHarnessProfile`] when the variable is set to a value
    /// that is not a profile name, so a typo never silently runs `full`.
    pub(crate) fn from_env() -> Result<Option<Self>, UnknownHarnessProfile> {
        match std::env::var(HARNESS_PROFILE_ENV) {
            Ok(value) if !value.trim().is_empty() => value.parse().map(Some),
            _ => Ok(None),
        }
    }
}

impl FromStr for HarnessProfile {
    type Err = UnknownHarnessProfile;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        Self::ALL
            .into_iter()
            .find(|profile| profile.as_str().eq_ignore_ascii_case(value))
            .ok_or_else(|| UnknownHarnessProfile(value.to_string()))
    }
}

impl fmt::Display for HarnessProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for profile in HarnessProfile::ALL {
            assert_eq!(profile.as_str().parse::<HarnessProfile>(), Ok(profile));
            assert_eq!(profile.to_string(), profile.as_str());
        }
    }

    #[test]
    fn parsing_is_trimmed_and_case_insensitive() {
        assert_eq!(" Lean ".parse::<HarnessProfile>(), Ok(HarnessProfile::Lean));
    }

    #[test]
    fn unknown_name_is_an_error() {
        let err = "slim".parse::<HarnessProfile>().unwrap_err();
        assert_eq!(err, UnknownHarnessProfile("slim".to_string()));
        assert!(err.to_string().contains("full, lean, pure"));
    }

    #[test]
    fn default_is_full() {
        assert_eq!(HarnessProfile::default(), HarnessProfile::Full);
    }
}
