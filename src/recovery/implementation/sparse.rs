//! Git plumbing for a package checkout. The index and every recovery tree
//! still contain the other packages at their committed versions. Only the
//! selected worktree paths are read, so an omission is never a deletion.
//! Sparse settings are command-local, never written to the user's Git config.

use super::*;
use crate::packages::PackageScope;

const SPARSE: [&str; 4] = [
    "-c",
    "core.sparseCheckout=true",
    "-c",
    "core.sparseCheckoutCone=false",
];

/// The suffix persists across crashes so a recovery snapshot cannot silently
/// switch to collecting deletions if the sparse specification is missing.
pub(super) fn scoped(worktree: &Path) -> bool {
    worktree.extension() == Some(OsStr::new("packages"))
        && worktree
            .parent()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .is_some_and(|hash| hash.len() == 12 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        && worktree
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            == Some(OsStr::new("worktrees"))
}

fn literal(path: &str) -> Result<String> {
    anyhow::ensure!(
        !path.is_empty()
            && !path.contains(['*', '?', '[', '\\', '\r', '\n'])
            && !path.ends_with(' ')
            && Path::new(path)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
        "Cannot use a package path that is also a Git pattern"
    );
    Ok(path.to_owned())
}

/// Literal paths from the repository root, even for a nested workspace.
pub(super) fn selected(relative: &Path, scope: &PackageScope) -> Result<Vec<String>> {
    scope
        .paths
        .iter()
        .map(|name| {
            let path = relative.join(name);
            let path = path
                .to_str()
                .context("Package paths need to be valid UTF-8")?;
            #[cfg(windows)]
            let path = &path.replace('\\', "/");
            literal(path)
        })
        .collect()
}

/// Reuse exactly the paths selected at approval time, including in conflict
/// resolution. A lost specification must never turn omissions into deletions.
pub(super) async fn listed(worktree: &Path) -> Result<Option<Vec<String>>> {
    if !scoped(worktree) {
        return Ok(None);
    }
    let file = run_git_stdout(
        worktree,
        &["rev-parse", "--git-path", "info/sparse-checkout"],
    )
    .await?;
    let file = worktree.join(file);
    anyhow::ensure!(
        file.symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0),
        "The package checkout has lost its sparse paths. Restore them before retrying"
    );
    let contents = tokio::fs::read_to_string(file).await?;
    let paths = contents
        .lines()
        .map(|line| {
            literal(
                line.strip_prefix('/')
                    .context("Invalid package checkout paths")?,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(paths))
}

/// Capture the approved portion of the source index without locking it.
/// Preserve staged versions, including staged deletions, independently of
/// the working files that will be overlaid on HEAD for the batch itself.
pub(super) async fn index_tree(repository: &Path, home: &Path, paths: &[String]) -> Result<String> {
    let list = ["--literal-pathspecs", "ls-files", "--stage", "-z", "--"]
        .map(OsString::from)
        .into_iter()
        .chain(paths.iter().map(OsString::from));
    let entries = run_git_bytes(repository, list, &[("GIT_OPTIONAL_LOCKS", "0".into())]).await?;
    let scratch = tempfile::tempdir_in(home)?;
    let env = [(
        "GIT_INDEX_FILE",
        scratch.path().join("index").into_os_string(),
    )];
    let load = ["update-index", "-z", "--index-info"].map(OsString::from);
    ensure_git_success(&git_output(repository, load, &env, Some(&entries)).await?)?;
    run_git_stdout_os(repository, [OsString::from("write-tree")], &env).await
}

/// Git selects both tracked and non-ignored files. Check their containing
/// folders before update-index can read contents or run clean filters. An
/// ignored Cargo.toml still marks a different project if its sources are
/// otherwise eligible. Do not descend into wholly ignored directories.
fn check_sources(repository: &Path, paths: &[String], files: &[u8]) -> Result<()> {
    use std::collections::HashSet;
    let selected: HashSet<_> = paths.iter().map(Path::new).collect();
    let mut seen = HashSet::new();
    let entries = std::str::from_utf8(files).context("Package files need valid UTF-8 paths")?;
    for name in entries.split_terminator('\0') {
        let path = Path::new(name);
        let mut current = PathBuf::new();
        let mut inside = false;
        for part in path.components() {
            anyhow::ensure!(
                matches!(part, std::path::Component::Normal(_)),
                "Invalid package path"
            );
            current.push(part);
            if current == path {
                break;
            }
            if !seen.contains(&current) {
                let folder = repository.join(&current);
                match folder.symlink_metadata() {
                    Ok(meta) => {
                        anyhow::ensure!(meta.is_dir(), "Cannot isolate linked package folders")
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(error) => return Err(error.into()),
                }
                if inside {
                    match folder.join("Cargo.toml").symlink_metadata() {
                        Ok(_) => anyhow::bail!(
                            "Cannot isolate a nested Cargo project in {}",
                            current.display()
                        ),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                seen.insert(current.clone());
            }
            inside |= selected.contains(current.as_path());
        }
    }
    Ok(())
}

/// Overlay selected files from the user's working copy on HEAD in a private
/// index. An ignored untracked file must never be smuggled in via a directory.
pub(super) async fn stage(
    repository: &Path,
    paths: Vec<String>,
    env: &[(&str, OsString)],
) -> Result<()> {
    let list = [
        "--literal-pathspecs",
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
    ]
    .map(OsString::from)
    .into_iter()
    .chain(paths.iter().map(OsString::from));
    let files = run_git_bytes(repository, list, env).await?;
    let root = repository.to_owned();
    let files = tokio::task::spawn_blocking(move || -> Result<_> {
        check_sources(&root, &paths, &files)?;
        Ok(files)
    })
    .await??;
    let args = ["update-index", "--add", "--remove", "-z", "--stdin"].map(OsString::from);
    ensure_git_success(&git_output(repository, args, env, Some(&files)).await?)
}

/// Materialize selected paths directly. Never check out a full tree first.
pub(super) async fn populate(worktree: &Path, relative: &Path, scope: &PackageScope) -> Result<()> {
    let patterns = selected(relative, scope)?
        .into_iter()
        .map(|path| format!("/{path}\n"))
        .collect::<String>();
    let info = PathBuf::from(run_git_stdout(worktree, &["rev-parse", "--absolute-git-dir"]).await?)
        .join("info");
    tokio::fs::create_dir_all(&info).await?;
    tokio::fs::write(info.join("sparse-checkout"), patterns).await?;
    reset(worktree, "HEAD").await?;
    scope.validate_checkout(&worktree.join(relative)).await
}

async fn args<'a>(worktree: &Path, command: &[&'a str]) -> Result<Vec<&'a str>> {
    if listed(worktree).await?.is_some() {
        return Ok(SPARSE.into_iter().chain(command.iter().copied()).collect());
    }
    Ok(command.to_vec())
}

pub(super) async fn reset(worktree: &Path, tree: &str) -> Result<()> {
    let command = args(worktree, &["read-tree", "--reset", "-u", tree]).await?;
    run_git_stdout(worktree, &command).await?;
    Ok(())
}

/// Keep the skip-worktree bits when the comparison base changes.
pub(super) async fn unstage(worktree: &Path, head: &str) -> Result<()> {
    let command = if scoped(worktree) {
        args(worktree, &["read-tree", "-m", head]).await?
    } else {
        vec!["read-tree", head]
    };
    run_git_stdout(worktree, &command).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn package_snapshot_skips_ignored_projects_and_refuses_nested_sources_before_staging() {
        let temp = tempfile::tempdir().unwrap();
        let repository = temp.path().join("repo");
        let nested = repository.join("crates/api/private");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(repository.join("crates/api/Cargo.toml"), "[package]").unwrap();
        std::fs::write(nested.join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(nested.join("notes"), "never stage").unwrap();
        run_git_stdout(&repository, &["init", "-q"]).await.unwrap();
        // A clean filter runs when Git reads the untracked file for the index.
        run_git_stdout(
            &repository,
            &[
                "config",
                "filter.probe.clean",
                "touch .git/read-private; cat",
            ],
        )
        .await
        .unwrap();
        std::fs::write(
            repository.join(".gitattributes"),
            "crates/api/private/notes filter=probe\n",
        )
        .unwrap();
        let marker = repository.join(".git/read-private");
        run_git_stdout(&repository, &["hash-object", "crates/api/private/notes"])
            .await
            .unwrap();
        assert!(
            marker.exists(),
            "positive control: Git should run the filter"
        );
        std::fs::remove_file(&marker).unwrap();
        let env = [("GIT_INDEX_FILE", temp.path().join("index").into_os_string())];
        let paths = vec!["crates/api".to_owned()];
        let ignored = repository.join(".gitignore");
        std::fs::write(&ignored, "crates/api/private/\n").unwrap();
        stage(&repository, paths.clone(), &env).await.unwrap();
        assert!(!marker.exists());
        // Even when the nested manifest itself is ignored, its project
        // files cannot be included in the containing package's snapshot.
        for rule in ["", "crates/api/private/Cargo.toml\n"] {
            std::fs::write(&ignored, rule).unwrap();
            let result = stage(&repository, paths.clone(), &env).await;
            assert!(
                !marker.exists(),
                "Git read the nested package before rejecting it"
            );
            assert!(result.unwrap_err().to_string().contains("nested"));
        }
    }
    #[tokio::test]
    async fn package_snapshot_reads_only_staged_members_without_locking_the_source_index() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir_all(root.join("api")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        run_git_stdout(&root, &["init", "-q"]).await.unwrap();
        std::fs::write(root.join("api/a"), "staged").unwrap();
        std::fs::write(root.join("other/b"), "private").unwrap();
        run_git_stdout(&root, &["add", "api", "other"])
            .await
            .unwrap();
        std::fs::write(root.join("api/a"), "working").unwrap();
        let lock = root.join(".git/index.lock");
        std::fs::write(&lock, "reserved").unwrap();
        let tree = index_tree(&root, temp.path(), &["api".into()])
            .await
            .unwrap();
        let names = run_git_stdout(&root, &["ls-tree", "-r", "--name-only", &tree])
            .await
            .unwrap();
        assert_eq!(names, "api/a");
        assert_eq!(
            run_git_stdout(&root, &["show", &format!("{tree}:api/a")])
                .await
                .unwrap(),
            "staged"
        );
        assert_eq!(std::fs::read_to_string(lock).unwrap(), "reserved");
    }

    #[cfg(unix)]
    #[test]
    fn package_snapshot_rechecks_parent_links_before_searching_for_nested_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(temp.path(), root.join("crates")).unwrap();
        let error =
            check_sources(&root, &["crates/api".into()], b"crates/api/src/lib.rs\0").unwrap_err();
        assert!(error.to_string().contains("linked"));
    }
}
