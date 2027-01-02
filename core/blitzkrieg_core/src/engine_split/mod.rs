//! Architectural contract types and classification helpers for the
//! Alpha Engine (smart routing & strategy entry/exit) vs.
//! Risk Engine (systemic risk limits, breakers & forced exits) split.
//!
//! Composition invariant:
//! `final_shares = min(alpha_recommended_shares, risk_allowed_cap_shares)`
//! with integer-only share quantities.

use serde::{Deserialize, Serialize};

/// Feature flag environment variable for gating explicit Alpha -> Risk entry
/// pipeline execution in subsequent PRs (default off in PR-1; zero behavior change).
pub const ALPHA_RISK_SPLIT_V1_ENV: &str = "ALPHA_RISK_SPLIT_V1";

/// Returns whether the `ALPHA_RISK_SPLIT_V1` feature flag is enabled.
pub fn alpha_risk_split_v1_enabled() -> bool {
    std::env::var(ALPHA_RISK_SPLIT_V1_ENV)
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

/// Identifies which engine owns a rejection, cap, or decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EngineOrigin {
    /// Smart routing, regime matching, strategy weights, entry timing, strategy-owned exits.
    #[serde(rename = "alpha_engine")]
    AlphaEngine,
    /// Systemic risk limits, portfolio/beta exposure caps, loss breakers, toxic-flow & hard stops.
    #[serde(rename = "risk_engine")]
    RiskEngine,
}

impl EngineOrigin {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::AlphaEngine => "alpha_engine",
            Self::RiskEngine => "risk_engine",
        }
    }
}

/// Identifies whether an exit was initiated by Alpha strategy logic or Risk systemic protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExitOrigin {
    /// Strategy-owned exit: target take-profit, trailing profit protection, thesis death, near-expiry.
    #[serde(rename = "alpha_strategy_exit")]
    AlphaStrategyExit,
    /// Systemic risk exit: hard stop-loss, protective hedge, emergency floor, kill/freeze, residual cleanup.
    #[serde(rename = "risk_systemic_exit")]
    RiskSystemicExit,
}

impl ExitOrigin {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::AlphaStrategyExit => "alpha_strategy_exit",
            Self::RiskSystemicExit => "risk_systemic_exit",
        }
    }
}

/// Unified exit orchestrator priority tiers: lower rank executes first.
/// Invariant: Risk systemic exits (`P0`/`P1`) ALWAYS preempt Alpha strategy exits (`P2`/`P3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ExitPriorityTier {
    /// Hard floor, emergency unwind, kill/freeze, breaker, toxic flow, residual cleanup.
    P0HardRisk = 0,
    /// Systemic stop-loss, protective hedge, counter-consensus, drawdown protection.
    P1SystemicRisk = 1,
    /// Alpha defensive strategy exit: thesis death, near-expiry unwind.
    P2AlphaDefensive = 2,
    /// Alpha profit exit: target take-profit, trailing stop, EV take-profit.
    P3AlphaProfit = 3,
}

impl ExitPriorityTier {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::P0HardRisk => "P0_hard_risk",
            Self::P1SystemicRisk => "P1_systemic_risk",
            Self::P2AlphaDefensive => "P2_alpha_defensive",
            Self::P3AlphaProfit => "P3_alpha_profit",
        }
    }
}

/// Maps an exit's `(ExitOrigin, reason_code)` to its orchestrator priority tier.
/// Guarantee: `RiskSystemicExit` always maps to `P0`/`P1`; `AlphaStrategyExit` always maps to `P2`/`P3`.
pub fn classify_exit_priority(origin: ExitOrigin, reason_code: &str) -> ExitPriorityTier {
    let lower = reason_code.to_ascii_lowercase();
    match origin {
        ExitOrigin::RiskSystemicExit => {
            if lower.contains("hard_floor")
                || lower.contains("emergency")
                || lower.contains("kill")
                || lower.contains("freeze")
                || lower.contains("breaker")
                || lower.contains("toxic")
                || lower.contains("residual")
            {
                ExitPriorityTier::P0HardRisk
            } else {
                ExitPriorityTier::P1SystemicRisk
            }
        }
        ExitOrigin::AlphaStrategyExit => {
            if lower.contains("thesis") || lower.contains("expiry") || lower.contains("near_expiry")
            {
                ExitPriorityTier::P2AlphaDefensive
            } else {
                ExitPriorityTier::P3AlphaProfit
            }
        }
    }
}

/// Output contract of the Alpha Engine for an entry candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlphaEntryDecision {
    pub strategy_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regime: Option<String>,
    pub admitted: bool,
    /// Integer-only recommended shares based on odds/signal quality.
    pub recommended_shares: i64,
    pub reason_code: String,
}

/// Output contract of the Risk Engine for an entry candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskEntryVerdict {
    pub allowed: bool,
    /// Integer-only maximum shares permitted by systemic risk limits.
    pub allowed_cap_shares: i64,
    pub reason_code: String,
    pub hard_breaker: bool,
}

/// Result of composing Alpha recommendation and Risk cap:
/// `final_shares = min(alpha_recommended_shares, risk_allowed_cap_shares)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposedEntrySizing {
    pub final_shares: i64,
    pub limiting_engine: EngineOrigin,
    pub alpha_recommended_shares: i64,
    pub risk_allowed_cap_shares: i64,
}

/// Composes Alpha recommended shares and Risk allowed cap shares using integer-only math.
/// Negative inputs are clamped to `0`.
pub fn compose_entry_size(
    alpha_recommended_shares: i64,
    risk_allowed_cap_shares: i64,
) -> ComposedEntrySizing {
    let alpha = alpha_recommended_shares.max(0);
    let risk = risk_allowed_cap_shares.max(0);
    let final_shares = alpha.min(risk);
    let limiting_engine = if risk < alpha {
        EngineOrigin::RiskEngine
    } else {
        EngineOrigin::AlphaEngine
    };
    ComposedEntrySizing {
        final_shares,
        limiting_engine,
        alpha_recommended_shares: alpha,
        risk_allowed_cap_shares: risk,
    }
}

/// Classifies a Stage-3 admission rejection string into `(EngineOrigin, reason_code)`
/// for dual-funnel observability without altering any trading or rejection behavior.
pub fn classify_stage3_rejection(err_msg: &str) -> (EngineOrigin, String) {
    let lower = err_msg.to_ascii_lowercase();

    // Explicit prefixed codes take precedence.
    if lower.contains("alpha.") {
        return (
            EngineOrigin::AlphaEngine,
            extract_code_token(&lower, "alpha."),
        );
    }
    if lower.contains("risk.") {
        return (
            EngineOrigin::RiskEngine,
            extract_code_token(&lower, "risk."),
        );
    }

    // Alpha Engine: smart routing, regime gating, strategy group/weight, entry timing.
    if lower.contains("smart_route")
        || lower.contains("smart route")
        || lower.contains("router")
        || lower.contains("route_block")
    {
        return (
            EngineOrigin::AlphaEngine,
            "alpha.smart_route_block".to_string(),
        );
    }
    if lower.contains("regime") {
        return (
            EngineOrigin::AlphaEngine,
            "alpha.regime_mismatch".to_string(),
        );
    }
    if lower.contains("strategy_disabled")
        || lower.contains("strategy_paused")
        || lower.contains("strategy_weight")
        || lower.contains("strategy_group")
    {
        return (EngineOrigin::AlphaEngine, "alpha.strategy_gate".to_string());
    }
    if lower.contains("odds_gate")
        || lower.contains("signal_quality")
        || lower.contains("entry_timing")
    {
        return (EngineOrigin::AlphaEngine, "alpha.signal_timing".to_string());
    }

    // Risk Engine: systemic caps, breakers, freeze/kill, toxic flow, A+B, cold start, sizing caps.
    if lower.contains("loss_breaker")
        || lower.contains("loss breaker")
        || lower.contains("lossbreaker")
        || lower.contains("daily_loss")
        || lower.contains("daily loss")
        || lower.contains("drawdown")
    {
        return (EngineOrigin::RiskEngine, "risk.loss_breaker".to_string());
    }
    if lower.contains("global_kill")
        || lower.contains("kill_switch")
        || lower.contains("account_freeze")
        || lower.contains("frozen")
    {
        return (EngineOrigin::RiskEngine, "risk.freeze_or_kill".to_string());
    }
    if lower.contains("toxic") {
        return (EngineOrigin::RiskEngine, "risk.toxic_flow".to_string());
    }
    if lower.contains("cold_start") || lower.contains("cold start") {
        return (EngineOrigin::RiskEngine, "risk.cold_start_cap".to_string());
    }
    if lower.contains("a+b") || lower.contains("a_plus_b") || lower.contains("ab_cost") {
        return (EngineOrigin::RiskEngine, "risk.ab_cost_redline".to_string());
    }
    if lower.contains("beta_exposure") || lower.contains("beta cap") {
        return (
            EngineOrigin::RiskEngine,
            "risk.beta_exposure_cap".to_string(),
        );
    }
    if lower.contains("share_amplification") {
        return (
            EngineOrigin::RiskEngine,
            "risk.share_amplification".to_string(),
        );
    }
    if lower.contains("heavy_tier")
        || lower.contains("notional")
        || lower.contains("max_order")
        || lower.contains("max_position")
        || lower.contains("portfolio")
        || lower.contains("exposure")
        || lower.contains("cap")
        || lower.contains("limit")
    {
        return (EngineOrigin::RiskEngine, "risk.exposure_or_cap".to_string());
    }
    if lower.contains("insufficient") || lower.contains("balance") || lower.contains("margin") {
        return (
            EngineOrigin::RiskEngine,
            "risk.balance_or_margin".to_string(),
        );
    }

    (EngineOrigin::RiskEngine, "risk.stage3_other".to_string())
}

fn extract_code_token(lower: &str, prefix: &str) -> String {
    if let Some(idx) = lower.find(prefix) {
        let rest = &lower[idx..];
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
            .collect();
        if token.len() > prefix.len() {
            return token;
        }
    }
    format!("{}other", prefix)
}

/// Infers `ExitOrigin` from an exit trigger reason string when no structured origin is present.
pub fn infer_exit_origin_from_reason(reason: &str) -> ExitOrigin {
    let lower = reason.to_ascii_lowercase();
    // Risk systemic markers checked first so hard risk exits are never misattributed to Alpha.
    if lower.contains("risk.")
        || lower.contains("hard_floor")
        || lower.contains("stop")
        || lower.contains("emergency")
        || lower.contains("protective")
        || lower.contains("counter_consensus")
        || lower.contains("wide_stop")
        || lower.contains("residual")
        || lower.contains("kill")
        || lower.contains("freeze")
        || lower.contains("breaker")
        || lower.contains("toxic")
        || lower.contains("drawdown")
        || lower.contains("hedge")
    {
        return ExitOrigin::RiskSystemicExit;
    }
    if lower.contains("alpha.")
        || lower.contains("take_profit")
        || lower.contains("profit_protect")
        || lower.contains("trailing_tp")
        || lower.contains("ev_tp")
        || lower.contains("thesis_death")
        || lower.contains("thesis")
        || lower.contains("near_expiry")
        || lower.contains("expiry")
        || lower.contains("strategy_exit")
        || lower.contains("_tp")
        || lower == "tp"
    {
        return ExitOrigin::AlphaStrategyExit;
    }
    ExitOrigin::RiskSystemicExit
}

/// Infers `ExitOrigin` from an order `internal_key` when auditing execution-stage exit events.
pub fn infer_exit_origin_from_key(internal_key: &str) -> ExitOrigin {
    infer_exit_origin_from_reason(internal_key)
}

/// Returns true when a parameter/knob name belongs to the Risk Engine baseline
/// (`RiskBaseline`). Alpha shadow evolution MUST NOT auto-rewrite these knobs;
/// changes require an independent risk baseline RFC and human approval.
pub fn is_risk_baseline_knob(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let normalized = lower.replace('-', "_");
    [
        "hard_stop",
        "stop_loss",
        "loss_breaker",
        "lossbreaker",
        "max_consecutive_loss",
        "max_daily_loss",
        "daily_loss",
        "max_order_notional",
        "max_position",
        "portfolio_cap",
        "exposure_cap",
        "beta_exposure",
        "ab_cost",
        "a_plus_b",
        "cold_start",
        "heavy_tier",
        "toxic_flow",
        "kill_switch",
        "global_kill",
        "account_freeze",
        "risk_baseline",
        "drawdown_limit",
    ]
    .iter()
    .any(|pattern| normalized.contains(pattern))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_entry_size_respects_min_and_limiting_engine() {
        let risk_capped = compose_entry_size(50, 20);
        assert_eq!(risk_capped.final_shares, 20);
        assert_eq!(risk_capped.limiting_engine, EngineOrigin::RiskEngine);
        assert_eq!(risk_capped.alpha_recommended_shares, 50);
        assert_eq!(risk_capped.risk_allowed_cap_shares, 20);

        let alpha_capped = compose_entry_size(15, 40);
        assert_eq!(alpha_capped.final_shares, 15);
        assert_eq!(alpha_capped.limiting_engine, EngineOrigin::AlphaEngine);

        let equal = compose_entry_size(30, 30);
        assert_eq!(equal.final_shares, 30);
        assert_eq!(equal.limiting_engine, EngineOrigin::AlphaEngine);

        let negative_clamped = compose_entry_size(-5, 10);
        assert_eq!(negative_clamped.final_shares, 0);
        assert_eq!(negative_clamped.alpha_recommended_shares, 0);
        assert_eq!(negative_clamped.limiting_engine, EngineOrigin::AlphaEngine);
    }

    #[test]
    fn classify_stage3_rejection_separates_alpha_and_risk() {
        assert_eq!(
            classify_stage3_rejection("smart_route blocked: regime mismatch"),
            (
                EngineOrigin::AlphaEngine,
                "alpha.smart_route_block".to_string()
            )
        );
        assert_eq!(
            classify_stage3_rejection("regime_gate rejected entry"),
            (
                EngineOrigin::AlphaEngine,
                "alpha.regime_mismatch".to_string()
            )
        );
        assert_eq!(
            classify_stage3_rejection("alpha.custom_gate: low odds"),
            (EngineOrigin::AlphaEngine, "alpha.custom_gate".to_string())
        );
        assert_eq!(
            classify_stage3_rejection("LossBreaker active for BTC"),
            (EngineOrigin::RiskEngine, "risk.loss_breaker".to_string())
        );
        assert_eq!(
            classify_stage3_rejection("A+B cost redline exceeded"),
            (EngineOrigin::RiskEngine, "risk.ab_cost_redline".to_string())
        );
        assert_eq!(
            classify_stage3_rejection("risk.beta_exposure_cap exceeded"),
            (
                EngineOrigin::RiskEngine,
                "risk.beta_exposure_cap".to_string()
            )
        );
        assert_eq!(
            classify_stage3_rejection("unknown stage3 rejection"),
            (EngineOrigin::RiskEngine, "risk.stage3_other".to_string())
        );
    }

    #[test]
    fn infer_exit_origin_distinguishes_alpha_and_risk() {
        assert_eq!(
            infer_exit_origin_from_reason("take_profit_target"),
            ExitOrigin::AlphaStrategyExit
        );
        assert_eq!(
            infer_exit_origin_from_reason("thesis_death_signal"),
            ExitOrigin::AlphaStrategyExit
        );
        assert_eq!(
            infer_exit_origin_from_reason("near_expiry_unwind"),
            ExitOrigin::AlphaStrategyExit
        );
        assert_eq!(
            infer_exit_origin_from_reason("hard_floor_stop_loss"),
            ExitOrigin::RiskSystemicExit
        );
        assert_eq!(
            infer_exit_origin_from_reason("protective_hedge_exit"),
            ExitOrigin::RiskSystemicExit
        );
        assert_eq!(
            infer_exit_origin_from_key("exit:ev_tp:BTC:123"),
            ExitOrigin::AlphaStrategyExit
        );
        assert_eq!(
            infer_exit_origin_from_key("exit:wide_stop:ETH:456"),
            ExitOrigin::RiskSystemicExit
        );
    }

    #[test]
    fn serde_roundtrip_engine_and_exit_origins() {
        let e = EngineOrigin::AlphaEngine;
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(json, "\"alpha_engine\"");
        assert_eq!(serde_json::from_str::<EngineOrigin>(&json).unwrap(), e);

        let x = ExitOrigin::RiskSystemicExit;
        let xjson = serde_json::to_string(&x).unwrap();
        assert_eq!(xjson, "\"risk_systemic_exit\"");
        assert_eq!(serde_json::from_str::<ExitOrigin>(&xjson).unwrap(), x);
    }

    #[test]
    fn exit_priority_tier_orders_risk_strictly_ahead_of_alpha() {
        let p0 = classify_exit_priority(ExitOrigin::RiskSystemicExit, "risk.exit.hard_floor");
        let p1 = classify_exit_priority(ExitOrigin::RiskSystemicExit, "risk.exit.stop_loss");
        let p2 = classify_exit_priority(ExitOrigin::AlphaStrategyExit, "alpha.exit.thesis_death");
        let p3 = classify_exit_priority(ExitOrigin::AlphaStrategyExit, "alpha.exit.take_profit");
        assert_eq!(p0, ExitPriorityTier::P0HardRisk);
        assert_eq!(p1, ExitPriorityTier::P1SystemicRisk);
        assert_eq!(p2, ExitPriorityTier::P2AlphaDefensive);
        assert_eq!(p3, ExitPriorityTier::P3AlphaProfit);
        assert!(p0 < p1 && p1 < p2 && p2 < p3);
    }
}
