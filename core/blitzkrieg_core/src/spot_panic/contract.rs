//! Unified causal Regime feature & state contract shared across live Smart
//! Routing, `pattern.rs`, and offline replay/diagnostics.
//!
//! Every field inside [`RegimeFeatureSnapshot`] is computed strictly from
//! observations already arrived at `as_of_ms` (zero look-ahead, zero future
//! event dependency).

use super::pattern::{HIGH_VOL_ROUTING_GATE_BPS, MarketPattern, MarketPatternMetrics};
use super::{
    MICRO_VOL_ELEVATED_BPS, MICRO_VOL_PANIC_BPS, MicroVolTier, SpotPanicGuard, SpotPanicLevel,
};
use serde::{Deserialize, Serialize};

/// Canonical causal feature and classification snapshot at a single decision
/// timestamp (`as_of_ms`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegimeFeatureSnapshot {
    /// Decision timestamp (ms) that bounds all underlying causal windows.
    pub as_of_ms: i64,
    /// Macro L1 regime state (`normal`, `elevated`, `panic`, `unsure`).
    pub macro_level: String,
    /// Legacy wire name (`normal_confidence`, `low_liquidity`, `extreme_panic`, `unsure`).
    pub macro_wire_name: String,
    /// Confidence index in `[0, 100]` at `as_of_ms`.
    pub confidence_pct: u8,
    /// Micro-volatility tier derived from 180s cross-asset range (`calm`, `elevated`, `panic`).
    pub micro_vol_tier: String,
    /// Microstructure L2 pattern (`balanced`, `trending`, `chop_whipsaw`, `vol_squeeze`,
    /// `divergence`, `thin_book_stress`).
    pub market_pattern: String,
    /// True when `vol_180s_bps >= HIGH_VOL_ROUTING_GATE_BPS` (`30.0 bps`).
    pub high_vol_gated: bool,
    /// True when anchor spot feed is missing or stale past `DEFAULT_SPOT_STALE_UNSURE_MS`.
    pub spot_stale_or_missing: bool,
    /// True when routing must fail closed with an empty pool (`Panic` or `Unsure`).
    pub fail_closed: bool,
    /// Causal microstructure metrics underlying the classification.
    pub metrics: MarketPatternMetrics,
}

impl SpotPanicGuard {
    /// Capture the unified causal [`RegimeFeatureSnapshot`] at `now_ms`.
    /// Uses only observations with timestamp `<= now_ms` already present in the
    /// in-memory rings (zero allocations beyond the owned wire strings).
    pub fn feature_snapshot(&self, now_ms: i64) -> RegimeFeatureSnapshot {
        let (eff_level, assessment) = self.assess_regime(now_ms);
        let micro_tier: MicroVolTier = self.effective_micro_vol_tier(now_ms);
        let pattern: MarketPattern = self.market_pattern();
        let pattern_snap = self.market_pattern_snapshot(now_ms);
        let high_vol_gated = pattern_snap.metrics.vol_180s_bps >= HIGH_VOL_ROUTING_GATE_BPS;
        let spot_stale_or_missing =
            eff_level == SpotPanicLevel::Unsure && assessment.confidence_pct == 0;
        let fail_closed = matches!(eff_level, SpotPanicLevel::Panic | SpotPanicLevel::Unsure);

        RegimeFeatureSnapshot {
            as_of_ms: now_ms,
            macro_level: eff_level.as_str().to_string(),
            macro_wire_name: assessment.wire_name,
            confidence_pct: assessment.confidence_pct,
            micro_vol_tier: micro_tier.as_str().to_string(),
            market_pattern: pattern.as_str().to_string(),
            high_vol_gated,
            spot_stale_or_missing,
            fail_closed,
            metrics: pattern_snap.metrics,
        }
    }
}

/// Compile-time invariant tying `MICRO_VOL_ELEVATED_BPS` (`18.0`),
/// `MICRO_VOL_PANIC_BPS` (`28.0`), and `HIGH_VOL_ROUTING_GATE_BPS` (`30.0`)
/// into one monotonic scale.
pub const fn micro_vol_thresholds_monotonic() -> bool {
    MICRO_VOL_ELEVATED_BPS < MICRO_VOL_PANIC_BPS
        && MICRO_VOL_PANIC_BPS <= HIGH_VOL_ROUTING_GATE_BPS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spot_panic::SpotPanicConfig;
    use rust_decimal_macros::dec;

    #[test]
    fn micro_vol_and_routing_gate_thresholds_are_monotonic() {
        assert!(micro_vol_thresholds_monotonic());
        assert_eq!(MICRO_VOL_ELEVATED_BPS, 18.0);
        assert_eq!(MICRO_VOL_PANIC_BPS, 28.0);
        assert_eq!(HIGH_VOL_ROUTING_GATE_BPS, 30.0);
    }

    #[test]
    fn feature_snapshot_fails_closed_when_anchor_missing_or_stale() {
        let g = SpotPanicGuard::new(SpotPanicConfig::default());
        let snap = g.feature_snapshot(1_700_000_000_000);
        assert_eq!(snap.macro_level, "unsure");
        assert_eq!(snap.macro_wire_name, "unsure");
        assert!(snap.fail_closed);
        assert!(snap.spot_stale_or_missing);
        assert_eq!(snap.confidence_pct, 0);
    }

    #[test]
    fn feature_snapshot_reports_normal_and_high_vol_gate_causally() {
        let mut g = SpotPanicGuard::new(SpotPanicConfig::default());
        let t0 = 1_700_000_000_000i64;
        g.on_spot("BTC", dec!(100_000), t0);
        g.on_spot("BTC", dec!(100_050), t0 + 10_000); // 5 bps
        let calm = g.feature_snapshot(t0 + 10_000);
        assert_eq!(calm.macro_level, "normal");
        assert_eq!(calm.micro_vol_tier, "calm");
        assert!(!calm.high_vol_gated);
        assert!(!calm.fail_closed);

        // Push 180s range to 35 bps (>= 30 bps high-vol gate).
        g.on_spot("BTC", dec!(100_350), t0 + 20_000);
        let hv = g.feature_snapshot(t0 + 20_000);
        assert_eq!(hv.micro_vol_tier, "panic");
        assert!(hv.high_vol_gated);
    }
}
