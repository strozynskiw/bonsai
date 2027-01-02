use super::*;
use crate::provider::{ModelPricingTier, ReasoningEffort, TokenUsage};
fn source(name: &'static str, content: &'static str) -> TomlSource<'static> {
    TomlSource { name, content }
}

fn connection_id(value: &str) -> ConnectionId {
    value.parse().unwrap()
}

fn model_id(value: &str) -> ModelId {
    value.parse().unwrap()
}

#[test]
fn builtin_toml_parses_and_preserves_explicit_empty_reasoning() {
    let catalog = load_builtin_catalog().unwrap();

    assert_eq!(catalog.connections.len(), 25);
    assert_eq!(catalog.targets.len(), 267);
    assert!(
        catalog
            .connections
            .iter()
            .any(|connection| connection.id == connection_id("openai-compatible"))
    );
    assert!(
        catalog
            .connections
            .iter()
            .any(|connection| connection.id == connection_id("anthropic-compatible"))
    );
    let opencode = catalog
        .connections
        .iter()
        .find(|connection| connection.id.as_str() == "opencode")
        .unwrap();
    assert_eq!(
        opencode
            .models_dev_provider
            .as_ref()
            .map(ConnectionId::as_str),
        Some("opencode-go")
    );
    assert!(
        catalog
            .targets
            .iter()
            .any(|target| target.model.as_str() == "opencode/hy3"),
        "documented OpenCode Go models must remain usable offline"
    );

    let opencode_zen = catalog
        .connections
        .iter()
        .find(|connection| connection.id.as_str() == "opencode-zen")
        .unwrap();
    assert_eq!(opencode_zen.display_name.as_ref(), "OpenCode Zen");
    assert_eq!(
        opencode_zen.default_base_url.as_ref(),
        "https://opencode.ai/zen/v1"
    );
    assert_eq!(
        opencode_zen.default_model.as_ref().map(ModelId::as_str),
        Some("opencode-zen/claude-sonnet-5")
    );
    assert_eq!(
        opencode_zen
            .models_dev_provider
            .as_ref()
            .map(ConnectionId::as_str),
        Some("opencode")
    );

    let opencode_zen_default = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "opencode-zen/claude-sonnet-5")
        .unwrap();
    assert_eq!(
        opencode_zen_default
            .metadata_model
            .as_ref()
            .map(ModelId::as_str),
        Some("opencode/claude-sonnet-5")
    );
    assert!(opencode_zen_default.is_default);
    assert!(
        !catalog
            .targets
            .iter()
            .find(|target| target.model.as_str() == "opencode-zen/grok-code")
            .unwrap()
            .is_default,
        "the deprecated and unavailable grok-code target must not be the default"
    );
    assert_eq!(
        catalog
            .targets
            .iter()
            .find(|target| target.model.as_str() == "opencode-zen/gpt-5-nano")
            .unwrap()
            .roles,
        vec![LegacyModelRole::Cheap],
        "Zen keeps a current low-cost role after retiring grok-code"
    );
    for model in [
        "opencode-zen/claude-opus-5",
        "opencode-zen/gemini-3.5-flash-lite",
        "opencode-zen/gemini-3.6-flash",
        "opencode-zen/laguna-s-2.1-free",
        "opencode-zen/ling-3.0-flash-free",
    ] {
        assert!(
            catalog
                .targets
                .iter()
                .any(|target| target.model.as_str() == model),
            "current live Zen model `{model}` must remain available offline"
        );
    }

    let deepseek_v4_pro = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "opencode-zen/deepseek-v4-pro")
        .unwrap();
    assert!(deepseek_v4_pro.pinned);
    assert_eq!(
        deepseek_v4_pro.pricing.unwrap().output_micros_per_million,
        3_480_000,
        "the official Zen gateway price overrides inherited metadata"
    );
    for (model, context_window) in [
        ("opencode-zen/claude-sonnet-4", 200_000),
        ("opencode-zen/claude-sonnet-4-5", 200_000),
        ("opencode-zen/gemini-3-pro", 200_000),
        ("opencode-zen/gemini-3.1-pro", 200_000),
        ("opencode-zen/gpt-5.4", 272_000),
        ("opencode-zen/gpt-5.5", 272_000),
        ("opencode-zen/gpt-5.6-sol", 272_000),
        ("opencode-zen/gpt-5.6-terra", 272_000),
        ("opencode-zen/gpt-5.6-luna", 272_000),
        ("opencode-zen/grok-4.5", 200_000),
    ] {
        let target = catalog
            .targets
            .iter()
            .find(|target| target.model.as_str() == model)
            .unwrap();
        assert!(target.pinned, "{model} has tier-specific Zen pricing");
        assert_eq!(target.context_window, Some(context_window), "{model}");
    }

    let glm = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "opencode/glm-5.2")
        .unwrap();
    assert_eq!(glm.recommended_effort, Some(ReasoningSelection::Off));
    assert_eq!(
        glm.discouraged_efforts,
        vec![
            ReasoningSelection::Default,
            ReasoningSelection::High,
            ReasoningSelection::XHigh,
            ReasoningSelection::Max,
        ]
    );

    let openrouter = catalog
        .connections
        .iter()
        .find(|connection| connection.id.as_str() == "openrouter")
        .unwrap();
    assert_eq!(openrouter.display_name.as_ref(), "OpenRouter");
    assert_eq!(
        openrouter.default_base_url.as_ref(),
        "https://openrouter.ai/api/v1"
    );
    assert_eq!(
        openrouter.default_model.as_ref().map(ModelId::as_str),
        Some("openrouter/gpt-5.6-sol")
    );
    assert_eq!(openrouter.discovery, DiscoveryKind::OpenRouter);
    assert_eq!(openrouter.reasoning_codec, Some(ReasoningCodec::OpenRouter));
    assert!(openrouter.prompt_cache);
    assert_eq!(
        openrouter.prompt_cache_policy,
        PromptCachePolicy::RollingHistory
    );

    let openrouter_default = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "openrouter/gpt-5.6-sol")
        .unwrap();
    assert_eq!(
        openrouter_default
            .metadata_model
            .as_ref()
            .map(ModelId::as_str),
        Some("openai/gpt-5.6-sol")
    );
    assert_eq!(
        openrouter_default.remote_model.as_deref(),
        Some("openai/gpt-5.6-sol")
    );
    assert!(openrouter_default.is_default);

    let openrouter_haiku = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "openrouter/claude-haiku-4.5")
        .unwrap();
    assert_eq!(
        openrouter_haiku.prompt_cache_policy,
        Some(PromptCachePolicy::OpenRouterAnthropic)
    );
    assert_eq!(
        openrouter_haiku.token_counter,
        Some(TokenCounterKind::Heuristic)
    );

    let openai = catalog
        .connections
        .iter()
        .find(|connection| connection.id.as_str() == "openai")
        .unwrap();
    assert_eq!(openai.display_name.as_ref(), "OpenAI API");
    assert_eq!(
        openai.default_base_url.as_ref(),
        "https://api.openai.com/v1"
    );
    assert_eq!(openai.api_key_env.as_deref(), Some("OPENAI_API_KEY"));
    assert_eq!(
        openai.default_model.as_ref().map(ModelId::as_str),
        Some("openai/gpt-5.6-sol")
    );
    assert_eq!(
        openai.reasoning_codec,
        Some(ReasoningCodec::OpenAiChatCompletions)
    );
    assert!(openai.prompt_cache);

    let openai_default = catalog
        .targets
        .iter()
        .find(|target| {
            target.connection.as_str() == "openai" && target.model.as_str() == "openai/gpt-5.6-sol"
        })
        .unwrap();
    assert!(openai_default.is_default);
    assert!(openai_default.recommended);
    assert_eq!(openai_default.context_window, Some(272_000));

    let hosted_connections = [
        (
            "minimax",
            "MiniMax API",
            "https://api.minimax.io/anthropic",
            "MINIMAX_API_KEY",
            "minimax/MiniMax-M4",
        ),
        (
            "zai",
            "Z.AI API",
            "https://api.z.ai/api/paas/v4",
            "ZAI_API_KEY",
            "zai/glm-5.2",
        ),
        (
            "zai-coding-plan",
            "Z.AI Coding Plan",
            "https://api.z.ai/api/coding/paas/v4",
            "ZAI_CODING_PLAN_API_KEY",
            "zai-coding-plan/glm-5.2",
        ),
        (
            "moonshotai",
            "Moonshot AI API",
            "https://api.moonshot.ai/v1",
            "MOONSHOT_API_KEY",
            "moonshotai/kimi-k2.7-code",
        ),
        (
            "kimi-coding-plan",
            "Kimi Coding Plan",
            "https://api.kimi.com/coding/v1",
            "KIMI_CODING_PLAN_API_KEY",
            "kimi-coding-plan/kimi-for-coding",
        ),
    ];
    for (id, display_name, base_url, api_key_env, default_model) in hosted_connections {
        let connection = catalog
            .connections
            .iter()
            .find(|connection| connection.id.as_str() == id)
            .unwrap_or_else(|| panic!("missing builtin connection {id}"));
        assert_eq!(connection.display_name.as_ref(), display_name);
        assert_eq!(connection.default_base_url.as_ref(), base_url);
        assert_eq!(connection.api_key_env.as_deref(), Some(api_key_env));
        assert_eq!(
            connection.default_model.as_ref().map(ModelId::as_str),
            Some(default_model)
        );
    }

    let minimax_api = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "minimax/MiniMax-M4")
        .unwrap();
    let minimax_plan = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "minimax-coding-plan/MiniMax-M4")
        .unwrap();
    assert_eq!(minimax_api.context_window, Some(1_000_000));
    assert_eq!(minimax_plan.context_window, Some(1_000_000));
    assert_eq!(
        minimax_api
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(800_000)
    );
    assert_eq!(
        minimax_plan
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(0)
    );

    let zai_api = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "zai/glm-5.2")
        .unwrap();
    let zai_plan = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "zai-coding-plan/glm-5.2")
        .unwrap();
    assert_eq!(
        zai_api
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(1_400_000)
    );
    assert_eq!(
        zai_plan.metadata_model.as_ref().map(ModelId::as_str),
        Some("zai-coding-plan/glm-5.2")
    );
    assert_eq!(
        zai_plan
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(0)
    );

    let moonshot_api = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "moonshotai/kimi-k2.7-code")
        .unwrap();
    let kimi_plan = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "kimi-coding-plan/kimi-for-coding")
        .unwrap();
    assert_eq!(
        moonshot_api
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(950_000)
    );
    assert_eq!(
        kimi_plan
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(0)
    );
    assert_eq!(
        openai_default.recommended_effort,
        Some(ReasoningSelection::Medium)
    );

    let anthropic = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "anthropic/claude-sonnet-4-5")
        .unwrap();
    let expected_anthropic_budget = vec![ReasoningOption::BudgetTokens {
        min: Some(1024),
        max: None,
        default: 4096,
    }];
    assert_eq!(
        anthropic.reasoning_options.as_ref().unwrap(),
        &expected_anthropic_budget
    );
    assert_eq!(anthropic.max_tokens, Some(16_000));

    let anthropic_opus = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "anthropic/claude-opus-4-1")
        .unwrap();
    assert_eq!(
        anthropic_opus.reasoning_options.as_ref().unwrap(),
        &expected_anthropic_budget
    );

    let codex = catalog
        .targets
        .iter()
        .find(|target| target.model.as_str() == "openai/gpt-5.5")
        .unwrap();
    assert_eq!(
        codex.reasoning_options.as_ref().unwrap(),
        &vec![ReasoningOption::Effort(vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::XHigh,
        ])]
    );
    assert_eq!(
        codex.pricing,
        Some(ModelPricing::new(5_000_000, 30_000_000).with_cache_rates(Some(500_000), None))
    );
}

#[test]
fn home_loader_creates_disabled_local_examples_without_registering_them() {
    let home = tempfile::TempDir::new().unwrap();
    let catalog = load_catalog_from_home(home.path()).unwrap();

    let provider_example = home.path().join("providers/example-local.toml");
    let model_example = home.path().join("models/example-local.toml");
    assert!(provider_example.exists());
    assert!(model_example.exists());
    assert!(
        std::fs::read_to_string(&provider_example)
            .unwrap()
            .contains("enabled = false")
    );
    assert!(
        std::fs::read_to_string(&model_example)
            .unwrap()
            .contains("context_window = 32768")
    );

    assert!(
        catalog
            .connections()
            .iter()
            .all(|connection| connection.id.as_str() != "local-example")
    );
    assert!(
        catalog
            .resolve(
                &connection_id("local-example"),
                &model_id("local-example/example-small")
            )
            .is_err()
    );
}

#[test]
fn trusted_project_catalog_overrides_user_catalog() {
    let home = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(home.path().join("providers")).unwrap();
    std::fs::create_dir_all(home.path().join("models")).unwrap();
    std::fs::create_dir_all(project.path().join(".bonsai/providers")).unwrap();
    std::fs::create_dir_all(project.path().join(".bonsai/models")).unwrap();
    std::fs::write(
        home.path().join("providers/openai.toml"),
        r#"[[connections]]
id = "openai"
default_base_url = "https://user.example/v1"
"#,
    )
    .unwrap();
    std::fs::write(
        home.path().join("models/openai.toml"),
        r#"[[targets]]
connection = "openai"
model = "openai/gpt-5.6"
context_window = 111000
"#,
    )
    .unwrap();
    std::fs::write(
        project.path().join(".bonsai/providers/openai.toml"),
        r#"[[connections]]
id = "openai"
default_base_url = "https://project.example/v1"
"#,
    )
    .unwrap();
    std::fs::write(
        project.path().join(".bonsai/models/openai.toml"),
        r#"[[targets]]
connection = "openai"
model = "openai/gpt-5.6"
context_window = 222000
"#,
    )
    .unwrap();

    let catalog = load_catalog_from_home_and_project(home.path(), Some(project.path())).unwrap();
    let resolved = catalog
        .resolve(&connection_id("openai"), &model_id("openai/gpt-5.6"))
        .unwrap();

    assert_eq!(
        resolved.default_base_url.as_ref(),
        "https://project.example/v1"
    );
    assert_eq!(resolved.context_window, Some(222_000));
    assert_eq!(catalog.trusted_project_root(), Some(project.path()));
}

#[test]
fn restricted_catalog_loader_keeps_project_files_inert() {
    let home = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(project.path().join(".bonsai/providers")).unwrap();
    std::fs::write(
        project.path().join(".bonsai/providers/project-only.toml"),
        r#"[[connections]]
id = "project-only"
display_name = "Project Only"
auth = "optional-api-key"
transport = "openai-chat"
default_base_url = "http://localhost:11434/v1"
"#,
    )
    .unwrap();

    let catalog = load_catalog_from_home_and_project(home.path(), None).unwrap();

    assert!(catalog.connection(&connection_id("project-only")).is_none());
    assert_eq!(catalog.trusted_project_root(), None);
}

#[test]
fn live_availability_cache_roundtrips_and_records_canonical_mapping() {
    let home = tempfile::TempDir::new().unwrap();
    let catalog = load_catalog_from_home(home.path()).unwrap();
    let opencode = connection_id("opencode");

    catalog
        .write_live_availability(
            &opencode,
            LiveModelAvailability::from_remote_ids([
                "qwen3.8-max".to_string(),
                "unknown-live".to_string(),
            ]),
        )
        .unwrap();

    let path = home.path().join("cache/live-models/opencode.json");
    let content = std::fs::read_to_string(&path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(value["models"][0]["remote_model_id"], "qwen3.8-max");
    assert_eq!(value["models"][0]["model_id"], "opencode/qwen3.8-max");
    assert_eq!(value["models"][1]["remote_model_id"], "unknown-live");
    assert!(value["models"][1].get("model_id").is_none());

    let reloaded = load_catalog_from_home(home.path()).unwrap();
    assert_eq!(
        reloaded.available_models_for_connection(&opencode, Vec::new()),
        vec!["qwen3.8-max".to_string(), "unknown-live".to_string()]
    );
}

#[test]
fn live_availability_cache_json_round_trips_across_formats() {
    // Pre-metadata cache files carry only remote_model_id (+ optional
    // model_id/context_window); they must keep deserializing unchanged.
    let legacy: LiveModelAvailability = serde_json::from_str(
        r#"{"models": [{"remote_model_id": "old-entry", "context_window": 4096}]}"#,
    )
    .unwrap();
    assert_eq!(legacy.models[0].remote_model_id.as_ref(), "old-entry");
    assert_eq!(legacy.models[0].display_name, None);
    assert_eq!(legacy.models[0].output_limit, None);
    assert!(legacy.models[0].features.is_empty());
    assert!(legacy.models[0].supported_reasoning.is_empty());
    assert_eq!(legacy.models[0].recommended_reasoning, None);
    assert_eq!(legacy.models[0].reasoning_codec, None);
    assert!(!legacy.models[0].use_responses_lite);

    let enriched = LiveModelAvailability {
        models: vec![{
            let mut model = AvailableModel::with_metadata(
                "new-entry",
                Some(131_072),
                Some("New Entry".to_string()),
                vec![ModelFeature::ToolCall],
            )
            .with_output_limit(Some(65_536))
            .with_reasoning(
                vec![ReasoningSelection::Low, ReasoningSelection::Ultra],
                Some(ReasoningSelection::Ultra),
            )
            .with_reasoning_codec(ReasoningCodec::AnthropicAdaptive);
            model.use_responses_lite = true;
            model
        }],
        ..LiveModelAvailability::default()
    };
    let json = serde_json::to_string(&enriched).unwrap();
    let reloaded: LiveModelAvailability = serde_json::from_str(&json).unwrap();
    assert_eq!(reloaded, enriched);
}

#[test]
fn live_availability_fallback_context_fills_only_missing_models() {
    let availability = LiveModelAvailability {
        models: vec![
            AvailableModel::remote_with_context_window("api-sized", Some(65_536)),
            AvailableModel::remote("fallback-sized"),
        ],
        ..LiveModelAvailability::default()
    }
    .with_fallback_context_window(Some(32_768));

    assert_eq!(availability.models[0].context_window, Some(65_536));
    assert_eq!(availability.models[1].context_window, Some(32_768));
}

#[test]
fn with_reasoning_dedups_and_filters_unsupported_recommendation() {
    let model = AvailableModel::remote("m").with_reasoning(
        vec![
            ReasoningSelection::Low,
            ReasoningSelection::Low,
            ReasoningSelection::High,
        ],
        Some(ReasoningSelection::Max),
    );
    assert_eq!(
        model.supported_reasoning,
        vec![ReasoningSelection::Low, ReasoningSelection::High]
    );
    // Max is not in the supported set, so the recommendation is dropped.
    assert_eq!(model.recommended_reasoning, None);

    let model = AvailableModel::remote("m").with_reasoning(
        vec![ReasoningSelection::Low],
        Some(ReasoningSelection::Default),
    );
    assert_eq!(
        model.recommended_reasoning,
        Some(ReasoningSelection::Default)
    );
}

#[test]
fn normalize_reasoning_defers_to_static_metadata_without_live_list() {
    let unreported = AvailableModel::remote("m");
    assert_eq!(
        unreported.normalize_reasoning(ReasoningSelection::XHigh),
        None
    );

    let reported = AvailableModel::remote("m").with_reasoning(vec![ReasoningSelection::Low], None);
    assert_eq!(
        reported.normalize_reasoning(ReasoningSelection::Low),
        Some(ReasoningSelection::Low)
    );
    assert_eq!(
        reported.normalize_reasoning(ReasoningSelection::XHigh),
        Some(ReasoningSelection::Default)
    );
}

#[test]
fn target_reasoning_efforts_accept_ultra() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openai-compatible"
                    display_name = "OpenAI Compatible"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "openai-compatible"
                    model = "openai/apex"

                    [[targets.reasoning_options]]
                    type = "effort"
                    values = ["high", "ultra"]
                "#,
        )],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let resolved = catalog
        .resolve(
            &connection_id("openai-compatible"),
            &model_id("openai/apex"),
        )
        .unwrap();
    assert!(
        resolved
            .reasoning_selections()
            .contains(&ReasoningSelection::Ultra)
    );
}

#[test]
fn models_dev_drift_lines_flag_mismatches_and_respect_pinned() {
    let models_dev = parse_models_dev_catalog(
        "models-dev.json",
        r#"
            {
              "openai": {
                "models": {
                  "gpt-5": {
                    "id": "gpt-5",
                    "limit": { "context": 400000, "output": 128000 },
                    "cost": { "input": 1.25, "output": 10 }
                  }
                }
              }
            }
            "#,
    )
    .unwrap();
    let models_dev_model = models_dev.model(&model_id("openai/gpt-5")).unwrap();
    let spec = load_catalog_sources(
            &[source(
                "connections.toml",
                r#"
                    [[connections]]
                    id = "openai-compatible"
                    display_name = "OpenAI Compatible"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                "#,
            )],
            &[source(
                "targets.toml",
                r#"
                    [[targets]]
                    connection = "openai-compatible"
                    model = "openai/gpt-5"
                    context_window = 200000
                    output_limit = 128000
                    pricing = { input_micros_per_million = 1250000, output_micros_per_million = 10000000 }

                    [[targets]]
                    connection = "openai-compatible"
                    model = "openai/pinned-gpt-5"
                    metadata_model = "openai/gpt-5"
                    pinned = true
                    context_window = 200000
                "#,
            )],
        )
        .unwrap();

    let drifting = spec
        .targets
        .iter()
        .find(|target| target.model.model() == "gpt-5")
        .unwrap();
    let lines = models_dev_drift_lines(drifting, models_dev_model);
    // Context drifts; output and pricing agree.
    assert_eq!(lines, vec!["context_window 200000 vs models.dev 400000"]);

    let pinned = spec
        .targets
        .iter()
        .find(|target| target.model.model() == "pinned-gpt-5")
        .unwrap();
    assert!(models_dev_drift_lines(pinned, models_dev_model).is_empty());
}

/// The builtin catalog is checked against a models.dev snapshot the caller
/// supplies through `BONSAI_MODELS_DEV_SNAPSHOT`, so the upkeep ritual
/// (`curl -sSL https://models.dev/api.json -o /tmp/models-dev.json` then
/// `BONSAI_MODELS_DEV_SNAPSHOT=/tmp/models-dev.json cargo test
/// builtin_catalog_has_no_unpinned_models_dev_drift`) catches new drift
/// without pinning a multi-megabyte fixture in the repo or reaching the
/// network from CI. Every flagged line is either a TOML value to correct or
/// a field to add to `pinned_fields` with the reason it is deliberate.
#[test]
fn builtin_catalog_has_no_unpinned_models_dev_drift() {
    let Ok(snapshot) = std::env::var("BONSAI_MODELS_DEV_SNAPSHOT") else {
        return;
    };
    let content = std::fs::read_to_string(&snapshot)
        .unwrap_or_else(|err| panic!("cannot read models.dev snapshot {snapshot}: {err}"));
    let models_dev = parse_models_dev_catalog(&snapshot, &content).unwrap();
    assert!(
        !models_dev.is_empty(),
        "models.dev snapshot {snapshot} parsed to zero models"
    );

    let spec = load_builtin_catalog().unwrap();
    let mut drift = Vec::new();
    for target in &spec.targets {
        let metadata_id = target.metadata_model.as_ref().unwrap_or(&target.model);
        let Some(models_dev_model) = models_dev.model(metadata_id) else {
            continue;
        };
        for line in models_dev_drift_lines(target, models_dev_model) {
            drift.push(format!("{}: {line}", target.model));
        }
    }

    assert!(
        drift.is_empty(),
        "builtin catalog drifts from models.dev ({} lines):\n{}",
        drift.len(),
        drift.join("\n")
    );
}

#[test]
fn models_dev_refresh_notice_is_actionable_and_clears_on_success() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    catalog.record_models_dev_refresh_failure(&CatalogError::ModelsDevHttpStatus {
        url: "https://models.example/catalog.json".to_string(),
        status: 503,
    });

    let notice = catalog
        .models_dev_refresh_notice()
        .expect("refresh failure should be visible");
    assert!(notice.contains("HTTP 503"));
    assert!(notice.contains("using cached model metadata"));
    assert!(notice.contains("/refresh"));
    assert!(!notice.contains("models.example"));

    catalog.replace_models_dev_metadata(ModelsDevCatalog::default());
    assert!(catalog.models_dev_refresh_notice().is_none());
}

#[test]
fn builtin_resolver_resolves_exact_targets() {
    struct EquivalenceCase {
        connection_id: &'static str,
        model_id: &'static str,
        remote_model: &'static str,
    }

    let catalog = ModelCatalog::load_builtin().unwrap();
    assert_eq!(catalog.list_resolved_models().unwrap().len(), 267);

    let cases = [
        EquivalenceCase {
            connection_id: "anthropic",
            model_id: "anthropic/claude-sonnet-4-5",
            remote_model: "claude-sonnet-4-5",
        },
        EquivalenceCase {
            connection_id: "anthropic",
            model_id: "anthropic/claude-opus-4-1",
            remote_model: "claude-opus-4-1",
        },
        EquivalenceCase {
            connection_id: "anthropic",
            model_id: "anthropic/claude-opus-5",
            remote_model: "claude-opus-5",
        },
        EquivalenceCase {
            connection_id: "anthropic",
            model_id: "anthropic/claude-haiku-4-5",
            remote_model: "claude-haiku-4-5",
        },
        EquivalenceCase {
            connection_id: "codex",
            model_id: "openai/gpt-5.5",
            remote_model: "gpt-5.5",
        },
        EquivalenceCase {
            connection_id: "codex",
            model_id: "openai/gpt-5.4",
            remote_model: "gpt-5.4",
        },
        EquivalenceCase {
            connection_id: "codex",
            model_id: "openai/gpt-5.4-mini",
            remote_model: "gpt-5.4-mini",
        },
        EquivalenceCase {
            connection_id: "minimax-coding-plan",
            model_id: "minimax-coding-plan/MiniMax-M4",
            remote_model: "MiniMax-M4",
        },
        EquivalenceCase {
            connection_id: "minimax-coding-plan",
            model_id: "minimax-coding-plan/MiniMax-M3.1-Flash",
            remote_model: "MiniMax-M3.1-Flash",
        },
        EquivalenceCase {
            connection_id: "minimax",
            model_id: "minimax/MiniMax-M3",
            remote_model: "MiniMax-M3",
        },
        EquivalenceCase {
            connection_id: "zai",
            model_id: "zai/glm-5.2",
            remote_model: "glm-5.2",
        },
        EquivalenceCase {
            connection_id: "zai-coding-plan",
            model_id: "zai-coding-plan/glm-5.2",
            remote_model: "glm-5.2",
        },
        EquivalenceCase {
            connection_id: "moonshotai",
            model_id: "moonshotai/kimi-k2.7-code",
            remote_model: "kimi-k2.7-code",
        },
        EquivalenceCase {
            connection_id: "kimi-coding-plan",
            model_id: "kimi-coding-plan/kimi-for-coding",
            remote_model: "kimi-for-coding",
        },
        EquivalenceCase {
            connection_id: "openrouter",
            model_id: "openrouter/gpt-5.2",
            remote_model: "openai/gpt-5.2",
        },
        EquivalenceCase {
            connection_id: "opencode",
            model_id: "opencode/qwen3.8-max",
            remote_model: "qwen3.8-max",
        },
        EquivalenceCase {
            connection_id: "opencode",
            model_id: "opencode/glm-5.2",
            remote_model: "glm-5.2",
        },
        EquivalenceCase {
            connection_id: "opencode",
            model_id: "opencode/minimax-m3",
            remote_model: "minimax-m3",
        },
        EquivalenceCase {
            connection_id: "opencode",
            model_id: "opencode/deepseek-v4.1-flash",
            remote_model: "deepseek-v4.1-flash",
        },
    ];

    for case in cases {
        let resolved = catalog
            .resolve(&connection_id(case.connection_id), &model_id(case.model_id))
            .unwrap();
        let label = format!("{}:{}", case.connection_id, case.model_id);

        assert_eq!(
            resolved.remote_model_id.as_ref(),
            case.remote_model,
            "{label}"
        );
    }
}

#[test]
fn resolver_applies_connection_defaults_and_remote_model_fallback() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "local-openai"
                    display_name = "Local OpenAI"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "tiktoken"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "local-openai"
                    model = "local/qwen3-coder"
                "#,
        )],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);

    let resolved = catalog
        .resolve(
            &connection_id("local-openai"),
            &model_id("local/qwen3-coder"),
        )
        .unwrap();

    assert_eq!(resolved.remote_model_id.as_ref(), "qwen3-coder");
    assert_eq!(resolved.transport, TransportProtocol::OpenAiChat);
    assert_eq!(resolved.reasoning_codec, ReasoningCodec::OpenAiCompatible);
    assert_eq!(resolved.endpoint_path.as_deref(), Some("chat/completions"));
    assert_eq!(resolved.context_window, None);
    assert_eq!(resolved.token_counter, Some(TokenCounterKind::Tiktoken));
    assert!(resolved.reasoning_options.is_empty());
    assert_eq!(resolved.source, ModelSource::BuiltIn);
}

#[test]
fn builtin_catalog_resolves_current_kimi_k3_contracts() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let expected_efforts = vec![ReasoningOption::Effort(vec![
        ReasoningEffort::Low,
        ReasoningEffort::High,
        ReasoningEffort::Max,
    ])];

    let moonshot = catalog
        .resolve(
            &connection_id("moonshotai"),
            &model_id("moonshotai/kimi-k3"),
        )
        .unwrap();
    assert_eq!(moonshot.remote_model_id.as_ref(), "kimi-k3");
    assert_eq!(moonshot.context_window, Some(1_048_576));
    assert_eq!(moonshot.output_limit, Some(1_048_576));
    assert_eq!(moonshot.reasoning_options, expected_efforts);
    assert!(moonshot.features.contains(&ModelFeature::ToolCall));
    assert!(moonshot.features.contains(&ModelFeature::Attachment));

    for (model, remote, context) in [
        ("kimi-coding-plan/k3", "k3", 1_048_576),
        ("kimi-coding-plan/k3-256k", "k3-256k", 262_144),
    ] {
        let resolved = catalog
            .resolve(&connection_id("kimi-coding-plan"), &model_id(model))
            .unwrap();
        assert_eq!(resolved.remote_model_id.as_ref(), remote);
        assert_eq!(resolved.context_window, Some(context));
        assert_eq!(resolved.output_limit, Some(131_072));
        assert_eq!(resolved.reasoning_options, expected_efforts);
        let pricing = resolved.pricing.expect("subscription pricing");
        assert_eq!(pricing.input_micros_per_million, 0);
        assert_eq!(pricing.output_micros_per_million, 0);
    }
}

#[test]
fn builtin_catalog_resolves_current_minimax_contracts() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let expected_efforts = vec![ReasoningOption::Effort(vec![
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::XHigh,
        ReasoningEffort::Max,
    ])];

    for connection in ["minimax", "minimax-coding-plan"] {
        for (model, output_limit, input_price, output_price, cache_price) in [
            ("MiniMax-M4", 262_144, 800_000, 3_100_000, 50_000),
            ("MiniMax-M3.1-Flash", 524_288, 150_000, 600_000, 15_000),
        ] {
            let resolved = catalog
                .resolve_connection_model(&connection_id(connection), model)
                .unwrap();
            assert_eq!(resolved.remote_model_id.as_ref(), model);
            assert_eq!(resolved.context_window, Some(1_000_000));
            assert_eq!(resolved.output_limit, Some(output_limit));
            assert_eq!(resolved.reasoning_codec, ReasoningCodec::AnthropicAdaptive);
            assert_eq!(resolved.reasoning_options, expected_efforts);
            assert!(resolved.features.contains(&ModelFeature::ToolCall));
            assert!(resolved.features.contains(&ModelFeature::Attachment));
            let pricing = resolved.pricing.expect("MiniMax pricing");
            if connection == "minimax-coding-plan" {
                assert_eq!(pricing.input_micros_per_million, 0);
                assert_eq!(pricing.output_micros_per_million, 0);
                assert_eq!(pricing.cache_read_micros_per_million, Some(0));
            } else {
                assert_eq!(pricing.input_micros_per_million, input_price);
                assert_eq!(pricing.output_micros_per_million, output_price);
                assert_eq!(pricing.cache_read_micros_per_million, Some(cache_price));
            }
        }
    }

    let m3 = catalog
        .resolve_connection_model(&connection_id("minimax"), "MiniMax-M3")
        .unwrap();
    assert_eq!(m3.context_window, Some(512_000));
    assert_eq!(m3.output_limit, Some(524_288));
    assert_eq!(m3.reasoning_options, vec![ReasoningOption::Toggle]);
}

#[test]
fn builtin_minimax_lineups_omit_retired_models_and_plan_aliases() {
    let catalog = load_builtin_catalog().unwrap();
    for (connection, expected) in [
        (
            "minimax",
            vec!["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"],
        ),
        (
            "minimax-coding-plan",
            vec!["MiniMax-M4", "MiniMax-M3.1-Flash"],
        ),
    ] {
        let targets = catalog
            .targets
            .iter()
            .filter(|target| target.connection.as_str() == connection);
        let models = targets
            .clone()
            .map(|target| target.remote_model.as_deref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(models, expected, "{connection}");
        let defaults = targets
            .filter(|target| target.is_default)
            .map(|target| target.remote_model.as_deref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(defaults, ["MiniMax-M4"], "{connection}");
    }
}

#[test]
fn current_always_thinking_models_do_not_offer_a_rejected_off_control() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    for (connection, model, codec) in [
        (
            "anthropic",
            "claude-sonnet-5-5",
            ReasoningCodec::AnthropicAdaptive,
        ),
        ("minimax", "MiniMax-M4", ReasoningCodec::AnthropicAdaptive),
        (
            "minimax-coding-plan",
            "MiniMax-M4",
            ReasoningCodec::AnthropicAdaptive,
        ),
        (
            "minimax",
            "MiniMax-M3.1-Flash",
            ReasoningCodec::AnthropicAdaptive,
        ),
        (
            "minimax-coding-plan",
            "MiniMax-M3.1-Flash",
            ReasoningCodec::AnthropicAdaptive,
        ),
        (
            "moonshotai",
            "kimi-k3.1-pro",
            ReasoningCodec::OpenAiChatCompletions,
        ),
        (
            "moonshotai",
            "kimi-k3.1-pro-highspeed",
            ReasoningCodec::OpenAiChatCompletions,
        ),
        (
            "kimi-coding-plan",
            "k3.1-pro",
            ReasoningCodec::OpenAiChatCompletions,
        ),
        (
            "kimi-coding-plan",
            "k3.1-pro-highspeed",
            ReasoningCodec::OpenAiChatCompletions,
        ),
    ] {
        let resolved = catalog
            .resolve_connection_model(&connection_id(connection), model)
            .unwrap();
        assert_eq!(resolved.reasoning_codec, codec, "{connection}/{model}");
        assert!(
            resolved
                .reasoning_selections()
                .contains(&ReasoningSelection::High),
            "{connection}/{model}"
        );
        assert!(
            !resolved
                .reasoning_selections()
                .contains(&ReasoningSelection::Off),
            "{connection}/{model}"
        );
        assert!(
            resolved.features.contains(&ModelFeature::Attachment),
            "{connection}/{model}"
        );
    }
}

#[test]
fn builtin_catalog_resolves_qwen3_token_counters() {
    let catalog = ModelCatalog::load_builtin().unwrap();

    let opencode = catalog
        .resolve(
            &connection_id("opencode"),
            &model_id("opencode/qwen3.8-max"),
        )
        .unwrap();
    assert_eq!(opencode.token_counter, Some(TokenCounterKind::Qwen3));
    assert_eq!(
        opencode.prompt_cache_policy,
        PromptCachePolicy::RollingHistory,
        "IMPORTANT: OpenCode tool loops require volatile state after cached history"
    );

    let glm = catalog
        .resolve(&connection_id("opencode"), &model_id("opencode/glm-5.2"))
        .unwrap();
    assert_eq!(glm.prompt_cache_policy, PromptCachePolicy::RollingHistory);
    assert_eq!(glm.reasoning_codec, ReasoningCodec::ZaiReasoningEffort);
    assert_eq!(glm.output_limit, Some(12_000));
    assert_eq!(glm.recommended_effort, Some(ReasoningSelection::Off));
    assert!(
        glm.discouraged_efforts
            .contains(&ReasoningSelection::Default)
    );
    assert!(glm.discouraged_efforts.contains(&ReasoningSelection::Max));
    assert_eq!(
        glm.reasoning_options,
        vec![
            ReasoningOption::Toggle,
            ReasoningOption::Effort(vec![
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::XHigh,
                ReasoningEffort::Max,
            ]),
        ]
    );

    let zen = catalog
        .resolve(
            &connection_id("opencode-zen"),
            &model_id("opencode-zen/qwen3-coder"),
        )
        .unwrap();
    assert_eq!(zen.token_counter, Some(TokenCounterKind::Qwen3));
}

#[test]
fn bare_target_model_name_is_display_alias_for_remote_model() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openai-compatible"
                    display_name = "OpenAI Compatible"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                    default_base_url = "http://localhost:1234/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "heuristic"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "openai-compatible"
                    model = "Qwen"
                    remote_model = "qwen/qwen3.6-35b-a3b"
                    context_window = 131072
                "#,
        )],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let connection_id = connection_id("openai-compatible");

    let resolved = catalog
        .resolve(&connection_id, &model_id("openai-compatible/Qwen"))
        .unwrap();

    assert_eq!(resolved.model_id.as_str(), "openai-compatible/Qwen");
    assert_eq!(resolved.display_name.as_ref(), "Qwen");
    assert_eq!(resolved.remote_model_id.as_ref(), "qwen/qwen3.6-35b-a3b");
    assert_eq!(resolved.context_window, Some(131_072));
    assert_eq!(
        catalog.available_models_for_connection(&connection_id, Vec::new()),
        vec!["qwen/qwen3.6-35b-a3b".to_string()]
    );
    assert_eq!(
        catalog
            .resolve_connection_model(&connection_id, "Qwen")
            .map(|model| model.remote_model_id.to_string())
            .as_deref(),
        Some("qwen/qwen3.6-35b-a3b")
    );
}

#[test]
fn available_models_preserve_multiple_targets_for_one_live_wire_model() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openai"
                    display_name = "OpenAI"
                    auth = "api-key"
                    transport = "openai-chat"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "openai"
                    model = "openai/gpt-current"
                    remote_model = "gpt-current"
                    aliases = ["gpt-current-alias"]
                    context_window = 272000

                    [[targets]]
                    connection = "openai"
                    model = "openai/gpt-current-1m"
                    metadata_model = "openai/gpt-current"
                    remote_model = "gpt-current"
                    context_window = 1050000
                "#,
        )],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let connection_id = connection_id("openai");

    assert_eq!(
        catalog.available_models_for_connection(&connection_id, Vec::new()),
        vec![
            "gpt-current".to_string(),
            "openai/gpt-current-1m".to_string()
        ]
    );

    catalog
        .write_live_availability(
            &connection_id,
            LiveModelAvailability::from_remote_ids([
                "gpt-current-alias".to_string(),
                "gpt-current".to_string(),
                "gpt-next".to_string(),
            ]),
        )
        .unwrap();

    assert_eq!(
        catalog.available_models_for_connection(&connection_id, Vec::new()),
        vec![
            "gpt-current-alias".to_string(),
            "openai/gpt-current-1m".to_string(),
            "gpt-next".to_string()
        ]
    );
}

#[test]
fn discovered_model_without_target_resolves_via_shadow_from_models_dev() {
    // Session-23 shape: a connection that offers `kimi-k3`, no `[[targets]]`
    // block for it, but models.dev knows the model. Before shadow targets
    // this resolved to `None` → unpriced (frozen "spent") and vision-less.
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "moonshotai"
                    display_name = "Moonshot"
                    auth = "api-key"
                    transport = "openai-chat"
                    default_base_url = "https://api.moonshot.ai/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "heuristic"
                "#,
        )],
        &[],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "test",
            r#"{
                    "moonshotai": {
                        "models": {
                            "kimi-k3": {
                                "id": "kimi-k3",
                                "name": "Kimi K3",
                                "tool_call": true,
                                "reasoning": true,
                                "attachment": true,
                                "modalities": { "input": ["text", "image"], "output": ["text"] },
                                "cost": { "input": 3, "output": 15, "cache_read": 0.3 },
                                "limit": { "context": 1048576, "output": 131072 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("moonshotai");

    let resolved = catalog
        .resolve_connection_model(&connection, "kimi-k3")
        .expect("discovered model resolves through a shadow target");

    assert_eq!(resolved.source, ModelSource::Discovered);
    assert_eq!(resolved.model_id.as_str(), "moonshotai/kimi-k3");
    assert_eq!(resolved.remote_model_id.as_ref(), "kimi-k3");
    // Pricing now flows from models.dev — the fix for the frozen counter.
    assert!(
        resolved.pricing.is_some(),
        "shadow target must carry models.dev pricing"
    );
    // Vision now flows from models.dev modalities — the fix for lost images.
    assert!(
        resolved.features.contains(&ModelFeature::Attachment),
        "shadow target must carry the model's vision capability"
    );
    assert_eq!(resolved.context_window, Some(1_048_576));

    // A model neither offered live nor known to models.dev stays `None` —
    // shadow resolution never fabricates a target for a typo'd name.
    assert!(
        catalog
            .resolve_connection_model(&connection, "kimi-k9-typo")
            .is_none()
    );
}

/// `/model` saves the canonical name. Looking that up again has to lead back to
/// the name the server lists, or every request asks for an unknown model.
#[test]
fn a_saved_listed_model_keeps_the_name_the_server_knows() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "lan"
                    display_name = "LAN"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                    default_base_url = "http://127.0.0.1:11434/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "heuristic"
                "#,
        )],
        &[],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("lan");
    let listed = |name| AvailableModel::with_metadata(name, Some(32_000), None, Vec::new());
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: ["qwen3:8b", "org/model", "lan/own"].map(listed).into(),
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    for name in ["qwen3:8b", "org/model", "lan/own"] {
        let picked = catalog.resolve_connection_model(&connection, name).unwrap();
        assert_eq!(picked.remote_model_id.as_ref(), name);
        let saved = picked.model_id.to_string();
        let reloaded = catalog
            .resolve_connection_model(&connection, &saved)
            .unwrap_or_else(|| panic!("{saved} no longer resolves"));
        assert_eq!(reloaded.remote_model_id.as_ref(), name);
        assert_eq!(reloaded.context_window, Some(32_000));
    }
    assert!(
        catalog
            .resolve_connection_model(&connection, "other/qwen3:8b")
            .is_none(),
        "another provider's model is not this one"
    );
}

#[test]
fn local_endpoint_shadow_ignores_public_catalog_metadata() {
    // A LAN server that serves a model sharing a public model's name must
    // take its window from the server: a models.dev row for `qwen3-8-27b`
    // (262k) says nothing about what this box actually loaded.
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "lan"
                    display_name = "LAN"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                    default_base_url = "http://192.168.50.123:8888/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "heuristic"
                "#,
        )],
        &[],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "test",
            r#"{
                    "lan": {
                        "models": {
                            "qwen3-8-27b": {
                                "id": "qwen3-8-27b",
                                "name": "Qwen3.8 27B",
                                "limit": { "context": 262144, "output": 32768 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("lan");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: vec![AvailableModel::with_metadata(
                    "qwen/qwen3.8-27b",
                    Some(60_032),
                    None,
                    Vec::new(),
                )],
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    let resolved = catalog
        .resolve_connection_model(&connection, "qwen/qwen3.8-27b")
        .expect("a live LAN model resolves through a shadow target");

    assert_eq!(
        resolved.context_window,
        Some(60_032),
        "the served window wins over a public row with the same name"
    );
    assert_eq!(
        resolved.metadata_sources.context_window,
        Some(ModelMetadataSource::Provider)
    );
    assert!(
        resolved.pricing.is_none(),
        "a self-hosted model is not billed at a public catalog's rates"
    );
}

#[test]
fn discovered_model_uses_connection_models_dev_namespace() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "opencode"
                    display_name = "OpenCode Go"
                    auth = "api-key"
                    transport = "openai-chat"
                    models_dev_provider = "opencode-go"
                    default_base_url = "https://opencode.ai/zen/go/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "qwen3"

                    [[connections]]
                    id = "opencode-zen"
                    display_name = "OpenCode Zen"
                    auth = "api-key"
                    transport = "openai-chat"
                    models_dev_provider = "opencode"
                    default_base_url = "https://opencode.ai/zen/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "tiktoken"
                "#,
        )],
        &[],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "test",
            r#"{
                    "opencode-go": {
                        "models": {
                            "hy3": {
                                "id": "hy3",
                                "name": "Hy3",
                                "tool_call": true,
                                "reasoning": true,
                                "structured_output": true,
                                "cost": {
                                    "input": 0.14,
                                    "output": 0.58,
                                    "cache_read": 0.035
                                },
                                "limit": { "context": 262144, "output": 65536 }
                            }
                        }
                    },
                    "opencode": {
                        "models": {
                            "future-zen": {
                                "id": "future-zen",
                                "name": "Future Zen",
                                "tool_call": true,
                                "reasoning": true,
                                "attachment": true,
                                "cost": {
                                    "input": 0.3,
                                    "output": 2.5,
                                    "cache_read": 0.03
                                },
                                "limit": { "context": 1048576, "output": 65536 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("opencode");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability::from_remote_ids(["hy3".to_string(), "hy3-preview".to_string()]),
        )
        .unwrap();

    let hy3 = catalog
        .resolve_connection_model(&connection, "hy3")
        .expect("remapped models.dev shadow resolves");
    assert_eq!(hy3.source, ModelSource::Discovered);
    assert!(!hy3.unverified);
    assert_eq!(hy3.model_id.as_str(), "opencode/hy3");
    assert_eq!(hy3.context_window, Some(262_144));
    assert_eq!(hy3.output_limit, Some(65_536));
    assert_eq!(
        hy3.pricing
            .expect("models.dev pricing")
            .input_micros_per_million,
        140_000
    );
    assert!(hy3.features.contains(&ModelFeature::ToolCall));
    assert!(hy3.features.contains(&ModelFeature::StructuredOutput));

    let preview = catalog
        .resolve_connection_model(&connection, "hy3-preview")
        .expect("live-only model remains selectable as an unverified shadow");
    assert_eq!(preview.source, ModelSource::Discovered);
    assert!(preview.unverified);
    assert!(preview.pricing.is_none());
    assert!(preview.context_window.is_none());

    let zen = connection_id("opencode-zen");
    catalog
        .write_live_availability(
            &zen,
            LiveModelAvailability::from_remote_ids(["future-zen".to_string()]),
        )
        .unwrap();
    let future_zen = catalog
        .resolve_connection_model(&zen, "future-zen")
        .expect("new Zen models resolve against the opencode namespace");
    assert!(!future_zen.unverified);
    assert_eq!(future_zen.model_id.as_str(), "opencode-zen/future-zen");
    assert_eq!(future_zen.context_window, Some(1_048_576));
    assert_eq!(future_zen.output_limit, Some(65_536));
    assert_eq!(
        future_zen.pricing.unwrap().input_micros_per_million,
        300_000
    );
    assert!(future_zen.features.contains(&ModelFeature::Attachment));
}

#[test]
fn qwen_discovery_preserves_exact_snapshot_and_cross_route_metadata() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "qwencloud"
                    display_name = "Qwen Cloud API"
                    auth = "api-key"
                    transport = "openai-chat"
                    models_dev_provider = "alibaba"
                    reasoning_codec = "kimi-thinking"
                    default_base_url = "https://dashscope.example/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "qwen3"
                "#,
        )],
        &[],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "test",
            r#"{
                    "alibaba": {
                        "models": {
                            "qwen3.6-plus": {
                                "id": "qwen3.6-plus",
                                "name": "Qwen3.6 Plus",
                                "reasoning": true,
                                "reasoning_options": [{"type": "toggle"}],
                                "tool_call": true,
                                "attachment": true,
                                "modalities": {
                                    "input": ["text", "image"],
                                    "output": ["text"]
                                },
                                "cost": {"input": 0.5, "output": 2},
                                "limit": {"context": 1000000, "output": 65536}
                            },
                            "qwen3.7-max": {
                                "id": "qwen3.7-max",
                                "name": "Qwen3.7 Max",
                                "reasoning": true,
                                "reasoning_options": [{"type": "toggle"}],
                                "tool_call": true,
                                "cost": {"input": 2.5, "output": 7.5},
                                "limit": {"context": 1000000, "output": 65536}
                            }
                        }
                    },
                    "alibaba-token-plan": {
                        "models": {
                            "qwen3.8-max": {
                                "id": "qwen3.8-max",
                                "name": "Qwen3.8 Max",
                                "reasoning": true,
                                "reasoning_options": [{"type": "toggle"}],
                                "tool_call": true,
                                "attachment": true,
                                "modalities": {
                                    "input": ["text", "image"],
                                    "output": ["text"]
                                },
                                "cost": {"input": 0, "output": 0},
                                "limit": {"context": 1000000, "output": 131072}
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("qwencloud");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability::from_remote_ids([
                "qwen3.6-plus".to_string(),
                "qwen3.6-plus-2026-04-02".to_string(),
                "qwen3.7-max-preview".to_string(),
                "qwen3.8-max".to_string(),
                "unknown-qwen".to_string(),
            ]),
        )
        .unwrap();

    let exact = catalog
        .resolve_connection_model(&connection, "qwen3.6-plus")
        .expect("exact Qwen metadata resolves");
    assert!(!exact.unverified);
    assert_eq!(exact.context_window, Some(1_000_000));
    assert_eq!(exact.output_limit, Some(65_536));
    assert_eq!(
        exact
            .pricing
            .expect("same-route models.dev pricing")
            .input_micros_per_million,
        500_000
    );
    assert_eq!(exact.reasoning_codec, ReasoningCodec::KimiThinking);
    assert!(exact.features.contains(&ModelFeature::Attachment));

    let snapshot = catalog
        .resolve_connection_model(&connection, "qwen3.6-plus-2026-04-02")
        .expect("dated Qwen alias resolves through its base model");
    assert!(snapshot.unverified);
    assert_eq!(snapshot.display_name.as_ref(), "qwen3.6-plus-2026-04-02");
    assert_eq!(snapshot.context_window, Some(1_000_000));
    assert_eq!(snapshot.output_limit, Some(65_536));
    assert!(snapshot.pricing.is_some());
    assert_eq!(
        snapshot.reasoning_selections(),
        vec![ReasoningSelection::Default]
    );

    let preview = catalog
        .resolve_connection_model(&connection, "qwen3.7-max-preview")
        .expect("Qwen preview resolves through its documented base model");
    assert!(preview.unverified);
    assert_eq!(preview.display_name.as_ref(), "qwen3.7-max-preview");
    assert_eq!(preview.context_window, Some(1_000_000));
    assert_eq!(preview.output_limit, Some(65_536));
    assert!(preview.pricing.is_some());
    assert_eq!(
        preview.reasoning_selections(),
        vec![ReasoningSelection::Default]
    );

    let cross_route = catalog
        .resolve_connection_model(&connection, "qwen3.8-max")
        .expect("structural metadata resolves across routes");
    assert!(cross_route.unverified);
    assert_eq!(cross_route.context_window, Some(1_000_000));
    assert_eq!(cross_route.output_limit, Some(131_072));
    assert!(cross_route.features.contains(&ModelFeature::Attachment));
    assert!(cross_route.pricing.is_none());
    assert_eq!(
        cross_route.reasoning_selections(),
        vec![ReasoningSelection::Default]
    );

    let availability = catalog.live_availability_snapshot();
    let models = &availability
        .iter()
        .find(|(id, _)| id == &connection)
        .expect("Qwen availability snapshot")
        .1
        .models;
    for remote_model_id in [
        "qwen3.6-plus",
        "qwen3.6-plus-2026-04-02",
        "qwen3.7-max-preview",
        "qwen3.8-max",
    ] {
        let model = models
            .iter()
            .find(|model| model.remote_model_id.as_ref() == remote_model_id)
            .expect("matched live Qwen model");
        let expected_model_id = format!("qwencloud/{remote_model_id}");
        assert_eq!(
            model.model_id.as_ref().map(ModelId::as_str),
            Some(expected_model_id.as_str())
        );
    }
    assert!(
        models
            .iter()
            .find(|model| model.remote_model_id.as_ref() == "unknown-qwen")
            .expect("unknown live Qwen model")
            .model_id
            .is_none()
    );
}

#[test]
fn refreshed_metadata_overrides_unpinned_offline_fallbacks() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "opencode"
                    display_name = "OpenCode Go"
                    auth = "api-key"
                    transport = "openai-chat"
                "#,
        )],
        &[source(
            "opencode.toml",
            r#"
                    [[targets]]
                    connection = "opencode"
                    model = "opencode/qwen"
                    metadata_model = "opencode-go/qwen"
                    remote_model = "qwen"
                    display_name = "Bundled Qwen"
                    context_window = 100000
                    output_limit = 10000
                    features = ["tool-call"]
                    pricing = {
                        input_micros_per_million = 1000000,
                        output_micros_per_million = 2000000
                    }

                    [[targets.reasoning_options]]
                    type = "effort"
                    values = ["low"]
                "#,
        )],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "old",
            r#"{
                    "opencode-go": {
                        "models": {
                            "qwen": {
                                "id": "qwen",
                                "name": "Current Qwen",
                                "reasoning": true,
                                "reasoning_options": [
                                    { "type": "effort", "values": ["medium", "high"] }
                                ],
                                "cost": { "input": 1.5, "output": 3 },
                                "limit": { "context": 200000, "output": 20000 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("opencode");
    let model = model_id("opencode/qwen");

    let old = catalog.resolve(&connection, &model).unwrap();
    assert_eq!(old.context_window, Some(200_000));
    assert_eq!(old.output_limit, Some(20_000));
    assert_eq!(old.display_name.as_ref(), "Current Qwen");
    assert!(!old.features.contains(&ModelFeature::ToolCall));
    assert!(old.features.contains(&ModelFeature::Reasoning));
    assert_eq!(
        old.reasoning_options,
        vec![ReasoningOption::Effort(vec![
            ReasoningEffort::Medium,
            ReasoningEffort::High
        ])]
    );
    assert_eq!(
        old.pricing.as_ref().unwrap().input_micros_per_million,
        1_500_000
    );
    assert_eq!(
        old.metadata_sources.context_window,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert_eq!(
        old.metadata_sources.pricing,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert_eq!(
        old.metadata_sources.display_name,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert_eq!(
        old.metadata_sources.reasoning,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert_eq!(
        old.metadata_sources.features,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert!(
        !old.catalog_drift.is_empty(),
        "the refreshed value wins, but offline-fallback drift remains visible"
    );

    catalog.replace_models_dev_metadata(
        parse_models_dev_catalog(
            "new",
            r#"{
                    "opencode-go": {
                        "models": {
                            "qwen": {
                                "id": "qwen",
                                "name": "Refreshed Qwen",
                                "reasoning": true,
                                "reasoning_options": [
                                    { "type": "effort", "values": ["high", "max"] }
                                ],
                                "cost": { "input": 2.5, "output": 5 },
                                "limit": { "context": 300000, "output": 30000 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let refreshed = catalog.resolve(&connection, &model).unwrap();
    assert_eq!(refreshed.context_window, Some(300_000));
    assert_eq!(refreshed.output_limit, Some(30_000));
    assert_eq!(refreshed.display_name.as_ref(), "Refreshed Qwen");
    assert_eq!(
        refreshed.reasoning_options,
        vec![ReasoningOption::Effort(vec![
            ReasoningEffort::High,
            ReasoningEffort::Max
        ])]
    );
    assert_eq!(
        refreshed.pricing.as_ref().unwrap().input_micros_per_million,
        2_500_000
    );
    assert_eq!(
        refreshed.metadata_sources.pricing,
        Some(ModelMetadataSource::ModelsDev)
    );
}

#[test]
fn pinned_metadata_remains_authoritative_over_refresh_sources() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "opencode"
                    display_name = "OpenCode Go"
                    auth = "api-key"
                    transport = "openai-chat"
                "#,
        )],
        &[source(
            "opencode.toml",
            r#"
                    [[targets]]
                    connection = "opencode"
                    model = "opencode/pinned"
                    metadata_model = "opencode-go/pinned"
                    remote_model = "pinned"
                    display_name = "Pinned"
                    pinned = true
                    context_window = 100000
                    output_limit = 10000
                    pricing = {
                        input_micros_per_million = 1000000,
                        output_micros_per_million = 2000000
                    }

                    [[targets.reasoning_options]]
                    type = "effort"
                    values = ["low"]
                "#,
        )],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "models-dev",
            r#"{
                    "opencode-go": {
                        "models": {
                            "pinned": {
                                "id": "pinned",
                                "name": "Models.dev",
                                "reasoning": true,
                                "reasoning_options": [
                                    { "type": "effort", "values": ["high"] }
                                ],
                                "cost": { "input": 3, "output": 4 },
                                "limit": { "context": 300000, "output": 30000 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("opencode");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: vec![
                    AvailableModel::with_metadata(
                        "pinned",
                        Some(400_000),
                        Some("Provider".to_string()),
                        vec![ModelFeature::Attachment],
                    )
                    .with_pricing_schedule(
                        Some(ModelPricing::new(5_000_000, 6_000_000)),
                        Vec::new(),
                    )
                    .with_reasoning(vec![ReasoningSelection::Max], Some(ReasoningSelection::Max)),
                ],
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    let resolved = catalog
        .resolve(&connection, &model_id("opencode/pinned"))
        .unwrap();
    assert_eq!(resolved.display_name.as_ref(), "Pinned");
    assert_eq!(resolved.context_window, Some(100_000));
    assert_eq!(resolved.output_limit, Some(10_000));
    assert_eq!(
        resolved.pricing.unwrap().input_micros_per_million,
        1_000_000
    );
    assert_eq!(
        resolved.reasoning_options,
        vec![ReasoningOption::Effort(vec![ReasoningEffort::Low])]
    );
    assert_eq!(
        resolved.metadata_sources.context_window,
        Some(ModelMetadataSource::Catalog)
    );
    assert_eq!(
        resolved.metadata_sources.reasoning,
        Some(ModelMetadataSource::Catalog)
    );
    assert!(resolved.catalog_drift.is_empty());
}

#[test]
fn field_pins_preserve_caps_without_freezing_refreshed_prices() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "codex"
                    display_name = "Codex"
                    auth = "codex-cache"
                    transport = "codex-responses"
                "#,
        )],
        &[source(
            "codex.toml",
            r#"
                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-test"
                    remote_model = "gpt-test"
                    pinned_fields = ["context-window"]
                    context_window = 272000
                    output_limit = 10000
                    pricing = {
                        input_micros_per_million = 1000000,
                        output_micros_per_million = 2000000
                    }
                "#,
        )],
    )
    .unwrap()
    .with_models_dev(
        parse_models_dev_catalog(
            "models-dev",
            r#"{
                    "openai": {
                        "models": {
                            "gpt-test": {
                                "id": "gpt-test",
                                "cost": { "input": 3, "output": 4 },
                                "limit": { "context": 1050000, "output": 30000 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("codex");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: vec![AvailableModel::with_metadata(
                    "gpt-test",
                    Some(400_000),
                    None,
                    Vec::new(),
                )],
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    let resolved = catalog
        .resolve(&connection, &model_id("openai/gpt-test"))
        .unwrap();
    assert_eq!(resolved.context_window, Some(272_000));
    assert_eq!(resolved.output_limit, Some(30_000));
    assert_eq!(
        resolved.pricing.unwrap().input_micros_per_million,
        3_000_000
    );
    assert_eq!(
        resolved.metadata_sources.context_window,
        Some(ModelMetadataSource::Catalog)
    );
    assert_eq!(
        resolved.metadata_sources.pricing,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert_eq!(
        resolved.catalog_drift,
        vec![
            "output_limit 10000 vs models.dev 30000",
            "pricing differs from models.dev"
        ]
    );
}

#[test]
fn shadow_target_uses_live_gateway_pricing_when_models_dev_is_silent() {
    // Gateway (OpenRouter-class) model with no target and no models.dev row,
    // but the live listing published a price — step 5's path.
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openrouter"
                    display_name = "OpenRouter"
                    auth = "api-key"
                    transport = "openai-chat"
                    default_base_url = "https://openrouter.ai/api/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "heuristic"
                "#,
        )],
        &[],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("openrouter");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: vec![
                    AvailableModel::with_metadata(
                        "poolside/laguna-m.1",
                        None,
                        None,
                        vec![ModelFeature::ToolCall],
                    )
                    .with_token_counter(Some(TokenCounterKind::Heuristic))
                    .with_pricing_schedule(
                        Some(ModelPricing::new(1_000_000, 2_000_000)),
                        vec![ModelPricingTier {
                            minimum_input_tokens: 250_001,
                            pricing: ModelPricing::new(2_000_000, 3_000_000),
                        }],
                    ),
                ],
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    let resolved = catalog
        .resolve_connection_model(&connection, "poolside/laguna-m.1")
        .expect("discovered gateway model resolves via shadow");

    assert_eq!(resolved.source, ModelSource::Discovered);
    let pricing = resolved
        .pricing
        .expect("live gateway pricing flows through the shadow target");
    assert_eq!(pricing.input_micros_per_million, 1_000_000);
    assert_eq!(pricing.output_micros_per_million, 2_000_000);
    assert_eq!(resolved.token_counter, Some(TokenCounterKind::Heuristic));
    assert_eq!(
        resolved
            .pricing_schedule
            .as_ref()
            .expect("live price tiers remain available at runtime")
            .pricing_for_prompt_tokens(250_001),
        ModelPricing::new(2_000_000, 3_000_000)
    );
    assert_eq!(
        resolved.metadata_sources.pricing,
        Some(ModelMetadataSource::Provider)
    );
}

#[test]
fn openrouter_shadow_targets_apply_family_cache_policy_and_live_codec() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openrouter"
                    display_name = "OpenRouter"
                    auth = "api-key"
                    transport = "openai-chat"
                    default_base_url = "https://openrouter.ai/api/v1"
                    default_endpoint_path = "chat/completions"
                    default_token_counter = "heuristic"
                    prompt_cache = true
                    prompt_cache_policy = "rolling-history"
                    reasoning_codec = "open-router"
                "#,
        )],
        &[],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("openrouter");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: vec![
                    AvailableModel::with_metadata(
                        "anthropic/claude-future",
                        Some(1_000_000),
                        None,
                        vec![ModelFeature::ToolCall, ModelFeature::Reasoning],
                    )
                    .with_reasoning(
                        vec![ReasoningSelection::Off, ReasoningSelection::High],
                        Some(ReasoningSelection::High),
                    )
                    .with_reasoning_codec(ReasoningCodec::OpenRouter)
                    .with_token_counter(Some(TokenCounterKind::Heuristic)),
                    AvailableModel::with_metadata(
                        "openai/gpt-future",
                        Some(1_000_000),
                        None,
                        vec![ModelFeature::ToolCall],
                    )
                    .with_reasoning_codec(ReasoningCodec::OpenRouter)
                    .with_token_counter(Some(TokenCounterKind::Tiktoken)),
                ],
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    let claude = catalog
        .resolve_connection_model(&connection, "anthropic/claude-future")
        .expect("discovered Anthropic route resolves");
    assert_eq!(
        claude.prompt_cache_policy,
        PromptCachePolicy::OpenRouterAnthropic
    );
    assert_eq!(claude.reasoning_codec, ReasoningCodec::OpenRouter);
    assert_eq!(claude.token_counter, Some(TokenCounterKind::Heuristic));

    let gpt = catalog
        .resolve_connection_model(&connection, "openai/gpt-future")
        .expect("discovered OpenAI route resolves");
    assert_eq!(gpt.prompt_cache_policy, PromptCachePolicy::RollingHistory);
    assert_eq!(gpt.reasoning_codec, ReasoningCodec::OpenRouter);
    assert_eq!(gpt.token_counter, Some(TokenCounterKind::Tiktoken));
}

#[test]
fn shadow_target_uses_live_output_limit_and_reasoning_codec() {
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "anthropic"
                    display_name = "Anthropic API"
                    auth = "api-key"
                    transport = "anthropic-messages"
                    default_base_url = "https://api.anthropic.com"
                    default_endpoint_path = "v1/messages"
                    default_token_counter = "anthropic-count-tokens"
                "#,
        )],
        &[],
    )
    .unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let connection = connection_id("anthropic");
    catalog
        .write_live_availability(
            &connection,
            LiveModelAvailability {
                models: vec![
                    AvailableModel::with_metadata(
                        "claude-future",
                        Some(1_000_000),
                        Some("Claude Future".to_string()),
                        vec![ModelFeature::ToolCall, ModelFeature::Reasoning],
                    )
                    .with_output_limit(Some(128_000))
                    .with_reasoning(
                        vec![
                            ReasoningSelection::Off,
                            ReasoningSelection::Low,
                            ReasoningSelection::High,
                        ],
                        Some(ReasoningSelection::High),
                    )
                    .with_reasoning_codec(ReasoningCodec::AnthropicAdaptive),
                ],
                ..LiveModelAvailability::default()
            },
        )
        .unwrap();

    let resolved = catalog
        .resolve_connection_model(&connection, "claude-future")
        .expect("live Anthropic model resolves through a shadow target");

    assert_eq!(resolved.source, ModelSource::Discovered);
    assert_eq!(resolved.context_window, Some(1_000_000));
    assert_eq!(resolved.output_limit, Some(128_000));
    assert_eq!(resolved.reasoning_codec, ReasoningCodec::AnthropicAdaptive);
    assert_eq!(
        resolved.reasoning_selections(),
        vec![
            ReasoningSelection::Default,
            ReasoningSelection::Off,
            ReasoningSelection::Low,
            ReasoningSelection::High,
        ]
    );
    assert_eq!(resolved.recommended_effort, Some(ReasoningSelection::High));
    assert_eq!(
        resolved.metadata_sources.output_limit,
        Some(ModelMetadataSource::Provider)
    );
}

#[test]
fn resolver_reports_missing_connection_or_target() {
    let catalog = ModelCatalog::load_builtin().unwrap();

    let missing_connection = catalog.resolve(&connection_id("missing"), &model_id("openai/gpt"));
    assert!(matches!(
        missing_connection,
        Err(CatalogError::UnknownConnection { id }) if id.as_str() == "missing"
    ));

    let missing_target =
        catalog.resolve(&connection_id("codex"), &model_id("openai/not-configured"));
    assert!(matches!(
        missing_target,
        Err(CatalogError::UnknownTarget {
            connection_id,
            model_id,
        }) if connection_id.as_str() == "codex" && model_id.as_str() == "openai/not-configured"
    ));
}

#[test]
fn resolver_maps_connection_model_pairs_to_catalog_targets() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let opencode_id = connection_id("opencode");
    let minimax_id = connection_id("minimax-coding-plan");
    let openrouter_id = connection_id("openrouter");
    let codex_id = connection_id("codex");

    let opencode = catalog
        .resolve_connection_model(&opencode_id, "qwen3.8-max")
        .unwrap();
    assert_eq!(opencode.connection_id.as_str(), "opencode");
    assert_eq!(opencode.model_id.as_str(), "opencode/qwen3.8-max");
    assert_eq!(opencode.remote_model_id.as_ref(), "qwen3.8-max");

    let minimax = catalog
        .resolve_connection_model(&minimax_id, "MiniMax-M4")
        .unwrap();
    assert_eq!(minimax.connection_id.as_str(), "minimax-coding-plan");
    assert_eq!(minimax.model_id.as_str(), "minimax-coding-plan/MiniMax-M4");

    let openrouter = catalog
        .resolve_connection_model(&openrouter_id, "openai/gpt-5.2")
        .unwrap();
    assert_eq!(openrouter.connection_id.as_str(), "openrouter");
    assert_eq!(openrouter.model_id.as_str(), "openrouter/gpt-5.2");
    assert_eq!(openrouter.remote_model_id.as_ref(), "openai/gpt-5.2");

    let openrouter_haiku = catalog
        .resolve_connection_model(&openrouter_id, "anthropic/claude-haiku-4.5")
        .unwrap();
    assert_eq!(
        openrouter_haiku.model_id.as_str(),
        "openrouter/claude-haiku-4.5"
    );
    assert_eq!(
        openrouter_haiku.prompt_cache_policy,
        PromptCachePolicy::OpenRouterAnthropic
    );

    let codex = catalog
        .resolve_connection_model(&codex_id, "openai/gpt-5.5")
        .unwrap();
    assert_eq!(codex.connection_id.as_str(), "codex");
    assert_eq!(codex.model_id.as_str(), "openai/gpt-5.5");
}

#[test]
fn prompt_cache_policy_matrix_preserves_provider_boundaries() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let cases = [
        ("opencode", "qwen3.8-max", PromptCachePolicy::RollingHistory),
        (
            "opencode",
            "deepseek-v4-pro",
            PromptCachePolicy::RollingHistory,
        ),
        ("opencode", "glm-5.2", PromptCachePolicy::RollingHistory),
        (
            "openrouter",
            "anthropic/claude-haiku-4.5",
            PromptCachePolicy::OpenRouterAnthropic,
        ),
        (
            "openrouter",
            "openai/gpt-5.2",
            PromptCachePolicy::RollingHistory,
        ),
        (
            "anthropic",
            "claude-haiku-4-5",
            PromptCachePolicy::TransportDefault,
        ),
        (
            "minimax-coding-plan",
            "MiniMax-M4",
            PromptCachePolicy::TransportDefault,
        ),
        (
            "openai",
            "openai/gpt-5.6-sol",
            PromptCachePolicy::TransportDefault,
        ),
        (
            "codex",
            "openai/gpt-5.6-sol",
            PromptCachePolicy::TransportDefault,
        ),
    ];

    for (connection, model, expected) in cases {
        let resolved = catalog
            .resolve_connection_model(&connection_id(connection), model)
            .unwrap_or_else(|| panic!("{connection}/{model} must resolve"));
        assert_eq!(
            resolved.prompt_cache_policy, expected,
            "IMPORTANT: cache policy drifted for {connection}/{model}"
        );
    }
}

#[test]
fn openai_builtin_matches_current_chat_completions_lineup() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let openai_id = connection_id("openai");
    let connection = catalog.connection(&openai_id).unwrap();
    assert_eq!(
        connection.default_model.as_ref().map(ModelId::as_str),
        Some("openai/gpt-5.6-sol")
    );
    assert_eq!(
        catalog.available_models_for_connection(&openai_id, Vec::new()),
        vec![
            "gpt-6.2-sol",
            "openai/gpt-6.2-sol-1m",
            "gpt-6.2-astra",
            "openai/gpt-6.2-astra-1m",
            "gpt-6.3-astra",
            "openai/gpt-6.3-astra-1m",
            "gpt-6.1-sol",
            "openai/gpt-6.1-sol-1m",
            "gpt-6-astra",
            "openai/gpt-6-astra-1m",
            "gpt-6-sol",
            "openai/gpt-6-sol-1m",
            "gpt-6-luna",
            "openai/gpt-6-luna-1m",
            "gpt-5.6-sol",
            "openai/gpt-5.6-1m",
            "gpt-5.6-terra",
            "openai/gpt-5.6-terra-1m",
            "gpt-5.6-luna",
            "openai/gpt-5.6-luna-1m",
            "gpt-5.5",
            "openai/gpt-5.5-1m",
            "gpt-5.4",
            "openai/gpt-5.4-1m",
            "gpt-5.4-mini",
            "gpt-5.4-nano",
        ]
    );

    let cases = [
        ("openai/gpt-6.3-astra", 272_000, 8_000_000, 40_000_000),
        ("openai/gpt-6.3-astra-1m", 1_050_000, 16_000_000, 60_000_000),
        ("openai/gpt-6.2-sol", 272_000, 2_000_000, 10_000_000),
        ("openai/gpt-6.2-sol-1m", 1_050_000, 4_000_000, 15_000_000),
        ("openai/gpt-6.2-astra", 272_000, 8_000_000, 40_000_000),
        ("openai/gpt-6.2-astra-1m", 1_050_000, 16_000_000, 60_000_000),
        ("openai/gpt-6.1-sol", 272_000, 2_000_000, 10_000_000),
        ("openai/gpt-6.1-sol-1m", 1_050_000, 4_000_000, 15_000_000),
        ("openai/gpt-6-astra", 272_000, 10_000_000, 50_000_000),
        ("openai/gpt-6-astra-1m", 1_050_000, 20_000_000, 75_000_000),
        ("openai/gpt-6-sol", 272_000, 2_000_000, 10_000_000),
        ("openai/gpt-6-sol-1m", 1_050_000, 4_000_000, 15_000_000),
        ("openai/gpt-6-luna", 272_000, 100_000, 500_000),
        ("openai/gpt-6-luna-1m", 1_050_000, 200_000, 750_000),
        ("openai/gpt-5.6-sol", 272_000, 5_000_000, 30_000_000),
        ("openai/gpt-5.6-1m", 1_050_000, 10_000_000, 45_000_000),
        ("openai/gpt-5.6-terra", 272_000, 2_000_000, 12_000_000),
        ("openai/gpt-5.6-terra-1m", 1_050_000, 4_000_000, 18_000_000),
        ("openai/gpt-5.6-luna", 272_000, 200_000, 1_200_000),
        ("openai/gpt-5.6-luna-1m", 1_050_000, 400_000, 1_800_000),
        ("openai/gpt-5.5", 272_000, 5_000_000, 30_000_000),
        ("openai/gpt-5.5-1m", 1_050_000, 10_000_000, 45_000_000),
        ("openai/gpt-5.4", 272_000, 2_500_000, 15_000_000),
        ("openai/gpt-5.4-1m", 1_050_000, 5_000_000, 22_500_000),
        ("openai/gpt-5.4-mini", 400_000, 750_000, 4_500_000),
        ("openai/gpt-5.4-nano", 400_000, 200_000, 1_250_000),
    ];
    for (model, context, input, output) in cases {
        let resolved = catalog
            .resolve(&openai_id, &model_id(model))
            .unwrap_or_else(|_| panic!("{model} must resolve"));
        assert_eq!(resolved.context_window, Some(context), "{model}");
        assert_eq!(resolved.output_limit, Some(128_000), "{model}");
        assert_eq!(
            resolved.pricing.map(|pricing| (
                pricing.input_micros_per_million,
                pricing.output_micros_per_million
            )),
            Some((input, output)),
            "{model}"
        );
        for feature in [
            ModelFeature::ToolCall,
            ModelFeature::Reasoning,
            ModelFeature::StructuredOutput,
            ModelFeature::Attachment,
        ] {
            assert!(resolved.features.contains(&feature), "{model}: {feature:?}");
        }
        if model.contains("gpt-6-astra")
            || model.contains("gpt-6.1-sol")
            || model.contains("gpt-6.2-")
            || model.contains("gpt-6.3-")
        {
            // Astra (6, 6.2, 6.3) and 6.1 Sol offer no Off toggle: models.dev
            // lists effort only (low…max) and the Codex catalog agrees.
            assert!(
                !resolved
                    .reasoning_selections()
                    .contains(&ReasoningSelection::Off),
                "{model}"
            );
        } else {
            assert!(
                resolved
                    .reasoning_selections()
                    .contains(&ReasoningSelection::Off),
                "{model}"
            );
        }
    }

    let legacy = catalog
        .resolve_connection_model(&openai_id, "openai/gpt-5.6")
        .expect("the previous default selector must keep working");
    assert_eq!(legacy.model_id.as_str(), "openai/gpt-5.6-sol");
    assert_eq!(legacy.remote_model_id.as_ref(), "gpt-5.6-sol");
}

#[test]
fn gemini_builtin_exposes_current_lineup_context_profiles_and_tier_pricing() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let gemini_id = connection_id("gemini");
    let connection = catalog.connection(&gemini_id).unwrap();
    assert_eq!(connection.discovery, DiscoveryKind::Gemini);
    assert!(!connection.prompt_cache);
    assert_eq!(
        connection.default_model.as_ref().map(ModelId::as_str),
        Some("gemini/gemini-3.1-pro-preview-customtools")
    );
    assert_eq!(
        catalog.available_models_for_connection(&gemini_id, Vec::new()),
        vec![
            "gemini-3.1-pro-preview-customtools",
            "gemini/gemini-3.1-pro-preview-customtools-1m",
            "gemini-3.1-pro-preview",
            "gemini/gemini-3.1-pro-preview-1m",
            "gemini-3.6-flash",
            "gemini-3.5-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-flash-lite",
            "gemini-2.5-pro",
            "gemini/gemini-2.5-pro-1m",
            "gemini-2.5-flash",
        ]
    );

    let short = catalog
        .resolve(
            &gemini_id,
            &model_id("gemini/gemini-3.1-pro-preview-customtools"),
        )
        .unwrap();
    let long = catalog
        .resolve(
            &gemini_id,
            &model_id("gemini/gemini-3.1-pro-preview-customtools-1m"),
        )
        .unwrap();
    assert_eq!(short.remote_model_id, long.remote_model_id);
    assert_eq!(short.context_window, Some(200_000));
    assert_eq!(long.context_window, Some(1_048_576));
    assert_eq!(
        short
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(2_000_000)
    );
    assert_eq!(
        long.pricing.map(|pricing| pricing.input_micros_per_million),
        Some(4_000_000)
    );
    let schedule = long.pricing_schedule.as_ref().expect("tier pricing");
    assert_eq!(
        schedule
            .pricing_for_prompt_tokens(200_000)
            .input_micros_per_million,
        2_000_000
    );
    assert_eq!(
        schedule
            .pricing_for_prompt_tokens(200_001)
            .input_micros_per_million,
        4_000_000
    );
    assert!(
        !long
            .reasoning_selections()
            .contains(&ReasoningSelection::Off)
    );

    let flash = catalog
        .resolve(&gemini_id, &model_id("gemini/gemini-3.6-flash"))
        .unwrap();
    assert!(
        flash
            .reasoning_selections()
            .contains(&ReasoningSelection::Minimal)
    );
    for feature in [
        ModelFeature::ToolCall,
        ModelFeature::Reasoning,
        ModelFeature::StructuredOutput,
        ModelFeature::Attachment,
    ] {
        assert!(flash.features.contains(&feature), "{feature:?}");
    }

    let legacy_flash = catalog
        .resolve(&gemini_id, &model_id("gemini/gemini-2.5-flash"))
        .unwrap();
    assert!(
        legacy_flash
            .reasoning_selections()
            .contains(&ReasoningSelection::Off)
    );
}

#[test]
fn xai_builtin_exposes_context_profiles_cache_route_and_exact_tiers() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let xai_id = connection_id("xai");
    let connection = catalog.connection(&xai_id).unwrap();
    assert!(connection.prompt_cache);
    assert_eq!(
        connection.prompt_cache_header.as_deref(),
        Some("x-grok-conv-id")
    );
    assert_eq!(
        connection.prompt_cache_policy,
        PromptCachePolicy::RollingHistory
    );
    assert_eq!(
        catalog.available_models_for_connection(&xai_id, Vec::new()),
        vec![
            "grok-build-0.1",
            "xai/grok-build-0.1-256k",
            "grok-4.5",
            "xai/grok-4.5-500k",
            "grok-4.3",
            "xai/grok-4.3-1m",
        ]
    );

    let short = catalog.resolve(&xai_id, &model_id("xai/grok-4.5")).unwrap();
    let long = catalog
        .resolve(&xai_id, &model_id("xai/grok-4.5-500k"))
        .unwrap();
    assert_eq!(short.remote_model_id, long.remote_model_id);
    assert_eq!(short.context_window, Some(199_999));
    assert_eq!(long.context_window, Some(500_000));
    assert_eq!(
        short
            .pricing
            .map(|pricing| pricing.input_micros_per_million),
        Some(2_000_000)
    );
    assert_eq!(
        long.pricing.map(|pricing| (
            pricing.input_micros_per_million,
            pricing.output_micros_per_million,
            pricing.cache_read_micros_per_million,
        )),
        Some((4_000_000, 12_000_000, Some(600_000)))
    );
    let schedule = long.pricing_schedule.as_ref().expect("tier pricing");
    assert_eq!(
        schedule
            .pricing_for_prompt_tokens(199_999)
            .input_micros_per_million,
        2_000_000
    );
    assert_eq!(
        schedule
            .pricing_for_prompt_tokens(200_000)
            .input_micros_per_million,
        4_000_000
    );
    assert_eq!(
        long.run_target("https://api.x.ai/v1".into(), ReasoningSelection::Medium)
            .prompt_cache_header
            .as_deref(),
        Some("x-grok-conv-id")
    );

    let grok_43 = catalog
        .resolve(&xai_id, &model_id("xai/grok-4.3-1m"))
        .unwrap();
    assert!(
        grok_43
            .reasoning_selections()
            .contains(&ReasoningSelection::Off)
    );
    for feature in [
        ModelFeature::ToolCall,
        ModelFeature::Reasoning,
        ModelFeature::StructuredOutput,
        ModelFeature::Attachment,
    ] {
        assert!(grok_43.features.contains(&feature), "{feature:?}");
    }
}

#[test]
fn mistral_builtin_exposes_current_generalist_lineup_and_reasoning_codec() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let mistral_id = connection_id("mistral");
    let connection = catalog.connection(&mistral_id).unwrap();
    assert_eq!(connection.discovery, DiscoveryKind::Mistral);
    assert_eq!(
        connection.default_model.as_ref().map(ModelId::as_str),
        Some("mistral/mistral-medium-latest")
    );
    assert_eq!(
        connection.reasoning_codec,
        Some(ReasoningCodec::MistralChatCompletions)
    );
    assert!(connection.prompt_cache);
    assert_eq!(
        connection.prompt_cache_policy,
        PromptCachePolicy::RollingHistory
    );
    assert_eq!(
        catalog.available_models_for_connection(&mistral_id, Vec::new()),
        vec![
            "mistral-medium-latest",
            "mistral-small-latest",
            "mistral-large-latest",
            "ministral-14b-latest",
            "ministral-8b-latest",
            "ministral-3b-latest",
        ]
    );

    let medium = catalog
        .resolve(&mistral_id, &model_id("mistral/mistral-medium-latest"))
        .unwrap();
    assert_eq!(
        medium.reasoning_selections(),
        vec![
            ReasoningSelection::Default,
            ReasoningSelection::Off,
            ReasoningSelection::High
        ]
    );
    assert_eq!(
        medium.pricing.map(|pricing| (
            pricing.input_micros_per_million,
            pricing.output_micros_per_million,
            pricing.cache_read_micros_per_million,
        )),
        Some((1_500_000, 7_500_000, Some(150_000)))
    );
    for feature in [
        ModelFeature::ToolCall,
        ModelFeature::Reasoning,
        ModelFeature::StructuredOutput,
        ModelFeature::Attachment,
    ] {
        assert!(medium.features.contains(&feature), "{feature:?}");
    }

    let ministral = catalog
        .resolve(&mistral_id, &model_id("mistral/ministral-3b-latest"))
        .unwrap();
    assert_eq!(ministral.context_window, Some(256_000));
    assert_eq!(
        ministral.pricing.map(|pricing| (
            pricing.input_micros_per_million,
            pricing.output_micros_per_million,
            pricing.cache_read_micros_per_million,
        )),
        Some((100_000, 100_000, Some(10_000)))
    );
}

#[test]
fn zai_builtins_expose_documented_api_and_coding_plan_contracts() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let zai_id = connection_id("zai");
    let zai = catalog.connection(&zai_id).unwrap();

    assert_eq!(zai.discovery, DiscoveryKind::Zai);
    assert!(zai.prompt_cache);
    assert_eq!(zai.prompt_cache_policy, PromptCachePolicy::ImplicitPrefix);
    assert_eq!(
        zai.default_token_counter,
        Some(TokenCounterKind::ZaiTokenizer)
    );
    let glm_52 = catalog.resolve(&zai_id, &model_id("zai/glm-5.2")).unwrap();
    assert_eq!(glm_52.reasoning_codec, ReasoningCodec::ZaiThinking);
    assert_eq!(glm_52.recommended_effort, Some(ReasoningSelection::Max));

    let glm_53 = catalog.resolve(&zai_id, &model_id("zai/glm-5.3")).unwrap();
    assert_eq!(glm_53.context_window, Some(1_000_000));
    assert_eq!(glm_53.output_limit, Some(12_000));
    assert_eq!(glm_53.reasoning_codec, ReasoningCodec::ZaiThinking);
    assert_eq!(glm_53.recommended_effort, Some(ReasoningSelection::Max));

    let glm_53_flash = catalog
        .resolve(&zai_id, &model_id("zai/glm-5.3-flash"))
        .unwrap();
    assert!(glm_53_flash.features.contains(&ModelFeature::Attachment));
    assert!(glm_53_flash.features.contains(&ModelFeature::ToolCall));
    assert_eq!(glm_53_flash.context_window, Some(1_000_000));
    assert_eq!(glm_53_flash.output_limit, Some(12_000));

    let glm_45_x = catalog
        .resolve(&zai_id, &model_id("zai/glm-4.5-x"))
        .unwrap();
    assert_eq!(glm_45_x.context_window, Some(131_072));
    assert_eq!(
        glm_45_x.pricing.map(|pricing| (
            pricing.input_micros_per_million,
            pricing.output_micros_per_million,
            pricing.cache_read_micros_per_million,
        )),
        Some((2_200_000, 8_900_000, Some(450_000)))
    );

    let glm_46v = catalog.resolve(&zai_id, &model_id("zai/glm-4.6v")).unwrap();
    assert!(glm_46v.features.contains(&ModelFeature::Attachment));
    assert!(glm_46v.features.contains(&ModelFeature::ToolCall));
    assert!(
        catalog
            .resolve(&zai_id, &model_id("zai/glm-5v-turbo"))
            .is_err()
    );

    let plan_id = connection_id("zai-coding-plan");
    let plan = catalog.connection(&plan_id).unwrap();
    assert_eq!(plan.discovery, DiscoveryKind::Static);
    assert!(plan.prompt_cache);
    assert_eq!(plan.prompt_cache_policy, PromptCachePolicy::ImplicitPrefix);
    assert_eq!(
        plan.default_token_counter,
        Some(TokenCounterKind::Heuristic)
    );
    let mut plan_models = catalog
        .targets
        .values()
        .filter(|target| target.connection == plan_id)
        .map(|target| {
            target
                .remote_model
                .as_deref()
                .unwrap_or(target.model.model())
        })
        .collect::<Vec<_>>();
    plan_models.sort_unstable();
    assert_eq!(
        plan_models,
        [
            "glm-4.7",
            "glm-5-turbo",
            "glm-5.2",
            "glm-5.3",
            "glm-5.3-flash"
        ]
    );
}

#[test]
fn tencent_builtin_exposes_current_hy3_contract_and_preview_target() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let tencent_id = connection_id("tencent");
    let connection = catalog.connection(&tencent_id).unwrap();

    assert_eq!(connection.discovery, DiscoveryKind::Tencent);
    assert_eq!(
        connection
            .models_dev_provider
            .as_ref()
            .map(ConnectionId::as_str),
        Some("tencent-tokenhub")
    );
    assert_eq!(connection.reasoning_codec, Some(ReasoningCodec::Hunyuan));
    assert!(connection.prompt_cache);
    assert_eq!(
        connection.prompt_cache_header.as_deref(),
        Some("X-Session-ID")
    );
    assert_eq!(connection.prompt_cache_policy, PromptCachePolicy::TokenHub);
    assert!(connection.reasoning_content_echo);
    assert_eq!(
        connection
            .origins
            .iter()
            .map(|origin| (
                origin.id.as_ref(),
                origin.display_name.as_ref(),
                origin.base_url.as_ref()
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                "international",
                "International (Singapore)",
                "https://tokenhub-intl.tencentmaas.com/v1"
            ),
            (
                "china",
                "China (Guangzhou)",
                "https://tokenhub.tencentmaas.com/v1"
            ),
        ]
    );

    let hy3 = catalog
        .resolve(&tencent_id, &model_id("tencent/hy3"))
        .unwrap();
    assert_eq!(hy3.remote_model_id.as_ref(), "hy3");
    assert_eq!(hy3.context_window, Some(256_000));
    assert_eq!(hy3.output_limit, Some(128_000));
    assert_eq!(hy3.reasoning_codec, ReasoningCodec::Hunyuan);
    assert_eq!(
        hy3.reasoning_selections(),
        vec![
            ReasoningSelection::Default,
            ReasoningSelection::Off,
            ReasoningSelection::Low,
            ReasoningSelection::High
        ]
    );
    assert_eq!(
        hy3.pricing.map(|pricing| (
            pricing.input_micros_per_million,
            pricing.output_micros_per_million,
            pricing.cache_read_micros_per_million,
        )),
        Some((132_000, 528_000, Some(33_000)))
    );
    for feature in [
        ModelFeature::ToolCall,
        ModelFeature::Reasoning,
        ModelFeature::StructuredOutput,
        ModelFeature::Temperature,
    ] {
        assert!(hy3.features.contains(&feature), "{feature:?}");
    }

    let preview = catalog
        .resolve_connection_model(&tencent_id, "hy3-preview")
        .unwrap();
    assert_eq!(preview.model_id.as_str(), "tencent/hy3-preview");
    assert_eq!(preview.remote_model_id.as_ref(), "hy3-preview");
    assert_eq!(preview.output_limit, Some(128_000));
    assert_eq!(preview.pricing, None);
}

#[test]
fn meta_builtin_defaults_to_muse_ember_1_1_with_effort_only_reasoning() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let meta_id = connection_id("meta");
    let connection = catalog.connection(&meta_id).unwrap();

    assert_eq!(connection.discovery, DiscoveryKind::Generic);
    assert_eq!(
        connection
            .models_dev_provider
            .as_ref()
            .map(ConnectionId::as_str),
        Some("meta")
    );
    assert_eq!(
        connection.reasoning_codec,
        Some(ReasoningCodec::OpenAiChatCompletions)
    );
    assert!(connection.prompt_cache);
    assert_eq!(
        connection.prompt_cache_policy,
        PromptCachePolicy::RollingHistory
    );
    assert_eq!(
        connection.default_model.as_ref().map(ModelId::as_str),
        Some("meta/muse-ember-1.1")
    );

    let ember = catalog
        .resolve_connection_model(&meta_id, "muse-ember-1.1")
        .unwrap();
    assert_eq!(ember.model_id.as_str(), "meta/muse-ember-1.1");
    assert_eq!(ember.remote_model_id.as_ref(), "muse-ember-1.1");
    assert_eq!(ember.context_window, Some(1_048_576));
    assert_eq!(ember.output_limit, Some(131_072));
    assert_eq!(ember.reasoning_codec, ReasoningCodec::OpenAiChatCompletions);
    // Muse rejects `reasoning_effort: "none"`, so no Off selection.
    assert!(
        !ember
            .reasoning_selections()
            .contains(&ReasoningSelection::Off)
    );
    assert!(
        ember
            .reasoning_selections()
            .contains(&ReasoningSelection::Max)
    );
    assert_eq!(
        ember.pricing.map(|pricing| (
            pricing.input_micros_per_million,
            pricing.output_micros_per_million,
            pricing.cache_read_micros_per_million,
        )),
        Some((70_000, 350_000, Some(2_000)))
    );
    for feature in [
        ModelFeature::ToolCall,
        ModelFeature::Reasoning,
        ModelFeature::Attachment,
    ] {
        assert!(ember.features.contains(&feature), "{feature:?}");
    }
}

#[test]
fn builtin_connections_expose_documented_service_origins() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let origins = |id: &str| {
        catalog
            .connection(&connection_id(id))
            .unwrap()
            .origins
            .iter()
            .map(|origin| (origin.id.to_string(), origin.base_url.to_string()))
            .collect::<Vec<_>>()
    };

    for (id, expected) in [
        (
            "minimax",
            vec![
                ("global", "https://api.minimax.io/anthropic"),
                ("china", "https://api.minimaxi.com/anthropic"),
            ],
        ),
        (
            "minimax-coding-plan",
            vec![
                ("global", "https://api.minimax.io/anthropic"),
                ("china", "https://api.minimaxi.com/anthropic"),
            ],
        ),
        (
            "zai",
            vec![
                ("global", "https://api.z.ai/api/paas/v4"),
                ("china", "https://open.bigmodel.cn/api/paas/v4"),
            ],
        ),
        (
            "zai-coding-plan",
            vec![
                ("global", "https://api.z.ai/api/coding/paas/v4"),
                ("china", "https://open.bigmodel.cn/api/coding/paas/v4"),
            ],
        ),
        (
            "moonshotai",
            vec![
                ("international", "https://api.moonshot.ai/v1"),
                ("china", "https://api.moonshot.cn/v1"),
            ],
        ),
        (
            "qwencloud",
            vec![
                (
                    "singapore",
                    "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
                ),
                ("china", "https://dashscope.aliyuncs.com/compatible-mode/v1"),
                ("us", "https://dashscope-us.aliyuncs.com/compatible-mode/v1"),
            ],
        ),
        (
            "qwencloud-token-plan",
            vec![
                (
                    "singapore",
                    "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
                ),
                (
                    "china",
                    "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
                ),
            ],
        ),
        (
            "tencent",
            vec![
                ("international", "https://tokenhub-intl.tencentmaas.com/v1"),
                ("china", "https://tokenhub.tencentmaas.com/v1"),
            ],
        ),
    ] {
        assert_eq!(
            origins(id),
            expected
                .into_iter()
                .map(|(origin, url)| (origin.to_string(), url.to_string()))
                .collect::<Vec<_>>(),
            "{id}"
        );
    }

    let openai = origins("openai");
    assert_eq!(openai.len(), 11);
    assert!(openai.contains(&(
        "default".to_string(),
        "https://api.openai.com/v1".to_string()
    )));
    assert!(openai.contains(&("eu".to_string(), "https://eu.api.openai.com/v1".to_string())));
    assert!(openai.contains(&("ae".to_string(), "https://ae.api.openai.com/v1".to_string())));
}

#[test]
fn qwen_builtin_connections_bind_live_ids_to_models_dev_metadata() {
    let catalog = ModelCatalog::load_builtin().unwrap();

    for (connection_id_value, models_dev_provider) in [
        ("qwencloud", "alibaba"),
        ("qwencloud-token-plan", "alibaba-token-plan"),
    ] {
        let connection = catalog
            .connection(&connection_id(connection_id_value))
            .expect("built-in Qwen connection");
        assert_eq!(
            connection
                .models_dev_provider
                .as_ref()
                .map(ConnectionId::as_str),
            Some(models_dev_provider)
        );
        assert_eq!(
            connection.reasoning_codec,
            Some(ReasoningCodec::KimiThinking)
        );
    }
}

#[test]
fn catalog_rejects_empty_live_model_exclusion_prefixes() {
    let catalog = load_builtin_catalog().unwrap();
    let mut connections = catalog.connections;
    connections
        .iter_mut()
        .find(|connection| connection.id.as_str() == "xai")
        .unwrap()
        .model_exclude_prefixes = vec![" ".into()];

    assert!(matches!(
        validate_catalog(&connections, &catalog.targets),
        Err(CatalogError::InvalidConnection { id, message })
            if id.as_str() == "xai" && message.contains("must not be empty")
    ));
}

#[test]
fn catalog_rejects_peak_rates_without_connection_windows() {
    let catalog = load_builtin_catalog().unwrap();
    let mut connections = catalog.connections;
    connections
        .iter_mut()
        .find(|connection| connection.id.as_str() == "deepseek")
        .expect("DeepSeek connection")
        .peak_pricing_windows_utc
        .clear();

    assert!(matches!(
        validate_catalog(&connections, &catalog.targets),
        Err(CatalogError::InvalidPeakPricing {
            connection_id,
            message,
            ..
        }) if connection_id.as_str() == "deepseek"
            && message.contains("peak_pricing_windows_utc")
    ));
}

#[test]
fn deepseek_builtin_refreshes_metadata_without_losing_pinned_overrides() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let deepseek_id = connection_id("deepseek");
    let connection = catalog.connection(&deepseek_id).unwrap();
    assert_eq!(
        connection.default_model.as_ref().map(ModelId::as_str),
        Some("deepseek/deepseek-flash")
    );
    assert_eq!(
        catalog.available_models_for_connection(&deepseek_id, Vec::new()),
        vec!["deepseek-flash", "deepseek-v4-pro"]
    );

    for (model, input, output, cache_read) in [
        ("deepseek/deepseek-flash", 150_000, 600_000, 3_000),
        ("deepseek/deepseek-v4-pro", 660_000, 1_980_000, 22_000),
    ] {
        let resolved = catalog
            .resolve(&deepseek_id, &model_id(model))
            .unwrap_or_else(|_| panic!("{model} must resolve"));
        assert_eq!(resolved.context_window, Some(1_000_000), "{model}");
        assert_eq!(resolved.output_limit, Some(32_000), "{model}");
        assert_eq!(
            resolved.reasoning_codec,
            ReasoningCodec::ZaiThinking,
            "{model}"
        );
        assert_eq!(
            resolved.pricing,
            Some(ModelPricing {
                input_micros_per_million: input,
                output_micros_per_million: output,
                cache_read_micros_per_million: Some(cache_read),
                cache_write_micros_per_million: None,
            }),
            "{model}"
        );
        assert_eq!(
            resolved.reasoning_selections(),
            vec![
                ReasoningSelection::Default,
                ReasoningSelection::Off,
                ReasoningSelection::Low,
                ReasoningSelection::High,
                ReasoningSelection::Max,
            ],
            "{model}"
        );
        for feature in [
            ModelFeature::ToolCall,
            ModelFeature::Reasoning,
            ModelFeature::StructuredOutput,
        ] {
            assert!(resolved.features.contains(&feature), "{model}: {feature:?}");
        }
        // V4.1 Flash takes images; V4 Pro does not. Claiming vision on pro
        // would send images the API rejects.
        assert_eq!(
            resolved.features.contains(&ModelFeature::Attachment),
            model == "deepseek/deepseek-flash",
            "{model}: vision capability"
        );
        if model == "deepseek/deepseek-flash" {
            // DeepSeek renamed the wire model to `deepseek-flash`; the
            // picker must not fall back to the raw id.
            assert_eq!(
                resolved.display_name.as_ref(),
                "DeepSeek V4.1 Flash 1017",
                "{model}: display name"
            );
        }
        assert_eq!(
            resolved.prompt_cache_policy,
            PromptCachePolicy::RollingHistory
        );
    }

    // The canonical id plus one retired alias and one unknown id: the alias
    // collapses onto the target it now resolves to, the unknown id is kept
    // as a live-only entry.
    catalog
        .write_live_availability(
            &deepseek_id,
            LiveModelAvailability::from_remote_ids([
                "deepseek-flash".to_string(),
                "deepseek-v4-flash".to_string(),
                "deepseek-v4-turbo".to_string(),
            ]),
        )
        .unwrap();
    assert_eq!(
        catalog.available_models_for_connection(&deepseek_id, Vec::new()),
        vec!["deepseek-flash", "deepseek-v4-turbo"],
        "live refresh must add unseen models, retire absent ones, and collapse aliases"
    );

    // models.dev has no V4.1 row: its nearest entry still describes the
    // retired pre-V4.1 Flash (text-only, superseded rates). A refresh must
    // not drag the pinned V4.1 target back to that stale metadata.
    catalog.replace_models_dev_metadata(
        parse_models_dev_catalog(
            "deepseek-refresh.json",
            r#"{
                    "deepseek": {
                        "models": {
                            "deepseek-flash": {
                                "id": "deepseek-flash",
                                "name": "DeepSeek V4 Flash",
                                "reasoning": true,
                                "reasoning_options": [
                                    { "type": "effort", "values": ["minimal", "xhigh"] }
                                ],
                                "tool_call": true,
                                "structured_output": true,
                                "attachment": false,
                                "cost": {
                                    "input": 0.14,
                                    "output": 0.28,
                                    "cache_read": 0.0028
                                },
                                "limit": { "context": 900000, "output": 384000 }
                            }
                        }
                    }
                }"#,
        )
        .unwrap(),
    );
    let refreshed = catalog
        .resolve(&deepseek_id, &model_id("deepseek/deepseek-flash"))
        .unwrap();

    assert_eq!(
        refreshed.display_name.as_ref(),
        "DeepSeek V4.1 Flash 1017",
        "the V4.1 name is pinned while models.dev lags on the rename"
    );
    assert_eq!(
        refreshed.context_window,
        Some(1_000_000),
        "the pinned V4.1 window survives the stale row"
    );
    assert_eq!(
        refreshed.output_limit,
        Some(32_000),
        "the deliberate rumination cap is pinned"
    );
    assert_eq!(
        refreshed.pricing,
        Some(ModelPricing {
            input_micros_per_million: 150_000,
            output_micros_per_million: 600_000,
            cache_read_micros_per_million: Some(3_000),
            cache_write_micros_per_million: None,
        }),
        "time-based prices are pinned because models.dev cannot represent them"
    );
    assert!(
        refreshed.features.contains(&ModelFeature::Attachment),
        "V4.1 vision is pinned; the models.dev row still claims text-only"
    );
    assert_eq!(
        refreshed.reasoning_selections(),
        vec![
            ReasoningSelection::Default,
            ReasoningSelection::Off,
            ReasoningSelection::Low,
            ReasoningSelection::High,
            ReasoningSelection::Max,
        ],
        "provider aliases must not invent extra effective effort levels"
    );
    assert_eq!(
        refreshed.metadata_sources.pricing,
        Some(ModelMetadataSource::Catalog)
    );
}

#[test]
fn deepseek_live_and_retired_ids_resolve_to_the_v4_1_target() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let deepseek_id = connection_id("deepseek");

    // `deepseek-flash` is what the live listing now returns; `deepseek-v4-flash`
    // and `deepseek-v4-flash-vision-exp` were retired at the V4.1 launch and
    // their requests are served by V4.1 Flash. Every one of them must land on
    // the catalog target instead of minting a shadow entry — an unmapped live
    // id with no models.dev row gets no reasoning options, which is why a
    // refresh used to leave only "default" in the effort pane. The vision-exp
    // ids must also keep the V4.1 vision capability, so a session pinned to one
    // still sends images.
    for alias in [
        "deepseek-flash",
        "deepseek-v4-flash",
        "deepseek/deepseek-v4-flash",
        "deepseek-v4-flash-vision-exp",
        "deepseek/deepseek-v4-flash-vision-exp",
    ] {
        let resolved = catalog
            .resolve_connection_model(&deepseek_id, alias)
            .unwrap_or_else(|| panic!("{alias} must resolve to the V4.1 target"));
        assert_eq!(
            resolved.model_id.as_str(),
            "deepseek/deepseek-flash",
            "{alias}"
        );
        assert_eq!(
            resolved.remote_model_id.as_ref(),
            "deepseek-flash",
            "{alias}"
        );
        assert!(
            resolved.features.contains(&ModelFeature::Attachment),
            "{alias} must inherit V4.1 vision"
        );
        assert_eq!(
            resolved.reasoning_selections(),
            vec![
                ReasoningSelection::Default,
                ReasoningSelection::Off,
                ReasoningSelection::Low,
                ReasoningSelection::High,
                ReasoningSelection::Max,
            ],
            "{alias} must keep the published V4.1 effort levels"
        );
    }
}

#[test]
fn deepseek_builtin_applies_each_peak_window_to_both_models() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let deepseek_id = connection_id("deepseek");
    let usage = TokenUsage {
        prompt_tokens: 1,
        completion_tokens: 0,
        input_cache: None,
    };
    let mut actual = Vec::new();
    for model in ["deepseek/deepseek-flash", "deepseek/deepseek-v4-pro"] {
        let resolved = catalog
            .resolve(&deepseek_id, &model_id(model))
            .expect("DeepSeek model resolves");
        let schedule = resolved
            .pricing_schedule
            .expect("DeepSeek pricing schedule");
        actual.push([0, 60, 240, 360, 600].map(|minute| {
            schedule
                .pricing_for_usage_at(usage, minute * 60_000)
                .input_micros_per_million
        }));
    }

    assert_eq!(
        actual,
        vec![
            [150_000, 300_000, 150_000, 300_000, 150_000],
            [660_000, 1_320_000, 660_000, 1_320_000, 660_000],
        ]
    );
}

#[test]
fn codex_builtin_matches_current_live_working_lineup() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let codex_id = connection_id("codex");
    let connection = catalog.connection(&codex_id).unwrap();
    assert_eq!(
        connection.default_model.as_ref().map(ModelId::as_str),
        Some("openai/gpt-5.6-sol")
    );
    assert_eq!(
        catalog.target_remote_models_for_connection(&codex_id),
        vec![
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.3-astra",
            "gpt-6.1-sol",
            "gpt-6-astra",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.5",
            "gpt-5.4",
            "gpt-5.4-mini",
        ]
    );
    for (remote_model, context_window) in [
        ("gpt-6.3-astra", 272_000),
        ("gpt-6.2-sol", 500_000),
        ("gpt-6.2-astra", 272_000),
        ("gpt-6.1-sol", 272_000),
        ("gpt-6-astra", 272_000),
        ("gpt-5.6-sol", 272_000),
        ("gpt-5.6-terra", 272_000),
        ("gpt-5.6-luna", 272_000),
        ("gpt-5.5", 272_000),
        ("gpt-5.4", 272_000),
        ("gpt-5.4-mini", 272_000),
    ] {
        let resolved = catalog
            .resolve_connection_model(&codex_id, remote_model)
            .unwrap_or_else(|| panic!("{remote_model} must resolve"));
        assert_eq!(resolved.context_window, Some(context_window));
        assert!(
            !resolved
                .reasoning_selections()
                .contains(&ReasoningSelection::Off)
        );
    }
    let legacy = catalog
        .resolve_connection_model(&codex_id, "openai/gpt-5.5-1m")
        .expect("legacy 1M selector must route existing sessions safely");
    assert_eq!(legacy.model_id.as_str(), "openai/gpt-5.5");
    assert_eq!(legacy.remote_model_id.as_ref(), "gpt-5.5");
    let live_only_gpt6 = catalog
        .resolve_connection_model(&codex_id, "codex/gpt-6-astra")
        .expect("the live-only GPT-6 selector must route existing sessions safely");
    assert_eq!(live_only_gpt6.model_id.as_str(), "openai/gpt-6-astra");
    assert_eq!(live_only_gpt6.remote_model_id.as_ref(), "gpt-6-astra");
}

#[test]
fn user_dirs_add_connection_and_model_in_filename_order() {
    let temp = tempfile::TempDir::new().unwrap();
    let provider_dir = temp.path().join("providers");
    let model_dir = temp.path().join("models");
    std::fs::create_dir_all(&provider_dir).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        provider_dir.join("z-local.toml"),
        r#"
                [[connections]]
                id = "local-openai"
                display_name = "Local OpenAI"
                auth = "optional-api-key"
                transport = "openai-chat"
                default_base_url = "http://localhost:11434/v1"
                default_endpoint_path = "chat/completions"
                default_token_counter = "tiktoken"
            "#,
    )
    .unwrap();
    std::fs::write(
        model_dir.join("b-target.toml"),
        r#"
                [[targets]]
                connection = "local-openai"
                model = "local/qwen3-coder"
                remote_model = "qwen3-coder"
                context_window = 262144
                features = ["tool-call", "reasoning"]

                [[targets.reasoning_options]]
                type = "toggle"
            "#,
    )
    .unwrap();

    let spec = load_catalog_with_user_dirs(&provider_dir, &model_dir).unwrap();
    let catalog = ModelCatalog::from_spec(spec);
    let resolved = catalog
        .resolve(
            &connection_id("local-openai"),
            &model_id("local/qwen3-coder"),
        )
        .unwrap();

    assert_eq!(resolved.remote_model_id.as_ref(), "qwen3-coder");
    assert_eq!(resolved.context_window, Some(262_144));
    assert_eq!(
        resolved.reasoning_selections(),
        vec![
            ReasoningSelection::Default,
            ReasoningSelection::Off,
            ReasoningSelection::On
        ]
    );
    assert_eq!(
        resolved.features,
        vec![ModelFeature::ToolCall, ModelFeature::Reasoning]
    );
    assert_eq!(
        catalog
            .list_resolved_models()
            .unwrap()
            .last()
            .map(|model| model.model_id.as_str().to_string())
            .as_deref(),
        Some("local/qwen3-coder")
    );
}

#[test]
fn user_target_patch_overrides_only_declared_fields() {
    let temp = tempfile::TempDir::new().unwrap();
    let provider_dir = temp.path().join("providers");
    let model_dir = temp.path().join("models");
    std::fs::create_dir_all(&provider_dir).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("override.toml"),
        r#"
                [[targets]]
                connection = "codex"
                model = "openai/gpt-5.5"
                reasoning_options = []
                context_window = 256000
            "#,
    )
    .unwrap();

    let models_dev = parse_models_dev_catalog(
        "models-dev.json",
        r#"
            {
              "openai": {
                "models": {
                  "gpt-5.5": {
                    "id": "gpt-5.5",
                    "name": "GPT-5.5",
                    "limit": { "context": 1050000, "output": 128000 },
                    "cost": { "input": 5, "output": 30 }
                  }
                }
              }
            }
            "#,
    )
    .unwrap();
    let spec = load_catalog_with_user_dirs(&provider_dir, &model_dir)
        .unwrap()
        .with_models_dev(models_dev);
    let catalog = ModelCatalog::from_spec(spec);
    let resolved = catalog
        .resolve(&connection_id("codex"), &model_id("openai/gpt-5.5"))
        .unwrap();

    assert_eq!(resolved.context_window, Some(256_000));
    assert!(resolved.reasoning_options.is_empty());
    assert_eq!(
        resolved.pricing,
        Some(ModelPricing::new(5_000_000, 30_000_000)),
        "omitted pricing should refresh from models.dev"
    );
}

#[test]
fn resolver_applies_refreshed_price_tier_for_long_context_target() {
    let models_dev = parse_models_dev_catalog(
        "models-dev.json",
        r#"
            {
              "openai": {
                "models": {
                  "gpt-current": {
                    "id": "gpt-current",
                    "cost": {
                      "input": 5,
                      "output": 30,
                      "tiers": [{
                        "input": 10,
                        "output": 45,
                        "tier": { "type": "context", "size": 272000 }
                      }]
                    }
                  }
                }
              }
            }
            "#,
    )
    .unwrap();
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openai"
                    display_name = "OpenAI"
                    auth = "api-key"
                    transport = "openai-chat"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "openai"
                    model = "openai/gpt-current"
                    pinned_fields = ["context-window"]
                    context_window = 272000
                    pricing = { input_micros_per_million = 1, output_micros_per_million = 1 }

                    [[targets]]
                    connection = "openai"
                    model = "openai/gpt-current-1m"
                    metadata_model = "openai/gpt-current"
                    remote_model = "gpt-current"
                    pinned_fields = ["context-window"]
                    context_window = 1050000
                    pricing = { input_micros_per_million = 1, output_micros_per_million = 1 }
                "#,
        )],
    )
    .unwrap()
    .with_models_dev(models_dev);
    let catalog = ModelCatalog::from_spec(spec);

    let short = catalog
        .resolve(&connection_id("openai"), &model_id("openai/gpt-current"))
        .unwrap();
    let long = catalog
        .resolve(&connection_id("openai"), &model_id("openai/gpt-current-1m"))
        .unwrap();

    assert_eq!(
        short.pricing,
        Some(ModelPricing::new(5_000_000, 30_000_000))
    );
    assert_eq!(
        long.pricing,
        Some(ModelPricing::new(10_000_000, 45_000_000))
    );
    assert_eq!(
        short.metadata_sources.pricing,
        Some(ModelMetadataSource::ModelsDev)
    );
    assert_eq!(
        long.metadata_sources.pricing,
        Some(ModelMetadataSource::ModelsDev)
    );
}

#[test]
fn user_connection_patch_overrides_only_declared_fields() {
    let temp = tempfile::TempDir::new().unwrap();
    let provider_dir = temp.path().join("providers");
    let model_dir = temp.path().join("models");
    std::fs::create_dir_all(&provider_dir).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        provider_dir.join("codex.toml"),
        r#"
                [[connections]]
                id = "codex"
                display_name = "Codex Work"
                default_base_url = "https://example.test/codex"
            "#,
    )
    .unwrap();

    let spec = load_catalog_with_user_dirs(&provider_dir, &model_dir).unwrap();
    let codex = spec
        .connections
        .iter()
        .find(|connection| connection.id.as_str() == "codex")
        .unwrap();

    assert_eq!(codex.display_name.as_ref(), "Codex Work");
    assert_eq!(
        codex.default_base_url.as_ref(),
        "https://example.test/codex"
    );
    assert_eq!(codex.auth, ConnectionAuth::CodexCache);
    assert_eq!(codex.transport, TransportProtocol::CodexResponses);
}

#[test]
fn duplicate_user_target_overrides_are_rejected() {
    let temp = tempfile::TempDir::new().unwrap();
    let provider_dir = temp.path().join("providers");
    let model_dir = temp.path().join("models");
    std::fs::create_dir_all(&provider_dir).unwrap();
    std::fs::create_dir_all(&model_dir).unwrap();
    for file in ["a.toml", "b.toml"] {
        std::fs::write(
            model_dir.join(file),
            r#"
                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.5"
                "#,
        )
        .unwrap();
    }

    let result = load_catalog_with_user_dirs(&provider_dir, &model_dir);

    assert!(matches!(
        result,
        Err(CatalogError::DuplicateTarget {
            connection_id,
            model_id,
        }) if connection_id.as_str() == "codex" && model_id.as_str() == "openai/gpt-5.5"
    ));
}

#[test]
fn resolver_fills_missing_metadata_from_models_dev_cache() {
    let models_dev = parse_models_dev_catalog(
        "models-dev.json",
        r#"
            {
              "openai": {
                "models": {
                  "gpt-5": {
                    "id": "gpt-5",
                    "name": "GPT-5",
                    "reasoning": true,
                    "tool_call": true,
                    "limit": { "context": 400000, "output": 128000 },
                    "cost": { "input": 1.25, "output": 10 }
                  }
                }
              }
            }
            "#,
    )
    .unwrap();
    let spec = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "openai-compatible"
                    display_name = "OpenAI Compatible"
                    auth = "optional-api-key"
                    transport = "openai-chat"
                    default_endpoint_path = "chat/completions"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "openai-compatible"
                    model = "openai/gpt-5"
                "#,
        )],
    )
    .unwrap()
    .with_models_dev(models_dev);
    let catalog = ModelCatalog::from_spec(spec);

    let resolved = catalog
        .resolve(
            &connection_id("openai-compatible"),
            &model_id("openai/gpt-5"),
        )
        .unwrap();

    assert_eq!(resolved.display_name.as_ref(), "GPT-5");
    assert_eq!(resolved.context_window, Some(400_000));
    assert_eq!(resolved.output_limit, Some(128_000));
    assert_eq!(
        resolved.pricing,
        Some(ModelPricing::new(1_250_000, 10_000_000))
    );
    assert_eq!(
        resolved.features,
        vec![ModelFeature::ToolCall, ModelFeature::Reasoning]
    );
}

#[test]
fn duplicate_connection_ids_fail_validation() {
    let result = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "codex"
                    display_name = "Codex"
                    auth = "codex-cache"
                    transport = "codex-responses"

                    [[connections]]
                    id = "codex"
                    display_name = "Other Codex"
                    auth = "codex-cache"
                    transport = "codex-responses"
                "#,
        )],
        &[],
    );

    assert!(
        matches!(result, Err(CatalogError::DuplicateConnection { id }) if id.as_str() == "codex")
    );
}

#[test]
fn connection_origins_require_unique_ids_and_include_the_default() {
    let duplicate = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "regional"
                    display_name = "Regional"
                    auth = "api-key"
                    transport = "openai-chat"
                    default_base_url = "https://global.example/v1"
                    origins = [
                      { id = "global", display_name = "Global", base_url = "https://global.example/v1" },
                      { id = "global", display_name = "China", base_url = "https://china.example/v1" },
                    ]
                "#,
        )],
        &[],
    );
    assert!(matches!(
        duplicate,
        Err(CatalogError::InvalidConnection { message, .. })
            if message == "duplicate origin id `global`"
    ));

    let missing_default = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "regional"
                    display_name = "Regional"
                    auth = "api-key"
                    transport = "openai-chat"
                    default_base_url = "https://other.example/v1"
                    origins = [
                      { id = "global", display_name = "Global", base_url = "https://global.example/v1" },
                    ]
                "#,
        )],
        &[],
    );
    assert!(matches!(
        missing_default,
        Err(CatalogError::InvalidConnection { message, .. })
            if message == "default_base_url must match one of the configured origins"
    ));
}

#[test]
fn duplicate_target_keys_fail_validation() {
    let result = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "codex"
                    display_name = "Codex"
                    auth = "codex-cache"
                    transport = "codex-responses"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.5"

                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.5"
                "#,
        )],
    );

    assert!(matches!(
        result,
        Err(CatalogError::DuplicateTarget {
            connection_id,
            model_id,
        }) if connection_id.as_str() == "codex" && model_id.as_str() == "openai/gpt-5.5"
    ));
}

#[test]
fn multiple_default_targets_for_same_connection_fail_validation() {
    let result = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "codex"
                    display_name = "Codex"
                    auth = "codex-cache"
                    transport = "codex-responses"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.5"
                    default = true

                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.4"
                    default = true
                "#,
        )],
    );

    assert!(matches!(
        result,
        Err(CatalogError::DuplicateDefaultTarget { connection_id, .. })
            if connection_id.as_str() == "codex"
    ));
}

#[test]
fn target_referencing_unknown_connection_fails_validation() {
    let result = load_catalog_sources(
        &[],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.5"
                "#,
        )],
    );

    assert!(matches!(
        result,
        Err(CatalogError::UnknownTargetConnection { connection_id, .. })
            if connection_id.as_str() == "codex"
    ));
}

#[test]
fn unknown_reasoning_are_rejected_instead_of_normalized() {
    let result = load_catalog_sources(
        &[source(
            "connections.toml",
            r#"
                    [[connections]]
                    id = "codex"
                    display_name = "Codex"
                    auth = "codex-cache"
                    transport = "codex-responses"
                "#,
        )],
        &[source(
            "targets.toml",
            r#"
                    [[targets]]
                    connection = "codex"
                    model = "openai/gpt-5.5"

                    [[targets.reasoning_options]]
                    type = "effort"
                    values = ["surprise"]
                "#,
        )],
    );

    assert!(matches!(result, Err(CatalogError::Toml { .. })));
}

#[test]
fn refreshed_sol_pricing_covers_cache_rates_and_long_context_boundary() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let base = ModelPricing {
        input_micros_per_million: 5_000_000,
        output_micros_per_million: 30_000_000,
        cache_read_micros_per_million: Some(500_000),
        cache_write_micros_per_million: Some(6_250_000),
    };
    let long = ModelPricing {
        input_micros_per_million: 10_000_000,
        output_micros_per_million: 45_000_000,
        cache_read_micros_per_million: Some(1_000_000),
        cache_write_micros_per_million: Some(12_500_000),
    };
    for model in ["openai/gpt-5.6-sol", "openai/gpt-5.6-1m"] {
        let target = catalog
            .resolve(&connection_id("openai"), &model_id(model))
            .unwrap();
        let schedule = target.pricing_schedule.unwrap();
        assert_eq!(schedule.pricing_for_prompt_tokens(272_000), base);
        assert_eq!(schedule.pricing_for_prompt_tokens(272_001), long);
    }
    let codex = catalog
        .resolve(&connection_id("codex"), &model_id("openai/gpt-5.6-sol"))
        .unwrap();
    assert_eq!(codex.pricing, Some(base));
}

#[test]
fn plan_aliases_keep_zero_prices_when_metered_model_metadata_refreshes() {
    let metadata = parse_models_dev_catalog(
        "metered",
        r#"{"zai":{"models":{
            "glm-4.7":{"id":"glm-4.7","cost":{"input":1,"output":2},"limit":{"context":202752,"output":131072}},
            "glm-5-turbo":{"id":"glm-5-turbo","cost":{"input":2,"output":3},"limit":{"context":202752,"output":131072}}
        }}}"#,
    ).unwrap();
    let catalog =
        ModelCatalog::from_spec(load_builtin_catalog().unwrap().with_models_dev(metadata));
    for model in ["zai-coding-plan/glm-4.7", "zai-coding-plan/glm-5-turbo"] {
        let target = catalog
            .resolve(&connection_id("zai-coding-plan"), &model_id(model))
            .unwrap();
        assert_eq!(target.context_window, Some(202_752));
        assert_eq!(
            target.metadata_sources.context_window,
            Some(ModelMetadataSource::ModelsDev)
        );
        assert_eq!(
            target.metadata_sources.pricing,
            Some(ModelMetadataSource::Catalog)
        );
        let price = target.pricing.unwrap();
        assert_eq!(price.input_micros_per_million, 0);
        assert_eq!(price.output_micros_per_million, 0);
    }
}

#[test]
fn bedrock_serves_claude_and_gpt_from_one_host() {
    let catalog = ModelCatalog::load_builtin().unwrap();
    let id = connection_id("bedrock");
    let connection = catalog.connection(&id).unwrap();

    // The inference host has neither a model listing nor Claude's token count.
    assert_eq!(connection.discovery, DiscoveryKind::Static);
    assert_eq!(
        connection.default_token_counter,
        Some(TokenCounterKind::Heuristic)
    );
    for origin in &connection.origins {
        assert_eq!(
            origin.base_url.as_ref(),
            format!("https://bedrock-runtime.{}.amazonaws.com", origin.id)
        );
    }
    assert_eq!(connection.default_base_url, connection.origins[0].base_url);

    let targets = catalog
        .targets
        .values()
        .filter(|target| target.connection == id)
        .collect::<Vec<_>>();
    assert!(!targets.is_empty());
    for target in targets {
        let resolved = catalog.resolve(&id, &target.model).unwrap();
        let name = resolved.remote_model_id.as_ref();
        let (transport, path) = if name.contains(".anthropic.") {
            (
                TransportProtocol::AnthropicMessages,
                "anthropic/v1/messages",
            )
        } else {
            (TransportProtocol::OpenAiChat, "openai/v1/chat/completions")
        };
        assert_eq!(resolved.transport, transport, "{name}");
        assert_eq!(resolved.endpoint_path.as_deref(), Some(path), "{name}");
        // The ids without a prefix are refused on this host.
        assert!(
            name.starts_with("global.") || name.starts_with("eu."),
            "{name}"
        );
        assert_ne!(
            resolved.token_counter,
            Some(TokenCounterKind::AnthropicCountTokens),
            "{name}"
        );
    }
}
