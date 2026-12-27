//! Phase 6: Dual-Track Shadow Verifier.
//!
//! Runs a deterministic L2 orderbook + order-intent stream simultaneously
//! through a shadow `UnifiedExecutionKernel + SimulatedExchange` track and
//! compares it against a reference execution track.
//!
//! Safety guarantee: the shadow track is strictly bound to `SimulatedExchange`
//! and can NEVER dispatch live orders.

use super::{UnifiedExecutionKernel, UnifiedOrderIntent, UnifiedRiskLimits};
use crate::sim_exchange::{SimBookLevel, SimExchangeConfig, SimulatedExchange};
use blitzkrieg_market_api::unified_execution::rules::InstrumentTradingRules;
use blitzkrieg_market_api::unified_execution::venue::ExecutionVenue;
use rust_decimal::Decimal;
use std::sync::Arc;

/// Deterministic step fed into both tracks during shadow verification.
#[derive(Debug, Clone)]
pub enum ShadowStep {
    BookUpdate {
        instrument_id: String,
        bids: Vec<SimBookLevel>,
        asks: Vec<SimBookLevel>,
        ts_ms: i64,
    },
    Submit(UnifiedOrderIntent),
    Cancel {
        account_id: String,
        client_order_id: blitzkrieg_market_api::unified_execution::ids::ClientOrderId,
        reason: String,
        ts_ms: i64,
    },
}

/// Parity report produced by [`DualTrackShadowVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowParityReport {
    pub steps_executed: usize,
    pub unified_orders_accepted: usize,
    pub unified_orders_rejected: usize,
    pub unified_available_usd: Decimal,
    pub unified_reserved_usd: Decimal,
    pub venue_available_usd: Decimal,
    pub venue_locked_usd: Decimal,
    pub cash_drift_usd: Decimal,
    pub fractional_fill_count: usize,
    pub ghost_zero_positions: usize,
    pub invariants_ok: bool,
    pub shadow_never_touched_live: bool,
}

impl ShadowParityReport {
    /// Strict equivalence verdict required before direct `FullLive` cutover.
    pub fn is_equivalent(&self) -> bool {
        self.steps_executed > 0
            && self.invariants_ok
            && self.cash_drift_usd.is_zero()
            && self.shadow_never_touched_live
            && self.fractional_fill_count == 0
            && self.ghost_zero_positions == 0
    }
}

/// Dual-track shadow runner verifying Core-to-Venue accounting parity and
/// invariant preservation without touching any Live venue.
pub struct DualTrackShadowVerifier {
    sim: Arc<SimulatedExchange>,
    kernel: UnifiedExecutionKernel,
    account_id: String,
}

impl DualTrackShadowVerifier {
    pub fn new(
        account_id: impl Into<String>,
        initial_cash_usd: Decimal,
        rules: Vec<InstrumentTradingRules>,
        sim_config: SimExchangeConfig,
        limits: UnifiedRiskLimits,
    ) -> Self {
        let account_id = account_id.into();
        let sim = Arc::new(SimulatedExchange::new(sim_config));
        for r in rules {
            sim.register_rules(r);
        }
        sim.seed_account_cash(&account_id, initial_cash_usd);
        let mut kernel = UnifiedExecutionKernel::new(sim.clone(), limits);
        kernel.seed_account_cash(&account_id, initial_cash_usd);
        Self {
            sim,
            kernel,
            account_id,
        }
    }

    pub async fn run(&mut self, steps: &[ShadowStep]) -> ShadowParityReport {
        let mut accepted = 0usize;
        let mut rejected = 0usize;
        let mut invariants_ok = true;

        for step in steps {
            match step {
                ShadowStep::BookUpdate {
                    instrument_id,
                    bids,
                    asks,
                    ts_ms,
                } => {
                    let _ = self.sim.apply_book_snapshot(
                        instrument_id,
                        bids.clone(),
                        asks.clone(),
                        *ts_ms,
                    );
                    let _ = self.kernel.poll_and_apply_reports(&self.account_id).await;
                }
                ShadowStep::Submit(intent) => {
                    match self.kernel.submit_intent(intent.clone()).await {
                        Ok(_) => accepted += 1,
                        Err(_) => rejected += 1,
                    }
                    let _ = self.kernel.poll_and_apply_reports(&self.account_id).await;
                }
                ShadowStep::Cancel {
                    account_id,
                    client_order_id,
                    reason,
                    ts_ms,
                } => {
                    let _ = self
                        .kernel
                        .request_cancel(account_id, client_order_id, reason, *ts_ms)
                        .await;
                    let _ = self.kernel.poll_and_apply_reports(&self.account_id).await;
                }
            }
            if self
                .kernel
                .verify_ledger_invariants(&self.account_id)
                .is_err()
            {
                invariants_ok = false;
            }
        }

        let rec = self
            .kernel
            .reconcile_with_venue(&self.account_id)
            .await
            .expect("shadow reconcile must succeed");
        let acct = self
            .kernel
            .account(&self.account_id)
            .expect("shadow account must exist");
        let core_total = acct.total_cash_usd();
        let venue_total = rec.snapshot.balances.venue_total_usd;
        let ghost_zero_positions = acct
            .positions
            .values()
            .filter(|p| p.quantity <= Decimal::ZERO)
            .count();
        let fractional_fill_count = acct
            .positions
            .values()
            .filter(|p| !p.quantity.fract().is_zero())
            .count();

        ShadowParityReport {
            steps_executed: steps.len(),
            unified_orders_accepted: accepted,
            unified_orders_rejected: rejected,
            unified_available_usd: acct.available_usd,
            unified_reserved_usd: acct.reserved_usd,
            venue_available_usd: rec.snapshot.balances.venue_available_usd,
            venue_locked_usd: rec.snapshot.balances.venue_locked_usd,
            cash_drift_usd: (venue_total - core_total).abs(),
            fractional_fill_count,
            ghost_zero_positions,
            invariants_ok,
            shadow_never_touched_live: self.kernel.venue().venue_id() == self.sim.venue_id(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::types::Side;
    use blitzkrieg_market_api::unified_execution::ids::{ClientOrderId, RuleVersionId};
    use blitzkrieg_market_api::unified_execution::rules::{
        FeeScheduleRule, FillReportRules, OrderSemantic, OrderSubmissionRules, UnifiedOrderType,
    };
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[tokio::test]
    async fn dual_track_shadow_verifier_achieves_zero_drift_and_blocks_fractional_dust() {
        let rules = InstrumentTradingRules {
            venue_id: "sim_exchange".to_string(),
            instrument_id: "tok-btc-up".to_string(),
            rule_version: RuleVersionId::new("sim:shadow:v1"),
            effective_from_ms: 0,
            effective_until_ms: None,
            submission: OrderSubmissionRules {
                min_order_size: dec("5"),
                max_order_size: Some(dec("1000")),
                quantity_step: dec("1"),
                price_tick: dec("0.01"),
                min_notional: Some(dec("1")),
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::LimitPostOnly,
                    UnifiedOrderType::FillAndKill,
                ],
                reduce_only_allows_below_min_size: false,
                full_close_allows_dust_sweep: false,
            },
            fill_report: FillReportRules {
                min_fill_size: Some(dec("1")),
                fill_quantity_step: Some(dec("1")),
            },
            fee_rules: FeeScheduleRule {
                maker_fee_bps: dec("0"),
                taker_fee_bps: dec("175"),
                fee_curve_id: Some("binary_variance_curve".to_string()),
            },
        };

        let mut verifier = DualTrackShadowVerifier::new(
            "shadow-acct",
            dec("500"),
            vec![rules],
            SimExchangeConfig::default(),
            UnifiedRiskLimits::default(),
        );

        let steps = vec![
            ShadowStep::BookUpdate {
                instrument_id: "tok-btc-up".to_string(),
                bids: vec![SimBookLevel {
                    price: dec("0.48"),
                    size: dec("50"),
                }],
                asks: vec![SimBookLevel {
                    price: dec("0.50"),
                    size: dec("12.7"), // fractional book depth -> only integer shares fill!
                }],
                ts_ms: 1_000,
            },
            // Sub-minimum fractional dust order -> rejected cleanly.
            ShadowStep::Submit(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new("sh-dust"),
                account_id: "shadow-acct".to_string(),
                instrument_id: "tok-btc-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec("0.50"),
                quantity: dec("0.5"),
                semantic: OrderSemantic::Open,
                created_at_ms: 1_010,
            }),
            // Compliant 10-share buy -> fills 10 shares immediately at 0.50.
            ShadowStep::Submit(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new("sh-buy-1"),
                account_id: "shadow-acct".to_string(),
                instrument_id: "tok-btc-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec("0.50"),
                quantity: dec("10"),
                semantic: OrderSemantic::Open,
                created_at_ms: 1_020,
            }),
            // Resting bid at 0.48 -> later cancelled cleanly.
            ShadowStep::Submit(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new("sh-buy-2"),
                account_id: "shadow-acct".to_string(),
                instrument_id: "tok-btc-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitPostOnly,
                price: dec("0.48"),
                quantity: dec("10"),
                semantic: OrderSemantic::Open,
                created_at_ms: 1_030,
            }),
            ShadowStep::Cancel {
                account_id: "shadow-acct".to_string(),
                client_order_id: ClientOrderId::new("sh-buy-2"),
                reason: "shadow_cancel".to_string(),
                ts_ms: 1_040,
            },
        ];

        let report = verifier.run(&steps).await;
        assert!(report.shadow_never_touched_live);
        assert!(report.invariants_ok);
        assert_eq!(report.unified_orders_accepted, 2);
        assert_eq!(report.unified_orders_rejected, 1);
        assert_eq!(report.cash_drift_usd, Decimal::ZERO);
        assert_eq!(report.unified_reserved_usd, Decimal::ZERO);
    }
}
