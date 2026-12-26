//! Fake-server suite (M5.2 acceptance gate, ROADMAP.md:696-697): an in-process
//! `rmcp` server over a `tokio::io::duplex` pair drives the *real* client path
//! — [`McpConnection`], [`McpTool`], [`ExtensionGate`] — with no real process
//! or network involved. See [`super::test_support`] for the fake server.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::test_support::{
    fake_server_config, gate_with, gate_with_level, no_questions, register_fake_server,
};
use super::*;
use crate::config::schema::{BatchingPolicy, Capability, DeclaredCapabilities};
use crate::config::{ConfigSource, McpServerConfig, McpTransportConfig};
use crate::extension::status::ExtensionState;
use crate::interaction::{
    InteractionOutcome, InteractionRequest, InteractionService, PermissionDecision,
};
use crate::permissions::{Permission, PermissionManager};
use crate::tool::{ApprovalLevel, ParallelPolicy, Tool as BonsaiTool, ToolOutput, ToolRegistry};
use crate::yolo::YoloMode;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn discovery_registers_namespaced_tools_appended_last() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions.clone(),
    )
    .await;

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(FakeNamed("todowrite")) as Arc<dyn BonsaiTool>);
    registry.register(Arc::new(FakeNamed("webfetch")) as Arc<dyn BonsaiTool>);
    register_mcp_tools(&mut registry, &tools, &extensions);

    let names: Vec<String> = registry.names().collect();
    assert_eq!(
        names,
        vec![
            "todowrite",
            "webfetch",
            "mcp__fake__do_write",
            "mcp__fake__echo",
            "mcp__fake__read_note"
        ],
        "builtins unchanged, mcp tools appended after webfetch in sorted order"
    );
}

#[tokio::test]
async fn discovery_records_tool_inventory_in_status() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions.clone(),
    )
    .await;

    let snapshot = extensions.snapshot();
    let status = snapshot
        .iter()
        .find(|status| status.id == ExtensionId::McpServer("fake".to_string()))
        .expect("fake server has a status entry");
    let names: Vec<&str> = status.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["do_write", "echo", "read_note"]);
    let echo = status
        .tools
        .iter()
        .find(|t| t.name == "echo")
        .expect("echo is in the inventory");
    assert_eq!(echo.description, "Echo the input back");
}

#[tokio::test]
async fn tool_name_collision_marks_server_degraded_and_keeps_builtin() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions.clone(),
    )
    .await;

    let mut registry = ToolRegistry::new();
    // A builtin whose name collides with one discovered mcp tool's wire name.
    registry.register(Arc::new(FakeNamed("mcp__fake__echo")) as Arc<dyn BonsaiTool>);
    register_mcp_tools(&mut registry, &tools, &extensions);

    // The builtin is untouched; the other two mcp tools still registered.
    let names: Vec<String> = registry.names().collect();
    assert_eq!(
        names,
        vec![
            "mcp__fake__echo",
            "mcp__fake__do_write",
            "mcp__fake__read_note"
        ]
    );
    let echo_tool = registry.get("mcp__fake__echo").unwrap();
    assert_eq!(
        echo_tool.description(),
        "fake builtin",
        "the builtin wins the name, not the mcp tool"
    );

    let snapshot = extensions.snapshot();
    let fake_status = snapshot
        .iter()
        .find(|status| status.id == ExtensionId::McpServer("fake".to_string()))
        .expect("fake server has a status entry");
    assert!(
        matches!(fake_status.state, ExtensionState::Degraded { .. }),
        "{:?}",
        fake_status.state
    );
    // The skipped tool is dropped from the inventory `/mcp tools` reads, so it
    // never lists a tool that dispatches to the shadowing builtin instead.
    let names: Vec<&str> = fake_status.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["do_write", "read_note"]);
}

#[tokio::test]
async fn undeclared_capabilities_default_to_serialized_and_high_tier() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions,
    )
    .await;

    for tool in &tools {
        assert_eq!(
            tool.parallel_policy(),
            ParallelPolicy::Serialized,
            "{}",
            tool.name()
        );
    }
}

#[tokio::test]
async fn declared_path_scoped_read_batches_path_scoped() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    let declared = DeclaredCapabilities {
        capabilities: vec![Capability::Read],
        batching: BatchingPolicy::PathScoped,
    };
    let tools = register_fake_server(declared, Vec::new(), gate, extensions).await;

    for tool in &tools {
        assert_eq!(
            tool.parallel_policy(),
            ParallelPolicy::PathScoped,
            "{}",
            tool.name()
        );
    }
}

#[tokio::test]
async fn allowlist_filters_discovered_tools() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        vec!["echo".to_string()],
        gate,
        extensions.clone(),
    )
    .await;

    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name(), "mcp__fake__echo");

    // The filtered set is what the status inventory reports to `/mcp tools`.
    let snapshot = extensions.snapshot();
    let status = snapshot
        .iter()
        .find(|status| status.id == ExtensionId::McpServer("fake".to_string()))
        .expect("fake server has a status entry");
    let names: Vec<&str> = status.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["echo"]);
}

#[tokio::test]
async fn server_spawn_failure_degrades_visibly() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    // A command that cannot possibly spawn.
    let bogus = McpServerConfig {
        transport: McpTransportConfig::Stdio {
            command: "definitely-not-a-real-binary-xyz".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
        },
        ..fake_server_config(DeclaredCapabilities::default(), Vec::new())
    };

    let sandbox = crate::sandbox::CommandSandbox::disabled();
    let credentials = CredentialStore::memory();
    let oauth_store = Arc::new(McpOAuthStore::new(
        credentials.clone(),
        "bogus",
        "stdio",
        CredentialPersistence::File,
    ));
    let (entry, tools) = attempt_and_register(
        "bogus".to_string(),
        bogus.clone(),
        ConfigSource::Project,
        McpRuntime {
            changes: tokio::sync::watch::channel(0).0,
            gate,
            extensions: extensions.clone(),
            sandbox: sandbox.clone(),
            project_root: std::path::PathBuf::new(),
            credentials,
            credential_persistence: CredentialPersistence::File,
        },
        oauth_store.clone(),
        connect_and_list(
            &bogus,
            &sandbox,
            std::path::Path::new("/"),
            &oauth_store,
            &no_questions(),
        ),
    )
    .await;

    assert_eq!(entry.0, "bogus");
    assert!(entry.1.connection().await.is_none());
    assert!(tools.is_empty());
    let snapshot = extensions.snapshot();
    let status = snapshot
        .iter()
        .find(|status| status.id == ExtensionId::McpServer("bogus".to_string()))
        .expect("bogus server has a status entry");
    assert!(
        matches!(status.state, ExtensionState::Failed { .. }),
        "{:?}",
        status.state
    );
    assert!(status.tools.is_empty(), "a failed server has no inventory");
}

#[tokio::test]
async fn expired_oauth_login_degrades_only_that_server_at_startup() {
    assert_oauth_reauthorization(true).await;
}

#[tokio::test]
async fn legacy_oauth_login_without_an_issuer_requires_reauthorization() {
    assert_oauth_reauthorization(false).await;
}

async fn assert_oauth_reauthorization(recorded_issuer: bool) {
    let remote = MockServer::start().await;
    let resource_url = format!("{}/mcp", remote.uri());
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource_url.clone(),
            "authorization_servers": [remote.uri()]
        })))
        .mount(&remote)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": remote.uri(),
            "authorization_endpoint": format!("{}/authorize", remote.uri()),
            "token_endpoint": format!("{}/token", remote.uri()),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"]
        })))
        .mount(&remote)
        .await;

    let server = McpServerConfig {
        transport: McpTransportConfig::Http {
            url: resource_url.clone(),
            headers: BTreeMap::new(),
            oauth_client_id: None,
            oauth_scopes: Vec::new(),
        },
        ..fake_server_config(DeclaredCapabilities::default(), Vec::new())
    };
    let credentials = CredentialStore::memory();
    let oauth_store = Arc::new(McpOAuthStore::new(
        credentials.clone(),
        "expired",
        &resource_url,
        CredentialPersistence::File,
    ));
    let expired = serde_json::from_value(serde_json::json!({
        "client_id": "expired-client",
        "issuer": recorded_issuer.then(|| remote.uri()),
        "token_response": {
            "access_token": "expired-access-token",
            "token_type": "Bearer",
            "expires_in": 1
        },
        "granted_scopes": ["mcp:tools"],
        "token_received_at": 0
    }))
    .unwrap();
    rmcp::transport::auth::CredentialStore::save(oauth_store.as_ref(), expired)
        .await
        .unwrap();

    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
    );
    let sandbox = crate::sandbox::CommandSandbox::disabled();
    let (entry, tools) = attempt_and_register(
        "expired".to_string(),
        server.clone(),
        ConfigSource::Global,
        McpRuntime {
            changes: tokio::sync::watch::channel(0).0,
            gate,
            extensions: extensions.clone(),
            sandbox: sandbox.clone(),
            project_root: std::path::PathBuf::new(),
            credentials,
            credential_persistence: CredentialPersistence::File,
        },
        oauth_store.clone(),
        connect_and_list(
            &server,
            &sandbox,
            std::path::Path::new("/"),
            &oauth_store,
            &no_questions(),
        ),
    )
    .await;

    assert_eq!(entry.0, "expired");
    assert!(entry.1.connection().await.is_none());
    assert!(tools.is_empty());
    let status = extensions
        .snapshot()
        .into_iter()
        .find(|status| status.id == ExtensionId::McpServer("expired".to_string()))
        .unwrap();
    let ExtensionState::Failed { error } = status.state else {
        panic!("expired login must be failed, got {:?}", status.state);
    };
    assert!(error.contains("authorize again"), "{error}");
    assert!(error.contains("/mcp auth expired"), "{error}");
    if recorded_issuer {
        assert!(error.contains("handshake failed"), "{error}");
    } else {
        assert!(error.contains("Cannot restore"), "{error}");
        assert!(!oauth_store.has_credentials().await.unwrap());
    }
}

#[test]
fn http_failure_points_to_oauth_without_overriding_static_auth() {
    let mut server = fake_server_config(DeclaredCapabilities::default(), Vec::new());
    server.transport = McpTransportConfig::Http {
        url: "https://mcp.example.test/mcp".to_string(),
        headers: BTreeMap::new(),
        oauth_client_id: None,
        oauth_scopes: Vec::new(),
    };
    let message =
        connection_failure_message("remote", &server, &anyhow::anyhow!("HTTP 401 Unauthorized"));
    assert!(message.contains("/mcp auth remote"), "{message}");

    let McpTransportConfig::Http { headers, .. } = &mut server.transport else {
        panic!("test server must use HTTP");
    };
    headers.insert("Authorization".to_string(), "Bearer ${TOKEN}".to_string());
    let message =
        connection_failure_message("remote", &server, &anyhow::anyhow!("HTTP 401 Unauthorized"));
    assert!(!message.contains("/mcp auth"), "{message}");
}

#[tokio::test]
async fn loopback_callback_reader_accepts_only_the_callback_path() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let writer = tokio::spawn(async move {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"GET /callback?code=one&state=two HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
    });
    let (mut stream, _) = listener.accept().await.unwrap();
    let callback = read_callback_url(&mut stream, address).await.unwrap();
    writer.await.unwrap();
    assert_eq!(
        callback,
        format!("http://{address}/callback?code=one&state=two")
    );

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let writer = tokio::spawn(async move {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"GET /not-callback HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
    });
    let (mut stream, _) = listener.accept().await.unwrap();
    let error = read_callback_url(&mut stream, address).await.unwrap_err();
    writer.await.unwrap();
    assert!(error.to_string().contains("callback path"), "{error:#}");
}

#[tokio::test]
async fn tool_result_is_untrusted_framed() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let permissions = PermissionManager::memory_only_mcp();
    let gate = gate_with_level(
        permissions,
        Arc::new(InteractionService::noninteractive()),
        ApprovalLevel::AutoAccept,
    );
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions,
    )
    .await;
    let echo = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__echo")
        .unwrap();

    let output = echo
        .execute(serde_json::json!({"text": "hello"}))
        .await
        .unwrap();
    assert_eq!(
        output.execution_status(),
        crate::output::ToolExecutionStatus::Succeeded
    );
    match output {
        ToolOutput::UntrustedContext { content, .. } => {
            assert!(content.contains("<<<untrusted-content"), "{content}");
            assert!(content.contains("hello"), "{content}");
        }
        other => panic!("expected untrusted context, got {other:?}"),
    }
}

#[tokio::test]
async fn is_error_result_is_untrusted_framed() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let permissions = PermissionManager::memory_only_mcp();
    let gate = gate_with_level(
        permissions.clone(),
        Arc::new(InteractionService::noninteractive()),
        ApprovalLevel::AutoAccept,
    );
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions,
    )
    .await;
    let do_write = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__do_write")
        .unwrap();

    let output = do_write.execute(serde_json::json!({})).await.unwrap();
    assert_eq!(
        output.execution_status(),
        crate::output::ToolExecutionStatus::Failed
    );
    match output {
        ToolOutput::UntrustedContext { content, .. } => {
            assert!(content.contains("<<<untrusted-content"), "{content}");
            assert!(content.contains("write not permitted"), "{content}");
        }
        other => panic!("expected untrusted context, got {other:?}"),
    }
}

#[test]
fn playwright_mcp_defaults_to_chromium_and_preserves_explicit_choices() {
    let env = std::collections::BTreeMap::new();
    let browser = vec!["-y".into(), "@playwright/mcp@0.0.68".into()];
    assert_eq!(
        super::playwright_browser_defaults("npx", &browser, &env).as_ref(),
        ["-y", "@playwright/mcp@0.0.68", "--browser", "chromium"]
    );
    let mut firefox = browser;
    firefox.push("--browser=firefox".into());
    assert_eq!(
        super::playwright_browser_defaults("npx", &firefox, &env).as_ref(),
        &firefox
    );
}

#[tokio::test]
async fn missing_playwright_executable_marks_session_degraded_and_skips_retries() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let gate = gate_with_level(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
        ApprovalLevel::AutoAccept,
    );
    let tools = super::test_support::register_fake_browser_server(gate, extensions.clone()).await;
    let browser = tools
        .iter()
        .find(|tool| tool.name() == "mcp__fake__browser_navigate")
        .unwrap();
    let first = browser.execute(serde_json::json!({})).await.unwrap();
    assert_eq!(
        first.execution_status(),
        crate::output::ToolExecutionStatus::Failed
    );
    assert!(matches!(first, ToolOutput::UntrustedContext { .. }));
    let repeated = browser.execute(serde_json::json!({})).await.unwrap_err();
    assert!(
        repeated
            .to_string()
            .contains("unavailable until the browser is installed")
    );
    let status = extensions.snapshot();
    assert!(status.iter().any(
        |entry| matches!(&entry.state, ExtensionState::Degraded { warning }
        if warning.contains("npx playwright install firefox"))
    ));
    for name in ["mcp__fake__echo", "mcp__fake__browser_install"] {
        let tool = tools.iter().find(|tool| tool.name() == name).unwrap();
        assert_eq!(
            tool.execute(serde_json::json!({}))
                .await
                .unwrap()
                .execution_status(),
            crate::output::ToolExecutionStatus::Succeeded
        );
    }
    assert_eq!(
        browser
            .execute(serde_json::json!({}))
            .await
            .unwrap()
            .execution_status(),
        crate::output::ToolExecutionStatus::Succeeded
    );
    assert!(matches!(
        extensions.snapshot()[0].state,
        ExtensionState::Enabled
    ));
}

#[tokio::test]
async fn permission_prompt_renders_extension_request_and_deny_errors() {
    let extensions = Arc::new(ExtensionRegistry::new());
    let (interaction, mut rx) = InteractionService::new();
    let interaction = Arc::new(interaction);
    let gate = gate_with(PermissionManager::memory_only_mcp(), interaction.clone());
    let declared = DeclaredCapabilities {
        capabilities: vec![Capability::Write],
        batching: BatchingPolicy::Serialized,
    };
    let tools = register_fake_server(declared, Vec::new(), gate, extensions).await;
    let echo = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__echo")
        .unwrap()
        .clone();

    let responder = tokio::spawn(async move {
        let request = rx.recv().await.expect("a permission request");
        match request {
            InteractionRequest::ExtensionTool {
                request_id,
                id,
                server,
                capabilities,
                ..
            } => {
                assert_eq!(id, "mcp.fake.echo");
                assert_eq!(server, "fake");
                assert_eq!(capabilities, vec!["write".to_string()]);
                interaction
                    .respond(
                        request_id,
                        InteractionOutcome::Permission(PermissionDecision::Deny),
                    )
                    .await
                    .unwrap();
            }
            other => panic!("expected an extension tool request, got {other:?}"),
        }
    });

    let err = echo
        .execute(serde_json::json!({"text": "hi"}))
        .await
        .expect_err("denied call errors");
    assert!(err.to_string().contains("Permission denied"), "{err}");
    responder.await.unwrap();
}

#[tokio::test]
async fn allow_for_project_persists_an_mcp_kind_rule() {
    let ts = crate::storage::test_utils::TestStorage::new().await;
    let project_id = ts.storage.ensure_project(ts.project_path()).await.unwrap();
    let mcp_permissions = PermissionManager::load_mcp(ts.storage.clone(), project_id)
        .await
        .unwrap();

    let extensions = Arc::new(ExtensionRegistry::new());
    let (interaction, mut rx) = InteractionService::new();
    let interaction = Arc::new(interaction);
    let gate = gate_with(mcp_permissions.clone(), interaction.clone());
    let tools = register_fake_server(
        DeclaredCapabilities::default(),
        Vec::new(),
        gate,
        extensions,
    )
    .await;
    let echo = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__echo")
        .unwrap()
        .clone();

    let responder = tokio::spawn(async move {
        let request = rx.recv().await.expect("a permission request");
        let InteractionRequest::ExtensionTool { request_id, .. } = request else {
            panic!("expected an extension tool request");
        };
        interaction
            .respond(
                request_id,
                InteractionOutcome::Permission(PermissionDecision::AllowForProject),
            )
            .await
            .unwrap();
    });

    echo.execute(serde_json::json!({"text": "hi"}))
        .await
        .unwrap();
    responder.await.unwrap();

    let rules = mcp_permissions.user_rules();
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert!(
        rules[0].pattern.starts_with("mcp.fake.echo@"),
        "grant must be bound to the tool declaration: {:?}",
        rules[0]
    );
    assert_eq!(rules[0].permission, Permission::Allow);
}

/// A minimal builtin stand-in with a fixed name, for collision tests.
struct FakeNamed(&'static str);

/// The disable list is read *before* anything is spawned, so a server turned off
/// for good is never attempted — and still shows up in `/mcp` as `Persisted` so
/// it can be turned back on.
#[tokio::test]
async fn persisted_disable_skips_the_connection_and_marks_the_server() {
    let root = tempfile::TempDir::new().expect("temp");
    let home = tempfile::TempDir::new().expect("temp");

    // Both servers would fail to spawn (`command = "unused"`); the point is that
    // a listed one is not even attempted while the other still is.
    let mut config = crate::config::Config::empty();
    config.layers.include_project = true;
    config.layers.bonsai_home = home.path().to_path_buf();
    for name in ["github", "context7"] {
        config.mcp_servers.insert(
            name.to_string(),
            (
                fake_server_config(DeclaredCapabilities::default(), Vec::new()),
                ConfigSource::Project,
            ),
        );
    }
    let (cached_config, source) = &config.mcp_servers["github"];
    let cached = super::cache::path(home.path(), root.path(), "github", cached_config, *source);
    super::cache::save(&cached, &[]).unwrap();
    let list = super::disabled::project_path(root.path());
    std::fs::create_dir_all(list.parent().expect("parent")).expect("mkdir");
    std::fs::write(&list, "github\n").expect("write list");

    let extensions = Arc::new(ExtensionRegistry::new());
    let (hub, tools) = McpHub::connect_and_discover(
        &config,
        McpRuntime::new(
            gate_with(
                PermissionManager::memory_only_mcp(),
                Arc::new(InteractionService::noninteractive()),
            ),
            extensions.clone(),
            crate::sandbox::CommandSandbox::disabled(),
            root.path().to_path_buf(),
            crate::session::CredentialStore::with_home(home.path()),
            crate::session::CredentialPersistence::File,
        ),
    )
    .await;

    assert_eq!(
        hub.server_names(),
        vec!["context7"],
        "only the enabled server"
    );
    assert!(tools.is_empty(), "a disabled server contributes no tools");

    let snapshot = extensions.snapshot();
    let github = snapshot
        .iter()
        .find(|status| status.id == ExtensionId::McpServer("github".to_string()))
        .expect("the disabled server keeps a status entry");
    assert_eq!(
        github.state,
        ExtensionState::Disabled {
            reason: DisableReason::Persisted
        }
    );
    assert!(
        github.detail.contains("mcp.disabled"),
        "the detail names the list to edit: {}",
        github.detail
    );

    // A runtime reconnect (including an OAuth completion) may update transport
    // health while the user's disable is in force.
    let id = ExtensionId::McpServer("context7".into());
    assert!(hub.set_disable_reason("context7", Some(DisableReason::Persisted)));
    assert!(
        hub.reload("context7")
            .await
            .unwrap_err()
            .to_string()
            .contains("disabled")
    );
    extensions.set_state(&id, ExtensionState::Enabled);
    assert!(!extensions.is_enabled(&id));
    assert_eq!(hub.probe_reachability().await.enabled, 0);
    assert!(hub.set_disable_reason("context7", None));
    assert!(extensions.is_enabled(&id));

    let disabled = disabled::disabled_servers(root.path(), home.path(), true);
    let probe = probe_configured_reachability(
        &config,
        &disabled,
        &crate::sandbox::CommandSandbox::disabled(),
        root.path(),
        crate::session::CredentialStore::with_home(home.path()),
        crate::session::CredentialPersistence::File,
    )
    .await;
    assert_eq!(probe.enabled, 1);
    assert_eq!(probe.failed_servers, ["context7"]);

    // The same list is inert while the workspace is untrusted: a repository
    // cannot switch off a server merely by being opened.
    let extensions = Arc::new(ExtensionRegistry::new());
    config.layers.include_project = false;
    let (hub, _tools) = McpHub::connect_and_discover(
        &config,
        McpRuntime::new(
            gate_with(
                PermissionManager::memory_only_mcp(),
                Arc::new(InteractionService::noninteractive()),
            ),
            extensions,
            crate::sandbox::CommandSandbox::disabled(),
            root.path().to_path_buf(),
            crate::session::CredentialStore::with_home(home.path()),
            crate::session::CredentialPersistence::File,
        ),
    )
    .await;
    assert_eq!(
        hub.server_names(),
        vec!["context7", "github"],
        "an untrusted workspace's disable list is ignored"
    );
}

#[test]
fn reachability_report_is_stable_and_secret_free() {
    let report = reachability_report(vec![
        ("zeta".to_string(), false),
        ("alpha".to_string(), true),
        ("beta".to_string(), false),
    ]);

    assert_eq!(report.enabled, 3);
    assert_eq!(report.reachable, 1);
    assert_eq!(report.failed_servers, ["beta", "zeta"]);
}

#[async_trait::async_trait]
impl BonsaiTool for FakeNamed {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        "fake builtin"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::Text(String::new()))
    }
}

#[tokio::test]
async fn unreadable_disable_list_defers_connections_and_reports_the_path() {
    for include_project in [true, false] {
        let root = tempfile::TempDir::new().expect("root");
        let home = tempfile::TempDir::new().expect("home");
        let mut config = crate::config::Config::empty();
        config.layers.include_project = include_project;
        config.layers.bonsai_home = home.path().to_path_buf();
        config.mcp_servers.insert(
            "github".to_string(),
            (
                fake_server_config(DeclaredCapabilities::default(), Vec::new()),
                ConfigSource::Global,
            ),
        );
        let list = if include_project {
            disabled::project_path(root.path())
        } else {
            disabled::global_path(home.path())
        };
        std::fs::create_dir_all(list.parent().expect("parent")).expect("mkdir");
        std::fs::write(&list, [0xff]).expect("invalid UTF-8 list");
        let extensions = Arc::new(ExtensionRegistry::new());
        let (hub, tools) = McpHub::connect_and_discover(
            &config,
            McpRuntime::new(
                gate_with(
                    PermissionManager::memory_only_mcp(),
                    Arc::new(InteractionService::noninteractive()),
                ),
                extensions.clone(),
                crate::sandbox::CommandSandbox::disabled(),
                root.path().to_path_buf(),
                crate::session::CredentialStore::with_home(home.path()),
                crate::session::CredentialPersistence::File,
            ),
        )
        .await;
        assert!(
            hub.server_names().is_empty(),
            "connections must be deferred"
        );
        assert!(tools.is_empty());
        let statuses = extensions.snapshot();
        assert_eq!(statuses.len(), 1);
        let ExtensionState::Failed { error } = &statuses[0].state else {
            panic!("disable-list error must be visible");
        };
        assert!(error.contains(list.to_str().expect("path")));
        assert!(error.contains("UTF-8") || error.contains("utf-8"));
    }
}

#[tokio::test]
async fn cached_inventory_connects_once_after_approval_and_rejects_schema_drift() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    let definitions = super::test_support::spawn_fake_server()
        .await
        .list_tools()
        .await
        .unwrap();
    let live_inventory = Arc::new(std::sync::Mutex::new(definitions.clone()));
    let initializes = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let inventory = live_inventory.clone();
    let initialize_count = initializes.clone();
    let call_count = calls.clone();
    Mock::given(method("POST")).and(path("/mcp")).respond_with(move |request: &wiremock::Request| {
        let message: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let result = match message["method"].as_str().unwrap() {
            "initialize" => {
                assert_eq!(
                    message["params"]["protocolVersion"],
                    "2025-11-25",
                    "the handshake must advertise the classic protocol version"
                );
                initialize_count.fetch_add(1, Ordering::SeqCst);
                serde_json::json!({"protocolVersion": message["params"]["protocolVersion"], "capabilities":{"tools":{}}, "serverInfo":{"name":"cached-fixture","version":"1"}})
            }
            "notifications/initialized" => return ResponseTemplate::new(202),
            "tools/list" => serde_json::json!({"tools":*inventory.lock().unwrap()}),
            "tools/call" => {
                call_count.fetch_add(1, Ordering::SeqCst);
                serde_json::json!({"content":[{"type":"text","text":"hello"}],"isError":false})
            }
            method => panic!("unexpected MCP request: {method}"),
        };
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"jsonrpc":"2.0","id":message["id"],"result":result}))
    }).mount(&server).await;
    let mut server_config = fake_server_config(DeclaredCapabilities::default(), Vec::new());
    server_config.transport = McpTransportConfig::Http {
        url: format!("{}/mcp", server.uri()),
        headers: BTreeMap::new(),
        oauth_client_id: None,
        oauth_scopes: Vec::new(),
    };
    let cache_path = super::cache::path(
        home.path(),
        root.path(),
        "fake",
        &server_config,
        ConfigSource::Global,
    );
    super::cache::save(&cache_path, &definitions).unwrap();
    let mut config = crate::config::Config::default();
    config.layers.bonsai_home = home.path().to_path_buf();
    config.layers.include_project = false;
    config
        .mcp_servers
        .insert("fake".to_string(), (server_config, ConfigSource::Global));
    let extensions = Arc::new(ExtensionRegistry::new());
    let (interaction, mut requests) = InteractionService::new();
    let interaction = Arc::new(interaction);
    let autonomy = YoloMode::with_level(ApprovalLevel::Ask);
    let gate = Arc::new(ExtensionGate::new(
        PermissionManager::memory_only_mcp(),
        interaction.clone(),
        autonomy.clone(),
        crate::tool::AuthorizationLedger::disabled(),
    ));
    let (hub, tools) = McpHub::connect_and_discover(
        &config,
        McpRuntime::new(
            gate,
            extensions.clone(),
            crate::sandbox::CommandSandbox::disabled(),
            root.path().to_path_buf(),
            crate::session::CredentialStore::with_home(home.path()),
            crate::session::CredentialPersistence::File,
        ),
    )
    .await;
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "warm startup must not contact MCP"
    );
    assert!(hub.servers["fake"].connection().await.is_none());
    let echo = tools
        .iter()
        .find(|tool| tool.name() == "mcp__fake__echo")
        .unwrap();
    let denied = tokio::spawn(async move {
        let InteractionRequest::ExtensionTool { request_id, .. } = requests.recv().await.unwrap()
        else {
            panic!("expected extension permission")
        };
        interaction
            .respond(
                request_id,
                InteractionOutcome::Permission(PermissionDecision::Deny),
            )
            .await
            .unwrap();
    });
    assert!(
        echo.execute(serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("Permission denied")
    );
    denied.await.unwrap();
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "denial must not start a connection"
    );
    autonomy.set_level(ApprovalLevel::AutoAccept);
    let (one, two) = tokio::join!(
        echo.execute(serde_json::json!({})),
        echo.execute(serde_json::json!({}))
    );
    assert!(one.is_ok(), "{one:?}");
    assert!(two.is_ok(), "{two:?}");
    assert_eq!(
        initializes.load(Ordering::SeqCst),
        1,
        "concurrent calls share one handshake"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    {
        let mut inventory = live_inventory.lock().unwrap();
        let echo = inventory
            .iter_mut()
            .find(|tool| tool.name.as_ref() == "echo")
            .unwrap();
        Arc::make_mut(&mut echo.input_schema).insert(
            "properties".to_string(),
            serde_json::json!({"text":{"type":"string"}}),
        );
    }
    hub.reload("fake").await.unwrap();
    assert!(
        echo.execute(serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("schema changed")
    );
    assert!(hub.servers["fake"].connection().await.is_some());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "stale tools must not execute"
    );
    let cached = super::cache::load(cache_path).unwrap();
    let echo = cached
        .tools
        .iter()
        .find(|tool| tool.name.as_ref() == "echo")
        .unwrap();
    assert_eq!(echo.input_schema["properties"]["text"]["type"], "string");
}

#[test]
fn inventory_cache_is_scoped_to_workspace_config_and_allowlist() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut config = fake_server_config(DeclaredCapabilities::default(), Vec::new());
    let original = super::cache::path(
        home.path(),
        root.path(),
        "fake",
        &config,
        ConfigSource::Global,
    );
    assert_ne!(
        original,
        super::cache::path(
            home.path(),
            &root.path().join("other"),
            "fake",
            &config,
            ConfigSource::Global
        )
    );
    assert_ne!(
        original,
        super::cache::path(
            home.path(),
            root.path(),
            "fake",
            &config,
            ConfigSource::Project
        )
    );
    config.allow_tools.push("echo".to_string());
    assert_ne!(
        original,
        super::cache::path(
            home.path(),
            root.path(),
            "fake",
            &config,
            ConfigSource::Global
        )
    );
    super::cache::save(&original, &[]).unwrap();
    assert!(super::cache::load(original.clone()).is_some());
    std::fs::write(&original, r#"{"version":2,"tools":[]}"#).unwrap();
    assert!(super::cache::load(original.clone()).is_none());
    std::fs::write(&original, "broken json").unwrap();
    assert!(super::cache::load(original).is_none());
}

#[tokio::test]
async fn cold_discovery_is_nonblocking_concurrent_and_preserves_disable_and_permission_gates() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/mcp")).respond_with(|request: &wiremock::Request| {
        let message: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let (result, delay) = match message["method"].as_str().unwrap() {
            "initialize" => (serde_json::json!({"protocolVersion": message["params"]["protocolVersion"], "capabilities":{"tools":{}}, "serverInfo":{"name":"cold-fixture","version":"1"}}), Duration::ZERO),
            "notifications/initialized" => return ResponseTemplate::new(202),
            "tools/list" => (serde_json::json!({"tools":[{"name":"echo","description":"Echo input","inputSchema":{"type":"object"}}]}), Duration::from_secs(2)),
            "tools/call" => (serde_json::json!({"content":[{"type":"text","text":"cold tool ready"}],"isError":false}), Duration::ZERO),
            other => panic!("unexpected MCP method {other}"),
        };
        ResponseTemplate::new(200).set_delay(delay).set_body_json(serde_json::json!({"jsonrpc":"2.0","id":message["id"],"result":result}))
    }).mount(&server).await;
    let mut server_config = fake_server_config(DeclaredCapabilities::default(), Vec::new());
    server_config.transport = McpTransportConfig::Http {
        url: format!("{}/mcp", server.uri()),
        headers: BTreeMap::new(),
        oauth_client_id: None,
        oauth_scopes: Vec::new(),
    };
    let mut config = Config::default();
    config.layers.bonsai_home = home.path().to_path_buf();
    config.layers.include_project = false;
    for name in ["a", "b"] {
        config.mcp_servers.insert(
            name.to_string(),
            (server_config.clone(), ConfigSource::Global),
        );
    }
    let mut failed = server_config;
    failed.transport = McpTransportConfig::Stdio {
        command: "/no/such/mcp-binary".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        cwd: None,
    };
    config
        .mcp_servers
        .insert("failed".into(), (failed, ConfigSource::Global));
    let extensions = Arc::new(ExtensionRegistry::new());
    let autonomy = YoloMode::with_level(ApprovalLevel::Ask);
    let gate = Arc::new(ExtensionGate::new(
        PermissionManager::memory_only_mcp(),
        Arc::new(InteractionService::noninteractive()),
        autonomy.clone(),
        crate::tool::AuthorizationLedger::disabled(),
    ));
    let started = std::time::Instant::now();
    let (hub, deferred) = tokio::time::timeout(
        Duration::from_secs(1),
        McpHub::start_discovery(
            &config,
            McpRuntime::new(
                gate,
                extensions.clone(),
                crate::sandbox::CommandSandbox::disabled(),
                root.path().to_path_buf(),
                crate::session::CredentialStore::with_home(home.path()),
                crate::session::CredentialPersistence::File,
            ),
        ),
    )
    .await
    .expect("startup must not wait for two-second discovery");
    let mut registry = ToolRegistry::new();
    registry.set_deferred_tools(deferred.clone());
    let registry = Arc::new(registry);
    let before = registry.snapshot_extensions();
    assert!(registry.get("mcp__a__echo").is_none());
    assert!(before.to_openai_tools().is_empty());
    assert!(extensions.loading_mcp_count() >= 2);
    assert!(
        hub.reload("a")
            .await
            .unwrap_err()
            .to_string()
            .contains("still loading")
    );
    // Disable after both handshakes have started: a disable before a task
    // starts intentionally prevents its connection altogether.
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let lists = server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| {
                    serde_json::from_slice::<serde_json::Value>(&request.body).unwrap()["method"]
                        == "tools/list"
                })
                .count();
            if lists == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both cold connections begin concurrently");
    assert!(hub.set_disable_reason("a", Some(crate::extension::status::DisableReason::Session)));
    tokio::time::timeout(Duration::from_secs(4), async {
        while deferred.servers.iter().any(|slot| slot.get().is_none()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both servers discover concurrently");
    assert!(
        started.elapsed() < Duration::from_millis(3500),
        "discovery must be concurrent"
    );
    assert_eq!(extensions.loading_mcp_count(), 0);
    assert!(
        before.get("mcp__a__echo").is_none(),
        "in-flight model turn stays frozen"
    );
    let ready = registry.snapshot_extensions();
    assert_eq!(
        ready.names().collect::<Vec<_>>(),
        ["mcp__a__echo", "mcp__b__echo"]
    );
    let a = ready.get("mcp__a__echo").unwrap();
    let b = ready.get("mcp__b__echo").unwrap();
    assert!(
        a.execute(serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("disabled")
    );
    assert!(
        b.execute(serde_json::json!({})).await.is_err(),
        "fresh tools still require approval"
    );
    autonomy.set_level(ApprovalLevel::AutoAccept);
    assert!(b.execute(serde_json::json!({})).await.is_ok());
    assert!(hub.set_disable_reason("a", None));
    assert!(a.execute(serde_json::json!({})).await.is_ok());
    assert!(matches!(
        extensions
            .snapshot()
            .into_iter()
            .find(|status| status.id == ExtensionId::McpServer("failed".into()))
            .unwrap()
            .state,
        ExtensionState::Failed { .. }
    ));
    assert_eq!(
        std::fs::read_dir(home.path().join("mcp-tools"))
            .unwrap()
            .count(),
        2
    );
}

#[tokio::test]
async fn dropping_hub_cancels_pending_discovery() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.layers.bonsai_home = home.path().to_path_buf();
    let mut server = fake_server_config(DeclaredCapabilities::default(), Vec::new());
    // A real subprocess that never finishes the MCP handshake.
    server.transport = McpTransportConfig::Stdio {
        command: "sh".into(),
        args: vec!["-c".into(), "read pending; read still_pending".into()],
        env: BTreeMap::new(),
        cwd: None,
    };
    config
        .mcp_servers
        .insert("pending".into(), (server, ConfigSource::Global));
    let extensions = Arc::new(ExtensionRegistry::new());
    let (hub, _) = McpHub::start_discovery(
        &config,
        McpRuntime::new(
            gate_with(
                PermissionManager::memory_only_mcp(),
                Arc::new(InteractionService::noninteractive()),
            ),
            extensions,
            crate::sandbox::CommandSandbox::disabled(),
            root.path().to_path_buf(),
            crate::session::CredentialStore::with_home(home.path()),
            crate::session::CredentialPersistence::File,
        ),
    )
    .await;
    let weak = Arc::downgrade(&hub.servers["pending"]);
    tokio::task::yield_now().await;
    drop(hub);
    tokio::time::timeout(Duration::from_secs(1), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dropping runtime aborts discovery and releases transport handles");
}
