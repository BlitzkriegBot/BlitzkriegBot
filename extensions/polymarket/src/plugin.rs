//! Polymarket market plugin.
//!
//! Bundles the three components (orderbook feed, Gamma discovery, CLOB executor)
//! behind the generic `MarketPlugin` contract. Everything the core sees is the
//! market-api boundary; all Polymarket/SDK knowledge lives in this crate.

use blitzkrieg_bk_contract::{
    BoxFuture, CoreError, CoreErrorCode, CoreResult, DataFeed, DataFeedConfig, DiscoveryConfig,
    ExecutorConfig, MarketCapabilities, MarketDiscovery, MarketHost, MarketMode, MarketPlugin,
    MarketStructure, MarketType, NetCheckReport, OrderExecutor, TokenId,
};
use std::sync::Arc;

pub struct PolymarketPlugin;

impl PolymarketPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PolymarketPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketPlugin for PolymarketPlugin {
    fn name(&self) -> &str {
        "polymarket"
    }
    fn required_credential_env(&self) -> &[&str] {
        // The executor reads these once at start (`exec.start`); the kernel
        // surfaces only their NAMES (issue 648 declaration, was a hardcoded
        // core-side match).
        &["POLYMARKET_PRIVATE_KEY", "POLYMARKET_FUNDER_ADDRESS"]
    }
    fn market_type(&self) -> MarketType {
        MarketType::Prediction
    }
    /// The market modes this plugin actually serves (§7.3): one mode —
    /// prediction on the binary outcome wheel (one settlement per round, two
    /// complementary tokens). Capabilities are declared from what THIS
    /// extension exercises, not what the venue advertises (§7.2: the design
    /// doc does not guess the bitmap for us):
    ///   - `websocket_feed`: market data reaches the core as PUSHED callbacks
    ///     — the feed task drives `on_book`/`on_spot` from its own connection
    ///     and a strategy never polls. The venue's market WS channel is
    ///     deliberately NOT used (see `feed.rs` for the bandwidth verdict);
    ///     the bit describes the delivery contract at the seam, not the venue
    ///     transport.
    ///   - `level2_snapshot`: `POST /books` returns full depth per token.
    ///   - `post_only`: the executor's maker path posts GTC limits through the
    ///     SDK's `post_only` flag (`venue.rs`).
    fn declare_modes(&self) -> Vec<MarketMode> {
        vec![MarketMode {
            market_type: MarketType::Prediction,
            structure: Some(MarketStructure::BinaryOutcomeWheel),
            capabilities: MarketCapabilities::WEBSOCKET_FEED
                | MarketCapabilities::LEVEL2_SNAPSHOT
                | MarketCapabilities::POST_ONLY,
        }]
    }
    /// The Gamma families this plugin currently routes. 5m/15m/1h use
    /// epoch slugs (`btc-updown-{5m|15m|1h}-{slotStart}`); daily uses
    /// `{asset}-updown-1d-{etNoonStart}`. Declared here so the panel's
    /// rounds editor and the discovery loop offer only durations that
    /// still resolve. 4h stays undeclared: its epoch slugs currently miss
    /// on Gamma. The UI label for 86400 remains `"daily"` (see
    /// `duration_label`); the slug token is `1d`.
    fn supported_round_secs(&self) -> Option<Vec<i64>> {
        Some(vec![300, 900, 3600, 86_400])
    }
    /// Labels for the declared families. Same vocabulary as
    /// `crate::gamma::duration_label` for these seconds; the readout of
    /// `round_duration.get` renders these strings.
    fn round_labels(&self) -> &[(i64, &'static str)] {
        &[(300, "5m"), (900, "15m"), (3600, "1h"), (86400, "daily")]
    }
    fn data_feed(&self) -> Option<&dyn DataFeed> {
        Some(&POLY_DATA_FEED)
    }
    fn discovery(&self) -> Option<&dyn MarketDiscovery> {
        Some(&POLY_DISCOVERY)
    }
    fn executor(&self) -> Option<&dyn OrderExecutor> {
        Some(&POLY_EXECUTOR)
    }
    fn instrument_rules(
        &self,
        instrument_id: &str,
        now_ms: i64,
    ) -> Option<blitzkrieg_bk_contract::unified_execution::InstrumentTradingRules> {
        use blitzkrieg_bk_contract::unified_execution::{
            FeeScheduleRule, FillReportRules, InstrumentTradingRules, OrderSubmissionRules,
            RuleVersionId, UnifiedOrderType,
        };
        use rust_decimal::Decimal;
        if instrument_id.trim().is_empty() {
            return None;
        }
        let rules = InstrumentTradingRules {
            venue_id: self.name().to_string(),
            instrument_id: instrument_id.to_string(),
            rule_version: RuleVersionId::new("polymarket:clob:v1"),
            effective_from_ms: 0,
            effective_until_ms: None,
            submission: OrderSubmissionRules {
                min_order_size: Decimal::from(5),
                max_order_size: None,
                quantity_step: Decimal::ONE,
                price_tick: Decimal::new(1, 2),
                min_notional: Some(Decimal::ONE),
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::LimitPostOnly,
                    UnifiedOrderType::FillOrKill,
                    UnifiedOrderType::FillAndKill,
                ],
                reduce_only_allows_below_min_size: false,
                full_close_allows_dust_sweep: false,
            },
            fill_report: FillReportRules {
                min_fill_size: None,
                fill_quantity_step: None,
            },
            fee_rules: FeeScheduleRule {
                maker_fee_bps: Decimal::ZERO,
                taker_fee_bps: Decimal::from(175),
                fee_curve_id: Some("binary_variance_curve".to_string()),
            },
        };
        rules.is_active_at(now_ms).then_some(rules)
    }
    fn venue_capabilities(
        &self,
        _account_id: &str,
    ) -> blitzkrieg_bk_contract::unified_execution::VenueCapabilities {
        use blitzkrieg_bk_contract::unified_execution::{
            CapabilitySource, CapabilitySupport, VenueCapabilities,
        };
        let mut caps = VenueCapabilities::from_legacy(
            self.name(),
            "polymarket:caps:v1",
            CapabilitySupport {
                native_venue: false,
                local_simulated: false,
                on_chain_operation: true,
                account_authorized: false,
            },
            false,
            false,
            true,
            true,
            true,
            true,
        );
        caps.source = CapabilitySource::StaticPlugin;
        caps
    }
    /// The four paths this venue needs — CLOB REST, Gamma, Binance spot and the
    /// authenticated fill stream — probed resolver-first. Read-only and
    /// credential-free; `crate::net_check` documents the shape and the ordering.
    fn net_check(&self) -> BoxFuture<'_, NetCheckReport> {
        Box::pin(crate::net_check::probe())
    }
}

// ── Data feed ────────────────────────────────────────────────────────────────

struct PolymarketDataFeed;

static POLY_DATA_FEED: PolymarketDataFeed = PolymarketDataFeed;

impl DataFeed for PolymarketDataFeed {
    fn name(&self) -> &str {
        "polymarket-orderbook"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn MarketHost>,
        _config: DataFeedConfig,
        initial_tokens: Vec<TokenId>,
    ) -> BoxFuture<'a, CoreResult<()>> {
        Box::pin(async move {
            // `spawn_feed` returns a handle immediately and drives the loops on
            // background tasks; register it so the host can re-subscribe tokens.
            let handle = crate::feed::spawn_feed(host.clone(), initial_tokens).await;
            host.install_subscription_control("polymarket", Arc::new(handle))
                .await;
            Ok(())
        })
    }
}

// ── Discovery ────────────────────────────────────────────────────────────────

struct PolymarketDiscovery;

static POLY_DISCOVERY: PolymarketDiscovery = PolymarketDiscovery;

impl MarketDiscovery for PolymarketDiscovery {
    fn name(&self) -> &str {
        "polymarket-gamma"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn MarketHost>,
        config: DiscoveryConfig,
    ) -> BoxFuture<'a, CoreResult<()>> {
        Box::pin(async move {
            // #1165 L3 (发现层全族覆盖): the discovery walks the plugin's own
            // DECLARED family table (`supported_round_secs`, the same face the
            // rounds editor offers) — never a single boot-grid family. The
            // config's `round_duration_sec` stays the boot's anchor family, but
            // discovery no longer narrows to it: a runtime grid override
            // selects among families whose rows are already in the table.
            let families = PolymarketPlugin
                .supported_round_secs()
                .unwrap_or_else(|| vec![config.round_duration_sec]);
            crate::discovery::spawn(host, config.assets, families, config.poll_sec);
            Ok(())
        })
    }
}

// ── Order executor ───────────────────────────────────────────────────────────

struct PolymarketExecutor;

static POLY_EXECUTOR: PolymarketExecutor = PolymarketExecutor;

impl OrderExecutor for PolymarketExecutor {
    fn name(&self) -> &str {
        "polymarket-clob"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn MarketHost>,
        config: ExecutorConfig,
    ) -> BoxFuture<'a, CoreResult<()>> {
        Box::pin(async move {
            // The bridge reads POLYMARKET_* from the environment itself and stays
            // inert when they are absent (dry runs, or live without keys).
            match crate::live::spawn_if_configured(host, config.markets).await {
                Ok(Some(_handle)) => Ok(()),
                Ok(None) => {
                    eprintln!("polymarket-extension: live bridge inert (no credentials)");
                    Ok(())
                }
                Err(e) => Err(CoreError::new(
                    CoreErrorCode::VenueError,
                    format!("live bridge failed to start: {e}"),
                )),
            }
        })
    }
}

#[cfg(test)]
mod round_labels_tests {
    use super::*;

    /// Anti-drift pin (issue 648, updated 2026-11-21): the declaration
    /// face lists the families this plugin currently routes (5m/15m/1h/
    /// daily). 4h is intentionally absent. A drift here is a UI-visible
    /// change to the rounds editor and the discovery loop.
    /// `crate::gamma::duration_label` must agree with every declared
    /// row — the two faces spell one venue vocabulary.
    #[test]
    fn declared_round_labels_match_the_routed_families() {
        let plugin = PolymarketPlugin;
        assert_eq!(
            plugin.supported_round_secs(),
            Some(vec![300, 900, 3600, 86_400])
        );
        let declared = plugin.round_labels();
        assert_eq!(
            declared,
            &[(300, "5m"), (900, "15m"), (3600, "1h"), (86400, "daily")],
            "the declaration must stay the live 5m/15m/1h/daily Gamma families"
        );
        // The slug vocabulary and the declaration face spell the SAME
        // names for every declared row.
        for (sec, label) in declared {
            assert_eq!(crate::gamma::duration_label(*sec), Some(*label));
        }
        assert_eq!(crate::gamma::duration_label(60), None);
    }

    #[test]
    fn instrument_rules_and_capabilities_are_declared() {
        let plugin = PolymarketPlugin;
        assert!(plugin.instrument_rules("", 1_000).is_none());
        let rules = plugin
            .instrument_rules("tok-up", 1_000)
            .expect("polymarket rules");
        assert_eq!(rules.venue_id, "polymarket");
        assert_eq!(rules.rule_version.0, "polymarket:clob:v1");
        assert_eq!(
            rules.submission.min_order_size,
            rust_decimal::Decimal::from(5)
        );
        assert_eq!(rules.submission.quantity_step, rust_decimal::Decimal::ONE);
        assert!(rules.fill_report.min_fill_size.is_none());

        let caps = plugin.venue_capabilities("acct-1");
        assert!(caps.auto_merge.on_chain_operation);
        assert!(!caps.auto_merge.account_authorized);
        assert!(!caps.auto_merge.can_execute_automatically());
        assert!(caps.order.post_only.allows_new_risk());
    }
}
