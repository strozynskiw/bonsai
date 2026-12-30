use crate::commands::inventory::ProviderOption;
use crate::tui::app::AppState;
use crate::tui::event::Focus;
use crate::tui::event::InputAction;
use crate::tui::pickers::ModelOption;

pub(crate) fn app() -> AppState {
    AppState::new(
        "codex",
        "test-model".to_string(),
        "workspace".to_string(),
        None,
    )
}

pub(crate) fn input_app() -> AppState {
    let mut app = app();
    app.focus = Focus::Input;
    app
}

pub(crate) fn input_app_with_text(text: &str) -> AppState {
    let mut app = input_app();
    for ch in text.chars() {
        app.reduce(crate::tui::event::AppAction::Input(InputAction::InputChar(
            ch,
        )));
    }
    app
}

pub(crate) fn input_app_with_provider_choices(text: &str) -> AppState {
    let mut app = input_app();
    app.choices.provider_choices = provider_options();
    for ch in text.chars() {
        app.reduce(crate::tui::event::AppAction::Input(InputAction::InputChar(
            ch,
        )));
    }
    app
}

pub(crate) fn provider_options() -> Vec<ProviderOption> {
    vec![
        ProviderOption {
            provider_id: "anthropic".to_string(),
            provider_label: "Anthropic".to_string(),
            authorized: false,
            current: false,
            uses_endpoint_auth_form: false,
        },
        ProviderOption {
            provider_id: "opencode".to_string(),
            provider_label: "OpenCode Go".to_string(),
            authorized: false,
            current: false,
            uses_endpoint_auth_form: false,
        },
    ]
}

pub(crate) fn model_option(provider_id: &str, provider_label: &str, model: &str) -> ModelOption {
    ModelOption {
        provider_id: provider_id.to_string(),
        connection_id: provider_id.to_string(),
        provider_label: provider_label.to_string(),
        model_id: None,
        model: model.to_string(),
        display_name: crate::tui::pickers::short_model_label(model).to_string(),
        reasoning: crate::provider::ReasoningSelection::default(),
        recommended_reasoning: None,
        discouraged_reasoning: Vec::new(),
        supported_reasoning: Vec::new(),
        shortcut_bindings: Vec::new(),
        parameter_preview: "default parameters".to_string(),
        pricing: None,
        context_window: None,
        sizes: Default::default(),
        features: Vec::new(),
        metadata_sources: crate::model_catalog::ResolvedModelMetadataSources::default(),
        catalog_drift: Vec::new(),
        unverified: false,
    }
}

/// Saved command with an 11.8 s lifecycle and independent execution evidence.
/// The wire fixture also deserializes as a pre-measurement legacy result.
pub(crate) fn timed_command(start: u64, duration: Option<u64>) -> crate::tui::app::ToolActivity {
    use crate::tui::app::{ToolActivity, ToolStatus};
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut tool = ToolActivity::new(
        format!("call-{start}"),
        "bash".into(),
        r#"{"command":"cargo test"}"#.into(),
        now,
    );
    tool.status = ToolStatus::Succeeded;
    tool.finished_at = Some(now + Duration::from_millis(11_800));
    tool.timing.started_at_ms = Some(1_000);
    tool.timing.finished_at_ms = Some(12_800);
    tool.result = Some("ok".into());
    let mut report = serde_json::json!({
        "status": "succeeded", "preview": "ok",
        "content": {
            "type": "command", "rendered": "ok", "stdout": "ok",
            "stderr": "", "exit_code": 0, "timed_out": false
        }
    });
    if let Some(duration) = duration {
        report["execution"] = serde_json::json!({"started_at_ms":start, "duration_ms":duration});
    }
    tool.tool_result = Some(Box::new(serde_json::from_value(report).unwrap()));
    tool
}
