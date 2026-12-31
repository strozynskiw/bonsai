//! Hard allow-list of project paths a headless managed run may write.
//!
//! `bonsai -p --scope <glob>` installs a [`WriteScope`] once per process. Every
//! typed file mutation (write, edit, apply_patch) is checked through
//! [`ActionPlan::file_mutation`](super::ActionPlan::file_mutation) before its
//! authorization, so an out-of-scope write fails instead of being accepted.
//! Shell writes cannot be intercepted that way; the headless runner re-checks
//! the working tree with [`WriteScope::allows_relative`] after every attempt.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use ::glob::{MatchOptions, Pattern};

static ACTIVE_SCOPE: OnceLock<WriteScope> = OnceLock::new();

const MATCH_OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

/// Error for a `--scope` value that is not a valid project-relative glob.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteScopeError {
    #[error("{} {pattern:?} must be a project-relative path or glob", owner.setting())]
    NotRelative { owner: ScopeOwner, pattern: String },
    #[error("{} {pattern:?} is not a valid glob: {source}", owner.setting())]
    InvalidGlob {
        owner: ScopeOwner,
        pattern: String,
        source: ::glob::PatternError,
    },
}

/// Who set the limit, for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeOwner {
    /// `--scope` of a headless run.
    Run,
    /// `paths` of one task in a batch.
    Task,
}

impl ScopeOwner {
    const fn setting(self) -> &'static str {
        match self {
            Self::Run => "--scope",
            Self::Task => "paths",
        }
    }

    const fn possessive(self) -> &'static str {
        match self {
            Self::Run => "the run's",
            Self::Task => "this task's",
        }
    }
}

/// One `--scope` entry: a glob, plus prefix semantics for a literal directory.
#[derive(Debug, Clone)]
struct ScopeEntry {
    raw: String,
    pattern: Pattern,
    literal: bool,
}

impl ScopeEntry {
    fn matches(&self, relative: &str) -> bool {
        if self.pattern.matches_with(relative, MATCH_OPTIONS) {
            return true;
        }
        // `--scope src/import` means the directory and everything below it.
        self.literal
            && relative
                .strip_prefix(self.raw.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// The project root plus the globs a managed run may write under it.
#[derive(Debug, Clone)]
pub(crate) struct WriteScope {
    owner: ScopeOwner,
    roots: Vec<PathBuf>,
    entries: Vec<ScopeEntry>,
}

impl WriteScope {
    /// Validate `patterns` (project-relative globs) for writes below `root`.
    ///
    /// # Errors
    ///
    /// Returns [`WriteScopeError`] when a pattern is absolute, escapes the
    /// project with `..`, or is not a valid glob.
    pub(crate) fn new(root: &Path, patterns: &[String]) -> Result<Self, WriteScopeError> {
        Self::owned_by(ScopeOwner::Run, root, patterns)
    }

    /// [`Self::new`] for a limit set by `owner`.
    ///
    /// # Errors
    ///
    /// Same as [`Self::new`].
    pub(crate) fn owned_by(
        owner: ScopeOwner,
        root: &Path,
        patterns: &[String],
    ) -> Result<Self, WriteScopeError> {
        let mut entries = Vec::with_capacity(patterns.len());
        for raw in patterns {
            // Patterns use either separator, even when a plan moves between
            // hosts. Normalize before trimming the relative prefix or suffix.
            let slashes = raw.trim().replace('\\', "/");
            let path = slashes.trim_start_matches("./");
            // A drive root would otherwise become a literal "C:" on Unix.
            let drive_rooted =
                matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic());
            let normalized = path.trim_end_matches('/');
            let escapes = Path::new(normalized)
                .components()
                .any(|component| !matches!(component, Component::Normal(_)));
            if normalized.is_empty() || drive_rooted || escapes {
                return Err(WriteScopeError::NotRelative {
                    owner,
                    pattern: raw.clone(),
                });
            }
            let pattern =
                Pattern::new(normalized).map_err(|source| WriteScopeError::InvalidGlob {
                    owner,
                    pattern: raw.clone(),
                    source,
                })?;
            let literal = !normalized.contains(['*', '?', '[']);
            entries.push(ScopeEntry {
                raw: normalized.to_owned(),
                pattern,
                literal,
            });
        }
        let mut roots = vec![root.to_path_buf()];
        if let Ok(canonical) = root.canonicalize()
            && canonical != root
        {
            roots.push(canonical);
        }
        Ok(Self {
            owner,
            roots,
            entries,
        })
    }

    /// The patterns as the operator wrote them (normalized), for prompts.
    pub(crate) fn patterns(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.raw.as_str())
    }

    /// Whether a `/`-separated project-relative path is inside the scope.
    pub(crate) fn allows_relative(&self, relative: &str) -> bool {
        let relative = relative.trim_start_matches("./");
        self.entries.iter().any(|entry| entry.matches(relative))
    }

    /// The project-relative form of `path`, or `None` outside the project.
    pub(crate) fn relative_path(&self, path: &Path) -> Option<String> {
        if path.is_relative() {
            return Some(slash_path(path));
        }
        let candidates = std::iter::once(path.to_path_buf()).chain(canonical_with_missing(path));
        for candidate in candidates {
            for root in &self.roots {
                if let Ok(relative) = candidate.strip_prefix(root) {
                    return Some(slash_path(relative));
                }
            }
        }
        None
    }

    /// `None` when `path` may be written, otherwise the rejection message.
    pub(crate) fn violation(&self, path: &Path) -> Option<String> {
        let (owner, setting) = (self.owner.possessive(), self.owner.setting());
        match self.relative_path(path) {
            Some(relative) if self.allows_relative(&relative) => None,
            Some(relative) => Some(format!(
                "Write to '{relative}' is outside {owner} {setting} ({}). Leave this file unchanged; if the task cannot be done inside the scope, report that instead.",
                self.patterns().collect::<Vec<_>>().join(", ")
            )),
            None => Some(format!(
                "Write to '{}' is outside the project and {owner} {setting}.",
                path.display()
            )),
        }
    }
}

/// Install the process-wide scope. Headless runs once per process, so a
/// second install is ignored and reported as `false`.
pub(crate) fn install(scope: WriteScope) -> bool {
    ACTIVE_SCOPE.set(scope).is_ok()
}

/// The rejection message for `path` under the installed scope, if any.
pub(crate) fn active_violation(path: &Path) -> Option<String> {
    ACTIVE_SCOPE.get()?.violation(path)
}

fn slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Canonicalize the deepest existing ancestor and re-append the missing tail,
/// so a not-yet-created file under a symlinked root still resolves.
fn canonical_with_missing(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut tail = Vec::new();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            let mut resolved = canonical;
            for part in tail.iter().rev() {
                resolved.push(part);
            }
            return Some(resolved);
        }
        tail.push(existing.file_name()?.to_os_string());
        existing = existing.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(patterns: &[&str]) -> WriteScope {
        let patterns: Vec<String> = patterns.iter().map(ToString::to_string).collect();
        WriteScope::new(Path::new("/repo"), &patterns).expect("valid scope")
    }

    #[test]
    fn globs_respect_separators_and_double_star() {
        let scope = scope(&["src/import/**", "Cargo.toml", "tests/*.rs"]);
        assert!(scope.allows_relative("src/import/mod.rs"));
        assert!(scope.allows_relative("src/import/deep/x.rs"));
        assert!(scope.allows_relative("Cargo.toml"));
        assert!(scope.allows_relative("tests/a.rs"));
        assert!(!scope.allows_relative("tests/sub/a.rs"));
        assert!(!scope.allows_relative("src/main.rs"));
    }

    #[test]
    fn literal_directory_scopes_everything_below_it() {
        let scope = scope(&["./src/import/"]);
        assert!(scope.allows_relative("src/import/a.rs"));
        assert!(!scope.allows_relative("src/importer.rs"));
    }

    #[test]
    fn violations_name_the_relative_path_and_reject_outside_project() {
        let root = tempfile::tempdir().unwrap();
        let scope = WriteScope::new(root.path(), &["src/**".to_string()]).unwrap();
        assert!(scope.violation(&root.path().join("src/lib.rs")).is_none());
        let inside = scope
            .violation(&root.path().join("README.md"))
            .expect("out of scope");
        assert!(inside.contains("'README.md'"), "{inside}");
        assert!(scope.violation(Path::new("/elsewhere/x.rs")).is_some());
    }

    #[test]
    fn windows_directory_scopes_match_only_the_requested_tree() {
        for owner in [ScopeOwner::Run, ScopeOwner::Task] {
            for raw in [r".\src\import\", r"src\import\", r"./.\src/import\"] {
                let allowed = WriteScope::owned_by(owner, Path::new("."), &[raw.to_owned()])
                    .expect("project-relative directory");
                assert_eq!(allowed.patterns().collect::<Vec<_>>(), ["src/import"]);
                assert!(allowed.allows_relative("src/import/deep/mod.rs"));
                assert!(!allowed.allows_relative("src/importer/lib.rs"));
                assert!(!allowed.allows_relative("src/mod.rs"));
                #[cfg(unix)]
                assert!(
                    allowed
                        .violation(Path::new(r"src\import\literal"))
                        .is_some()
                );
            }
        }
        let glob = scope(&[r".\src\import\*.rs"]);
        assert!(glob.allows_relative("src/import/mod.rs"));
        assert!(!glob.allows_relative("src/import/deep/mod.rs"));
    }

    #[test]
    fn windows_scopes_reject_escaping_and_rooted_paths() {
        for owner in [ScopeOwner::Run, ScopeOwner::Task] {
            for raw in [
                r".\",
                r"..\other",
                r"src\..\other",
                r"\rooted",
                r"\\server\share",
                r"C:\",
                r".\c:\src\file",
            ] {
                let result = WriteScope::owned_by(owner, Path::new("."), &[raw.to_owned()]);
                assert!(
                    matches!(result, Err(WriteScopeError::NotRelative { .. })),
                    "{raw}"
                );
            }
        }
    }

    #[test]
    fn rejects_absolute_and_escaping_patterns() {
        for bad in ["/etc/*", "../other/**", "", "src/../../x"] {
            let result = WriteScope::new(Path::new("/repo"), &[bad.to_string()]);
            assert!(result.is_err(), "{bad} should be rejected");
        }
    }
}
