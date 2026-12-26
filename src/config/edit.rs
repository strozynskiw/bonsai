//! Adding an entry to a `config.toml` the operator also edits by hand.
//!
//! A new server is appended as its own table and the result is parsed again,
//! so comments, order and formatting of everything already there survive.

use axum::http::StatusCode;

use super::schema::McpServerConfig;
use super::validate;

/// A server to add. Secret values are referenced by environment variable name
/// and never written to the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewMcpServer {
    pub(crate) name: String,
    pub(crate) transport: NewMcpTransport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NewMcpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        /// Environment variables passed through to the program.
        env: Vec<String>,
    },
    Http {
        url: String,
        /// Environment variable holding a bearer token.
        token_env: Option<String>,
    },
}

/// Why a server was not added. The file is unchanged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ConfigEditError {
    #[error("{0}")]
    Invalid(String),
    #[error("A server called {0} is already in this file.")]
    Exists(String),
    #[error("The settings file cannot be edited safely: {0}")]
    NotEditable(String),
}

impl ConfigEditError {
    /// The API status and code for this refusal.
    pub(crate) const fn wire(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_server"),
            Self::Exists(_) => (StatusCode::CONFLICT, "library_name_taken"),
            Self::NotEditable(_) => (StatusCode::CONFLICT, "config_not_editable"),
        }
    }
}

/// `existing` with `server` appended.
///
/// # Errors
///
/// Fails when the entry is unusable, its name is taken, or the file is not
/// plain enough to extend without touching what it already says.
pub(crate) fn append_mcp_server(
    existing: &str,
    server: &NewMcpServer,
) -> Result<String, ConfigEditError> {
    append_mcp_entry(existing, &server.name, &fields(&server.transport)?)
}

/// `existing` with a server whose table body is `fields` appended.
///
/// # Errors
///
/// As [`append_mcp_server`].
pub(crate) fn append_mcp_entry(
    existing: &str,
    name: &str,
    fields: &str,
) -> Result<String, ConfigEditError> {
    validate::validate_extension_name(name).map_err(ConfigEditError::Invalid)?;
    let before: toml::Table = existing
        .parse()
        .map_err(|_| ConfigEditError::NotEditable("it is not valid TOML".to_owned()))?;
    if servers(&before).is_some_and(|servers| servers.contains_key(name)) {
        return Err(ConfigEditError::Exists(name.to_owned()));
    }
    let mut text = existing.to_owned();
    if !text.is_empty() {
        text.push_str(if text.ends_with('\n') { "\n" } else { "\n\n" });
    }
    text.push_str(&format!("[mcp.servers.{name}]\n{fields}"));
    let mut after: toml::Table = text.parse().map_err(|_| {
        ConfigEditError::NotEditable("its MCP servers are written on one line".to_owned())
    })?;
    let added = remove_server(&mut after, name)
        .and_then(|value| value.try_into::<McpServerConfig>().ok())
        .ok_or_else(|| ConfigEditError::NotEditable("the new entry did not load".to_owned()))?;
    validate::validate_mcp_server(&added).map_err(ConfigEditError::Invalid)?;
    let mut before = before;
    remove_server(&mut before, name);
    if before != after {
        return Err(ConfigEditError::NotEditable(
            "adding the entry would change others".to_owned(),
        ));
    }
    Ok(text)
}

/// `existing` without the server called `name`. Its table and the tables
/// inside it go; comments and everything else stay.
///
/// # Errors
///
/// Fails when the entry is written in a way that cannot be cut out without
/// touching something else.
pub(crate) fn delete_mcp_server(existing: &str, name: &str) -> Result<String, ConfigEditError> {
    let not_editable = |why: &str| ConfigEditError::NotEditable(why.to_owned());
    let mut expected: toml::Table = existing
        .parse()
        .map_err(|_| not_editable("it is not valid TOML"))?;
    remove_server(&mut expected, name).ok_or_else(|| not_editable("the server is not in it"))?;
    let path = ["mcp", "servers", name];
    let mut text = String::with_capacity(existing.len());
    // Comments and blank lines right above the next table belong to it.
    let mut pending = String::new();
    let mut cutting = false;
    for line in existing.split_inclusive('\n') {
        if let Some(header) = table_header(line) {
            cutting = header.len() >= path.len() && header.iter().zip(path).all(|(a, b)| a == b);
            if !cutting {
                text.push_str(&pending);
            }
            pending.clear();
        }
        if !cutting {
            text.push_str(line);
        } else if line.trim().is_empty() || line.trim_start().starts_with('#') {
            pending.push_str(line);
        } else {
            pending.clear();
        }
    }
    if pending.contains('#') {
        text.push_str(&pending);
    }
    let left: toml::Table = text
        .parse()
        .map_err(|_| not_editable("the entry is not written as its own table"))?;
    if left != expected {
        return Err(not_editable("the entry is not written as its own table"));
    }
    Ok(text)
}

/// The keys of a `[a.b."c"]` line.
fn table_header(line: &str) -> Option<Vec<String>> {
    if !line.trim_start().starts_with('[') {
        return None;
    }
    let mut table: toml::Table = line.parse().ok()?;
    let mut keys = Vec::new();
    while let Some((key, value)) = std::mem::take(&mut table).into_iter().next() {
        keys.push(key);
        match value {
            toml::Value::Table(inner) => table = inner,
            _ => break,
        }
    }
    Some(keys)
}

fn servers(config: &toml::Table) -> Option<&toml::Table> {
    config.get("mcp")?.as_table()?.get("servers")?.as_table()
}

/// Take one server out, along with tables left empty by it.
fn remove_server(config: &mut toml::Table, name: &str) -> Option<toml::Value> {
    let mcp = config.get_mut("mcp")?.as_table_mut()?;
    let servers = mcp.get_mut("servers")?.as_table_mut()?;
    let removed = servers.remove(name);
    if servers.is_empty() {
        mcp.remove("servers");
    }
    if mcp.is_empty() {
        config.remove("mcp");
    }
    removed
}

fn fields(transport: &NewMcpTransport) -> Result<String, ConfigEditError> {
    let invalid = |message: &str| ConfigEditError::Invalid(message.to_owned());
    match transport {
        NewMcpTransport::Stdio { command, args, env } => {
            if command.trim().is_empty() || command.contains(char::is_control) {
                return Err(invalid("Enter the command that starts the server."));
            }
            if args.iter().any(|arg| arg.contains(char::is_control)) {
                return Err(invalid("The command must be a single line."));
            }
            let mut text = format!(
                "transport = \"stdio\"\ncommand = {}\nargs = [{}]\n",
                quoted(command.trim()),
                args.iter()
                    .map(|arg| quoted(arg))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if !env.is_empty() {
                let entries = env
                    .iter()
                    .map(|name| Ok(format!("{} = \"${{{0}}}\"", variable(name)?)))
                    .collect::<Result<Vec<_>, ConfigEditError>>()?;
                text.push_str(&format!("env = {{ {} }}\n", entries.join(", ")));
            }
            Ok(text)
        }
        NewMcpTransport::Http { url, token_env } => {
            let parsed = reqwest::Url::parse(url.trim())
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                .ok_or_else(|| invalid("Enter an address that starts with https://."))?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(invalid(
                    "Leave the password out of the address and name a token variable instead.",
                ));
            }
            let mut text = format!("transport = \"http\"\nurl = {}\n", quoted(url.trim()));
            if let Some(name) = token_env {
                text.push_str(&format!(
                    "headers = {{ Authorization = \"Bearer ${{{}}}\" }}\n",
                    variable(name)?
                ));
            }
            Ok(text)
        }
    }
}

fn quoted(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

/// `name` when it can be an environment variable.
pub(crate) fn variable(name: &str) -> Result<&str, ConfigEditError> {
    let name = name.trim();
    let mut chars = name.chars();
    let valid = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(name)
    } else {
        Err(ConfigEditError::Invalid(format!(
            "{name:?} is not an environment variable name. Enter the name, not the value."
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stdio(name: &str) -> NewMcpServer {
        NewMcpServer {
            name: name.to_owned(),
            transport: NewMcpTransport::Stdio {
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "say \"hi\"".to_owned()],
                env: vec!["GITHUB_TOKEN".to_owned()],
            },
        }
    }

    #[test]
    fn a_new_server_leaves_the_rest_of_the_file_alone() {
        let existing = "# my settings\n[sandbox]\ndeny_network = true # strict\n\n[mcp.servers.docs]\ntransport = \"http\"\nurl = \"https://docs.example\"\n";
        let text = append_mcp_server(existing, &stdio("github")).expect("append");
        assert!(text.starts_with(existing));
        let table: toml::Table = text.parse().expect("toml");
        let github = &servers(&table).expect("servers")["github"];
        assert_eq!(github["command"].as_str(), Some("npx"));
        assert_eq!(github["args"][1].as_str(), Some("say \"hi\""));
        assert_eq!(
            github["env"]["GITHUB_TOKEN"].as_str(),
            Some("${GITHUB_TOKEN}")
        );
        assert!(append_mcp_server("", &stdio("github")).is_ok());
    }

    #[test]
    fn a_removed_server_takes_only_its_own_tables() {
        let docs = "[mcp.servers.docs]\ntransport = \"http\"\nurl = \"https://docs.example\"\n";
        let local = "[mcp.servers.\"local\"] # mine\ntransport = \"stdio\"\ncommand = \"run\"\n# why\nargs = []\n\n[mcp.servers.local.env]\nA = \"${A}\"\n";
        let after = "\n# strict on purpose\n[sandbox]\ndeny_network = true\n";
        let text = format!("# top\n{docs}\n{local}{after}");
        assert_eq!(
            delete_mcp_server(&text, "local"),
            Ok(format!("# top\n{docs}\n{after}"))
        );
        // Added here, then removed: the operator's own lines are back.
        let own = "# my settings\n[sandbox]\ndeny_network = true\n";
        let added = append_mcp_server(own, &stdio("github")).expect("append");
        let removed = delete_mcp_server(&added, "github").expect("remove");
        assert_eq!(removed.trim_end(), own.trim_end());
        for (text, name) in [
            (docs, "other"),
            (
                "mcp = { servers = { docs = { command = \"x\" } } }\n",
                "docs",
            ),
            ("[mcp]\nservers.docs.command = \"x\"\n", "docs"),
            ("broken [", "docs"),
        ] {
            assert!(
                matches!(
                    delete_mcp_server(text, name),
                    Err(ConfigEditError::NotEditable(_))
                ),
                "{text}"
            );
        }
        // Text that only looks like the next table is caught by parsing again.
        let tricky = format!("{docs}note = '''\n[sandbox]\n'''\n");
        assert!(delete_mcp_server(&tricky, "docs").is_err());
    }

    #[test]
    fn a_file_that_cannot_be_extended_is_refused() {
        let server = stdio("github");
        assert!(matches!(
            append_mcp_server("not toml [", &server),
            Err(ConfigEditError::NotEditable(_))
        ));
        assert!(matches!(
            append_mcp_server("mcp = { servers = {} }\n", &server),
            Err(ConfigEditError::NotEditable(_))
        ));
        let text = append_mcp_server("", &server).expect("append");
        assert_eq!(
            append_mcp_server(&text, &server),
            Err(ConfigEditError::Exists("github".to_owned()))
        );
    }

    #[test]
    fn unusable_entries_are_refused() {
        let http = |url: &str, token: Option<&str>| {
            append_mcp_server(
                "",
                &NewMcpServer {
                    name: "docs".to_owned(),
                    transport: NewMcpTransport::Http {
                        url: url.to_owned(),
                        token_env: token.map(str::to_owned),
                    },
                },
            )
        };
        assert!(http("https://docs.example/mcp", Some("DOCS_TOKEN")).is_ok());
        for (url, token) in [
            ("docs.example", None),
            ("file:///etc/passwd", None),
            ("https://me:secret@docs.example", None),
            ("https://docs.example", Some("sk-live-123")),
        ] {
            assert!(
                matches!(http(url, token), Err(ConfigEditError::Invalid(_))),
                "{url}"
            );
        }
        assert!(matches!(
            append_mcp_server("", &stdio("Bad.Name")),
            Err(ConfigEditError::Invalid(_))
        ));
    }
}
