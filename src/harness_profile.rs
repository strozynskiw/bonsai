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

/// Environment variable naming eval-only harness experiments (#265), as a
/// comma-separated list such as `efficiency,gates`. Unknown names are
/// rejected so a typo cannot silently run the wrong arm.
pub(crate) const HARNESS_EXPERIMENT_ENV: &str = "BONSAI_HARNESS_EXPERIMENT";

/// Ablation toggles layered on the `lean` profile. They exist to measure
/// which parts of the full harness earn their cost; none changes `full`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct HarnessExperiments {
    /// Add the efficiency block back to the lean persona.
    pub(crate) efficiency: bool,
    /// Keep the runtime steering layers (gates, advisories) on under lean.
    pub(crate) gates: bool,
}

impl HarnessExperiments {
    /// Parse a comma-separated experiment list.
    ///
    /// # Errors
    ///
    /// Returns the first unknown experiment name.
    pub(crate) fn parse(value: &str) -> Result<Self, UnknownHarnessProfile> {
        let mut experiments = Self::default();
        for name in value
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            match name {
                "efficiency" => experiments.efficiency = true,
                "gates" => experiments.gates = true,
                other => return Err(UnknownHarnessProfile(format!("experiment {other}"))),
            }
        }
        Ok(experiments)
    }

    /// Read experiments from `BONSAI_HARNESS_EXPERIMENT`.
    ///
    /// # Errors
    ///
    /// Returns the first unknown experiment name.
    pub(crate) fn from_env() -> Result<Self, UnknownHarnessProfile> {
        std::env::var(HARNESS_EXPERIMENT_ENV)
            .map_or(Ok(Self::default()), |value| Self::parse(&value))
    }
}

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
    fn experiments_parse_and_reject_typos() {
        let parsed = HarnessExperiments::parse(" efficiency , gates ").unwrap();
        assert!(parsed.efficiency && parsed.gates);
        assert_eq!(
            HarnessExperiments::parse("").unwrap(),
            HarnessExperiments::default()
        );
        assert!(HarnessExperiments::parse("efficency").is_err());
    }

    #[test]
    fn default_is_full() {
        assert_eq!(HarnessProfile::default(), HarnessProfile::Full);
    }
}
