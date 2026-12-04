//! Tool plugin contract (`ToolPlugin`).
//!
//! Extends BlitzkriegBot's canonical plugin surface beyond trading venues
//! ([`crate::MarketPlugin`]) and notification channels ([`crate::NotifyPlugin`])
//! to cover autonomous, analytical, and data-acquisition tool plugins (such as
//! `extensions/onchain_pull` and `extensions/strategy_miner`).
//!
//! Design invariants:
//! - Leaf contract only: zero I/O, zero kernel internals, object-safe async via
//!   [`crate::BoxFuture`].
//! - Narrowed execution context ([`ToolContext`]): exposes workspace/state paths
//!   and an optional kernel IPC socket path, never private keys, signers, or OME
//!   state.
//! - Declarative action catalog ([`ToolActionSpec`]): CLI, gateway, and UI
//!   surfaces can introspect and invoke any registered tool plugin uniformly.

use crate::plugin::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// High-level classification for a [`ToolPlugin`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    /// Offline/on-chain market data acquisition and conversion.
    DataAcquisition,
    /// Autonomous strategy discovery, mutation, and backtest verification.
    StrategyMining,
    /// Quantitative diagnostics, attribution, and microstructure analytics.
    Analytics,
    /// Operational health, connectivity, and integrity diagnostics.
    Diagnostics,
    /// Third-party / custom tool category.
    Custom(String),
}

/// Capabilities declared by a [`ToolPlugin`] for UI/CLI discovery and safety gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCapability {
    OneShot,
    BackgroundDaemon,
    KernelIpcClosedLoop,
    ReadsArchive,
    WritesStrategies,
    NetworkIo,
}

/// One invocable action exposed by a [`ToolPlugin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolActionSpec {
    pub name: String,
    pub summary: String,
    /// Whether this action mutates files or live kernel state.
    pub mutating: bool,
    /// Lightweight JSON-schema-like parameter hint object.
    #[serde(default)]
    pub params_hint: Value,
}

/// Static + runtime descriptor for plugin registries, CLI listings, and WebUI cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolPluginInfo {
    pub name: String,
    pub version: String,
    pub category: ToolCategory,
    pub summary: String,
    pub capabilities: Vec<ToolCapability>,
    pub actions: Vec<ToolActionSpec>,
    pub enabled: bool,
}

/// Narrowed host execution context passed into [`ToolPlugin::invoke`] and
/// [`ToolPlugin::health_check`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolContext {
    pub workspace_root: PathBuf,
    pub state_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_socket: Option<PathBuf>,
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            workspace_root: PathBuf::from("."),
            state_dir: PathBuf::from("data/tools"),
            kernel_socket: None,
            dry_run: false,
        }
    }
}

/// Generic invocation envelope for any [`ToolPlugin`] action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInvokeRequest {
    pub action: String,
    #[serde(default)]
    pub params: Value,
}

/// Generic invocation outcome returned by a [`ToolPlugin`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInvokeResponse {
    pub ok: bool,
    pub action: String,
    pub summary: String,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

/// Health / readiness probe result for a [`ToolPlugin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolHealth {
    pub healthy: bool,
    pub detail: String,
    pub checked_at_ms: i64,
}

/// Canonical contract implemented by every BlitzkriegBot tool plugin.
pub trait ToolPlugin: Send + Sync {
    /// Stable unique identifier (snake_case, e.g. `"strategy_miner"`, `"onchain_pull"`).
    fn name(&self) -> &str;

    /// Semantic version string (typically `env!("CARGO_PKG_VERSION")`).
    fn version(&self) -> &str;

    /// Tool category for plugin registry grouping.
    fn category(&self) -> ToolCategory;

    /// Concise human-readable description.
    fn summary(&self) -> &str;

    /// Declared capabilities.
    fn capabilities(&self) -> Vec<ToolCapability> {
        vec![ToolCapability::OneShot]
    }

    /// Declared invocable actions.
    fn actions(&self) -> Vec<ToolActionSpec>;

    /// Static descriptor derived from the trait accessors.
    fn info(&self) -> ToolPluginInfo {
        ToolPluginInfo {
            name: self.name().to_string(),
            version: self.version().to_string(),
            category: self.category(),
            summary: self.summary().to_string(),
            capabilities: self.capabilities(),
            actions: self.actions(),
            enabled: true,
        }
    }

    /// Lightweight readiness check (read-only, non-blocking).
    fn health_check<'a>(&'a self, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolHealth> {
        Box::pin(async {
            ToolHealth {
                healthy: true,
                detail: "ready".to_string(),
                checked_at_ms: crate::net::now_ms(),
            }
        })
    }

    /// Execute one named action with structured JSON parameters.
    fn invoke<'a>(
        &'a self,
        ctx: &'a ToolContext,
        req: ToolInvokeRequest,
    ) -> BoxFuture<'a, Result<ToolInvokeResponse, String>>;
}

/// In-memory registry for discovering, inspecting, and invoking [`ToolPlugin`] instances.
#[derive(Default)]
pub struct ToolPluginRegistry {
    plugins: BTreeMap<String, Arc<dyn ToolPlugin>>,
}

impl ToolPluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool plugin. Returns `Err` if a plugin with the same name is already registered.
    pub fn register(&mut self, plugin: Arc<dyn ToolPlugin>) -> Result<(), String> {
        let name = plugin.name().to_string();
        if name.trim().is_empty() {
            return Err("tool plugin name must not be empty".to_string());
        }
        if self.plugins.contains_key(&name) {
            return Err(format!("duplicate tool plugin registration: `{name}`"));
        }
        self.plugins.insert(name, plugin);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn ToolPlugin>> {
        self.plugins.get(name).cloned()
    }

    pub fn list(&self) -> Vec<ToolPluginInfo> {
        self.plugins.values().map(|p| p.info()).collect()
    }

    pub fn invoke<'a>(
        &'a self,
        plugin_name: &'a str,
        ctx: &'a ToolContext,
        req: ToolInvokeRequest,
    ) -> BoxFuture<'a, Result<ToolInvokeResponse, String>> {
        let plugin = self.plugins.get(plugin_name).cloned();
        Box::pin(async move {
            let Some(p) = plugin else {
                return Err(format!("unknown tool plugin `{plugin_name}`"));
            };
            p.invoke(ctx, req).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyTool;

    impl ToolPlugin for DummyTool {
        fn name(&self) -> &str {
            "dummy_tool"
        }
        fn version(&self) -> &str {
            "0.1.0"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Diagnostics
        }
        fn summary(&self) -> &str {
            "Unit-test dummy tool plugin"
        }
        fn actions(&self) -> Vec<ToolActionSpec> {
            vec![ToolActionSpec {
                name: "ping".to_string(),
                summary: "Return pong".to_string(),
                mutating: false,
                params_hint: Value::Null,
            }]
        }
        fn invoke<'a>(
            &'a self,
            _ctx: &'a ToolContext,
            req: ToolInvokeRequest,
        ) -> BoxFuture<'a, Result<ToolInvokeResponse, String>> {
            Box::pin(async move {
                if req.action == "ping" {
                    Ok(ToolInvokeResponse {
                        ok: true,
                        action: req.action,
                        summary: "pong".to_string(),
                        data: serde_json::json!({ "pong": true }),
                        artifacts: Vec::new(),
                    })
                } else {
                    Err(format!("unsupported action `{}`", req.action))
                }
            })
        }
    }

    #[test]
    fn registry_registers_lists_and_rejects_duplicates() {
        let mut reg = ToolPluginRegistry::new();
        reg.register(Arc::new(DummyTool)).unwrap();
        assert!(reg.register(Arc::new(DummyTool)).is_err());
        let list = reg.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "dummy_tool");
        assert_eq!(list[0].category, ToolCategory::Diagnostics);
    }
}
