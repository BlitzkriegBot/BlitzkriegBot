//! Shadow Evolution 2.0 — Machine Latency Profile & Sim-to-Real Calibration.
//!
//! Real deployment hosts vary wildly in network latency (co-located VPS vs.
//! distant residential/cloud hosts). Feeding a 0ms instant-fill twin on a
//! 300ms-RTT machine biases evolution toward narrow windows the live path can
//! never capture. This module tracks sliding P50/P90/P99 latency quantiles,
//! classifies the active `LatencyRegime`, and monitors Sim-to-Real drift
//! between baseline shadow fills and actual live fills.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const WINDOW_CAP: usize = 256;
const CALIBRATION_CAP: usize = 64;

/// Coarse latency regime used to partition bandit memory and adaptive quoting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyRegime {
    /// P90 effective execution delay < 80ms.
    Low,
    /// P90 effective execution delay in [80ms, 250ms].
    Medium,
    /// P90 effective execution delay > 250ms.
    High,
}

/// Serializable point-in-time summary of the host's observed latency profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencySnapshot {
    pub ws_lag_p50_ms: i64,
    pub ws_lag_p90_ms: i64,
    pub order_rtt_p50_ms: i64,
    pub order_rtt_p90_ms: i64,
    pub order_rtt_p99_ms: i64,
    pub cancel_rtt_p50_ms: i64,
    pub effective_exec_delay_ms: i64,
    pub sample_count: usize,
}

/// Sliding-window host latency profiler.
#[derive(Debug, Clone, Default)]
pub struct LatencyProfile {
    ws_lags_ms: VecDeque<i64>,
    order_rtts_ms: VecDeque<i64>,
    cancel_rtts_ms: VecDeque<i64>,
    slippage_bps: VecDeque<Decimal>,
}

impl LatencyProfile {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_ws_lag(&mut self, lag_ms: i64) {
        push_bounded(&mut self.ws_lags_ms, lag_ms.max(0), WINDOW_CAP);
    }

    pub fn record_order_rtt(&mut self, rtt_ms: i64) {
        push_bounded(&mut self.order_rtts_ms, rtt_ms.max(0), WINDOW_CAP);
    }

    pub fn record_cancel_rtt(&mut self, rtt_ms: i64) {
        push_bounded(&mut self.cancel_rtts_ms, rtt_ms.max(0), WINDOW_CAP);
    }

    pub fn record_slippage_bps(&mut self, bps: Decimal) {
        push_bounded(&mut self.slippage_bps, bps, WINDOW_CAP);
    }

    pub fn ws_lag_quantile_ms(&self, pct: u32) -> i64 {
        quantile_i64(&self.ws_lags_ms, pct)
    }

    pub fn order_rtt_quantile_ms(&self, pct: u32) -> i64 {
        quantile_i64(&self.order_rtts_ms, pct)
    }

    pub fn cancel_rtt_quantile_ms(&self, pct: u32) -> i64 {
        quantile_i64(&self.cancel_rtts_ms, pct)
    }

    /// Effective one-way execution delay injected into shadow twins:
    /// P50 WS feed lag + half of P50 order RTT (request leg to venue).
    /// Returns `0` when no latency samples have been observed yet.
    pub fn effective_exec_delay_ms(&self) -> i64 {
        if self.ws_lags_ms.is_empty() && self.order_rtts_ms.is_empty() {
            return 0;
        }
        let ws = self.ws_lag_quantile_ms(50);
        let rtt_one_way = self.order_rtt_quantile_ms(50) / 2;
        (ws + rtt_one_way).max(0)
    }

    /// Conservative P90 total delay used for regime classification and price
    /// drift buffer estimation.
    pub fn p90_total_delay_ms(&self) -> i64 {
        if self.ws_lags_ms.is_empty() && self.order_rtts_ms.is_empty() {
            return 0;
        }
        (self.ws_lag_quantile_ms(90) + self.order_rtt_quantile_ms(90) / 2).max(0)
    }

    pub fn regime(&self) -> LatencyRegime {
        let p90 = self.p90_total_delay_ms();
        if p90 < 80 {
            LatencyRegime::Low
        } else if p90 <= 250 {
            LatencyRegime::Medium
        } else {
            LatencyRegime::High
        }
    }

    pub fn snapshot(&self) -> LatencySnapshot {
        LatencySnapshot {
            ws_lag_p50_ms: self.ws_lag_quantile_ms(50),
            ws_lag_p90_ms: self.ws_lag_quantile_ms(90),
            order_rtt_p50_ms: self.order_rtt_quantile_ms(50),
            order_rtt_p90_ms: self.order_rtt_quantile_ms(90),
            order_rtt_p99_ms: self.order_rtt_quantile_ms(99),
            cancel_rtt_p50_ms: self.cancel_rtt_quantile_ms(50),
            effective_exec_delay_ms: self.effective_exec_delay_ms(),
            sample_count: self.ws_lags_ms.len().max(self.order_rtts_ms.len()),
        }
    }
}

/// Tracks Sim-to-Real alignment between the baseline shadow twin and real live
/// trades for the same strategy, plus post-Dec-14 adverse-selection (toxic fill)
/// and fill-rate collapse telemetry. If divergence exceeds tolerance, evolution
/// pauses and alerts so a miscalibrated shadow cannot push bad parameters to live.
#[derive(Debug, Clone, Default)]
pub struct CalibrationTracker {
    live_pnls: VecDeque<Decimal>,
    baseline_pnls: VecDeque<Decimal>,
    live_fills: VecDeque<bool>,
    toxic_fills: VecDeque<bool>,
}

impl CalibrationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.live_pnls.clear();
        self.baseline_pnls.clear();
        self.live_fills.clear();
        self.toxic_fills.clear();
    }

    pub fn record_live(&mut self, net_pnl: Decimal) {
        push_bounded(&mut self.live_pnls, net_pnl, CALIBRATION_CAP);
    }

    pub fn record_baseline(&mut self, net_pnl: Decimal) {
        push_bounded(&mut self.baseline_pnls, net_pnl, CALIBRATION_CAP);
    }

    /// Record whether a live entry attempt filled and whether a filled entry
    /// suffered immediate adverse selection ("toxic fill").
    pub fn record_live_fill_outcome(&mut self, filled: bool, toxic: bool) {
        push_bounded(&mut self.live_fills, filled, CALIBRATION_CAP);
        if filled {
            push_bounded(&mut self.toxic_fills, toxic, CALIBRATION_CAP);
        }
    }

    pub fn live_samples(&self) -> usize {
        self.live_pnls.len()
    }

    pub fn baseline_samples(&self) -> usize {
        self.baseline_pnls.len()
    }

    pub fn live_fill_rate(&self) -> Option<Decimal> {
        bool_rate_of(&self.live_fills)
    }

    pub fn toxic_fill_rate(&self) -> Option<Decimal> {
        bool_rate_of(&self.toxic_fills)
    }

    /// Returns `true` when either side has fewer than `min_samples` trades or
    /// the win-rate gap stays within `max_wr_gap` (e.g. 0.25 = 25pp).
    pub fn is_aligned(&self, min_samples: usize, max_wr_gap: Decimal) -> bool {
        if self.live_pnls.len() < min_samples || self.baseline_pnls.len() < min_samples {
            return true;
        }
        let live_wr = win_rate_of(&self.live_pnls);
        let base_wr = win_rate_of(&self.baseline_pnls);
        (live_wr - base_wr).abs() <= max_wr_gap
    }

    pub fn win_rate_gap(&self) -> Option<Decimal> {
        if self.live_pnls.is_empty() || self.baseline_pnls.is_empty() {
            return None;
        }
        Some((win_rate_of(&self.live_pnls) - win_rate_of(&self.baseline_pnls)).abs())
    }

    /// Independent adverse-selection alert check that cannot be shadowed by
    /// Sim-to-Real win-rate drift.
    pub fn toxic_fill_alert(&self, min_samples: usize, max_toxic_rate: Decimal) -> Option<String> {
        if self.toxic_fills.len() >= min_samples
            && let Some(rate) = self.toxic_fill_rate()
            && rate > max_toxic_rate
        {
            return Some(format!(
                "toxic_fill_rate_high: adverse-selection fill rate {rate} > {max_toxic_rate}"
            ));
        }
        None
    }

    /// Returns a human-readable alert reason if Sim-to-Real win-rate drift,
    /// toxic-fill rate, or fill-rate collapse breaches safety thresholds.
    pub fn drift_alert_reason(
        &self,
        min_samples: usize,
        max_wr_gap: Decimal,
        max_toxic_rate: Decimal,
        min_fill_rate: Decimal,
    ) -> Option<String> {
        if !self.is_aligned(min_samples, max_wr_gap) {
            let gap = self.win_rate_gap().unwrap_or(Decimal::ZERO);
            return Some(format!(
                "sim_to_real_wr_drift: live vs shadow win-rate gap {gap} > {max_wr_gap}"
            ));
        }
        if let Some(reason) = self.toxic_fill_alert(min_samples, max_toxic_rate) {
            return Some(reason);
        }
        if self.live_fills.len() >= min_samples
            && let Some(rate) = self.live_fill_rate()
            && rate < min_fill_rate
        {
            return Some(format!(
                "fill_rate_collapse: live fill rate {rate} < {min_fill_rate}"
            ));
        }
        None
    }
}

fn bool_rate_of(buf: &VecDeque<bool>) -> Option<Decimal> {
    if buf.is_empty() {
        return None;
    }
    let trues = buf.iter().filter(|v| **v).count();
    Some(Decimal::from(trues as u64) / Decimal::from(buf.len() as u64))
}

fn push_bounded<T>(buf: &mut VecDeque<T>, val: T, cap: usize) {
    if buf.len() >= cap {
        buf.pop_front();
    }
    buf.push_back(val);
}

fn quantile_i64(buf: &VecDeque<i64>, pct: u32) -> i64 {
    if buf.is_empty() {
        return 0;
    }
    let mut sorted: Vec<i64> = buf.iter().copied().collect();
    sorted.sort_unstable();
    let idx = ((sorted.len() - 1) * (pct.min(100) as usize)) / 100;
    sorted[idx]
}

fn win_rate_of(pnls: &VecDeque<Decimal>) -> Decimal {
    if pnls.is_empty() {
        return Decimal::ZERO;
    }
    let wins = pnls.iter().filter(|p| **p > Decimal::ZERO).count();
    Decimal::from(wins as u64) / Decimal::from(pnls.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn latency_profile_quantiles_and_regime() {
        let mut lp = LatencyProfile::new();
        assert_eq!(lp.effective_exec_delay_ms(), 0);
        assert_eq!(lp.regime(), LatencyRegime::Low);

        for v in [100, 120, 150, 200, 400] {
            lp.record_ws_lag(v);
            lp.record_order_rtt(v * 2);
        }
        assert_eq!(lp.ws_lag_quantile_ms(50), 150);
        assert_eq!(lp.order_rtt_quantile_ms(50), 300);
        assert_eq!(lp.effective_exec_delay_ms(), 300);
        assert_eq!(lp.regime(), LatencyRegime::High);
    }

    #[test]
    fn calibration_tracker_detects_severe_sim_to_real_drift() {
        let mut ct = CalibrationTracker::new();
        for _ in 0..10 {
            ct.record_baseline(dec!(1.0));
            ct.record_live(dec!(-1.0));
        }
        assert!(!ct.is_aligned(10, dec!(0.25)));
        assert_eq!(ct.win_rate_gap(), Some(dec!(1)));
    }

    #[test]
    fn sim_to_real_latency_injection_pauses_evolution() {
        let mut shadow_lat = LatencyProfile::new();
        shadow_lat.record_ws_lag(40);
        shadow_lat.record_order_rtt(120);
        assert_eq!(shadow_lat.effective_exec_delay_ms(), 100);
        assert_eq!(shadow_lat.regime(), LatencyRegime::Medium);

        let mut live_lat = LatencyProfile::new();
        live_lat.record_ws_lag(100);
        live_lat.record_order_rtt(400);
        assert_eq!(live_lat.effective_exec_delay_ms(), 300);
        assert_eq!(live_lat.regime(), LatencyRegime::High);

        let mut ct = CalibrationTracker::new();
        for i in 0..10 {
            ct.record_baseline(if i < 9 { dec!(0.50) } else { dec!(-0.20) });
            ct.record_live(if i < 4 { dec!(0.20) } else { dec!(-0.40) });
        }
        assert!(!ct.is_aligned(10, dec!(0.25)));
    }

    #[test]
    fn calibration_tracker_flags_toxic_fill_and_fill_rate_collapse() {
        let mut ct = CalibrationTracker::new();
        for i in 0..10 {
            ct.record_live_fill_outcome(true, i < 6);
        }
        let reason = ct.drift_alert_reason(10, dec!(0.25), dec!(0.40), dec!(0.20));
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.starts_with("toxic_fill_rate_high")),
            "expected toxic fill alert, got {reason:?}"
        );

        ct.reset();
        for i in 0..10 {
            ct.record_live_fill_outcome(i == 0, false);
        }
        let reason2 = ct.drift_alert_reason(10, dec!(0.25), dec!(0.40), dec!(0.20));
        assert!(
            reason2
                .as_deref()
                .is_some_and(|r| r.starts_with("fill_rate_collapse")),
            "expected fill rate collapse alert, got {reason2:?}"
        );
    }

    #[test]
    fn toxic_fill_alert_is_not_shadowed_by_wr_drift() {
        let mut ct = CalibrationTracker::new();
        for _ in 0..10 {
            ct.record_baseline(dec!(1.0));
            ct.record_live(dec!(-1.0));
            ct.record_live_fill_outcome(true, true);
        }
        assert!(
            ct.drift_alert_reason(10, dec!(0.25), dec!(0.40), dec!(0.20))
                .as_deref()
                .is_some_and(|r| r.starts_with("sim_to_real_wr_drift"))
        );
        assert!(
            ct.toxic_fill_alert(10, dec!(0.40))
                .as_deref()
                .is_some_and(|r| r.starts_with("toxic_fill_rate_high")),
            "toxic_fill_alert must fire independently even when wr drift is also active"
        );
    }
}
