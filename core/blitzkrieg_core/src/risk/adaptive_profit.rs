//! Layer 2: Adaptive Profit Protection (`AdaptiveProfitProtection`).
//!
//! Dynamically protects unrealized gains using:
//! - Maximum Favorable Excursion (MFE) & Maximum Adverse Excursion (MAE)
//! - Peak drawdown giveback ratio (`(peak - current) / (peak - entry)`)
//! - Time-to-expiry compression (tightening giveback allowance near binary expiry)
//! - Orderbook liquidity health & thesis weakening awareness
//!
//! Strict safety invariants:
//! - **P0-1**: Emits only a structured [`RiskDecision`] carrying
//!   `RiskDecisionOrigin::AdaptiveProfitProtection` (`P3`). Zero venue order
//!   types, Maker/Taker flags, or limit-price leakage.
//! - **Integer-Only Shares**: `ReducePosition.target_reduce_shares` is always
//!   floored to a positive whole integer (`>= 1`).
//! - **No Fake Confidence**: Incomplete market data emits `confidence: None`
//!   and `RiskReasonCode::MissingCriticalData`.

use crate::risk::thesis_death::ThesisPositionContext;
use blitzkrieg_market_api::risk_decision::{
    ExitUrgency, MarketStateRef, RecommendedAction, RiskDecision, RiskDecisionOrigin,
    RiskReasonCode, ThesisHealthState,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Tunable parameters for [`AdaptiveProfitProtection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct AdaptiveProfitConfig {
    /// Minimum MFE (fraction of entry price, e.g. `0.08` = +8%) before profit
    /// protection arms.
    pub min_activation_mfe_pct: Decimal,
    /// Baseline allowed giveback fraction of MFE (e.g. `0.40` = 40% giveback).
    pub base_giveback_ratio: Decimal,
    /// Tighter giveback fraction applied during expiry compression.
    pub tight_giveback_ratio: Decimal,
    /// Seconds to expiry at or below which expiry compression activates.
    pub expiry_compression_sec: i64,
    /// Liquidity depth ratio (`current_bid_depth / entry_bid_depth`) below which
    /// giveback allowance tightens further.
    pub thin_liquidity_ratio: Decimal,
    /// Fraction of held shares to scale out on moderate profit-protection trigger
    /// (floored to whole integer shares >= 1).
    pub partial_reduce_fraction: Decimal,
    /// Decision TTL (ms).
    pub decision_ttl_ms: i64,
    /// Model version stamped on emitted `RiskDecision`s.
    pub model_version: String,
}

impl Default for AdaptiveProfitConfig {
    fn default() -> Self {
        Self {
            min_activation_mfe_pct: Decimal::new(8, 2),  // 8%
            base_giveback_ratio: Decimal::new(40, 2),    // 40%
            tight_giveback_ratio: Decimal::new(25, 2),   // 25%
            expiry_compression_sec: 45,                  // <= 45s to expiry
            thin_liquidity_ratio: Decimal::new(45, 2),   // < 45% of entry depth
            partial_reduce_fraction: Decimal::new(5, 1), // 50% scale-out
            decision_ttl_ms: 2_000,
            model_version: "sdare-profit-protect-v1.0".into(),
        }
    }
}

/// Snapshot of excursion, time-to-expiry, and liquidity state for one position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfitProtectionInput {
    pub entry_price: Decimal,
    pub current_price: Decimal,
    /// Highest favorable mark/bid observed since entry (MFE watermark).
    pub peak_price: Decimal,
    /// Lowest adverse mark/bid observed since entry (MAE watermark).
    pub trough_price: Decimal,
    pub time_to_expiry_sec: Option<i64>,
    pub entry_bid_depth: Decimal,
    pub current_bid_depth: Decimal,
    pub current_spread: Option<Decimal>,
    pub current_regime: String,
    pub thesis_state: ThesisHealthState,
    pub book_ts_ms: i64,
    pub observed_at_ms: i64,
    pub data_complete: bool,
}

/// Output of [`AdaptiveProfitProtection::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfitProtectionEvaluation {
    pub mfe_pct: Decimal,
    pub mae_pct: Decimal,
    pub giveback_ratio: Decimal,
    pub effective_giveback_cap: Decimal,
    pub decision: RiskDecision,
}

/// Layer 2 stateless adaptive profit protection evaluator.
#[derive(Debug, Clone, Default)]
pub struct AdaptiveProfitProtection {
    config: AdaptiveProfitConfig,
}

impl AdaptiveProfitProtection {
    pub fn new(config: AdaptiveProfitConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &AdaptiveProfitConfig {
        &self.config
    }

    /// Evaluates excursion, expiry compression, and liquidity to emit a P3
    /// [`RiskDecision`] (or P5 `Hold` when not triggered).
    pub fn evaluate(
        &self,
        ctx: &ThesisPositionContext,
        input: &ProfitProtectionInput,
    ) -> ProfitProtectionEvaluation {
        let now_ms = input.observed_at_ms;
        let valid_until_ms = now_ms.saturating_add(self.config.decision_ttl_ms.max(1));

        if !input.data_complete || input.entry_price <= Decimal::ZERO {
            let decision = RiskDecision {
                decision_id: ctx.decision_id.clone(),
                audit_correlation_id: ctx.audit_correlation_id.clone(),
                account_id: ctx.account_id.clone(),
                position_id: ctx.position_id.clone(),
                strategy_id: ctx.strategy_id.clone(),
                instrument_id: ctx.instrument_id.clone(),
                origin: RiskDecisionOrigin::AdaptiveProfitProtection,
                market_state: MarketStateRef {
                    regime: input.current_regime.clone(),
                    book_ts_ms: input.book_ts_ms,
                    input_snapshot_hash: ctx.input_snapshot_hash.clone(),
                    data_complete: false,
                    thesis_state: ThesisHealthState::Unknown,
                },
                model_version: self.config.model_version.clone(),
                observed_at_ms: now_ms,
                valid_until_ms,
                confidence: None,
                risk_score: Decimal::new(5, 1),
                alpha_decay_score: Decimal::ZERO,
                liquidity_score: Decimal::ZERO,
                expected_exit_cost: Decimal::ZERO,
                recommended_action: RecommendedAction::Hold,
                reason_codes: vec![RiskReasonCode::MissingCriticalData],
            };
            return ProfitProtectionEvaluation {
                mfe_pct: Decimal::ZERO,
                mae_pct: Decimal::ZERO,
                giveback_ratio: Decimal::ZERO,
                effective_giveback_cap: self.config.base_giveback_ratio,
                decision,
            };
        }

        let peak = input.peak_price.max(input.entry_price);
        let trough = input.trough_price.min(input.entry_price);
        let mfe_delta = (peak - input.entry_price).max(Decimal::ZERO);
        let mfe_pct = (mfe_delta / input.entry_price).round_dp(4);
        let mae_pct =
            ((input.entry_price - trough).max(Decimal::ZERO) / input.entry_price).round_dp(4);
        let unrealized_pct =
            ((input.current_price - input.entry_price) / input.entry_price).round_dp(4);

        let liquidity_score = if input.entry_bid_depth > Decimal::ZERO {
            (input.current_bid_depth / input.entry_bid_depth)
                .max(Decimal::ZERO)
                .min(Decimal::ONE)
                .round_dp(4)
        } else {
            Decimal::ONE
        };

        let expected_exit_cost = input
            .current_spread
            .unwrap_or(Decimal::ZERO)
            .max(Decimal::ZERO)
            .round_dp(6);

        let giveback_ratio = if mfe_delta > Decimal::ZERO {
            ((peak - input.current_price).max(Decimal::ZERO) / mfe_delta)
                .min(Decimal::ONE)
                .round_dp(4)
        } else {
            Decimal::ZERO
        };

        let mut reasons: Vec<RiskReasonCode> = Vec::new();
        let mut effective_cap = self.config.base_giveback_ratio;

        // Time-to-expiry compression tightens giveback tolerance near settlement.
        let expiry_compressed = input
            .time_to_expiry_sec
            .is_some_and(|s| s >= 0 && s <= self.config.expiry_compression_sec);
        if expiry_compressed {
            effective_cap = effective_cap.min(self.config.tight_giveback_ratio);
            reasons.push(RiskReasonCode::TimeToExpiryCompression);
        }

        // Thinning liquidity tightens profit protection further.
        let thin_liquidity = input.entry_bid_depth > Decimal::ZERO
            && liquidity_score < self.config.thin_liquidity_ratio;
        if thin_liquidity {
            effective_cap = (effective_cap - Decimal::new(5, 2)).max(Decimal::new(10, 2));
            reasons.push(RiskReasonCode::LiquidityDeteriorated);
        }

        // Weakening thesis tightens giveback cap.
        if input.thesis_state == ThesisHealthState::ThesisWeakening {
            effective_cap = (effective_cap - Decimal::new(5, 2)).max(Decimal::new(10, 2));
        }

        let armed = mfe_pct >= self.config.min_activation_mfe_pct;
        let triggered = armed && giveback_ratio >= effective_cap;

        let recommended_action = if triggered {
            reasons.push(RiskReasonCode::ProfitProtectionTriggered);
            let deep_giveback = giveback_ratio >= (effective_cap + Decimal::new(15, 2))
                || unrealized_pct <= Decimal::ZERO
                || (expiry_compressed && thin_liquidity);
            if deep_giveback {
                RecommendedAction::ExitPosition {
                    urgency: if thin_liquidity || expiry_compressed {
                        ExitUrgency::Critical
                    } else {
                        ExitUrgency::Elevated
                    },
                }
            } else {
                let target_shares = (ctx.held_shares * self.config.partial_reduce_fraction).floor();
                if target_shares >= Decimal::ONE && target_shares < ctx.held_shares {
                    RecommendedAction::ReducePosition {
                        target_reduce_shares: target_shares,
                        urgency: if expiry_compressed || thin_liquidity {
                            ExitUrgency::Elevated
                        } else {
                            ExitUrgency::Normal
                        },
                    }
                } else {
                    RecommendedAction::ExitPosition {
                        urgency: ExitUrgency::Elevated,
                    }
                }
            }
        } else {
            RecommendedAction::Hold
        };

        if reasons.is_empty() {
            reasons.push(RiskReasonCode::Custom("profit_protection_standby".into()));
        }

        let risk_score = if triggered {
            (giveback_ratio * Decimal::new(7, 1)
                + (Decimal::ONE - liquidity_score) * Decimal::new(3, 1))
            .min(Decimal::ONE)
            .round_dp(4)
        } else {
            (giveback_ratio * Decimal::new(4, 1))
                .min(Decimal::ONE)
                .round_dp(4)
        };

        let confidence = Some(
            (Decimal::new(65, 2)
                + if expiry_compressed {
                    Decimal::new(10, 2)
                } else {
                    Decimal::ZERO
                }
                + if thin_liquidity {
                    Decimal::new(10, 2)
                } else {
                    Decimal::ZERO
                })
            .min(Decimal::new(95, 2)),
        );

        let decision = RiskDecision {
            decision_id: ctx.decision_id.clone(),
            audit_correlation_id: ctx.audit_correlation_id.clone(),
            account_id: ctx.account_id.clone(),
            position_id: ctx.position_id.clone(),
            strategy_id: ctx.strategy_id.clone(),
            instrument_id: ctx.instrument_id.clone(),
            origin: RiskDecisionOrigin::AdaptiveProfitProtection,
            market_state: MarketStateRef {
                regime: input.current_regime.clone(),
                book_ts_ms: input.book_ts_ms,
                input_snapshot_hash: ctx.input_snapshot_hash.clone(),
                data_complete: true,
                thesis_state: input.thesis_state,
            },
            model_version: self.config.model_version.clone(),
            observed_at_ms: now_ms,
            valid_until_ms,
            confidence,
            risk_score,
            alpha_decay_score: if triggered {
                giveback_ratio
            } else {
                Decimal::ZERO
            },
            liquidity_score,
            expected_exit_cost,
            recommended_action,
            reason_codes: reasons,
        };

        ProfitProtectionEvaluation {
            mfe_pct,
            mae_pct,
            giveback_ratio,
            effective_giveback_cap: effective_cap,
            decision,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::risk_decision::RiskPriority;
    use rust_decimal_macros::dec;

    fn ctx() -> ThesisPositionContext {
        ThesisPositionContext {
            decision_id: "dec-pp-1".into(),
            audit_correlation_id: "corr-pp-1".into(),
            account_id: "acct-1".into(),
            position_id: "pos-1".into(),
            strategy_id: "early_impulse_5m_taker".into(),
            instrument_id: "tok-up".into(),
            held_shares: dec!(41),
            input_snapshot_hash: "snap-pp".into(),
        }
    }

    fn base_input() -> ProfitProtectionInput {
        ProfitProtectionInput {
            entry_price: dec!(0.50),
            current_price: dec!(0.56),
            peak_price: dec!(0.60),   // +20% MFE
            trough_price: dec!(0.49), // -2% MAE
            time_to_expiry_sec: Some(120),
            entry_bid_depth: dec!(200),
            current_bid_depth: dec!(180),
            current_spread: Some(dec!(0.01)),
            current_regime: "trending".into(),
            thesis_state: ThesisHealthState::ThesisAlive,
            book_ts_ms: 10_900,
            observed_at_ms: 11_000,
            data_complete: true,
        }
    }

    #[test]
    fn unarmed_below_mfe_threshold_holds() {
        let pp = AdaptiveProfitProtection::default();
        let mut input = base_input();
        input.peak_price = dec!(0.52); // +4% < 8%
        input.current_price = dec!(0.50);

        let eval = pp.evaluate(&ctx(), &input);
        assert_eq!(eval.decision.recommended_action, RecommendedAction::Hold);
        assert_eq!(eval.decision.priority(), RiskPriority::P5Hold);
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn moderate_giveback_emits_integer_only_p3_reduce_position() {
        let pp = AdaptiveProfitProtection::default();
        // peak=0.60, entry=0.50 -> mfe=0.10; current=0.56 -> giveback = 0.04/0.10 = 0.40 (>= 0.40 cap)
        let eval = pp.evaluate(&ctx(), &base_input());
        assert_eq!(eval.mfe_pct, dec!(0.2000));
        assert_eq!(eval.giveback_ratio, dec!(0.4000));
        assert_eq!(
            eval.decision.priority(),
            RiskPriority::P3AdaptiveProfitProtection
        );
        // 41 * 0.5 floored = 20 whole integer shares
        assert_eq!(
            eval.decision.recommended_action,
            RecommendedAction::ReducePosition {
                target_reduce_shares: dec!(20),
                urgency: ExitUrgency::Normal,
            }
        );
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::ProfitProtectionTriggered)
        );
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn expiry_compression_and_thin_liquidity_escalate_to_critical_full_exit() {
        let pp = AdaptiveProfitProtection::default();
        let mut input = base_input();
        input.time_to_expiry_sec = Some(20); // <= 45s -> cap tightens to 0.25
        input.current_bid_depth = dec!(60); // 30% < 45% -> cap tightens to 0.20
        input.current_price = dec!(0.575); // giveback = 0.025/0.10 = 0.25 >= 0.20

        let eval = pp.evaluate(&ctx(), &input);
        assert_eq!(eval.effective_giveback_cap, dec!(0.20));
        assert_eq!(
            eval.decision.recommended_action,
            RecommendedAction::ExitPosition {
                urgency: ExitUrgency::Critical,
            }
        );
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::TimeToExpiryCompression)
        );
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::LiquidityDeteriorated)
        );
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn incomplete_data_returns_hold_with_no_forged_confidence() {
        let pp = AdaptiveProfitProtection::default();
        let mut input = base_input();
        input.data_complete = false;

        let eval = pp.evaluate(&ctx(), &input);
        assert_eq!(eval.decision.confidence, None);
        assert_eq!(eval.decision.recommended_action, RecommendedAction::Hold);
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }
}
