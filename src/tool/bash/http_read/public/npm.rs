//! Public npm registry lookups. A version query never downloads a tarball.
use std::path::Path;

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde_json::{Value, json};

use super::no_config;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Lookup {
    pub url: Url,
    fields: Vec<String>,
    json: bool,
}

pub(super) fn parse(args: &[&str], cwd: &Path) -> Option<Lookup> {
    // Don't disclose scoped/private names to the public registry or guess
    // what a configured project/user registry would have selected.
    if cwd.ancestors().any(|dir| !no_config(&dir.join(".npmrc")))
        || std::env::var_os("HOME").is_some_and(|home| !no_config(&Path::new(&home).join(".npmrc")))
        || [
            "/etc/npmrc",
            "/usr/local/etc/npmrc",
            "/opt/homebrew/etc/npmrc",
        ]
        .iter()
        .any(|file| !no_config(Path::new(file)))
        || std::env::vars_os().any(|(key, _)| {
            matches!(
                key.to_string_lossy().to_ascii_lowercase().as_str(),
                "npm_config_registry"
                    | "npm_config_prefix"
                    | "npm_config_userconfig"
                    | "npm_config_globalconfig"
                    | "npm_config_offline"
                    | "npm_config_tag"
            )
        })
    {
        return None;
    }
    package(args)
}

pub(super) fn package(args: &[&str]) -> Option<Lookup> {
    let (mut spec, mut json) = (None, false);
    let mut fields = Vec::new();
    for &arg in args {
        match arg {
            "--json" if !json => json = true,
            value if spec.is_none() && !value.starts_with('-') => spec = Some(value),
            "name"
            | "version"
            | "description"
            | "license"
            | "homepage"
            | "dependencies"
            | "engines"
            | "peerDependencies"
            | "devDependencies"
            | "optionalDependencies"
            | "deprecated"
            | "repository"
            | "repository.url"
            | "dist.tarball"
            | "dist.integrity"
            | "bin"
            | "versions"
            | "dist-tags"
            | "dist-tags.latest" => fields.push(arg.to_owned()),
            _ => return None,
        }
    }
    let spec = spec?;
    let (name, version) = spec.split_once('@').unwrap_or((spec, "latest"));
    if !(1..=96).contains(&name.len())
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(&c))
        || name.contains("..")
        || (version != "latest" && semver::Version::parse(version).is_err())
    {
        return None;
    }
    // Tags and version lists belong to the whole package. Do not mix
    // package-level data and a release projection into a second request.
    let package_field = |field: &String| {
        matches!(
            field.as_str(),
            "versions" | "dist-tags" | "dist-tags.latest"
        )
    };
    let path = if fields.iter().any(package_field) {
        if spec.contains('@') || !fields.iter().all(package_field) {
            return None;
        }
        name.to_owned()
    } else {
        format!("{name}/{version}")
    };
    Some(Lookup {
        url: Url::parse(&format!("https://registry.npmjs.org/{path}")).ok()?,
        fields,
        json,
    })
}

impl Lookup {
    pub(super) fn render(&self, bytes: &[u8]) -> Result<String> {
        let data: Value = serde_json::from_slice(bytes).context("Invalid npm metadata")?;
        let path = self.url.path().trim_start_matches('/');
        let (name, version) = path
            .split_once('/')
            .map_or((path, None), |(name, version)| (name, Some(version)));
        ensure!(data["name"] == name, "Unexpected npm package");
        match version {
            Some("latest") => ensure!(data["version"].is_string(), "Expected an npm release"),
            Some(version) => ensure!(data["version"] == version, "Unexpected npm version"),
            None => ensure!(
                data["dist-tags"].is_object(),
                "Expected npm package metadata"
            ),
        }
        let result = match self.fields.as_slice() {
            [] => data,
            [field] => {
                let value = select(&data, field)?;
                if !self.json
                    && let Value::String(s) = value
                {
                    return Ok(s);
                }
                value
            }
            fields => {
                let mut selected = json!({});
                for field in fields {
                    selected[field] = select(&data, field)?;
                }
                selected
            }
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }
}

fn select(data: &Value, field: &str) -> Result<Value> {
    if field == "versions" {
        let releases = data["versions"]
            .as_object()
            .context("Expected npm versions")?;
        let mut versions = releases
            .keys()
            .map(|name| semver::Version::parse(name))
            .collect::<Result<Vec<_>, _>>()?;
        versions.sort_unstable();
        return Ok(Value::Array(
            versions
                .into_iter()
                .map(|v| Value::String(v.to_string()))
                .collect(),
        ));
    }
    Ok(field.split('.').fold(data, |obj, key| &obj[key]).clone())
}
