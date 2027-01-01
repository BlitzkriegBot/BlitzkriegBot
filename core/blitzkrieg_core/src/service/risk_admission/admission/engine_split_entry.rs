//! Feature-flagged (`ALPHA_RISK_SPLIT_V1`) explicit entry pipeline separating
//! the Alpha Engine (smart routing, regime matching, strategy lifecycle, fair
//! value, signal conviction) from the Risk Engine (systemic caps, breakers,
//! exposure locks, panic/shock/toxic guards).
//!
//! Composition invariant (integer-only shares):
//! `final_shares = min(alpha_recommended_shares, risk_allowed_cap_shares)`.

use super::pipeline::AdmissionContext;
use super::*;
use crate::engine_split::{
    AlphaEntryDecision, EngineOrigin, RiskEntryVerdict, classify_stage3_rejection,
    compose_entry_size,
};

pub(super) type SplitEntryError = (EngineOrigin, String, CoreError);

fn integer_shares(size: Decimal) -> i64 {
    use rust_decimal::prelude::ToPrimitive;
    blitzkrieg_market_api::unified_execution::floor_binary_shares(size)
        .to_i64()
        .unwrap_or(0)
        .max(0)
}

impl Core {
    /// Computes whether an entry belongs to a market-neutral pair collector,
    /// market maker, atomic batch, or paired hold-to-settlement leg.
    pub(super) fn is_pair_or_arb_entry(
        &self,
        req: &OrderRequest,
        direction: crate::model::SignalDirection,
    ) -> bool {
        self.is_pair_collector_strategy(&req.strategy)
            || self.engine.as_ref().is_some_and(|e| {
                e.strategy_holds_to_settlement(&req.strategy)
                    && (self.positions.open_positions().iter().any(|p| {
                        p.asset == req.asset
                            && p.condition_id == req.condition_id
                            && p.strategy == req.strategy
                            && p.direction != direction
                    }) || self.ome.live_orders().into_iter().any(|o| {
                        o.side == Side::Buy
                            && o.status.is_live()
                            && o.asset == req.asset
                            && o.condition_id == req.condition_id
                            && o.strategy == req.strategy
                            && parse_direction(&o.direction) != direction
                    }))
            })
    }

    /// Evaluates Alpha Engine entry admission (routing, regime, strategy
    /// lifecycle, fair value, and high-conviction signal quality).
    /// Returns `(AlphaEntryDecision, optional_fair_prob_for_calibration)`.
    pub(super) fn evaluate_alpha_entry(
        &self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
        now_ms: i64,
    ) -> Result<(AlphaEntryDecision, Option<Decimal>), SplitEntryError> {
        let recommended_shares = integer_shares(req.size);
        let regime = self
            .token_regimes
            .get(&req.token_id)
            .map(|(_, machine)| format!("{:?}", machine.state()));

        if !ctx.entry_gates || req.side != Side::Buy || ctx.is_hedge_exit {
            return Ok((
                AlphaEntryDecision {
                    strategy_id: req.strategy.clone(),
                    regime,
                    admitted: true,
                    recommended_shares,
                    reason_code: "alpha.bypass_non_entry".to_string(),
                },
                None,
            ));
        }

        let direction = parse_direction(&req.direction);
        let is_pair_or_arb = self.is_pair_or_arb_entry(req, direction);
        match self.check_stage4_alpha_guards(req, now_ms, direction, is_pair_or_arb, true) {
            Ok(fv_prob) => Ok((
                AlphaEntryDecision {
                    strategy_id: req.strategy.clone(),
                    regime,
                    admitted: true,
                    recommended_shares,
                    reason_code: "alpha.admitted".to_string(),
                },
                fv_prob,
            )),
            Err(e) => {
                let (_, code) = classify_stage3_rejection(&e.message);
                let alpha_code = if code.starts_with("alpha.") {
                    code
                } else {
                    format!("alpha.{code}")
                };
                Err((EngineOrigin::AlphaEngine, alpha_code, e))
            }
        }
    }

    /// Evaluates Risk Engine entry admission (systemic breakers, exposure caps,
    /// loss-streak cooldown, spot panic/shock, condition dedup, toxic pause).
    pub(super) fn evaluate_risk_entry(
        &mut self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
        now_ms: i64,
    ) -> Result<RiskEntryVerdict, SplitEntryError> {
        let allowed_cap_shares = integer_shares(req.size);
        if !ctx.entry_gates || req.side != Side::Buy || ctx.is_hedge_exit {
            return Ok(RiskEntryVerdict {
                allowed: true,
                allowed_cap_shares,
                reason_code: "risk.bypass_non_entry".to_string(),
                hard_breaker: false,
            });
        }

        let direction = parse_direction(&req.direction);
        let is_pair_or_arb = self.is_pair_or_arb_entry(req, direction);
        if let Err(e) =
            self.check_stage3_core_risk_guards(ctx, req, now_ms, direction, is_pair_or_arb)
        {
            let (_, code) = classify_stage3_rejection(&e.message);
            let risk_code = if code.starts_with("risk.") {
                code
            } else {
                format!("risk.{code}")
            };
            return Err((EngineOrigin::RiskEngine, risk_code, e));
        }

        if let Err(e) = self.check_stage4_risk_guards(req, now_ms, direction, is_pair_or_arb, true)
        {
            let (_, code) = classify_stage3_rejection(&e.message);
            let risk_code = if code.starts_with("risk.") {
                code
            } else {
                format!("risk.{code}")
            };
            return Err((EngineOrigin::RiskEngine, risk_code, e));
        }

        Ok(RiskEntryVerdict {
            allowed: true,
            allowed_cap_shares,
            reason_code: "risk.admitted".to_string(),
            hard_breaker: false,
        })
    }

    /// Explicit PR-2 Stage-3 split path gated by `ALPHA_RISK_SPLIT_V1`:
    /// `evaluate_alpha_entry` -> `evaluate_risk_entry` -> `compose_entry_size`.
    /// Alpha can never raise a Risk cap; `req.size` is clamped downward only.
    pub(super) fn stage_entry_split_v1(
        &mut self,
        ctx: &AdmissionContext,
        req: &mut OrderRequest,
        now_ms: i64,
    ) -> Result<Option<Decimal>, SplitEntryError> {
        let (alpha, fv_prob) = self.evaluate_alpha_entry(ctx, req, now_ms)?;
        let risk = self.evaluate_risk_entry(ctx, req, now_ms)?;
        if ctx.entry_gates && req.side == Side::Buy && !ctx.is_hedge_exit {
            let composed = compose_entry_size(alpha.recommended_shares, risk.allowed_cap_shares);
            if composed.final_shares <= 0 {
                return Err((
                    EngineOrigin::RiskEngine,
                    "risk.zero_composed_size".to_string(),
                    CoreError::new(
                        CoreErrorCode::RiskRejected,
                        format!(
                            "risk.zero_composed_size: alpha={} risk={} composed=0 (strategy {})",
                            composed.alpha_recommended_shares,
                            composed.risk_allowed_cap_shares,
                            req.strategy
                        ),
                    ),
                ));
            }
            let capped = Decimal::from(composed.final_shares);
            if req.size > capped {
                req.size = capped;
            }
        }
        Ok(fv_prob)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_buy_req(strategy: &str, size: i64) -> OrderRequest {
        OrderRequest {
            token_id: "tok_btc_up".into(),
            condition_id: "cond_btc_split".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(82, 2),
            size: Decimal::from(size),
            internal_key: format!("split:{strategy}:1"),
            strategy: strategy.into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 1_798_140_000,
            account_id: AccountId::from("default"),
        }
    }

    #[test]
    fn split_v1_admits_clean_entry_and_preserves_integer_size() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        let mut req = sample_buy_req("btc_vol_breakout_5m_taker", 12);
        let now_ms = 1_798_140_060_000;
        let ctx = core.build_admission_context(&req, true, now_ms);

        let fv = core
            .stage_entry_split_v1(&ctx, &mut req, now_ms)
            .expect("clean entry should pass split v1");
        assert!(fv.is_none());
        assert_eq!(req.size, Decimal::from(12));
    }

    #[test]
    fn split_v1_attributes_lifecycle_retirement_to_alpha_engine() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        let strategy = "retired_alpha_strat";
        let now_ms = 1_798_140_060_000;
        core.lifecycle_registry
            .blacklist_strategy(strategy, Some("test_retire"), now_ms);

        let req = sample_buy_req(strategy, 10);
        let ctx = core.build_admission_context(&req, true, now_ms);

        let (origin, code, err) = core
            .evaluate_alpha_entry(&ctx, &req, now_ms)
            .expect_err("retired strategy must be rejected by Alpha Engine");
        assert_eq!(origin, EngineOrigin::AlphaEngine);
        assert!(code.starts_with("alpha."), "got code: {code}");
        assert!(err.message.contains("lifecycle_strategy_retired"));
    }

    #[test]
    fn split_v1_attributes_toxic_pause_to_risk_engine() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        let strategy = "paused_risk_strat";
        let now_ms = 1_798_140_060_000;
        core.toxic_paused_until_ms
            .insert(strategy.to_string(), now_ms + 60_000);

        let req = sample_buy_req(strategy, 10);
        let ctx = core.build_admission_context(&req, true, now_ms);

        let (origin, code, err) = core
            .evaluate_risk_entry(&ctx, &req, now_ms)
            .expect_err("toxic-paused strategy must be rejected by Risk Engine");
        assert_eq!(origin, EngineOrigin::RiskEngine);
        assert!(code.starts_with("risk."), "got code: {code}");
        assert!(err.message.contains("toxic_fill_rate_pause"));
    }

    #[test]
    fn split_v1_rejects_zero_size_fail_closed() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        let mut req = sample_buy_req("btc_vol_breakout_5m_taker", 0);
        let now_ms = 1_798_140_060_000;
        let ctx = core.build_admission_context(&req, true, now_ms);

        let (origin, code, _) = core
            .stage_entry_split_v1(&ctx, &mut req, now_ms)
            .expect_err("zero composed size must fail closed");
        assert_eq!(origin, EngineOrigin::RiskEngine);
        assert_eq!(code, "risk.zero_composed_size");
    }

    #[test]
    fn split_v1_compose_never_raises_risk_cap() {
        let composed = compose_entry_size(100, 15);
        assert_eq!(composed.final_shares, 15);
        assert_eq!(composed.limiting_engine, EngineOrigin::RiskEngine);

        let composed_alpha = compose_entry_size(10, 40);
        assert_eq!(composed_alpha.final_shares, 10);
        assert_eq!(composed_alpha.limiting_engine, EngineOrigin::AlphaEngine);
    }
}
