//! One read of the selected PR. Return at most one cause for the user to repair.

use anyhow::{Context, ensure};
use serde::Deserialize;

use super::checks::{CheckResult, CheckView, FailedCheck, Feedback};
use super::pull_request::PullRequestAddress;
use super::{one_line, shortened};
use crate::util::ansi::strip_terminal_controls;
use crate::util::gh::Gh;

/// A matrix build can have hundreds of failed jobs. Sample only a few logs.
const MAX_JOBS: usize = 3;

#[derive(Debug)]
pub(crate) struct Candidate {
    pub(crate) check: FailedCheck,
    pub(crate) paths: Vec<String>,
    pub(crate) cause: String,
}

/// The exact paths in this PR at the local revision.
///
/// # Errors
///
/// Refuses a closed, superseded or incomplete pull request.
pub(crate) async fn current(
    gh: &Gh,
    url: &str,
    check: &FailedCheck,
) -> anyhow::Result<Vec<String>> {
    let address = PullRequestAddress::parse(url)?;
    let fresh = view(gh, &address, &check.commit).await?;
    ensure!(
        fresh.failed.iter().any(|other| check.still_failed(other)),
        "The check is no longer failing. No repair started."
    );
    Ok(fresh.paths)
}

/// Read a cluster of failing jobs, or the latest unresolved inline review.
///
/// # Errors
///
/// Fails if the PR no longer matches the checkout or GitHub cannot be read.
pub(crate) async fn read(
    gh: &Gh,
    url: &str,
    expected_commit: &str,
) -> anyhow::Result<Option<Candidate>> {
    let address = PullRequestAddress::parse(url)?;
    let View { paths, mut failed } = view(gh, &address, expected_commit).await?;
    if failed.is_empty() {
        return review(gh, address, expected_commit, paths).await;
    }

    // Prefer a job with a local Actions log. Ignore unrelated failures, so
    // the request and its eventual commit cover one cause only.
    failed.sort_by_key(|check| check.job(&address).is_none());
    let mut group = Vec::new();
    for check in failed.into_iter().take(MAX_JOBS) {
        group.push(
            FailedCheck::from_check(gh, address.clone(), expected_commit.into(), check).await?,
        );
    }
    let fresh = view(gh, &address, expected_commit).await?;
    // A rerun may have passed or a newer job may have replaced this one
    // without changing the commit.
    let mut active = group
        .into_iter()
        .filter(|failure| fresh.failed.iter().any(|check| failure.still_failed(check)));
    let Some(mut check) = active.next() else {
        return Ok(None);
    };
    let cause = check.cause();
    check.others = active
        .filter(|other| other.cause() == cause)
        .map(|other| other.name)
        .collect();
    if !check.others.is_empty() {
        check.feedback = Feedback::MatchingChecks;
    }
    Ok(Some(Candidate {
        check,
        paths: fresh.paths,
        cause,
    }))
}

struct View {
    paths: Vec<String>,
    failed: Vec<CheckView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    state: String,
    head_ref_oid: String,
}

impl Head {
    fn verify(&self, address: &PullRequestAddress, expected: &str) -> anyhow::Result<()> {
        ensure!(
            self.state == "OPEN",
            "{address} is no longer open. No repair started."
        );
        ensure!(
            !expected.is_empty() && self.head_ref_oid == expected,
            "{address} is on a different commit. Check out the latest revision first."
        );
        Ok(())
    }
}

async fn view(gh: &Gh, address: &PullRequestAddress, expected: &str) -> anyhow::Result<View> {
    #[derive(Deserialize)]
    struct File {
        path: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Snapshot {
        #[serde(flatten)]
        head: Head,
        changed_files: usize,
        files: Vec<File>,
        status_check_rollup: Option<Vec<CheckView>>,
    }

    let response: Snapshot = gh
        .json(&[
            "pr",
            "view",
            &address.url(),
            "--json",
            "state,headRefOid,files,changedFiles,statusCheckRollup",
        ])
        .await?;
    response.head.verify(address, expected)?;
    let mut paths: Vec<_> = response.files.into_iter().map(|file| file.path).collect();
    paths.sort_unstable();
    paths.dedup();
    ensure!(
        !paths.is_empty() && paths.len() == response.changed_files,
        "GitHub did not return the full list of changed files on {address}."
    );
    // Literal names only. Keep the validation independent of the OS on
    // which this session happens to run.
    ensure!(
        paths.iter().all(|path| {
            !path.contains(['\\', ':'])
                && !path.contains(char::is_control)
                && path.split('/').all(|part| {
                    !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git")
                })
        }),
        "GitHub returned an unsafe path for {address}."
    );
    Ok(View {
        paths,
        failed: response
            .status_check_rollup
            .unwrap_or_default()
            .into_iter()
            .filter(|check| check.result() == CheckResult::Failed)
            .collect(),
    })
}

fn key(kind: &str, text: &str) -> String {
    blake3::hash(format!("{kind}\0{}", one_line(text)).as_bytes())
        .to_hex()
        .to_string()
}

/// Prefer a named failing test or a compiler diagnostic over timestamps,
/// step names and generic exit codes. When no diagnostic stands out, stay
/// conservative rather than guessing that two unrelated jobs are the same.
pub(super) fn check_cause(name: &str, log: &str) -> String {
    let mut lines = log.lines().map(str::trim).peekable();
    while let Some(line) = lines.next() {
        let line = line.strip_prefix("##[error]").unwrap_or(line).trim();
        if line.starts_with("error: could not compile")
            || line.starts_with("error: test failed")
            || line.starts_with("Process completed with exit code")
        {
            continue;
        }
        // Go appends a different elapsed time to each failing test name.
        if let Some(test) = line.strip_prefix("--- FAIL: ") {
            let name = test.split_whitespace().next().unwrap_or_default();
            if !name.is_empty() {
                return key("go test", name);
            }
        }
        if [
            "error:",
            "error[",
            "Error:",
            "fatal:",
            "FAIL:",
            "FAIL ",
            "FAILED ",
            "AssertionError:",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
            || line.ends_with(" ... FAILED")
            || line.contains(" panicked at ")
        {
            // The same compiler error can be unrelated in different files.
            // Line numbers often shift when a fix lands on the same branch.
            if let Some(place) = lines.peek().and_then(|next| next.strip_prefix("--> ")) {
                let file = place.trim_end_matches(|c: char| c == ':' || c.is_ascii_digit());
                return key(&format!("diagnostic:{file}"), line);
            }
            return key("diagnostic", line);
        }
    }
    key("check", name)
}

// `gh pr view --json reviews` omits whether an inline thread has been
// resolved. Read the newest reply only, never resurrect a superseded one.
const THREADS: &str = r#"query=query($owner:String!, $name:String!, $number:Int!) {
  repository(owner:$owner, name:$name) {
    pullRequest(number:$number) {
      state headRefOid
      reviewThreads(last:50) {
        nodes {
          isOutdated isResolved path line diffSide
          comments(last:1) {
            nodes { body state isMinimized originalCommit { oid } pullRequestReview { state } }
          }
        }
      }
    }
  }
}"#;

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
    is_outdated: bool,
    path: String,
    line: Option<u64>,
    diff_side: Option<String>,
    comments: Nodes<Comment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    body: String,
    state: String,
    original_commit: Option<Commit>,
    is_minimized: bool,
    pull_request_review: Option<Review>,
}

#[derive(Deserialize)]
struct Review {
    state: String,
}

#[derive(Deserialize)]
struct Commit {
    oid: String,
}

async fn review(
    gh: &Gh,
    address: PullRequestAddress,
    expected: &str,
    paths: Vec<String>,
) -> anyhow::Result<Option<Candidate>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Discussion {
        #[serde(flatten)]
        head: Head,
        review_threads: Nodes<Thread>,
    }
    let (owner, name) = address
        .repository
        .split_once('/')
        .context("Expected an owner and repository")?;
    let result: Discussion = gh
        .json(&[
            "api",
            "graphql",
            "--hostname",
            &address.host,
            "-f",
            THREADS,
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("number={}", address.number),
            "--jq",
            ".data.repository.pullRequest",
        ])
        .await?;
    result.head.verify(&address, expected)?;
    for thread in result.review_threads.nodes.into_iter().rev() {
        let Some(line) = thread.line.filter(|n| *n > 0) else {
            continue;
        };
        let Some(comment) = thread.comments.nodes.into_iter().next_back() else {
            continue;
        };
        if thread.is_resolved
            || thread.is_outdated
            || thread.diff_side.as_deref() != Some("RIGHT")
            || paths.binary_search(&thread.path).is_err()
            || comment.state != "SUBMITTED"
            || comment.is_minimized
            || comment
                .pull_request_review
                .is_some_and(|review| matches!(review.state.as_str(), "DISMISSED" | "PENDING"))
            || comment
                .original_commit
                .is_none_or(|commit| commit.oid != expected)
        {
            continue;
        }
        let body = strip_terminal_controls(comment.body.trim());
        if body.trim().is_empty() {
            continue;
        }
        let cause = key(&format!("review:{}", thread.path), &body);
        let check = FailedCheck::review(
            address,
            expected.into(),
            format!("{}:{line}", thread.path),
            shortened(&body, super::MAX_COMMENTS_BYTES).into_owned(),
        );
        return Ok(Some(Candidate {
            check,
            paths,
            cause,
        }));
    }
    Ok(None)
}

#[cfg(all(test, unix))]
mod tests;
