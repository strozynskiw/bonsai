//! Keep ignored setup files intact while previewing or accepting a worker result.

use super::*;
use std::collections::HashSet;

impl Combination {
    /// Would installing the candidate replace ignored setup output or make
    /// it visible to a later snapshot? Restoring a rejected candidate would
    /// then silently discard it.
    ///
    /// # Errors
    ///
    /// Fails if Git cannot compare the selected paths.
    pub(crate) async fn displaces_ignored(&self, checkout: &Checkout) -> Result<bool> {
        let Some(candidate) = &self.candidate else {
            return Ok(false);
        };
        let root = checkout.worktree()?;
        let paths = sparse::listed(root).await?.unwrap_or_default();
        // A build directory can contain thousands of files. Only descend
        // when an incoming path or an ignore rule could affect it.
        let mut command = vec![
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--directory",
        ];
        let names = run_git_bytes(root, scoped(&paths, &command), &[]).await?;
        if names.is_empty() {
            return Ok(false);
        }
        let diff = run_git_bytes(
            root,
            scoped(
                &paths,
                &[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    "-z",
                    &self.accepted,
                    &candidate.latest,
                ],
            ),
            &[],
        )
        .await?;
        // A linked worktree has a .git file. Probe that checkout rather than
        // assuming its filesystem has the same case rules as the repository.
        let fold = root.join(".GIT").try_exists()?;
        let rules_changed = diff.split(|&b| b == 0).any(is_rule);
        let mut ignored = entries(&names);
        let expanded;
        if ignored.iter().any(|name| name.ends_with(b"/")) {
            if !rules_changed && !overlaps_ignored(&ignored, &diff, fold) {
                return Ok(false);
            }
            // Git can report a directory just because all its current
            // files are ignored. A rule like cache/* can still expose a
            // child through a later negation, or permit a new sibling.
            command.pop();
            expanded = run_git_bytes(root, scoped(&paths, &command), &[]).await?;
            ignored = entries(&expanded);
        }
        // Long command output brings its own rule, which outranks any rule
        // the candidate could change above it.
        ignored.retain(|name| !is_saved_output(name));
        if overlaps_ignored(&ignored, &diff, fold) {
            return Ok(true);
        }
        if !rules_changed || ignored.is_empty() {
            return Ok(false);
        }
        // An ignored rule file might become active under the new rules.
        // Never inspect its private contents to decide what it would expose.
        if ignored.iter().any(|name| is_rule(name)) {
            return Ok(true);
        }
        exposes_ignored(checkout, &candidate.latest, &paths, &ignored).await
    }
}

fn entries(names: &[u8]) -> Vec<&[u8]> {
    names
        .split(|&b| b == 0)
        .filter(|name| !name.is_empty())
        .collect()
}

fn scoped(paths: &[String], command: &[&str]) -> Vec<OsString> {
    ["--literal-pathspecs"]
        .into_iter()
        .chain(command.iter().copied())
        .chain(["--"])
        .chain(paths.iter().map(String::as_str))
        .map(OsString::from)
        .collect::<Vec<_>>()
}

fn overlaps_ignored(ignored: &[&[u8]], diff: &[u8], fold: bool) -> bool {
    let key = |name: &[u8]| {
        if !fold {
            return name.to_vec();
        }
        match std::str::from_utf8(name) {
            Ok(name) => name.to_lowercase().into_bytes(),
            Err(_) => name.to_ascii_lowercase(),
        }
    };
    let changed: HashSet<_> = diff
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .map(key)
        .collect();
    let local: HashSet<_> = ignored
        .iter()
        .map(|&name| key(name.strip_suffix(b"/").unwrap_or(name)))
        .collect();
    // A file can replace a directory or vice versa.
    let overlaps = |path: &[u8], others: &HashSet<Vec<u8>>| {
        others.contains(path)
            || path
                .iter()
                .enumerate()
                .any(|(i, b)| *b == b'/' && others.contains(&path[..i]))
    };
    changed.iter().any(|name| overlaps(name, &local))
        || local.iter().any(|name| overlaps(name, &changed))
}

fn is_saved_output(path: &[u8]) -> bool {
    let folder = crate::tool::saved_output::FOLDER.as_bytes();
    // The project can be a folder inside the repository.
    path.windows(folder.len()).enumerate().any(|(start, part)| {
        part == folder
            && path.get(start + folder.len()) == Some(&b'/')
            && (start == 0 || path[start - 1] == b'/')
    })
}

fn is_rule(path: &[u8]) -> bool {
    path.rsplit(|&b| b == b'/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(b".gitignore"))
}

async fn exposes_ignored(
    checkout: &Checkout,
    tree: &str,
    paths: &[String],
    ignored: &[&[u8]],
) -> Result<bool> {
    let root = checkout.worktree()?;
    // Let Git interpret the candidate's ignore files without installing
    // it. In an empty worktree Git reads skip-worktree rules from the
    // index. No ignored bytes or files outside the selection are needed.
    let scratch = tempfile::tempdir_in(checkout.home_dir())?;
    let empty = scratch.path().join("empty");
    tokio::fs::create_dir(&empty).await?;
    let env = [
        ("GIT_WORK_TREE", empty.into_os_string()),
        (
            "GIT_INDEX_FILE",
            scratch.path().join("index").into_os_string(),
        ),
    ];
    run_git(root, ["read-tree", tree].map(OsString::from), &env).await?;
    let files = run_git_bytes(root, scoped(paths, &["ls-files", "-z"]), &env).await?;
    let rules: Vec<_> = files
        .split_inclusive(|b| *b == 0)
        .filter(|file| is_rule(&file[..file.len() - 1]))
        .flatten()
        .copied()
        .collect();
    let mark = ["update-index", "--skip-worktree", "-z", "--stdin"].map(OsString::from);
    ensure_git_success(&git_output(root, mark, &env, Some(&rules)).await?)?;
    // The Git runner drains output while writing, so even a large
    // checkout needs only one process to evaluate the candidate rules.
    let mut input = Vec::new();
    for path in ignored {
        // A leading colon in an ignored name is data, never a pathspec.
        input.extend_from_slice(b"./");
        input.extend_from_slice(path);
        input.push(0);
    }
    let check = ["check-ignore", "-z", "--stdin"].map(OsString::from);
    let output = git_output(root, check, &env, Some(&input)).await?;
    anyhow::ensure!(
        matches!(output.status.code(), Some(0 | 1)),
        "Could not check the proposed ignore rules"
    );
    Ok(output.stdout != input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_rule_names_include_case_aliases_and_nested_directories() {
        for name in [
            b".gitignore".as_slice(),
            b"src/.gitignore",
            b"src/.GITIGNORE",
        ] {
            assert!(is_rule(name));
        }
        assert!(!is_rule(b"src/other.gitignore"));
    }

    #[test]
    fn saved_command_output_is_recognized_only_in_its_own_folder() {
        assert!(is_saved_output(b".bonsai/tool-output/.gitignore"));
        assert!(is_saved_output(b"app/.bonsai/tool-output/bash_1.txt"));
        assert!(!is_saved_output(b".bonsai/tool-output"));
        assert!(!is_saved_output(b".bonsai/config.toml"));
        assert!(!is_saved_output(b"my.bonsai/tool-output/key"));
    }

    #[test]
    fn checks_aliases_and_file_directory_collisions_only_on_path_boundaries() {
        let local: &[&[u8]] = &[b"cache/", b"out/file", b"key", b":magic"];
        for path in [b"Cache/latest".as_slice(), b"OUT", b"KEY", b"Key/nested"] {
            assert!(overlaps_ignored(local, path, true));
            assert!(!overlaps_ignored(local, path, false));
        }
        assert!(overlaps_ignored(local, b"a\0:magic\0", false));
        assert!(!overlaps_ignored(
            local,
            b"cached/x\0out/other\0keys\0",
            true
        ));
    }
}
