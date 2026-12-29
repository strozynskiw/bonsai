//! Static first-request prompt budget: what the model sees before the first
//! user message, broken down by persona, project context and tool schema
//! (#265). Counts use the active model's local estimator.

use serde::Serialize;

use super::Agent;

/// Token cost of one tool's provider schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ToolBudget {
    pub(crate) name: String,
    pub(crate) tokens: usize,
}

/// Token breakdown of the static part of a request for the active mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PromptBudget {
    pub(crate) schema_version: u32,
    pub(crate) mode: &'static str,
    /// Persona system prompt plus any operator suffix.
    pub(crate) persona_tokens: usize,
    /// Generated project-context block (cwd, git, steering files, advisories).
    pub(crate) project_context_tokens: usize,
    /// Sum of every tool schema sent with the request.
    pub(crate) tool_schema_tokens: usize,
    pub(crate) total_tokens: usize,
    /// Short digest of persona + tool schemas, excluding project context, so
    /// eval results can tell which harness text a run used.
    pub(crate) harness_digest: String,
    /// Tools, largest first.
    pub(crate) tools: Vec<ToolBudget>,
}

impl Agent {
    /// Measure the static prompt the active mode would send.
    pub(crate) fn prompt_budget(&self) -> PromptBudget {
        let count = |text: &str| {
            self.prompt_estimator
                .estimate_tool_schema_tokens_from_bytes(text.as_bytes())
        };
        let persona = self.system_prompt_with_suffix(&self.system_prompt_for_mode(self.mode));
        let context = self.system_context_for_mode(self.mode);

        let mut hasher = blake3::Hasher::new();
        hasher.update(persona.as_bytes());
        let mut tools = Vec::new();
        // Measure what the first request advertises: discoverable tools (MCP,
        // plan, peers, memory, recall) stay hidden behind discover_tools.
        let advertised = crate::tool::discovery::ToolDiscovery::default()
            .coding_reads(self.grouped_coding_reads(self.mode))
            .project(self.tool_registry.snapshot_extensions())
            .map_or_else(|_| self.tool_registry.clone(), |(_, advertised)| advertised);
        for tool in advertised.to_openai_tools() {
            let schema = serde_json::to_string(&tool).unwrap_or_default();
            hasher.update(schema.as_bytes());
            tools.push(ToolBudget {
                name: tool.function.name.clone(),
                tokens: count(&schema),
            });
        }
        tools.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));

        let persona_tokens = count(&persona);
        let project_context_tokens = count(&context);
        let tool_schema_tokens = tools.iter().map(|tool| tool.tokens).sum();
        PromptBudget {
            schema_version: 1,
            mode: self.mode.label(),
            persona_tokens,
            project_context_tokens,
            tool_schema_tokens,
            total_tokens: persona_tokens + project_context_tokens + tool_schema_tokens,
            harness_digest: hasher.finalize().to_hex()[..16].to_string(),
            tools,
        }
    }
}
