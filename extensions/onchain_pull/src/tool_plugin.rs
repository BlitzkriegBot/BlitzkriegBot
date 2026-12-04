//! `ToolPlugin` implementation for `blitzkrieg-onchain-pull`.
//!
//! Exposes on-chain dataset listing and Polymarket Data/Gamma/CLOB pull +
//! conversion through the unified `blitzkrieg_bk_contract::ToolPlugin` surface.

use crate::{FillSource, HttpFetcher, PullRequest, parse_time_arg, pull_and_convert};
use blitzkrieg_bk_contract::{
    BoxFuture, ToolActionSpec, ToolCapability, ToolCategory, ToolContext, ToolHealth,
    ToolInvokeRequest, ToolInvokeResponse, ToolPlugin,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// On-chain historical data puller packaged as a canonical [`ToolPlugin`].
#[derive(Debug, Default, Clone)]
pub struct OnchainPullToolPlugin;

impl OnchainPullToolPlugin {
    pub fn new() -> Self {
        Self
    }
}

fn list_manifest_datasets(dir: &Path) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.ends_with(".manifest.json") {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    out.push(json!({
                        "manifestPath": p.display().to_string(),
                        "manifest": v,
                    }));
                }
            }
        }
    }
    out
}

impl ToolPlugin for OnchainPullToolPlugin {
    fn name(&self) -> &str {
        "onchain_pull"
    }

    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::DataAcquisition
    }

    fn summary(&self) -> &str {
        "Polymarket Data/Gamma/CLOB on-chain history puller and backtest JSONL converter."
    }

    fn capabilities(&self) -> Vec<ToolCapability> {
        vec![
            ToolCapability::OneShot,
            ToolCapability::ReadsArchive,
            ToolCapability::NetworkIo,
        ]
    }

    fn actions(&self) -> Vec<ToolActionSpec> {
        vec![
            ToolActionSpec {
                name: "list".to_string(),
                summary: "List cached on-chain backtest datasets under data/onchain/.".to_string(),
                mutating: false,
                params_hint: json!({ "dataDir": "string?" }),
            },
            ToolActionSpec {
                name: "pull".to_string(),
                summary: "Pull wallet history and convert it into a backtest JSONL dataset."
                    .to_string(),
                mutating: true,
                params_hint: json!({
                    "wallet": "0x...",
                    "start": "YYYY-MM-DD or unix seconds",
                    "end": "YYYY-MM-DD or unix seconds",
                    "asset": "BTC?",
                    "market": "5m|15m?",
                    "pageLimit": 500,
                    "activityFile": "string?",
                    "dataDir": "string?"
                }),
            },
        ]
    }

    fn health_check<'a>(&'a self, ctx: &'a ToolContext) -> BoxFuture<'a, ToolHealth> {
        Box::pin(async move {
            let dir = ctx.workspace_root.join("data/onchain");
            ToolHealth {
                healthy: true,
                detail: if dir.exists() {
                    format!("onchain_pull ready (dataset dir: {})", dir.display())
                } else {
                    "onchain_pull ready (dataset dir will be created on first pull)".to_string()
                },
                checked_at_ms: blitzkrieg_bk_contract::net::now_ms(),
            }
        })
    }

    fn invoke<'a>(
        &'a self,
        ctx: &'a ToolContext,
        req: ToolInvokeRequest,
    ) -> BoxFuture<'a, Result<ToolInvokeResponse, String>> {
        Box::pin(async move {
            match req.action.as_str() {
                "list" => {
                    let dir = req
                        .params
                        .get("dataDir")
                        .and_then(Value::as_str)
                        .map(PathBuf::from)
                        .unwrap_or_else(|| ctx.workspace_root.join("data/onchain"));
                    let datasets = list_manifest_datasets(&dir);
                    let count = datasets.len();
                    Ok(ToolInvokeResponse {
                        ok: true,
                        action: req.action,
                        summary: format!("{count} on-chain dataset(s) found"),
                        data: Value::Array(datasets),
                        artifacts: Vec::new(),
                    })
                }
                "pull" => {
                    let p = &req.params;
                    let wallet = p
                        .get("wallet")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "pull requires `wallet`".to_string())?
                        .to_string();
                    let start_raw = p
                        .get("start")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "pull requires `start`".to_string())?;
                    let end_raw = p
                        .get("end")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "pull requires `end`".to_string())?;
                    let start_sec = parse_time_arg(start_raw).map_err(|e| format!("start: {e}"))?;
                    let end_sec = parse_time_arg(end_raw).map_err(|e| format!("end: {e}"))?;
                    let asset = p.get("asset").and_then(Value::as_str).map(String::from);
                    let market = p.get("market").and_then(Value::as_str).map(String::from);
                    let page_limit = p.get("pageLimit").and_then(Value::as_i64).unwrap_or(500);
                    let out_dir = p
                        .get("dataDir")
                        .and_then(Value::as_str)
                        .map(PathBuf::from)
                        .unwrap_or_else(|| ctx.workspace_root.join("data/onchain"));
                    let fill_source = match p.get("activityFile").and_then(Value::as_str) {
                        Some(path) => FillSource::ActivityFile(PathBuf::from(path)),
                        None => FillSource::TradesApi,
                    };
                    let pull_req = PullRequest {
                        wallet,
                        start_ms: start_sec * 1000,
                        end_ms: end_sec * 1000,
                        asset,
                        market,
                        out_dir,
                        page_limit,
                        fill_source,
                    };
                    let fetcher = HttpFetcher::new(150);
                    let outcome = pull_and_convert(&fetcher, &pull_req, &|_| {}).await?;
                    let artifacts = vec![
                        outcome.events_path.display().to_string(),
                        outcome.manifest_path.display().to_string(),
                    ];
                    Ok(ToolInvokeResponse {
                        ok: true,
                        action: req.action,
                        summary: format!(
                            "pulled {} fills -> {} ({} events, cache_hit={})",
                            outcome.trades,
                            outcome.events_path.display(),
                            outcome.events,
                            outcome.cache_hit
                        ),
                        data: json!({
                            "tradesPath": outcome.trades_path.display().to_string(),
                            "eventsPath": outcome.events_path.display().to_string(),
                            "manifestPath": outcome.manifest_path.display().to_string(),
                            "trades": outcome.trades,
                            "events": outcome.events,
                            "cacheHit": outcome.cache_hit,
                        }),
                        artifacts,
                    })
                }
                other => Err(format!("unsupported onchain_pull action `{other}`")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_bk_contract::ToolPluginRegistry;
    use std::sync::Arc;

    #[tokio::test]
    async fn onchain_pull_registers_and_lists_via_tool_plugin_api() {
        let mut reg = ToolPluginRegistry::new();
        reg.register(Arc::new(OnchainPullToolPlugin::new()))
            .unwrap();
        let info = reg.list();
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].name, "onchain_pull");
        assert_eq!(info[0].category, ToolCategory::DataAcquisition);

        let ctx = ToolContext::default();
        let resp = reg
            .invoke(
                "onchain_pull",
                &ctx,
                ToolInvokeRequest {
                    action: "list".to_string(),
                    params: json!({ "dataDir": "/tmp/nonexistent_onchain_dir_bk_test" }),
                },
            )
            .await
            .unwrap();
        assert!(resp.ok);
    }
}
