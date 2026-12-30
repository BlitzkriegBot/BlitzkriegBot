//! Market data — local L2 orderbook reconstruction.
//!
//! Rust port of the book-building responsibilities in
//! `src/strategies/crypto-hft/orderbook.ts` (buildOrderbookSnapshot; both the TS
//! file and its `local-orderbook.ts`, which was never wired, are gone with the
//! Node source layer, `62b16c88`) plus a delta-capable local book.
//!
//! The Polymarket market channel delivers either a full `book` snapshot or a
//! `price_change` / `best_bid_ask` top-of-book update; this book accepts both and
//! always exposes a consistent `OrderbookSnapshot` for the strategy and exits.

use crate::model::OrderbookSnapshot;
use rust_decimal::Decimal;

#[derive(Debug, Clone, Default)]
pub struct LocalBook {
    /// Sorted ascending by price: `bids.last()` is `best_bid`, `asks.first()` is `best_ask`.
    bids: Vec<(Decimal, Decimal)>,
    asks: Vec<(Decimal, Decimal)>,
    /// Cached exact sum of sizes on each side, maintained on every mutation so
    /// `book_summary()` and `project_book_update()` stay O(1) without scanning all levels.
    bid_depth: Decimal,
    ask_depth: Decimal,
    timestamp: i64,
    /// Monotonic revision bumped on every mutation so `Engine` can reuse
    /// projected `Arc<BookUpdate>` views across strategies in O(1).
    revision: u64,
}

impl LocalBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the book with a full snapshot from the market channel.
    ///
    /// Reuses existing Vec buffers in-place with an O(N) fast path for already-sorted
    /// snapshots, avoiding BTree node churn on every full book tick.
    pub fn apply_snapshot(
        &mut self,
        bids: &[(Decimal, Decimal)],
        asks: &[(Decimal, Decimal)],
        now_ms: i64,
    ) {
        self.bid_depth = replace_levels(&mut self.bids, bids);
        self.ask_depth = replace_levels(&mut self.asks, asks);
        self.timestamp = now_ms;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Merge incremental level updates (size 0 removes the level).
    pub fn apply_delta(
        &mut self,
        bids: &[(Decimal, Decimal)],
        asks: &[(Decimal, Decimal)],
        now_ms: i64,
    ) {
        apply_levels(&mut self.bids, &mut self.bid_depth, bids);
        apply_levels(&mut self.asks, &mut self.ask_depth, asks);
        self.timestamp = now_ms;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Update only the top of book (used by price_change / best_bid_ask which do
    /// not carry full depth). Sizes are unknown, so we set a nominal size.
    ///
    /// Locked-top semantics (root cause of OPT-v2 §5.1):
    /// a locked book (`best_bid == best_ask`) is a legal venue state — two
    /// market makers quoting the same price on both sides — and the shared
    /// price must SURVIVE on both sides, so the mid is that price and the
    /// snapshot stays two-sided. The bounds are therefore INCLUSIVE (`>=` / `<=`):
    /// a level only leaves the book when it is strictly worse than the new
    /// opposite best.
    ///
    /// Crossed input (`best_bid > best_ask`) never yields a crossed book:
    /// residual pre-existing levels that cross after both bounds are clamped
    /// by pulling the bid side down to the best ask.
    pub fn update_top(
        &mut self,
        best_bid: Option<Decimal>,
        best_ask: Option<Decimal>,
        now_ms: i64,
    ) {
        let nominal = Decimal::new(1, 0);
        if let Some(b) = best_bid
            && b > Decimal::ZERO
        {
            // Drop only levels strictly WORSE than the new bid so best_bid
            // really is the best; a locked ask AT b stays (inclusive bound).
            retain_levels(&mut self.asks, &mut self.ask_depth, |p| p >= b);
            upsert_level(&mut self.bids, &mut self.bid_depth, b, nominal);
            // Remove any bids above the new best (shouldn't happen, but be safe).
            retain_levels(&mut self.bids, &mut self.bid_depth, |p| p <= b);
        }
        if let Some(a) = best_ask
            && a > Decimal::ZERO
        {
            // Inclusive bound: a locked bid AT a stays on the bid side.
            retain_levels(&mut self.bids, &mut self.bid_depth, |p| p <= a);
            upsert_level(&mut self.asks, &mut self.ask_depth, a, nominal);
            retain_levels(&mut self.asks, &mut self.ask_depth, |p| p >= a);
        }
        // Crossed-input clamp (best_bid > best_ask): keep the tighter (higher)
        // ask and retract the bid to it. Both quotes survive; the book becomes
        // locked at the ask instead of presenting an impossible spread.
        let (bb, ba) = (self.best_bid(), self.best_ask());
        if bb > Decimal::ZERO && ba > Decimal::ZERO && bb > ba {
            upsert_level(&mut self.bids, &mut self.bid_depth, ba, nominal);
            retain_levels(&mut self.bids, &mut self.bid_depth, |p| p <= ba);
        }
        self.timestamp = now_ms;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Compute the two-sided mid price in O(1) without allocating a snapshot.
    /// Matches `OrderbookSnapshot::from_sorted_levels` bit-for-bit.
    pub fn mid_price(&self) -> Decimal {
        let Some(&(best_bid, _)) = self.bids.last() else {
            return Decimal::ZERO;
        };
        let Some(&(best_ask, _)) = self.asks.first() else {
            return Decimal::ZERO;
        };
        if best_bid > Decimal::ZERO && best_ask > Decimal::ZERO {
            (best_bid + best_ask) / Decimal::TWO
        } else {
            Decimal::ZERO
        }
    }

    /// Compute a zero-allocation numeric summary for native Rust strategies in O(1).
    pub fn book_summary(&self, fresh: bool) -> crate::strategies::BookSummary {
        use rust_decimal::prelude::ToPrimitive;
        let bid_opt = self.bids.last().map(|(p, _)| *p);
        let ask_opt = self.asks.first().map(|(p, _)| *p);
        let has_bid = bid_opt.is_some();
        let has_ask = ask_opt.is_some();
        let best_bid = bid_opt.unwrap_or(Decimal::ZERO);
        let best_ask = ask_opt.unwrap_or(Decimal::ONE);
        let mid = if has_bid && has_ask && best_bid > Decimal::ZERO && best_ask > Decimal::ZERO {
            (best_bid + best_ask) / Decimal::TWO
        } else {
            Decimal::ZERO
        };
        let ask_depth = self.ask_depth;
        let bid_depth = self.bid_depth;
        crate::strategies::BookSummary {
            best_bid: best_bid.to_f64().unwrap_or(0.0),
            best_ask: best_ask.to_f64().unwrap_or(1.0),
            best_bid_dec: bid_opt,
            best_ask_dec: ask_opt,
            mid: mid.to_f64().unwrap_or(0.0),
            ask_depth: ask_depth.to_f64().unwrap_or(0.0),
            bid_depth: bid_depth.to_f64().unwrap_or(0.0),
            ask_depth_dec: ask_depth,
            has_bid,
            has_ask,
            fresh,
        }
    }

    /// Project directly from the sorted Vecs to the decimal-STRING
    /// [`blitzkrieg_strategy_api::BookUpdate`] wire shape without cloning an
    /// intermediate [`OrderbookSnapshot`]. Formulas match
    /// `OrderbookSnapshot::from_sorted_levels` bit-for-bit.
    pub fn project_book_update(
        &self,
        token_id: &str,
        asset: &str,
    ) -> blitzkrieg_strategy_api::BookUpdate {
        let cap = blitzkrieg_strategy_api::LADDER_LEVELS;
        let best_bid = self.bids.last().map(|(p, _)| *p).unwrap_or(Decimal::ZERO);
        let best_ask = self.asks.first().map(|(p, _)| *p).unwrap_or(Decimal::ONE);
        let bid_depth = self.bid_depth;
        let ask_depth = self.ask_depth;
        let mut bid_ladder = Vec::with_capacity(self.bids.len().min(cap));
        for (p, s) in self.bids.iter().rev().take(cap) {
            bid_ladder.push((p.to_string(), s.to_string()));
        }
        let mut ask_ladder = Vec::with_capacity(self.asks.len().min(cap));
        for (p, s) in self.asks.iter().take(cap) {
            ask_ladder.push((p.to_string(), s.to_string()));
        }
        let total = bid_depth + ask_depth;
        let obi = if total > Decimal::ZERO {
            (bid_depth - ask_depth) / total
        } else {
            Decimal::ZERO
        };
        let both_sides_quote = !self.bids.is_empty()
            && !self.asks.is_empty()
            && best_bid > Decimal::ZERO
            && best_ask > Decimal::ZERO;
        let mid_price = if both_sides_quote {
            (best_bid + best_ask) / Decimal::TWO
        } else {
            Decimal::ZERO
        };
        let spread = if both_sides_quote {
            best_ask - best_bid
        } else {
            Decimal::ZERO
        };
        let spread_pct = if mid_price > Decimal::ZERO {
            (spread / mid_price) * Decimal::ONE_HUNDRED
        } else {
            Decimal::ZERO
        };
        blitzkrieg_strategy_api::BookUpdate {
            symbol: token_id.to_string(),
            asset: asset.to_string(),
            best_bid: if self.bids.is_empty() {
                None
            } else {
                Some(best_bid.to_string())
            },
            best_ask: if self.asks.is_empty() {
                None
            } else {
                Some(best_ask.to_string())
            },
            mid: Some(mid_price.to_string()),
            bid_depth: Some(bid_depth.to_string()),
            ask_depth: Some(ask_depth.to_string()),
            obi: Some(obi.to_string()),
            spread: Some(spread.to_string()),
            spread_pct: Some(spread_pct.to_string()),
            timestamp_ms: self.timestamp,
            bid_levels: self.bids.len(),
            ask_levels: self.asks.len(),
            bid_ladder,
            ask_ladder,
        }
    }

    pub fn best_bid(&self) -> Decimal {
        self.bids.last().map(|(p, _)| *p).unwrap_or(Decimal::ZERO)
    }
    pub fn best_ask(&self) -> Decimal {
        self.asks.first().map(|(p, _)| *p).unwrap_or(Decimal::ZERO)
    }

    /// Build the immutable snapshot the strategy/exit layers consume.
    ///
    /// Both sides are kept sorted by price, so the snapshot skips
    /// `from_levels`' defensive sort (`from_sorted_levels`).
    pub fn snapshot(&self, token_id: &str) -> OrderbookSnapshot {
        let bids: Vec<(Decimal, Decimal)> = self.bids.iter().rev().copied().collect();
        let asks: Vec<(Decimal, Decimal)> = self.asks.clone();
        OrderbookSnapshot::from_sorted_levels(token_id.to_string(), bids, asks, self.timestamp)
    }

    pub fn is_empty(&self) -> bool {
        self.bids.is_empty() && self.asks.is_empty()
    }

    pub fn timestamp(&self) -> i64 {
        self.timestamp
    }
}

fn upsert_level(
    side: &mut Vec<(Decimal, Decimal)>,
    depth: &mut Decimal,
    price: Decimal,
    size: Decimal,
) {
    match side.binary_search_by_key(&price, |(p, _)| *p) {
        Ok(idx) => {
            let old = side[idx].1;
            side[idx].1 = size;
            *depth += size - old;
        }
        Err(idx) => {
            side.insert(idx, (price, size));
            *depth += size;
        }
    }
}

fn retain_levels(
    side: &mut Vec<(Decimal, Decimal)>,
    depth: &mut Decimal,
    mut keep: impl FnMut(Decimal) -> bool,
) {
    let mut removed = Decimal::ZERO;
    side.retain(|&(p, s)| {
        if keep(p) {
            true
        } else {
            removed += s;
            false
        }
    });
    if !removed.is_zero() {
        *depth -= removed;
    }
}

fn apply_levels(
    side: &mut Vec<(Decimal, Decimal)>,
    depth: &mut Decimal,
    levels: &[(Decimal, Decimal)],
) {
    for &(p, s) in levels {
        match side.binary_search_by_key(&p, |(lp, _)| *lp) {
            Ok(idx) => {
                let old = side[idx].1;
                if s <= Decimal::ZERO {
                    side.remove(idx);
                    *depth -= old;
                } else {
                    side[idx].1 = s;
                    *depth += s - old;
                }
            }
            Err(idx) => {
                if s > Decimal::ZERO {
                    side.insert(idx, (p, s));
                    *depth += s;
                }
            }
        }
    }
}

/// Replace an entire side from a snapshot, keeping `side` sorted ascending by
/// price with strictly positive sizes and returning the exact depth sum.
/// Fast-paths strictly ascending or strictly descending all-positive slices in
/// O(N) without sorting; falls back to stable sort + last-wins dedup for
/// arbitrary input.
fn replace_levels(side: &mut Vec<(Decimal, Decimal)>, levels: &[(Decimal, Decimal)]) -> Decimal {
    side.clear();
    if levels.is_empty() {
        return Decimal::ZERO;
    }
    let mut all_pos = true;
    let mut strict_asc = true;
    let mut strict_desc = true;
    let mut depth = Decimal::ZERO;
    let mut prev_p: Option<Decimal> = None;
    for &(p, s) in levels {
        if s <= Decimal::ZERO {
            all_pos = false;
            break;
        }
        depth += s;
        if let Some(pp) = prev_p {
            if p <= pp {
                strict_asc = false;
            }
            if p >= pp {
                strict_desc = false;
            }
        }
        prev_p = Some(p);
    }
    if all_pos && strict_asc {
        side.extend_from_slice(levels);
        return depth;
    }
    if all_pos && strict_desc {
        side.extend(levels.iter().rev().copied());
        return depth;
    }
    for &(p, s) in levels {
        if s > Decimal::ZERO {
            side.push((p, s));
        }
    }
    side.sort_by_key(|(p, _)| *p);
    let mut write = 0usize;
    for read in 0..side.len() {
        if write > 0 && side[write - 1].0 == side[read].0 {
            side[write - 1].1 = side[read].1;
        } else {
            side[write] = side[read];
            write += 1;
        }
    }
    side.truncate(write);
    side.iter().map(|(_, s)| *s).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn snapshot_computes_depth_obi_best() {
        let mut b = LocalBook::new();
        b.apply_snapshot(
            &[(dec!(0.40), dec!(100)), (dec!(0.39), dec!(50))],
            &[(dec!(0.42), dec!(200))],
            5,
        );
        let s = b.snapshot("tok");
        assert_eq!(s.best_bid, dec!(0.40));
        assert_eq!(s.best_ask, dec!(0.42));
        assert_eq!(s.mid_price, dec!(0.41));
        assert_eq!(s.bid_depth, dec!(150));
        assert_eq!(s.ask_depth, dec!(200));
        assert_eq!(s.obi, (dec!(150) - dec!(200)) / dec!(350));
    }

    #[test]
    fn delta_removes_zero_size_and_reorders() {
        let mut b = LocalBook::new();
        b.apply_snapshot(&[(dec!(0.40), dec!(100))], &[(dec!(0.42), dec!(100))], 0);
        // Add a better bid, remove the ask, add a new ask lower.
        b.apply_delta(
            &[(dec!(0.41), dec!(10))],
            &[(dec!(0.42), dec!(0)), (dec!(0.43), dec!(5))],
            1,
        );
        assert_eq!(b.best_bid(), dec!(0.41));
        assert_eq!(b.best_ask(), dec!(0.43));
        let s = b.snapshot("t");
        assert_eq!(s.bids.len(), 2);
    }

    #[test]
    fn top_update_uncrosses_book() {
        let mut b = LocalBook::new();
        b.apply_snapshot(&[(dec!(0.40), dec!(100))], &[(dec!(0.42), dec!(100))], 0);
        // best_bid_ask pushes bid up past the old ask → crossed levels dropped.
        b.update_top(Some(dec!(0.45)), Some(dec!(0.46)), 1);
        assert_eq!(b.best_bid(), dec!(0.45));
        assert_eq!(b.best_ask(), dec!(0.46));
    }

    /// A locked top (best_bid == best_ask) is a LEGAL venue state (makers
    /// quoting both sides at one price). The shared level must survive on
    /// BOTH sides — the old strict bounds deleted it bid- and ask-wise in one
    /// call, collapsing the book and driving the mid to 0 (OPT-v2 §5.1, the
    /// structural zero-signal on top-only feeds). Pinned: two-sided book,
    /// mid == the locked price, both quotes present.
    #[test]
    fn top_update_locked_book_keeps_both_sides_at_the_shared_price() {
        let mut b = LocalBook::new();
        b.apply_snapshot(&[(dec!(0.40), dec!(100))], &[(dec!(0.42), dec!(100))], 0);
        // The venue locks: makers lift their ask onto the bid at 0.41.
        b.update_top(Some(dec!(0.41)), Some(dec!(0.41)), 1);
        assert_eq!(b.best_bid(), dec!(0.41));
        assert_eq!(b.best_ask(), dec!(0.41));
        let s = b.snapshot("tok");
        assert_eq!(s.best_bid, dec!(0.41));
        assert_eq!(s.best_ask, dec!(0.41));
        assert_eq!(s.mid_price, dec!(0.41), "locked mid IS the shared price");
        assert_eq!(s.spread, Decimal::ZERO);
        // Depth: top updates carry no depth, so still-consistent OLD levels
        // remain on both sides (pre-existing semantics — only strictly-worse
        // levels than the new tops are swept): the 0.40 bid (size 100) stays
        // as a deeper level, the 0.42 ask likewise; each side adds the locked
        // price at nominal size.
        assert_eq!(s.bid_depth, dec!(101));
        assert_eq!(s.ask_depth, dec!(101));
    }

    /// Locked top on a book that had NO prior levels (fresh token, first
    /// event is already locked): both sides materialize at the shared price.
    #[test]
    fn top_update_locked_first_event_builds_a_two_sided_book() {
        let mut b = LocalBook::new();
        b.update_top(Some(dec!(0.50)), Some(dec!(0.50)), 0);
        assert_eq!(b.best_bid(), dec!(0.50));
        assert_eq!(b.best_ask(), dec!(0.50));
        let s = b.snapshot("t");
        assert_eq!(s.mid_price, dec!(0.50));
        assert!(s.bids.len() == 1 && s.asks.len() == 1);
    }

    /// The old code's exact failure sequence: locked tops in succession must
    /// keep the book two-sided through every update, and a later unlocked
    /// top must still work from the locked state.
    #[test]
    fn top_update_repeated_locked_tops_stay_two_sided() {
        let mut b = LocalBook::new();
        for t in 0..5 {
            b.update_top(Some(dec!(0.45)), Some(dec!(0.45)), t);
            assert_eq!(b.best_bid(), dec!(0.45));
            assert_eq!(b.best_ask(), dec!(0.45));
        }
        // The lock breaks: bid retreats to 0.44, ask stays 0.45.
        b.update_top(Some(dec!(0.44)), Some(dec!(0.45)), 5);
        assert_eq!(b.best_bid(), dec!(0.44));
        assert_eq!(b.best_ask(), dec!(0.45));
        let s = b.snapshot("t");
        assert_eq!(s.mid_price, dec!(0.445));
    }

    /// Crossed top (best_bid > best_ask, a feed glitch): the snapshot must
    /// never present a crossed spread. The inclusive bid-side bound sweeps
    /// the impossible bid, degrading to the ASK side only (the tighter,
    /// buyer-conservative quote) when the book was otherwise empty; a pre-
    /// existing wide book keeps its remaining levels below the ask.
    #[test]
    fn top_update_crossed_input_never_presents_a_crossed_book() {
        // Fresh book, crossed top: bid-side retain sweeps the impossible bid;
        // the ask side quotes. best_bid reads 0 (no bids) — one-sided at the
        // ask, mid 0 by the F6 rule, and definitely NOT a crossed snapshot.
        let mut b = LocalBook::new();
        b.update_top(Some(dec!(0.60)), Some(dec!(0.40)), 0);
        assert!(
            b.best_bid() <= b.best_ask(),
            "bb {} > ba {}",
            b.best_bid(),
            b.best_ask()
        );
        assert_eq!(b.best_ask(), dec!(0.40));
        let s = b.snapshot("t");
        assert!(s.best_bid <= s.best_ask);

        // A book with a stale wide spread keeps its bid when the crossed top
        // arrives: the impossible NEW bid is swept, the old legal one stays.
        let mut w = LocalBook::new();
        w.apply_snapshot(&[(dec!(0.30), dec!(100))], &[(dec!(0.50), dec!(100))], 0);
        w.update_top(Some(dec!(0.60)), Some(dec!(0.40)), 1);
        assert!(
            w.best_bid() <= w.best_ask(),
            "bb {} > ba {}",
            w.best_bid(),
            w.best_ask()
        );
        assert_eq!(w.best_ask(), dec!(0.40));
        assert_eq!(
            w.best_bid(),
            dec!(0.30),
            "stale legal bid survives the glitch"
        );
    }

    /// One-sided tops (the other quote absent) keep their historical meaning:
    /// a bid-only top updates the bid side and must not manufacture an ask.
    #[test]
    fn top_update_one_sided_inputs_keep_historical_semantics() {
        let mut b = LocalBook::new();
        b.update_top(Some(dec!(0.55)), None, 0);
        assert_eq!(b.best_bid(), dec!(0.55));
        assert_eq!(b.best_ask(), Decimal::ZERO, "no ask was ever quoted");

        let mut a = LocalBook::new();
        a.update_top(None, Some(dec!(0.60)), 0);
        assert_eq!(a.best_ask(), dec!(0.60));
        assert_eq!(a.best_bid(), Decimal::ZERO, "no bid was ever quoted");
    }

    /// Zero/negative quotes are ignored (no book poison), as before.
    #[test]
    fn top_update_ignores_non_positive_quotes() {
        let mut b = LocalBook::new();
        b.apply_snapshot(&[(dec!(0.40), dec!(100))], &[(dec!(0.42), dec!(100))], 0);
        b.update_top(Some(Decimal::ZERO), Some(dec!(-1)), 1);
        assert_eq!(b.best_bid(), dec!(0.40));
        assert_eq!(b.best_ask(), dec!(0.42));
    }

    #[test]
    fn snapshot_drops_zero_size_and_stale_levels() {
        let mut b = LocalBook::new();
        b.apply_snapshot(&[(dec!(0.40), dec!(100))], &[(dec!(0.42), dec!(100))], 0);
        // Second snapshot: the old bid goes to size 0, a new ask appears.
        b.apply_snapshot(
            &[(dec!(0.40), dec!(0)), (dec!(0.41), dec!(5))],
            &[(dec!(0.43), dec!(3))],
            1,
        );
        let s = b.snapshot("t");
        // 0.40 must not survive just because its zero-size entry names it.
        assert!(s.bids.iter().all(|(p, _)| *p == dec!(0.41)));
        assert!(s.asks.iter().all(|(p, _)| *p == dec!(0.43)));
    }
}
