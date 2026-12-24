//! Persisted first-run setup checkpoints and step selection.

/// Durable checkpoints that cannot be derived from provider or workspace state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstRunCheckpoint {
    /// Setup was shown once, so a saved credential preference no longer means
    /// that this installation predates it.
    Started,
    /// The user finished setup or chose to skip it.
    Completed,
}

impl FirstRunCheckpoint {
    pub(crate) const fn preference_key(self) -> &'static str {
        match self {
            Self::Started => "first_run_started",
            Self::Completed => "first_run_completed",
        }
    }
}

/// Persisted checkpoint snapshot for first-run setup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FirstRunProgress {
    pub(crate) started: bool,
    pub(crate) completed: bool,
}

/// Ordered first-run steps. Everything else starts on a safe default that the
/// steps name together with the command that changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstRunStep {
    Provider,
    /// Workspace trust, with the sandbox and autonomy in force beside it.
    Safety,
}

impl FirstRunStep {
    pub(crate) const TOTAL: usize = 2;

    pub(crate) const fn choice_count(self) -> usize {
        match self {
            Self::Provider | Self::Safety => 3,
        }
    }

    pub(crate) const fn number(self) -> usize {
        match self {
            Self::Provider => 1,
            Self::Safety => 2,
        }
    }
}

/// Decide whether a user needs setup and where a resumed one continues.
/// Existing installations that chose credential storage before guided setup
/// shipped are treated as complete unless setup was explicitly started.
pub(crate) fn initial_step(
    progress: FirstRunProgress,
    has_credential_preference: bool,
    has_authorized_provider: bool,
) -> Option<FirstRunStep> {
    if progress.completed || (!progress.started && has_credential_preference) {
        return None;
    }
    Some(if has_authorized_provider {
        FirstRunStep::Safety
    } else {
        FirstRunStep::Provider
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_install_connects_then_reviews_safety() {
        let mut progress = FirstRunProgress::default();
        assert_eq!(
            initial_step(progress, false, false),
            Some(FirstRunStep::Provider)
        );
        // Keys found in the environment count as connected.
        assert_eq!(
            initial_step(progress, false, true),
            Some(FirstRunStep::Safety)
        );
        progress.started = true;
        assert_eq!(
            initial_step(progress, true, true),
            Some(FirstRunStep::Safety),
            "choosing a credential store halfway does not end setup"
        );
        progress.completed = true;
        assert_eq!(initial_step(progress, true, false), None);
    }

    #[test]
    fn existing_installations_are_not_forced_into_setup() {
        assert_eq!(initial_step(FirstRunProgress::default(), true, false), None);
    }
}
