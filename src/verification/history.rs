//! What earlier runs of a project's checks say about them: how long one takes,
//! and whether it fails without a reason.
//!
//! This changes only the order and the advice. Which checks are required, and
//! when one has passed, stays as configured.

use std::collections::HashMap;
use std::time::Duration;

use super::{VerificationCheck, command_key};

/// The latest runs of a check that count.
const RECENT: usize = 20;
/// Fewer timed runs than this say nothing about the next one.
const MIN_TIMED: usize = 3;
/// One failure that went away may be a coincidence.
const MIN_UNSTABLE: usize = 2;
/// Below this, running a part of the checks first saves no time: that is a step
/// of its own for the model.
const QUICK: Duration = Duration::from_secs(20);
/// How long Bonsai runs checks on its own after an edit, all of them together.
pub(crate) const UNASKED_LIMIT: Duration = Duration::from_secs(60);
/// Close enough to the shell tool's own limit to be cut off.
const SLOW: Duration = Duration::from_secs(30);
/// The longest limit the shell tool accepts, in seconds.
const MAX_TIMEOUT_SECS: u64 = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PastOutcome {
    Passed,
    Failed,
    /// It failed, then passed on the same files.
    Unstable,
}

/// One finished check of an earlier run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PastCheck {
    pub(crate) command: String,
    pub(crate) outcome: PastOutcome,
    /// `None` when it is not known, or when a check before it did part of the
    /// work.
    pub(crate) duration: Option<Duration>,
}

/// How often a check failed and then passed without a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Instability {
    unstable: usize,
    runs: usize,
}

impl std::fmt::Display for Instability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { unstable, runs } = self;
        write!(
            f,
            "in {unstable} of its last {runs} runs it failed and then passed without a change"
        )
    }
}

/// The recent runs of a project's checks, by command.
#[derive(Debug, Default)]
pub(crate) struct CheckHistory {
    recent: HashMap<String, Vec<PastCheck>>,
}

impl CheckHistory {
    /// `checks` start with the latest.
    pub(crate) fn new(checks: impl IntoIterator<Item = PastCheck>) -> Self {
        let mut recent: HashMap<String, Vec<PastCheck>> = HashMap::new();
        for check in checks {
            let runs = recent.entry(command_key(&check.command)).or_default();
            if runs.len() < RECENT {
                runs.push(check);
            }
        }
        Self { recent }
    }

    fn runs(&self, command: &str) -> &[PastCheck] {
        self.recent
            .get(&command_key(command))
            .map_or(&[], Vec::as_slice)
    }

    /// How long `command` usually takes when it passes.
    pub(crate) fn usual_duration(&self, command: &str) -> Option<Duration> {
        let mut durations: Vec<Duration> = self
            .runs(command)
            .iter()
            .filter(|run| run.outcome == PastOutcome::Passed)
            .filter_map(|run| run.duration)
            .collect();
        durations.sort_unstable();
        (durations.len() >= MIN_TIMED).then(|| durations[durations.len() / 2])
    }

    /// `None` for a check whose failures so far had a reason.
    pub(crate) fn instability(&self, command: &str) -> Option<Instability> {
        let runs = self.runs(command);
        let unstable = runs
            .iter()
            .filter(|run| run.outcome == PastOutcome::Unstable)
            .count();
        (unstable >= MIN_UNSTABLE).then_some(Instability {
            unstable,
            runs: runs.len(),
        })
    }

    /// How long `checks` take together, when that is known for each.
    pub(crate) fn usual_total(&self, checks: &[VerificationCheck]) -> Option<Duration> {
        checks
            .iter()
            .map(|check| self.usual_duration(&check.command))
            .sum()
    }

    /// Whether `checks` are over so soon that nothing has to come before them.
    pub(crate) fn are_quick(&self, checks: &[VerificationCheck]) -> bool {
        self.usual_total(checks).is_some_and(|total| total < QUICK)
    }

    /// Whether nothing speaks against `checks` finishing within the time that
    /// Bonsai runs them on its own. One that never ran gets a try.
    pub(crate) fn may_run_unasked(&self, checks: &[VerificationCheck]) -> bool {
        let expected = |check: &VerificationCheck| {
            self.usual_duration(&check.command).or_else(|| {
                let runs = self.runs(&check.command);
                runs.iter().find_map(|run| run.duration)
            })
        };
        checks.iter().filter_map(expected).sum::<Duration>() < UNASKED_LIMIT
    }

    /// Whether `command` takes so long that other work should go on meanwhile.
    pub(crate) fn is_slow(&self, command: &str) -> bool {
        self.usual_duration(command)
            .is_some_and(|usual| usual >= SLOW)
    }

    /// What the model should know before it runs `checks`.
    pub(crate) fn advice(&self, checks: &[VerificationCheck]) -> Option<String> {
        let mut lines = Vec::new();
        for VerificationCheck { command, .. } in checks {
            if let Some(usual) = self.usual_duration(command).filter(|usual| *usual >= SLOW) {
                let timeout = (usual.as_secs() * 2).min(MAX_TIMEOUT_SECS);
                lines.push(format!(
                    "- {command:?} usually takes {}. Set `timeout` to {timeout}.",
                    about(usual)
                ));
            }
            if let Some(instability) = self.instability(command) {
                lines.push(format!("- {command:?} is unstable: {instability}."));
            }
        }
        (!lines.is_empty())
            .then(|| format!("From earlier runs in this project:\n{}", lines.join("\n")))
    }
}

/// A duration the way people say it, such as `about 4 min`.
pub(crate) fn about(duration: Duration) -> String {
    let secs = duration.as_secs_f64();
    if secs < 90.0 {
        format!("about {} s", (secs.round() as u64).max(1))
    } else {
        format!("about {} min", (secs / 60.0).round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn past(command: &str, outcome: PastOutcome, secs: impl Into<Option<u64>>) -> PastCheck {
        PastCheck {
            command: command.to_owned(),
            outcome,
            duration: secs.into().map(Duration::from_secs),
        }
    }

    fn checks(commands: &[&str]) -> Vec<VerificationCheck> {
        commands
            .iter()
            .map(|command| VerificationCheck {
                name: "Tests".to_owned(),
                command: (*command).to_owned(),
            })
            .collect()
    }

    #[test]
    fn the_usual_time_is_that_of_the_middle_passing_run() {
        use PastOutcome::{Failed, Passed, Unstable};
        let mut runs = vec![
            past("cargo test", Passed, 240),
            past("cargo test", Failed, 2),
            past("cargo  test", Passed, 9_000),
            past("cargo test", Unstable, 1),
            past("cargo test", Passed, None),
        ];
        assert_eq!(
            CheckHistory::new(runs.clone()).usual_duration("cargo test"),
            None,
            "two timed runs are not enough"
        );
        runs.push(past("cargo test", Passed, 200));
        let history = CheckHistory::new(runs);
        assert_eq!(
            history.usual_duration(" cargo test "),
            Some(Duration::from_secs(240))
        );
        assert_eq!(history.usual_duration("cargo test -p a"), None);
        assert_eq!(
            history.usual_total(&checks(&["cargo test", "npm test"])),
            None
        );
    }

    #[test]
    fn a_check_that_ran_out_of_time_is_not_tried_again() {
        use PastOutcome::{Failed, Passed};
        let may_run = |runs: Vec<PastCheck>| {
            CheckHistory::new(runs).may_run_unasked(&checks(&["cargo test", "npm test"]))
        };
        assert!(may_run(vec![]), "nothing is known yet");
        assert!(!may_run(vec![past("cargo test", Failed, 60)]));
        assert!(!may_run(vec![
            past("cargo test", Passed, 35),
            past("npm test", Passed, 30),
        ]));
        // The first build was slow, and it has passed quickly since.
        assert!(may_run(vec![
            past("cargo test", Passed, 4),
            past("cargo test", Failed, 60),
        ]));
        let mut runs = vec![past("cargo test", Failed, 60)];
        runs.extend((0..3).map(|_| past("cargo test", Passed, 4)));
        assert!(may_run(runs), "one bad day does not count");
    }

    #[test]
    fn a_check_is_unstable_from_the_second_time_on_and_can_recover() {
        use PastOutcome::{Passed, Unstable};
        let once = [past("t", Unstable, 1), past("t", Passed, 1)];
        assert_eq!(CheckHistory::new(once).instability("t"), None);
        let twice = [
            past("t", Unstable, 1),
            past("t", Passed, 1),
            past("t", Unstable, 1),
        ];
        assert_eq!(
            CheckHistory::new(twice.clone())
                .instability("t")
                .unwrap()
                .to_string(),
            "in 2 of its last 3 runs it failed and then passed without a change"
        );
        let stable_since = (0..RECENT).map(|_| past("t", Passed, 1)).chain(twice);
        assert_eq!(CheckHistory::new(stable_since).instability("t"), None);
    }

    #[test]
    fn advice_names_only_what_the_next_run_needs() {
        use PastOutcome::{Passed, Unstable};
        let runs =
            |command: &'static str, secs: u64| (0..3).map(move |_| past(command, Passed, secs));
        let history = CheckHistory::new(
            runs("quick", 9)
                .chain(runs("slow", 250))
                .chain(runs("slower", 700))
                .chain([past("odd", Unstable, 1), past("odd", Unstable, 1)]),
        );
        assert!(history.are_quick(&checks(&["quick", "quick"])));
        assert!(!history.are_quick(&checks(&["quick", "slow"])));
        assert!(!history.are_quick(&checks(&["quick", "new"])));
        assert!(history.is_slow("slow") && !history.is_slow("quick") && !history.is_slow("new"));
        assert_eq!(history.advice(&checks(&["quick", "new"])), None);
        assert_eq!(
            history.advice(&checks(&["slow", "slower", "odd"])).unwrap(),
            "From earlier runs in this project:\n\
             - \"slow\" usually takes about 4 min. Set `timeout` to 500.\n\
             - \"slower\" usually takes about 12 min. Set `timeout` to 900.\n\
             - \"odd\" is unstable: in 2 of its last 2 runs it failed and then passed without a change."
        );
    }
}
