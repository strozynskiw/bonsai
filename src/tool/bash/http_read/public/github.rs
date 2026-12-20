//! Public GitHub views use one REST request and a closed list of projections.
//! Never invoke the CLI, resolve a local branch, or access the viewer account.
use std::path::Path;

use anyhow::{Result, ensure};
use reqwest::Url;
use serde_json::{Value, json};

use super::git;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resource {
    Pull,
    Issue,
    Repository,
    Release,
}

impl Resource {
    fn defaults(self) -> &'static [&'static str] {
        match self {
            Self::Issue | Self::Pull => &["number", "title", "state", "url", "body"],
            Self::Repository => &["nameWithOwner", "description", "url", "defaultBranchRef"],
            Self::Release => &["tagName", "name", "publishedAt", "url", "body"],
        }
    }

    fn accepts(self, field: &str) -> bool {
        self.defaults().contains(&field)
            || field == "createdAt"
            || match self {
                Self::Pull | Self::Issue
                    if matches!(
                        field,
                        "author" | "closed" | "closedAt" | "labels" | "updatedAt" | "assignees"
                    ) =>
                {
                    true
                }
                Self::Pull => matches!(
                    field,
                    "isDraft"
                        | "baseRefName"
                        | "headRefName"
                        | "mergedAt"
                        | "additions"
                        | "deletions"
                        | "changedFiles"
                        | "mergeable"
                        | "headRefOid"
                        | "baseRefOid"
                ),
                Self::Issue => field == "stateReason",
                Self::Repository => matches!(
                    field,
                    "name"
                        | "isArchived"
                        | "isFork"
                        | "isPrivate"
                        | "visibility"
                        | "stargazerCount"
                        | "forkCount"
                        | "homepageUrl"
                        | "pushedAt"
                        | "updatedAt"
                ),
                Self::Release => matches!(
                    field,
                    "apiUrl"
                        | "isDraft"
                        | "isPrerelease"
                        | "targetCommitish"
                        | "tarballUrl"
                        | "zipballUrl"
                        | "author"
                ),
            }
    }

    fn endpoint(self, target: Option<&str>, repo: &mut Option<String>) -> Option<String> {
        match self {
            Self::Repository => {
                if let Some(name) = target {
                    *repo = Some(
                        git::repository(name.strip_prefix("https://github.com/").unwrap_or(name))?
                            .to_owned(),
                    );
                }
                Some(String::new())
            }
            Self::Release => match target {
                None => Some("/releases/latest".into()),
                Some(tag) if git::literal_ref(tag) && !tag.contains('/') => {
                    Some(format!("/releases/tags/{tag}"))
                }
                _ => None,
            },
            Self::Pull | Self::Issue => {
                let (link, api) = if self == Self::Pull {
                    ("/pull/", "pulls")
                } else {
                    ("/issues/", "issues")
                };
                let mut number = target?;
                if let Some(path) = number.strip_prefix("https://github.com/") {
                    let (name, id) = path.split_once(link)?;
                    if repo.is_some() {
                        return None;
                    }
                    *repo = Some(git::repository(name)?.to_owned());
                    number = id;
                }
                if !number.bytes().all(|c| c.is_ascii_digit()) || number.starts_with('0') {
                    return None;
                }
                Some(format!("/{api}/{}", number.parse::<u32>().ok()?))
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct View {
    pub url: Url,
    kind: Resource,
    fields: Vec<String>,
}

impl View {
    pub(super) async fn parse(command: &str, mut args: &[&str], cwd: &Path) -> Option<Self> {
        let kind = match command {
            "pr" => Resource::Pull,
            "issue" => Resource::Issue,
            "repo" => Resource::Repository,
            "release" => Resource::Release,
            _ => return None,
        };
        if std::env::var_os("GH_HOST").is_some_and(|host| host != "github.com")
            || std::env::var_os("GH_REPO").is_some()
        {
            return None;
        }
        let (mut repo, mut target, mut fields) = (None, None, None);
        while let [word, rest @ ..] = args {
            args = rest;
            match *word {
                "--repo" | "-R" if kind != Resource::Repository && repo.is_none() => {
                    let [name, rest @ ..] = args else { return None };
                    repo = Some(git::repository(name)?.to_owned());
                    args = rest;
                }
                "--json" if fields.is_none() => {
                    let [names, rest @ ..] = args else {
                        return None;
                    };
                    if !names.split(',').all(|field| kind.accepts(field)) {
                        return None;
                    }
                    fields = Some(names.split(',').map(str::to_owned).collect());
                    args = rest;
                }
                value if !value.starts_with('-') && target.is_none() => target = Some(value),
                _ => return None,
            }
        }
        let endpoint = kind.endpoint(target, &mut repo)?;
        let repo = match repo {
            Some(name) => name,
            None => {
                let origin = git::origin(cwd).await?;
                if origin.domain()? != "github.com" {
                    return None;
                }
                let path = origin.path().strip_prefix('/')?;
                path.strip_suffix(".git").unwrap_or(path).to_owned()
            }
        };
        Some(Self {
            url: Url::parse(&format!("https://api.github.com/repos/{repo}{endpoint}")).ok()?,
            kind,
            fields: fields.unwrap_or_else(|| {
                kind.defaults()
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect()
            }),
        })
    }

    pub(super) fn render(&self, bytes: &[u8]) -> Result<String> {
        let data: Value = serde_json::from_slice(bytes)?;
        let valid = match self.kind {
            Resource::Issue | Resource::Pull => {
                data["number"]
                    .as_u64()
                    .is_some_and(|id| self.url.path().ends_with(&format!("/{id}")))
                    && data["title"].is_string()
                    && (self.kind != Resource::Issue || data.get("pull_request").is_none())
            }
            Resource::Repository => data["full_name"].is_string() && data["private"] == false,
            Resource::Release => data["tag_name"].is_string() && data["draft"] == false,
        };
        ensure!(valid, "Unexpected GitHub resource");
        let mut selected = json!({});
        for field in &self.fields {
            selected[field] = match field.as_str() {
                "url" => data["html_url"].clone(),
                "apiUrl" => data["url"].clone(),
                "state" if self.kind == Resource::Pull && data["merged"] == true => json!("MERGED"),
                "state" | "stateReason" | "visibility" => {
                    let name = if field == "stateReason" {
                        "state_reason"
                    } else {
                        field
                    };
                    json!(data[name].as_str().map(str::to_ascii_uppercase))
                }
                "closed" => json!(data["state"] == "closed" || data["merged"] == true),
                "author" => {
                    let name = if self.kind == Resource::Release {
                        "author"
                    } else {
                        "user"
                    };
                    json!({"login":data[name]["login"]})
                }
                "labels" | "assignees" => {
                    let key = if field == "labels" { "name" } else { "login" };
                    Value::Array(
                        data[field]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|item| json!({ (key):item[key] }))
                            .collect(),
                    )
                }
                "isDraft" => data["draft"].clone(),
                "baseRefName" => data["base"]["ref"].clone(),
                "headRefName" => data["head"]["ref"].clone(),
                "headRefOid" => data["head"]["sha"].clone(),
                "baseRefOid" => data["base"]["sha"].clone(),
                "createdAt" => data["created_at"].clone(),
                "updatedAt" => data["updated_at"].clone(),
                "closedAt" => data["closed_at"].clone(),
                "mergedAt" => data["merged_at"].clone(),
                "changedFiles" => data["changed_files"].clone(),
                "mergeable" => json!(match data["mergeable"].as_bool() {
                    Some(true) => "MERGEABLE",
                    Some(false) => "CONFLICTING",
                    None => "UNKNOWN",
                }),
                "nameWithOwner" => data["full_name"].clone(),
                "defaultBranchRef" => json!({"name":data["default_branch"]}),
                "forkCount" => data["forks_count"].clone(),
                "stargazerCount" => data["stargazers_count"].clone(),
                "isPrivate" => data["private"].clone(),
                "isArchived" => data["archived"].clone(),
                "isFork" => data["fork"].clone(),
                "homepageUrl" => data["homepage"].clone(),
                "pushedAt" => data["pushed_at"].clone(),
                "isPrerelease" => data["prerelease"].clone(),
                "tagName" => data["tag_name"].clone(),
                "publishedAt" => data["published_at"].clone(),
                "targetCommitish" => data["target_commitish"].clone(),
                "tarballUrl" => data["tarball_url"].clone(),
                "zipballUrl" => data["zipball_url"].clone(),
                other => data[other].clone(),
            };
        }
        Ok(serde_json::to_string_pretty(&selected)?)
    }
}
