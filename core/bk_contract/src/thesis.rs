//! Canonical Entry Thesis Snapshot & Current Market Microstructure State
//! for the Shadow-Driven Adaptive Risk Engine (SDARE — Phase 3/4).
//!
//! Every opened position can persist an immutable [`EntryThesisSnapshot`]
//! capturing the exact orderbook, spot-lead, liquidity, and regime hypotheses
//! that justified entry. Exit evaluation compares `EntryThesisSnapshot` against
//! [`MarketMicrostructureState`] to detect Thesis Death without fabricating
//! signals when critical inputs are missing.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Immutable snapshot of the trading thesis captured when a position opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryThesisSnapshot {
    /// Orderbook imbalance `(bid_depth - ask_depth) / (bid_depth + ask_depth)` in `[-1, 1]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_obi: Option<Decimal>,
    /// Best-ask minus best-bid spread at entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_spread: Option<Decimal>,
    /// Aggregate visible bid depth (shares) at entry.
    pub entry_bid_depth: Decimal,
    /// Aggregate visible ask depth (shares) at entry.
    pub entry_ask_depth: Decimal,
    /// Reference spot price (e.g. BTC/ETH/SOL/XRP) at entry, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_spot_price: Option<Decimal>,
    /// Spot leading return/momentum in bps at entry (positive = supports direction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_spot_lead_bps: Option<Decimal>,
    /// Classified market regime at entry (e.g. `calm`, `trending`, `trend_shock`, `choppy`).
    pub entry_regime: String,
    /// Predicted conditional edge / expected value at entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_expected_edge: Option<Decimal>,
    /// Entry execution or reference price.
    pub entry_price: Decimal,
    /// Timestamp (ms) when this thesis snapshot was captured.
    pub captured_at_ms: i64,
    /// True only when both L2 book and required reference signals were fresh at capture.
    pub data_complete: bool,
}

impl EntryThesisSnapshot {
    /// Construct an `EntryThesisSnapshot` deterministically from L2 bids/asks
    /// (`(price, size)` pairs) and optional spot/regime/edge metadata.
    #[allow(clippy::too_many_arguments)]
    pub fn from_l2_levels(
        bids: &[(Decimal, Decimal)],
        asks: &[(Decimal, Decimal)],
        entry_price: Decimal,
        entry_spot_price: Option<Decimal>,
        entry_spot_lead_bps: Option<Decimal>,
        entry_regime: impl Into<String>,
        entry_expected_edge: Option<Decimal>,
        captured_at_ms: i64,
        book_fresh: bool,
    ) -> Self {
        let entry_bid_depth: Decimal = bids
            .iter()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .map(|(_, s)| *s)
            .sum();
        let entry_ask_depth: Decimal = asks
            .iter()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .map(|(_, s)| *s)
            .sum();
        let total_depth = entry_bid_depth + entry_ask_depth;
        let entry_obi = if total_depth > Decimal::ZERO {
            Some(((entry_bid_depth - entry_ask_depth) / total_depth).round_dp(6))
        } else {
            None
        };
        let best_bid = bids
            .iter()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .map(|(p, _)| *p)
            .max();
        let best_ask = asks
            .iter()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .map(|(p, _)| *p)
            .min();
        let entry_spread = match (best_bid, best_ask) {
            (Some(b), Some(a)) if a >= b => Some((a - b).round_dp(6)),
            _ => None,
        };
        let data_complete = book_fresh && entry_obi.is_some() && entry_spread.is_some();

        Self {
            entry_obi,
            entry_spread,
            entry_bid_depth,
            entry_ask_depth,
            entry_spot_price,
            entry_spot_lead_bps,
            entry_regime: entry_regime.into(),
            entry_expected_edge,
            entry_price,
            captured_at_ms,
            data_complete,
        }
    }
}

/// Live market microstructure snapshot evaluated against [`EntryThesisSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketMicrostructureState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_obi: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_spread: Option<Decimal>,
    pub current_bid_depth: Decimal,
    pub current_ask_depth: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_spot_price: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_spot_lead_bps: Option<Decimal>,
    pub current_regime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_conditional_expectancy: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_price: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_price_impact_bps: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_price_impact_bps: Option<Decimal>,
    pub observed_at_ms: i64,
    pub book_ts_ms: i64,
    /// True only when critical inputs (book, quote freshness, and state) are valid.
    pub data_complete: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).expect("valid decimal")
    }

    #[test]
    fn entry_thesis_snapshot_computes_obi_spread_and_roundtrips() {
        let snap = EntryThesisSnapshot::from_l2_levels(
            &[(d("0.52"), d("80")), (d("0.51"), d("20"))],
            &[(d("0.54"), d("25")), (d("0.55"), d("25"))],
            d("0.54"),
            Some(d("95000")),
            Some(d("12.5")),
            "trending",
            Some(d("0.04")),
            10_000,
            true,
        );
        assert!(snap.data_complete);
        assert_eq!(snap.entry_bid_depth, d("100"));
        assert_eq!(snap.entry_ask_depth, d("50"));
        // (100 - 50) / 150 = 0.333333
        assert_eq!(snap.entry_obi, Some(d("0.333333")));
        assert_eq!(snap.entry_spread, Some(d("0.02")));

        let encoded = serde_json::to_string(&snap).expect("serialize thesis");
        let decoded: EntryThesisSnapshot =
            serde_json::from_str(&encoded).expect("deserialize thesis");
        assert_eq!(decoded, snap);
    }

    #[test]
    fn entry_thesis_snapshot_marks_incomplete_when_book_empty_or_stale() {
        let stale = EntryThesisSnapshot::from_l2_levels(
            &[(d("0.50"), d("50"))],
            &[(d("0.52"), d("50"))],
            d("0.52"),
            None,
            None,
            "unknown",
            None,
            10_000,
            false,
        );
        assert!(!stale.data_complete);

        let empty = EntryThesisSnapshot::from_l2_levels(
            &[],
            &[],
            d("0.52"),
            None,
            None,
            "unknown",
            None,
            10_000,
            true,
        );
        assert!(!empty.data_complete);
        assert_eq!(empty.entry_obi, None);
        assert_eq!(empty.entry_spread, None);
    }
}
