use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Deserialize;

use super::schema::{object, parse_args, string_property};
use super::{
    ParallelPolicy, Tool, ToolEffectPolicy, ToolOutput, ToolRegistry, ToolRegistryCacheKey,
};

const DISCOVERY_NAME: &str = "discover_tools";
const MAX_MATCHES: usize = 8;

/// Which schemas to put on the first request. Grants stay with the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DiscoveryMode {
    #[default]
    Standard,
    /// A fresh parallel draft.
    BatchDraft,
    /// An isolated writer that Bonsai starts for an approved task.
    BatchWriter,
}

impl DiscoveryMode {
    pub(super) fn file_help(self, tool: &dyn Tool) -> Option<&'static str> {
        match self {
            Self::BatchWriter => tool.batch_writer_description(None),
            Self::BatchDraft => match tool.name() {
                "read" => tool.batch_writer_description(None).map(|_| {
                    "Read numbered text, directories, images or PDF (offset and limit in pages). \
                     For several known text paths prefer read_files alone."
                }),
                "glob" | "grep" | "bash" | "skill" => tool.batch_writer_description(None),
                _ => None,
            },
            Self::Standard => None,
        }
    }

    fn defer(self, name: &str, planning: bool) -> bool {
        // The first pass needs a draft and direct inspection. Each writer
        // pays separately for the schemas on its first request.
        if matches!(self, Self::BatchDraft | Self::BatchWriter)
            && (matches!(
                name,
                "agent" | "git" | "read_region" | "read_symbol" | "symbol_search"
            ) || (!planning && name == "project_info")
                || (name.starts_with("plan_") && name != "plan_replace_draft"))
        {
            return true;
        }
        is_discoverable(name) && !(planning && (name.starts_with("plan_") || name == "question"))
    }
}

fn is_discoverable(name: &str) -> bool {
    name.starts_with("mcp__")
        || name.starts_with("plan_")
        || matches!(
            name,
            "peers" | "recall" | "memory_write" | "webfetch" | "tasks" | "terminal" | "question"
        )
}

#[derive(Debug, Deserialize)]
struct DiscoverArgs {
    query: String,
}

/// Run-scoped opt-in to additional schemas. Dispatch still uses the original
/// registry and permission rules, including for previously known tool names.
#[derive(Default)]
pub(crate) struct ToolDiscovery {
    mode: DiscoveryMode,
    coding_reads: bool,
    enabled: Arc<Mutex<BTreeSet<String>>>,
    projection: Option<DiscoveryProjection>,
}

struct DiscoveryProjection {
    docs_attached: bool,
    grouped_reads: Option<Arc<ToolRegistry>>,
    batch_draft: Option<Arc<super::plan::PlanReplaceDraftTool>>,
    base: ToolRegistryCacheKey,
    enabled: BTreeSet<String>,
    dispatch: Arc<ToolRegistry>,
    advertised: Arc<ToolRegistry>,
}

struct DiscoverTools {
    available: Vec<String>,
    description: String,
    enabled: Arc<Mutex<BTreeSet<String>>>,
}

// Keep the terms advertised in the discovery prompt searchable too.
fn capability(name: &str) -> &str {
    match name {
        name if name.starts_with("mcp__") => "MCP (search by server name)",
        name if name.starts_with("plan_") => "plan",
        "tasks" => "tasks (background jobs)",
        "terminal" => "terminal (interactive shells)",
        "question" => "question (multiple-choice ask)",
        name => name,
    }
}

// Only advertise tools from this run's filtered registry. Keep MCP tools as
// one capability so descriptions stay bounded even with large remote catalogs.
fn discovery_description(available: &[String], enabled: &BTreeSet<String>) -> String {
    let capabilities = available
        .iter()
        .filter(|name| !enabled.contains(*name))
        .map(|name| capability(name))
        .collect::<BTreeSet<_>>();
    if capabilities.is_empty() {
        return "All additional tools granted for this task are already loaded.".to_string();
    }
    format!(
        "Find additional tools for this task. Available via discovery: {}. Matching schemas load on the next model turn.",
        capabilities.into_iter().collect::<Vec<_>>().join(", ")
    )
}

impl ToolDiscovery {
    /// Custom tools with the same name must keep the standard planner.
    pub(crate) fn offers_batch_draft(&self) -> bool {
        self.projection
            .as_ref()
            .is_some_and(|p| p.batch_draft.is_some())
    }

    /// Apply to execution copies after recording the original assistant calls.
    /// Consume both boolean values even when other guards will require another
    /// model turn. Invalid and duplicate flags stay in the call for validation.
    pub(crate) fn take_draft_review(
        &self,
        call: &mut crate::provider::ToolCall,
    ) -> Option<super::plan::DraftReview> {
        #[derive(Deserialize)]
        struct DraftArguments {
            request_review: bool,
            #[serde(flatten)]
            draft: serde_json::Map<String, serde_json::Value>,
        }

        let writer = self.projection.as_ref()?.batch_draft.as_ref()?;
        if call.name != writer.name() {
            return None;
        }
        let args: DraftArguments = serde_json::from_str(&call.arguments).ok()?;
        call.arguments = serde_json::Value::Object(args.draft).to_string();
        if args.request_review {
            writer.begin_review()
        } else {
            None
        }
    }

    pub(crate) fn expand_read_files(
        &self,
        calls: &[crate::provider::ToolCall],
        active: &Arc<ToolRegistry>,
    ) -> Option<(Vec<crate::provider::ToolCall>, Arc<ToolRegistry>)> {
        let [call] = calls else { return None };
        let projection = self.projection.as_ref()?;
        if call.name != "read_files" || !Arc::ptr_eq(active, &projection.dispatch) {
            return None;
        }
        let grouped = projection.grouped_reads.as_ref()?;
        Some((
            super::read_files::ReadFiles(self.mode).expand(call)?,
            grouped.clone(),
        ))
    }

    pub(crate) fn new(mode: DiscoveryMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    /// Switching providers can change this capability without changing the
    /// registry or the tools already loaded by discovery.
    pub(crate) fn coding_reads(&mut self, enabled: bool) -> &mut Self {
        if self.coding_reads != enabled {
            self.coding_reads = enabled;
            self.projection = None;
        }
        self
    }

    pub(crate) fn project(
        &mut self,
        base: Arc<ToolRegistry>,
    ) -> anyhow::Result<(Arc<ToolRegistry>, Arc<ToolRegistry>)> {
        let enabled = self
            .enabled
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        let key = base.cache_key();
        #[cfg(unix)]
        let docs_attached = super::read_docs::has_attachment();
        #[cfg(not(unix))]
        let docs_attached = false;
        if let Some(projection) = &self.projection
            && projection.base == key
            && projection.docs_attached == docs_attached
            && projection.enabled == enabled
        {
            return Ok((projection.dispatch.clone(), projection.advertised.clone()));
        }

        // Only a planning registry carries plan_replace_draft.
        let planning = base.get("plan_replace_draft").is_some();
        // An attachment can arrive with steering. This only changes the
        // advertised list. A stale call must still hit the reader's checks.
        let hide_docs = planning && !docs_attached && base.get("read_docs").is_some();
        let visible = move |name: &str| !hide_docs || name != "read_docs";
        let mode = self.mode;
        let hidden = move |name: &str| mode.defer(name, planning);
        let available: Vec<_> = base.names().filter(|name| hidden(name)).collect();
        let batch_draft = if mode == DiscoveryMode::BatchDraft {
            base.get("plan_replace_draft")
                .and_then(|tool| tool.batch_draft_schema())
        } else {
            None
        };
        let discover = !available.is_empty() && base.get(DISCOVERY_NAME).is_none();
        if !discover && batch_draft.is_none() {
            self.projection = None;
            if hide_docs {
                let advertised = Arc::new(base.filtered(visible));
                return Ok((base, advertised));
            }
            return Ok((base.clone(), base));
        }
        let can_group = discover && base.get("read_files").is_none();
        let coding_reader = if can_group
            && self.coding_reads
            && mode == DiscoveryMode::Standard
            && !planning
            && base.get("read_region").is_none()
        {
            base.get("read")
                .and_then(|reader| reader.grouped_region_reader())
        } else {
            None
        };
        let grouped_reads = coding_reader.is_some()
            || (can_group
                && match mode {
                    DiscoveryMode::Standard => false,
                    DiscoveryMode::BatchDraft => planning,
                    DiscoveryMode::BatchWriter => !planning,
                }
                && base.get("read").is_some()
                && base
                    .get("read_region")
                    .is_some_and(|reader| reader.supports_grouped_reads()));
        let base = if grouped_reads {
            base.with_extra(Arc::new(super::read_files::ReadFiles(mode)))?
        } else {
            base
        };
        let dispatch = if discover {
            base.with_extra(Arc::new(DiscoverTools {
                description: discovery_description(&available, &enabled),
                available,
                enabled: self.enabled.clone(),
            }))?
        } else {
            base
        };
        let selection = enabled.clone();
        let mut advertised = dispatch.filtered(move |name| {
            visible(name) && (!discover || !hidden(name) || selection.contains(name))
        });
        // Only this new advertised projection owns the shorter descriptions.
        // Dispatch, shared tool handles and the source registry stay unchanged.
        if (mode == DiscoveryMode::BatchWriter && !planning)
            || (batch_draft.is_some() && grouped_reads)
        {
            advertised.batch_help = mode;
        }
        if let Some(writer) = &batch_draft {
            advertised.register(writer.clone());
        }
        let advertised = Arc::new(advertised);
        // Coding omits read_region. Grant it only to internally expanded
        // standalone groups, never to ordinary, mixed or malformed calls.
        let grouped_reads = match coding_reader {
            Some(reader) => Some(dispatch.with_extra(Arc::new(reader))?),
            None => grouped_reads.then(|| dispatch.clone()),
        };
        self.projection = Some(DiscoveryProjection {
            base: key,
            docs_attached,
            grouped_reads,
            batch_draft,
            enabled,
            dispatch: dispatch.clone(),
            advertised: advertised.clone(),
        });
        Ok((dispatch, advertised))
    }
}

/// Only replace existing descriptions, including fields of `edit.edits[]`.
pub(super) fn apply_writer_help(tool: &dyn Tool, schema: &mut serde_json::Value) {
    let Some(fields) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    for (name, field) in fields {
        if let Some(help) = tool.batch_writer_description(Some(name))
            && let Some(description) = field.get_mut("description")
        {
            *description = help.into();
        }
        if let Some(items) = field.get_mut("items") {
            apply_writer_help(tool, items);
        }
    }
}

#[async_trait]
impl Tool for DiscoverTools {
    fn name(&self) -> &str {
        DISCOVERY_NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        object(
            [(
                "query",
                string_property("Tool name, namespace, or advertised capability"),
            )],
            &["query"],
        )
    }

    fn effect_policy(&self) -> ToolEffectPolicy {
        ToolEffectPolicy::LocalState
    }

    fn parallel_policy(&self) -> ParallelPolicy {
        ParallelPolicy::Serialized
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        let args: DiscoverArgs = parse_args(DISCOVERY_NAME, args)?;
        let query = args.query.trim().to_ascii_lowercase();
        let terms: Vec<_> = query
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect();
        anyhow::ensure!(
            !terms.is_empty(),
            "Give a tool name or capability to search for."
        );
        // Any term may match: models describe a capability in several words
        // ("background tasks wait"), and requiring all of them finds nothing.
        // Names matching more terms rank first.
        let mut matches: Vec<_> = self
            .available
            .iter()
            .filter_map(|name| {
                let normalized = name.to_ascii_lowercase();
                let label = capability(name);
                let hits = terms
                    .iter()
                    .filter(|term| {
                        normalized.contains(**term)
                            || (!name.starts_with("mcp__") && label.contains(**term))
                    })
                    .count();
                (hits > 0).then_some((
                    normalized != query,
                    std::cmp::Reverse(hits),
                    name.len(),
                    name,
                ))
            })
            .collect();
        matches.sort_unstable();
        let total = matches.len();
        let matches: Vec<_> = matches
            .into_iter()
            .take(MAX_MATCHES)
            .map(|(_, _, _, name)| name)
            .collect();
        if matches.is_empty() {
            let namespaces: BTreeSet<_> = self
                .available
                .iter()
                .map(|name| {
                    name.strip_prefix("mcp__")
                        .and_then(|tail| tail.split_once("__"))
                        .map_or_else(
                            || {
                                if name.starts_with("plan_") {
                                    "plan"
                                } else {
                                    name
                                }
                            },
                            |(server, _)| server,
                        )
                })
                .collect();
            return Ok(ToolOutput::Text(format!(
                "No tool matched that search. Available namespaces and capabilities: {}.",
                namespaces.into_iter().collect::<Vec<_>>().join(", ")
            )));
        }
        self.enabled
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .extend(matches.iter().map(|name| (*name).clone()));
        let names = matches
            .into_iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let more = if total > MAX_MATCHES {
            " Narrow the query for more matches."
        } else {
            ""
        };
        Ok(ToolOutput::Text(format!(
            "Tool schemas loaded for the next turn: {names}.{more}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OptionalTool;

    #[async_trait]
    impl Tool for OptionalTool {
        fn name(&self) -> &str {
            "peers"
        }

        fn description(&self) -> &str {
            "List peers"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::Text("No peers".to_string()))
        }
    }

    #[test]
    fn read_files_coding_expands_only_for_current_standalone_groups() {
        let mut base = ToolRegistry::new();
        base.register(Arc::new(OptionalTool));
        base.register(Arc::new(crate::tool::ReadTool::new(
            ".".into(),
            crate::tool::ReadTracker::new(),
        )));
        let base = Arc::new(base);
        let mut discovery = ToolDiscovery::default();
        let (dispatch, advertised) = discovery.coding_reads(true).project(base.clone()).unwrap();
        assert!(advertised.get("read_files").is_some());
        assert!(dispatch.get("read_region").is_none());
        let group = crate::provider::ToolCall {
            name: "read_files".into(),
            id: "group".into(),
            arguments: r#"{"paths":["a","b"]}"#.into(),
        };
        let calls = std::slice::from_ref(&group);
        let (regions, internal) = discovery.expand_read_files(calls, &dispatch).unwrap();
        assert!(internal.get("read_region").is_some());
        assert!(discovery.expand_read_files(calls, &base).is_none());
        assert!(
            discovery
                .expand_read_files(&[group.clone(), regions[0].clone()], &dispatch)
                .is_none()
        );
        assert!(
            discovery
                .expand_read_files(&regions[..1], &dispatch)
                .is_none()
        );
        let (next, _) = discovery.coding_reads(false).project(base).unwrap();
        assert!(next.get("read_files").is_none());
        assert!(discovery.expand_read_files(calls, &dispatch).is_none());
    }

    #[tokio::test]
    async fn discovery_finds_advertised_capabilities_and_preserves_mcp_case() {
        let tool = DiscoverTools {
            available: ["tasks", "terminal", "question", "mcp__Repo__ReadIssue"]
                .map(String::from)
                .into(),
            description: String::new(),
            enabled: Default::default(),
        };
        for (query, expected) in [
            ("background jobs", "tasks"),
            ("shell", "terminal"),
            ("multiple choice", "question"),
            (" readissue ", "mcp__Repo__ReadIssue"),
        ] {
            let result = tool
                .execute(serde_json::json!({"query":query}))
                .await
                .unwrap();
            assert!(
                result
                    .rendered_summary()
                    .ends_with(&format!(": {expected}.")),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn discovers_optional_schema_without_disabling_direct_dispatch() {
        let mut base = ToolRegistry::new();
        base.register(Arc::new(OptionalTool));
        let base = Arc::new(base);
        let mut discovery = ToolDiscovery::default();
        let (dispatch, advertised) = discovery.project(base.clone()).unwrap();
        assert!(dispatch.get("peers").is_some());
        assert!(advertised.get("peers").is_none());
        let tool = dispatch.get(DISCOVERY_NAME).unwrap();
        assert!(tool.description().contains("peers"));
        assert!(!tool.description().contains("terminal"));
        assert!(!tool.description().contains("MCP"));
        assert_eq!(tool.parallel_policy(), ParallelPolicy::Serialized);
        tool.execute(serde_json::json!({"query":"peers"}))
            .await
            .unwrap();
        let (_, updated) = discovery.project(base.clone()).unwrap();
        assert!(updated.get("peers").is_some());
        let loaded = updated.get(DISCOVERY_NAME).unwrap();
        assert!(loaded.description().contains("already loaded"));
        assert!(!loaded.description().contains("peers"));

        let message = tool
            .execute(serde_json::json!({"query":"peers background wait"}))
            .await
            .unwrap();
        assert!(
            matches!(&message, ToolOutput::Text(text) if text.contains("peers")),
            "a multi-word query must match on any term: {message:?}"
        );
        let (_, stable) = discovery.project(base).unwrap();
        assert!(Arc::ptr_eq(&updated, &stable));
    }
}
