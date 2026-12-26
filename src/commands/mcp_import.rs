//! `/mcp import` — add servers that are set up in Claude Code or Codex.
//!
//! The chat shows the answer as Markdown and `bonsai -p` prints it as it is, so
//! it is written as paragraphs and lists that read well both ways.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::config::edit::{ConfigEditError, append_mcp_entry};
use crate::config::{Config, ConfigLayers, ConfigSource};
use crate::mcp::import::{App, Entry, Found, Scan, Scope, Sources, scan};
use crate::resource::repository;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportRequest {
    choice: Choice,
    from: Option<App>,
    /// Where to write, when not where the server came from.
    to: Option<Scope>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    /// Only show what there is.
    List,
    All,
    Named(Vec<String>),
}

impl ImportRequest {
    /// `None` when the words are not a valid request.
    pub(super) fn parse(words: &[&str]) -> Option<Self> {
        let mut names = Vec::new();
        let mut from = None;
        let mut to = None;
        let mut words = words.iter();
        while let Some(word) = words.next() {
            match *word {
                "--from" => from = Some(App::parse(words.next()?)?),
                "--global" if to.is_none() => to = Some(Scope::Global),
                "--project" if to.is_none() => to = Some(Scope::Project),
                option if option.starts_with('-') => return None,
                name => names.push(name.to_owned()),
            }
        }
        let choice = match names.as_slice() {
            [] => Choice::List,
            [all] if all == "all" => Choice::All,
            _ => Choice::Named(names),
        };
        // Naming a place to write to without naming a server is a slip.
        (choice != Choice::List || to.is_none()).then_some(Self { choice, from, to })
    }
}

pub(super) async fn run(request: &ImportRequest, layers: &ConfigLayers) -> Result<String, String> {
    let sources = Sources::from_env(&layers.project_root, layers.include_project);
    import(request, layers, &sources).await
}

async fn import(
    request: &ImportRequest,
    layers: &ConfigLayers,
    sources: &Sources,
) -> Result<String, String> {
    let mut scan = scan(sources).await;
    scan.servers
        .retain(|found| request.from.is_none_or(|app| app == found.app));
    // The files may have changed since this session started.
    let config = if layers.include_project {
        crate::config::load(&layers.project_root, &layers.bonsai_home)
    } else {
        crate::config::load_without_project_config(&layers.project_root, &layers.bonsai_home)
    };
    let mut lines = match &request.choice {
        Choice::List => list(&scan, &config),
        Choice::All => {
            let mut seen = BTreeSet::new();
            let chosen: Vec<&Found> = scan
                .servers
                .iter()
                .filter(|found| seen.insert(found.name.as_str()))
                .collect();
            if chosen.is_empty() {
                vec![NOTHING.to_owned()]
            } else {
                add(&chosen, request.to, layers, &config).await
            }
        }
        Choice::Named(names) => {
            let mut chosen: Vec<&Found> = Vec::new();
            for name in names {
                let found = scan
                    .servers
                    .iter()
                    .find(|found| found.name == name.to_ascii_lowercase())
                    .ok_or_else(|| {
                        format!("There is no server '{name}' to import. `/mcp import` lists them.")
                    })?;
                if !chosen.iter().any(|other| other.name == found.name) {
                    chosen.push(found);
                }
            }
            add(&chosen, request.to, layers, &config).await
        }
    };
    if !scan.problems.is_empty() {
        lines.push("\nCould not read:\n".to_owned());
        lines.extend(scan.problems.iter().map(|problem| format!("- {problem}")));
    }
    if !sources.project_trusted {
        lines.push("\nThe project's own files were skipped because it is not trusted.".to_owned());
    }
    Ok(lines.join("\n").trim_start().to_owned())
}

const NOTHING: &str = "No MCP servers found in Claude Code or Codex.";

fn list(scan: &Scan, config: &Config) -> Vec<String> {
    if scan.servers.is_empty() {
        return vec![NOTHING.to_owned()];
    }
    let mut lines = Vec::new();
    let mut seen = BTreeSet::new();
    let mut previous = None;
    let mut available = false;
    for found in &scan.servers {
        if previous != Some((found.app, &found.file)) {
            lines.push(format!(
                "\n{}, {}:\n",
                found.app.label(),
                shown(&found.file)
            ));
            previous = Some((found.app, &found.file));
        }
        let first = seen.insert(found.name.as_str());
        let name = if found.name.is_empty() {
            "(no name)"
        } else {
            &found.name
        };
        match &found.entry {
            _ if config.mcp_servers.contains_key(&found.name) => {
                lines.push(format!("- {name} is already in bonsai"));
            }
            Err(reason) => lines.push(format!("- {name} cannot be imported: {reason}")),
            Ok(entry) => {
                available = true;
                let mut line = format!("- {name}: {}", code(&entry.target));
                if !entry.reads.is_empty() {
                    line.push_str(&format!(", reads {}", joined(&entry.reads)));
                }
                if !first {
                    line.push_str(match found.app {
                        App::Claude => " (same name as above; choose it with `--from claude`)",
                        App::Codex => " (same name as above; choose it with `--from codex`)",
                    });
                }
                lines.push(line);
            }
        }
    }
    if available {
        lines.push(
            "\nAdd them with `/mcp import <server>...` or `/mcp import all`. Keys are not copied."
                .to_owned(),
        );
    }
    lines
}

async fn add(
    chosen: &[&Found],
    to: Option<Scope>,
    layers: &ConfigLayers,
    config: &Config,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut added = false;
    for found in chosen {
        let name = &found.name;
        let entry = match &found.entry {
            Ok(_) if config.mcp_servers.contains_key(name) => {
                Err("bonsai already has a server of that name".to_owned())
            }
            Ok(entry) => write(name, entry, to.unwrap_or(found.scope), layers)
                .await
                .map(|path| (entry, path)),
            Err(reason) => Err(reason.clone()),
        };
        match entry {
            Err(reason) => lines.push(format!("- {name} was not added: {reason}.")),
            Ok((entry, path)) => {
                added = true;
                lines.push(format!("- Added {name} to {}.", shown(&path)));
                lines.extend(remarks(entry, &found.file));
            }
        }
    }
    if added {
        lines.push("\nRestart bonsai to connect.".to_owned());
    }
    lines
}

/// What the user still has to do, and what differs.
fn remarks(entry: &Entry, source: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    if !entry.withheld.is_empty() {
        lines.push(format!(
            "  - Set {} in your environment. The values in {} were not copied.",
            joined(&entry.withheld),
            shown(source)
        ));
    }
    let unset: BTreeSet<String> = entry
        .reads
        .difference(&entry.withheld)
        .filter(|name| std::env::var_os(name).is_none())
        .cloned()
        .collect();
    if !unset.is_empty() {
        lines.push(format!("  - Not set right now: {}.", joined(&unset)));
    }
    lines.extend(entry.notes.iter().map(|note| format!("  - Note: {note}.")));
    lines
}

async fn write(
    name: &str,
    entry: &Entry,
    scope: Scope,
    layers: &ConfigLayers,
) -> Result<PathBuf, String> {
    let path = match scope {
        Scope::Global => layers.global_path.clone(),
        Scope::Project if !layers.include_project => {
            return Err("this project is not trusted".to_owned());
        }
        Scope::Project if layers.project_path_source != ConfigSource::Project => {
            return Err(
                "BONSAI_CONFIG replaces the project's settings file; use --global".to_owned(),
            );
        }
        Scope::Project => layers.project_path.clone(),
    };
    if path.as_os_str().is_empty() {
        return Err("bonsai has no settings file in this session".to_owned());
    }
    let (file, name, fields) = (path.clone(), name.to_owned(), entry.fields.clone());
    let written = tokio::task::spawn_blocking(move || {
        repository::update_text(&file, |existing| {
            Ok(match append_mcp_entry(existing, &name, &fields) {
                Ok(text) => (Some(text), Ok(())),
                Err(error) => (None, Err(error)),
            })
        })
    })
    .await
    .map_err(|error| error.to_string())?;
    match written {
        Ok(Ok(())) => Ok(path),
        Ok(Err(error)) => Err(reason(&error)),
        Err(error) => Err(format!("{} could not be written: {error}", shown(&path))),
    }
}

/// The error as the end of a sentence.
fn reason(error: &ConfigEditError) -> String {
    error.to_string().trim_end_matches('.').to_owned()
}

fn joined(names: &BTreeSet<String>) -> String {
    let names: Vec<String> = names.iter().map(|name| code(name)).collect();
    names.join(", ")
}

/// A path as people write it, with `~` for the home directory.
fn shown(path: &Path) -> String {
    let text = std::env::var_os("HOME")
        .and_then(|home| path.strip_prefix(home).ok())
        .map_or_else(
            || path.display().to_string(),
            |rest| format!("~/{}", rest.display()),
        );
    code(&text)
}

/// Text of another program's file, shown as it is.
fn code(text: &str) -> String {
    format!("`{}`", text.replace('`', "'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Setup {
        temp: tempfile::TempDir,
        layers: ConfigLayers,
        sources: Sources,
    }

    fn setup(trusted: bool) -> Setup {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().join("project");
        let home = temp.path().join("bonsai");
        std::fs::create_dir_all(root.join(".bonsai")).expect("project");
        std::fs::create_dir_all(&home).expect("home");
        let write = |path: PathBuf, text: &str| std::fs::write(path, text).expect("write");
        write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"Shared":{"command":"shared","env":{"SHARED_TOKEN":"hunter2"}},"taken":{"command":"new"}}}"#,
        );
        write(
            temp.path().join("codex.toml"),
            "[mcp_servers.shared]\nurl = \"https://x.example/mcp\"\nbearer_token_env_var = \"BONSAI_TEST_UNSET_TOKEN\"\n[mcp_servers.old]\ncommand = \"run\"\nargs = [\"--token\", \"hunter2\"]\n",
        );
        write(
            home.join("config.toml"),
            "# mine\n[mcp.servers.taken]\ntransport = \"stdio\"\ncommand = \"old\"\n",
        );
        Setup {
            layers: ConfigLayers {
                include_project: trusted,
                project_path: root.join(".bonsai").join("config.toml"),
                global_path: home.join("config.toml"),
                project_root: root.clone(),
                bonsai_home: home,
                project_path_source: ConfigSource::Project,
            },
            sources: Sources {
                claude: None,
                codex: Some(temp.path().join("codex.toml")),
                project_root: root,
                project_trusted: trusted,
            },
            temp,
        }
    }

    async fn say(setup: &Setup, words: &[&str]) -> Result<String, String> {
        let request = ImportRequest::parse(words).expect("request");
        import(&request, &setup.layers, &setup.sources).await
    }

    fn file(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn requests_are_parsed_strictly() {
        assert_eq!(
            ImportRequest::parse(&["a", "--from", "codex", "--global"]),
            Some(ImportRequest {
                choice: Choice::Named(vec!["a".to_owned()]),
                from: Some(App::Codex),
                to: Some(Scope::Global),
            })
        );
        for wrong in [
            &["--project"][..],
            &["a", "--from"],
            &["a", "--from", "zed"],
            &["a", "--global", "--project"],
            &["a", "--force"],
        ] {
            assert_eq!(ImportRequest::parse(wrong), None, "{wrong:?}");
        }
    }

    #[tokio::test]
    async fn listing_changes_nothing_and_shows_no_secret() {
        let setup = setup(true);
        let before = file(&setup.layers.global_path);
        let text = say(&setup, &[]).await.expect("list");
        for part in [
            "- shared: `shared`, reads `SHARED_TOKEN`",
            "- taken is already in bonsai",
            "choose it with `--from codex`",
            "- old cannot be imported",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("hunter2"), "{text}");
        assert_eq!(file(&setup.layers.global_path), before);
        assert!(!setup.layers.project_path.exists());
    }

    #[tokio::test]
    async fn chosen_servers_load_afterwards_and_nothing_is_overwritten() {
        let setup = setup(true);
        let source = setup.temp.path().join("project/.mcp.json");
        let before = file(&source);
        let text = say(&setup, &["all"]).await.expect("import");
        for part in [
            "Added shared",
            "Set `SHARED_TOKEN` in your environment",
            "taken was not added",
            "old was not added",
            "Restart bonsai",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let global = file(&setup.layers.global_path);
        assert!(global.starts_with("# mine") && global.contains("\"old\""));
        assert!(!global.contains("shared"));
        let project = file(&setup.layers.project_path);
        assert!(!project.contains("hunter2"), "{project}");
        assert_eq!(file(&source), before);

        let text = say(&setup, &["shared", "--from", "codex"])
            .await
            .expect("import");
        assert!(text.contains("already has a server of that name"), "{text}");
        assert_eq!(file(&setup.layers.project_path), project);
    }

    #[tokio::test]
    async fn an_untrusted_project_is_neither_read_nor_written() {
        let setup = setup(false);
        let text = say(&setup, &["shared", "--project"]).await.expect("import");
        assert!(text.contains("not trusted"), "{text}");
        assert!(!setup.layers.project_path.exists());
        let text = say(&setup, &["shared"]).await.expect("import");
        assert!(
            text.contains("Not set right now: `BONSAI_TEST_UNSET_TOKEN`"),
            "{text}"
        );
        assert!(file(&setup.layers.global_path).contains("https://x.example/mcp"));
        assert!(say(&setup, &["missing"]).await.is_err());
    }
}
