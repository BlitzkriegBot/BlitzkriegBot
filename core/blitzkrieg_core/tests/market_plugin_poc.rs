//! Zero-core-change MarketPlugin PoC test.
//!
//! Proves that a brand-new external market venue can be registered into
//! `MarketPluginRegistry`, advertise its capabilities and round families, and
//! stream normalized L2 orderbook updates into `CoreHost` without modifying
//! `blitzkrieg_core`.

use blitzkrieg_core::engine::{Engine, EngineConfig};
use blitzkrieg_core::market::host::CoreHost;
use blitzkrieg_core::market::registry::MarketPluginRegistry;
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_market_api::net::now_ms;
use blitzkrieg_market_api::{
    BookUpdate, BoxFuture, DataFeed, DataFeedConfig, MarketCapabilities, MarketHost, MarketMode,
    MarketPlugin, MarketStructure, MarketType, PluginRole, SubscriptionControl, TokenId,
};
use rust_decimal_macros::dec;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

struct NoopSubControl;
impl SubscriptionControl for NoopSubControl {
    fn set_tokens(&self, _tokens: Vec<TokenId>) {}
}

struct SyntheticSpotFeed;
impl DataFeed for SyntheticSpotFeed {
    fn name(&self) -> &str {
        "synthetic_venue_poc"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn MarketHost>,
        _config: DataFeedConfig,
        initial_tokens: Vec<TokenId>,
    ) -> BoxFuture<'a, Result<(), blitzkrieg_market_api::CoreError>> {
        Box::pin(async move {
            host.install_subscription_control(self.name(), Arc::new(NoopSubControl))
                .await;
            let token = initial_tokens
                .into_iter()
                .next()
                .unwrap_or_else(|| "SYNTH-BTC-YES".to_string());
            host.on_book(BookUpdate {
                token_id: token,
                bids: vec![(dec!(0.49), dec!(120))],
                asks: vec![(dec!(0.51), dec!(100))],
                ts_ms: now_ms(),
                min_order_size: None,
                source_ts_ms: None,
                source_priority: None,
            })
            .await;
            Ok(())
        })
    }
}

struct SyntheticVenuePlugin {
    feed: SyntheticSpotFeed,
}

impl MarketPlugin for SyntheticVenuePlugin {
    fn name(&self) -> &str {
        "synthetic_venue_poc"
    }

    fn market_type(&self) -> MarketType {
        MarketType::Prediction
    }

    fn role(&self) -> PluginRole {
        PluginRole::Exchange
    }

    fn data_feed(&self) -> Option<&dyn DataFeed> {
        Some(&self.feed)
    }

    fn supported_round_secs(&self) -> Option<Vec<i64>> {
        Some(vec![300, 900])
    }

    fn round_labels(&self) -> &[(i64, &'static str)] {
        &[(300, "5m"), (900, "15m")]
    }

    fn declare_modes(&self) -> Vec<MarketMode> {
        vec![MarketMode {
            market_type: MarketType::Prediction,
            structure: Some(MarketStructure::BinaryOutcomeWheel),
            capabilities: MarketCapabilities::LEVEL2_SNAPSHOT,
        }]
    }
}

#[tokio::test]
async fn new_market_plugin_registers_and_streams_l2_without_core_changes() {
    let registry = MarketPluginRegistry::new();
    registry.register(Box::new(SyntheticVenuePlugin {
        feed: SyntheticSpotFeed,
    }));

    assert!(
        registry.names().iter().any(|n| n == "synthetic_venue_poc"),
        "new market plugin must register cleanly in MarketPluginRegistry"
    );

    let plugin = registry
        .get("synthetic_venue_poc")
        .expect("registered plugin must be retrievable");
    let info = plugin.info();
    assert_eq!(info.name, "synthetic_venue_poc");
    assert!(info.has_data_feed);
    assert_eq!(info.supported_round_secs, Some(vec![300, 900]));
    assert!(
        info.capabilities
            .satisfies(MarketCapabilities::LEVEL2_SNAPSHOT)
    );

    let mut core_val = Core::new(CoreConfig {
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        ..Default::default()
    });
    core_val.enable_engine(Engine::new(EngineConfig::default()));
    let core = Arc::new(AsyncMutex::new(core_val));
    let host: Arc<dyn MarketHost> = Arc::new(CoreHost::new(core.clone()).with_max_tick_lag_ms(0));

    let feed = plugin
        .data_feed()
        .expect("synthetic plugin exposes DataFeed");
    feed.start(
        host,
        DataFeedConfig::default(),
        vec!["SYNTH-BTC-YES".to_string()],
    )
    .await
    .expect("synthetic DataFeed must stream into CoreHost");

    let guard = core.lock().await;
    let snap = guard
        .engine()
        .expect("engine must be installed")
        .book_snapshot("SYNTH-BTC-YES")
        .expect("CoreHost must ingest normalized L2 BookUpdate from new plugin");
    assert_eq!(snap.best_bid, dec!(0.49));
    assert_eq!(snap.best_ask, dec!(0.51));
}
