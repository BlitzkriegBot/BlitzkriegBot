//! PolySimulator market plugin (#454) — parasitic form.
//!
//! Bundles the market-plugin components behind the generic `MarketPlugin`
//! contract, with the network probe wired to [`crate::net_check`]. Everything
//! the core sees is the market-api boundary; all PolySimulator knowledge
//! lives in this crate.
//!
//! ⚠️ This venue is a SIMULATED exchange (paper-trading against live
//! Polymarket-shaped data), not a real one: fills are the venue engine's own
//! model, balances are play money. The declaration carries the
//! `simulated` capability bit so every surface that renders capabilities —
//! the plugin panel included — can label it honestly without any venue-named
//! special case (venue is data, #427).
//!
//! Parasitic shape: this plugin registers NO data feed and NO round
//! discovery of its own. Market data and rounds come from the polymarket
//! plugin's feed and discovery — declared to the API layer as
//! `feed_source = Some("polymarket")` (RFC-661 M2: the host multiplexes
//! ONE upstream stream to every consumer and re-registers each round batch
//! under this venue's own identity; RFC-661 M3 retired the engine-facing
//! mirror declaration with the whole engine bridge — the OME sees a
//! native venue). What remains here is
//! the order executor plus the settlement sweep. The executor is inert
//! without credentials, exactly like the sibling plugins:
//! [`crate::executor::spawn_if_configured`] returns `Ok(None)` when the
//! environment carries no `POLYSIM_API_KEY`, so dry-run and read-only
//! builds stay honest.
//!
//! Capabilities declared from what THIS extension exercises, not what the
//! venue advertises (§7.2: the declaration IS the transport contract at the
//! seam): the only remaining channel is the executor's REST polling, so the
//! plugin declares `SIMULATED` and nothing else.

use blitzkrieg_bk_contract::{
    BoxFuture, CoreResult, ExecutorConfig, MarketCapabilities, MarketHost, MarketMode,
    MarketPlugin, MarketStructure, MarketType, NetCheckReport, OrderExecutor,
};
use std::sync::Arc;

pub struct PolySimulatorPlugin;

impl PolySimulatorPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PolySimulatorPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketPlugin for PolySimulatorPlugin {
    fn name(&self) -> &str {
        "polysimulator"
    }
    fn required_credential_env(&self) -> &[&str] {
        &["POLYSIM_API_KEY"]
    }
    fn market_type(&self) -> MarketType {
        MarketType::Prediction
    }
    /// One mode: prediction on the binary outcome wheel, on a SIMULATED
    /// venue. The `simulated` bit is what lets any surface label this plugin
    /// "模拟盘" without a venue-named branch.
    fn declare_modes(&self) -> Vec<MarketMode> {
        vec![MarketMode {
            market_type: MarketType::Prediction,
            structure: Some(MarketStructure::BinaryOutcomeWheel),
            capabilities: MarketCapabilities::SIMULATED,
        }]
    }
    /// Undeclared on purpose: this plugin feeds no rounds of its own (the
    /// polymarket plugin's discovery owns the table rows), so no duration is
    /// wrong to offer. `None` = the panel filters nothing.
    fn supported_round_secs(&self) -> Option<Vec<i64>> {
        None
    }
    /// RFC-661 M2 — the API data-plane declaration: this plugin's market
    /// data EATS the polymarket plugin's upstream feed/discovery stream.
    /// The host reads this and never starts a second upstream connection
    /// for this plugin: the source plugin's feed/discovery pulls the
    /// upstream once, and every round batch is re-registered under THIS
    /// plugin's own venue identity (`(venue, token)` rows of its own — the
    /// OME sees a native venue). Constructive identity fact: PolySimulator
    /// IS a Polymarket simulator — its token ids are Polymarket's byte for
    /// byte. This is a data TOPOLOGY fact at the API layer; the engine reads
    /// no mirror/shadow anything (RFC-661 M3 retired the engine face — the
    /// OME cannot tell the parasite from a native venue).
    fn feed_source(&self) -> Option<&str> {
        Some("polymarket")
    }
    fn executor(&self) -> Option<&dyn OrderExecutor> {
        Some(&POLYSIM_EXECUTOR)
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
            rule_version: RuleVersionId::new("polysimulator:clob:v1"),
            effective_from_ms: 0,
            effective_until_ms: None,
            submission: OrderSubmissionRules {
                min_order_size: Decimal::ONE,
                max_order_size: None,
                quantity_step: Decimal::ONE,
                price_tick: Decimal::new(1, 2),
                min_notional: Some(Decimal::ONE),
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::LimitPostOnly,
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
            "polysimulator:caps:v1",
            CapabilitySupport {
                native_venue: false,
                local_simulated: false,
                on_chain_operation: false,
                account_authorized: false,
            },
            false,
            false,
            true,
            false,
            true,
            false,
        );
        caps.source = CapabilitySource::SimulatedProfile;
        caps
    }
    fn net_check(&self) -> BoxFuture<'_, NetCheckReport> {
        Box::pin(crate::net_check::probe())
    }
}

// ── Executor ─────────────────────────────────────────────────────────────────

struct PolySimExecutor;

static POLYSIM_EXECUTOR: PolySimExecutor = PolySimExecutor;

impl OrderExecutor for PolySimExecutor {
    fn name(&self) -> &str {
        "polysimulator-executor"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn MarketHost>,
        config: ExecutorConfig,
    ) -> BoxFuture<'a, CoreResult<()>> {
        Box::pin(async move {
            // Inert without credentials (dry-run / read-only builds), same
            // contract as the sibling bridges — start() still succeeds and
            // the core runs with no execution egress.
            crate::executor::spawn_if_configured(host, config).await?;
            Ok(())
        })
    }
}
