//! Order-flow observability: L2 queue-position & fill-probability estimation,
//! cancel/amend audit trail, and Maker/Taker separate accounting summary.
//!
//! Exposed over a single read-only IPC snapshot (`orders.flowSnapshot`) so
//! WebUI and pure Rust TUI render identical order-flow state from the kernel.

use crate::model::{FillPolicy, Side, TrackedOrder};
use crate::sim::Book;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const DEFAULT_AMEND_LOG_CAPACITY: usize = 200;

/// Estimated L2 book level, queue depth ahead, and fill probability (in bps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueEstimate {
    pub level_index: Option<usize>,
    pub queue_ahead_shares: Decimal,
    pub level_depth_shares: Decimal,
    pub estimated_fill_prob_bps: u32,
}

/// Estimate an order's L2 level, queue ahead, and deterministic fill probability (0..=10_000 bps).
pub fn estimate_queue_and_fill(
    book: Option<&Book>,
    side: Side,
    price: Decimal,
    size: Decimal,
) -> QueueEstimate {
    let Some(book) = book else {
        return QueueEstimate {
            level_index: None,
            queue_ahead_shares: Decimal::ZERO,
            level_depth_shares: Decimal::ZERO,
            estimated_fill_prob_bps: 0,
        };
    };

    let mut levels: Vec<(Decimal, Decimal)> = match side {
        Side::Buy => book.bids.clone(),
        Side::Sell => book.asks.clone(),
    };
    levels.retain(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO);
    match side {
        Side::Buy => levels.sort_by_key(|(p, _)| std::cmp::Reverse(*p)),
        Side::Sell => levels.sort_by_key(|(p, _)| *p),
    }

    let opposite_touch = match side {
        Side::Buy => book.best_ask(),
        Side::Sell => book.best_bid(),
    };

    let crosses_touch = match (side, opposite_touch) {
        (Side::Buy, Some(ask)) => price >= ask,
        (Side::Sell, Some(bid)) => price <= bid,
        _ => false,
    };
    if crosses_touch {
        return QueueEstimate {
            level_index: Some(0),
            queue_ahead_shares: Decimal::ZERO,
            level_depth_shares: levels.first().map(|(_, s)| *s).unwrap_or(Decimal::ZERO),
            estimated_fill_prob_bps: 9_500,
        };
    }

    let mut level_index = None;
    let mut queue_ahead = Decimal::ZERO;
    let mut level_depth = Decimal::ZERO;

    for (idx, (lvl_price, lvl_size)) in levels.iter().enumerate() {
        let strictly_better = match side {
            Side::Buy => *lvl_price > price,
            Side::Sell => *lvl_price < price,
        };
        if strictly_better {
            queue_ahead += *lvl_size;
        } else if *lvl_price == price {
            level_index = Some(idx);
            level_depth = *lvl_size;
            queue_ahead += *lvl_size;
            break;
        } else {
            level_index = Some(idx);
            break;
        }
    }

    let best_same = levels.first().map(|(p, _)| *p);
    let ticks_away = match (side, best_same) {
        (Side::Buy, Some(best)) if best > price => ((best - price) * Decimal::from(100))
            .to_f64()
            .unwrap_or(0.0)
            .max(0.0),
        (Side::Sell, Some(best)) if price > best => ((price - best) * Decimal::from(100))
            .to_f64()
            .unwrap_or(0.0)
            .max(0.0),
        _ => 0.0,
    };

    let denom = size.max(Decimal::ONE).to_f64().unwrap_or(1.0);
    let queue_ratio = (queue_ahead.to_f64().unwrap_or(0.0) / denom).max(0.0);
    let base = 7_500.0 / (1.0 + 0.12 * queue_ratio + 0.45 * ticks_away);
    let estimated_fill_prob_bps = (base.round() as i64).clamp(100, 9_500) as u32;

    QueueEstimate {
        level_index,
        queue_ahead_shares: queue_ahead,
        level_depth_shares: level_depth,
        estimated_fill_prob_bps,
    }
}

/// Live resting order enriched with L2 queue position and fill probability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveOrderFlowRow {
    pub order_id: String,
    pub account_id: String,
    pub strategy: String,
    pub token_id: String,
    pub side: String,
    pub fill_policy: String,
    pub price: Decimal,
    pub size: Decimal,
    pub filled_size: Decimal,
    pub status: String,
    pub submitted_at_ms: i64,
    pub queue: QueueEstimate,
}

/// Audit record for every cancel or price-amend (cancel/replace) action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderAmendRecord {
    pub timestamp_ms: i64,
    pub order_id: String,
    pub replaced_by_order_id: Option<String>,
    pub account_id: String,
    pub strategy: String,
    pub token_id: String,
    pub action: String,
    pub old_price: Decimal,
    pub new_price: Option<Decimal>,
    pub reason: String,
}

/// Bounded ring buffer of cancel/amend audit events.
#[derive(Debug, Clone)]
pub struct OrderAmendLog {
    capacity: usize,
    total_recorded: u64,
    entries: VecDeque<OrderAmendRecord>,
}

impl Default for OrderAmendLog {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_AMEND_LOG_CAPACITY)
    }
}

impl OrderAmendLog {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            total_recorded: 0,
            entries: VecDeque::with_capacity(cap),
        }
    }

    pub fn record(&mut self, entry: OrderAmendRecord) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.total_recorded = self.total_recorded.saturating_add(1);
        self.entries.push_back(entry);
    }

    pub fn recent(&self, limit: usize) -> Vec<OrderAmendRecord> {
        let take = limit.clamp(1, self.capacity);
        self.entries.iter().rev().take(take).cloned().collect()
    }

    pub fn total_recorded(&self) -> u64 {
        self.total_recorded
    }
}

/// Separate Maker vs Taker execution & fee accounting summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MakerTakerSummary {
    pub maker_orders: u64,
    pub taker_orders: u64,
    pub maker_filled_notional_usd: Decimal,
    pub taker_filled_notional_usd: Decimal,
    pub maker_fee_usd: Decimal,
    pub taker_fee_usd: Decimal,
}

/// Aggregate `orders.flowSnapshot` payload shared across WebUI and TUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderFlowSnapshot {
    pub live_orders: Vec<LiveOrderFlowRow>,
    pub maker_taker: MakerTakerSummary,
    pub total_amends_recorded: u64,
    pub recent_amends: Vec<OrderAmendRecord>,
}

/// Build Maker/Taker separate summary from tracked orders using the canonical taker fee curve.
pub fn summarize_maker_taker<'a>(
    orders: impl IntoIterator<Item = &'a TrackedOrder>,
) -> MakerTakerSummary {
    let mut out = MakerTakerSummary::default();
    for o in orders {
        let filled_notional = o.filled_size * o.price;
        match o.mode {
            FillPolicy::Maker | FillPolicy::MakerThenTaker => {
                out.maker_orders = out.maker_orders.saturating_add(1);
                out.maker_filled_notional_usd += filled_notional;
            }
            FillPolicy::Taker => {
                out.taker_orders = out.taker_orders.saturating_add(1);
                out.taker_filled_notional_usd += filled_notional;
                if filled_notional > Decimal::ZERO {
                    let fee_pct = crate::exit_policy::taker_fee_pct(o.price);
                    out.taker_fee_usd += filled_notional * fee_pct / Decimal::ONE_HUNDRED;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sample_book() -> Book {
        Book {
            bids: vec![(dec!(0.49), dec!(50)), (dec!(0.50), dec!(20))],
            asks: vec![(dec!(0.53), dec!(40)), (dec!(0.52), dec!(15))],
            ..Default::default()
        }
    }

    #[test]
    fn queue_estimate_reflects_level_depth_and_crossing_probability() {
        let book = sample_book();

        let cross = estimate_queue_and_fill(Some(&book), Side::Buy, dec!(0.52), dec!(10));
        assert_eq!(cross.level_index, Some(0));
        assert_eq!(cross.queue_ahead_shares, Decimal::ZERO);
        assert_eq!(cross.estimated_fill_prob_bps, 9_500);

        let top = estimate_queue_and_fill(Some(&book), Side::Buy, dec!(0.50), dec!(10));
        assert_eq!(top.level_index, Some(0));
        assert_eq!(top.queue_ahead_shares, dec!(20));
        assert_eq!(top.level_depth_shares, dec!(20));

        let second = estimate_queue_and_fill(Some(&book), Side::Buy, dec!(0.49), dec!(10));
        assert_eq!(second.level_index, Some(1));
        assert_eq!(second.queue_ahead_shares, dec!(70));
        assert!(second.estimated_fill_prob_bps < top.estimated_fill_prob_bps);
    }

    #[test]
    fn amend_log_preserves_newest_first_audit_trail() {
        let mut log = OrderAmendLog::with_capacity(2);
        for i in 1..=3 {
            log.record(OrderAmendRecord {
                timestamp_ms: i * 1_000,
                order_id: format!("ord_{i}"),
                replaced_by_order_id: None,
                account_id: "default".into(),
                strategy: "obi_pressure_5m_maker".into(),
                token_id: "tok".into(),
                action: "cancel".into(),
                old_price: dec!(0.50),
                new_price: None,
                reason: "operator_cancel".into(),
            });
        }
        assert_eq!(log.total_recorded(), 3);
        let recent = log.recent(10);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].order_id, "ord_3");
        assert_eq!(recent[1].order_id, "ord_2");
    }
}
