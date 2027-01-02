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

/// Execution-agnostic classification of why Layer P3 recommended an exit.
///
/// Layer 3 execution routing inspects this alongside analytical Fair Value to
/// choose 0%-fee post-only Maker profit harvesting vs fast lock-in, keeping
/// venue order types strictly out of `RiskDecision` (P0-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfitExitKind {
    #[default]
    None,
    /// Proactive on-the-way-up multi-tier profit tranche (Maker-first).
    ProactiveScaleOut { tier: u8, full_close: bool },
    /// Profit-protection giveback ratchet after reversal confirmation.
    GivebackRatchet,
}

/// Optional binary-contract geometry & Fair-Value context for SDARE 2.0
/// proactive profit scaling and EV-confirmed profit ratcheting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinaryProfitContext {
    pub holds_to_settlement: bool,
    pub opened_shares: Decimal,
    pub fair_prob: Option<Decimal>,
    pub strike_official: bool,
    pub proactive_enabled: bool,
    pub proactive_min_tl_sec: i64,
    pub ratchet_enabled: bool,
    pub ratchet_giveback_cap: Decimal,
    pub ratchet_max_fair_prob: Decimal,
}

impl Default for BinaryProfitContext {
    fn default() -> Self {
        Self {
            holds_to_settlement: false,
            opened_shares: Decimal::ZERO,
            fair_prob: None,
            strike_official: false,
            proactive_enabled: false,
            proactive_min_tl_sec: 75,
            ratchet_enabled: false,
            ratchet_giveback_cap: Decimal::new(55, 2),
            ratchet_max_fair_prob: Decimal::new(60, 2),
        }
    }
}

/// Output of [`AdaptiveProfitProtection::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfitProtectionEvaluation {
    pub mfe_pct: Decimal,
    pub mae_pct: Decimal,
    pub giveback_ratio: Decimal,
    pub effective_giveback_cap: Decimal,
    pub exit_kind: ProfitExitKind,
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
        self.evaluate_with_binary(ctx, input, None)
    }

    /// Evaluates binary-geometry proactive multi-tier profit scaling and
    /// Fair-Value-confirmed giveback ratcheting alongside baseline MFE giveback
    /// protection.
    pub fn evaluate_with_binary(
        &self,
        ctx: &ThesisPositionContext,
        input: &ProfitProtectionInput,
        binary_ctx: Option<&BinaryProfitContext>,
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
                exit_kind: ProfitExitKind::None,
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

        let mut exit_kind = ProfitExitKind::None;
        let mut recommended_action = RecommendedAction::Hold;
        let mut triggered = false;

        // 1. SDARE 2.0 proactive binary-geometry multi-tier profit scale-out.
        //    Uses `sold_frac = (opened - held) / opened` so tiers advance ONLY
        //    on confirmed fills and never double-sell or churn on unfilled rests.
        if let Some(bctx) = binary_ctx
            && bctx.proactive_enabled
            && input.current_price > input.entry_price
            && ctx.held_shares >= Decimal::from(5)
        {
            let tl_sec = input.time_to_expiry_sec.unwrap_or(i64::MAX);
            let opened = bctx.opened_shares.max(ctx.held_shares);
            let sold_frac = if opened > Decimal::ZERO {
                ((opened - ctx.held_shares) / opened).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            let rem_upside = (Decimal::ONE - input.entry_price).max(Decimal::new(1, 2));
            let u_now = ((input.current_price - input.entry_price) / rem_upside).round_dp(4);
            let gain_cents = input.current_price - input.entry_price;
            let min_lot = Decimal::from(5);

            // Tier 3: ceiling lock >= 0.97 with >= 60s left (never risk $0.97 -> $0.00).
            if tl_sec >= 60
                && input.current_price >= Decimal::new(97, 2)
                && gain_cents >= Decimal::new(3, 2)
            {
                triggered = true;
                exit_kind = ProfitExitKind::ProactiveScaleOut {
                    tier: 3,
                    full_close: true,
                };
                recommended_action = RecommendedAction::ExitPosition {
                    urgency: ExitUrgency::Normal,
                };
                reasons.push(RiskReasonCode::ProfitProtectionTriggered);
                reasons.push(RiskReasonCode::Custom("proactive_tp_tier3_ceiling".into()));
            } else if tl_sec >= bctx.proactive_min_tl_sec {
                // Tier 2: >= 0.94 (+4c) OR mid-band u >= 0.72 (+9c) -> trim 50% of remainder.
                let t2_hit = sold_frac < Decimal::new(62, 2)
                    && ((input.current_price >= Decimal::new(94, 2)
                        && gain_cents >= Decimal::new(4, 2))
                        || (input.entry_price < Decimal::new(78, 2)
                            && u_now >= Decimal::new(72, 2)
                            && gain_cents >= Decimal::new(9, 2)));
                // Tier 1: >= 0.90 (+2c) OR mid-band u >= 0.45 (+5c) -> size-scaled first trim.
                let t1_hit = sold_frac < Decimal::new(20, 2)
                    && ((input.current_price >= Decimal::new(90, 2)
                        && gain_cents >= Decimal::new(2, 2))
                        || (input.entry_price < Decimal::new(78, 2)
                            && u_now >= Decimal::new(45, 2)
                            && gain_cents >= Decimal::new(5, 2)));

                if t2_hit && (sold_frac >= Decimal::new(20, 2) || !t1_hit) {
                    let target = (ctx.held_shares * Decimal::new(50, 2)).floor();
                    if target >= min_lot && (ctx.held_shares - target) >= min_lot {
                        triggered = true;
                        exit_kind = ProfitExitKind::ProactiveScaleOut {
                            tier: 2,
                            full_close: false,
                        };
                        recommended_action = RecommendedAction::ReducePosition {
                            target_reduce_shares: target,
                            urgency: ExitUrgency::Normal,
                        };
                        reasons.push(RiskReasonCode::ProfitProtectionTriggered);
                        reasons.push(RiskReasonCode::Custom("proactive_tp_tier2".into()));
                    } else if input.current_price >= Decimal::new(95, 2) {
                        triggered = true;
                        exit_kind = ProfitExitKind::ProactiveScaleOut {
                            tier: 2,
                            full_close: true,
                        };
                        recommended_action = RecommendedAction::ExitPosition {
                            urgency: ExitUrgency::Normal,
                        };
                        reasons.push(RiskReasonCode::ProfitProtectionTriggered);
                        reasons.push(RiskReasonCode::Custom("proactive_tp_tier2_full".into()));
                    }
                } else if t1_hit {
                    // Larger positions scale out in more granular tranches (35% Heavy, 40% Medium, 5sh Small).
                    let ratio = if opened >= Decimal::from(40) {
                        Decimal::new(35, 2)
                    } else {
                        Decimal::new(40, 2)
                    };
                    let target = (ctx.held_shares * ratio).floor().max(min_lot);
                    if target >= min_lot && (ctx.held_shares - target) >= min_lot {
                        triggered = true;
                        exit_kind = ProfitExitKind::ProactiveScaleOut {
                            tier: 1,
                            full_close: false,
                        };
                        recommended_action = RecommendedAction::ReducePosition {
                            target_reduce_shares: target,
                            urgency: ExitUrgency::Normal,
                        };
                        reasons.push(RiskReasonCode::ProfitProtectionTriggered);
                        reasons.push(RiskReasonCode::Custom("proactive_tp_tier1".into()));
                    }
                }
            }
        }

        // 2. Giveback profit protection:
        //    - Binary `holds_to_settlement` positions use FV-confirmed ratcheting
        //      (never stopped out by a thin bid wick while Fair Value is intact).
        //    - Non-holder strategies preserve exact legacy MFE giveback rules.
        if !triggered {
            let is_binary_holder = binary_ctx.is_some_and(|b| b.holds_to_settlement);
            if is_binary_holder {
                if let Some(bctx) = binary_ctx
                    && bctx.ratchet_enabled
                {
                    let tl_sec = input.time_to_expiry_sec.unwrap_or(i64::MAX);
                    let rem_upside = (Decimal::ONE - input.entry_price).max(Decimal::new(1, 2));
                    let u_peak = ((peak - input.entry_price) / rem_upside).round_dp(4);
                    let peak_gain = peak - input.entry_price;
                    let binary_armed = tl_sec >= 45
                        && ((peak >= Decimal::new(90, 2) && peak_gain >= Decimal::new(3, 2))
                            || (u_peak >= Decimal::new(45, 2) && peak_gain >= Decimal::new(5, 2)));
                    let sharp_giveback = input.current_price > input.entry_price
                        && (giveback_ratio >= bctx.ratchet_giveback_cap
                            || input.current_price <= input.entry_price + Decimal::new(1, 2));
                    let fv_confirmed = if bctx.strike_official {
                        bctx.fair_prob.is_some_and(|fp| {
                            fp <= bctx.ratchet_max_fair_prob
                                || fp <= input.entry_price - Decimal::new(2, 2)
                        })
                    } else {
                        giveback_ratio >= bctx.ratchet_giveback_cap
                    };
                    if binary_armed && sharp_giveback && fv_confirmed {
                        triggered = true;
                        exit_kind = ProfitExitKind::GivebackRatchet;
                        reasons.push(RiskReasonCode::ProfitProtectionTriggered);
                        reasons.push(RiskReasonCode::Custom("fv_confirmed_profit_ratchet".into()));
                        recommended_action = RecommendedAction::ExitPosition {
                            urgency: if unrealized_pct <= Decimal::ZERO {
                                ExitUrgency::Critical
                            } else {
                                ExitUrgency::Elevated
                            },
                        };
                    }
                }
            } else {
                let armed = mfe_pct >= self.config.min_activation_mfe_pct;
                if armed && giveback_ratio >= effective_cap {
                    triggered = true;
                    exit_kind = ProfitExitKind::GivebackRatchet;
                    reasons.push(RiskReasonCode::ProfitProtectionTriggered);
                    let deep_giveback = giveback_ratio >= (effective_cap + Decimal::new(15, 2))
                        || unrealized_pct <= Decimal::ZERO
                        || (expiry_compressed && thin_liquidity);
                    recommended_action = if deep_giveback {
                        RecommendedAction::ExitPosition {
                            urgency: if thin_liquidity || expiry_compressed {
                                ExitUrgency::Critical
                            } else {
                                ExitUrgency::Elevated
                            },
                        }
                    } else {
                        let target_shares =
                            (ctx.held_shares * self.config.partial_reduce_fraction).floor();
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
                    };
                }
            }
        }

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
            exit_kind,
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

    #[test]
    fn proactive_binary_tranches_scale_out_by_sold_fraction_and_lock_ceiling() {
        let pp = AdaptiveProfitProtection::default();
        let mut c = ctx();
        c.held_shares = dec!(50);
        let mut input = base_input();
        input.entry_price = dec!(0.84);
        input.current_price = dec!(0.91);
        input.peak_price = dec!(0.91);
        input.time_to_expiry_sec = Some(140);

        let bctx = BinaryProfitContext {
            holds_to_settlement: true,
            opened_shares: dec!(50),
            fair_prob: Some(dec!(0.90)),
            strike_official: true,
            proactive_enabled: true,
            proactive_min_tl_sec: 75,
            ratchet_enabled: true,
            ratchet_giveback_cap: dec!(0.55),
            ratchet_max_fair_prob: dec!(0.60),
        };
        // Tier 1 at 0.91 on Heavy 50-share position -> 35% = 17 shares.
        let t1 = pp.evaluate_with_binary(&c, &input, Some(&bctx));
        assert_eq!(
            t1.exit_kind,
            ProfitExitKind::ProactiveScaleOut {
                tier: 1,
                full_close: false
            }
        );
        assert_eq!(
            t1.decision.recommended_action,
            RecommendedAction::ReducePosition {
                target_reduce_shares: dec!(17),
                urgency: ExitUrgency::Normal,
            }
        );

        // After Tier 1 fills (33 shares remaining, sold_frac=34%), at 0.94 -> Tier 2 (50% = 16 shares).
        c.held_shares = dec!(33);
        input.current_price = dec!(0.94);
        input.peak_price = dec!(0.94);
        let t2 = pp.evaluate_with_binary(&c, &input, Some(&bctx));
        assert_eq!(
            t2.exit_kind,
            ProfitExitKind::ProactiveScaleOut {
                tier: 2,
                full_close: false
            }
        );
        assert_eq!(
            t2.decision.recommended_action,
            RecommendedAction::ReducePosition {
                target_reduce_shares: dec!(16),
                urgency: ExitUrgency::Normal,
            }
        );

        // Tier 3 ceiling >= 0.97 with >= 60s left -> ExitPosition (full close).
        c.held_shares = dec!(17);
        input.current_price = dec!(0.97);
        input.peak_price = dec!(0.97);
        input.time_to_expiry_sec = Some(70);
        let t3 = pp.evaluate_with_binary(&c, &input, Some(&bctx));
        assert_eq!(
            t3.exit_kind,
            ProfitExitKind::ProactiveScaleOut {
                tier: 3,
                full_close: true
            }
        );
        assert!(matches!(
            t3.decision.recommended_action,
            RecommendedAction::ExitPosition { .. }
        ));
    }

    #[test]
    fn binary_ratchet_holds_healthy_wick_but_exits_fv_confirmed_reversal() {
        let pp = AdaptiveProfitProtection::default();
        let mut c = ctx();
        c.held_shares = dec!(30);
        let mut input = base_input();
        input.entry_price = dec!(0.84);
        input.peak_price = dec!(0.94);
        input.current_price = dec!(0.87); // 70% giveback from 0.94
        input.time_to_expiry_sec = Some(100);

        let mut bctx = BinaryProfitContext {
            holds_to_settlement: true,
            opened_shares: dec!(30),
            fair_prob: Some(dec!(0.89)), // Spot still strong -> do NOT sell wick!
            strike_official: true,
            proactive_enabled: false,
            proactive_min_tl_sec: 75,
            ratchet_enabled: true,
            ratchet_giveback_cap: dec!(0.55),
            ratchet_max_fair_prob: dec!(0.60),
        };
        let wick = pp.evaluate_with_binary(&c, &input, Some(&bctx));
        assert_eq!(wick.decision.recommended_action, RecommendedAction::Hold);

        // Now spot actually reverses so fair_prob drops to 0.54 -> ratchet exits before loss!
        bctx.fair_prob = Some(dec!(0.54));
        let rev = pp.evaluate_with_binary(&c, &input, Some(&bctx));
        assert_eq!(rev.exit_kind, ProfitExitKind::GivebackRatchet);
        assert!(matches!(
            rev.decision.recommended_action,
            RecommendedAction::ExitPosition { .. }
        ));
    }
}
