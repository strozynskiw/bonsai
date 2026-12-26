//! Offline capability declarations for a selected model. Keep the source
//! attached so protocol support cannot turn into a claim of a live test.

use super::resolved_model_for_provider_model;
use crate::model_catalog::{ModelCatalog, ModelFeature, ModelMetadataSource, ResolvedModel};
use crate::provider::{Protocol, ProviderMetadata};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Declaration {
    Unknown,
    Connection,
    Model(ModelMetadataSource),
}

impl Declaration {
    fn feature(model: Option<&ResolvedModel>, feature: ModelFeature) -> Self {
        match model {
            Some(m) if m.features.contains(&feature) => Self::Model(
                m.metadata_sources
                    .features
                    .unwrap_or(ModelMetadataSource::Catalog),
            ),
            _ => Self::Unknown,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Connection => "connection",
            Self::Model(source) => source.label(),
        }
    }
}

/// Model and connection declarations, separate from the decoder compiled into Bonsai.
#[derive(Debug)]
pub(crate) struct ModelCapabilities {
    reasoning: Declaration,
    vision: Declaration,
    structured_output: Declaration,
    prompt_cache: Declaration,
    tool_calls: Declaration,
    tool_streaming: Declaration,
    decoder: Protocol,
}

impl ModelCapabilities {
    /// Read only the active catalog, including already discovered model facts.
    pub(crate) fn resolve(
        catalog: Option<&ModelCatalog>,
        metadata: &ProviderMetadata,
        model: &str,
    ) -> Self {
        let resolved = resolved_model_for_provider_model(catalog, &metadata.id, model);
        let target = resolved.as_ref();
        let connection = metadata.capabilities_for_model(model);
        let feature = |key| Declaration::feature(target, key);
        let reasoning = match target {
            Some(m) if !m.reasoning_options.is_empty() => Declaration::Model(
                m.metadata_sources
                    .reasoning
                    .unwrap_or(ModelMetadataSource::Catalog),
            ),
            None if !connection.reasoning.is_empty() => Declaration::Connection,
            _ => feature(ModelFeature::Reasoning),
        };
        Self {
            reasoning,
            vision: match feature(ModelFeature::Attachment) {
                Declaration::Unknown if connection.supports_vision => Declaration::Connection,
                source => source,
            },
            structured_output: feature(ModelFeature::StructuredOutput),
            prompt_cache: if connection.supports_prompt_cache {
                Declaration::Connection
            } else {
                Declaration::Unknown
            },
            tool_calls: feature(ModelFeature::ToolCall),
            tool_streaming: feature(ModelFeature::ToolStreaming),
            decoder: target.map_or(metadata.protocol, |m| m.transport.into()),
        }
    }
}

impl fmt::Display for ModelCapabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "reasoning ({}), vision ({}), structured output ({}), prompt cache ({}), tool calls ({}), tool streaming ({}). Decoder {}. No live test.",
            self.reasoning.label(),
            self.vision.label(),
            self.structured_output.label(),
            self.prompt_cache.label(),
            self.tool_calls.label(),
            self.tool_streaming.label(),
            self.decoder
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderRegistry;

    #[test]
    fn terra_reports_the_actual_route_without_guessing_from_the_model_name() -> anyhow::Result<()> {
        let catalog = ModelCatalog::load_builtin()?;
        let registry = ProviderRegistry::from_catalog(&catalog);
        for (connection, decoder) in [
            ("openai", Protocol::OpenAiChat),
            ("codex", Protocol::CodexResponses),
        ] {
            let metadata = registry.lookup(connection).unwrap().metadata();
            let caps = ModelCapabilities::resolve(Some(&catalog), metadata, "gpt-5.6-terra");
            assert_eq!(caps.decoder, decoder);
            assert_eq!(
                caps.reasoning,
                Declaration::Model(ModelMetadataSource::Catalog)
            );
            assert_eq!(caps.prompt_cache, Declaration::Connection);
            assert_eq!(caps.tool_streaming, Declaration::Unknown);
            assert_eq!(
                caps.vision != Declaration::Unknown,
                super::super::model_supports_vision(
                    &registry,
                    Some(&catalog),
                    connection,
                    "gpt-5.6-terra"
                )
            );
            if decoder == Protocol::OpenAiChat {
                assert_eq!(
                    caps.structured_output,
                    Declaration::Model(ModelMetadataSource::Catalog)
                );
                assert_eq!(
                    caps.tool_calls,
                    Declaration::Model(ModelMetadataSource::Catalog)
                );
            }
        }
        Ok(())
    }
}
