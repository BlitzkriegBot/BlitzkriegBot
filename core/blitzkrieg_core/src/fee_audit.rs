//! Fee receipt vs. model fee explicit audit line (P0-5) and live risk baseline
//! verification (P2-1) — Medallion Audit Stage 3 · Round 5.
//!
//! # Cash-truth discipline
//!
//! - Every closed [`TradeRecord`] carries both its booked fee (`fees_usd`) and
//!   the execution role flags (`was_maker_entry`, `was_maker_exit`) plus prices
//!   and shares. This module compares the booked fee against the kernel's
//!   single-source-of-truth fee schedule ([`crate::exit_policy::taker_fee_pct`])
//!   and surfaces two distinct anomaly classes:
//!   1. **Zero-fee taker leaks**: a non-maker leg booked with `fee_pct == 0`
//!      while notional is positive.
//!   2. **Material fee drift**: `|booked_fee_usd - model_fee_usd| >
//!      tolerance_usd` (default `$0.005`), indicating either a venue rebate/tier
//!      change or a stale model schedule that must be audited explicitly rather
//!      than silently absorbed into PnL.
//! - Pure, read-only, deterministic `Decimal` arithmetic: zero raw SQL, zero
//!   mutation of any ledger or frozen wire contract.

use crate::exit_policy::taker_fee_pct;
use crate::risk::RiskConfig;
use crate::shadow_evolution::{ImmutableConfig, guard::validate_immutable};
use crate::trade::TradeRecord;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Default per-trade fee drift tolerance in USD (`$0.005`).
pub const DEFAULT_FEE_DRIFT_TOLERANCE_USD: Decimal = dec!(0.005);

/// Configuration for [`audit_trade_fees`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeAuditConfig {
    /// Absolute USD tolerance above which a trade's `booked - model` fee drift
    /// is flagged as material (`>= 0`).
    #[serde(with = "crate::decimal")]
    pub tolerance_usd: Decimal,
}

impl Default for FeeAuditConfig {
    fn default() -> Self {
        Self {
            tolerance_usd: DEFAULT_FEE_DRIFT_TOLERANCE_USD,
        }
    }
}

impl FeeAuditConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.tolerance_usd < Decimal::ZERO {
            return Err(format!(
                "tolerance_usd must be >= 0, got {}",
                self.tolerance_usd
            ));
        }
        Ok(())
    }
}

/// Overall status of a fee audit pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeeAuditStatus {
    /// No closed trades in input ("unknown / empty", never silently reconciled).
    Empty,
    /// Zero taker-fee leaks and every trade within `tolerance_usd`.
    Reconciled,
    /// At least one zero-fee taker anomaly or material fee drift was found.
    DriftDetected,
}

/// One trade-level fee discrepancy or zero-fee taker anomaly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeAuditAnomaly {
    pub trade_id: String,
    pub strategy: String,
    pub venue: String,
    #[serde(with = "crate::decimal")]
    pub booked_fee_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub model_fee_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub drift_usd: Decimal,
    pub reason: String,
}

/// Full fee receipt vs. model fee audit report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeAuditReport {
    pub status: FeeAuditStatus,
    pub total_trades: u64,
    pub verified_trades: u64,
    pub unverified_trades: u64,
    #[serde(with = "crate::decimal")]
    pub total_booked_fees_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub total_model_fees_usd: Decimal,
    /// `total_booked_fees_usd - total_model_fees_usd` (positive = booked higher
    /// than model; negative = booked lower than model).
    #[serde(with = "crate::decimal")]
    pub total_drift_usd: Decimal,
    pub zero_fee_taker_anomalies: Vec<FeeAuditAnomaly>,
    pub material_drift_trades: Vec<FeeAuditAnomaly>,
}

fn is_unverified_trade(t: &TradeRecord) -> bool {
    let s = t.source.trim();
    s.eq_ignore_ascii_case("fallback") || s.eq_ignore_ascii_case("reconciled")
}

/// Compute the kernel's expected model fee for `t` from its role flags, prices,
/// and shares using [`taker_fee_pct`].
pub fn model_fee_usd(t: &TradeRecord) -> Decimal {
    let entry_fee =
        if t.was_maker_entry || t.entry_price <= Decimal::ZERO || t.shares <= Decimal::ZERO {
            Decimal::ZERO
        } else {
            taker_fee_pct(t.entry_price) / Decimal::ONE_HUNDRED * t.entry_price * t.shares
        };
    let exit_fee = if t.was_maker_exit || t.exit_price <= Decimal::ZERO || t.shares <= Decimal::ZERO
    {
        Decimal::ZERO
    } else {
        taker_fee_pct(t.exit_price) / Decimal::ONE_HUNDRED * t.exit_price * t.shares
    };
    entry_fee + exit_fee
}

/// Audit booked fees against the kernel's deterministic fee model across all
/// closed trades.
pub fn audit_trade_fees(
    trades: &[TradeRecord],
    cfg: &FeeAuditConfig,
) -> Result<FeeAuditReport, String> {
    cfg.validate()?;

    let mut total_trades = 0u64;
    let mut verified_trades = 0u64;
    let mut unverified_trades = 0u64;
    let mut total_booked = Decimal::ZERO;
    let mut total_model = Decimal::ZERO;
    let mut zero_fee_taker_anomalies = Vec::new();
    let mut material_drift_trades = Vec::new();

    for t in trades {
        total_trades += 1;
        if is_unverified_trade(t) {
            unverified_trades += 1;
        } else {
            verified_trades += 1;
        }

        let booked = t.fees_usd;
        let model = model_fee_usd(t);
        let drift = booked - model;
        total_booked += booked;
        total_model += model;

        let entry_taker_zero = !t.was_maker_entry
            && t.entry_fee_pct <= Decimal::ZERO
            && t.entry_price > Decimal::ZERO
            && t.shares > Decimal::ZERO
            && taker_fee_pct(t.entry_price) > Decimal::ZERO;
        let exit_taker_zero = !t.was_maker_exit
            && t.exit_fee_pct <= Decimal::ZERO
            && t.exit_price > Decimal::ZERO
            && t.shares > Decimal::ZERO
            && taker_fee_pct(t.exit_price) > Decimal::ZERO;

        if entry_taker_zero || exit_taker_zero {
            let legs = match (entry_taker_zero, exit_taker_zero) {
                (true, true) => "entry+exit",
                (true, false) => "entry",
                (false, true) => "exit",
                (false, false) => unreachable!(),
            };
            zero_fee_taker_anomalies.push(FeeAuditAnomaly {
                trade_id: t.id.clone(),
                strategy: t.strategy.clone(),
                venue: t.venue.clone(),
                booked_fee_usd: booked,
                model_fee_usd: model,
                drift_usd: drift,
                reason: format!("zero fee_pct booked on taker {legs} leg(s)"),
            });
        }

        if drift.abs() > cfg.tolerance_usd {
            material_drift_trades.push(FeeAuditAnomaly {
                trade_id: t.id.clone(),
                strategy: t.strategy.clone(),
                venue: t.venue.clone(),
                booked_fee_usd: booked,
                model_fee_usd: model,
                drift_usd: drift,
                reason: format!(
                    "|booked ({booked}) - model ({model})| = {} > tolerance {}",
                    drift.abs(),
                    cfg.tolerance_usd
                ),
            });
        }
    }

    let status = if total_trades == 0 {
        FeeAuditStatus::Empty
    } else if zero_fee_taker_anomalies.is_empty() && material_drift_trades.is_empty() {
        FeeAuditStatus::Reconciled
    } else {
        FeeAuditStatus::DriftDetected
    };

    Ok(FeeAuditReport {
        status,
        total_trades,
        verified_trades,
        unverified_trades,
        total_booked_fees_usd: total_booked,
        total_model_fees_usd: total_model,
        total_drift_usd: total_booked - total_model,
        zero_fee_taker_anomalies,
        material_drift_trades,
    })
}

/// Verify that a live risk baseline and immutable evolution risk spine
/// carry valid bounds (`max_order_notional >= 0`, where `0` = unlimited).
/// Pure read-only check — never mutates knobs.
pub fn verify_live_risk_baseline(
    risk: &RiskConfig,
    immutable: &ImmutableConfig,
) -> Result<(), Vec<String>> {
    let mut violations = Vec::new();
    if risk.max_order_notional < Decimal::ZERO {
        violations.push(format!(
            "RiskConfig.max_order_notional must be >= 0, got {}",
            risk.max_order_notional
        ));
    }
    if risk.min_price < Decimal::ZERO
        || risk.max_price > Decimal::ONE
        || risk.min_price >= risk.max_price
    {
        violations.push(format!(
            "RiskConfig price bounds must satisfy 0 <= min_price < max_price <= 1, got ({}, {}]",
            risk.min_price, risk.max_price
        ));
    }
    if let Err(e) = validate_immutable(immutable) {
        violations.push(format!("ImmutableConfig violation: {e}"));
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Human-readable Markdown summary for operator audit trails.
pub fn render_markdown(report: &FeeAuditReport) -> String {
    format!(
        "# Fee Receipt vs. Model Audit\n\n\
         Status: `{:?}` · trades {} ({} verified, {} unverified) · booked `${}` · model `${}` · drift `${}` · taker-zero anomalies {} · material drift trades {}\n",
        report.status,
        report.total_trades,
        report.verified_trades,
        report.unverified_trades,
        report.total_booked_fees_usd.round_dp(6),
        report.total_model_fees_usd.round_dp(6),
        report.total_drift_usd.round_dp(6),
        report.zero_fee_taker_anomalies.len(),
        report.material_drift_trades.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::default_account_id;

    fn sample_trade(
        id: &str,
        was_maker_entry: bool,
        was_maker_exit: bool,
        entry_fee_pct: Decimal,
        exit_fee_pct: Decimal,
        fees_usd: Decimal,
    ) -> TradeRecord {
        TradeRecord {
            id: id.into(),
            strategy: "spread_arb".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            token_id: format!("tok-{id}"),
            condition_id: format!("cond-{id}"),
            account_id: default_account_id(),
            entry_price: dec!(0.40),
            exit_price: dec!(0.60),
            shares: dec!(10),
            cost_usd: dec!(4.0),
            gross_pnl_usd: dec!(2.0),
            entry_fee_pct,
            exit_fee_pct,
            fees_usd,
            net_pnl_usd: dec!(2.0) - fees_usd,
            net_pnl_pct: dec!(45.0),
            hold_time_sec: 60,
            entry_time: 1_000,
            exit_time: 61_000,
            exit_reason: "take_profit".into(),
            was_maker_entry,
            was_maker_exit,
            market_price_at_entry: dec!(0.40),
            market_price_at_exit: dec!(0.60),
            high_pnl_pct: dec!(50.0),
            low_pnl_pct: dec!(-1.0),
            venue: "polymarket".into(),
            source: "venue".into(),
            original_fallback_price: None,
            price_source: String::new(),
            fallback_dust_shares: None,
        }
    }

    #[test]
    fn exact_model_fee_reconciles_cleanly() {
        let entry_pct = taker_fee_pct(dec!(0.40));
        let exit_pct = taker_fee_pct(dec!(0.60));
        let expected_fee = entry_pct / Decimal::ONE_HUNDRED * dec!(0.40) * dec!(10)
            + exit_pct / Decimal::ONE_HUNDRED * dec!(0.60) * dec!(10);
        let t = sample_trade("t1", false, false, entry_pct, exit_pct, expected_fee);
        let report = audit_trade_fees(&[t], &FeeAuditConfig::default()).unwrap();
        assert_eq!(report.status, FeeAuditStatus::Reconciled);
        assert_eq!(report.total_drift_usd, Decimal::ZERO);
        assert!(report.zero_fee_taker_anomalies.is_empty());
        assert!(report.material_drift_trades.is_empty());
        assert!(render_markdown(&report).contains("Reconciled"));
    }

    #[test]
    fn zero_fee_taker_and_material_drift_are_flagged_explicitly() {
        // Taker entry + taker exit booked with 0% fee and $0.00 fees_usd!
        let leaky = sample_trade(
            "t-leak",
            false,
            false,
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::ZERO,
        );
        let report = audit_trade_fees(&[leaky], &FeeAuditConfig::default()).unwrap();
        assert_eq!(report.status, FeeAuditStatus::DriftDetected);
        assert_eq!(report.zero_fee_taker_anomalies.len(), 1);
        assert!(
            report.zero_fee_taker_anomalies[0]
                .reason
                .contains("entry+exit")
        );
        assert_eq!(report.material_drift_trades.len(), 1);
        assert!(report.total_drift_usd < Decimal::ZERO);
    }

    #[test]
    fn empty_sample_reports_empty_not_reconciled() {
        let report = audit_trade_fees(&[], &FeeAuditConfig::default()).unwrap();
        assert_eq!(report.status, FeeAuditStatus::Empty);
    }

    #[test]
    fn default_live_risk_baseline_passes_and_zero_cap_fails() {
        assert!(
            verify_live_risk_baseline(&RiskConfig::default(), &ImmutableConfig::default()).is_ok()
        );

        let broken_risk = RiskConfig {
            max_order_notional: Decimal::NEGATIVE_ONE,
            ..RiskConfig::default()
        };
        let err = verify_live_risk_baseline(&broken_risk, &ImmutableConfig::default())
            .expect_err("negative notional cap must fail live baseline check");
        assert!(err.iter().any(|m| m.contains("max_order_notional")));
    }
}
