//! Release highlights shipped inside the binary and shown once after an update.
//!
//! `scripts/write-whats-new.py` summarizes a release's commits into
//! `whats_new/releases.json` before the release is tagged. Showing them needs
//! neither a model nor the network.

use std::sync::LazyLock;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::storage::{ReleaseSeen, Storage};

/// Someone who skipped many releases gets the newest few, not a full history.
const MAX_RELEASES: usize = 3;

static RELEASES: LazyLock<Vec<ReleaseNotes>> = LazyLock::new(|| {
    parse(include_str!("whats_new/releases.json")).unwrap_or_else(|error| {
        tracing::warn!(%error, "embedded release notes are invalid");
        Vec::new()
    })
});

/// What changed for users in one release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseNotes {
    #[serde(with = "version_text")]
    pub(crate) version: Version,
    /// Release day as `YYYY-MM-DD`.
    pub(crate) date: String,
    pub(crate) highlights: Vec<Highlight>,
}

/// One change, as plain text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Highlight {
    pub(crate) title: String,
    pub(crate) detail: String,
}

/// `semver`'s own serde support is off in this build.
mod version_text {
    use semver::Version;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(
        version: &Version,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(version)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Version, D::Error> {
        let text = String::deserialize(deserializer)?;
        Version::parse(&text).map_err(D::Error::custom)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    releases: Vec<ReleaseNotes>,
}

/// Parse the notes file, newest release first.
fn parse(text: &str) -> serde_json::Result<Vec<ReleaseNotes>> {
    let mut releases = serde_json::from_str::<Catalog>(text)?.releases;
    releases.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(releases)
}

/// Claim the notes this user has not seen yet. Only the first caller after an
/// update gets them, across every terminal and window, so call this when the
/// popup can actually be shown. Failures only cost the popup.
pub(crate) async fn take_unseen(storage: &Storage) -> Vec<ReleaseNotes> {
    let Some(current) = current_version() else {
        return Vec::new();
    };
    match storage.claim_release_seen(&current).await {
        Ok(seen) => unseen(&RELEASES, &seen, &current),
        Err(error) => {
            tracing::warn!(%error, "could not check for unseen release notes");
            Vec::new()
        }
    }
}

/// The newest notes this build carries, for reopening them on request.
pub(crate) fn latest() -> Vec<ReleaseNotes> {
    current_version()
        .and_then(|current| {
            RELEASES
                .iter()
                .find(|release| ships_in(release, &current))
                .cloned()
        })
        .into_iter()
        .collect()
}

pub(crate) fn current_version() -> Option<Version> {
    Version::parse(env!("CARGO_PKG_VERSION")).ok()
}

/// A final release repeats its release candidates' notes, so those only count
/// while running that candidate.
fn ships_in(release: &ReleaseNotes, current: &Version) -> bool {
    release.version == *current || (release.version < *current && release.version.pre.is_empty())
}

fn unseen(releases: &[ReleaseNotes], seen: &ReleaseSeen, current: &Version) -> Vec<ReleaseNotes> {
    releases
        .iter()
        .filter(|release| ships_in(release, current))
        .filter(|release| match seen {
            ReleaseSeen::Current => false,
            ReleaseSeen::Older(previous) => release.version > *previous,
            // Updated from a build that did not keep track: only this release
            // is known to be new.
            ReleaseSeen::Unknown => release.version == *current,
        })
        .take(MAX_RELEASES)
        .cloned()
        .collect()
}

#[cfg(test)]
pub(crate) fn sample(version: &str) -> ReleaseNotes {
    ReleaseNotes {
        version: Version::parse(version).unwrap(),
        date: "2026-12-24".into(),
        highlights: vec![
            Highlight {
                title: "Find text in tool output".into(),
                detail: "Press / in a tool tab to search it and jump between matches.".into(),
            },
            Highlight {
                title: "Clearer approvals".into(),
                detail: "Requests stay visible and in place while the agent keeps working.".into(),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn versions(releases: &[ReleaseNotes]) -> Vec<String> {
        releases.iter().map(|r| r.version.to_string()).collect()
    }

    #[test]
    fn embedded_notes_are_valid_and_readable() {
        let releases = parse(include_str!("whats_new/releases.json")).unwrap();
        for release in &releases {
            assert!(!release.highlights.is_empty(), "{}", release.version);
            for text in release
                .highlights
                .iter()
                .flat_map(|highlight| [&highlight.title, &highlight.detail])
            {
                assert!(!text.trim().is_empty(), "{}", release.version);
                assert!(!text.chars().any(char::is_control), "{text:?}");
            }
        }
        let mut unique = versions(&releases);
        unique.dedup();
        assert_eq!(unique.len(), releases.len(), "a release is listed twice");
    }

    #[test]
    fn an_update_shows_every_release_since_the_last_one_seen() {
        let releases = ["0.13.0", "0.12.0", "0.11.0", "0.10.0"].map(sample);
        let shown = |seen: ReleaseSeen, current: &str| {
            versions(&unseen(&releases, &seen, &version(current)))
        };

        assert_eq!(
            shown(ReleaseSeen::Older(version("0.10.0")), "0.12.0"),
            ["0.12.0", "0.11.0"]
        );
        // A long gap stays readable.
        assert_eq!(
            shown(ReleaseSeen::Older(version("0.9.0")), "0.13.0"),
            ["0.13.0", "0.12.0", "0.11.0"]
        );
        // A patch release without notes of its own has nothing to announce.
        assert!(shown(ReleaseSeen::Older(version("0.12.0")), "0.12.1").is_empty());
        assert!(shown(ReleaseSeen::Current, "0.12.0").is_empty());
        assert_eq!(shown(ReleaseSeen::Unknown, "0.12.0"), ["0.12.0"]);
    }

    #[test]
    fn release_candidates_do_not_repeat_the_final_notes() {
        let releases = ["0.11.0", "0.11.0-rc.1"].map(sample);
        let seen = ReleaseSeen::Older(version("0.10.0"));
        assert_eq!(
            versions(&unseen(&releases, &seen, &version("0.11.0"))),
            ["0.11.0"]
        );
        assert_eq!(
            versions(&unseen(&releases, &seen, &version("0.11.0-rc.1"))),
            ["0.11.0-rc.1"]
        );
    }
}
