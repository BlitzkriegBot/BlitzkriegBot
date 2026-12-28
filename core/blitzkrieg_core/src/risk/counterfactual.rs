//! Phase 7 (P0-4): 4-Group Counterfactual Exit Attribution Evaluator.
//!
//! Separates **Execution Alpha** from **Decision Alpha** and **Regime Alpha**
//! across four mandatory independent control groups:
//! 1. `FixedStopLegacyExec` (G1): fixed stop-loss + legacy all-or-nothing exit
//! 2. `FixedStopNewExec` (G2): fixed stop-loss + new partial-fill `ExitExecutionController`
//! 3. `AdaptiveStopNewExec` (G3): adaptive SDARE stop + new `ExitExecutionController`
//! 4. `AdaptiveStopNewExecRegime` (G4): adaptive SDARE stop + new `ExitExecutionController` + Regime awareness
//!
//! Attribution identities:
//! - Execution Alpha = `G2 - G1`
//! - Decision Alpha  = `G3 - G2`
//! - Regime Alpha    = `G4 - G3`
//! - Total Gain      = `G4 - G1`

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const DEFAULT_RECORDS_CAP_PER_GROUP: usize = 2_048;

/// The four mandatory P0-4 counterfactual comparison groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CounterfactualGroup {
    /// G1: Fixed stop-loss + legacy exit executor.
    FixedStopLegacyExec,
    /// G2: Fixed stop-loss + new partial-fill ExitExecutionController.
    FixedStopNewExec,
    /// G3: Adaptive stop + new ExitExecutionController.
    AdaptiveStopNewExec,
    /// G4: Adaptive stop + new ExitExecutionController + Regime awareness.
    AdaptiveStopNewExecRegime,
}

impl CounterfactualGroup {
    pub const ALL: [Self; 4] = [
        Self::FixedStopLegacyExec,
        Self::FixedStopNewExec,
        Self::AdaptiveStopNewExec,
        Self::AdaptiveStopNewExecRegime,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::FixedStopLegacyExec => "G1",
            Self::FixedStopNewExec => "G2",
            Self::AdaptiveStopNewExec => "G3",
            Self::AdaptiveStopNewExecRegime => "G4",
        }
    }
}

/// One completed or attempted exit observation attributed to a single group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CounterfactualTradeRecord {
    pub position_id: String,
    pub strategy_id: String,
    pub regime: String,
    pub group: CounterfactualGroup,
    pub requested_exit_shares: Decimal,
    pub filled_exit_shares: Decimal,
    pub exit_completed: bool,
    pub net_pnl_usd: Decimal,
    pub exit_latency_ms: i64,
    pub slippage_bps: Decimal,
    pub recorded_at_ms: i64,
}

/// Aggregated exit-safety and expectancy metrics for one group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GroupMetrics {
    pub group: CounterfactualGroup,
    pub code: String,
    pub sample_count: usize,
    pub exit_completion_rate: Decimal,
    pub share_fill_ratio: Decimal,
    pub net_expectancy_usd: Decimal,
    pub total_net_pnl_usd: Decimal,
    /// 95th-percentile loss magnitude (`>= 0`, higher means worse tail loss).
    pub p95_tail_loss_usd: Decimal,
    /// 99th-percentile loss magnitude (`>= 0`, higher means worse tail loss).
    pub p99_tail_loss_usd: Decimal,
    pub avg_exit_latency_ms: i64,
    pub avg_slippage_bps: Decimal,
}

/// High-level attribution verdict summarizing where improvement came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionVerdict {
    /// Not enough samples across all 4 groups to draw conclusions.
    InsufficientSamples,
    /// Both execution and adaptive decision/regime layers show positive gain.
    ProvenOutperformance,
    /// Gain came from the new partial-fill executor (`G2 > G1`), not from adaptive decisions (`G3 <= G2`).
    ExecutionOnlyGain,
    /// Adaptive decision/regime layers did not beat the fixed baseline.
    NoImprovement,
}

/// Decomposed Alpha attribution across the 4 groups (P0-4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct AlphaAttribution {
    pub execution_alpha_usd: Decimal,
    pub decision_alpha_usd: Decimal,
    pub regime_alpha_usd: Decimal,
    pub total_improvement_usd: Decimal,
    pub execution_completion_gain: Decimal,
    pub execution_p99_loss_reduction_usd: Decimal,
    pub decision_p99_loss_reduction_usd: Decimal,
    pub regime_p99_loss_reduction_usd: Decimal,
    pub verdict: AttributionVerdict,
}

/// Full 4-group counterfactual comparison report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CounterfactualReport {
    pub min_samples_per_group: usize,
    pub groups: Vec<GroupMetrics>,
    pub attribution: AlphaAttribution,
}

/// Stateful evaluator maintaining bounded observations per control group.
#[derive(Debug, Clone)]
pub struct CounterfactualExitEvaluator {
    min_samples_per_group: usize,
    cap_per_group: usize,
    g1: VecDeque<CounterfactualTradeRecord>,
    g2: VecDeque<CounterfactualTradeRecord>,
    g3: VecDeque<CounterfactualTradeRecord>,
    g4: VecDeque<CounterfactualTradeRecord>,
}

impl Default for CounterfactualExitEvaluator {
    fn default() -> Self {
        Self::new(20, DEFAULT_RECORDS_CAP_PER_GROUP)
    }
}

impl CounterfactualExitEvaluator {
    pub fn new(min_samples_per_group: usize, cap_per_group: usize) -> Self {
        let cap = cap_per_group.max(1);
        Self {
            min_samples_per_group: min_samples_per_group.max(1),
            cap_per_group: cap,
            g1: VecDeque::new(),
            g2: VecDeque::new(),
            g3: VecDeque::new(),
            g4: VecDeque::new(),
        }
    }

    pub fn record(&mut self, rec: CounterfactualTradeRecord) {
        let cap = self.cap_per_group;
        let bucket = match rec.group {
            CounterfactualGroup::FixedStopLegacyExec => &mut self.g1,
            CounterfactualGroup::FixedStopNewExec => &mut self.g2,
            CounterfactualGroup::AdaptiveStopNewExec => &mut self.g3,
            CounterfactualGroup::AdaptiveStopNewExecRegime => &mut self.g4,
        };
        if bucket.len() >= cap {
            bucket.pop_front();
        }
        bucket.push_back(rec);
    }

    pub fn total_records(&self) -> usize {
        self.g1.len() + self.g2.len() + self.g3.len() + self.g4.len()
    }

    pub fn report(&self) -> CounterfactualReport {
        let m1 = compute_group_metrics(CounterfactualGroup::FixedStopLegacyExec, &self.g1);
        let m2 = compute_group_metrics(CounterfactualGroup::FixedStopNewExec, &self.g2);
        let m3 = compute_group_metrics(CounterfactualGroup::AdaptiveStopNewExec, &self.g3);
        let m4 = compute_group_metrics(CounterfactualGroup::AdaptiveStopNewExecRegime, &self.g4);

        let execution_alpha_usd = (m2.net_expectancy_usd - m1.net_expectancy_usd).round_dp(6);
        let decision_alpha_usd = (m3.net_expectancy_usd - m2.net_expectancy_usd).round_dp(6);
        let regime_alpha_usd = (m4.net_expectancy_usd - m3.net_expectancy_usd).round_dp(6);
        let total_improvement_usd = (m4.net_expectancy_usd - m1.net_expectancy_usd).round_dp(6);

        let execution_completion_gain =
            (m2.exit_completion_rate - m1.exit_completion_rate).round_dp(4);
        let execution_p99_loss_reduction_usd =
            (m1.p99_tail_loss_usd - m2.p99_tail_loss_usd).round_dp(6);
        let decision_p99_loss_reduction_usd =
            (m2.p99_tail_loss_usd - m3.p99_tail_loss_usd).round_dp(6);
        let regime_p99_loss_reduction_usd =
            (m3.p99_tail_loss_usd - m4.p99_tail_loss_usd).round_dp(6);

        let enough_samples = [
            m1.sample_count,
            m2.sample_count,
            m3.sample_count,
            m4.sample_count,
        ]
        .into_iter()
        .all(|n| n >= self.min_samples_per_group);

        let verdict = if !enough_samples {
            AttributionVerdict::InsufficientSamples
        } else if (decision_alpha_usd + regime_alpha_usd) > Decimal::ZERO
            && total_improvement_usd > Decimal::ZERO
            && m4.exit_completion_rate >= m1.exit_completion_rate
        {
            AttributionVerdict::ProvenOutperformance
        } else if execution_alpha_usd > Decimal::ZERO
            && (decision_alpha_usd + regime_alpha_usd) <= Decimal::ZERO
        {
            AttributionVerdict::ExecutionOnlyGain
        } else {
            AttributionVerdict::NoImprovement
        };

        CounterfactualReport {
            min_samples_per_group: self.min_samples_per_group,
            groups: vec![m1, m2, m3, m4],
            attribution: AlphaAttribution {
                execution_alpha_usd,
                decision_alpha_usd,
                regime_alpha_usd,
                total_improvement_usd,
                execution_completion_gain,
                execution_p99_loss_reduction_usd,
                decision_p99_loss_reduction_usd,
                regime_p99_loss_reduction_usd,
                verdict,
            },
        }
    }
}

fn compute_group_metrics(
    group: CounterfactualGroup,
    records: &VecDeque<CounterfactualTradeRecord>,
) -> GroupMetrics {
    let n = records.len();
    if n == 0 {
        return GroupMetrics {
            group,
            code: group.code().into(),
            sample_count: 0,
            exit_completion_rate: Decimal::ZERO,
            share_fill_ratio: Decimal::ZERO,
            net_expectancy_usd: Decimal::ZERO,
            total_net_pnl_usd: Decimal::ZERO,
            p95_tail_loss_usd: Decimal::ZERO,
            p99_tail_loss_usd: Decimal::ZERO,
            avg_exit_latency_ms: 0,
            avg_slippage_bps: Decimal::ZERO,
        };
    }

    let n_dec = Decimal::from(n as u64);
    let mut completed = 0u64;
    let mut total_req = Decimal::ZERO;
    let mut total_filled = Decimal::ZERO;
    let mut total_pnl = Decimal::ZERO;
    let mut total_latency: i128 = 0;
    let mut total_slip = Decimal::ZERO;
    let mut loss_magnitudes: Vec<Decimal> = Vec::with_capacity(n);

    for r in records {
        if r.exit_completed {
            completed += 1;
        }
        total_req += r.requested_exit_shares.max(Decimal::ZERO);
        total_filled += r.filled_exit_shares.max(Decimal::ZERO);
        total_pnl += r.net_pnl_usd;
        total_latency += i128::from(r.exit_latency_ms.max(0));
        total_slip += r.slippage_bps;
        let loss_mag = if r.net_pnl_usd < Decimal::ZERO {
            -r.net_pnl_usd
        } else {
            Decimal::ZERO
        };
        loss_magnitudes.push(loss_mag);
    }

    loss_magnitudes.sort();
    let p95 = percentile(&loss_magnitudes, 95);
    let p99 = percentile(&loss_magnitudes, 99);

    let exit_completion_rate = (Decimal::from(completed) / n_dec).round_dp(4);
    let share_fill_ratio = if total_req > Decimal::ZERO {
        (total_filled / total_req).min(Decimal::ONE).round_dp(4)
    } else {
        Decimal::ZERO
    };
    let net_expectancy_usd = (total_pnl / n_dec).round_dp(6);
    let avg_exit_latency_ms = (total_latency / i128::from(n as u64)) as i64;
    let avg_slippage_bps = (total_slip / n_dec).round_dp(4);

    GroupMetrics {
        group,
        code: group.code().into(),
        sample_count: n,
        exit_completion_rate,
        share_fill_ratio,
        net_expectancy_usd,
        total_net_pnl_usd: total_pnl.round_dp(6),
        p95_tail_loss_usd: p95.round_dp(6),
        p99_tail_loss_usd: p99.round_dp(6),
        avg_exit_latency_ms,
        avg_slippage_bps,
    }
}

fn percentile(sorted: &[Decimal], pct: usize) -> Decimal {
    if sorted.is_empty() {
        return Decimal::ZERO;
    }
    let idx = ((sorted.len() * pct).saturating_sub(1)) / 100;
    sorted[idx.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn mk_rec(
        idx: usize,
        group: CounterfactualGroup,
        completed: bool,
        filled: Decimal,
        pnl: Decimal,
        latency_ms: i64,
    ) -> CounterfactualTradeRecord {
        CounterfactualTradeRecord {
            position_id: format!("pos-{idx}"),
            strategy_id: "early_impulse_5m_taker".into(),
            regime: "trend_shock".into(),
            group,
            requested_exit_shares: dec!(100),
            filled_exit_shares: filled,
            exit_completed: completed,
            net_pnl_usd: pnl,
            exit_latency_ms: latency_ms,
            slippage_bps: dec!(12),
            recorded_at_ms: 10_000 + (idx as i64) * 1_000,
        }
    }

    #[test]
    fn separates_execution_alpha_decision_alpha_and_regime_alpha() {
        let mut eval = CounterfactualExitEvaluator::new(2, 100);
        for i in 0..4 {
            // G1: Legacy fixed stop -> low completion, severe tail loss (-$10)
            eval.record(mk_rec(
                i,
                CounterfactualGroup::FixedStopLegacyExec,
                i % 2 == 0,
                dec!(50),
                dec!(-10),
                1200,
            ));
            // G2: New partial-fill executor -> +$4 Execution Alpha (-$6)
            eval.record(mk_rec(
                i,
                CounterfactualGroup::FixedStopNewExec,
                true,
                dec!(100),
                dec!(-6),
                400,
            ));
            // G3: Adaptive stop + new executor -> +$3 Decision Alpha (-$3)
            eval.record(mk_rec(
                i,
                CounterfactualGroup::AdaptiveStopNewExec,
                true,
                dec!(100),
                dec!(-3),
                320,
            ));
            // G4: Adaptive + Regime -> +$2 Regime Alpha (-$1)
            eval.record(mk_rec(
                i,
                CounterfactualGroup::AdaptiveStopNewExecRegime,
                true,
                dec!(100),
                dec!(-1),
                280,
            ));
        }

        let report = eval.report();
        assert_eq!(report.groups.len(), 4);
        assert_eq!(report.attribution.execution_alpha_usd, dec!(4));
        assert_eq!(report.attribution.decision_alpha_usd, dec!(3));
        assert_eq!(report.attribution.regime_alpha_usd, dec!(2));
        assert_eq!(report.attribution.total_improvement_usd, dec!(9));
        assert_eq!(report.attribution.execution_completion_gain, dec!(0.5000));
        assert_eq!(
            report.attribution.verdict,
            AttributionVerdict::ProvenOutperformance
        );
    }

    #[test]
    fn flags_execution_only_gain_when_adaptive_does_not_beat_new_executor() {
        let mut eval = CounterfactualExitEvaluator::new(2, 100);
        for i in 0..3 {
            eval.record(mk_rec(
                i,
                CounterfactualGroup::FixedStopLegacyExec,
                false,
                dec!(20),
                dec!(-12),
                1500,
            ));
            eval.record(mk_rec(
                i,
                CounterfactualGroup::FixedStopNewExec,
                true,
                dec!(100),
                dec!(-4),
                350,
            ));
            // Adaptive performs slightly worse than G2
            eval.record(mk_rec(
                i,
                CounterfactualGroup::AdaptiveStopNewExec,
                true,
                dec!(100),
                dec!(-5),
                360,
            ));
            eval.record(mk_rec(
                i,
                CounterfactualGroup::AdaptiveStopNewExecRegime,
                true,
                dec!(100),
                dec!(-4.5),
                340,
            ));
        }

        let report = eval.report();
        assert_eq!(report.attribution.execution_alpha_usd, dec!(8));
        assert_eq!(report.attribution.decision_alpha_usd, dec!(-1));
        assert_eq!(
            report.attribution.verdict,
            AttributionVerdict::ExecutionOnlyGain
        );
    }

    #[test]
    fn reports_insufficient_samples_before_threshold_met() {
        let mut eval = CounterfactualExitEvaluator::new(10, 100);
        eval.record(mk_rec(
            1,
            CounterfactualGroup::FixedStopLegacyExec,
            true,
            dec!(100),
            dec!(-2),
            500,
        ));
        let report = eval.report();
        assert_eq!(
            report.attribution.verdict,
            AttributionVerdict::InsufficientSamples
        );
    }
}
