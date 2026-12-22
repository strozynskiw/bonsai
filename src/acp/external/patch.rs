//! Keep the exported patch independent of the model's review context. In
//! particular, no untracked filenames, git log, session or project instructions.
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::process_group::{self, ProcessGroupGuard};

const MAX_PATCH: usize = 50 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Changes,
    Staged,
    Last,
}

impl Scope {
    pub(super) async fn capture(self, root: &Path) -> Result<String> {
        let patch = tokio::time::timeout(Duration::from_secs(10), self.diff(root))
            .await
            .context("git diff timed out")??;
        ensure!(!patch.trim().is_empty(), "no tracked changes in this scope");
        Ok(patch)
    }

    fn git(root: &Path) -> Command {
        let mut git = Command::new("/usr/bin/git");
        git.current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .args([
                "--no-optional-locks",
                "--no-pager",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "log.showSignature=false",
                "-c",
                "diff.noprefix=false",
            ]);
        git
    }

    async fn diff(self, root: &Path) -> Result<String> {
        // --no-ext-diff and --no-textconv do not disable clean/process
        // filters when Git reads the worktree. Only an explicit no-match
        // from the same Git configuration permits that read. Index and
        // commit comparisons use stored blobs without applying filters.
        if self == Self::Changes {
            let status = Self::git(root)
                .args([
                    "config",
                    "--includes",
                    "--name-only",
                    "--get-regexp",
                    r"^filter\..*\.(clean|process)$",
                ])
                .stdout(Stdio::null())
                .status()
                .await
                .context("cannot inspect Git filters")?;
            ensure!(
                status.code() == Some(1),
                "cannot safely preview worktree changes with Git filters. Use --scope staged or --scope last"
            );
        }
        let mut git = Self::git(root);
        if self == Self::Last {
            git.args([
                "show",
                "--root",
                "--format=",
                "--patch",
                "--diff-merges=first-parent",
            ]);
        } else {
            git.arg("diff");
        }
        git.args([
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--unified=3",
        ]);
        match self {
            Self::Changes | Self::Last => git.arg("HEAD"),
            Self::Staged => git.arg("--cached"),
        };
        git.arg("--").stdout(Stdio::piped());
        process_group::configure(&mut git);
        let mut child = git.spawn().context("cannot start git")?;
        let mut group = ProcessGroupGuard::new(child.id());
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .context("missing git output")?
            .take(MAX_PATCH as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= MAX_PATCH,
            "diff exceeds 50 KiB. Select a smaller staged patch"
        );
        let status = child.wait().await?;
        group.disarm();
        ensure!(
            status.success(),
            "cannot read git diff. For a new repository use --scope staged"
        );
        String::from_utf8(bytes).context("review requires a UTF-8 diff")
    }
}

/// Make protocol data safe for a terminal, including when a control sequence
/// or credential was split across two ACP chunks.
pub(super) fn display(raw: &str) -> String {
    let cleaned: String = crate::util::ansi::strip_terminal_controls(raw)
        .chars()
        .filter(|ch| !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    crate::redact::redact(&cleaned).into_owned()
}

fn new_range(line: &str) -> Option<Range<usize>> {
    let header = line.strip_prefix("@@ -")?.split_once(" @@")?.0;
    let (_, new) = header.split_once(" +")?;
    let (start, count) = new.split_once(',').unwrap_or((new, "1"));
    let start = start.parse::<usize>().ok()?;
    Some(start..start.checked_add(count.parse().ok()?)?)
}

// Only parse the new-file header before the first hunk. A real added line
// can itself look like "+++ b/some-other-path".
fn locations(patch: &str) -> HashMap<&str, Vec<Range<usize>>> {
    let mut files = HashMap::<_, Vec<_>>::new();
    let mut path = None;
    let mut header = false;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            header = true;
            path = None;
        } else if header && let Some(file) = line.strip_prefix("+++ b/") {
            path = Some(file.trim_end_matches('\t'));
            header = false;
        } else if let Some(range) = new_range(line) {
            header = false;
            if let Some(file) = path {
                files.entry(file).or_default().push(range);
            }
        }
    }
    files
}

pub(super) fn findings(text: &str, current: Option<&str>) -> String {
    let files = current.map(locations);
    let mut output = String::new();
    for line in display(text).lines().filter(|line| !line.trim().is_empty()) {
        let location = line
            .split_once(": ")
            .and_then(|(prefix, _)| prefix.rsplit_once(':'))
            .and_then(|(path, number)| Some((path, number.parse::<usize>().ok()?)));
        let label = match (location, &files) {
            (_, None) => "stale diff",
            (None, _) => "unlocated",
            (Some((path, n)), Some(map))
                if map
                    .get(path)
                    .is_some_and(|ranges| ranges.iter().any(|range| range.contains(&n))) =>
            {
                "in diff"
            }
            _ => "unmatched",
        };
        output.push_str(&format!("[{label}] {line}\n"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_new_side_hunks_and_ignores_header_like_content() {
        let patch = "diff --git a/foo bar b/foo bar\n+++ b/foo bar\t\n@@ -0,0 +2,2 @@\n+++ b/fake\n+b\n@@ -9 +10 @@\n+x\ndiff --git a/d b/d\n+++ /dev/null\n@@ -4 +3,0 @@\n-d";
        let result = findings(
            "foo bar:2: yes\nfoo bar:4: no\nfoo bar:10: yes\nfake:3: no\nd:3: gone\nrun bash",
            Some(patch),
        );
        assert_eq!(
            result,
            "[in diff] foo bar:2: yes\n[unmatched] foo bar:4: no\n[in diff] foo bar:10: yes\n[unmatched] fake:3: no\n[unmatched] d:3: gone\n[unlocated] run bash\n"
        );
        assert_eq!(
            findings("foo bar:2: yes", None),
            "[stale diff] foo bar:2: yes\n"
        );
    }
}
