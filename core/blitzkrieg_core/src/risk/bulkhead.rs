//! Multi-Modal Capital & Risk Bulkhead Isolation (30% Directional / 30% MarketMaking / 40% Arbitrage).
//!
//! Enforces physical capital and drawdown containment across strategy categories
//! inside a single account:
//! - **Directional** (default 30%): directional/conviction strategies
//! - **MarketMaking** (default 30%): passive two-sided market makers (`passive_market_maker`, `slow_mm*`)
//! - **Arbitrage** (default 40%): delta-neutral pair/merge/cross-venue arbitrage & hedge strategies
//!
//! If MarketMaking suffers toxic-flow adverse selection and hits its isolated
//! drawdown cap, ONLY the MarketMaking bulkhead halts — Arbitrage's 40%
//! principal and Directional's 30% principal remain strictly sealed and active.

use crate::model::{CoreError, CoreErrorCode, CoreResult};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

pub const DEFAULT_DIRECTIONAL_PCT: Decimal = dec!(0.30);
pub const DEFAULT_MARKET_MAKING_PCT: Decimal = dec!(0.30);
pub const DEFAULT_ARBITRAGE_PCT: Decimal = dec!(0.40);
pub const DEFAULT_CATEGORY_MAX_DRAWDOWN_PCT: Decimal = dec!(0.15);

/// Capital bulkhead partition for concurrent multi-modal scheduling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyCategory {
    Directional,
    MarketMaking,
    Arbitrage,
}

impl StrategyCategory {
    pub const ALL: [StrategyCategory; 3] = [
        StrategyCategory::Directional,
        StrategyCategory::MarketMaking,
        StrategyCategory::Arbitrage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Directional => "directional",
            Self::MarketMaking => "market_making",
            Self::Arbitrage => "arbitrage",
        }
    }

    /// Deterministically classify any strategy name into its capital bulkhead.
    pub fn classify(strategy: &str) -> Self {
        let s = strategy.trim().to_ascii_lowercase();
        if s.starts_with("pair_")
            || s.starts_with("hedge_")
            || s.contains("_arb")
            || matches!(
                s.as_str(),
                "flash_arb"
                    | "spread_arb"
                    | "cross_venue_arb"
                    | "pair_discount_arb"
                    | "single_leg_pair"
                    | "postonly_pair"
                    | "maker_pair"
            )
        {
            Self::Arbitrage
        } else if s.contains("market_maker")
            || s.starts_with("slow_mm")
            || s.contains("_mm_")
            || s.ends_with("_mm")
        {
            Self::MarketMaking
        } else {
            Self::Directional
        }
    }
}

/// Physical allocation & isolated drawdown ceiling per strategy category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkheadConfig {
    /// Default `false` (factory-silent for legacy single-mode tests); call
    /// [`Self::multi_modal_default`] to enforce 30% / 30% / 40% isolation.
    pub enabled: bool,
    pub directional_pct: Decimal,
    pub market_making_pct: Decimal,
    pub arbitrage_pct: Decimal,
    /// Maximum realized loss allowed as a fraction of THAT category's own
    /// isolated capital pot (e.g. `0.15` = 15% of the category's pot) before
    /// that single bulkhead halts independently of sibling categories.
    pub category_max_drawdown_pct: Decimal,
}

impl Default for BulkheadConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            directional_pct: DEFAULT_DIRECTIONAL_PCT,
            market_making_pct: DEFAULT_MARKET_MAKING_PCT,
            arbitrage_pct: DEFAULT_ARBITRAGE_PCT,
            category_max_drawdown_pct: DEFAULT_CATEGORY_MAX_DRAWDOWN_PCT,
        }
    }
}

impl BulkheadConfig {
    /// Canonical Renaissance multi-modal partition:
    /// Directional 30%, MarketMaking 30%, Arbitrage 40%, 15% per-category drawdown seal.
    pub fn multi_modal_default() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    pub fn pct_for(&self, cat: StrategyCategory) -> Decimal {
        match cat {
            StrategyCategory::Directional => self.directional_pct,
            StrategyCategory::MarketMaking => self.market_making_pct,
            StrategyCategory::Arbitrage => self.arbitrage_pct,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for (label, pct) in [
            ("directional_pct", self.directional_pct),
            ("market_making_pct", self.market_making_pct),
            ("arbitrage_pct", self.arbitrage_pct),
        ] {
            if pct < Decimal::ZERO || pct > Decimal::ONE {
                return Err(format!("{label} ({pct}) must be in [0, 1]"));
            }
        }
        let sum = self.directional_pct + self.market_making_pct + self.arbitrage_pct;
        if sum > Decimal::ONE {
            return Err(format!(
                "bulkhead allocation sum ({sum}) exceeds 1.00 — categories cannot overlap principal"
            ));
        }
        if self.category_max_drawdown_pct <= Decimal::ZERO
            || self.category_max_drawdown_pct > Decimal::ONE
        {
            return Err(format!(
                "category_max_drawdown_pct ({}) must be in (0, 1]",
                self.category_max_drawdown_pct
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkheadBucketStatus {
    pub category: StrategyCategory,
    pub allocation_pct: Decimal,
    pub cap_usd: Decimal,
    pub open_notional_usd: Decimal,
    pub realized_pnl_usd: Decimal,
    pub max_loss_usd: Decimal,
    pub halted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkheadSummary {
    pub account_id: String,
    pub enabled: bool,
    pub total_equity_usd: Decimal,
    pub buckets: Vec<BulkheadBucketStatus>,
}

/// Check whether a candidate opening BUY for `strategy` stays strictly inside
/// its category's isolated capital pot and drawdown budget.
pub fn check_bulkhead_admission(
    cfg: &BulkheadConfig,
    account_id: &str,
    strategy: &str,
    order_notional: Decimal,
    category_open_notional: Decimal,
    category_realized_pnl: Decimal,
    total_account_equity: Decimal,
) -> CoreResult<()> {
    if !cfg.enabled || order_notional <= Decimal::ZERO {
        return Ok(());
    }
    let cat = StrategyCategory::classify(strategy);
    let pct = cfg.pct_for(cat);
    let pot_cap = (total_account_equity.max(Decimal::ZERO) * pct).max(Decimal::ZERO);
    let max_loss = pot_cap * cfg.category_max_drawdown_pct;

    if max_loss > Decimal::ZERO && category_realized_pnl <= -max_loss {
        return Err(CoreError::new(
            CoreErrorCode::RiskRejected,
            format!(
                "bulkhead_category_drawdown_halt: account `{account_id}` category `{}` realized PnL {} breached isolated drawdown cap -{max_loss:.2} (strategy `{strategy}`; sibling categories unaffected)",
                cat.as_str(),
                category_realized_pnl
            ),
        ));
    }

    let projected = category_open_notional + order_notional;
    if projected > pot_cap {
        return Err(CoreError::new(
            CoreErrorCode::RiskRejected,
            format!(
                "bulkhead_category_cap_exceeded: account `{account_id}` category `{}` projected exposure {projected:.2} > isolated pot {pot_cap:.2} ({}% of equity {total_account_equity:.2}; strategy `{strategy}`)",
                cat.as_str(),
                (pct * dec!(100)).round_dp(0)
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_routes_strategies_into_three_orthogonal_bulkheads() {
        assert_eq!(
            StrategyCategory::classify("calm_agree_5m_maker"),
            StrategyCategory::Directional
        );
        assert_eq!(
            StrategyCategory::classify("fv_dislocation_5m_maker"),
            StrategyCategory::Directional
        );
        assert_eq!(
            StrategyCategory::classify("passive_market_maker"),
            StrategyCategory::MarketMaking
        );
        assert_eq!(
            StrategyCategory::classify("slow_mm_btc"),
            StrategyCategory::MarketMaking
        );
        assert_eq!(
            StrategyCategory::classify("pair_passive_5m_maker"),
            StrategyCategory::Arbitrage
        );
        assert_eq!(
            StrategyCategory::classify("cross_venue_arb"),
            StrategyCategory::Arbitrage
        );
    }

    #[test]
    fn bulkhead_isolates_toxic_mm_loss_without_contaminating_arb_or_directional() {
        let cfg = BulkheadConfig::multi_modal_default();
        assert!(cfg.validate().is_ok());
        let equity = dec!(1000); // Dir=$300, MM=$300 (max loss -$45), Arb=$400

        // MarketMaking breaches its own -$45 drawdown cap -> HALTED.
        let mm_err = check_bulkhead_admission(
            &cfg,
            "default",
            "passive_market_maker",
            dec!(10),
            dec!(0),
            dec!(-46),
            equity,
        )
        .unwrap_err();
        assert!(mm_err.message.contains("bulkhead_category_drawdown_halt"));

        // Arbitrage's 40% ($400) principal stays 100% open & uncontaminated.
        assert!(
            check_bulkhead_admission(
                &cfg,
                "default",
                "pair_passive_5m_maker",
                dec!(350),
                dec!(0),
                dec!(0),
                equity,
            )
            .is_ok()
        );
        // Arbitrage cannot spill past its own 40% ($400) pot.
        let arb_cap_err = check_bulkhead_admission(
            &cfg,
            "default",
            "pair_passive_5m_maker",
            dec!(60),
            dec!(350),
            dec!(0),
            equity,
        )
        .unwrap_err();
        assert!(
            arb_cap_err
                .message
                .contains("bulkhead_category_cap_exceeded")
        );

        // Directional's 30% ($300) principal stays 100% open & uncontaminated.
        assert!(
            check_bulkhead_admission(
                &cfg,
                "default",
                "calm_agree_5m_maker",
                dec!(250),
                dec!(0),
                dec!(0),
                equity,
            )
            .is_ok()
        );
    }
}
