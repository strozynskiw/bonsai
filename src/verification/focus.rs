//! Checks for just the packages that a change reaches.
//!
//! They come first because they fail sooner. They never replace the project's
//! own checks, which still run on everything before the work is done.

use std::path::Path;

use super::{VerificationCheck, VerificationProfile};
use crate::config::VerificationConfig;
use crate::packages::{Affected, Package, PackageMap};

/// The most packages that one command or text names.
const MAX_NAMED: usize = 40;
/// Flags of `cargo test` that mean the same for a few packages as for all.
const KEPT_FLAGS: &[&str] = &[
    "--all-features",
    "--all-targets",
    "--frozen",
    "--locked",
    "--no-default-features",
    "--no-fail-fast",
    "--offline",
    "--quiet",
    "--release",
    "-q",
];
const WHOLE_WORKSPACE: &[&str] = &["--workspace", "--all"];

/// A workspace of several packages, and how the project tests it.
#[derive(Debug, Clone)]
pub(crate) struct Focus {
    packages: PackageMap,
    /// The project's test command up to its packages, such as
    /// `cargo test --locked`. `None` when it is not a plain `cargo test`.
    tests: Option<String>,
}

/// The packages a change reaches, when those are not all of them.
struct Reached<'a> {
    changed: Vec<&'a Package>,
    dependents: Vec<&'a Package>,
}

impl Focus {
    /// `None` for a project that is not a workspace of several packages.
    pub(crate) async fn load(root: &Path, config: &VerificationConfig) -> Option<Self> {
        let packages = PackageMap::load(root).await?;
        let profile = VerificationProfile::resolve(root, config);
        Some(Self::new(packages, &profile))
    }

    pub(crate) fn new(packages: PackageMap, profile: &VerificationProfile) -> Self {
        Self {
            packages,
            tests: profile
                .tests
                .iter()
                .find_map(|check| plain_cargo_test(&check.command)),
        }
    }

    /// The tests of the packages that a change to `files` reaches.
    ///
    /// `None` when the packages do not say it all: every package is affected,
    /// or a file outside them that may matter to a check.
    pub(crate) fn check(&self, files: &[String]) -> Option<VerificationCheck> {
        let reached = self.reached(files)?;
        Some(VerificationCheck {
            name: "Affected packages".to_owned(),
            command: self.command(&reached)?,
        })
    }

    /// The same for the agent that is going to change `files`.
    pub(crate) fn advice(&self, files: &[String]) -> Option<String> {
        let reached = self.reached(files)?;
        let users = if reached.dependents.is_empty() {
            "No other package uses that.".to_owned()
        } else {
            format!("Used by: {}.", names(&reached.dependents).join(", "))
        };
        let command = match self.command(&reached) {
            Some(command) => format!(": `{command}`."),
            None => ".".to_owned(),
        };
        Some(format!(
            "These files belong to: {}. {users} While you work, check only these packages{command}",
            names(&reached.changed).join(", ")
        ))
    }

    /// A parallel task may get a file-only checkout. Keep its exact test
    /// target for reporting. The checkout decides who can run the checks.
    pub(crate) fn batch_reference(&self, files: &[String]) -> Option<String> {
        let reached = self.reached(files)?;
        let owners = names(&reached.changed).join(", ");
        Some(match self.command(&reached) {
            Some(command) => {
                format!("Files in {owners}. The targeted check is `{command}` (reference only).")
            }
            None => format!("Files in {owners}."),
        })
    }

    fn reached(&self, files: &[String]) -> Option<Reached<'_>> {
        let Affected::Packages {
            changed,
            dependents,
            outside,
        } = self.packages.affected(files)
        else {
            return None;
        };
        let count = changed.len() + dependents.len();
        let partial = !changed.is_empty() && count < self.packages.len() && count <= MAX_NAMED;
        let known = !outside
            .iter()
            .any(|path| crate::agent::is_potential_verification_input(path));
        (partial && known).then_some(Reached {
            changed,
            dependents,
        })
    }

    fn command(&self, reached: &Reached<'_>) -> Option<String> {
        let mut command = self.tests.clone()?;
        for name in names(&reached.changed)
            .into_iter()
            .chain(names(&reached.dependents))
        {
            command.push_str(" -p ");
            command.push_str(name);
        }
        Some(command)
    }
}

fn names<'a>(packages: &[&'a Package]) -> Vec<&'a str> {
    packages
        .iter()
        .map(|package| package.name.as_str())
        .collect()
}

/// `command` without the flags that select the whole workspace, when it is
/// `cargo test` with nothing that would change its meaning for fewer packages.
pub(crate) fn plain_cargo_test(command: &str) -> Option<String> {
    let mut words = command.split_whitespace();
    if (words.next(), words.next()) != (Some("cargo"), Some("test")) {
        return None;
    }
    let mut kept = "cargo test".to_owned();
    for word in words {
        if WHOLE_WORKSPACE.contains(&word) {
            continue;
        }
        if !KEPT_FLAGS.contains(&word) {
            return None;
        }
        kept.push(' ');
        kept.push_str(word);
    }
    Some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::test_utils::shop;

    fn focus(root: &Path, test: Option<&str>) -> Focus {
        let config = VerificationConfig {
            test: test.map(|command| vec![command.to_owned()]),
            ..VerificationConfig::default()
        };
        let profile = VerificationProfile::resolve(root, &config);
        Focus::new(PackageMap::read(root).unwrap(), &profile)
    }

    fn files(files: &[&str]) -> Vec<String> {
        files.iter().map(|file| (*file).to_owned()).collect()
    }

    #[test]
    fn advice_names_the_packages_a_change_reaches_and_their_check() {
        let root = shop();
        assert_eq!(
            focus(root.path(), None)
                .advice(&files(&["crates/web/src/lib.rs", "docs/web.md"]))
                .unwrap(),
            "These files belong to: shop-web. No other package uses that. While you work, check \
             only these packages: `cargo test -p shop-web`."
        );
        std::fs::write(root.path().join("Cargo.lock"), "").unwrap();
        assert_eq!(
            focus(root.path(), None)
                .advice(&files(&["crates/api/**"]))
                .unwrap(),
            "These files belong to: shop-api. Used by: shop-cli, shop-web. While you work, check \
             only these packages: `cargo test --locked -p shop-api -p shop-cli -p shop-web`."
        );
        // Without a command of that kind, the packages still say where to look.
        assert_eq!(
            focus(root.path(), Some("just test"))
                .advice(&files(&["crates/web/src/lib.rs"]))
                .unwrap(),
            "These files belong to: shop-web. No other package uses that. While you work, check \
             only these packages."
        );
    }

    #[test]
    fn package_batch_reference_preserves_flags_and_skips_unknown_commands() {
        let root = shop();
        let paths = files(&["crates/api/**"]);
        let cargo = focus(root.path(), Some("cargo test --locked --workspace"));
        assert_eq!(
            cargo.batch_reference(&paths).as_deref(),
            Some(
                "Files in shop-api. The targeted check is `cargo test --locked -p shop-api -p shop-cli -p shop-web` (reference only)."
            )
        );
        assert_eq!(cargo.batch_reference(&files(&["Cargo.lock"])), None);
        let custom = focus(root.path(), Some("just test"));
        assert_eq!(
            custom.batch_reference(&paths).as_deref(),
            Some("Files in shop-api.")
        );
    }

    #[test]
    fn a_change_that_may_reach_everything_has_no_check_of_its_own() {
        let root = shop();
        let focus = focus(root.path(), None);
        let command = |paths: &[&str]| focus.check(&files(paths)).map(|check| check.command);
        assert_eq!(
            command(&["cli/src/main.rs"]).as_deref(),
            Some("cargo test -p shop-cli")
        );
        assert_eq!(command(&["crates", "cli"]), None);
        assert_eq!(command(&["Cargo.toml"]), None);
        // A script may matter to any package, prose to none.
        assert_eq!(command(&["cli/src/main.rs", "scripts/seed.py"]), None);
        assert_eq!(command(&["docs/web.md"]), None);
        assert_eq!(command(&[]), None);
    }

    #[test]
    fn the_projects_own_test_command_keeps_its_flags() {
        for (command, narrowed) in [
            ("cargo test", Some("cargo test")),
            (
                "cargo test --workspace --all-features --locked",
                Some("cargo test --all-features --locked"),
            ),
            // Each of these selects or runs something of its own.
            ("cargo test -p shop-cli", None),
            ("cargo test --lib", None),
            ("cargo test && ./smoke.sh", None),
            ("cargo test -- --ignored", None),
            ("cargo nextest run", None),
            ("RUST_LOG=debug cargo test", None),
        ] {
            assert_eq!(plain_cargo_test(command).as_deref(), narrowed, "{command}");
        }
    }
}
