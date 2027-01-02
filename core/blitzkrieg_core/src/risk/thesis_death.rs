//! Layer 2: Thesis Death Detector (`ThesisDeathDetector`).
//!
//! Compares a position's immutable [`EntryThesisSnapshot`] against the live
//! [`MarketMicrostructureState`] across all 7 required structural dimensions:
//! 1. Orderbook imbalance vanished or flipped (`OrderbookImbalanceVanished`)
//! 2. Spot leading signal reversed (`SpotLeadReversed`)
//! 3. Liquidity structure deteriorated (`LiquidityDeteriorated`)
//! 4. Realized price impact exceeded expectation (`PriceImpactExceeded`)
//! 5. Market regime shifted (`RegimeShifted`)
//! 6. Strategy conditional expectancy decayed (`AlphaDecayDetected`)
//! 7. Original trading hypothesis invalidated (`ThesisInvalidated`)
//!
//! Strict safety invariants:
//! - **P0-1**: Emits only a structured [`RiskDecision`] (intent, integer-only
//!   share reduction, urgency, scores, reason codes). Never decides Maker/Taker,
//!   limit prices, or order slicing.
//! - **No Fake Confidence**: When `entry.data_complete == false` or
//!   `current.data_complete == false`, outputs [`ThesisHealthState::Unknown`]
//!   with `confidence: None` — never silently treats `Unknown` as `ThesisAlive`.

use blitzkrieg_market_api::risk_decision::{
    ExitUrgency, MarketStateRef, RecommendedAction, RiskDecision, RiskDecisionOrigin,
    RiskReasonCode, ThesisHealthState,
};
use blitzkrieg_market_api::thesis::{EntryThesisSnapshot, MarketMicrostructureState};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Tunable thresholds for [`ThesisDeathDetector`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ThesisDeathConfig {
    /// Minimum positive entry OBI required to treat OBI collapse as a thesis break.
    pub min_entry_obi: Decimal,
    /// Current OBI threshold at or below which entry OBI is considered vanished.
    pub obi_collapse_threshold: Decimal,
    /// Adverse spot lead reversal (bps) that invalidates a positive entry spot lead.
    pub spot_reversal_bps: Decimal,
    /// Minimum remaining bid depth ratio (`current / entry`) before liquidity collapse triggers.
    pub liquidity_collapse_ratio: Decimal,
    /// Spread widening multiplier (`current_spread / entry_spread`) triggering deterioration.
    pub spread_widening_mult: Decimal,
    /// Max allowed ratio of `realized_price_impact_bps / expected_price_impact_bps`.
    pub max_price_impact_ratio: Decimal,
    /// Alpha decay score threshold `[0, 1]` for `ThesisWeakening`.
    pub weakening_threshold: Decimal,
    /// Alpha decay score threshold `[0, 1]` for `ThesisDead`.
    pub dead_threshold: Decimal,
    /// Decision TTL (ms) stamped into `RiskDecision.valid_until_ms`.
    pub decision_ttl_ms: i64,
    /// Model version string stamped on emitted decisions.
    pub model_version: String,
}

impl Default for ThesisDeathConfig {
    fn default() -> Self {
        Self {
            min_entry_obi: Decimal::new(15, 2),           // 0.15
            obi_collapse_threshold: Decimal::ZERO,        // <= 0.00
            spot_reversal_bps: Decimal::new(8, 0),        // 8 bps adverse
            liquidity_collapse_ratio: Decimal::new(4, 1), // 40% of entry depth
            spread_widening_mult: Decimal::new(25, 1),    // 2.5x spread
            max_price_impact_ratio: Decimal::new(15, 1),  // 1.5x expected impact
            weakening_threshold: Decimal::new(40, 2),     // 0.40
            dead_threshold: Decimal::new(65, 2),          // 0.65
            decision_ttl_ms: 2_000,
            model_version: "sdare-thesis-death-v1.0".into(),
        }
    }
}

/// Position context required to construct a correlated `RiskDecision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThesisPositionContext {
    pub decision_id: String,
    pub audit_correlation_id: String,
    pub account_id: String,
    pub position_id: String,
    pub strategy_id: String,
    pub instrument_id: String,
    /// Whole shares currently held.
    pub held_shares: Decimal,
    /// Snapshot hash for audit reproducibility.
    pub input_snapshot_hash: String,
}

/// Detailed diagnostic output from [`ThesisDeathDetector::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThesisEvaluation {
    pub thesis_state: ThesisHealthState,
    pub decision: RiskDecision,
    pub triggered_dimensions: usize,
}

/// Layer 2 stateless detector comparing entry thesis vs live market state.
#[derive(Debug, Clone, Default)]
pub struct ThesisDeathDetector {
    config: ThesisDeathConfig,
}

impl ThesisDeathDetector {
    pub fn new(config: ThesisDeathConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ThesisDeathConfig {
        &self.config
    }

    /// Evaluate `entry` against `current` and emit a validated, P0-1-compliant
    /// [`RiskDecision`] carrying `RiskDecisionOrigin::ThesisDeathDetector` (`P2`).
    pub fn evaluate(
        &self,
        ctx: &ThesisPositionContext,
        entry: &EntryThesisSnapshot,
        current: &MarketMicrostructureState,
    ) -> ThesisEvaluation {
        self.evaluate_with_context(ctx, entry, current, None, None, false)
    }

    /// Horizon- and fair-value-aware Layer 2 thesis-death evaluation.
    ///
    /// Prevents microstructure-only false kills on healthy winners:
    /// - When analytical Asian TWAP `fair_prob >= 0.58` under an official strike,
    ///   the contract remains mathematically favored to settle at `$1.00`, so
    ///   orderbook OBI/depth flicker must not liquidate an eventual winner.
    /// - When the position is currently in profit (`current_price >= entry_price`)
    ///   and neither spot lead nor fair value has inverted, yields to Layer P3
    ///   (`AdaptiveProfitProtection`) for Maker-first profit scaling.
    /// - Inside the final 60s TWAP lock-in window (`time_to_expiry_sec <= 60`),
    ///   suppresses pure OBI/depth/spread noise unless spot or fair value confirms
    ///   an actual thesis collapse.
    pub fn evaluate_with_context(
        &self,
        ctx: &ThesisPositionContext,
        entry: &EntryThesisSnapshot,
        current: &MarketMicrostructureState,
        time_to_expiry_sec: Option<i64>,
        fair_prob: Option<Decimal>,
        strike_official: bool,
    ) -> ThesisEvaluation {
        let now_ms = current.observed_at_ms;
        let valid_until_ms = now_ms.saturating_add(self.config.decision_ttl_ms.max(1));

        // Fail-safe: incomplete data -> Unknown state, confidence = None, never ThesisAlive.
        if !entry.data_complete || !current.data_complete {
            let decision = RiskDecision {
                decision_id: ctx.decision_id.clone(),
                audit_correlation_id: ctx.audit_correlation_id.clone(),
                account_id: ctx.account_id.clone(),
                position_id: ctx.position_id.clone(),
                strategy_id: ctx.strategy_id.clone(),
                instrument_id: ctx.instrument_id.clone(),
                origin: RiskDecisionOrigin::ThesisDeathDetector,
                market_state: MarketStateRef {
                    regime: current.current_regime.clone(),
                    book_ts_ms: current.book_ts_ms,
                    input_snapshot_hash: ctx.input_snapshot_hash.clone(),
                    data_complete: false,
                    thesis_state: ThesisHealthState::Unknown,
                },
                model_version: self.config.model_version.clone(),
                observed_at_ms: now_ms,
                valid_until_ms,
                confidence: None,
                risk_score: Decimal::new(5, 1),
                alpha_decay_score: Decimal::new(5, 1),
                liquidity_score: Decimal::ZERO,
                expected_exit_cost: Decimal::ZERO,
                recommended_action: RecommendedAction::Hold,
                reason_codes: vec![RiskReasonCode::MissingCriticalData],
            };
            return ThesisEvaluation {
                thesis_state: ThesisHealthState::Unknown,
                decision,
                triggered_dimensions: 0,
            };
        }

        let mut reasons: Vec<RiskReasonCode> = Vec::new();
        let mut decay_accum = Decimal::ZERO;

        // 1. Orderbook imbalance vanished or flipped.
        if let (Some(e_obi), Some(c_obi)) = (entry.entry_obi, current.current_obi)
            && e_obi >= self.config.min_entry_obi
            && c_obi <= self.config.obi_collapse_threshold
        {
            reasons.push(RiskReasonCode::OrderbookImbalanceVanished);
            decay_accum += Decimal::new(25, 2);
        }

        // 2. Spot lead signal reversed.
        if let (Some(e_lead), Some(c_lead)) =
            (entry.entry_spot_lead_bps, current.current_spot_lead_bps)
            && e_lead > Decimal::ZERO
            && c_lead <= -self.config.spot_reversal_bps
        {
            reasons.push(RiskReasonCode::SpotLeadReversed);
            decay_accum += Decimal::new(30, 2);
        }

        // 3. Liquidity structure deteriorated (depth collapse or spread blowout).
        let depth_ratio = if entry.entry_bid_depth > Decimal::ZERO {
            (current.current_bid_depth / entry.entry_bid_depth).min(Decimal::ONE)
        } else {
            Decimal::ONE
        };
        let depth_collapsed = entry.entry_bid_depth > Decimal::ZERO
            && depth_ratio < self.config.liquidity_collapse_ratio;
        let spread_blown = match (entry.entry_spread, current.current_spread) {
            (Some(e_sp), Some(c_sp)) if e_sp > Decimal::ZERO => {
                c_sp >= e_sp * self.config.spread_widening_mult
            }
            _ => false,
        };
        if depth_collapsed || spread_blown {
            reasons.push(RiskReasonCode::LiquidityDeteriorated);
            decay_accum += Decimal::new(25, 2);
        }

        // 4. Price impact exceeded expectation.
        if let (Some(realized), Some(expected)) = (
            current.realized_price_impact_bps,
            current.expected_price_impact_bps,
        ) && expected > Decimal::ZERO
            && realized > expected * self.config.max_price_impact_ratio
        {
            reasons.push(RiskReasonCode::PriceImpactExceeded);
            decay_accum += Decimal::new(20, 2);
        }

        // 5. Market regime shifted.
        if !entry.entry_regime.is_empty()
            && entry.entry_regime != "unknown"
            && !current.current_regime.is_empty()
            && current.current_regime != entry.entry_regime
        {
            reasons.push(RiskReasonCode::RegimeShifted);
            decay_accum += Decimal::new(20, 2);
        }

        // 6. Strategy conditional expectancy decayed.
        if let (Some(e_edge), Some(c_exp)) = (
            entry.entry_expected_edge,
            current.current_conditional_expectancy,
        ) && e_edge > Decimal::ZERO
            && c_exp <= e_edge * Decimal::new(25, 2)
        {
            reasons.push(RiskReasonCode::AlphaDecayDetected);
            decay_accum += Decimal::new(25, 2);
        }

        let triggered_dimensions = reasons.len();
        let alpha_decay_score = decay_accum.min(Decimal::ONE).round_dp(4);
        let liquidity_score = depth_ratio.max(Decimal::ZERO).min(Decimal::ONE).round_dp(4);
        let expected_exit_cost = current
            .current_spread
            .unwrap_or(Decimal::ZERO)
            .max(Decimal::ZERO)
            .round_dp(6);

        let spot_reversed = reasons.contains(&RiskReasonCode::SpotLeadReversed);
        let fv_collapsed = strike_official && fair_prob.is_some_and(|fp| fp <= Decimal::new(45, 2));
        let winner_fv_intact =
            strike_official && fair_prob.is_some_and(|fp| fp >= Decimal::new(58, 2));
        let in_profit = current
            .current_price
            .is_some_and(|px| px > Decimal::ZERO && px >= entry.entry_price);
        let final_minute = time_to_expiry_sec.is_some_and(|tl| (0..=60).contains(&tl));

        // 7. Composite hypothesis invalidation, shielded against false-killing
        //    mathematically intact winners or profitable positions on pure
        //    orderbook microstructure flicker.
        let raw_state = if alpha_decay_score >= self.config.dead_threshold
            || triggered_dimensions >= 3
        {
            ThesisHealthState::ThesisDead
        } else if alpha_decay_score >= self.config.weakening_threshold || triggered_dimensions >= 2
        {
            ThesisHealthState::ThesisWeakening
        } else {
            ThesisHealthState::ThesisAlive
        };

        let suppressed_false_kill = raw_state != ThesisHealthState::ThesisAlive
            && (winner_fv_intact
                || (strike_official && in_profit && !spot_reversed && !fv_collapsed)
                || (final_minute && !spot_reversed && !fv_collapsed));

        let thesis_state = if suppressed_false_kill {
            if winner_fv_intact {
                reasons.push(RiskReasonCode::Custom("winner_fv_shield".into()));
            } else if in_profit {
                reasons.push(RiskReasonCode::Custom("profit_yields_to_p3".into()));
            } else {
                reasons.push(RiskReasonCode::Custom("final_minute_micro_shield".into()));
            }
            ThesisHealthState::ThesisAlive
        } else {
            if raw_state == ThesisHealthState::ThesisDead {
                reasons.push(RiskReasonCode::ThesisInvalidated);
            }
            raw_state
        };

        let risk_score = (alpha_decay_score * Decimal::new(7, 1)
            + (Decimal::ONE - liquidity_score) * Decimal::new(3, 1))
        .min(Decimal::ONE)
        .round_dp(4);

        // Confidence grows with corroborating dimensions, clamped to [0.55, 0.95].
        let confidence = Some(
            (Decimal::new(55, 2)
                + Decimal::from(triggered_dimensions as i64) * Decimal::new(10, 2))
            .min(Decimal::new(95, 2)),
        );

        let recommended_action = match thesis_state {
            ThesisHealthState::ThesisDead => RecommendedAction::ExitPosition {
                urgency: if triggered_dimensions >= 3 || liquidity_score < Decimal::new(3, 1) {
                    ExitUrgency::Critical
                } else {
                    ExitUrgency::Elevated
                },
            },
            ThesisHealthState::ThesisWeakening => {
                // Integer-only share reduction (50% floored to whole integer shares >= 1).
                let half_floor = (ctx.held_shares / Decimal::TWO).floor();
                if half_floor >= Decimal::ONE {
                    RecommendedAction::ReducePosition {
                        target_reduce_shares: half_floor,
                        urgency: ExitUrgency::Elevated,
                    }
                } else {
                    RecommendedAction::ExitPosition {
                        urgency: ExitUrgency::Normal,
                    }
                }
            }
            ThesisHealthState::ThesisAlive | ThesisHealthState::Unknown => RecommendedAction::Hold,
        };

        if reasons.is_empty() {
            reasons.push(RiskReasonCode::Custom("thesis_alive".into()));
        }

        let decision = RiskDecision {
            decision_id: ctx.decision_id.clone(),
            audit_correlation_id: ctx.audit_correlation_id.clone(),
            account_id: ctx.account_id.clone(),
            position_id: ctx.position_id.clone(),
            strategy_id: ctx.strategy_id.clone(),
            instrument_id: ctx.instrument_id.clone(),
            origin: RiskDecisionOrigin::ThesisDeathDetector,
            market_state: MarketStateRef {
                regime: current.current_regime.clone(),
                book_ts_ms: current.book_ts_ms,
                input_snapshot_hash: ctx.input_snapshot_hash.clone(),
                data_complete: true,
                thesis_state,
            },
            model_version: self.config.model_version.clone(),
            observed_at_ms: now_ms,
            valid_until_ms,
            confidence,
            risk_score,
            alpha_decay_score,
            liquidity_score,
            expected_exit_cost,
            recommended_action,
            reason_codes: reasons,
        };

        ThesisEvaluation {
            thesis_state,
            decision,
            triggered_dimensions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::risk_decision::RiskPriority;
    use rust_decimal_macros::dec;

    fn sample_ctx() -> ThesisPositionContext {
        ThesisPositionContext {
            decision_id: "dec-td-001".into(),
            audit_correlation_id: "corr-td-001".into(),
            account_id: "acct-1".into(),
            position_id: "pos-71".into(),
            strategy_id: "early_impulse_5m_taker".into(),
            instrument_id: "tok-up".into(),
            held_shares: dec!(71),
            input_snapshot_hash: "sha256:snap1".into(),
        }
    }

    fn sample_entry() -> EntryThesisSnapshot {
        EntryThesisSnapshot {
            entry_obi: Some(dec!(0.40)),
            entry_spread: Some(dec!(0.01)),
            entry_bid_depth: dec!(200),
            entry_ask_depth: dec!(80),
            entry_spot_price: Some(dec!(95000)),
            entry_spot_lead_bps: Some(dec!(12)),
            entry_regime: "trending".into(),
            entry_expected_edge: Some(dec!(0.04)),
            entry_price: dec!(0.50),
            captured_at_ms: 10_000,
            data_complete: true,
        }
    }

    fn sample_live_healthy() -> MarketMicrostructureState {
        MarketMicrostructureState {
            current_obi: Some(dec!(0.35)),
            current_spread: Some(dec!(0.01)),
            current_bid_depth: dec!(190),
            current_ask_depth: dec!(85),
            current_spot_price: Some(dec!(95020)),
            current_spot_lead_bps: Some(dec!(10)),
            current_regime: "trending".into(),
            current_conditional_expectancy: Some(dec!(0.035)),
            current_price: Some(dec!(0.52)),
            realized_price_impact_bps: Some(dec!(5)),
            expected_price_impact_bps: Some(dec!(6)),
            observed_at_ms: 11_000,
            book_ts_ms: 10_950,
            data_complete: true,
        }
    }

    #[test]
    fn healthy_market_stays_thesis_alive_and_holds() {
        let det = ThesisDeathDetector::default();
        let eval = det.evaluate(&sample_ctx(), &sample_entry(), &sample_live_healthy());
        assert_eq!(eval.thesis_state, ThesisHealthState::ThesisAlive);
        assert_eq!(eval.decision.recommended_action, RecommendedAction::Hold);
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn multi_dimension_collapse_triggers_thesis_dead_p2_exit() {
        let det = ThesisDeathDetector::default();
        let mut collapsed = sample_live_healthy();
        collapsed.current_obi = Some(dec!(-0.25)); // Dim 1: OBI vanished/flipped
        collapsed.current_spot_lead_bps = Some(dec!(-15)); // Dim 2: Spot lead reversed
        collapsed.current_bid_depth = dec!(40); // Dim 3: Liquidity deteriorated
        collapsed.current_regime = "trend_shock".into(); // Dim 5: Regime shifted

        let eval = det.evaluate(&sample_ctx(), &sample_entry(), &collapsed);
        assert_eq!(eval.thesis_state, ThesisHealthState::ThesisDead);
        assert_eq!(eval.decision.priority(), RiskPriority::P2ThesisDeath);
        assert!(matches!(
            eval.decision.recommended_action,
            RecommendedAction::ExitPosition {
                urgency: ExitUrgency::Critical
            }
        ));
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::OrderbookImbalanceVanished)
        );
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::SpotLeadReversed)
        );
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::LiquidityDeteriorated)
        );
        assert!(
            eval.decision
                .reason_codes
                .contains(&RiskReasonCode::ThesisInvalidated)
        );
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn weakening_thesis_emits_whole_integer_reduce_position() {
        let det = ThesisDeathDetector::default();
        let mut weak = sample_live_healthy();
        weak.current_obi = Some(dec!(-0.05)); // +0.25
        weak.current_regime = "choppy".into(); // +0.20 -> 0.45 (>= 0.40, < 0.65)

        let eval = det.evaluate(&sample_ctx(), &sample_entry(), &weak);
        assert_eq!(eval.thesis_state, ThesisHealthState::ThesisWeakening);
        // 71 / 2 floored = 35 whole integer shares
        assert_eq!(
            eval.decision.recommended_action,
            RecommendedAction::ReducePosition {
                target_reduce_shares: dec!(35),
                urgency: ExitUrgency::Elevated,
            }
        );
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn incomplete_data_returns_unknown_with_no_forged_confidence() {
        let det = ThesisDeathDetector::default();
        let mut stale = sample_live_healthy();
        stale.data_complete = false;

        let eval = det.evaluate(&sample_ctx(), &sample_entry(), &stale);
        assert_eq!(eval.thesis_state, ThesisHealthState::Unknown);
        assert!(!eval.thesis_state.is_confirmed_alive());
        assert_eq!(eval.decision.confidence, None);
        assert_eq!(
            eval.decision.reason_codes,
            vec![RiskReasonCode::MissingCriticalData]
        );
        assert_eq!(eval.decision.validate(11_500), Ok(()));
    }

    #[test]
    fn winner_fv_shield_blocks_microstructure_false_kill() {
        let det = ThesisDeathDetector::default();
        let entry = sample_entry();
        let mut live = sample_live_healthy();
        live.current_obi = Some(dec!(-0.20));
        live.current_bid_depth = dec!(30);
        live.current_regime = "volatile".into();
        live.current_price = Some(dec!(0.48));
        // Even with 3 microstructure dimensions triggered, fair_prob = 0.72 intact -> Hold.
        let eval = det.evaluate_with_context(
            &sample_ctx(),
            &entry,
            &live,
            Some(90),
            Some(dec!(0.72)),
            true,
        );
        assert_eq!(eval.thesis_state, ThesisHealthState::ThesisAlive);
        assert_eq!(eval.decision.recommended_action, RecommendedAction::Hold);
    }

    #[test]
    fn final_minute_microstructure_flicker_does_not_kill_winner_but_spot_collapse_does() {
        let det = ThesisDeathDetector::default();
        let entry = sample_entry();
        let mut live = sample_live_healthy();
        live.current_obi = Some(dec!(-0.15));
        live.current_bid_depth = dec!(40);
        live.current_price = Some(dec!(0.49));
        // Inside final 60s without spot reversal or FV collapse -> shielded.
        let shielded = det.evaluate_with_context(
            &sample_ctx(),
            &entry,
            &live,
            Some(40),
            Some(dec!(0.52)),
            true,
        );
        assert_eq!(shielded.thesis_state, ThesisHealthState::ThesisAlive);
        assert_eq!(
            shielded.decision.recommended_action,
            RecommendedAction::Hold
        );

        // When spot genuinely reverses and FV collapses -> ThesisDead fires.
        live.current_spot_lead_bps = Some(dec!(-15));
        live.current_conditional_expectancy = Some(dec!(-0.20));
        let collapsed = det.evaluate_with_context(
            &sample_ctx(),
            &entry,
            &live,
            Some(40),
            Some(dec!(0.30)),
            true,
        );
        assert_eq!(collapsed.thesis_state, ThesisHealthState::ThesisDead);
        assert!(matches!(
            collapsed.decision.recommended_action,
            RecommendedAction::ExitPosition { .. }
        ));
    }
}
