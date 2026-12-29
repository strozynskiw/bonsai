//! Pushes a finished branch and opens a draft pull request with `gh`.
//!
//! [`Publisher::preview`] only reads, and names the exact destination.
//! [`Publisher::publish`] is the one function that sends anything. It takes
//! the preview's revision, so what is sent is what the user said yes to.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use super::{FinishError, revision_of};
use crate::forge::checks::{CheckResult, CheckView};
use crate::recheck::{Recheck, code_span, command_label, scoped_label, short_commit};
use crate::storage::{SessionId, Storage};
use crate::util::gh::Gh;
use crate::util::git::{
    ensure_git_success, git_output_within, optional_git_stdout, run_git_bytes, run_git_stdout,
};
use crate::verification::{FinalResult, VerificationRunRecord, final_results};

/// Pre-push hooks may run a test suite.
const PUSH_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_LISTED_COMMITS: usize = 20;
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_BYTES: usize = 60 * 1024;
const MAX_CHECK_CHARS: usize = 200;

/// Results of the checks that ran on a pull request's latest commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Checks {
    pub passed: usize,
    pub failed: usize,
    pub pending: usize,
    /// Stopped before they had a result.
    pub cancelled: usize,
    /// Names of the failed checks.
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PullRequest {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// `open`, `closed` or `merged`.
    pub state: String,
    pub draft: bool,
    pub checks: Checks,
}

/// The latest commit saved by this session and its branch's local tip.
/// Looking it up never fetches a remote or switches the checkout.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SessionCommit {
    branch: String,
    commit: String,
    tip: Option<String>,
}

impl SessionCommit {
    fn current(&self) -> bool {
        self.tip.as_ref() == Some(&self.commit)
    }
}

/// Where a branch would go, for the user to agree to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PublishPreview {
    /// Identifies this branch, commit and destination together.
    pub revision: String,
    pub branch: String,
    pub commit: String,
    pub remote: String,
    /// The address pushed to, without any credentials.
    pub url: String,
    /// The repository the pull request is opened in, as `owner/name`.
    pub repository: String,
    /// The branch the pull request asks to merge into.
    pub base: String,
    /// Subjects of the commits it holds, newest first, up to a limit.
    pub commits: Vec<String>,
    pub commit_count: usize,
    /// An open pull request that a push would update.
    pub pull_request: Option<PullRequest>,
    pub title: String,
    pub body: String,
    /// Why this branch cannot be published.
    pub blocked: Option<String>,
}

impl PublishPreview {
    /// Adds what the session knows to the drafted description: the issue it
    /// was started for and the results of the checks.
    ///
    /// # Errors
    ///
    /// Fails when storage cannot be read.
    pub(crate) async fn describe_session(
        &mut self,
        storage: &Storage,
        session: SessionId,
    ) -> anyhow::Result<()> {
        if self.pull_request.is_some() {
            return Ok(());
        }
        if let Some(issue) = storage.session_issue(session).await? {
            let closing = issue.closing_line(&self.repository);
            if !self.body.lines().any(|line| line.trim() == closing) {
                self.append(&closing);
            }
        }
        self.append(&checks_text(
            &storage.load_verification_runs(session).await?,
        ));
        let recheck = storage.session_recheck(session).await?;
        self.append(&recheck_text(recheck, &self.commit));
        Ok(())
    }

    fn append(&mut self, paragraph: &str) {
        // An addition must not make the description too long to send.
        if paragraph.is_empty() || self.body.len() + paragraph.len() + 3 > MAX_BODY_BYTES {
            return;
        }
        let body = self.body.trim_end();
        let gap = if body.is_empty() { "" } else { "\n\n" };
        self.body = format!("{body}{gap}{paragraph}\n");
    }
}

/// The results that speak for the final files. Older ones say nothing about
/// what is delivered.
fn checks_text(runs: &[VerificationRunRecord]) -> String {
    let results = final_results(runs)
        .into_iter()
        .filter_map(|(check, result)| {
            let outcome = match result {
                FinalResult::Passed => "passed",
                FinalResult::Failed => "failed",
                FinalResult::Blocked | FinalResult::FilesChanged => return None,
            };
            Some((
                scoped_label(&check.command, check.directory.as_deref()),
                outcome,
            ))
        });
    check_list("Checks when bonsai finished:", results)
}

/// What the checks came to on a clean copy, if it was a copy of `commit`.
fn recheck_text(recheck: Option<Recheck>, commit: &str) -> String {
    let Some(recheck) = recheck.filter(|recheck| recheck.commit == commit) else {
        return String::new();
    };
    let heading = format!("Checks on a clean copy of {}:", short_commit(commit));
    let results = recheck
        .checks
        .into_iter()
        .map(|check| (command_label(&check.command), check.result.label()));
    check_list(&heading, results)
}

fn check_list(heading: &str, results: impl Iterator<Item = (String, &'static str)>) -> String {
    let lines: Vec<String> = results
        .map(|(shown, result)| {
            let shown = match shown.char_indices().nth(MAX_CHECK_CHARS) {
                Some((end, _)) => format!("{}…", &shown[..end]),
                None => shown,
            };
            format!("- {}: {result}", code_span(&shown))
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("{heading}\n\n{}", lines.join("\n"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublishRequest {
    /// The [`PublishPreview::revision`] the user agreed to.
    pub revision: String,
    pub branch: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PublishReceipt {
    pub branch: String,
    pub commit: String,
    /// The pull request's address.
    pub url: String,
    /// False when an open pull request was updated instead.
    pub created: bool,
    /// Whether this session saved the link after the push succeeded.
    pub linked: bool,
}

/// Runs Git and `gh` for one repository.
#[derive(Debug)]
pub(crate) struct Publisher {
    repository: PathBuf,
    gh: Gh,
}

/// Only the mutable inputs to approval. Recheck these after pushing without
/// reading the commit descriptions or preparing another preview.
#[derive(Debug)]
struct Destination {
    revision: String,
    commit: String,
    remote: String,
    url: String,
    target: Target,
    base: String,
    pull_request: Option<PullRequest>,
}

/// Where the pull request goes, from what `gh` knows about the remote.
#[derive(Debug)]
struct Target {
    /// `--repo` value; an address, so other GitHub hosts work too.
    url: String,
    name: String,
    default_branch: String,
    /// GitHub's address for the repository pushed to, even for a renamed fork.
    head_url: String,
    /// Owner of the repository pushed to.
    head_owner: String,
    /// The remote is a fork, and the pull request goes to its parent.
    fork: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryView {
    name_with_owner: String,
    url: String,
    #[serde(default)]
    is_fork: bool,
    parent: Option<ParentView>,
    default_branch_ref: Option<BranchView>,
}

#[derive(Debug, Deserialize)]
struct ParentView {
    name: String,
    owner: OwnerView,
}

#[derive(Debug, Deserialize)]
struct OwnerView {
    login: String,
}

#[derive(Debug, Deserialize)]
struct BranchView {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestView {
    number: u64,
    url: String,
    title: String,
    state: String,
    #[serde(default)]
    is_draft: bool,
    head_ref_oid: Option<String>,
    #[serde(default)]
    status_check_rollup: Option<Vec<CheckView>>,
}

/// Approving a push needs the PR's actual base. Reading its status does not.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedPullRequest {
    #[serde(flatten)]
    view: PullRequestView,
    base_ref_name: String,
    head_repository_owner: Option<OwnerView>,
}

const PULL_REQUEST_FIELDS: &str =
    "number,url,title,state,isDraft,headRefOid,statusCheckRollup,headRepositoryOwner";

impl PullRequest {
    fn for_commit(view: PullRequestView, commit: &str) -> Self {
        // GitHub may still show the previous head after a push. Keep the PR
        // destination but report no checks until it names this exact commit.
        let rollup = view.status_check_rollup.filter(|_| {
            matches!(commit.len(), 40 | 64)
                && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
                && view.head_ref_oid.as_deref() == Some(commit)
        });
        let mut checks = Checks::default();
        for check in rollup.unwrap_or_default() {
            match check.result() {
                CheckResult::Passed => checks.passed += 1,
                CheckResult::Pending => checks.pending += 1,
                CheckResult::Cancelled => checks.cancelled += 1,
                CheckResult::Failed => {
                    checks.failed += 1;
                    checks.failures.extend(check.name());
                }
            }
        }
        Self {
            number: view.number,
            url: view.url,
            title: view.title,
            state: view.state.to_ascii_lowercase(),
            draft: view.is_draft,
            checks,
        }
    }
}

impl Publisher {
    /// The branch recorded for this session, even if a different branch is checked out.
    ///
    /// # Errors
    ///
    /// Fails if storage cannot be read or Git cannot be started.
    pub(crate) async fn last_commit(
        &self,
        storage: &Storage,
        session: SessionId,
    ) -> anyhow::Result<Option<SessionCommit>> {
        let Some(saved) = storage.session_branch(session).await? else {
            return Ok(None);
        };
        // A tag must never stand in for a deleted branch.
        let reference = format!("refs/heads/{}", saved.branch);
        let output = crate::util::git::git_output(
            &self.repository,
            ["show-ref", "--verify", "--hash", &reference].map(OsString::from),
            &[("GIT_NO_LAZY_FETCH", "1".into())],
            None,
        )
        .await?;
        let tip = if output.status.success() {
            Some(crate::util::git::trimmed_stdout(&output)?)
        } else {
            None
        };
        Ok(Some(SessionCommit {
            branch: saved.branch,
            commit: saved.commit,
            tip,
        }))
    }

    /// Preview only the recorded work, optionally immediately after a commit.
    ///
    /// # Errors
    ///
    /// Refuses a moved or missing branch, including a change during the preview.
    pub(crate) async fn session_preview(
        &self,
        storage: &Storage,
        session: SessionId,
        expected: Option<&super::CommitReceipt>,
    ) -> Result<PublishPreview, FinishError> {
        let saved = self
            .last_commit(storage, session)
            .await?
            .ok_or_else(|| FinishError::Invalid("Commit this work first.".into()))?;
        if !saved.current()
            || expected.is_some_and(|receipt| {
                receipt.branch != saved.branch || receipt.commit != saved.commit
            })
        {
            return Err(FinishError::Changed);
        }
        let mut preview = self.preview(&saved.branch).await?;
        if preview.commit != saved.commit {
            return Err(FinishError::Changed);
        }
        preview.describe_session(storage, session).await?;
        // GitHub may have taken long enough for the branch or session to move.
        if self.last_commit(storage, session).await? != Some(saved) {
            return Err(FinishError::Changed);
        }
        Ok(preview)
    }

    pub(crate) fn new(repository: &Path) -> Self {
        Self {
            repository: repository.to_path_buf(),
            gh: Gh::new(repository),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_gh(repository: &Path, gh: &Path) -> Self {
        Self {
            repository: repository.to_path_buf(),
            gh: Gh::with_program(repository, gh),
        }
    }

    /// Where `branch` would go. Asks GitHub about the repository, and sends
    /// and changes nothing.
    ///
    /// # Errors
    ///
    /// [`FinishError::Invalid`] without a usable branch or remote, and
    /// [`FinishError::Git`] with what Git or `gh` said.
    pub(crate) async fn preview(&self, branch: &str) -> Result<PublishPreview, FinishError> {
        let Destination {
            revision,
            commit,
            remote,
            url,
            target,
            base,
            pull_request,
        } = self.destination(branch).await?;
        let commits = self.commits(&remote, &base, &commit).await?;
        let blocked = if !target.fork && target.default_branch == branch {
            Some(format!(
                "{branch} is the default branch. Commit to a new branch to open a pull request."
            ))
        } else if commits.is_empty() {
            Some(format!("{branch} has no commits beyond {base}."))
        } else {
            None
        };
        let (title, body) = self.describe(&commit, &commits).await?;
        Ok(PublishPreview {
            revision,
            branch: branch.to_string(),
            commit,
            remote,
            url,
            repository: target.name,
            base,
            commit_count: commits.len(),
            commits: commits.into_iter().take(MAX_LISTED_COMMITS).collect(),
            pull_request,
            title,
            body,
            blocked,
        })
    }

    async fn destination(&self, branch: &str) -> Result<Destination, FinishError> {
        let commit = self
            .git_optional(&["rev-parse", "--verify", &format!("refs/heads/{branch}")])
            .await?
            .ok_or_else(|| FinishError::Invalid(format!("There is no branch {branch}.")))?;
        let remote = self.remote(branch).await?;
        let addresses = run_git_stdout(
            &self.repository,
            &["remote", "get-url", "--push", "--all", &remote],
        )
        .await?;
        let mut addresses = addresses.lines();
        let (Some(address), None) = (addresses.next(), addresses.next()) else {
            return Err(FinishError::Invalid(format!(
                "The remote {remote} pushes to several addresses. Push it yourself."
            )));
        };
        let url = without_credentials(address);
        let target = self.target(&url).await?;
        let (base, pull_request) = match self.open_pull_request(&target, branch).await? {
            Some(open) => (
                open.base_ref_name,
                Some(PullRequest::for_commit(open.view, &commit)),
            ),
            None => (target.default_branch.clone(), None),
        };
        // Include both ends of a fork. The target alone does not identify
        // the repository or owner that `gh pr create --head` will use.
        let revision = revision_of([
            Some(branch),
            Some(&commit),
            Some(&remote),
            Some(address),
            Some(&target.head_url),
            target.fork.then_some(target.head_owner.as_str()),
            Some(&target.url),
            Some(&target.name),
            Some(&base),
            // An update and a new draft are different approvals.
            pull_request
                .as_ref()
                .map(|pr| pr.number.to_string())
                .as_deref(),
            pull_request.as_ref().map(|pr| pr.url.as_str()),
        ]);
        Ok(Destination {
            revision,
            commit,
            remote,
            url,
            target,
            base,
            pull_request,
        })
    }

    /// Pushes the branch, without force, and opens a draft pull request or
    /// leaves the push to update the open one. Call only on the user's yes.
    ///
    /// # Errors
    ///
    /// [`FinishError::Changed`] when the branch or destination is not what the
    /// user agreed to; nothing was sent then. [`FinishError::Git`] says
    /// whether the branch was already pushed.
    pub(crate) async fn publish(
        &self,
        request: &PublishRequest,
        storage: &Storage,
        session: SessionId,
    ) -> Result<PublishReceipt, FinishError> {
        let title = request.title.trim();
        if title.is_empty() || title.contains(['\n', '\0']) {
            return Err(FinishError::Invalid("Write a one-line title.".into()));
        }
        if title.chars().count() > MAX_TITLE_CHARS || request.body.len() > MAX_BODY_BYTES {
            return Err(FinishError::Invalid(
                "The title or description is too long.".into(),
            ));
        }
        let saved = self.last_commit(storage, session).await?;
        if saved
            .as_ref()
            .is_some_and(|record| record.branch != request.branch || !record.current())
        {
            return Err(FinishError::Changed);
        }
        let now = self.preview(&request.branch).await?;
        if now.revision != request.revision
            || saved
                .as_ref()
                .is_some_and(|record| record.commit != now.commit)
            || self.last_commit(storage, session).await? != saved
        {
            return Err(FinishError::Changed);
        }
        if let Some(reason) = now.blocked {
            return Err(FinishError::Invalid(reason));
        }
        // A push can succeed even when creating the draft fails. Keep the
        // approval independently of the eventual receipt, before either write.
        let action = match &now.pull_request {
            Some(pr) => format!("Update PR #{}", pr.number),
            None => "Open draft".to_owned(),
        };
        let mut subject = format!(
            "{action} · {} into {}:{} · {}",
            now.branch, now.repository, now.base, now.commit
        );
        crate::redact::redact_in_place(&mut subject);
        storage
            .record_authorization_decision(
                session,
                crate::storage::NewAuthorizationDecision {
                    tool_call_id: None,
                    surface: "publish",
                    subject: &subject,
                    effects: &["remote-write"],
                    risk_tier: "high",
                    rule_source: "explicit",
                    autonomy_level: "manual",
                    sandbox_posture: "operator",
                    decision: "allow",
                    reason: "Approved the reviewed branch, commit and destination.",
                },
            )
            .await
            .context("Nothing pushed. Could not record approval")?;
        // The commit is named, so a later commit on the branch is not sent.
        let refspec = format!("{}:refs/heads/{}", now.commit, now.branch);
        let output = git_output_within(
            PUSH_TIMEOUT,
            &self.repository,
            [
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                &now.remote,
                &refspec,
            ]
            .map(OsString::from),
            // There is no terminal to answer on: fail instead of hanging.
            &[
                ("GIT_TERMINAL_PROMPT", OsString::from("0")),
                ("SSH_ASKPASS_REQUIRE", OsString::from("force")),
            ],
            None,
        )
        .await?;
        ensure_git_success(&output)?;
        let upstream = format!("--set-upstream-to={}/{}", now.remote, now.branch);
        if let Err(error) = self.git_optional(&["branch", &upstream, &now.branch]).await {
            tracing::warn!(error = %format!("{error:#}"), "pushed branch has no upstream");
        }
        // The push can take minutes. A different destination is never a
        // successful update and must not be used to create a draft.
        let target = self.confirm_destination(&now).await.with_context(|| {
            format!(
                "{} was pushed to {}, but the pull request destination could not be confirmed. Run /pr to review it again.",
                now.branch, now.remote
            )
        })?;
        let (url, created) = if let Some(open) = now.pull_request {
            (open.url, false)
        } else {
            let url = self
                .create_pull_request(&now, &target, title, &request.body)
                .await
                .with_context(|| {
                    format!(
                        "{} was pushed to {}, but no pull request was opened",
                        now.branch, now.remote
                    )
                })?;
            (url, true)
        };
        // Publication is complete. A local save failure must not invite
        // another push or hide the URL that the user needs to keep.
        let linked = storage
            .record_session_pull_request(session, &now.branch, &now.commit, &url)
            .await
            .inspect_err(|_| tracing::warn!(%session, "could not save the pull request link"))
            .is_ok();
        Ok(PublishReceipt {
            branch: now.branch,
            commit: now.commit,
            url,
            created,
            linked,
        })
    }

    /// The pull request at `url`, with checks only for `commit`.
    ///
    /// # Errors
    ///
    /// Fails when `gh` cannot read it.
    pub(crate) async fn status(&self, url: &str, commit: &str) -> anyhow::Result<PullRequest> {
        let view: PullRequestView = self
            .gh
            .json(&["pr", "view", url, "--json", PULL_REQUEST_FIELDS])
            .await?;
        Ok(PullRequest::for_commit(view, commit))
    }

    async fn confirm_destination(&self, approved: &PublishPreview) -> anyhow::Result<Target> {
        let current = self.destination(&approved.branch).await?;
        anyhow::ensure!(
            current.revision == approved.revision,
            "The branch, repository or pull request changed during the push."
        );
        Ok(current.target)
    }

    async fn create_pull_request(
        &self,
        approved: &PublishPreview,
        target: &Target,
        title: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        let head = if target.fork {
            format!("{}:{}", target.head_owner, approved.branch)
        } else {
            approved.branch.clone()
        };
        let output = self
            .gh
            .run(
                &[
                    "pr",
                    "create",
                    "--draft",
                    "--repo",
                    &target.url,
                    "--base",
                    &approved.base,
                    "--head",
                    &head,
                    "--title",
                    title,
                    "--body-file",
                    "-",
                ],
                Some(body.as_bytes()),
            )
            .await?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| line.starts_with("https://"))
            .map(str::to_string)
            .context("gh did not return the pull request's address")
    }

    async fn git_optional(&self, args: &[&str]) -> anyhow::Result<Option<String>> {
        optional_git_stdout(&self.repository, args).await
    }

    /// The remote `git push` would use for `branch`.
    async fn remote(&self, branch: &str) -> Result<String, FinishError> {
        for key in [
            format!("branch.{branch}.pushRemote"),
            "remote.pushDefault".to_string(),
            format!("branch.{branch}.remote"),
        ] {
            if let Some(remote) = self.git_optional(&["config", "--get", &key]).await?
                && remote != "."
            {
                return Ok(remote);
            }
        }
        let remotes = run_git_stdout(&self.repository, &["remote"]).await?;
        let remotes: Vec<&str> = remotes.lines().collect();
        match remotes.as_slice() {
            [] => Err(FinishError::Invalid(
                "This repository has no remote to push to.".into(),
            )),
            [only] => Ok((*only).to_string()),
            many if many.contains(&"origin") => Ok("origin".to_string()),
            _ => Err(FinishError::Invalid(
                "This repository has several remotes. Set remote.pushDefault in Git first.".into(),
            )),
        }
    }

    async fn target(&self, url: &str) -> anyhow::Result<Target> {
        const FIELDS: &str = "nameWithOwner,url,isFork,parent,defaultBranchRef";
        let pushed: RepositoryView = self
            .gh
            .json(&["repo", "view", url, "--json", FIELDS])
            .await?;
        let head_url = pushed.url.clone();
        let head_owner = pushed
            .name_with_owner
            .split('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let (view, fork) = match (&pushed.parent, pushed.is_fork) {
            (Some(parent), true) => {
                // The same host, with the parent's owner and name.
                let host = pushed
                    .url
                    .strip_suffix(&pushed.name_with_owner)
                    .context("gh returned an unexpected repository address")?;
                let url = format!("{host}{}/{}", parent.owner.login, parent.name);
                let view: RepositoryView = self
                    .gh
                    .json(&["repo", "view", &url, "--json", FIELDS])
                    .await?;
                (view, true)
            }
            _ => (pushed, false),
        };
        Ok(Target {
            default_branch: view
                .default_branch_ref
                .map(|branch| branch.name)
                .filter(|name| !name.is_empty())
                .context("The repository has no default branch yet")?,
            url: view.url,
            name: view.name_with_owner,
            head_url,
            head_owner,
            fork,
        })
    }

    async fn open_pull_request(
        &self,
        target: &Target,
        branch: &str,
    ) -> anyhow::Result<Option<ListedPullRequest>> {
        let fields = format!("{PULL_REQUEST_FIELDS},baseRefName");
        let found: Vec<ListedPullRequest> = self
            .gh
            .json(&[
                "pr",
                "list",
                "--repo",
                &target.url,
                "--head",
                branch,
                "--state",
                "open",
                "--json",
                &fields,
            ])
            .await?;
        // `--head` matches the name in every fork, so check whose it is.
        let mut matching = found.into_iter().filter(|pr| {
            pr.head_repository_owner
                .as_ref()
                .is_some_and(|owner| owner.login.eq_ignore_ascii_case(&target.head_owner))
        });
        let Some(open) = matching.next() else {
            return Ok(None);
        };
        anyhow::ensure!(
            !open.base_ref_name.trim().is_empty(),
            "GitHub did not report the base of pull request #{}.",
            open.view.number
        );
        anyhow::ensure!(
            matching.next().is_none(),
            "Pushing {branch} would update several open pull requests. Review them before pushing manually."
        );
        Ok(Some(open))
    }

    /// Subjects of the commits `commit` adds to `base`, newest first.
    async fn commits(&self, remote: &str, base: &str, commit: &str) -> anyhow::Result<Vec<String>> {
        let mut from = None;
        for reference in [
            format!("refs/remotes/{remote}/{base}"),
            format!("refs/heads/{base}"),
        ] {
            from = self
                .git_optional(&["rev-parse", "--verify", "--quiet", &reference])
                .await?;
            if from.is_some() {
                break;
            }
        }
        // Without a copy of the base, only the newest commit is certain.
        let range = from.map_or_else(
            || vec!["-n1".to_string(), commit.to_string()],
            |from| vec![format!("{from}..{commit}")],
        );
        let mut args = vec!["log".to_string(), "-z".into(), "--format=%s".into()];
        args.extend(range);
        let log =
            run_git_bytes(&self.repository, args.into_iter().map(OsString::from), &[]).await?;
        Ok(log
            .split(|byte| *byte == 0)
            .filter(|subject| !subject.is_empty())
            .map(|subject| String::from_utf8_lossy(subject).trim().to_string())
            .collect())
    }

    /// A title and description: one commit speaks for itself, several are listed.
    async fn describe(&self, commit: &str, commits: &[String]) -> anyhow::Result<(String, String)> {
        let title = commits.last().cloned().unwrap_or_default();
        let body = if commits.len() > 1 {
            commits
                .iter()
                .rev()
                .map(|subject| format!("- {subject}"))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            run_git_stdout(&self.repository, &["log", "-n1", "--format=%b", commit]).await?
        };
        Ok((title, body))
    }
}

/// An address as it may be shown, without a user name or token in it.
fn without_credentials(address: &str) -> String {
    match address.split_once("://") {
        Some((scheme, rest)) if scheme != "ssh" => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}/{path}")
        }
        _ => address.to_string(),
    }
}

#[cfg(all(test, unix))]
mod tests;
