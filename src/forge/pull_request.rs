//! Pull requests: what a reviewer has to know, and posting a review.

use anyhow::Context;
use serde::{Deserialize, Serialize};

use super::{AuthorView, CommentView, WebPath, is_name, one_line, plain_number, positive};
use crate::util::gh::Gh;

/// Longest description and longest set of comments passed on, in bytes.
const MAX_BODY_BYTES: usize = 20 * 1024;
const MAX_COMMENTS_BYTES: usize = 40 * 1024;

/// A pull request as the user names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PullRequestTarget {
    /// In the repository of the current folder.
    Number(u64),
    Address(PullRequestAddress),
}

impl PullRequestTarget {
    /// Reads `12`, `#12` or a pull request's address.
    ///
    /// # Errors
    ///
    /// Says what was expected.
    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let text = text.trim();
        match plain_number(text) {
            Some(number) => Ok(Self::Number(positive(number)?)),
            None => PullRequestAddress::parse(text).map(Self::Address),
        }
    }
}

/// Where a pull request is: `https://host/owner/name/pull/number`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PullRequestAddress {
    pub host: String,
    /// `owner/name`.
    pub repository: String,
    pub number: u64,
}

impl PullRequestAddress {
    /// # Errors
    ///
    /// Says why `text` is not the address of a GitHub pull request.
    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let expected =
            || anyhow::anyhow!("Expected a pull request number or address, not: {text}.");
        let WebPath { host, parts } = WebPath::parse(text)?.ok_or_else(expected)?;
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        match parts.as_slice() {
            // Links to a tab, such as `/files`, name the same pull request.
            [owner, name, "pull", number, ..] if is_name(owner) && is_name(name) => Ok(Self {
                host,
                repository: format!("{owner}/{name}"),
                number: positive(number)?,
            }),
            [_, _, "issues", ..] => anyhow::bail!("That is an issue, not a pull request."),
            [.., "-", "merge_requests", _] => anyhow::bail!(
                "GitLab merge requests can't be reviewed yet. GitHub pull requests can."
            ),
            _ => Err(expected()),
        }
    }

    pub(crate) fn url(&self) -> String {
        format!(
            "https://{}/{}/pull/{}",
            self.host, self.repository, self.number
        )
    }

    /// Whether a Git remote's address leads to this repository. The host is
    /// not compared: SSH settings may give it another name.
    pub(crate) fn is_at(&self, remote: &str) -> bool {
        let remote = remote.trim_end_matches('/');
        let remote = remote.strip_suffix(".git").unwrap_or(remote);
        let start = remote.len().checked_sub(self.repository.len());
        start.is_some_and(|start| {
            remote.is_char_boundary(start)
                && remote[start..].eq_ignore_ascii_case(&self.repository)
                && remote[..start].ends_with(['/', ':'])
        })
    }
}

impl std::fmt::Display for PullRequestAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", self.repository, self.number)
    }
}

/// Something already said about a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PullRequestComment {
    pub author: String,
    /// File and line of an inline comment. An outdated one has no line.
    pub place: Option<(String, Option<u64>)>,
    pub body: String,
}

/// An open pull request in the words of whoever wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PullRequest {
    pub address: PullRequestAddress,
    pub title: String,
    pub author: String,
    pub body: String,
    pub base_branch: String,
    /// Oldest first within conversation, reviews and inline comments.
    pub comments: Vec<PullRequestComment>,
}

impl PullRequest {
    /// Reads an open pull request with everything already said about it.
    ///
    /// # Errors
    ///
    /// Fails when `gh` cannot read it, and when it is closed or merged.
    pub(crate) async fn read(gh: &Gh, target: &PullRequestTarget) -> anyhow::Result<Self> {
        let name = match target {
            PullRequestTarget::Number(number) => number.to_string(),
            PullRequestTarget::Address(address) => address.url(),
        };
        let view: View = gh
            .json(&[
                "pr",
                "view",
                &name,
                "--json",
                "title,url,state,body,author,baseRefName,comments,reviews",
            ])
            .await?;
        let address = PullRequestAddress::parse(&view.url)?;
        let state = view.state.to_ascii_lowercase();
        anyhow::ensure!(
            state == "open",
            "{address} is {state}. Only open pull requests can be reviewed."
        );
        let mut comments: Vec<PullRequestComment> = view
            .comments
            .into_iter()
            .chain(view.reviews)
            .filter(|comment| !comment.body.trim().is_empty())
            .map(|comment| PullRequestComment {
                author: login(comment.author),
                place: None,
                body: comment.body,
            })
            .collect();
        comments.extend(inline_comments(gh, &address).await?);
        Ok(Self {
            address,
            title: one_line(&crate::util::ansi::strip_terminal_controls(&view.title)),
            author: login(view.author),
            body: view.body,
            base_branch: view.base_ref_name,
            comments,
        })
    }

    /// Title and description as a reviewer reads them.
    pub(crate) fn describe(&self) -> String {
        format!(
            "Title: {}\nAuthor: {}\n\n{}",
            self.title,
            self.author,
            super::shortened(self.body.trim(), MAX_BODY_BYTES)
        )
    }

    /// What others already said, the newest kept when there is too much.
    pub(crate) fn discussion(&self) -> String {
        let mut room = MAX_COMMENTS_BYTES;
        let mut kept = Vec::new();
        for comment in self.comments.iter().rev() {
            if room == 0 {
                break;
            }
            let body = super::shortened(comment.body.trim(), room);
            room = room.saturating_sub(body.len());
            let place = match &comment.place {
                Some((path, Some(line))) => format!(" on {path}:{line}"),
                Some((path, None)) => format!(" on an older version of {path}"),
                None => String::new(),
            };
            kept.push(format!("{}{place}:\n{body}", comment.author));
        }
        kept.reverse();
        kept.join("\n\n")
    }
}

async fn inline_comments(
    gh: &Gh,
    address: &PullRequestAddress,
) -> anyhow::Result<Vec<PullRequestComment>> {
    let path = format!(
        "repos/{}/pulls/{}/comments?per_page=100",
        address.repository, address.number
    );
    let output = gh
        .run(
            &[
                "api",
                "--hostname",
                &address.host,
                "--paginate",
                // One object per line, whatever the number of pages.
                "--jq",
                ".[] | {path, line, body, author: .user}",
                &path,
            ],
            None,
        )
        .await?;
    serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<InlineView>()
        .map(|comment| {
            let comment = comment.context("gh api returned unexpected output")?;
            Ok(PullRequestComment {
                author: login(comment.author),
                place: Some((comment.path, comment.line)),
                body: comment.body,
            })
        })
        .collect()
}

/// One comment on a line of the new version of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct InlineComment {
    pub path: String,
    pub line: u64,
    pub body: String,
}

/// Posts all comments as one review that neither approves nor blocks.
/// Returns the review's address.
///
/// # Errors
///
/// Fails if the PR is closed, the reviewed commit is stale or GitHub
/// cannot confirm the review.
pub(crate) async fn post_review(
    gh: &Gh,
    address: &PullRequestAddress,
    commit: &str,
    body: &str,
    comments: &[InlineComment],
) -> anyhow::Result<String> {
    #[derive(Serialize)]
    struct Request<'a> {
        commit_id: &'a str,
        event: &'static str,
        body: &'a str,
        comments: &'a [InlineComment],
    }
    #[derive(Deserialize)]
    struct Posted {
        html_url: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Head {
        state: String,
        head_ref_oid: String,
    }

    // GitHub accepts comments pinned to older commits. A new push while
    // reviewing could already have fixed the problem shown to the user.
    let head: Head = gh
        .json(&["pr", "view", &address.url(), "--json", "state,headRefOid"])
        .await
        .context("Nothing was posted. Could not check the pull request again")?;
    anyhow::ensure!(
        head.state == "OPEN",
        "Nothing was posted. {address} is no longer open."
    );
    anyhow::ensure!(
        head.head_ref_oid == commit,
        "Nothing was posted. {address} has changed. Review the latest commit first."
    );
    let request = serde_json::to_vec(&Request {
        commit_id: commit,
        event: "COMMENT",
        body,
        comments,
    })?;
    let path = format!(
        "repos/{}/pulls/{}/reviews",
        address.repository, address.number
    );
    let output = gh
        .run(
            &[
                "api",
                "--hostname",
                &address.host,
                "--method",
                "POST",
                "--input",
                "-",
                &path,
            ],
            Some(&request),
        )
        .await?;
    let posted: Posted =
        serde_json::from_slice(&output.stdout).context("gh api returned unexpected output")?;
    Ok(posted.html_url)
}

fn login(author: Option<AuthorView>) -> String {
    author.map_or_else(|| "unknown".to_string(), |author| author.login)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    title: String,
    url: String,
    state: String,
    #[serde(default)]
    body: String,
    author: Option<AuthorView>,
    base_ref_name: String,
    #[serde(default)]
    comments: Vec<CommentView>,
    #[serde(default)]
    reviews: Vec<CommentView>,
}

#[derive(Debug, Deserialize)]
struct InlineView {
    path: String,
    line: Option<u64>,
    body: String,
    author: Option<AuthorView>,
}

#[cfg(test)]
pub(crate) fn test_pull_request() -> PullRequest {
    PullRequest {
        address: PullRequestAddress::parse("https://github.com/ada/engine/pull/12").unwrap(),
        title: "Add a dry run".into(),
        author: "bob".into(),
        body: "Prints instead of writing.".into(),
        base_branch: "main".into(),
        comments: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_is_named_by_number_or_address() {
        let parse = PullRequestTarget::parse;
        assert_eq!(parse("#12").unwrap(), PullRequestTarget::Number(12));
        let link = "https://github.com/ada/engine/pull/12/files#diff-1";
        let PullRequestTarget::Address(address) = parse(link).unwrap() else {
            panic!("expected an address");
        };
        assert_eq!(address.url(), "https://github.com/ada/engine/pull/12");
        assert_eq!(address.to_string(), "ada/engine#12");
        let error = |text: &str| parse(text).unwrap_err().to_string();
        assert!(error("https://github.com/ada/engine/issues/3").contains("an issue"));
        assert!(error("https://gitlab.com/a/b/-/merge_requests/3").contains("GitLab"));
        assert!(error("main").starts_with("Expected a pull request"));
    }

    #[test]
    fn the_matching_remote_is_found_in_every_notation() {
        let address = test_pull_request().address;
        for remote in [
            "git@github.com:ada/engine.git",
            "git@github-work:Ada/Engine",
            "https://token@github.com/ada/engine/",
            "ssh://git@github.com/ada/engine.git",
        ] {
            assert!(address.is_at(remote), "{remote}");
        }
        for remote in [
            "git@github.com:bob/engine.git",
            "https://x/not-ada/engine",
            "",
        ] {
            assert!(!address.is_at(remote), "{remote}");
        }
    }

    #[test]
    fn the_newest_comments_are_kept_with_their_place() {
        let mut pull_request = test_pull_request();
        let comment = |body: String, place| PullRequestComment {
            author: "eve".into(),
            place,
            body,
        };
        pull_request.comments = vec![
            comment("forgotten".into(), None),
            comment("x".repeat(MAX_COMMENTS_BYTES - 9), None),
            comment("typo".into(), Some(("a.rs".into(), Some(3)))),
            comment("moved".into(), Some(("b.rs".into(), None))),
        ];
        let text = pull_request.discussion();
        assert!(!text.contains("forgotten"));
        assert!(text.ends_with("eve on a.rs:3:\ntypo\n\neve on an older version of b.rs:\nmoved"));
    }

    #[cfg(unix)]
    mod with_gh {
        use super::*;

        /// A `gh` that logs its arguments and input and answers by subcommand.
        fn fake(dir: &std::path::Path, view: &str, api: &str) -> Gh {
            let program = dir.join("gh");
            let script = format!(
                "#!/bin/sh\necho \"$@\" >> args\ncase \"$*\" in\n*POST*) cat > posted; echo '{{\"html_url\":\"https://github.com/r/1\"}}';;\npr*) cat <<'END'\n{view}\nEND\n;;\n*) cat <<'END'\n{api}\nEND\n;;\nesac\n"
            );
            crate::util::git::write_test_script(&program, &script);
            Gh::with_program(dir, &program)
        }

        #[tokio::test]
        async fn a_pull_request_is_read_with_everything_said_about_it() {
            let dir = tempfile::tempdir().unwrap();
            let view = r#"{"title":"Add\n a dry run","url":"https://github.com/ada/engine/pull/12",
                "state":"OPEN","body":"Prints.","author":{"login":"bob"},"baseRefName":"main",
                "comments":[{"author":null,"body":"Nice"}],
                "reviews":[{"author":{"login":"eve"},"body":""},{"author":{"login":"eve"},"body":"Tests?"}]}"#;
            let inline = "{\"path\":\"a.rs\",\"line\":3,\"body\":\"typo\",\"author\":{\"login\":\"eve\"}}\n{\"path\":\"b.rs\",\"line\":null,\"body\":\"old\",\"author\":null}";
            let gh = fake(dir.path(), view, inline);
            let read = PullRequest::read(&gh, &PullRequestTarget::Number(12))
                .await
                .unwrap();
            assert_eq!(read.title, "Add a dry run");
            let said: Vec<_> = read
                .comments
                .iter()
                .map(|comment| (comment.author.as_str(), comment.body.as_str()))
                .collect();
            assert_eq!(
                said,
                [
                    ("unknown", "Nice"),
                    ("eve", "Tests?"),
                    ("eve", "typo"),
                    ("unknown", "old")
                ]
            );
            assert_eq!(read.comments[2].place, Some(("a.rs".into(), Some(3))));

            let gh = fake(dir.path(), &view.replace("OPEN", "MERGED"), "");
            let error = PullRequest::read(&gh, &PullRequestTarget::Number(12)).await;
            assert!(error.unwrap_err().to_string().contains("is merged"));
        }

        #[tokio::test]
        async fn review_skips_posting_after_the_head_changes_or_the_pr_closes() {
            let address = test_pull_request().address;
            for (state, head) in [("OPEN", "new"), ("CLOSED", "old"), ("MERGED", "old")] {
                let dir = tempfile::tempdir().unwrap();
                let view = serde_json::json!({"state": state, "headRefOid": head});
                let gh = fake(dir.path(), &view.to_string(), "");
                let result = post_review(&gh, &address, "old", "One finding", &[]).await;
                assert!(
                    !dir.path().join("posted").exists(),
                    "posted to {state} at {head}"
                );
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("Nothing was posted")
                );
            }
        }

        #[tokio::test]
        async fn a_review_is_posted_as_one_comment_only_review() {
            let dir = tempfile::tempdir().unwrap();
            let gh = fake(dir.path(), r#"{"state":"OPEN","headRefOid":"c0ffee"}"#, "");
            let comment = InlineComment {
                path: "a.rs".into(),
                line: 3,
                body: "Off by one".into(),
            };
            let url = post_review(
                &gh,
                &test_pull_request().address,
                "c0ffee",
                "One finding",
                std::slice::from_ref(&comment),
            )
            .await
            .unwrap();
            assert_eq!(url, "https://github.com/r/1");
            let sent = std::fs::read(dir.path().join("posted")).unwrap();
            let sent: serde_json::Value = serde_json::from_slice(&sent).unwrap();
            assert_eq!(sent["event"], "COMMENT");
            assert_eq!(sent["commit_id"], "c0ffee");
            assert_eq!(sent["comments"][0]["line"], 3);
            let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
            assert!(
                args.contains(
                    "pr view https://github.com/ada/engine/pull/12 --json state,headRefOid"
                ),
                "{args}"
            );
            assert!(args.contains("repos/ada/engine/pulls/12/reviews"), "{args}");
        }
    }
}
