//! Unified Soul Baseline (`soul_baseline`), cold-start conservative sizing cap,
//! adaptive-learning hard-redline guard, and deterministic node risk fingerprint.
//!
//! Every deployment (local, VPS, or fresh database) inherits the same canonical
//! baseline version and hard redlines. Fresh nodes stay bounded by a
//! conservative cold-start per-order notional cap until enough real closed
//! trades have been observed. Runtime self-learning / adaptive controllers may
//! adjust strategy weights or tighten exposure limits, but can never relax any
//! hard redline (single-order ceiling, combined hedge-exit cost ceiling,
//! cold-start cap, or hedge-insurance capital bulkhead).

use crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST;
use crate::model::{CoreError, CoreErrorCode, CoreResult};
use crate::risk::bulkhead::DEFAULT_HEDGE_RESERVE_PCT;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Canonical baseline identifier inherited by all nodes on this build.
pub const SOUL_BASELINE_VERSION: &str = "soul-v1-2026-12-20";

/// Minimum observed closed trades before a fresh node exits cold-start sizing.
pub const DEFAULT_COLD_START_MIN_CLOSED_TRADES: u64 = 30;

/// Conservative per-order notional cap (USD) enforced during cold start.
pub const DEFAULT_COLD_START_MAX_ORDER_USD: Decimal = dec!(5.00);

/// Hard ceiling for any single order notional (USD) under adaptive updates.
pub const DEFAULT_MAX_SINGLE_ORDER_USD_CEILING: Decimal = dec!(100.00);

/// Hard ceiling for synthetic hedge-exit combined cost (`entry + opp + fee`).
/// Matches the operator-approved bounded hedge-merge stop-loss/take-profit cap.
pub const DEFAULT_MAX_COMBINED_HEDGE_COST_CEILING: Decimal = DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST;

/// Minimum ring-fenced hedge-insurance reserve share of account capital.
pub const DEFAULT_MIN_HEDGE_RESERVE_PCT: Decimal = DEFAULT_HEDGE_RESERVE_PCT;

/// Canonical baseline parameters and hard risk redlines shared across all nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulBaseline {
    pub version: String,
    pub cold_start_min_closed_trades: u64,
    pub cold_start_max_order_usd: Decimal,
    pub max_single_order_usd_ceiling: Decimal,
    pub max_combined_hedge_cost_ceiling: Decimal,
    pub min_hedge_reserve_pct: Decimal,
}

impl Default for SoulBaseline {
    fn default() -> Self {
        Self::canonical()
    }
}

/// Candidate parameter mutation proposed by runtime self-learning or adaptive
/// schedulers. Every populated field is checked against hard redlines before
/// taking effect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveUpdateProposal {
    pub single_order_cap_usd: Option<Decimal>,
    pub combined_hedge_cost_cap: Option<Decimal>,
    pub cold_start_max_order_usd: Option<Decimal>,
    pub hedge_reserve_pct: Option<Decimal>,
    pub strategy_weight: Option<Decimal>,
}

/// Serializable status and deterministic risk fingerprint reported by a node
/// over IPC so WebUI, TUI, and fleet monitors verify identical baseline state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulStatusSnapshot {
    pub soul_version: String,
    pub risk_fingerprint: String,
    pub cold_start_active: bool,
    pub closed_trades_observed: u64,
    pub cold_start_min_closed_trades: u64,
    pub cold_start_max_order_usd: Decimal,
    pub effective_single_order_cap_usd: Decimal,
    pub max_single_order_usd_ceiling: Decimal,
    pub max_combined_hedge_cost_ceiling: Decimal,
    pub active_combined_hedge_cost_cap: Decimal,
    pub min_hedge_reserve_pct: Decimal,
    pub active_hedge_reserve_pct: Decimal,
}

impl SoulBaseline {
    /// Return the single mature baseline inherited by every node by default.
    pub fn canonical() -> Self {
        Self {
            version: SOUL_BASELINE_VERSION.to_string(),
            cold_start_min_closed_trades: DEFAULT_COLD_START_MIN_CLOSED_TRADES,
            cold_start_max_order_usd: DEFAULT_COLD_START_MAX_ORDER_USD,
            max_single_order_usd_ceiling: DEFAULT_MAX_SINGLE_ORDER_USD_CEILING,
            max_combined_hedge_cost_ceiling: DEFAULT_MAX_COMBINED_HEDGE_COST_CEILING,
            min_hedge_reserve_pct: DEFAULT_MIN_HEDGE_RESERVE_PCT,
        }
    }

    /// True while the node has fewer observed closed trades than the warm-up threshold.
    pub fn cold_start_active(&self, closed_trades: u64) -> bool {
        closed_trades < self.cold_start_min_closed_trades
    }

    /// Returns the conservative per-order cap while in cold start, or `None` once warmed up.
    pub fn cold_start_order_cap(&self, closed_trades: u64) -> Option<Decimal> {
        self.cold_start_active(closed_trades)
            .then_some(self.cold_start_max_order_usd)
    }

    /// Effective per-order notional cap after applying the hard ceiling and,
    /// during cold start, the conservative cold-start cap. The tightest bound wins.
    pub fn effective_single_order_cap(
        &self,
        configured_cap: Option<Decimal>,
        closed_trades: u64,
    ) -> Decimal {
        let mut cap = match configured_cap {
            Some(c) if c > Decimal::ZERO => c.min(self.max_single_order_usd_ceiling),
            _ => self.max_single_order_usd_ceiling,
        };
        if let Some(cold_cap) = self.cold_start_order_cap(closed_trades) {
            cap = cap.min(cold_cap);
        }
        cap
    }

    /// Fail-closed validation for runtime self-learning / adaptive updates.
    /// Rejects any proposal that attempts to loosen a hard redline.
    pub fn validate_adaptive_update(&self, proposal: &AdaptiveUpdateProposal) -> CoreResult<()> {
        if let Some(cap) = proposal.single_order_cap_usd
            && (cap <= Decimal::ZERO || cap > self.max_single_order_usd_ceiling)
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "adaptive update refused: single_order_cap_usd {cap} violates hard ceiling (0..={})",
                    self.max_single_order_usd_ceiling
                ),
            ));
        }
        if let Some(hedge_cost) = proposal.combined_hedge_cost_cap
            && (hedge_cost <= Decimal::ZERO || hedge_cost > self.max_combined_hedge_cost_ceiling)
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "adaptive update refused: combined_hedge_cost_cap {hedge_cost} exceeds hard ceiling {}",
                    self.max_combined_hedge_cost_ceiling
                ),
            ));
        }
        if let Some(cold_cap) = proposal.cold_start_max_order_usd
            && (cold_cap <= Decimal::ZERO || cold_cap > self.cold_start_max_order_usd)
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "adaptive update refused: cold_start_max_order_usd {cold_cap} exceeds hard cold-start cap {}",
                    self.cold_start_max_order_usd
                ),
            ));
        }
        if let Some(reserve_pct) = proposal.hedge_reserve_pct
            && (reserve_pct < self.min_hedge_reserve_pct || reserve_pct > Decimal::ONE)
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "adaptive update refused: hedge_reserve_pct {reserve_pct} breaches bulkhead floor {}",
                    self.min_hedge_reserve_pct
                ),
            ));
        }
        if let Some(weight) = proposal.strategy_weight
            && (weight < Decimal::ZERO || weight > Decimal::ONE)
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!("adaptive update refused: strategy_weight {weight} outside [0, 1]"),
            ));
        }
        Ok(())
    }

    /// Clamp an adaptive strategy weight strictly into `[0.0, 1.0]`.
    pub fn clamp_adaptive_weight(weight: Decimal) -> Decimal {
        weight.clamp(Decimal::ZERO, Decimal::ONE)
    }

    /// Build a deterministic snapshot and 16-hex risk-parameter fingerprint for
    /// IPC/UI/TUI reporting and cross-node consistency checks.
    pub fn status_snapshot(
        &self,
        configured_single_order_cap: Option<Decimal>,
        active_combined_hedge_cost_cap: Decimal,
        active_hedge_reserve_pct: Decimal,
        closed_trades_observed: u64,
    ) -> SoulStatusSnapshot {
        let cold_start_active = self.cold_start_active(closed_trades_observed);
        let effective_single_order_cap_usd =
            self.effective_single_order_cap(configured_single_order_cap, closed_trades_observed);
        let payload = format!(
            "v={}|cs={}|cs_min={}|cs_cap={}|eff_cap={}|max_cap={}|hedge_cap={}|hedge_ceil={}|res={}|res_floor={}",
            self.version,
            u8::from(cold_start_active),
            self.cold_start_min_closed_trades,
            self.cold_start_max_order_usd.normalize(),
            effective_single_order_cap_usd.normalize(),
            self.max_single_order_usd_ceiling.normalize(),
            active_combined_hedge_cost_cap.normalize(),
            self.max_combined_hedge_cost_ceiling.normalize(),
            active_hedge_reserve_pct.normalize(),
            self.min_hedge_reserve_pct.normalize(),
        );
        let risk_fingerprint = format!("{:016x}", fnv1a64(payload.as_bytes()));
        SoulStatusSnapshot {
            soul_version: self.version.clone(),
            risk_fingerprint,
            cold_start_active,
            closed_trades_observed,
            cold_start_min_closed_trades: self.cold_start_min_closed_trades,
            cold_start_max_order_usd: self.cold_start_max_order_usd,
            effective_single_order_cap_usd,
            max_single_order_usd_ceiling: self.max_single_order_usd_ceiling,
            max_combined_hedge_cost_ceiling: self.max_combined_hedge_cost_ceiling,
            active_combined_hedge_cost_cap,
            min_hedge_reserve_pct: self.min_hedge_reserve_pct,
            active_hedge_reserve_pct,
        }
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_baseline_enforces_conservative_cold_start_cap_until_warmed_up() {
        let soul = SoulBaseline::canonical();
        // Fresh deployment with 0 closed trades must stay capped at $5 even if configured for $50.
        assert!(soul.cold_start_active(0));
        assert_eq!(
            soul.effective_single_order_cap(Some(dec!(50)), 0),
            dec!(5.00)
        );
        // Tighter configured cap ($3) still wins over cold-start cap ($5).
        assert_eq!(soul.effective_single_order_cap(Some(dec!(3)), 5), dec!(3));
        // Once warm-up threshold (30 closed trades) is reached, configured cap takes effect.
        assert!(!soul.cold_start_active(30));
        assert_eq!(
            soul.effective_single_order_cap(Some(dec!(50)), 30),
            dec!(50)
        );
        // Hard ceiling ($100) still caps oversized configs after warm-up.
        assert_eq!(
            soul.effective_single_order_cap(Some(dec!(500)), 100),
            dec!(100.00)
        );
    }

    #[test]
    fn adaptive_self_learning_can_shrink_caps_and_adjust_weights() {
        let soul = SoulBaseline::canonical();
        let valid = AdaptiveUpdateProposal {
            single_order_cap_usd: Some(dec!(25)),
            combined_hedge_cost_cap: Some(dec!(1.20)),
            cold_start_max_order_usd: Some(dec!(2.50)),
            hedge_reserve_pct: Some(dec!(0.20)),
            strategy_weight: Some(dec!(0.65)),
        };
        soul.validate_adaptive_update(&valid).unwrap();
        assert_eq!(SoulBaseline::clamp_adaptive_weight(dec!(1.4)), Decimal::ONE);
        assert_eq!(
            SoulBaseline::clamp_adaptive_weight(dec!(-0.2)),
            Decimal::ZERO
        );
    }

    #[test]
    fn adaptive_self_learning_cannot_relax_hard_redlines() {
        let soul = SoulBaseline::canonical();

        // 1. Cannot raise single-order cap above hard ceiling.
        let err = soul
            .validate_adaptive_update(&AdaptiveUpdateProposal {
                single_order_cap_usd: Some(dec!(150)),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);

        // 2. Cannot raise combined hedge cost cap above approved ceiling ($1.38).
        let err = soul
            .validate_adaptive_update(&AdaptiveUpdateProposal {
                combined_hedge_cost_cap: Some(dec!(1.45)),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);

        // 3. Cannot loosen cold-start cap above canonical $5.00.
        let err = soul
            .validate_adaptive_update(&AdaptiveUpdateProposal {
                cold_start_max_order_usd: Some(dec!(20)),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);

        // 4. Cannot encroach on hedge reserve bulkhead below 15%.
        let err = soul
            .validate_adaptive_update(&AdaptiveUpdateProposal {
                hedge_reserve_pct: Some(dec!(0.05)),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);

        // 5. Strategy weight must remain within [0, 1].
        let err = soul
            .validate_adaptive_update(&AdaptiveUpdateProposal {
                strategy_weight: Some(dec!(1.25)),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);
    }

    #[test]
    fn risk_fingerprint_is_deterministic_and_sensitive_to_redline_changes() {
        let soul = SoulBaseline::canonical();
        let a = soul.status_snapshot(Some(dec!(25)), dec!(1.38), dec!(0.15), 0);
        let b = soul.status_snapshot(Some(dec!(25.00)), dec!(1.380), dec!(0.150), 0);
        assert_eq!(a.risk_fingerprint, b.risk_fingerprint);
        assert_eq!(a.risk_fingerprint.len(), 16);
        assert!(a.cold_start_active);
        assert_eq!(a.effective_single_order_cap_usd, dec!(5.00));

        // Transitioning out of cold start changes the fingerprint.
        let warmed = soul.status_snapshot(Some(dec!(25)), dec!(1.38), dec!(0.15), 35);
        assert!(!warmed.cold_start_active);
        assert_ne!(a.risk_fingerprint, warmed.risk_fingerprint);

        // Changing hedge cost cap changes the fingerprint.
        let tighter = soul.status_snapshot(Some(dec!(25)), dec!(1.20), dec!(0.15), 0);
        assert_ne!(a.risk_fingerprint, tighter.risk_fingerprint);
    }
}
