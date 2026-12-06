//! Versioned MCP publication with immutable per-turn dispatch snapshots.
use std::sync::{Arc, RwLock};

use super::{Tool, ToolRegistry};

type ToolFilter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Each configured server publishes immutable inventories. Missing
/// inventories contribute no schemas and cannot dispatch any tool calls.
#[derive(Default)]
pub(crate) struct DeferredTools {
    pub(crate) servers: Vec<Arc<ToolPublication>>,
    pub(crate) extensions: Option<Arc<crate::extension::status::ExtensionRegistry>>,
}

/// An independently replaceable server inventory. Readers clone its Arc under
/// a short lock; no lock is held during model calls or transport work.
#[derive(Default)]
pub(crate) struct ToolPublication(RwLock<Option<Arc<ToolRegistry>>>);
impl ToolPublication {
    pub(crate) fn get(&self) -> Option<Arc<ToolRegistry>> {
        self.0.read().ok().and_then(|current| current.clone())
    }
    pub(crate) fn set(&self, registry: ToolRegistry) -> Result<(), ()> {
        let mut current = self.0.write().map_err(|_| ())?;
        *current = Some(Arc::new(registry));
        Ok(())
    }
}

impl std::fmt::Debug for DeferredTools {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeferredTools")
            .field("servers", &self.servers.len())
            .field(
                "ready",
                &self
                    .servers
                    .iter()
                    .filter(|slot| slot.get().is_some())
                    .count(),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(super) struct DeferredView {
    source: Arc<DeferredTools>,
    keep: ToolFilter,
}

impl DeferredView {
    pub(super) fn filtered(&self, keep: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        let parent = self.keep.clone();
        Self {
            source: self.source.clone(),
            keep: Arc::new(move |name| parent(name) && keep(name)),
        }
    }

    pub(super) fn names(&self) -> impl Iterator<Item = String> {
        self.source
            .servers
            .iter()
            .filter_map(|slot| slot.get())
            .flat_map(|registry| registry.order.clone())
            .filter(|name| (self.keep)(name))
    }

    pub(super) fn version(&self) -> u64 {
        self.source
            .servers
            .iter()
            .filter_map(|slot| slot.get())
            .fold(0_u64, |version, registry| version.wrapping_add(registry.id))
    }
}

impl ToolRegistry {
    pub(crate) fn is_live_extension(&self, name: &str) -> bool {
        !self.tools.contains_key(name) && self.deferred_tool(name).is_some()
    }

    /// Whether an extension inventory is still unpublished. Explicit MCP
    /// delegations wait rather than launching with silently missing grants.
    pub(crate) fn extensions_loading(&self) -> bool {
        self.deferred
            .as_ref()
            .is_some_and(|view| view.source.servers.iter().any(|slot| slot.get().is_none()))
    }

    pub(crate) fn set_deferred_tools(&mut self, source: Arc<DeferredTools>) {
        if source.servers.is_empty() {
            return;
        }
        self.resolved = std::sync::Mutex::new(None);
        self.deferred = Some(DeferredView {
            source,
            keep: Arc::new(|_| true),
        });
    }

    pub(crate) fn inherit_deferred_tools(
        &mut self,
        source: &Self,
        keep: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) {
        self.deferred = source.deferred.as_ref().map(|view| view.filtered(keep));
    }

    pub(super) fn deferred_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let view = self.deferred.as_ref()?;
        if !(view.keep)(name) {
            return None;
        }
        view.source
            .servers
            .iter()
            .filter_map(|slot| slot.get())
            .find_map(|registry| registry.tools.get(name).cloned())
    }

    /// Freeze the available schemas and dispatch surface together for one
    /// model turn. Publications during that turn become visible on the next.
    pub(crate) fn snapshot_extensions(self: &Arc<Self>) -> Arc<Self> {
        let Some(view) = &self.deferred else {
            return self.clone();
        };
        let ready = view
            .source
            .servers
            .iter()
            .filter_map(|slot| slot.get())
            .collect::<Vec<_>>();
        let version = ready
            .iter()
            .fold(0_u64, |version, registry| version.wrapping_add(registry.id));
        let mut cached = self
            .resolved
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((previous, snapshot)) = cached.as_ref()
            && *previous == version
        {
            return snapshot.clone();
        }
        let mut snapshot = ToolRegistry::new();
        snapshot.set_authorization_ledger(self.authorization_ledger.clone());
        for name in &self.order {
            if let Some(tool) = self.tools.get(name) {
                snapshot.register(tool.clone());
            }
        }
        for registry in ready {
            for name in &registry.order {
                if !(view.keep)(name) {
                    continue;
                }
                let Some(tool) = registry.tools.get(name) else {
                    continue;
                };
                if let Err(warning) =
                    crate::extension::register_or_degrade(&mut snapshot, tool.clone())
                    && let Some(extensions) = &view.source.extensions
                    && let Some(display) = tool.hook_match_name().strip_prefix("mcp.")
                    && let Some((server, remote)) = display.split_once('.')
                {
                    let id = crate::extension::ExtensionId::McpServer(server.to_string());
                    extensions.remove_discovered_tool(&id, remote);
                    extensions.set_state(
                        &id,
                        crate::extension::status::ExtensionState::Degraded { warning },
                    );
                }
            }
        }
        let snapshot = Arc::new(snapshot);
        *cached = Some((version, snapshot.clone()));
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolOutput;

    struct Named(&'static str);
    #[async_trait::async_trait]
    impl Tool for Named {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "test tool"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::Text(self.0.into()))
        }
    }
    fn registry(names: &[&'static str]) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        for name in names {
            registry.register(Arc::new(Named(name)));
        }
        registry
    }

    #[test]
    fn publications_are_unavailable_until_ready_and_snapshots_stay_frozen() {
        let a = Arc::new(ToolPublication::default());
        let b = Arc::new(ToolPublication::default());
        let source = Arc::new(DeferredTools {
            servers: vec![a.clone(), b.clone()],
            ..DeferredTools::default()
        });
        let mut base = registry(&["read"]);
        base.set_deferred_tools(source);
        let base = Arc::new(base);
        let before = base.snapshot_extensions();
        let key = base.cache_key();
        assert!(base.get("mcp__a__echo").is_none());
        assert_eq!(before.to_openai_tools().len(), 1);
        assert!(b.set(registry(&["mcp__b__echo"])).is_ok());
        let middle = base.snapshot_extensions();
        assert_ne!(base.cache_key(), key);
        assert_eq!(middle.names().collect::<Vec<_>>(), ["read", "mcp__b__echo"]);
        assert!(a.set(registry(&["mcp__a__echo"])).is_ok());
        let ready = base.snapshot_extensions();
        assert_eq!(
            ready.names().collect::<Vec<_>>(),
            ["read", "mcp__a__echo", "mcp__b__echo"]
        );
        assert!(ready.get("mcp.a.echo").is_some());
        assert!(before.get("mcp__a__echo").is_none());
        assert!(middle.get("mcp__a__echo").is_none());
        assert!(Arc::ptr_eq(&ready, &base.snapshot_extensions()));
        assert_eq!(ready.to_openai_tools().len(), 3);
        assert!(a.set(registry(&["mcp__a__replacement"])).is_ok());
        let updated = base.snapshot_extensions();
        assert!(updated.get("mcp__a__echo").is_none());
        assert!(updated.get("mcp__a__replacement").is_some());
        assert!(ready.get("mcp__a__echo").is_some());
        assert_ne!(ready.cache_key(), updated.cache_key());
    }

    #[test]
    fn projections_preserve_pending_tools_without_widening_scope() {
        let slot = Arc::new(ToolPublication::default());
        let mut base = registry(&["read", "bash"]);
        base.set_deferred_tools(Arc::new(DeferredTools {
            servers: vec![slot.clone()],
            ..DeferredTools::default()
        }));
        let base = Arc::new(base);
        let filtered = Arc::new(base.filtered(|name| name != "bash" && name != "mcp__a__write"));
        let extended = filtered
            .with_extra(Arc::new(Named("goal_complete")))
            .unwrap();
        let without = extended.without("read");
        assert!(
            slot.set(registry(&["mcp__a__read", "mcp__a__write"]))
                .is_ok()
        );
        assert_eq!(
            without.snapshot_extensions().names().collect::<Vec<_>>(),
            ["goal_complete", "mcp__a__read"]
        );
        assert!(without.get("mcp.a.write").is_none());
        assert!(base.get("mcp.a.write").is_some());
    }
}
