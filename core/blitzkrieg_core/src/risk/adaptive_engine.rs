//! Layer 2 Orchestrator: `AdaptiveRiskEngine`.
//!
//! Combines `ThesisDeathDetector` (`P2`) and `AdaptiveProfitProtection` (`P3`)
//! into a single unified Layer 2 evaluation pipeline, arbitrates intra-layer
//! priorities (`P2 > P3 > P5`), and hands the resulting advisory `RiskDecision`
//! to Layer 1 (`HardRiskKernel::evaluate`) so `P0`/`P1` hard controls always
//! retain non-bypassable supremacy.
//!
//! Also maintains a bounded per-position telemetry cache (`PositionAdaptiveSnapshot`)
//! that powers the Two-World Risk API & UI ("Safety Kernel" + "Adaptive Intelligence").

use crate::risk::adaptive_profit::{
    AdaptiveProfitConfig, AdaptiveProfitProtection, ProfitProtectionInput,
};
use crate::risk::counterfactual::{CounterfactualExitEvaluator, CounterfactualReport};
use crate::risk::hard_kernel::{
    AdaptiveControlMode, DecisionAuditEntry, DecisionDisposition, HardRiskKernel, HardRiskSnapshot,
    KernelArbitrationResult,
};
use crate::risk::thesis_death::{ThesisDeathConfig, ThesisDeathDetector, ThesisPositionContext};
use blitzkrieg_market_api::risk_decision::{
    ExitRiskState, RecommendedAction, RiskDecision, RiskPriority, RiskReasonCode, ThesisHealthState,
};
use blitzkrieg_market_api::thesis::{EntryThesisSnapshot, MarketMicrostructureState};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Per-position live Adaptive Intelligence snapshot for Risk API / UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PositionAdaptiveSnapshot {
    pub account_id: String,
    pub position_id: String,
    pub strategy_id: String,
    pub instrument_id: String,
    pub thesis_state: ThesisHealthState,
    pub regime: String,
    pub alpha_decay_score: Decimal,
    pub liquidity_score: Decimal,
    pub risk_score: Decimal,
    pub confidence: Option<Decimal>,
    pub mfe_pct: Option<Decimal>,
    pub mae_pct: Option<Decimal>,
    pub winning_priority: Option<RiskPriority>,
    pub recommended_action: RecommendedAction,
    pub disposition: DecisionDisposition,
    pub reason_codes: Vec<RiskReasonCode>,
    pub evaluated_at_ms: i64,
}

/// Open exit exposure summary for Safety Kernel UI / API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct OpenExitExposureView {
    pub position_id: String,
    pub exit_risk_state: ExitRiskState,
}

/// Unified Layer 2 Adaptive Risk Engine.
#[derive(Debug, Clone, Default)]
pub struct AdaptiveRiskEngine {
    thesis_detector: ThesisDeathDetector,
    profit_protector: AdaptiveProfitProtection,
    counterfactual: CounterfactualExitEvaluator,
    position_snapshots: HashMap<String, PositionAdaptiveSnapshot>,
}

impl AdaptiveRiskEngine {
    pub fn new(thesis_config: ThesisDeathConfig, profit_config: AdaptiveProfitConfig) -> Self {
        Self {
            thesis_detector: ThesisDeathDetector::new(thesis_config),
            profit_protector: AdaptiveProfitProtection::new(profit_config),
            counterfactual: CounterfactualExitEvaluator::default(),
            position_snapshots: HashMap::new(),
        }
    }

    pub fn counterfactual(&self) -> &CounterfactualExitEvaluator {
        &self.counterfactual
    }

    pub fn counterfactual_mut(&mut self) -> &mut CounterfactualExitEvaluator {
        &mut self.counterfactual
    }

    pub fn thesis_detector(&self) -> &ThesisDeathDetector {
        &self.thesis_detector
    }

    pub fn profit_protector(&self) -> &AdaptiveProfitProtection {
        &self.profit_protector
    }

    /// Evaluates Layer 2 (`ThesisDeathDetector` P2 + `AdaptiveProfitProtection` P3),
    /// selects the higher-priority Layer 2 advisory (`P2 > P3 > P5`), arbitrates
    /// against Layer 1 (`HardRiskKernel`), and updates the live position snapshot.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_position(
        &mut self,
        kernel: &mut HardRiskKernel,
        hard_snapshot: &HardRiskSnapshot,
        ctx: &ThesisPositionContext,
        entry_thesis: Option<&EntryThesisSnapshot>,
        current_market: &MarketMicrostructureState,
        profit_input: Option<&ProfitProtectionInput>,
    ) -> KernelArbitrationResult {
        let now_ms = current_market.observed_at_ms;

        // 1. Evaluate Thesis Death (P2) when an EntryThesisSnapshot is present.
        let thesis_eval = entry_thesis.map(|entry| {
            let mut td_ctx = ctx.clone();
            td_ctx.decision_id = format!("{}:td", ctx.decision_id);
            self.thesis_detector
                .evaluate(&td_ctx, entry, current_market)
        });

        // 2. Evaluate Adaptive Profit Protection (P3) when excursion input is provided.
        let profit_eval = profit_input.map(|pi| {
            let mut pp_ctx = ctx.clone();
            pp_ctx.decision_id = format!("{}:pp", ctx.decision_id);
            let mut enriched = pi.clone();
            if let Some(te) = &thesis_eval {
                enriched.thesis_state = te.thesis_state;
            }
            self.profit_protector.evaluate(&pp_ctx, &enriched)
        });

        // 3. Intra-Layer-2 arbitration: lower priority rank wins (`P2 < P3 < P5`).
        let selected_advisory: Option<RiskDecision> = match (
            thesis_eval.as_ref().map(|e| &e.decision),
            profit_eval.as_ref().map(|e| &e.decision),
        ) {
            (Some(td), Some(pp)) => {
                if td.priority().rank() <= pp.priority().rank() {
                    Some(td.clone())
                } else {
                    Some(pp.clone())
                }
            }
            (Some(td), None) => Some(td.clone()),
            (None, Some(pp)) => Some(pp.clone()),
            (None, None) => None,
        };

        // 4. Hand advisory to Layer 1 HardRiskKernel for P0/P1 supremacy arbitration.
        let result = kernel.evaluate(hard_snapshot, selected_advisory.clone(), now_ms);

        // 5. Record live telemetry snapshot for Adaptive Intelligence UI/API.
        let thesis_state = thesis_eval
            .as_ref()
            .map(|e| e.thesis_state)
            .unwrap_or(ThesisHealthState::Unknown);
        let (
            alpha_decay_score,
            liquidity_score,
            risk_score,
            confidence,
            recommended_action,
            reasons,
        ) = if let Some(adv) = &selected_advisory {
            (
                adv.alpha_decay_score,
                adv.liquidity_score,
                adv.risk_score,
                adv.confidence,
                adv.recommended_action.clone(),
                adv.reason_codes.clone(),
            )
        } else {
            (
                Decimal::ZERO,
                Decimal::ZERO,
                Decimal::ZERO,
                None,
                RecommendedAction::Hold,
                vec![RiskReasonCode::MissingCriticalData],
            )
        };

        self.position_snapshots.insert(
            ctx.position_id.clone(),
            PositionAdaptiveSnapshot {
                account_id: ctx.account_id.clone(),
                position_id: ctx.position_id.clone(),
                strategy_id: ctx.strategy_id.clone(),
                instrument_id: ctx.instrument_id.clone(),
                thesis_state,
                regime: current_market.current_regime.clone(),
                alpha_decay_score,
                liquidity_score,
                risk_score,
                confidence,
                mfe_pct: profit_eval.as_ref().map(|e| e.mfe_pct),
                mae_pct: profit_eval.as_ref().map(|e| e.mae_pct),
                winning_priority: result.audit.winning_priority,
                recommended_action,
                disposition: result.audit.disposition.clone(),
                reason_codes: reasons,
                evaluated_at_ms: now_ms,
            },
        );

        result
    }

    /// Removes telemetry for a closed position.
    pub fn remove_position(&mut self, position_id: &str) {
        self.position_snapshots.remove(position_id);
    }

    /// Sorted list of active per-position Adaptive Intelligence snapshots.
    pub fn position_snapshots(&self) -> Vec<PositionAdaptiveSnapshot> {
        let mut list: Vec<_> = self.position_snapshots.values().cloned().collect();
        list.sort_by(|a, b| a.position_id.cmp(&b.position_id));
        list
    }

    /// Builds a structured Two-World status view combining Layer 1 (`HardRiskKernel`)
    /// and Layer 2 (`AdaptiveRiskEngine`) state.
    pub fn status_view(
        &self,
        kernel: &HardRiskKernel,
        max_recent_audits: usize,
    ) -> SdareStatusView {
        let mut open_exit_exposures: Vec<OpenExitExposureView> = kernel
            .open_exit_exposures()
            .into_iter()
            .map(|(position_id, exit_risk_state)| OpenExitExposureView {
                position_id,
                exit_risk_state,
            })
            .collect();
        open_exit_exposures.sort_by(|a, b| a.position_id.cmp(&b.position_id));

        let audits = kernel.recent_audits();
        let skip = audits.len().saturating_sub(max_recent_audits);
        let recent_decisions: Vec<DecisionAuditEntry> = audits.iter().skip(skip).cloned().collect();

        SdareStatusView {
            control_mode: kernel.mode(),
            open_exit_exposures,
            active_positions: self.position_snapshots(),
            recent_decisions,
            counterfactual: self.counterfactual.report(),
        }
    }
}

/// Serializable status view surfaced by the Risk IPC endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SdareStatusView {
    pub control_mode: AdaptiveControlMode,
    pub open_exit_exposures: Vec<OpenExitExposureView>,
    pub active_positions: Vec<PositionAdaptiveSnapshot>,
    pub recent_decisions: Vec<DecisionAuditEntry>,
    pub counterfactual: CounterfactualReport,
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::risk_decision::ArbitratedRiskIntent;
    use rust_decimal_macros::dec;

    fn ctx() -> ThesisPositionContext {
        ThesisPositionContext {
            decision_id: "dec-eng-1".into(),
            audit_correlation_id: "corr-eng-1".into(),
            account_id: "acct-1".into(),
            position_id: "pos-1".into(),
            strategy_id: "early_impulse_5m_taker".into(),
            instrument_id: "tok-up".into(),
            held_shares: dec!(40),
            input_snapshot_hash: "snap-eng".into(),
        }
    }

    fn hard_snap(hard_floor: bool) -> HardRiskSnapshot {
        HardRiskSnapshot {
            account_id: "acct-1".into(),
            position_id: "pos-1".into(),
            instrument_id: "tok-up".into(),
            hard_floor_stop_breached: hard_floor,
            ..Default::default()
        }
    }

    fn entry() -> EntryThesisSnapshot {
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

    #[test]
    fn p2_thesis_death_outranks_p3_profit_protection() {
        let mut kernel = HardRiskKernel::default();
        let mut engine = AdaptiveRiskEngine::default();

        let collapsed = MarketMicrostructureState {
            current_obi: Some(dec!(-0.30)),
            current_spread: Some(dec!(0.03)),
            current_bid_depth: dec!(40),
            current_ask_depth: dec!(100),
            current_spot_price: Some(dec!(94850)),
            current_spot_lead_bps: Some(dec!(-15)),
            current_regime: "trend_shock".into(),
            current_conditional_expectancy: Some(dec!(0.005)),
            current_price: Some(dec!(0.56)),
            realized_price_impact_bps: Some(dec!(15)),
            expected_price_impact_bps: Some(dec!(5)),
            observed_at_ms: 11_000,
            book_ts_ms: 10_950,
            data_complete: true,
        };
        let profit_in = ProfitProtectionInput {
            entry_price: dec!(0.50),
            current_price: dec!(0.56),
            peak_price: dec!(0.60),
            trough_price: dec!(0.49),
            time_to_expiry_sec: Some(120),
            entry_bid_depth: dec!(200),
            current_bid_depth: dec!(40),
            current_spread: Some(dec!(0.03)),
            current_regime: "trend_shock".into(),
            thesis_state: ThesisHealthState::ThesisAlive,
            book_ts_ms: 10_950,
            observed_at_ms: 11_000,
            data_complete: true,
        };

        let res = engine.evaluate_position(
            &mut kernel,
            &hard_snap(false),
            &ctx(),
            Some(&entry()),
            &collapsed,
            Some(&profit_in),
        );
        assert_eq!(
            res.audit.winning_priority,
            Some(RiskPriority::P2ThesisDeath)
        );
        assert_eq!(res.audit.disposition, DecisionDisposition::AdvisoryAccepted);

        let view = engine.status_view(&kernel, 10);
        assert_eq!(view.active_positions.len(), 1);
        assert_eq!(
            view.active_positions[0].thesis_state,
            ThesisHealthState::ThesisDead
        );
        assert_eq!(view.open_exit_exposures.len(), 1);
    }

    #[test]
    fn p1_hard_floor_stop_outranks_both_p2_and_p3() {
        let mut kernel = HardRiskKernel::default();
        let mut engine = AdaptiveRiskEngine::default();

        let healthy = MarketMicrostructureState {
            current_obi: Some(dec!(0.35)),
            current_spread: Some(dec!(0.01)),
            current_bid_depth: dec!(190),
            current_ask_depth: dec!(85),
            current_spot_price: Some(dec!(95010)),
            current_spot_lead_bps: Some(dec!(10)),
            current_regime: "trending".into(),
            current_conditional_expectancy: Some(dec!(0.035)),
            current_price: Some(dec!(0.40)),
            realized_price_impact_bps: Some(dec!(5)),
            expected_price_impact_bps: Some(dec!(6)),
            observed_at_ms: 11_000,
            book_ts_ms: 10_950,
            data_complete: true,
        };

        let res = engine.evaluate_position(
            &mut kernel,
            &hard_snap(true),
            &ctx(),
            Some(&entry()),
            &healthy,
            None,
        );
        assert_eq!(
            res.audit.winning_priority,
            Some(RiskPriority::P1MandatoryExitOrRiskReduction)
        );
        assert!(matches!(
            res.dispatch_intent,
            Some(ArbitratedRiskIntent::HardCommand(_))
        ));
    }
}
