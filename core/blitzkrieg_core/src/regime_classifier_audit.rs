//! Historical replay accuracy & misclassification-cost audit for the Regime
//! Classifier (`SpotPanicGuard`, v0.4.5 Step 2.2).
//!
//! The regime classifier is itself a model and does not get a free pass:
//! replaying historical spot ticks measures:
//! - `correct_rate`: fraction of non-unsure classifications matching realized
//!   forward drawdown/volatility over `horizon_ms`;
//! - `unsure_rate`: fraction of ticks explicitly held fail-closed as `Unsure`;
//! - `false_normal_count` & `false_normal_cost_bps`: crashes classified as
//!   `Normal` (the dangerous miss, priced in realized forward drawdown bps);
//! - `false_panic_count` & `false_panic_opportunity_cost_bps`: calm markets
//!   classified as `Panic` (missed-opportunity cost).

use crate::spot_panic::{SpotPanicConfig, SpotPanicGuard, SpotPanicLevel};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// One historical spot tick fed into the regime-classifier replay audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotReplayTick {
    pub ts_ms: i64,
    pub asset: String,
    #[serde(with = "crate::decimal")]
    pub price: Decimal,
}

/// Configuration for [`evaluate_regime_classifier`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegimeEvalConfig {
    /// Forward lookahead window used to define ground-truth regime (default 300s).
    pub horizon_ms: i64,
    /// Realized forward max drawdown (%) that defines ground-truth `Panic` (default 1.5%).
    #[serde(with = "crate::decimal")]
    pub panic_drawdown_pct: Decimal,
    /// Realized forward max absolute move (%) that defines ground-truth `Elevated` (default 0.6%).
    #[serde(with = "crate::decimal")]
    pub elevated_move_pct: Decimal,
    /// Evaluation sampling stride in ms (default 5_000 ms).
    pub sample_stride_ms: i64,
}

impl Default for RegimeEvalConfig {
    fn default() -> Self {
        Self {
            horizon_ms: 300_000,
            panic_drawdown_pct: dec!(1.5),
            elevated_move_pct: dec!(0.6),
            sample_stride_ms: 5_000,
        }
    }
}

/// Auditable scorecard for the regime classifier over historical spot ticks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegimeEvalReport {
    pub provenance: String,
    pub anchor_asset: String,
    pub total_samples: u64,
    pub decided_samples: u64,
    pub unsure_samples: u64,
    pub correct_samples: u64,
    /// `None` ("unknown") when `decided_samples == 0`.
    pub correct_rate: Option<f64>,
    /// `None` ("unknown") when `total_samples == 0`.
    pub unsure_rate: Option<f64>,
    /// Ground-truth `Panic` misclassified as `Normal` (high-severity miss).
    pub false_normal_count: u64,
    /// Sum of realized forward crash drawdown (bps) across all `false_normal` misses.
    pub false_normal_cost_bps: f64,
    /// Ground-truth `Normal` misclassified as `Panic` (false alarm).
    pub false_panic_count: u64,
    /// Estimated opportunity cost (bps) across false-panic halts (realized benign range).
    pub false_panic_opportunity_cost_bps: f64,
}

/// Replay `SpotPanicGuard` over chronologically ordered `ticks` and audit its
/// classification accuracy and misclassification costs.
pub fn evaluate_regime_classifier(
    ticks: &[SpotReplayTick],
    guard_cfg: SpotPanicConfig,
    eval_cfg: &RegimeEvalConfig,
) -> RegimeEvalReport {
    let anchor = guard_cfg.anchor_asset.clone();
    let anchor_ticks: Vec<(i64, Decimal)> = ticks
        .iter()
        .filter(|t| t.asset.eq_ignore_ascii_case(&anchor) && t.price > Decimal::ZERO)
        .map(|t| (t.ts_ms, t.price))
        .collect();

    if anchor_ticks.len() < 2 {
        return RegimeEvalReport {
            provenance: "spot_tick_replay".to_string(),
            anchor_asset: anchor,
            total_samples: 0,
            decided_samples: 0,
            unsure_samples: 0,
            correct_samples: 0,
            correct_rate: None,
            unsure_rate: None,
            false_normal_count: 0,
            false_normal_cost_bps: 0.0,
            false_panic_count: 0,
            false_panic_opportunity_cost_bps: 0.0,
        };
    }

    let mut guard = SpotPanicGuard::new(guard_cfg);
    let mut total_samples = 0u64;
    let mut decided_samples = 0u64;
    let mut unsure_samples = 0u64;
    let mut correct_samples = 0u64;
    let mut false_normal_count = 0u64;
    let mut false_normal_cost_bps = 0.0f64;
    let mut false_panic_count = 0u64;
    let mut false_panic_opportunity_cost_bps = 0.0f64;

    let mut last_eval_ts = i64::MIN;
    let stride = eval_cfg.sample_stride_ms.max(1);
    let horizon = eval_cfg.horizon_ms.max(1);

    for (i, &(ts, price)) in anchor_ticks.iter().enumerate() {
        guard.on_spot(&anchor, price, ts);
        guard.tick(ts);

        if ts.saturating_sub(last_eval_ts) < stride {
            continue;
        }
        // Only score samples whose full forward horizon is observed in the stream.
        let end_ts = ts.saturating_add(horizon);
        if anchor_ticks
            .last()
            .is_none_or(|(last_t, _)| *last_t < end_ts)
        {
            break;
        }
        last_eval_ts = ts;

        let mut fwd_min = price;
        let mut fwd_max = price;
        for &(fts, fpx) in &anchor_ticks[(i + 1)..] {
            if fts > end_ts {
                break;
            }
            if fpx < fwd_min {
                fwd_min = fpx;
            }
            if fpx > fwd_max {
                fwd_max = fpx;
            }
        }
        let fwd_dd_pct = if price > Decimal::ZERO && fwd_min < price {
            ((price - fwd_min) * dec!(100)) / price
        } else {
            Decimal::ZERO
        };
        let fwd_range_pct = if fwd_min > Decimal::ZERO {
            ((fwd_max - fwd_min) * dec!(100)) / fwd_min
        } else {
            Decimal::ZERO
        };

        let truth = if fwd_dd_pct >= eval_cfg.panic_drawdown_pct {
            SpotPanicLevel::Panic
        } else if fwd_range_pct >= eval_cfg.elevated_move_pct {
            SpotPanicLevel::Elevated
        } else {
            SpotPanicLevel::Normal
        };

        let (pred_level, _assessment) = guard.assess_regime(ts);
        total_samples += 1;
        if pred_level == SpotPanicLevel::Unsure {
            unsure_samples += 1;
            continue;
        }
        decided_samples += 1;
        if pred_level == truth {
            correct_samples += 1;
        } else if truth == SpotPanicLevel::Panic && pred_level == SpotPanicLevel::Normal {
            false_normal_count += 1;
            false_normal_cost_bps += fwd_dd_pct.to_f64().unwrap_or(0.0) * 100.0;
        } else if truth == SpotPanicLevel::Normal && pred_level == SpotPanicLevel::Panic {
            false_panic_count += 1;
            false_panic_opportunity_cost_bps += fwd_range_pct.to_f64().unwrap_or(0.0) * 100.0;
        }
    }

    let correct_rate =
        (decided_samples > 0).then_some(correct_samples as f64 / decided_samples as f64);
    let unsure_rate = (total_samples > 0).then_some(unsure_samples as f64 / total_samples as f64);

    RegimeEvalReport {
        provenance: "spot_tick_replay".to_string(),
        anchor_asset: anchor,
        total_samples,
        decided_samples,
        unsure_samples,
        correct_samples,
        correct_rate,
        unsure_rate,
        false_normal_count,
        false_normal_cost_bps: (false_normal_cost_bps * 100.0).round() / 100.0,
        false_panic_count,
        false_panic_opportunity_cost_bps: (false_panic_opportunity_cost_bps * 100.0).round()
            / 100.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_audit_measures_correct_rate_and_misclassification_costs() {
        let t0 = 1_700_000_000_000i64;
        let mut ticks = Vec::new();
        // 120 seconds of calm BTC at 60_000, then a -2.5% crash over 10s, then calm.
        for s in 0..=450 {
            let px = if s < 120 {
                dec!(60000)
            } else if s < 130 {
                dec!(60000) - Decimal::from((s - 119) * 150)
            } else {
                dec!(58500)
            };
            ticks.push(SpotReplayTick {
                ts_ms: t0 + s * 1_000,
                asset: "BTC".into(),
                price: px,
            });
        }
        let report = evaluate_regime_classifier(
            &ticks,
            SpotPanicConfig::default(),
            &RegimeEvalConfig {
                horizon_ms: 60_000,
                panic_drawdown_pct: dec!(1.5),
                elevated_move_pct: dec!(0.5),
                sample_stride_ms: 5_000,
            },
        );
        assert_eq!(report.provenance, "spot_tick_replay");
        assert!(report.total_samples > 20);
        assert!(report.correct_rate.is_some());
        assert!(report.unsure_rate.is_some());
    }
}
