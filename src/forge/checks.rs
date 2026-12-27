//! Check results of a pull request, and the log of one that failed.

use anyhow::Context;
use serde::Deserialize;

use super::pull_request::PullRequestAddress;
use super::{UntrustedReference, WebPath, one_line};
use crate::util::ansi::strip_terminal_controls;
use crate::util::gh::Gh;

/// Longest log passed on, in bytes. The end says what went wrong.
const MAX_LOG_BYTES: usize = 40 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckResult {
    Passed,
    Failed,
    Pending,
    /// Stopped before it had a result.
    Cancelled,
}

/// One entry of GitHub's `statusCheckRollup`: a check run, or a commit status
/// with a `context` instead of a name.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckView {
    name: Option<String>,
    context: Option<String>,
    workflow_name: Option<String>,
    status: Option<String>,
    conclusion: Option<String>,
    state: Option<String>,
    details_url: Option<String>,
    target_url: Option<String>,
}

impl CheckView {
    pub(crate) fn result(&self) -> CheckResult {
        if self
            .status
            .as_deref()
            .is_some_and(|status| status != "COMPLETED")
        {
            return CheckResult::Pending;
        }
        let result = self
            .conclusion
            .as_deref()
            .filter(|value| !value.is_empty())
            .or(self.state.as_deref());
        match result {
            None | Some("PENDING" | "EXPECTED") => CheckResult::Pending,
            Some("SUCCESS" | "NEUTRAL" | "SKIPPED") => CheckResult::Passed,
            Some("CANCELLED") => CheckResult::Cancelled,
            Some(_) => CheckResult::Failed,
        }
    }

    pub(crate) fn name(&self) -> Option<String> {
        let name = self.name.as_deref().or(self.context.as_deref())?;
        Some(one_line(&strip_terminal_controls(name)))
    }

    fn link(&self) -> Option<&str> {
        self.details_url.as_deref().or(self.target_url.as_deref())
    }

    /// The GitHub Actions job behind it, if it belongs to `address`.
    pub(super) fn job(&self, address: &PullRequestAddress) -> Option<String> {
        let WebPath { host, parts } = WebPath::parse(self.link()?).ok()??;
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        match parts.as_slice() {
            [owner, name, "actions", "runs", _, "job", job]
                if host == address.host
                    && format!("{owner}/{name}").eq_ignore_ascii_case(&address.repository)
                    && job.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                Some((*job).to_string())
            }
            _ => None,
        }
    }
}

/// Why one PR repair was proposed. Only a group has matching diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Feedback {
    FailedCheck,
    MatchingChecks,
    InlineReview,
}

/// Evidence for a repair on a single revision of an open PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FailedCheck {
    pub(crate) feedback: Feedback,
    pub pull_request: PullRequestAddress,
    /// The commit it ran on.
    pub commit: String,
    pub name: String,
    workflow: Option<String>,
    link: Option<String>,
    /// Other checks that failed on the same commit.
    pub(super) others: Vec<String>,
    /// Output of its failed steps, or `None` when GitHub does not have it.
    log: Option<String>,
}

impl FailedCheck {
    /// Reads the first check that failed on the newest commit of the pull
    /// request at `url`. One whose log can be read goes first.
    ///
    /// # Errors
    ///
    /// Fails if the pull request is closed, no check failed or `gh` cannot read them.
    pub(crate) async fn read(gh: &Gh, url: &str) -> anyhow::Result<Self> {
        let address = PullRequestAddress::parse(url)?;
        let view: PullRequestChecks = gh
            .json(&[
                "pr",
                "view",
                &address.url(),
                "--json",
                "state,headRefOid,statusCheckRollup",
            ])
            .await?;
        // The form may have been open while the PR was merged or closed.
        // Confirm it still needs a repair before requesting any job log.
        anyhow::ensure!(
            view.state == "OPEN",
            "{address} is no longer open. No repair started."
        );
        let mut failed: Vec<CheckView> = view
            .status_check_rollup
            .unwrap_or_default()
            .into_iter()
            .filter(|check| check.result() == CheckResult::Failed)
            .collect();
        anyhow::ensure!(!failed.is_empty(), "No check has failed on {address}.");
        let chosen = failed
            .iter()
            .position(|check| check.job(&address).is_some())
            .unwrap_or(0);
        let check = failed.remove(chosen);
        let mut failure = Self::from_check(gh, address, view.head_ref_oid, check).await?;
        failure.others = failed.iter().filter_map(CheckView::name).collect();
        Ok(failure)
    }

    pub(super) async fn from_check(
        gh: &Gh,
        address: PullRequestAddress,
        commit: String,
        check: CheckView,
    ) -> anyhow::Result<Self> {
        let log = match check.job(&address) {
            Some(job) => Some(failed_steps(gh, &address, &job).await?),
            None => None,
        };
        Ok(Self {
            feedback: Feedback::FailedCheck,
            commit,
            name: check
                .name()
                .context("GitHub returned a check without a name")?,
            link: check.link().map(str::to_string),
            workflow: check.workflow_name.filter(|name| !name.is_empty()),
            others: Vec::new(),
            log: log.filter(|log| !log.is_empty()),
            pull_request: address,
        })
    }

    /// Reuse the same untrusted attachment and commit checks for an inline review.
    pub(super) fn review(
        pull_request: PullRequestAddress,
        commit: String,
        name: String,
        body: String,
    ) -> Self {
        Self {
            feedback: Feedback::InlineReview,
            pull_request,
            commit,
            name,
            workflow: None,
            link: None,
            others: Vec::new(),
            log: Some(body),
        }
    }

    /// Key for matching a failure across jobs and pushes without saving log text.
    pub(crate) fn cause(&self) -> String {
        super::watch::check_cause(&self.name, self.log.as_deref().unwrap_or_default())
    }

    pub(super) fn still_failed(&self, check: &CheckView) -> bool {
        check.result() == CheckResult::Failed
            && self.link.as_deref() == check.link()
            && check.name().as_deref() == Some(self.name.as_str())
    }

    /// The failure as a message can carry it.
    pub(crate) fn reference(&self) -> UntrustedReference {
        let (source, label) = match self.feedback {
            Feedback::InlineReview => ("review", "Inline review"),
            _ => ("check", "Check"),
        };
        let mut text = format!("{label}: {}\n", self.name);
        for (label, value) in [("Workflow", &self.workflow), ("Link", &self.link)] {
            if let Some(value) = value {
                text.push_str(&format!("{label}: {}\n", one_line(value)));
            }
        }
        text.push_str(&format!("Commit: {}\n", self.commit));
        if !self.others.is_empty() {
            let related = if self.feedback == Feedback::MatchingChecks {
                "Same diagnostic in"
            } else {
                "Also failed"
            };
            text.push_str(&format!("{related}: {}\n", self.others.join(", ")));
        }
        text.push('\n');
        match &self.log {
            Some(log) => text.push_str(log),
            None => text.push_str("bonsai can't read this check's log."),
        }
        UntrustedReference {
            source: format!("{source}:{}", self.pull_request.url()),
            body: text,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestChecks {
    state: String,
    head_ref_oid: String,
    #[serde(default)]
    status_check_rollup: Option<Vec<CheckView>>,
}

async fn failed_steps(gh: &Gh, address: &PullRequestAddress, job: &str) -> anyhow::Result<String> {
    let repository = format!("{}/{}", address.host, address.repository);
    let output = gh
        .run(
            &[
                "run",
                "view",
                "--repo",
                &repository,
                "--job",
                job,
                "--log-failed",
            ],
            None,
        )
        .await?;
    Ok(end_of(
        &readable(&String::from_utf8_lossy(&output.stdout)),
        MAX_LOG_BYTES,
    ))
}

/// The log without the job, step and time that `gh` puts before every line.
/// Each step is named once.
fn readable(log: &str) -> String {
    let mut text = String::with_capacity(log.len());
    let mut current = None;
    for line in log.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(_), Some(step), Some(rest)) = (fields.next(), fields.next(), fields.next())
        else {
            push_line(&mut text, line);
            continue;
        };
        if current != Some(step) {
            current = Some(step);
            push_line(&mut text, &format!("Failed step: {step}"));
        }
        push_line(&mut text, without_time(rest));
    }
    text
}

fn push_line(text: &mut String, line: &str) {
    text.push_str(strip_terminal_controls(line).trim_end());
    text.push('\n');
}

/// `2026-12-26T11:20:30.9289171Z message` → `message`.
fn without_time(line: &str) -> &str {
    let line = line.trim_start_matches('\u{feff}');
    let is_time = |word: &str| {
        word.len() >= "2026-12-26T11:20:30Z".len()
            && word.ends_with('Z')
            && word.bytes().all(|byte| {
                byte.is_ascii_digit() || matches!(byte, b'-' | b':' | b'.' | b'T' | b'Z')
            })
    };
    match line.split_once(' ') {
        Some((time, rest)) if is_time(time) => rest,
        None if is_time(line) => "",
        _ => line,
    }
}

/// Whole lines from the end of `text`, at most `limit` bytes of them.
fn end_of(text: &str, limit: usize) -> String {
    let text = text.trim_end();
    if text.len() <= limit {
        return text.to_string();
    }
    let tail = &text[text.ceil_char_boundary(text.len() - limit)..];
    let tail = tail.split_once('\n').map_or(tail, |(_, rest)| rest);
    format!("[earlier lines left out]\n{tail}")
}

#[cfg(test)]
pub(crate) fn test_failed_check() -> FailedCheck {
    FailedCheck {
        feedback: Feedback::FailedCheck,
        pull_request: PullRequestAddress::parse("https://github.com/ada/engine/pull/12").unwrap(),
        commit: "0123456789abcdef".into(),
        name: "test".into(),
        workflow: Some("CI".into()),
        link: None,
        others: Vec::new(),
        log: Some("Failed step: Run tests\nassertion failed: 2 + 2 == 5".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_keeps_steps_and_drops_what_repeats() {
        let log = "test\tBuild\t\u{feff}2026-12-26T11:20:29.1Z ##[group]Run make\n\
                   test\tBuild\t2026-12-26T11:20:30.9289171Z \u{1b}[31merror\u{1b}[0m: a\tb\n\
                   test\tBuild\t2026-12-26T11:20:30.9289675Z \n\
                   test\tLint\tZ is a letter\n\
                   no tabs here\n";
        assert_eq!(
            readable(log),
            "Failed step: Build\n##[group]Run make\nerror: a\tb\n\n\
             Failed step: Lint\nZ is a letter\nno tabs here\n"
        );
    }

    #[test]
    fn a_long_log_keeps_its_end_in_whole_lines() {
        assert_eq!(end_of("one\ntwo\n", 20), "one\ntwo");
        assert_eq!(
            end_of("ééé\ntwo\nthree\n", 10),
            "[earlier lines left out]\ntwo\nthree"
        );
    }

    #[cfg(unix)]
    async fn read(checks: serde_json::Value, log: &str) -> anyhow::Result<FailedCheck> {
        read_in_state(checks, log, "OPEN").await
    }

    #[cfg(unix)]
    async fn read_in_state(
        checks: serde_json::Value,
        log: &str,
        state: &str,
    ) -> anyhow::Result<FailedCheck> {
        let folder = tempfile::tempdir().unwrap();
        let gh = folder.path().join("gh");
        let view =
            serde_json::json!({"state":state, "headRefOid": "abc123", "statusCheckRollup": checks});
        std::fs::write(folder.path().join("view"), view.to_string()).unwrap();
        std::fs::write(folder.path().join("log"), log).unwrap();
        // Only this one job of this repository may be asked for.
        crate::util::git::write_test_script(
            &gh,
            "#!/bin/sh\n\
             case \"$*\" in\n\
             'pr view https://github.com/ada/engine/pull/12 --json state,headRefOid,statusCheckRollup') cat view;;\n\
             'run view --repo github.com/ada/engine --job 34 --log-failed') touch requested; cat log;;\n\
             *) echo \"unexpected: $*\" >&2; exit 1;;\n\
             esac\n",
        );
        let result = FailedCheck::read(
            &Gh::with_program(folder.path(), &gh),
            "https://github.com/ada/engine/pull/12",
        )
        .await;
        if state != "OPEN" {
            assert!(
                !folder.path().join("requested").exists(),
                "downloaded a log for {state}"
            );
        }
        result
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn repair_refuses_a_pull_request_that_closed_after_preview() {
        for state in ["CLOSED", "MERGED"] {
            let checks = serde_json::json!([job("test", "FAILURE", "ada/engine")]);
            let error = read_in_state(checks, "never request this", state)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("no longer open"));
        }
    }

    fn job(name: &str, conclusion: &str, repository: &str) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "workflowName": "CI",
            "status": "COMPLETED",
            "conclusion": conclusion,
            "detailsUrl": format!("https://github.com/{repository}/actions/runs/7/job/34"),
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_failed_check_with_a_log_is_read() {
        let status = serde_json::json!({
            "context": "deploy/preview",
            "state": "FAILURE",
            "targetUrl": "https://example.com/build/1",
        });
        let checks = serde_json::json!([
            job("lint", "SUCCESS", "ada/engine"),
            status,
            job("other", "FAILURE", "eve/engine"),
            job("test", "FAILURE", "ada/engine"),
        ]);
        let check = read(checks, "test\tRun tests\t2026-12-26T11:20:30Z boom\n")
            .await
            .unwrap();
        assert_eq!((&*check.name, &*check.commit), ("test", "abc123"));
        let reference = check.reference();
        assert_eq!(
            reference.source,
            "check:https://github.com/ada/engine/pull/12"
        );
        assert_eq!(
            reference.body,
            "Check: test\nWorkflow: CI\n\
             Link: https://github.com/ada/engine/actions/runs/7/job/34\n\
             Commit: abc123\nAlso failed: deploy/preview, other\n\n\
             Failed step: Run tests\nboom"
        );

        let only_status = read(serde_json::json!([status]), "").await.unwrap();
        assert_eq!(only_status.name, "deploy/preview");
        assert!(
            only_status
                .reference()
                .body
                .ends_with("bonsai can't read this check's log.")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_failure_there_is_nothing_to_repair() {
        let running =
            serde_json::json!({"name": "test", "status": "IN_PROGRESS", "conclusion": ""});
        let checks = serde_json::json!([job("lint", "SUCCESS", "ada/engine"), running]);
        let error = read(checks, "").await.unwrap_err().to_string();
        assert_eq!(error, "No check has failed on ada/engine#12.");
    }
}
