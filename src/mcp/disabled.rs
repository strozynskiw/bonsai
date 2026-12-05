//! The persistent MCP disable list: servers the user turned off **for good**.
//!
//! `/mcp disable <server>` writes the server's name here (and `/mcp enable`
//! removes it), and [`crate::mcp::McpHub::connect_and_discover`] skips every
//! listed server at startup — so a disable survives a restart instead of only
//! parking the server for the current session.
//!
//! There are two scopes, mirroring where a `[mcp.servers.*]` entry can be
//! declared and the `.disabled` lists the resource registries use:
//!
//! - global — `<$BONSAI_HOME>/mcp.disabled`, effective in every project;
//! - project — `<project_root>/.bonsai/mcp.disabled`, committed with the repo.
//!
//! The format is the same one-name-per-line list as a resource `.disabled`
//! file (blank lines and `#` comments ignored), so
//! [`crate::resource::discovery::try_read_disabled_file`] and
//! [`crate::resource::discovery::set_disabled_in_file`] do the parsing and the
//! atomic rewrite.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::config::ConfigSource;
use crate::resource::discovery::{set_disabled_in_file, try_read_disabled_file};
use anyhow::Context;

/// The file name inside each scope root.
const FILE_NAME: &str = "mcp.disabled";

/// Global list: `<$BONSAI_HOME>/mcp.disabled`.
pub(crate) fn global_path(bonsai_home: &Path) -> PathBuf {
    bonsai_home.join(FILE_NAME)
}

/// Project list: `<project_root>/.bonsai/mcp.disabled`.
pub(crate) fn project_path(project_root: &Path) -> PathBuf {
    project_root.join(".bonsai").join(FILE_NAME)
}

/// Every server name disabled in either scope. An empty `bonsai_home` is
/// skipped (it would otherwise join to a relative path resolved against the
/// process cwd), matching the guard the resource discovery roots use, and
/// `include_project` drops the repository's own list while the workspace is
/// untrusted — the same boundary `disabled_names_global_only` applies to
/// resources.
/// # Errors
///
/// Returns the affected list's path and read error when its contents are unknown.
pub(crate) fn try_disabled_servers(
    project_root: &Path,
    bonsai_home: &Path,
    include_project: bool,
) -> anyhow::Result<BTreeSet<String>> {
    let mut disabled = BTreeSet::new();
    if include_project {
        let path = project_path(project_root);
        disabled.extend(
            try_read_disabled_file(&path)
                .with_context(|| format!("Failed to read MCP disable list {}", path.display()))?,
        );
    }
    if !bonsai_home.as_os_str().is_empty() {
        let path = global_path(bonsai_home);
        disabled.extend(
            try_read_disabled_file(&path)
                .with_context(|| format!("Failed to read MCP disable list {}", path.display()))?,
        );
    }
    Ok(disabled)
}

/// The list a persistable disable of a server declared in `source` belongs to.
/// `None` for [`ConfigSource::Env`]: that layer is a file the user pointed at
/// explicitly (`BONSAI_CONFIG`), possibly outside the project, so bonsai does
/// not rewrite it behind their back.
pub(crate) fn path_for_source(
    source: ConfigSource,
    project_root: &Path,
    bonsai_home: &Path,
) -> Option<PathBuf> {
    match source {
        ConfigSource::Global if !bonsai_home.as_os_str().is_empty() => {
            Some(global_path(bonsai_home))
        }
        ConfigSource::Global => None,
        ConfigSource::Project => Some(project_path(project_root)),
        ConfigSource::Env => None,
    }
}

/// Add or remove `name` from one scope's list. Returns whether the file
/// changed (disabling a listed name, or enabling an absent one, is a no-op).
///
/// # Errors
///
/// Propagates filesystem and UTF-8 errors from the list rewrite.
pub(crate) fn set_disabled(path: &Path, name: &str, disable: bool) -> std::io::Result<bool> {
    set_disabled_in_file(path, name, disable)
}

#[cfg(test)]
pub(crate) fn disabled_servers(
    project_root: &Path,
    bonsai_home: &Path,
    include_project: bool,
) -> BTreeSet<String> {
    try_disabled_servers(project_root, bonsai_home, include_project).expect("read disable lists")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    #[test]
    fn disabled_servers_unions_both_scopes_and_ignores_comments() {
        let root = tempfile::TempDir::new().expect("temp");
        let home = tempfile::TempDir::new().expect("temp");
        write(
            &project_path(root.path()),
            "# parked for this repo\ngithub\n",
        );
        write(&global_path(home.path()), "context7\n");

        let disabled = disabled_servers(root.path(), home.path(), true);
        assert!(disabled.contains("github"));
        assert!(disabled.contains("context7"));
        assert_eq!(disabled.len(), 2);

        // An untrusted workspace's own list is inert; the global one still
        // applies.
        let trusted_only = disabled_servers(root.path(), home.path(), false);
        assert!(!trusted_only.contains("github"));
        assert!(trusted_only.contains("context7"));
    }

    #[test]
    fn disabled_servers_is_empty_without_files_or_home() {
        let root = tempfile::TempDir::new().expect("temp");
        assert!(disabled_servers(root.path(), Path::new(""), true).is_empty());
        assert!(disabled_servers(root.path(), Path::new(""), false).is_empty());
    }

    #[test]
    fn set_disabled_round_trips_and_preserves_comments() {
        let root = tempfile::TempDir::new().expect("temp");
        let path = project_path(root.path());

        assert!(set_disabled(&path, "github", true).expect("disable"));
        assert!(!set_disabled(&path, "github", true).expect("no-op"));
        write(&path, "# keep me\ngithub\n");
        assert!(set_disabled(&path, "context7", true).expect("disable"));
        assert!(set_disabled(&path, "github", false).expect("enable"));

        let contents = std::fs::read_to_string(&path).expect("read");
        assert_eq!(contents, "# keep me\ncontext7\n");
    }

    #[test]
    fn source_picks_the_scope_the_entry_came_from() {
        let root = tempfile::TempDir::new().expect("temp");
        let home = tempfile::TempDir::new().expect("temp");

        assert_eq!(
            path_for_source(ConfigSource::Global, root.path(), home.path()),
            Some(global_path(home.path()))
        );
        assert_eq!(
            path_for_source(ConfigSource::Project, root.path(), home.path()),
            Some(project_path(root.path()))
        );
        // An explicit BONSAI_CONFIG file is never rewritten.
        assert_eq!(
            path_for_source(ConfigSource::Env, root.path(), home.path()),
            None
        );
        // No resolvable home means no global list to write.
        assert_eq!(
            path_for_source(ConfigSource::Global, root.path(), Path::new("")),
            None
        );
    }
}
