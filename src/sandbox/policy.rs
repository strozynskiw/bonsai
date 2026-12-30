//! The [`SandboxPolicy`] a single spawn is confined to, plus resolution of the
//! session's writable roots.

use std::path::{Path, PathBuf};

/// What the sandbox enforces for one spawned child. Reads stay broad; only
/// **writes** are confined to `writable_roots`, plus optional network deny.
#[derive(Clone, Debug)]
pub(crate) struct SandboxPolicy {
    /// Canonicalized roots the child may write under.
    pub writable_roots: Vec<PathBuf>,
    /// Deny all network egress on backends that can enforce it.
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    pub deny_network: bool,
}

/// Resolve the full writable-root set for a session: the project root, its
/// private temp dir, the OS temp directories, the repository's git common dir
/// when it lives elsewhere, the shared dependency/build stores that common
/// build tools cannot layer read-only, and any
/// `BONSAI_SANDBOX_WRITABLE_ROOTS` extras — canonicalized and de-duplicated.
/// Computed once at construction (these don't change for a session), so per-spawn
/// policy lookups don't re-hit the filesystem.
pub(crate) fn writable_roots(project_root: &Path, temp_root: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    push_canonical(&mut roots, project_root.to_path_buf());
    push_canonical(&mut roots, temp_root.to_path_buf());
    // The OS temp directories, in addition to the private TMPDIR the sandbox
    // exports. Deliberate, don't simplify: macOS BSD tools — mktemp(1) most
    // visibly, which git pre-commit hooks routinely call — resolve their
    // default temp location via confstr(_CS_DARWIN_USER_TEMP_DIR) and ignore
    // $TMPDIR entirely, so environment redirection can never keep them inside
    // the private root (observed live: `git commit` failing confined with
    // "mkstemp ... Operation not permitted" from the hook's bare `mktemp`).
    // Temp is shared scratch by design; the sandbox exists to confine writes
    // to user data and system state, not to break standard tooling. The
    // private TMPDIR still steers well-behaved tools into per-session space.
    #[cfg(target_os = "macos")]
    if let Some(os_temp_root) = darwin_user_temp_dir() {
        push_canonical_with_alias(&mut roots, os_temp_root);
    }
    push_canonical_with_alias(&mut roots, std::env::temp_dir());
    push_canonical_with_alias(&mut roots, PathBuf::from("/tmp"));
    if let Some(git_dir) = external_git_common_dir(project_root) {
        push_canonical_outside(&mut roots, git_dir);
    }
    extend_canonical(&mut roots, shared_dependency_cache_roots());
    extend_canonical(&mut roots, extra_writable_roots_from_env());
    roots
}

/// The repository's git *common* directory, resolved so it can be added to the
/// writable roots when it lives outside them. In a plain checkout `.git` sits
/// under the project root and the containment check drops it; in a linked
/// worktree (`--isolation worktree`, `git worktree add`) — or with
/// `--separate-git-dir`, or a session opened inside a submodule — commits
/// write to the source repository's git dir, which would otherwise be denied
/// and push the model toward sandbox escapes for plain `git add`/`commit`.
/// Widening covers only the repo's own git state, never the source working
/// tree; hooks and filters keep running confined.
fn external_git_common_dir(project_root: &Path) -> Option<PathBuf> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--git-common-dir"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = crate::util::git::path_record(&output.stdout).ok()?;
    // Git can report a relative path such as ".git" inside a checkout.
    Some(project_root.join(path))
}

/// Shared dependency stores that remain writable by design. Cargo and Go mix
/// immutable downloaded dependencies with resolver locks/metadata in one home,
/// and neither exposes a reliable read-only-base + writable-overlay contract.
/// Keeping only these two stores writable preserves ordinary locked builds.
/// Ephemeral npm, XDG, pip, and Go build caches are redirected into the private
/// per-session temp root by `CommandSandbox::configure_environment`; rustup
/// is read-only under the sandbox and requires an explicit escape to update.
fn shared_dependency_cache_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let home = home_dir();
    let home = home.as_deref();
    push_env_or_home(&mut roots, home, "CARGO_HOME", ".cargo");
    if let Some(path) = env_path("GOMODCACHE") {
        push_canonical(&mut roots, path);
    }
    // A configured shared build directory: with CARGO_TARGET_DIR pointing
    // outside the project (a common local setup to share one target dir across
    // checkouts), every cargo build/clippy — including a repo's pre-commit
    // hook — writes there and would otherwise be denied under confinement.
    if let Some(path) = env_path("CARGO_TARGET_DIR") {
        push_canonical(&mut roots, path);
    }
    roots
}

/// Push `$<env>` if set, else `<home>/<sub>` (when home is known), canonicalized.
fn push_env_or_home(roots: &mut Vec<PathBuf>, home: Option<&Path>, env: &str, sub: &str) {
    if let Some(path) = env_path(env) {
        push_canonical(roots, path);
    } else if let Some(home) = home {
        push_canonical(roots, home.join(sub));
    }
}

/// The user's home directory, if known (unix `$HOME`; the sandbox backends are
/// unix-only).
pub(crate) fn home_dir() -> Option<PathBuf> {
    env_path("HOME")
}

/// A non-empty path-valued env var.
fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Extra writable roots from `BONSAI_SANDBOX_WRITABLE_ROOTS` (colon-separated).
/// The env-only stand-in until project config (`.bonsai/config.toml`) lands; it
/// lets a user widen the write surface for any additional dir.
fn extra_writable_roots_from_env() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(value) = std::env::var("BONSAI_SANDBOX_WRITABLE_ROOTS") {
        for entry in value.split(':') {
            let entry = entry.trim();
            if !entry.is_empty() {
                push_canonical(&mut roots, PathBuf::from(entry));
            }
        }
    }
    roots
}

#[cfg(target_os = "macos")]
fn darwin_user_temp_dir() -> Option<PathBuf> {
    let output = std::process::Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// Canonicalize and de-dup into `roots`. Falls back to the raw path when it can't
/// be canonicalized (e.g. it doesn't exist yet) so the rule is still emitted.
fn push_canonical(roots: &mut Vec<PathBuf>, path: PathBuf) {
    let canonical = path.canonicalize().unwrap_or(path);
    if !roots.contains(&canonical) {
        roots.push(canonical);
    }
}

/// Add both the path as reported by the OS and its canonical target. macOS
/// Seatbelt matches BSD `mktemp`'s `/var/folders` spelling before resolving the
/// `/var` → `/private/var` alias, so permitting only the canonical target is
/// insufficient.
fn push_canonical_with_alias(roots: &mut Vec<PathBuf>, path: PathBuf) {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
    for candidate in [path, canonical] {
        if !roots.contains(&candidate) {
            roots.push(candidate);
        }
    }
}

/// Push `path` (canonicalized) only when no already-collected root contains
/// it — a `.git` under the project root needs no rule of its own.
fn push_canonical_outside(roots: &mut Vec<PathBuf>, path: PathBuf) {
    let canonical = path.canonicalize().unwrap_or(path);
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        roots.push(canonical);
    }
}

/// De-dup `more` (already canonical) into the accumulating `roots`.
fn extend_canonical(roots: &mut Vec<PathBuf>, more: Vec<PathBuf>) {
    for root in more {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_roots_include_the_os_temp_dirs() {
        // macOS BSD mktemp resolves temp via confstr and ignores $TMPDIR, so
        // the OS temp dirs must be writable or confined git hooks fail.
        let proj = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let roots = writable_roots(proj.path(), temp.path());

        let os_temp = std::env::temp_dir();
        let os_temp = os_temp.canonicalize().unwrap_or(os_temp);
        assert!(
            roots.contains(&os_temp),
            "OS temp dir {os_temp:?} missing from {roots:?}"
        );
        let tmp = PathBuf::from("/tmp");
        let tmp = tmp.canonicalize().unwrap_or(tmp);
        assert!(roots.contains(&tmp), "/tmp missing from {roots:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn writable_roots_preserve_darwin_temp_alias_and_canonical_target() {
        let proj = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let raw = darwin_user_temp_dir().expect("macOS must report its user temp directory");
        let canonical = raw
            .canonicalize()
            .expect("macOS user temp directory must be canonicalizable");

        let roots = writable_roots(proj.path(), temp.path());
        assert!(
            roots.contains(&raw),
            "raw temp alias {raw:?} missing from {roots:?}"
        );
        assert!(
            roots.contains(&canonical),
            "canonical temp root {canonical:?} missing from {roots:?}"
        );
    }

    #[test]
    fn writable_roots_include_only_shared_dependency_caches_and_project() {
        let proj = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let roots = writable_roots(proj.path(), temp.path());
        assert!(roots.contains(&proj.path().canonicalize().unwrap()));
        assert!(roots.contains(&temp.path().canonicalize().unwrap()));

        let caches = shared_dependency_cache_roots();
        assert!(
            !caches.is_empty(),
            "expected at least the cargo/rustup caches to resolve",
        );
        for cache in caches {
            assert!(
                roots.contains(&cache),
                "toolchain cache {cache:?} missing from writable roots",
            );
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=test@test",
                "-c",
                "user.name=test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed in {dir:?}");
    }

    #[test]
    fn linked_worktree_gets_the_source_git_dir_as_a_writable_root() {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "--quiet"]);
        std::fs::write(source.path().join("file"), "x").unwrap();
        git(source.path(), &["add", "file"]);
        git(source.path(), &["commit", "--quiet", "-m", "init"]);
        let worktree = source.path().join("wt");
        git(
            source.path(),
            &[
                "worktree",
                "add",
                "--quiet",
                worktree.to_str().unwrap(),
                "-b",
                "wt",
            ],
        );

        let temp = tempfile::tempdir().unwrap();
        let roots = writable_roots(&worktree, temp.path());
        let common = source.path().join(".git").canonicalize().unwrap();
        // Coverage, not literal membership: these test repos live under the OS
        // temp dir, which is itself a writable root now, so the git common dir
        // is (correctly) subsumed rather than pushed as its own entry.
        assert!(
            roots.iter().any(|root| common.starts_with(root)),
            "worktree session must be able to write the source git dir: {roots:?}"
        );
        let worktree_canonical = worktree.canonicalize().unwrap();
        assert!(
            roots
                .iter()
                .any(|root| worktree_canonical.starts_with(root))
        );
    }

    #[cfg(unix)]
    #[test]
    fn separate_git_directory_keeps_exact_path_records() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("project");
        let git_dir = base.join("metadata ");
        std::fs::create_dir(&project).unwrap();
        git(
            &project,
            &[
                "init",
                "--quiet",
                "--separate-git-dir",
                git_dir.to_str().unwrap(),
            ],
        );
        assert_eq!(external_git_common_dir(&project), Some(git_dir));
    }

    #[test]
    fn plain_checkout_adds_no_separate_git_root() {
        let proj = tempfile::tempdir().unwrap();
        git(proj.path(), &["init", "--quiet"]);

        let temp = tempfile::tempdir().unwrap();
        let roots = writable_roots(proj.path(), temp.path());
        let git_dir = proj.path().join(".git").canonicalize().unwrap();
        // Covered by the project root; a separate rule would be noise.
        assert!(
            !roots.contains(&git_dir),
            "in-tree .git must not become its own root: {roots:?}"
        );
    }

    #[test]
    fn shared_dependency_caches_resolve_cargo_home() {
        // CARGO_HOME (or the ~/.cargo fallback) must be present so `cargo build`
        // can write its registry/cache under the sandbox.
        let caches = shared_dependency_cache_roots();
        let cargo = env_path("CARGO_HOME")
            .or_else(|| home_dir().map(|home| home.join(".cargo")))
            .map(|path| path.canonicalize().unwrap_or(path));
        if let Some(cargo) = cargo {
            assert!(
                caches.contains(&cargo),
                "cargo cache {cargo:?} not in {caches:?}"
            );
        }
    }
}
