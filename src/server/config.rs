//! Operator-only configuration; HTTP requests cannot alter these policies.
use anyhow::{Context, Result, ensure};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Command {
    Listen(Config),
    Mint {
        output: PathBuf,
        ttl: u64,
        sessions: Vec<i64>,
        scopes: Vec<String>,
    },
    Revoke {
        id: String,
    },
    /// `bonsai ui`: hand the workspace to the Tauri shell, which starts its
    /// own `bonsai serve`.
    Desktop,
    /// Local desktop project index, never available over HTTP.
    ProjectHistory,
}

/// What `bonsai serve` opens once it listens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum OpenUi {
    /// Plain `bonsai serve`: print the address and token file only.
    #[default]
    Nothing,
    /// `bonsai web`: open the default browser, already signed in.
    Browser,
    /// `bonsai web --no-open`: print the one-time sign-in link instead.
    Link,
    /// Local shell only. Trust and provider choices use the child's private pipes.
    Desktop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Config {
    pub bind: SocketAddr,
    pub allow_remote: bool,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub origins: Vec<String>,
    pub hosts: Vec<String>,
    pub open: OpenUi,
    /// Sessions loaded at once (`--agents`); see `pool`.
    pub agents: usize,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            allow_remote: false,
            cert: None,
            key: None,
            origins: Vec::new(),
            hosts: Vec::new(),
            open: OpenUi::Nothing,
            agents: super::pool::DEFAULT_AGENTS,
        }
    }
}
impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.cert.is_some() == self.key.is_some(),
            "TLS requires both certificate and key"
        );
        ensure!(
            self.bind.ip().is_loopback() || (self.allow_remote && self.cert.is_some()),
            "Non-loopback bind requires --allow-remote and TLS certificate/key"
        );
        for origin in &self.origins {
            let uri: http::Uri = origin.parse().context("Invalid origin")?;
            ensure!(
                matches!(uri.scheme_str(), Some("http" | "https"))
                    && uri.authority().is_some()
                    && uri.path_and_query().is_none_or(|path| path.as_str() == "/")
                    && !origin.ends_with('/'),
                "Origin must be an exact scheme://authority"
            );
        }
        ensure!(
            (1..=super::pool::MAX_AGENTS).contains(&self.agents),
            "--agents must be between 1 and {}",
            super::pool::MAX_AGENTS
        );
        for host in &self.hosts {
            let authority: http::uri::Authority = host.parse().context("Invalid allowed Host")?;
            ensure!(!authority.as_str().contains('@'), "Invalid allowed Host");
        }
        Ok(())
    }
}

pub(crate) fn parse(args: &[String]) -> Result<Command> {
    if args == ["--desktop-setup"] {
        return Ok(Command::Listen(Config {
            open: OpenUi::Desktop,
            ..Config::default()
        }));
    }
    if args.first().is_some_and(|value| value == "token") {
        return parse_token(&args[1..]);
    }
    let mut config = Config::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        if flag == "--allow-remote" {
            config.allow_remote = true;
            continue;
        }
        let mut value = || {
            args.next()
                .with_context(|| format!("{flag} requires a value"))
        };
        match flag.as_str() {
            "--bind" => {
                config.bind = value()?
                    .parse()
                    .context("--bind requires a literal IP:port")?
            }
            "--tls-cert" => config.cert = Some(value()?.into()),
            "--tls-key" => config.key = Some(value()?.into()),
            "--allow-origin" => config.origins.push(value()?.clone()),
            "--allow-host" => config.hosts.push(value()?.clone()),
            "--agents" => config.agents = value()?.parse().context("--agents requires a number")?,
            _ => anyhow::bail!("Unknown serve option: {flag}"),
        }
    }
    config.validate()?;
    Ok(Command::Listen(config))
}
/// Parse a desktop launch or a local project history query.
///
/// # Errors
/// Fails for server options. The shell configures its own loopback server.
pub(crate) fn parse_ui(args: &[String]) -> Result<Command> {
    if args == ["--history-json"] {
        return Ok(Command::ProjectHistory);
    }
    ensure!(
        args.is_empty(),
        "bonsai ui accepts only --history-json; the desktop shell starts its own loopback server (use bonsai web for serve options)"
    );
    Ok(Command::Desktop)
}

/// Parses `bonsai web [--no-open] [serve options]`.
///
/// # Errors
/// Fails on unknown serve options or on `token` subcommands.
pub(crate) fn parse_web(args: &[String]) -> Result<Command> {
    ensure!(
        args.first().is_none_or(|arg| arg != "token"),
        "Use bonsai serve token to manage tokens"
    );
    ensure!(
        !args.iter().any(|arg| arg == "--desktop-setup"),
        "Workspace setup is reserved for the desktop app"
    );
    let no_open = args.iter().any(|arg| arg == "--no-open");
    let rest: Vec<String> = args
        .iter()
        .filter(|arg| *arg != "--no-open")
        .cloned()
        .collect();
    match parse(&rest)? {
        Command::Listen(config) => Ok(Command::Listen(Config {
            open: if no_open {
                OpenUi::Link
            } else {
                OpenUi::Browser
            },
            ..config
        })),
        other => Ok(other),
    }
}
fn parse_token(args: &[String]) -> Result<Command> {
    if let [verb, id] = args
        && verb == "revoke"
    {
        return Ok(Command::Revoke { id: id.clone() });
    }
    ensure!(
        args.first().is_some_and(|v| v == "mint"),
        "Usage: bonsai serve token mint --output PATH [--ttl SECONDS] [--scope read|control|respond|artifacts|providers] [--session ID]; token revoke ID"
    );
    let mut output = None;
    let mut ttl = 3600;
    let mut scopes = Vec::new();
    let mut sessions = Vec::new();
    let mut args = args[1..].iter();
    while let Some(flag) = args.next() {
        let value = args.next().context("Missing token option value")?;
        match flag.as_str() {
            "--output" => output = Some(PathBuf::from(value)),
            "--ttl" => ttl = value.parse()?,
            "--scope" => {
                ensure!(
                    matches!(
                        value.as_str(),
                        "read" | "control" | "respond" | "artifacts" | "providers"
                    ),
                    "Invalid scope"
                );
                scopes.push(value.clone());
            }
            "--session" => {
                let id: i64 = value.parse()?;
                ensure!(id > 0, "Invalid session");
                sessions.push(id);
            }
            _ => anyhow::bail!("Unknown token option: {flag}"),
        }
    }
    ensure!(
        ttl > 0 && ttl <= 86400,
        "Token TTL must be 1..=86400 seconds"
    );
    if scopes.is_empty() {
        scopes = ["read", "control", "respond", "artifacts"]
            .map(String::from)
            .to_vec();
    }
    Ok(Command::Mint {
        output: output.context("--output is required")?,
        ttl,
        sessions,
        scopes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_requires_both_opt_in_and_tls() {
        let mut config = Config {
            bind: "0.0.0.0:0".parse().unwrap(),
            ..Config::default()
        };
        assert!(config.validate().is_err());
        config.allow_remote = true;
        assert!(config.validate().is_err());
        config.cert = Some("cert".into());
        assert!(config.validate().is_err());
        config.key = Some("key".into());
        assert!(config.validate().is_ok());
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn agents_default_to_three_and_stay_within_bounds() {
        let Command::Listen(config) = parse(&[]).unwrap() else {
            panic!("serve must listen");
        };
        assert_eq!(config.agents, 3);
        let Command::Listen(config) = parse_web(&args(&["--agents", "5"])).unwrap() else {
            panic!("web must listen");
        };
        assert_eq!(config.agents, 5);
        for bad in ["0", "9", "two"] {
            assert!(parse(&args(&["--agents", bad])).is_err(), "--agents {bad}");
        }
    }

    #[test]
    fn web_listens_like_serve_and_opens_the_browser() {
        let Command::Listen(config) = parse_web(&args(&["--bind", "127.0.0.1:7777"])).unwrap()
        else {
            panic!("ui must listen");
        };
        assert_eq!(config.open, OpenUi::Browser);
        assert_eq!(config.bind, "127.0.0.1:7777".parse().unwrap());
        let Command::Listen(serve) = parse(&[]).unwrap() else {
            panic!("serve must listen");
        };
        assert_eq!(serve.open, OpenUi::Nothing);
        let Command::Listen(quiet) = parse_web(&args(&["--no-open"])).unwrap() else {
            panic!("web --no-open must listen");
        };
        assert_eq!(quiet.open, OpenUi::Link);
        assert!(parse_web(&args(&["token", "revoke", "x"])).is_err());
    }

    #[test]
    fn provider_setup_is_exclusive_to_the_local_desktop_child() {
        let Command::Listen(config) = parse(&args(&["--desktop-setup"])).unwrap() else {
            panic!("desktop must listen");
        };
        assert_eq!(config.open, OpenUi::Desktop);
        assert!(config.bind.ip().is_loopback());
        assert!(parse_web(&args(&["--desktop-setup"])).is_err());
        assert!(parse(&args(&["--desktop-setup", "--allow-remote"])).is_err());
    }

    #[test]
    fn ui_opens_the_desktop_shell_or_lists_local_history() {
        assert_eq!(parse_ui(&[]).unwrap(), Command::Desktop);
        assert_eq!(
            parse_ui(&args(&["--history-json"])).unwrap(),
            Command::ProjectHistory
        );
        assert!(parse_ui(&args(&["--allow-remote"])).is_err());
    }
}
