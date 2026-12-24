//! Chainlink 60s TWAP oracle plugin — registration seam for the core.

use blitzkrieg_bk_contract::{
    BoxFuture, CoreResult, DataFeed, DataFeedConfig, MarketCapabilities, MarketHost, MarketMode,
    MarketPlugin, MarketType, PluginRole, TokenId,
};
use std::sync::Arc;

pub struct ChainlinkPlugin;

impl ChainlinkPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ChainlinkPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketPlugin for ChainlinkPlugin {
    fn name(&self) -> &str {
        "chainlink"
    }

    fn role(&self) -> PluginRole {
        PluginRole::DataFeed
    }

    fn market_type(&self) -> MarketType {
        MarketType::Spot
    }

    /// Capabilities: websocket feed pushing 60-second Chainlink TWAP settlement
    /// reference prices to the host via `on_spot`. No orderbook snapshot and no
    /// execution — this is an oracle reference feed only.
    fn declare_modes(&self) -> Vec<MarketMode> {
        vec![MarketMode {
            market_type: MarketType::Spot,
            structure: None,
            capabilities: MarketCapabilities::WEBSOCKET_FEED,
        }]
    }

    /// Reference oracle feed has no trading rounds of its own.
    fn supported_round_secs(&self) -> Option<Vec<i64>> {
        None
    }

    fn round_labels(&self) -> &[(i64, &'static str)] {
        &[]
    }

    fn data_feed(&self) -> Option<&dyn DataFeed> {
        Some(&CHAINLINK_FEED)
    }

    /// PolyBolt官方 Chainlink 60s TWAP 行情订阅所需的 Polymarket L2 CLOB 凭证。
    /// 未配置时喂价循环仍会优雅降级而不阻塞 dry-run 启动，但 WebUI 会据此强制弹窗提示。
    fn required_credential_env(&self) -> &[&str] {
        &[
            "POLYMARKET_PRIVATE_KEY",
            "POLYMARKET_API_KEY",
            "POLYMARKET_SECRET",
            "POLYMARKET_PASSPHRASE",
        ]
    }
}

// ── Data feed ──────────────────────────────────────────────────────────────

struct ChainlinkDataFeed;

static CHAINLINK_FEED: ChainlinkDataFeed = ChainlinkDataFeed;

impl DataFeed for ChainlinkDataFeed {
    fn name(&self) -> &str {
        "chainlink"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn MarketHost>,
        config: DataFeedConfig,
        _initial_tokens: Vec<TokenId>,
    ) -> BoxFuture<'a, CoreResult<()>> {
        Box::pin(async move {
            // Always spawn the background loop even if boot-time `spot_assets`
            // is empty: the loop polls `host.spot_assets()` dynamically and
            // idles cleanly until the operator selects trading assets.
            // `chainlink_twap_loop` never returns (reconnects forever). It must
            // run on a background task so kernel boot is never blocked before
            // the IPC socket is bound.
            tokio::spawn(async move {
                crate::feed::chainlink_twap_loop(host, config.spot_assets).await
            });
            Ok(())
        })
    }
}

#[cfg(test)]
mod start_must_return_tests {
    fn data_feed_impl_src() -> &'static str {
        let src = include_str!("plugin.rs");
        let start = src
            .find("impl DataFeed for ChainlinkDataFeed")
            .expect("DataFeed impl");
        match src[start..].find("mod start_must_return_tests") {
            Some(rel) => &src[start..start + rel],
            None => &src[start..],
        }
    }

    /// `chainlink_twap_loop` never returns. Awaiting it in `DataFeed::start`
    /// blocks kernel boot so the IPC socket is never bound.
    #[test]
    fn start_spawns_the_loop_and_does_not_await_it() {
        let src = data_feed_impl_src();
        assert!(
            src.contains("tokio::spawn"),
            "DataFeed::start must spawn the never-returning chainlink_twap_loop so the kernel can bind its IPC socket"
        );
        assert!(
            !src.contains("match crate::feed::chainlink_twap_loop(host, config.spot_assets).await"),
            "DataFeed::start must not await chainlink_twap_loop as its own future"
        );
    }
}
