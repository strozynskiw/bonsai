//! MCP servers already set up in Claude Code and Codex.
//!
//! Reads their files, never writes them, and turns each server into an entry
//! for bonsai's `config.toml`. A value written directly in the source stays
//! there unless it is plainly harmless: the entry then names an environment
//! variable instead. A key inside a command or an address has no such place to
//! go, so those servers are listed with the reason and cannot be imported.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::edit::variable;

/// Claude Code keeps its history in the same file as its servers.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// A run of letters and digits this long is taken for a key.
const KEY_RUN: usize = 16;
const MAX_TIMEOUT_SECS: f64 = 86_400.0;

/// The program a server was set up in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum App {
    Claude,
    Codex,
}

impl App {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// Which of bonsai's settings files a server belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Global,
    Project,
}

/// Where the other programs keep their settings.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sources {
    /// Claude Code's user file.
    pub(crate) claude: Option<PathBuf>,
    /// Codex's user file.
    pub(crate) codex: Option<PathBuf>,
    pub(crate) project_root: PathBuf,
    /// Whether files inside the project may be read.
    pub(crate) project_trusted: bool,
}

impl Sources {
    pub(crate) fn from_env(project_root: &Path, project_trusted: bool) -> Self {
        let dir = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| !path.as_os_str().is_empty())
        };
        let home = dir("HOME");
        Self {
            claude: dir("CLAUDE_CONFIG_DIR")
                .or_else(|| home.clone())
                .map(|dir| dir.join(".claude.json")),
            codex: dir("CODEX_HOME")
                .or_else(|| home.map(|home| home.join(".codex")))
                .map(|dir| dir.join("config.toml")),
            project_root: project_root.to_path_buf(),
            project_trusted,
        }
    }
}

/// One server found in another program's settings.
#[derive(Debug)]
pub(crate) struct Found {
    /// The name it gets in bonsai.
    pub(crate) name: String,
    pub(crate) app: App,
    pub(crate) file: PathBuf,
    pub(crate) scope: Scope,
    /// The entry, or why there is none.
    pub(crate) entry: Result<Entry, String>,
}

/// A server translated into bonsai's format.
#[derive(Debug, Default)]
pub(crate) struct Entry {
    /// The lines below `[mcp.servers.<name>]`.
    pub(crate) fields: String,
    /// The command or address, safe to show.
    pub(crate) target: String,
    /// Environment variables the entry reads.
    pub(crate) reads: BTreeSet<String>,
    /// Those that stand in for a value left in the source file.
    pub(crate) withheld: BTreeSet<String>,
    /// What works differently in bonsai.
    pub(crate) notes: Vec<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Scan {
    pub(crate) servers: Vec<Found>,
    /// Files that exist but could not be used, and why.
    pub(crate) problems: Vec<String>,
}

/// Look through every source, the project's own files first.
pub(crate) async fn scan(sources: &Sources) -> Scan {
    let mut scan = Scan::default();
    let root = &sources.project_root;
    if sources.project_trusted {
        let path = root.join(".mcp.json");
        if let Some(file) = read(&path, Format::Json, &mut scan.problems).await {
            scan.add(App::Claude, &path, Scope::Project, file.get("mcpServers"));
        }
        let path = root.join(".codex").join("config.toml");
        // In the home directory this is the user's own file, read below.
        if sources.codex.as_ref() != Some(&path)
            && let Some(file) = read(&path, Format::Toml, &mut scan.problems).await
        {
            scan.add(App::Codex, &path, Scope::Project, file.get("mcp_servers"));
        }
    }
    if let Some(path) = &sources.claude
        && let Some(file) = read(path, Format::Json, &mut scan.problems).await
    {
        // Added for this project only, but private to the user.
        let own = file
            .get("projects")
            .and_then(|projects| projects.get(root.to_string_lossy().as_ref()))
            .and_then(|project| project.get("mcpServers"));
        scan.add(App::Claude, path, Scope::Global, own);
        scan.add(App::Claude, path, Scope::Global, file.get("mcpServers"));
    }
    if let Some(path) = &sources.codex
        && let Some(file) = read(path, Format::Toml, &mut scan.problems).await
    {
        scan.add(App::Codex, path, Scope::Global, file.get("mcp_servers"));
    }
    scan
}

impl Scan {
    fn add(&mut self, app: App, file: &Path, scope: Scope, servers: Option<&Value>) {
        let Some(servers) = servers.and_then(Value::as_object) else {
            return;
        };
        for (original, server) in servers {
            let name = bonsai_name(original);
            let entry = if name.is_empty() {
                Err("its name has no letters or digits".to_owned())
            } else {
                translate(app, &name, server)
            };
            self.servers.push(Found {
                name,
                app,
                file: file.to_path_buf(),
                scope,
                entry,
            });
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Format {
    Json,
    Toml,
}

/// The parsed file, or `None` when it is missing or unusable. Parser messages
/// can quote the file, which may hold keys, so they are not passed on.
async fn read(path: &Path, format: Format, problems: &mut Vec<String>) -> Option<Value> {
    let metadata = match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            problems.push(format!("{}: {error}", path.display()));
            return None;
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        problems.push(format!("{}: not a usable settings file", path.display()));
        return None;
    }
    let text = match tokio::fs::read_to_string(path).await {
        Ok(text) => text,
        Err(error) => {
            problems.push(format!("{}: {error}", path.display()));
            return None;
        }
    };
    let (parsed, kind) = match format {
        Format::Json => (serde_json::from_str(&text).ok(), "JSON"),
        Format::Toml => (
            text.parse::<toml::Table>()
                .ok()
                .and_then(|table| serde_json::to_value(table).ok()),
            "TOML",
        ),
    };
    if parsed.is_none() {
        problems.push(format!("{}: not valid {kind}", path.display()));
    }
    parsed
}

/// `original` in the form bonsai accepts: "My Server" becomes "my-server".
fn bonsai_name(original: &str) -> String {
    let mut name = String::with_capacity(original.len());
    for c in original.chars() {
        if c.is_ascii_alphanumeric() || (c == '_' && !name.is_empty()) {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    name.truncate(name.trim_end_matches('-').len());
    name
}

fn translate(app: App, name: &str, server: &Value) -> Result<Entry, String> {
    let mut entry = Entry::default();
    let kind = server.get("type").and_then(Value::as_str);
    if let Some(command) = text(server, "command") {
        entry.stdio(app, name, command, server)?;
    } else if let Some(url) = text(server, "url") {
        if matches!(kind, Some("sse" | "ws")) {
            return Err(
                "it uses an older connection type; bonsai needs Streamable HTTP or a command"
                    .to_owned(),
            );
        }
        entry.http(app, name, url, server)?;
    } else {
        return Err("it has neither a command nor an address".to_owned());
    }
    entry.shared(app, server);
    if has_control(&entry.target) {
        return Err("its command or address has characters that cannot be shown".to_owned());
    }
    if crate::redact::first_secret(&entry.fields).is_some() {
        return Err(KEY_INSIDE.to_owned());
    }
    Ok(entry)
}

const KEY_INSIDE: &str = "it seems to have a key in its command or address, so add it by hand and keep the key in an environment variable";

impl Entry {
    fn field(&mut self, key: &str, value: impl Into<toml::Value>) {
        self.fields.push_str(&format!("{key} = {}\n", value.into()));
    }

    fn stdio(&mut self, app: App, name: &str, command: &str, server: &Value) -> Result<(), String> {
        let args = strings(server, "args");
        let words = || std::iter::once(command).chain(args.iter().map(String::as_str));
        // Codex passes `${VAR}` on as it is, and so does bonsai.
        if app == App::Claude && words().any(|word| word.contains("${")) {
            return Err(
                "its command uses `${VAR}`, which bonsai only fills in for env and headers"
                    .to_owned(),
            );
        }
        if has_key(&args) || looks_like_key(command) {
            return Err(KEY_INSIDE.to_owned());
        }
        self.target = words().collect::<Vec<_>>().join(" ");
        self.field("transport", "stdio");
        self.field("command", command);
        self.field("args", args);
        let mut env = toml::Table::new();
        for (key, value) in pairs(server, "env") {
            let value = self.value(key, value, &variable_name(name, key));
            env.insert(key.to_owned(), value.into());
        }
        // Codex: variables passed on from the user's environment.
        for passed in list(server, "env_vars") {
            if let Some(key) = passed.as_str().or_else(|| text(passed, "name")) {
                self.reference(&mut env, key, key, "");
            }
        }
        if !env.is_empty() {
            self.field("env", env);
        }
        if let Some(cwd) = text(server, "cwd") {
            self.field("cwd", cwd);
        }
        Ok(())
    }

    fn http(&mut self, app: App, name: &str, url: &str, server: &Value) -> Result<(), String> {
        if app == App::Claude && url.contains("${") {
            return Err(
                "its address uses `${VAR}`, which bonsai only fills in for env and headers"
                    .to_owned(),
            );
        }
        if text(server, "headersHelper").is_some() || text(server, "http_headers_helper").is_some()
        {
            return Err("it gets its headers from a command, which bonsai cannot do".to_owned());
        }
        if !address_is_plain(url) {
            return Err(KEY_INSIDE.to_owned());
        }
        url.clone_into(&mut self.target);
        self.field("transport", "http");
        self.field("url", url);
        let mut headers = toml::Table::new();
        for table in ["headers", "http_headers"] {
            for (key, value) in pairs(server, table) {
                let fallback = if key.eq_ignore_ascii_case("authorization") {
                    variable_name(name, "token")
                } else {
                    variable_name(name, key)
                };
                let value = self.value(key, value, &fallback);
                headers.insert(key.to_owned(), value.into());
            }
        }
        for (key, from) in pairs(server, "env_http_headers") {
            self.reference(&mut headers, key, from, "");
        }
        if let Some(from) = text(server, "bearer_token_env_var") {
            self.reference(&mut headers, "Authorization", from, "Bearer ");
        } else if text(server, "bearer_token").is_some() {
            let from = variable_name(name, "token");
            self.reference(&mut headers, "Authorization", &from, "Bearer ");
            self.withheld.insert(from);
        }
        if !headers.is_empty() {
            self.field("headers", headers);
        }
        let oauth = server.get("oauth").unwrap_or(&Value::Null);
        if let Some(id) = text(oauth, "clientId").or_else(|| text(oauth, "client_id")) {
            self.field("oauth_client_id", id);
        }
        if text(oauth, "client_secret").is_some() {
            self.notes
                .push("bonsai signs in without its client secret, which may fail".to_owned());
        }
        let scopes = match text(oauth, "scopes") {
            Some(scopes) => scopes.split_whitespace().map(str::to_owned).collect(),
            None => strings(server, "scopes"),
        };
        if !scopes.is_empty() {
            self.field("oauth_scopes", scopes);
        }
        Ok(())
    }

    fn shared(&mut self, app: App, server: &Value) {
        if server.get("enabled").and_then(Value::as_bool) == Some(false) {
            self.field("enabled", false);
            self.notes.push(format!(
                "it is off in {} and stays off: remove `enabled = false` to use it",
                app.label()
            ));
        }
        let off = strings(server, "disabled_tools");
        let mut tools = strings(server, "enabled_tools");
        let limited = !tools.is_empty();
        tools.retain(|tool| !off.contains(tool));
        if limited && !tools.is_empty() {
            self.field("allow_tools", tools);
        } else if limited || !off.is_empty() {
            self.notes.push(format!(
                "{} turns some of its tools off; bonsai offers all of them unless you set `allow_tools`",
                app.label()
            ));
        }
        let seconds = server.get("tool_timeout_sec").and_then(Value::as_f64);
        let milliseconds = server.get("timeout").and_then(Value::as_f64);
        if let Some(seconds) = seconds.or_else(|| milliseconds.map(|value| value / 1000.0)) {
            self.field(
                "timeout_secs",
                seconds.ceil().clamp(1.0, MAX_TIMEOUT_SECS) as i64,
            );
        }
    }

    /// Add `key`, filled from the environment variable `from`.
    fn reference(&mut self, table: &mut toml::Table, key: &str, from: &str, scheme: &str) {
        if variable(from).is_ok() {
            table.insert(key.to_owned(), format!("{scheme}${{{from}}}").into());
            self.reads.insert(from.to_owned());
        }
    }

    /// What to write for a value of the source: itself when it only refers to
    /// variables or is harmless, otherwise a reference to `fallback`.
    fn value(&mut self, key: &str, raw: &str, fallback: &str) -> String {
        let (scheme, rest) = split_scheme(raw);
        if let Some(references) = references(rest) {
            let mut text = scheme.to_owned();
            for (name, default) in references {
                text.push_str(&format!("${{{name}}}"));
                if default {
                    self.notes
                        .push(format!("the default for {name} was not copied"));
                }
                self.reads.insert(name);
            }
            return text;
        }
        if is_harmless(key, raw) {
            return raw.to_owned();
        }
        self.reads.insert(fallback.to_owned());
        self.withheld.insert(fallback.to_owned());
        format!("{scheme}${{{fallback}}}")
    }
}

/// The word in front of a credential in an `Authorization` header.
fn split_scheme(value: &str) -> (&str, &str) {
    for scheme in ["Bearer ", "bearer ", "Basic ", "Token ", "token "] {
        if let Some(rest) = value.strip_prefix(scheme) {
            return (scheme, rest);
        }
    }
    ("", value)
}

/// The variables of a value made only of `${VAR}` and `${VAR:-default}`, and
/// whether each has a default. `None` when there is any other text.
fn references(value: &str) -> Option<Vec<(String, bool)>> {
    let mut rest = value;
    let mut found = Vec::new();
    while !rest.is_empty() {
        let (inside, after) = rest.strip_prefix("${")?.split_once('}')?;
        let (name, default) = inside
            .split_once(":-")
            .map_or((inside, false), |(name, _)| (name, true));
        found.push((variable(name).ok()?.to_owned(), default));
        rest = after;
    }
    (!found.is_empty()).then_some(found)
}

/// Values worth copying that cannot be a secret. Anything else is left behind.
fn is_harmless(key: &str, value: &str) -> bool {
    if names_secret(key) || value.contains("${") || has_control(value) {
        return false;
    }
    let small_number =
        value.len() <= 5 && !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    let word = matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "true"
            | "false"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "trace"
            | "debug"
            | "info"
            | "warn"
            | "warning"
            | "error"
            | "production"
            | "development"
    );
    small_number
        || word
        || address_is_plain(value)
        || (Path::new(value).is_absolute() && !looks_like_key(value) && Path::new(value).exists())
}

/// Whether a name says that its value is a credential.
fn names_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "token",
        "secret",
        "passw",
        "apikey",
        "credential",
        "authoriz",
    ]
    .iter()
    .any(|part| name.contains(part))
        || name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "key" | "keys" | "pass" | "pwd" | "auth" | "pat" | "jwt" | "bearer" | "cookie"
                )
            })
}

/// Whether some argument is a credential, going by its shape, by the option in
/// front of it or by its place in an address.
fn has_key(args: &[String]) -> bool {
    // One argument can be a whole command line, as in `sh -c "run --token x"`.
    let words: Vec<&str> = args.iter().flat_map(|arg| arg.split_whitespace()).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let named = |name: &str, value: &str| {
        names_secret(name)
            && !value.is_empty()
            && !is_harmless("", value)
            && references(split_scheme(value).1).is_none()
    };
    [args, words].iter().any(|args| {
        args.iter().any(|arg| {
            let value = arg.split_once('=').map_or("", |(_name, value)| value);
            looks_like_key(arg)
                || [*arg, value]
                    .iter()
                    .any(|text| text.contains("://") && has_url_secret(text))
                || arg.split_once(['=', ':']).is_some_and(|(name, value)| {
                    !value.starts_with("//") && named(name, value.trim())
                })
        }) || args.windows(2).any(|pair| {
            pair[0].starts_with('-')
                && !pair[0].contains('=')
                && !pair[1].starts_with('-')
                && named(pair[0], pair[1])
        })
    })
}

/// An address with nothing in it that could be a credential.
fn address_is_plain(address: &str) -> bool {
    parse_address(address).is_some() && !has_url_secret(address)
}

fn parse_address(address: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(address)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

fn has_url_secret(address: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(address) else {
        return looks_like_key(address);
    };
    !url.username().is_empty()
        || url.password().is_some()
        || looks_like_key(address)
        || url
            .query_pairs()
            .any(|(name, value)| names_secret(&name) && !value.is_empty())
}

/// A known kind of key, a UUID, or a long run mixing letters and digits.
fn looks_like_key(text: &str) -> bool {
    // The digest of a container image is public.
    let text = text
        .split_once("@sha256:")
        .map_or(text, |(before, _digest)| before);
    let mut run = 0;
    let mut kinds = (false, false);
    let long_run = text.chars().any(|c| {
        if c.is_ascii_alphanumeric() {
            run += 1;
            if c.is_ascii_digit() {
                kinds.0 = true;
            } else {
                kinds.1 = true;
            }
        } else {
            run = 0;
            kinds = (false, false);
        }
        run >= KEY_RUN && kinds == (true, true)
    });
    long_run
        || crate::redact::first_secret(text).is_some()
        || text
            .split(['/', '=', '?', '&', ':', ' '])
            .any(|part| uuid::Uuid::parse_str(part).is_ok())
}

/// `GITHUB_TOKEN` for the server `github` and `token`. A name that already is a
/// variable stays as it is.
fn variable_name(server: &str, key: &str) -> String {
    let is_variable = variable(key).is_ok()
        && !key.contains(|c: char| c.is_ascii_lowercase())
        && key.contains('_');
    if is_variable {
        return key.to_owned();
    }
    let name: String = format!("{server}_{key}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("MCP_{name}")
    } else {
        name
    }
}

fn has_control(text: &str) -> bool {
    text.contains(char::is_control)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .filter(|text| !text.trim().is_empty())
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    list(value, key)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn pairs<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    value
        .get(key)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.as_str(), value.as_str()?)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn claude(server: Value) -> Result<Entry, String> {
        translate(App::Claude, "docs", &server)
    }

    fn codex(server: &str) -> Entry {
        let table: toml::Table = server.parse().expect("toml");
        translate(
            App::Codex,
            "docs",
            &serde_json::to_value(table).expect("json"),
        )
        .expect("translated")
    }

    #[test]
    fn a_literal_secret_becomes_a_variable_to_set() {
        let entry = claude(json!({
            "command": "npx",
            "args": ["-y", "@acme/server-docs@2025.12.18"],
            "env": {"DOCS_TOKEN": "hunter2", "LOG_LEVEL": "debug", "OTHER": "${MINE}", "mode": "x y"},
        }))
        .expect("translated");
        assert!(!entry.fields.contains("hunter2"), "{}", entry.fields);
        assert!(!entry.fields.contains("x y"), "{}", entry.fields);
        for part in [
            "DOCS_TOKEN = \"${DOCS_TOKEN}\"",
            "LOG_LEVEL = \"debug\"",
            "OTHER = \"${MINE}\"",
            "mode = \"${DOCS_MODE}\"",
        ] {
            assert!(entry.fields.contains(part), "{part}: {}", entry.fields);
        }
        assert_eq!(
            entry.withheld.iter().collect::<Vec<_>>(),
            ["DOCS_MODE", "DOCS_TOKEN"]
        );
        assert!(entry.reads.contains("MINE"));
    }

    #[test]
    fn headers_keep_their_scheme_and_lose_the_token() {
        let entry = claude(json!({
            "type": "http",
            "url": "https://docs.example/mcp",
            "headers": {
                "Authorization": "Bearer abc",
                "X-Api-Key": "${KEY:-fallback-secret}",
                "X-Readonly": "true",
                "X-Mixed": "abc${KEY}",
            },
        }))
        .expect("translated");
        for part in [
            "Authorization = \"Bearer ${DOCS_TOKEN}\"",
            "X-Api-Key = \"${KEY}\"",
            "X-Readonly = \"true\"",
            "X-Mixed = \"${DOCS_X_MIXED}\"",
        ] {
            assert!(entry.fields.contains(part), "{part}: {}", entry.fields);
        }
        assert!(!entry.fields.contains("abc") && !entry.fields.contains("fallback"));
        assert_eq!(entry.notes, ["the default for KEY was not copied"]);
    }

    #[test]
    fn a_server_with_a_key_in_its_command_or_address_is_refused_without_showing_it() {
        let key = "a1b2c3d4e5f6a7b8c9";
        for server in [
            json!({"command": "run", "args": ["--api-key", "hunter2"]}),
            json!({"command": "run", "args": ["--token=hunter2"]}),
            json!({"command": "run", "args": ["-e", "API_KEY=hunter2"]}),
            json!({"command": "run", "args": ["--header", "Authorization: Bearer hunter2"]}),
            json!({"command": "sh", "args": ["-c", "run --token hunter2"]}),
            json!({"command": "run", "args": ["--url=https://x.example/?key=hunter2"]}),
            json!({"command": "run", "args": [key]}),
            json!({"command": "run", "args": ["postgres://me:hunter2@db/x"]}),
            json!({"type": "http", "url": format!("https://x.example/s/{key}/mcp")}),
            json!({"type": "http", "url": "https://x.example/mcp?token=hunter2"}),
            json!({"type": "http", "url": "https://me:hunter2@x.example/mcp"}),
            json!({"type": "http", "url": "https://x.example/0b9f1c1e-1111-4222-8333-444455556666"}),
        ] {
            let error = claude(server.clone()).expect_err("refused");
            assert_eq!(error, KEY_INSIDE, "{server}");
        }
        for server in [
            json!({"command": "docker", "args": ["run", "-i", "--rm", "-e", "GITHUB_TOKEN", "ghcr.io/github/github-mcp-server"]}),
            json!({"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "./docs"]}),
            json!({"command": "docker", "args": ["run", format!("x@sha256:{}", "ab12".repeat(16))]}),
            json!({"type": "streamable-http", "url": "https://x.example/mcp?toolset=all"}),
        ] {
            assert!(claude(server.clone()).is_ok(), "{server}");
        }
    }

    #[test]
    fn what_bonsai_cannot_do_is_refused_with_the_reason() {
        for (server, reason) in [
            (
                json!({"type": "sse", "url": "https://x.example/sse"}),
                "older",
            ),
            (json!({"command": "${HOME}/run"}), "${VAR}"),
            (json!({"type": "http", "url": "${BASE}/mcp"}), "${VAR}"),
            (
                json!({"type": "http", "url": "https://x.example", "headersHelper": "x"}),
                "headers from a command",
            ),
            (
                json!({"command": "run", "args": ["\u{1b}[2J"]}),
                "cannot be shown",
            ),
            (json!({}), "neither"),
            (json!("text"), "neither"),
        ] {
            let error = claude(server).expect_err("refused");
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn codex_options_carry_over() {
        let entry = codex(
            "command = \"run\"\nenv_vars = [\"A_TOKEN\", { name = \"B_TOKEN\", source = \"local\" }]\ncwd = \"/srv\"\nenabled = false\nenabled_tools = [\"a\", \"b\"]\ndisabled_tools = [\"b\"]\ntool_timeout_sec = 12.5\n",
        );
        for part in [
            "A_TOKEN = \"${A_TOKEN}\"",
            "B_TOKEN = \"${B_TOKEN}\"",
            "cwd = \"/srv\"",
            "enabled = false",
            "allow_tools = [\"a\"]",
            "timeout_secs = 13",
        ] {
            assert!(entry.fields.contains(part), "{part}: {}", entry.fields);
        }
        assert!(entry.withheld.is_empty());

        let entry = codex(
            "url = \"https://x.example/mcp\"\nbearer_token_env_var = \"X_TOKEN\"\nscopes = [\"read\"]\ndisabled_tools = [\"b\"]\n[env_http_headers]\nX-Team = \"TEAM\"\n[oauth]\nclient_id = \"bonsai\"\n",
        );
        for part in [
            "Authorization = \"Bearer ${X_TOKEN}\"",
            "X-Team = \"${TEAM}\"",
            "oauth_client_id = \"bonsai\"",
            "oauth_scopes = [\"read\"]",
        ] {
            assert!(entry.fields.contains(part), "{part}: {}", entry.fields);
        }
        assert!(entry.notes[0].contains("allow_tools"));
    }

    #[test]
    fn names_are_made_to_fit() {
        assert_eq!(bonsai_name("GitHub"), "github");
        assert_eq!(bonsai_name(" My Server!"), "my-server");
        assert_eq!(bonsai_name("a.b_c"), "a-b_c");
        assert_eq!(bonsai_name("\u{1b}[2J"), "2j");
        assert_eq!(bonsai_name("✨"), "");
    }

    #[tokio::test]
    async fn project_files_are_read_only_when_trusted() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().join("project");
        std::fs::create_dir_all(root.join(".codex")).expect("dirs");
        let write = |path: PathBuf, text: &str| std::fs::write(path, text).expect("write");
        write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"shared":{"command":"a"}}}"#,
        );
        write(root.join(".codex/config.toml"), "secret-in-broken-file");
        let claude = temp.path().join(".claude.json");
        write(
            claude.clone(),
            &json!({
                "mcpServers": {"mine": {"command": "b"}},
                "projects": {
                    root.to_string_lossy(): {"mcpServers": {"here": {"command": "c"}}},
                    "/elsewhere": {"mcpServers": {"other": {"command": "d"}}},
                },
            })
            .to_string(),
        );
        let mut sources = Sources {
            claude: Some(claude),
            codex: Some(temp.path().join("missing.toml")),
            project_root: root,
            project_trusted: false,
        };
        let names = |scan: &Scan| {
            scan.servers
                .iter()
                .map(|found| (found.name.clone(), found.scope))
                .collect::<Vec<_>>()
        };
        let own = [
            ("here".to_owned(), Scope::Global),
            ("mine".to_owned(), Scope::Global),
        ];
        let scanned = scan(&sources).await;
        assert_eq!(names(&scanned), own);
        assert!(scanned.problems.is_empty(), "{:?}", scanned.problems);

        sources.project_trusted = true;
        let scanned = scan(&sources).await;
        assert_eq!(names(&scanned)[0], ("shared".to_owned(), Scope::Project));
        assert_eq!(names(&scanned)[1..], own);
        assert_eq!(scanned.problems.len(), 1);
        assert!(scanned.problems[0].ends_with("not valid TOML"));
    }
}
