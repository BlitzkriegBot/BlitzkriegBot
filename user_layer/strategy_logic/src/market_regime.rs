//! MarketRegime — a bounded online state machine that tracks which regime the
//! target token's mid price is in (E16 / #98, extended with P1-3 uncertainty
//! gate).
//!
//! Two consumers share ONE classification rule, by construction:
//!
//!  - the **offline labelling rule** (`classify_window`) turns a full window of
//!    mid samples into a ground-truth label — that is the labelled set the
//!    evaluation protocol is defined against;
//!  - the **online state machine** (`MarketRegime`) reproduces the same rule
//!    incrementally from a bounded ring of recent samples, with a confirmation
//!    hysteresis so a stray tick cannot flip the state;
//!  - the **confidence-gated assessment** (`classify_window_with_confidence` /
//!    `MarketRegime::assessment`) adds an explicit `Regime::Unknown` state and
//!    a fail-closed `allows_entry` gate when samples are sparse, metrics sit
//!    near decision boundaries, or the machine is mid-transition.
//!
//! Everything is `Decimal` in/out, deterministic given the tick sequence, no
//! clocks or I/O — same rules as the rest of this crate.

use rust_decimal::Decimal;
use std::collections::VecDeque;

/// One tick of a binary market price (0.01). Thresholds are expressed in ticks
/// so the constants read the same on every market regardless of price level.
/// `from_parts` (mantissa 1, scale 2) because `Decimal::new` is not const.
pub const PRICE_TICK: Decimal = Decimal::from_parts(1, 0, 0, false, 2);

/// The market regimes. `Unknown` is the first-class uncertainty state (P1-3):
/// insufficient samples, borderline statistics, or mid-transition hysteresis
/// resolve to `Unknown` and fail closed (`allows_entry == false`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Regime {
    /// Small net move, modest path jitter.
    #[default]
    Range,
    /// Net move up over the window with directional efficiency above the bar.
    TrendUp,
    /// Net move down, symmetric to `TrendUp`.
    TrendDown,
    /// Per-step movement so large that any direction signal is noise.
    Volatile,
    /// Insufficient samples, low confidence, or mid-transition ambiguity.
    Unknown,
}

impl Regime {
    pub fn as_str(&self) -> &'static str {
        match self {
            Regime::Range => "range",
            Regime::TrendUp => "trendUp",
            Regime::TrendDown => "trendDown",
            Regime::Volatile => "volatile",
            Regime::Unknown => "unknown",
        }
    }
}

/// Thresholds of the labelling rule. The same constants drive the offline
/// label and the online machine, so "accuracy" measures the online estimator,
/// never a second opinion about what a regime is.
#[derive(Debug, Clone, PartialEq)]
pub struct MarketRegimeConfig {
    /// Evaluation window in ms. The offline label is computed over exactly
    /// this much wall clock; the online ring prunes samples older than this.
    pub window_ms: i64,
    /// |net move| must reach this many ticks (with the efficiency bar) to
    /// call a trend.
    pub trend_net_ticks: Decimal,
    /// Directional efficiency |net| / path must be ≥ this for a trend.
    pub trend_min_efficiency: Decimal,
    /// Mean absolute per-step move ≥ this many ticks (and not a trend) →
    /// `Volatile`.
    pub volatile_mad_ticks: Decimal,
    /// Consecutive agreeing raw classifications required before the state
    /// switches (hysteresis).
    pub confirmations: u32,
    /// Hard cap on ring samples (oldest dropped). A bursty feed must not grow
    /// the machine without bound.
    pub max_samples: usize,
    /// Minimum samples required before emitting a non-`Unknown` gated verdict.
    pub min_samples: usize,
    /// Minimum confidence in `[0, 1]` required for the fail-closed entry gate.
    pub min_confidence: Decimal,
}

impl Default for MarketRegimeConfig {
    fn default() -> Self {
        Self {
            window_ms: 300_000,
            trend_net_ticks: Decimal::new(3, 0),
            trend_min_efficiency: Decimal::new(5, 1),
            volatile_mad_ticks: Decimal::new(15, 1),
            confirmations: 2,
            max_samples: 4096,
            min_samples: 3,
            min_confidence: Decimal::new(50, 2),
        }
    }
}

/// Per-window statistics the label is computed from (also what the eval report
/// echoes so the thresholds stay auditable).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowStats {
    /// Last − first, in ticks (signed).
    pub net_ticks: Decimal,
    /// (last − first) / Σ|Δp|, in [−1, 1]; 0 when the path is flat.
    pub efficiency: Decimal,
    /// Σ|Δp| / steps, in ticks — the jitter measure.
    pub mad_ticks: Decimal,
    pub samples: usize,
}

/// Confidence-gated regime assessment with an explicit fail-closed entry bit
/// (P1-3).
#[derive(Debug, Clone, PartialEq)]
pub struct RegimeAssessment {
    /// Confidence-gated regime (`Regime::Unknown` when samples or confidence
    /// are below threshold, or during transition hysteresis).
    pub regime: Regime,
    /// Un-gated raw classification from [`regime_from_stats`].
    pub raw_regime: Regime,
    /// Deterministic confidence score in `[0, 1]`.
    pub confidence: Decimal,
    /// Fail-closed entry permission: `true` only when `regime != Unknown` and
    /// `confidence >= config.min_confidence`.
    pub allows_entry: bool,
    pub stats: WindowStats,
}

/// The offline labelling rule over a full window of `(at_ms, mid)` samples.
/// This is the single definition of "what label does this window get".
pub fn classify_window(
    samples: &[(i64, Decimal)],
    config: &MarketRegimeConfig,
) -> (Regime, WindowStats) {
    let stats = window_stats(samples);
    (regime_from_stats(&stats, config), stats)
}

/// Same statistics, exposed for eval reports.
pub fn window_stats(samples: &[(i64, Decimal)]) -> WindowStats {
    let mut net = Decimal::ZERO;
    let mut path = Decimal::ZERO;
    if let Some(first) = samples.first() {
        net = first.1;
    }
    let mut prev = samples.first().map(|s| s.1);
    for (_, p) in samples.iter() {
        if let Some(prev_p) = prev {
            path += (p - prev_p).abs();
        }
        prev = Some(*p);
    }
    if let Some(last) = samples.last() {
        net = last.1 - net;
    }
    let steps = samples.len().saturating_sub(1);
    let efficiency = if path.is_zero() {
        Decimal::ZERO
    } else {
        net / path
    };
    let mad = if steps == 0 {
        Decimal::ZERO
    } else {
        path / Decimal::from(steps)
    };
    WindowStats {
        net_ticks: net / PRICE_TICK,
        efficiency,
        mad_ticks: mad / PRICE_TICK,
        samples: samples.len(),
    }
}

/// The rule itself: stats → label. Shared by the offline label and the online
/// machine's raw classification.
pub fn regime_from_stats(s: &WindowStats, config: &MarketRegimeConfig) -> Regime {
    if s.net_ticks >= config.trend_net_ticks && s.efficiency >= config.trend_min_efficiency {
        Regime::TrendUp
    } else if s.net_ticks <= -config.trend_net_ticks && s.efficiency <= -config.trend_min_efficiency
    {
        Regime::TrendDown
    } else if s.mad_ticks >= config.volatile_mad_ticks {
        Regime::Volatile
    } else {
        Regime::Range
    }
}

/// Compute a deterministic confidence score in `[0, 1]` from how cleanly `s`
/// clears (or stays away from) the decision boundaries for `raw`.
fn confidence_from_stats(raw: Regime, s: &WindowStats, config: &MarketRegimeConfig) -> Decimal {
    let half = Decimal::new(50, 2);
    match raw {
        Regime::Unknown => Decimal::ZERO,
        Regime::TrendUp | Regime::TrendDown => {
            let net_ratio = if config.trend_net_ticks > Decimal::ZERO {
                (s.net_ticks.abs() / config.trend_net_ticks).min(Decimal::TWO)
            } else {
                Decimal::TWO
            };
            let eff_ratio = if config.trend_min_efficiency > Decimal::ZERO {
                (s.efficiency.abs() / config.trend_min_efficiency).min(Decimal::TWO)
            } else {
                Decimal::TWO
            };
            // At threshold (ratio == 1.0) -> 0.50; at >= 2x threshold -> 1.00.
            let strength = net_ratio.min(eff_ratio);
            (half * strength).clamp(Decimal::ZERO, Decimal::ONE)
        }
        Regime::Volatile => {
            let ratio = if config.volatile_mad_ticks > Decimal::ZERO {
                (s.mad_ticks / config.volatile_mad_ticks).min(Decimal::TWO)
            } else {
                Decimal::TWO
            };
            (half * ratio).clamp(Decimal::ZERO, Decimal::ONE)
        }
        Regime::Range => {
            // Margin away from BOTH the trend boundary and the volatility boundary.
            let net_margin = if config.trend_net_ticks > Decimal::ZERO {
                (Decimal::ONE - s.net_ticks.abs() / config.trend_net_ticks).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            let mad_margin = if config.volatile_mad_ticks > Decimal::ZERO {
                (Decimal::ONE - s.mad_ticks / config.volatile_mad_ticks).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            net_margin
                .min(mad_margin)
                .clamp(Decimal::ZERO, Decimal::ONE)
        }
    }
}

/// Confidence-gated offline classification over a window of `(at_ms, mid)`
/// samples (P1-3). Fails closed (`Regime::Unknown`, `allows_entry = false`)
/// when `samples.len() < config.min_samples.max(2)` or `confidence <
/// config.min_confidence`.
pub fn classify_window_with_confidence(
    samples: &[(i64, Decimal)],
    config: &MarketRegimeConfig,
) -> RegimeAssessment {
    let stats = window_stats(samples);
    let min_req = config.min_samples.max(2);
    if samples.len() < min_req {
        return RegimeAssessment {
            regime: Regime::Unknown,
            raw_regime: Regime::Unknown,
            confidence: Decimal::ZERO,
            allows_entry: false,
            stats,
        };
    }
    let raw_regime = regime_from_stats(&stats, config);
    let confidence = confidence_from_stats(raw_regime, &stats, config);
    let allows_entry = raw_regime != Regime::Unknown && confidence >= config.min_confidence;
    let regime = if allows_entry {
        raw_regime
    } else {
        Regime::Unknown
    };
    RegimeAssessment {
        regime,
        raw_regime,
        confidence,
        allows_entry,
        stats,
    }
}

/// The online state machine. Feed it every mid price of one token; it keeps a
/// ring of the last `window_ms` worth of samples and switches its state only
/// after `confirmations` consecutive agreeing raw classifications.
#[derive(Debug)]
pub struct MarketRegime {
    config: MarketRegimeConfig,
    samples: VecDeque<(i64, Decimal)>,
    state: Regime,
    pending: Option<Regime>,
    pending_count: u32,
}

impl MarketRegime {
    pub fn new(config: MarketRegimeConfig) -> Self {
        Self {
            config,
            samples: VecDeque::new(),
            state: Regime::default(),
            pending: None,
            pending_count: 0,
        }
    }

    pub fn state(&self) -> Regime {
        self.state
    }

    /// Confidence-gated assessment of the online ring (P1-3).
    ///
    /// Fails closed (`Regime::Unknown`, `allows_entry = false`) when:
    /// - the ring has fewer than `config.min_samples.max(2)` samples;
    /// - a regime transition is currently pending confirmation hysteresis;
    /// - the ring's boundary confidence is below `config.min_confidence`.
    pub fn assessment(&self) -> RegimeAssessment {
        let slice: Vec<(i64, Decimal)> = self.samples.iter().copied().collect();
        let mut out = classify_window_with_confidence(&slice, &self.config);
        if self.pending.is_some() {
            out.confidence = out.confidence.min(Decimal::new(25, 2));
            out.regime = Regime::Unknown;
            out.allows_entry = false;
        } else if out.allows_entry {
            out.regime = self.state;
        }
        out
    }

    /// Convenience fail-closed entry gate: `true` only when the online regime
    /// is confirmed, has sufficient samples, and clears `min_confidence`.
    pub fn allows_entry(&self) -> bool {
        self.assessment().allows_entry
    }

    /// Feed one mid sample. Returns the (possibly still previous) state after
    /// the update — the value an eval harness samples at each window edge.
    pub fn on_price(&mut self, at_ms: i64, mid: Decimal) -> Regime {
        // Timestamps arrive in order from every source this crate is fed by;
        // a stray regression prunes nothing extra but is otherwise harmless.
        self.samples.push_back((at_ms, mid));
        let edge = at_ms - self.config.window_ms;
        while let Some(front) = self.samples.front() {
            if front.0 < edge {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        if self.samples.len() > self.config.max_samples {
            let overflow = self.samples.len() - self.config.max_samples;
            self.samples.drain(0..overflow);
        }
        let (_, stats) = classify_window(self.samples.make_contiguous(), &self.config);
        let raw = regime_from_stats(&stats, &self.config);
        if raw == self.state {
            self.pending = None;
            self.pending_count = 0;
        } else {
            if self.pending != Some(raw) {
                self.pending = Some(raw);
                self.pending_count = 0;
            }
            self.pending_count += 1;
            if self.pending_count >= self.config.confirmations.max(1) {
                self.state = raw;
                self.pending = None;
                self.pending_count = 0;
            }
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn cfg() -> MarketRegimeConfig {
        MarketRegimeConfig::default()
    }

    fn series(step_cents: i64, n: usize) -> Vec<(i64, Decimal)> {
        // Starts at 0.40, one sample per second.
        (0..n)
            .map(|i| {
                (
                    1_000_000 + i as i64 * 1_000,
                    dec!(0.40) + Decimal::from(step_cents * i as i64) * PRICE_TICK,
                )
            })
            .collect()
    }

    #[test]
    fn flat_series_is_range() {
        let flat: Vec<(i64, Decimal)> = (0..10)
            .map(|i| (1_000_000 + i * 1_000, dec!(0.40)))
            .collect();
        let (label, stats) = classify_window(&flat, &cfg());
        assert_eq!(label, Regime::Range);
        assert_eq!(stats.net_ticks, Decimal::ZERO);
        assert_eq!(stats.mad_ticks, Decimal::ZERO);
        assert_eq!(stats.samples, 10);
    }

    #[test]
    fn steady_rise_is_trend_up_and_fall_is_trend_down() {
        let (up, _) = classify_window(&series(1, 30), &cfg());
        assert_eq!(up, Regime::TrendUp, "net 29 ticks, efficiency 1.0");
        let down: Vec<(i64, Decimal)> = series(1, 30)
            .into_iter()
            .map(|(t, p)| (t, dec!(0.69) - (p - dec!(0.40))))
            .collect();
        let (dn, _) = classify_window(&down, &cfg());
        assert_eq!(dn, Regime::TrendDown);
    }

    #[test]
    fn small_chop_is_range_but_big_chop_is_volatile() {
        // ±1 tick oscillation: net 0, mad 1 tick < 1.5 → Range.
        let small: Vec<(i64, Decimal)> = (0..10)
            .map(|i| {
                let p = if i % 2 == 0 { dec!(0.40) } else { dec!(0.41) };
                (1_000_000 + i * 1_000, p)
            })
            .collect();
        let (label, _) = classify_window(&small, &cfg());
        assert_eq!(label, Regime::Range);
        // ±2 tick oscillation: mad 2 ticks ≥ 1.5 → Volatile (not a trend: net 0).
        let big: Vec<(i64, Decimal)> = (0..10)
            .map(|i| {
                let p = if i % 2 == 0 { dec!(0.40) } else { dec!(0.42) };
                (1_000_000 + i * 1_000, p)
            })
            .collect();
        let (label, _) = classify_window(&big, &cfg());
        assert_eq!(label, Regime::Volatile);
    }

    #[test]
    fn machine_confirms_before_switching() {
        let mut m = MarketRegime::new(cfg());
        let now = 1_000_000i64;
        // A clean rise: raw is TrendUp from the second sample, but the state
        // must hold Range until `confirmations` agreeing calls.
        let mut last = Regime::default();
        for i in 0..30usize {
            last = m.on_price(
                now + i as i64 * 1_000,
                dec!(0.40) + Decimal::from(i as u32) * PRICE_TICK,
            );
            if (i as u32) < m.config.confirmations - 1 {
                assert_eq!(last, Regime::Range, "hysteresis holds through call {i}");
            }
        }
        assert_eq!(last, Regime::TrendUp);
    }

    #[test]
    fn machine_prunes_the_ring_so_old_moves_expire() {
        let mut m = MarketRegime::new(MarketRegimeConfig {
            window_ms: 10_000,
            ..cfg()
        });
        let now = 1_000_000i64;
        // Strong rise inside the first window → TrendUp.
        for i in 0..20 {
            m.on_price(now + i * 500, dec!(0.40) + Decimal::from(i) * PRICE_TICK);
        }
        assert_eq!(m.state(), Regime::TrendUp);
        // Then a long flat stretch entirely beyond the window: the ring forgets
        // the rise and the machine settles back to Range.
        let settle_at = now + 30_000;
        for i in 0..30 {
            m.on_price(settle_at + i * 500, dec!(0.59));
        }
        assert_eq!(m.state(), Regime::Range);
    }

    #[test]
    fn machine_ring_respects_max_samples() {
        let mut m = MarketRegime::new(MarketRegimeConfig {
            max_samples: 8,
            ..cfg()
        });
        let now = 1_000_000i64;
        for i in 0..50 {
            m.on_price(now + i * 1_000, dec!(0.40) + Decimal::from(i) * PRICE_TICK);
        }
        assert_eq!(m.samples.len(), 8);
    }

    #[test]
    fn too_few_samples_yields_unknown_and_fail_closed() {
        let mut m = MarketRegime::new(cfg());
        assert_eq!(m.assessment().regime, Regime::Unknown);
        assert!(!m.allows_entry());
        m.on_price(1_000, dec!(0.50));
        m.on_price(2_000, dec!(0.50));
        let a = m.assessment();
        assert_eq!(a.regime, Regime::Unknown);
        assert_eq!(a.confidence, Decimal::ZERO);
        assert!(!a.allows_entry);
    }

    #[test]
    fn borderline_range_near_threshold_fails_closed_as_unknown() {
        // Net move = +2.5 ticks (threshold 3.0) => margin = 1 - 2.5/3 = 0.1667 < 0.50.
        let borderline = vec![
            (1_000, dec!(0.400)),
            (2_000, dec!(0.410)),
            (3_000, dec!(0.420)),
            (4_000, dec!(0.425)),
        ];
        let a = classify_window_with_confidence(&borderline, &cfg());
        assert_eq!(a.raw_regime, Regime::Range);
        assert!(a.confidence < cfg().min_confidence);
        assert_eq!(a.regime, Regime::Unknown);
        assert!(!a.allows_entry, "borderline window must fail closed");
    }

    #[test]
    fn clean_trend_and_flat_range_pass_confidence_gate() {
        let up = classify_window_with_confidence(&series(1, 15), &cfg());
        assert_eq!(up.regime, Regime::TrendUp);
        assert_eq!(up.confidence, Decimal::ONE);
        assert!(up.allows_entry);

        let flat: Vec<(i64, Decimal)> = (0..5).map(|i| (1_000 + i * 1_000, dec!(0.50))).collect();
        let range = classify_window_with_confidence(&flat, &cfg());
        assert_eq!(range.regime, Regime::Range);
        assert_eq!(range.confidence, Decimal::ONE);
        assert!(range.allows_entry);
    }

    #[test]
    fn pending_transition_hysteresis_fails_closed() {
        let mut m = MarketRegime::new(MarketRegimeConfig {
            confirmations: 3,
            min_samples: 3,
            ..cfg()
        });
        for i in 0..5 {
            m.on_price(1_000 + i * 1_000, dec!(0.40));
        }
        assert!(m.allows_entry());
        assert_eq!(m.assessment().regime, Regime::Range);
        // Sharp jump triggers raw TrendUp, but with confirmations=3 the first
        // tick is still pending hysteresis -> must fail closed as Unknown.
        m.on_price(6_000, dec!(0.45));
        let mid_transition = m.assessment();
        assert_eq!(mid_transition.regime, Regime::Unknown);
        assert!(!mid_transition.allows_entry);
    }
}
