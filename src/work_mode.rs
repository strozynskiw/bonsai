//! How much bonsai sends along with each request: one choice from the full
//! coding setup down to no tools at all.

/// The size of the prompt and the tool set.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkMode {
    /// The complete coding setup.
    #[default]
    Full,
    /// Short prompt, seven tools and trimmed history for small models.
    Smol,
    /// A few sentences and four tools for very small models.
    Tiny,
    /// Conversation only.
    Pure,
}

impl WorkMode {
    pub(crate) const ALL: [Self; 4] = [Self::Full, Self::Smol, Self::Tiny, Self::Pure];
    /// The names accepted everywhere, in the order of [`Self::ALL`].
    pub(crate) const NAMES: &[&str] = &["full", "smol", "tiny", "pure"];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Smol => "smol",
            Self::Tiny => "tiny",
            Self::Pure => "pure",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Smol => "SMOL",
            Self::Tiny => "Tiny",
            Self::Pure => "Pure",
        }
    }

    /// What the mode includes, in a few words.
    pub(crate) const fn summary(self) -> &'static str {
        match self {
            Self::Full => "all tools and project context",
            Self::Smol => "7 tools and a short prompt",
            Self::Tiny => "4 tools and a few sentences",
            Self::Pure => "no tools, chat only",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        Self::ALL
            .into_iter()
            .find(|mode| value.eq_ignore_ascii_case(mode.as_str()))
    }

    /// Whether new sessions keep this choice. Pure lasts for one session, so
    /// nobody finds a later session without its tools.
    pub(crate) const fn is_saved(self) -> bool {
        !matches!(self, Self::Pure)
    }

    /// Whether requests go out trimmed for a small context window.
    pub(crate) const fn is_compact(self) -> bool {
        matches!(self, Self::Smol | Self::Tiny)
    }

    /// The stored form. It extends the older on/off SMOL preference, so an
    /// earlier release reads `tiny` as off.
    pub(crate) const fn stored(self) -> &'static str {
        match self {
            Self::Smol => "on",
            Self::Tiny => "tiny",
            Self::Full | Self::Pure => "off",
        }
    }

    pub(crate) fn from_stored(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Full),
            "on" => Some(Self::Smol),
            "tiny" => Some(Self::Tiny),
            _ => None,
        }
    }

    /// The choice made for one process through the environment, if any.
    ///
    /// # Errors
    /// Returns an error that names the variable when its value is unknown.
    pub(crate) fn from_env() -> anyhow::Result<Option<Self>> {
        Self::from_variables(
            std::env::var("BONSAI_MODE").ok().as_deref(),
            std::env::var("BONSAI_SMOL").ok().as_deref(),
        )
    }

    fn from_variables(mode: Option<&str>, smol: Option<&str>) -> anyhow::Result<Option<Self>> {
        if let Some(value) = mode {
            return Self::parse(value).map(Some).ok_or_else(|| {
                anyhow::anyhow!("BONSAI_MODE must be full, smol, tiny or pure, got {value:?}")
            });
        }
        match smol.map(|value| (value, value.trim().to_ascii_lowercase())) {
            None => Ok(None),
            Some((_, value)) if value == "on" => Ok(Some(Self::Smol)),
            Some((_, value)) if value == "off" => Ok(Some(Self::Full)),
            Some((value, _)) => {
                anyhow::bail!("BONSAI_SMOL must be on or off, got {value:?}")
            }
        }
    }
}

/// The mode a session uses, and the one it returns to and new sessions start
/// with.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkModes {
    active: WorkMode,
    saved: WorkMode,
}

impl WorkModes {
    /// Start in `chosen` when one was given for this process. It never becomes
    /// the saved mode by itself.
    pub(crate) fn starting(chosen: Option<WorkMode>, saved: WorkMode) -> Self {
        Self {
            active: chosen.unwrap_or(saved),
            saved,
        }
    }

    pub(crate) const fn active(self) -> WorkMode {
        self.active
    }

    pub(crate) const fn saved(self) -> WorkMode {
        self.saved
    }

    pub(crate) fn enter(&mut self, mode: WorkMode) {
        self.active = mode;
        if mode.is_saved() {
            self.saved = mode;
        }
    }

    /// Turn `mode` off. A saved mode gives way to Full, and Pure to whatever
    /// was saved before it.
    pub(crate) fn leave(&mut self, mode: WorkMode) {
        if self.saved == mode {
            self.saved = WorkMode::Full;
        }
        if self.active == mode {
            self.active = self.saved;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_stored_values_round_trip() {
        for (mode, name) in WorkMode::ALL.into_iter().zip(WorkMode::NAMES) {
            assert_eq!(mode.as_str(), *name);
            assert_eq!(WorkMode::parse(&name.to_uppercase()), Some(mode));
            let stored = WorkMode::from_stored(mode.stored());
            assert_eq!(
                stored,
                Some(if mode.is_saved() {
                    mode
                } else {
                    WorkMode::Full
                })
            );
        }
        assert_eq!(WorkMode::parse("auto"), None);
        assert_eq!(WorkMode::from_stored("auto"), None);
    }

    #[test]
    fn leaving_pure_returns_to_the_saved_mode() {
        for saved in [WorkMode::Full, WorkMode::Smol, WorkMode::Tiny] {
            let mut modes = WorkModes::starting(None, saved);
            modes.enter(WorkMode::Pure);
            assert_eq!((modes.active(), modes.saved()), (WorkMode::Pure, saved));
            modes.leave(WorkMode::Pure);
            assert_eq!((modes.active(), modes.saved()), (saved, saved));
        }
    }

    #[test]
    fn turning_a_mode_off_only_changes_that_mode() {
        let mut modes = WorkModes::starting(None, WorkMode::Smol);
        modes.leave(WorkMode::Tiny);
        assert_eq!(modes.active(), WorkMode::Smol);
        modes.enter(WorkMode::Pure);
        modes.leave(WorkMode::Smol);
        assert_eq!(
            (modes.active(), modes.saved()),
            (WorkMode::Pure, WorkMode::Full)
        );
        modes.enter(WorkMode::Tiny);
        modes.leave(WorkMode::Tiny);
        assert_eq!(
            (modes.active(), modes.saved()),
            (WorkMode::Full, WorkMode::Full)
        );
    }

    #[test]
    fn a_choice_for_one_process_wins_over_the_saved_one() {
        let modes = WorkModes::starting(Some(WorkMode::Pure), WorkMode::Smol);
        assert_eq!(
            (modes.active(), modes.saved()),
            (WorkMode::Pure, WorkMode::Smol)
        );
        // Changing something else must not save it.
        let mut modes = WorkModes::starting(Some(WorkMode::Tiny), WorkMode::Full);
        modes.enter(WorkMode::Pure);
        assert_eq!(modes.saved(), WorkMode::Full);
        let from = |mode, smol| WorkMode::from_variables(mode, smol);
        assert_eq!(from(None, None).unwrap(), None);
        assert_eq!(from(None, Some("on")).unwrap(), Some(WorkMode::Smol));
        assert_eq!(from(None, Some("OFF")).unwrap(), Some(WorkMode::Full));
        assert_eq!(
            from(Some("tiny"), Some("on")).unwrap(),
            Some(WorkMode::Tiny)
        );
        assert!(
            from(Some("big"), None)
                .unwrap_err()
                .to_string()
                .contains("BONSAI_MODE")
        );
        assert!(
            from(None, Some("tiny"))
                .unwrap_err()
                .to_string()
                .contains("BONSAI_SMOL")
        );
    }
}
