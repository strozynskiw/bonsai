//! Editor MCP entries are references to operator configuration, never authority
//! to spawn a different process or replace credentials.
use crate::config::{Config, McpTransportConfig};
use agent_client_protocol::v1::schema::McpServer;
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn executable(command: &Path) -> Option<PathBuf> {
    if command.is_absolute() {
        return command.canonicalize().ok();
    }
    if command.components().count() != 1 {
        return None;
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join(command))
        .find(|path| path.is_file())
        .and_then(|path| path.canonicalize().ok())
}

pub(super) fn validate(servers: &[McpServer], config: &Config) -> Result<()> {
    let disabled = crate::mcp::disabled::try_disabled_servers(
        &config.layers.project_root,
        &config.layers.bonsai_home,
        config.layers.include_project,
    )?;
    for server in servers {
        let count = config
            .mcp_servers
            .iter()
            .filter(|(name, (candidate, _))| {
                if !candidate.enabled || disabled.contains(*name) {
                    return false;
                }
                match (server, &candidate.transport) {
                    (
                        McpServer::Stdio(request),
                        McpTransportConfig::Stdio {
                            command, args, env, ..
                        },
                    ) => {
                        let requested: BTreeMap<_, _> = request
                            .env
                            .iter()
                            .map(|value| (value.name.as_str(), value.value.as_str()))
                            .collect();
                        request.command.is_absolute()
                            && executable(&request.command).is_some()
                            && executable(&request.command) == executable(Path::new(command))
                            && request.args == *args
                            && requested.len() == request.env.len()
                            && requested.iter().all(|(name, value)| {
                                env.get(*name).is_some_and(|configured| {
                                    crate::util::env::expand_env_vars(configured) == *value
                                })
                            })
                    }
                    (McpServer::Http(request), McpTransportConfig::Http { url, headers, .. }) => {
                        let requested: BTreeMap<_, _> = request
                            .headers
                            .iter()
                            .map(|value| (value.name.to_ascii_lowercase(), value.value.as_str()))
                            .collect();
                        let configured: BTreeMap<_, _> = headers
                            .iter()
                            .map(|(name, value)| {
                                (
                                    name.to_ascii_lowercase(),
                                    crate::util::env::expand_env_vars(value),
                                )
                            })
                            .collect();
                        let parsed = reqwest::Url::parse(&request.url).ok();
                        parsed.as_ref().is_some_and(|uri| {
                            uri.username().is_empty()
                                && uri.password().is_none()
                                && uri.fragment().is_none()
                        }) && parsed.is_some()
                            && parsed == reqwest::Url::parse(url).ok()
                            && requested.len() == request.headers.len()
                            && requested.iter().all(|(name, value)| {
                                configured
                                    .get(name)
                                    .is_some_and(|configured| configured == value)
                            })
                    }
                    _ => false,
                }
            })
            .count();
        ensure!(
            count == 1,
            "MCP server is not uniquely approved by enabled Bonsai configuration, or changes its command, arguments, environment or headers"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigSource, McpServerConfig};
    use agent_client_protocol::v1::schema::{EnvVariable, McpServerHttp, McpServerStdio};
    fn config(home: &Path) -> Config {
        let mut config = Config::default();
        config.layers.project_root = home.to_path_buf();
        config.layers.bonsai_home = home.to_path_buf();
        config.mcp_servers.insert(
            "approved".into(),
            (
                McpServerConfig {
                    transport: McpTransportConfig::Stdio {
                        command: crate::util::shell::user_shell(),
                        args: vec!["--stdio".into()],
                        env: BTreeMap::new(),
                        cwd: None,
                    },
                    enabled: true,
                    allow_tools: vec!["read".into()],
                    declared: Default::default(),
                    timeout_secs: 5,
                },
                ConfigSource::Global,
            ),
        );
        config
    }
    #[test]
    fn editor_stdio_is_a_reference_not_an_argument_or_environment_override() {
        let home = tempfile::tempdir().unwrap();
        let mut config = config(home.path());
        let approved = McpServerStdio::new("editor-alias", crate::util::shell::user_shell())
            .args(vec!["--stdio".into()]);
        assert!(validate(&[McpServer::Stdio(approved.clone())], &config).is_ok());
        assert!(
            validate(
                &[McpServer::Stdio(
                    approved
                        .clone()
                        .args(vec!["-c".into(), "arbitrary command".into()])
                )],
                &config
            )
            .is_err()
        );
        assert!(
            validate(
                &[McpServer::Stdio(
                    approved
                        .clone()
                        .env(vec![EnvVariable::new("LD_PRELOAD", "unapproved")])
                )],
                &config
            )
            .is_err()
        );
        config.mcp_servers.get_mut("approved").unwrap().0.enabled = false;
        assert!(validate(&[McpServer::Stdio(approved)], &config).is_err());
    }
    #[test]
    fn editor_http_must_match_the_whole_endpoint_and_approved_headers() {
        let home = tempfile::tempdir().unwrap();
        let mut config = config(home.path());
        config.mcp_servers.get_mut("approved").unwrap().0.transport = McpTransportConfig::Http {
            url: "https://mcp.example.test/path?a=1".into(),
            headers: BTreeMap::new(),
            oauth_client_id: None,
            oauth_scopes: Vec::new(),
        };
        assert!(
            validate(
                &[McpServer::Http(McpServerHttp::new(
                    "alias",
                    "https://mcp.example.test/path?a=1"
                ))],
                &config
            )
            .is_ok()
        );
        for url in [
            "https://mcp.example.test/other?a=1",
            "https://mcp.example.test/path?a=2",
            "https://evil.test/path?a=1",
            "https://user:secret@mcp.example.test/path?a=1",
        ] {
            assert!(
                validate(
                    &[McpServer::Http(McpServerHttp::new("alias", url))],
                    &config
                )
                .is_err()
            );
        }
        std::fs::write(home.path().join("mcp.disabled"), "approved\n").unwrap();
        assert!(
            validate(
                &[McpServer::Http(McpServerHttp::new(
                    "alias",
                    "https://mcp.example.test/path?a=1"
                ))],
                &config
            )
            .is_err()
        );
    }
}
