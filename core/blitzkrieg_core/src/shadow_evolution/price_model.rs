//! Shadow Evolution 2.0 — Online Price Drift & Latency Decay Modeling.
//!
//! Uses a lightweight 5-feature exponentially-weighted Recursive Least Squares
//! (EW-RLS) estimator to model short-horizon price drift `E[ΔP(Δt) | X]` from
//! observed microstructure features (`[1, obi, spread, spot_momentum,
//! time_left_norm]`), paired with an empirical delay-decay curve across
//! `[50, 150, 300, 600, 1500, 5000] ms` horizons. Zero external dependencies,
//! deterministic microsecond updates.

use super::episode::{DELAY_HORIZONS_MS, ShadowEpisode};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

const DIM: usize = 5;
const FORGETTING_FACTOR: f64 = 0.99;

/// Feature vector extracted at signal/decision time.
#[derive(Debug, Clone, Copy, Default)]
pub struct PriceFeatures {
    pub obi: f64,
    pub spread: f64,
    pub spot_momentum: f64,
    pub time_left_norm: f64,
}

impl PriceFeatures {
    pub fn to_vec(self) -> [f64; DIM] {
        [
            1.0,
            self.obi.clamp(-1.0, 1.0),
            self.spread.clamp(0.0, 1.0),
            self.spot_momentum.clamp(-0.5, 0.5),
            self.time_left_norm.clamp(0.0, 1.0),
        ]
    }
}

/// Online EW-RLS linear drift model + empirical latency-decay curve.
#[derive(Debug, Clone)]
pub struct OnlinePriceModel {
    weights: [f64; DIM],
    cov: [[f64; DIM]; DIM],
    updates: u64,
    /// Exponentially smoothed mean adverse price move (in bps) at each horizon.
    decay_bps: [f64; 6],
    decay_counts: [u64; 6],
}

impl Default for OnlinePriceModel {
    fn default() -> Self {
        Self::new()
    }
}

impl OnlinePriceModel {
    pub fn new() -> Self {
        let mut cov = [[0.0; DIM]; DIM];
        for (i, row) in cov.iter_mut().enumerate() {
            row[i] = 10.0;
        }
        Self {
            weights: [0.0; DIM],
            cov,
            updates: 0,
            decay_bps: [0.0; 6],
            decay_counts: [0; 6],
        }
    }

    /// Predict expected price change `E[ΔP | features]`.
    pub fn predict_drift(&self, features: PriceFeatures) -> f64 {
        let x = features.to_vec();
        self.weights
            .iter()
            .zip(x.iter())
            .map(|(w, xi)| w * xi)
            .sum()
    }

    /// Incremental EW-RLS update from one observed `(features, realized_delta_p)`.
    pub fn update(&mut self, features: PriceFeatures, realized_delta_p: f64) {
        if !realized_delta_p.is_finite() {
            return;
        }
        let x = features.to_vec();
        let mut px = [0.0; DIM];
        for (px_i, row) in px.iter_mut().zip(self.cov.iter()) {
            *px_i = row.iter().zip(x.iter()).map(|(c, xj)| c * xj).sum();
        }
        let xpx: f64 = x.iter().zip(px.iter()).map(|(xi, pxi)| xi * pxi).sum();
        let denom = FORGETTING_FACTOR + xpx;
        if denom <= 1e-12 || !denom.is_finite() {
            return;
        }
        let pred = self.predict_drift(features);
        let err = realized_delta_p - pred;
        let mut k = [0.0; DIM];
        for ((k_i, w_i), &px_i) in k.iter_mut().zip(self.weights.iter_mut()).zip(px.iter()) {
            *k_i = px_i / denom;
            *w_i += *k_i * err;
        }
        let inv_lambda = 1.0 / FORGETTING_FACTOR;
        for (row, &k_i) in self.cov.iter_mut().zip(k.iter()) {
            for (c, &px_j) in row.iter_mut().zip(px.iter()) {
                *c = (*c - k_i * px_j) * inv_lambda;
            }
        }
        self.updates += 1;
    }

    /// Ingest a finalized episode's multi-delay counterfactual horizons to update
    /// both the drift estimator and the latency-decay curve.
    pub fn ingest_episode(&mut self, ep: &ShadowEpisode, spot_momentum: f64) {
        let base_mid = ep.mid_at_signal.to_f64().unwrap_or(0.0);
        if base_mid <= 1e-6 {
            return;
        }
        let features = PriceFeatures {
            obi: ep.obi.to_f64().unwrap_or(0.0),
            spread: ep.spread.to_f64().unwrap_or(0.0),
            spot_momentum,
            time_left_norm: (ep.time_left_sec.clamp(0, 900) as f64) / 900.0,
        };
        for h in &ep.horizons {
            let h_mid = h.mid.to_f64().unwrap_or(base_mid);
            let delta = h_mid - base_mid;
            if let Some(idx) = DELAY_HORIZONS_MS.iter().position(|d| *d == h.delay_ms) {
                let adverse_bps = (delta.abs() / base_mid) * 10_000.0;
                let alpha = if self.decay_counts[idx] < 20 {
                    1.0 / (self.decay_counts[idx] + 1) as f64
                } else {
                    0.05
                };
                self.decay_bps[idx] = (1.0 - alpha) * self.decay_bps[idx] + alpha * adverse_bps;
                self.decay_counts[idx] += 1;
            }
            if h.delay_ms == 300 || (ep.horizons.len() == 1) {
                self.update(features, delta);
            }
        }
    }

    /// Recommended extra edge buffer (in bps) to compensate for host execution
    /// delay `delay_ms`, interpolated from the observed latency-decay curve.
    pub fn latency_edge_buffer_bps(&self, delay_ms: i64) -> Decimal {
        if delay_ms <= 0 || self.decay_counts.iter().all(|c| *c == 0) {
            return Decimal::ZERO;
        }
        let mut last_val = 0.0;
        let mut last_ms = 0i64;
        for (i, &h_ms) in DELAY_HORIZONS_MS.iter().enumerate() {
            if self.decay_counts[i] == 0 {
                continue;
            }
            let val = self.decay_bps[i];
            if delay_ms <= h_ms {
                let span = (h_ms - last_ms).max(1) as f64;
                let frac = ((delay_ms - last_ms).max(0) as f64) / span;
                let interp = last_val + (val - last_val) * frac;
                return Decimal::from_f64_retain(interp.max(0.0))
                    .map(|d| d.round_dp(2))
                    .unwrap_or(Decimal::ZERO);
            }
            last_ms = h_ms;
            last_val = val;
        }
        Decimal::from_f64_retain(last_val.max(0.0))
            .map(|d| d.round_dp(2))
            .unwrap_or(Decimal::ZERO)
    }

    pub fn updates(&self) -> u64 {
        self.updates
    }

    pub fn weights(&self) -> [f64; DIM] {
        self.weights
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow_evolution::episode::{DelayHorizonSnapshot, EpisodeKind, ShadowEpisode};
    use crate::shadow_evolution::latency::LatencyRegime;
    use rust_decimal_macros::dec;

    #[test]
    fn rls_converges_on_linear_obi_drift() {
        let mut model = OnlinePriceModel::new();
        for i in 0..80 {
            let obi = ((i % 10) as f64 - 4.5) / 5.0;
            let f = PriceFeatures {
                obi,
                spread: 0.02,
                spot_momentum: 0.0,
                time_left_norm: 0.5,
            };
            model.update(f, 0.05 * obi);
        }
        let pred = model.predict_drift(PriceFeatures {
            obi: 0.8,
            spread: 0.02,
            spot_momentum: 0.0,
            time_left_norm: 0.5,
        });
        assert!((pred - 0.04).abs() < 0.005, "pred={pred}");
    }

    #[test]
    fn delay_decay_curve_scales_with_host_latency() {
        let mut model = OnlinePriceModel::new();
        let ep = ShadowEpisode {
            timestamp_ms: 1000,
            kind: EpisodeKind::Shadow,
            strategy: "s".into(),
            variant_id: "baseline".into(),
            token_id: "t".into(),
            entry_price: dec!(0.50),
            exit_price: dec!(0.52),
            net_pnl: dec!(0.20),
            hold_sec: 10,
            obi: dec!(0.5),
            spread: dec!(0.02),
            mid_at_signal: dec!(0.50),
            spot_price: None,
            time_left_sec: 500,
            latency_p50_ms: 100,
            latency_p90_ms: 250,
            latency_regime: LatencyRegime::Medium,
            mfe: dec!(0.03),
            mae: dec!(-0.01),
            horizons: vec![
                DelayHorizonSnapshot {
                    delay_ms: 50,
                    mid: dec!(0.502),
                    bid: None,
                    ask: None,
                },
                DelayHorizonSnapshot {
                    delay_ms: 300,
                    mid: dec!(0.510),
                    bid: None,
                    ask: None,
                },
            ],
        };
        model.ingest_episode(&ep, 0.0);
        let buf_low = model.latency_edge_buffer_bps(50);
        let buf_high = model.latency_edge_buffer_bps(300);
        assert!(buf_high > buf_low, "high={buf_high}, low={buf_low}");
    }
}
