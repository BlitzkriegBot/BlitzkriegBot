//! Host state snapshot and the Lua projection helpers behind `bk.*`.
//!
//! These are the table shapes both the adapter and the `bk` closures render,
//! so callback arguments and the read-only surface cannot drift.

use std::collections::HashMap;
use std::sync::Arc;

use blitzkrieg_strategy_api::{
    BookUpdate, HoldingView, Kline, KlineInterval, MarketInfo, RoundInfo,
};
use mlua::{Lua, Table, Value};
use rust_decimal::Decimal;

/// §11.1: the public display fields of the account a strategy is authorized
/// to act for. `balance/available/reserved` are exact decimal STRINGS; there
/// is deliberately NO key/secret/address here (§11.1: 无凭证).
#[derive(Debug, Clone, Default)]
pub struct AccountView {
    pub id: String,
    pub name: String,
    pub market_type: String,
    pub balance: Option<String>,
    pub available: Option<String>,
    pub reserved: Option<String>,
}

/// The active taker-fee schedule as plain data (`bk.fees()`), the same
/// spelling the kernel charges by: `fee_usd = rate * (p*(1-p))^exponent` per
/// share. Strings on the decimal-STRING wire rule; `exponent` is an integer
/// count. Injected by the adapter from the core's ONE fee schedule — a
/// strategy never carries its own fee copy to guess with.
#[derive(Debug, Clone, Default)]
pub struct FeeScheduleView {
    pub name: String,
    pub rate: String,
    pub exponent: u32,
}

/// Read-only per-asset contract-style K-line structure & binary L2
/// microstructure feature snapshot (`bk.features(asset)`).
///
/// Plain numeric data (`Copy`, zero heap allocation on hot path) produced
/// deterministically by the host `MarketFeatureEngine` from canonical spot
/// ticks and live L2 orderbooks across Live, Dry, and Backtest identically.
/// All floating-point fields are guaranteed finite (no NaN/Inf).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MarketFeatureView {
    pub bar_count_1m: u32,
    pub bar_count_5m: u32,
    pub atr_1m_bps: f64,
    pub atr_5m_bps: f64,
    pub vol_squeeze_ratio: f64,
    pub body_ratio_1m: f64,
    pub upper_wick_ratio_1m: f64,
    pub lower_wick_ratio_1m: f64,
    pub cur_body_ratio_1m: f64,
    pub trend_efficiency_5m: f64,
    pub vwap_dist_bps: f64,
    pub high_15m_dist_bps: f64,
    pub low_15m_dist_bps: f64,
    pub ret_1m_bps: f64,
    pub ret_5m_bps: f64,
    pub spot_price: f64,
    pub round_open_spot: f64,
    pub spot_from_open_bps: f64,
    pub rv_1m_bps: f64,
    pub rv_5m_bps: f64,
    pub iv_5m_bps: f64,
    pub iv_minus_rv_bps: f64,
    pub iv_valid: bool,
    pub fair_up_prob: f64,
    pub book_mispricing_bps: f64,
    pub up_obi: f64,
    pub down_obi: f64,
    pub obi_skew: f64,
    pub up_spread_bps: f64,
    pub down_spread_bps: f64,
    pub ts_ms: i64,
}

/// What walking the ladder for a target size yields.
///
/// `vwap` is the size-weighted average price across the levels actually
/// consumed, `filled` the size actually available (== target when `complete`,
/// less when the book ran out). Exact `rust_decimal` arithmetic host-side:
/// checked mul/add (a malicious or corrupt ladder can name huge mantissas —
/// the 2026-09-30 28-digit incident's domain), one final division, and the
/// result rounded to 10 decimal places so the STRING that crosses into Lua
/// parses back inside the safe 18-significant-digit domain of
/// `common/decimal.lua` (never the 28-digit float-mantissa trap).
#[derive(Debug, Clone)]
pub struct VwapWalk {
    pub vwap: Decimal,
    pub filled: Decimal,
    pub complete: bool,
}

/// Walk `ladder` (best-first `(price, size)` pairs) consuming `target` size.
/// `None` = a level failed to parse, sits outside the Lua-safe decimal domain,
/// or the arithmetic overflowed — an ERROR class the caller must surface
/// loudly, never a "treat as empty" (a corrupt ladder silently priced at best
/// is exactly the optimistic-fill bug).
///
/// The SAFE-DOMAIN gate (the 2026-09-30 28-digit incident's structural fix):
/// a row whose price/size carries more than 18 significant digits or a scale
/// above 18 is refused (`SAFE_MANTISSA_DIGITS`/`SAFE_SCALE`). Real books quote
/// ≤ 4 dp prices and ≤ 2 dp sizes, so the gate never fires on live data; it
/// exists so a host-derived or corrupt 28-digit mantissa can NEVER cross into
/// the arithmetic — the same domain `common/decimal.lua`'s `dec_parse` caps
/// at, enforced one layer earlier, in exact arithmetic instead of Lua floats.
pub fn vwap_for_size(ladder: &[(String, String)], target: Decimal) -> Option<VwapWalk> {
    const SAFE_MANTISSA_LIMIT: i128 = 10_000_000_000_000_000_000; // 10^19 exclusive
    const SAFE_SCALE: u32 = 18;
    let in_safe_domain =
        |d: Decimal| d.scale() <= SAFE_SCALE && d.mantissa().abs() < SAFE_MANTISSA_LIMIT;
    let mut filled = Decimal::ZERO;
    let mut notional = Decimal::ZERO;
    for (price_s, size_s) in ladder {
        let price = Decimal::from_str_exact(price_s.trim()).ok()?;
        let size = Decimal::from_str_exact(size_s.trim()).ok()?;
        if !in_safe_domain(price) || !in_safe_domain(size) {
            return None;
        }
        if price <= Decimal::ZERO || size <= Decimal::ZERO {
            // A book never quotes a non-positive level; treat a corrupt row as
            // a parse failure (loud), not as skippable (silent).
            return None;
        }
        let take = if filled + size >= target {
            target - filled
        } else {
            size
        };
        // checked: price*take overflows the 96-bit mantissa on absurd input
        // (second net under the domain gate above).
        let row = price.checked_mul(take)?;
        notional = notional.checked_add(row)?;
        filled = filled.checked_add(take)?;
        if filled >= target {
            break;
        }
    }
    if filled <= Decimal::ZERO {
        return None;
    }
    // Truncating division (checked_div): an under-deep ladder stops early with
    // filled < target — the VWAP is over what IS there, then `complete=false`
    // tells the caller the walk came up short. Scale capped at 10 dp so the
    // emitted string re-parses inside the Lua-side 18-digit safe domain.
    let vwap = notional.checked_div(filled)?;
    Some(VwapWalk {
        vwap: vwap.round_dp(10),
        filled,
        complete: filled >= target,
    })
}

/// Host-side snapshot the adapter refreshes before every sandbox call. One
/// `Mutex` around plain data: the adapter writes on its host thread, the `bk`
/// closures read on the same thread inside the VM call — no contention in
/// practice, and a poisoned mutex is impossible without a panic in the
/// adapter itself.
#[derive(Debug)]
pub struct BkState {
    pub now_ms: i64,
    /// `(slot, time_left_sec, now_ms)` of the live round, if any.
    pub round: Option<(i64, i64, i64)>,
    pub markets: Arc<[MarketInfo]>,
    /// Last book per symbol (`on_book` pushes; `on_eval_books` overwrites with
    /// the freshness verdict attached). Stored behind `Arc` so shared tick
    /// views across strategies pass pointers with zero string cloning.
    pub books: HashMap<String, Arc<BookUpdate>>,
    /// Monotonic revision per symbol bumped whenever `books[sym]` or `fresh[sym]`
    /// changes — powers O(1) cache hits in `bk.book(symbol)`.
    pub book_ver: HashMap<String, u64>,
    pub book_ver_seq: u64,
    /// Freshness verdict per symbol, from the eval-books gate (`None` = not
    /// part of this evaluation).
    pub fresh: HashMap<String, bool>,
    /// This strategy's hot parameters (host config + shadow-evolution bag).
    pub params: HashMap<String, String>,
    /// Monotonic revision bumped by `set_params` for O(1) `bk.params()` hits.
    pub params_ver: u64,
    /// THIS strategy's open positions as of the start of this evaluation
    /// cycle (`bk.holdings()`), pushed by the adapter from the ctx's view.
    /// Empty until a host pushes one — `bk.holdings()` honestly returns an
    /// empty table, never another package's book.
    pub holdings: Vec<HoldingView>,
    /// Monotonic revision bumped by `set_holdings` for O(1) `bk.holdings()` hits.
    pub holdings_ver: u64,
    /// The active taker-fee schedule, as plain data (lua_runtime must not
    /// depend on the core): `name/rate/exponent` strings. `None` = no schedule
    /// in force — `bk.fees()` returns nil and a strategy that prices fees
    /// must fail closed (skip the trade, never assume zero).
    pub fee_schedule: Option<FeeScheduleView>,
    pub account: Option<AccountView>,
    /// Last CLOSED bar per `(symbol, interval)` the host has seen. Empty until
    /// a host actually feeds klines — with no E29 aggregator there is no
    /// source, so `bk.kline` honestly returns `nil`.
    pub klines: HashMap<(String, String), Kline>,
    /// Latest spot `(price_str, trade_time_ms)` per asset symbol (`bk.spot` /
    /// `bk.spot_info`). Populated by `LuaStrategy::on_spot` from
    /// `DataEvent::Spot`. Empty until a spot tick arrives (`bk.spot` returns
    /// `nil`).
    pub spots: HashMap<String, (String, i64)>,
    /// Optional freshness budget (ms) for `bk.spot(asset)`. When `Some(max_ms)`
    /// and `now_ms - ts_ms > max_ms`, `bk.spot` returns `nil` (and
    /// `bk.spot_info().fresh == false`) so a dead spot feed cannot fool a
    /// live strategy. `None` keeps legacy/offline replay behaviour.
    pub spot_freshness_max_ms: Option<i64>,
    /// Confirmed cross-venue mappings (`bk.unified_events()`), pushed by the
    /// adapter from the ctx's view. Empty until a host pushes one.
    pub unified_events: Vec<UnifiedEventView>,
    /// Strategy pair-book views (`bk.arb.pairs()`), pushed by the adapter from
    /// the ctx's view (owner-filtered kernel-side).
    pub pair_views: Vec<PairViewRow>,
    /// Largest `time_left_sec` seen in the CURRENT round — the round-duration
    /// seed the default thesis-death predicate's time-weighted band divides by.
    pub round_duration_max_sec: i64,
    /// Per-asset K-line & L2 microstructure feature snapshots (`bk.features`).
    pub features: HashMap<String, MarketFeatureView>,
    /// Monotonic revision bumped whenever `features` content changes.
    pub features_ver: u64,
}

impl Default for BkState {
    fn default() -> Self {
        Self {
            now_ms: 0,
            round: None,
            markets: Arc::from([]),
            books: HashMap::new(),
            book_ver: HashMap::new(),
            book_ver_seq: 0,
            fresh: HashMap::new(),
            params: HashMap::new(),
            params_ver: 0,
            holdings: Vec::new(),
            holdings_ver: 0,
            fee_schedule: None,
            account: None,
            klines: HashMap::new(),
            spots: HashMap::new(),
            spot_freshness_max_ms: None,
            unified_events: Vec::new(),
            pair_views: Vec::new(),
            round_duration_max_sec: 0,
            features: HashMap::new(),
            features_ver: 0,
        }
    }
}

fn book_update_eq(a: &BookUpdate, b: &BookUpdate) -> bool {
    a.timestamp_ms == b.timestamp_ms
        && a.bid_levels == b.bid_levels
        && a.ask_levels == b.ask_levels
        && a.best_bid == b.best_bid
        && a.best_ask == b.best_ask
        && a.mid == b.mid
        && a.obi == b.obi
        && a.spread == b.spread
        && a.spread_pct == b.spread_pct
        && a.bid_depth == b.bid_depth
        && a.ask_depth == b.ask_depth
        && a.asset == b.asset
        && a.bid_ladder == b.bid_ladder
        && a.ask_ladder == b.ask_ladder
}

/// RFC 568 阶段一：one pair-book row as the `bk.arb.pairs()` wire row —
/// plain data（lua_runtime 不依赖 core 的 PairBook 类型）：id 是可读标签
/// （`strategy\u{1}account\u{1}pair_key` 拼形），status 是五态字面量。
#[derive(Debug, Clone, Default)]
pub struct PairViewRow {
    pub id: String,
    pub slot: i64,
    /// "pending" | "partial" | "complete" | "orphan" | "closed"。
    pub status: String,
    pub legs: Vec<PairLegRow>,
    /// 裸腿 token（partial/orphan 记名；其余空串）。
    pub naked_token: String,
}

/// RFC 568 阶段一：one leg row inside [`PairViewRow`]. `account_id` 是腿
/// 账户（策略本来就知道的盖章结果，非凭证字段）。
#[derive(Debug, Clone, Default)]
pub struct PairLegRow {
    pub token: String,
    pub account_id: String,
    pub shares: String,
    pub filled: String,
}

/// #427: one confirmed cross-venue mapping as the `bk.unified_events()` wire
/// row — plain data (lua_runtime must not depend on market_api): each venue
/// listing carries its own token ids. Decimal-free; ids and titles are the
/// only payload a cross-venue strategy needs.
#[derive(Debug, Clone, Default)]
pub struct UnifiedEventView {
    pub id: String,
    pub title: String,
    /// Venue-ordered rows: `venue/up_token/down_token/status` per listing.
    pub listings: Vec<UnifiedListingView>,
    /// Machine-readable discrepancy marks ("settlement_source" /
    /// "settlement_rules" / "expiry_gap") — a package that hedges must
    /// fail closed on any mark.
    pub discrepancies: Vec<String>,
    /// "paired" | "singleLegAvailable" (camelCase = the kernel wire).
    pub status: String,
}

/// One venue listing inside [`UnifiedEventView`].
#[derive(Debug, Clone, Default)]
pub struct UnifiedListingView {
    pub venue: String,
    pub up_token: String,
    pub down_token: String,
    pub expires_at_ms: i64,
}

impl BkState {
    /// Refresh the clock (the adapter calls this before every callback).
    pub fn set_now(&mut self, now_ms: i64) {
        self.now_ms = now_ms;
    }

    /// Refresh the round row AND the #961 round-duration seed. A new slot
    /// wipes the seed (a new round is a new clock); a wider `time_left_sec`
    /// re-seeds it, so the first evaluate of a round pins the full duration —
    /// the identical convention lua_momentum's `tighten()` uses Lua-side
    /// ("the largest time_left seen this round IS the round length").
    pub fn note_round(&mut self, slot: i64, time_left_sec: i64, now_ms: i64) {
        if self.round.map(|(s, _, _)| s) != Some(slot) {
            self.round_duration_max_sec = 0;
        }
        if time_left_sec > self.round_duration_max_sec {
            self.round_duration_max_sec = time_left_sec;
        }
        self.round = Some((slot, time_left_sec, now_ms));
        self.now_ms = now_ms;
    }

    /// Replace markets slice using pointer equality to skip redundant writes.
    pub fn set_markets_arc(&mut self, markets: Arc<[MarketInfo]>) {
        if !Arc::ptr_eq(&self.markets, &markets) {
            self.markets = markets;
        }
    }

    /// Replace params bag and bump `params_ver` for O(1) `bk.params()` caching.
    pub fn set_params(&mut self, params: HashMap<String, String>) {
        self.params = params;
        self.params_ver = self.params_ver.wrapping_add(1).max(1);
    }

    /// Replace holdings slice and bump `holdings_ver` only when content changed.
    pub fn set_holdings_slice(&mut self, holdings: &[HoldingView]) {
        if self.holdings.is_empty() && holdings.is_empty() {
            return;
        }
        let unchanged = self.holdings.len() == holdings.len()
            && self.holdings.iter().zip(holdings.iter()).all(|(a, b)| {
                a.strategy == b.strategy
                    && a.condition_id == b.condition_id
                    && a.token_id == b.token_id
                    && a.direction == b.direction
                    && a.shares == b.shares
                    && a.entry_price == b.entry_price
                    && a.round_slot == b.round_slot
            });
        if unchanged {
            return;
        }
        self.holdings.clear();
        self.holdings.extend_from_slice(holdings);
        self.holdings_ver = self.holdings_ver.wrapping_add(1).max(1);
    }

    /// Overwrite the book of one symbol using a shared `Arc<BookUpdate>` — skips
    /// cloning and version bumps when both pointer/content and freshness match.
    pub fn put_book_arc(&mut self, update: Arc<BookUpdate>, fresh: Option<bool>) {
        let symbol = update.symbol.as_str();
        let fresh_unchanged = match fresh {
            Some(f) => self.fresh.get(symbol).copied() == Some(f),
            None => true,
        };
        if fresh_unchanged
            && self
                .books
                .get(symbol)
                .is_some_and(|prev| Arc::ptr_eq(prev, &update) || book_update_eq(prev, &update))
        {
            return;
        }
        let symbol = update.symbol.clone();
        if let Some(f) = fresh {
            self.fresh.insert(symbol.clone(), f);
        }
        self.books.insert(symbol.clone(), update);
        self.book_ver_seq = self.book_ver_seq.wrapping_add(1).max(1);
        self.book_ver.insert(symbol, self.book_ver_seq);
    }

    /// Overwrite the book of one symbol and stamp its freshness.
    pub fn put_book(&mut self, update: BookUpdate, fresh: Option<bool>) {
        self.put_book_arc(Arc::new(update), fresh);
    }

    /// Overwrite the latest spot `(price, ts_ms)` for one asset.
    pub fn put_spot(&mut self, asset: &str, price: String, ts_ms: i64) {
        self.spots
            .insert(asset.to_ascii_uppercase(), (price, ts_ms));
    }

    /// Overwrite the latest market features for one asset.
    pub fn put_feature(&mut self, asset: &str, view: MarketFeatureView) {
        let key = asset.to_ascii_uppercase();
        if self.features.get(&key) == Some(&view) {
            return;
        }
        self.features.insert(key, view);
        self.features_ver = self.features_ver.wrapping_add(1).max(1);
    }

    /// Replace the per-asset market features map, bumping `features_ver` only
    /// when at least one asset's snapshot changed.
    pub fn set_features_map(&mut self, incoming: &HashMap<String, MarketFeatureView>) {
        if self.features.is_empty() && incoming.is_empty() {
            return;
        }
        if self.features.len() == incoming.len()
            && incoming
                .iter()
                .all(|(k, v)| self.features.get(k) == Some(v))
        {
            return;
        }
        self.features.clear();
        for (k, v) in incoming {
            self.features.insert(k.to_ascii_uppercase(), *v);
        }
        self.features_ver = self.features_ver.wrapping_add(1).max(1);
    }

    /// Whether a spot sample stamped at `ts_ms` is fresh under the configured
    /// `spot_freshness_max_ms` budget.
    pub fn spot_fresh(&self, ts_ms: i64) -> bool {
        match self.spot_freshness_max_ms {
            Some(max_ms) if max_ms > 0 && self.now_ms > 0 => {
                self.now_ms.saturating_sub(ts_ms) <= max_ms
            }
            _ => true,
        }
    }
}

/// The suggested entry points a Lua strategy MAY define (§6.5). `bk_evaluate`
/// is the only REQUIRED one. The loader checks it (missing required →
/// refuse); `LuaStrategy` calls the ones that exist and skips the rest.
/// Derived from the shared capability model's [`LuaEntryPoint`] enum (issue
/// #843) — the names live THERE, so the sandbox, the loader and the docs
/// spell them identically and a fifth entry point is one variant.
pub const ENTRY_POINTS: [&str; 5] = [
    blitzkrieg_strategy_api::LuaEntryPoint::Evaluate.global_name(),
    blitzkrieg_strategy_api::LuaEntryPoint::OnBook.global_name(),
    blitzkrieg_strategy_api::LuaEntryPoint::OnRound.global_name(),
    blitzkrieg_strategy_api::LuaEntryPoint::OnKline.global_name(),
    blitzkrieg_strategy_api::LuaEntryPoint::ThesisDeath.global_name(),
];

/// snake_case wire name of an interval (the `bk.kline(sym, interval)` key
/// spelling, §6.4 table). Delegates to the shared type's ONE mapping
/// (`KlineInterval::wire_name`) so the Lua table and the C-ABI
/// `bk_strategy_on_kline` view can never disagree on "min1".
pub fn interval_name(interval: KlineInterval) -> &'static str {
    interval.wire_name()
}

/// `{slot=, time_left_sec=, now_ms=}` — the `RoundInfo` table.
pub fn round_to_lua(lua: &Lua, round: &RoundInfo) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 3)?;
    t.raw_set("slot", round.slot)?;
    t.raw_set("time_left_sec", round.time_left_sec)?;
    t.raw_set("now_ms", round.now_ms)?;
    Ok(t)
}

/// One book as decimal STRINGS (`None` fields → nil). Field set is the §6.5
/// wire exactly: `symbol/best_bid/best_ask/mid/obi/spread/bid_depth/
/// ask_depth/ts_ms/fresh` plus the top-N ladders `bid_ladder/ask_ladder`
/// (arrays of `{price=, size=}` decimal STRINGS, best-first; empty when the
/// side is empty or the host predates the ladders). `fresh` stamps the host's
/// freshness verdict when the caller has one (the eval gate); absent otherwise.
pub fn book_to_lua(lua: &Lua, u: &BookUpdate, fresh: Option<bool>) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 12)?;
    t.raw_set("symbol", u.symbol.as_str())?;
    for (key, value) in [
        ("best_bid", &u.best_bid),
        ("best_ask", &u.best_ask),
        ("mid", &u.mid),
        ("obi", &u.obi),
        ("spread", &u.spread),
        ("bid_depth", &u.bid_depth),
        ("ask_depth", &u.ask_depth),
    ] {
        match value {
            Some(v) => t.raw_set(key, v.as_str())?,
            None => t.raw_set(key, Value::Nil)?,
        }
    }
    t.raw_set("ts_ms", u.timestamp_ms)?;
    match fresh {
        Some(f) => t.raw_set("fresh", f)?,
        None => t.raw_set("fresh", Value::Nil)?,
    }
    for (key, ladder) in [("bid_ladder", &u.bid_ladder), ("ask_ladder", &u.ask_ladder)] {
        let arr = lua.create_table_with_capacity(ladder.len(), 0)?;
        for (i, (price, size)) in ladder.iter().enumerate() {
            let row = lua.create_table_with_capacity(0, 2)?;
            row.raw_set("price", price.as_str())?;
            row.raw_set("size", size.as_str())?;
            arr.raw_set(i as i64 + 1, row)?;
        }
        t.raw_set(key, arr)?;
    }
    Ok(t)
}

/// One CLOSED bar as decimal STRINGS (`is_closed` is the only boolean — a
/// strategy that forgot to check it would fire repeated signals, §6.6).
pub fn kline_to_lua(lua: &Lua, k: &Kline) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 11)?;
    t.raw_set("symbol", k.symbol.as_str())?;
    t.raw_set("interval", interval_name(k.interval))?;
    t.raw_set("open_time_ms", k.open_time_ms)?;
    t.raw_set("close_time_ms", k.close_time_ms)?;
    t.raw_set("open", k.open.to_string())?;
    t.raw_set("high", k.high.to_string())?;
    t.raw_set("low", k.low.to_string())?;
    t.raw_set("close", k.close.to_string())?;
    t.raw_set("volume", k.volume.to_string())?;
    t.raw_set("trade_count", k.trade_count)?;
    t.raw_set("is_closed", k.is_closed)?;
    Ok(t)
}

/// Project one [`MarketFeatureView`] into a flat read-only Lua table.
pub fn feature_to_lua(lua: &Lua, f: &MarketFeatureView) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 31)?;
    t.raw_set("bar_count_1m", f.bar_count_1m)?;
    t.raw_set("bar_count_5m", f.bar_count_5m)?;
    t.raw_set("atr_1m_bps", f.atr_1m_bps)?;
    t.raw_set("atr_5m_bps", f.atr_5m_bps)?;
    t.raw_set("vol_squeeze_ratio", f.vol_squeeze_ratio)?;
    t.raw_set("body_ratio_1m", f.body_ratio_1m)?;
    t.raw_set("upper_wick_ratio_1m", f.upper_wick_ratio_1m)?;
    t.raw_set("lower_wick_ratio_1m", f.lower_wick_ratio_1m)?;
    t.raw_set("cur_body_ratio_1m", f.cur_body_ratio_1m)?;
    t.raw_set("trend_efficiency_5m", f.trend_efficiency_5m)?;
    t.raw_set("vwap_dist_bps", f.vwap_dist_bps)?;
    t.raw_set("high_15m_dist_bps", f.high_15m_dist_bps)?;
    t.raw_set("low_15m_dist_bps", f.low_15m_dist_bps)?;
    t.raw_set("ret_1m_bps", f.ret_1m_bps)?;
    t.raw_set("ret_5m_bps", f.ret_5m_bps)?;
    t.raw_set("spot_price", f.spot_price)?;
    t.raw_set("round_open_spot", f.round_open_spot)?;
    t.raw_set("spot_from_open_bps", f.spot_from_open_bps)?;
    t.raw_set("rv_1m_bps", f.rv_1m_bps)?;
    t.raw_set("rv_5m_bps", f.rv_5m_bps)?;
    t.raw_set("iv_5m_bps", f.iv_5m_bps)?;
    t.raw_set("iv_minus_rv_bps", f.iv_minus_rv_bps)?;
    t.raw_set("iv_valid", f.iv_valid)?;
    t.raw_set("fair_up_prob", f.fair_up_prob)?;
    t.raw_set("book_mispricing_bps", f.book_mispricing_bps)?;
    t.raw_set("up_obi", f.up_obi)?;
    t.raw_set("down_obi", f.down_obi)?;
    t.raw_set("obi_skew", f.obi_skew)?;
    t.raw_set("up_spread_bps", f.up_spread_bps)?;
    t.raw_set("down_spread_bps", f.down_spread_bps)?;
    t.raw_set("ts_ms", f.ts_ms)?;
    Ok(t)
}

// ── #961: the stdlib default "thesis death" predicate ───────────────────────

/// One holding as the `bk.holdings()` wire row (decimal STRINGS). The ONE
/// renderer for the row shape: the `bk.holdings()` closure and the #961
/// `bk_thesis_death(holding)` / `bk.thesis_death_default(holding)` callbacks
/// hand strategies the identical table, so a predicate tested against one
/// surface reads the other unchanged.
pub fn holding_to_lua(lua: &Lua, h: &HoldingView) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 7)?;
    t.raw_set("strategy", h.strategy.as_str())?;
    t.raw_set("condition_id", h.condition_id.as_str())?;
    t.raw_set("token_id", h.token_id.as_str())?;
    t.raw_set("direction", h.direction.as_str())?;
    t.raw_set("shares", h.shares.as_str())?;
    t.raw_set("entry_price", h.entry_price.as_str())?;
    t.raw_set("round_slot", h.round_slot)?;
    Ok(t)
}

/// The market/round facts one default thesis-death verdict judges — a plain
/// bundle (the verdict itself stays a pure function over it, so
/// `bk_api/tests.rs` can pin every branch without a Lua VM).
pub struct ThesisDeathFacts<'a> {
    pub entry_price: Decimal,
    pub best_bid: Option<Decimal>,
    pub best_ask: Option<Decimal>,
    pub book_ts_ms: i64,
    pub now_ms: i64,
    pub params: &'a std::collections::HashMap<String, String>,
    /// `(slot, time_left_sec, now_ms)` of the live round, if any.
    pub round: Option<(i64, i64, i64)>,
    /// The largest `time_left_sec` seen this round (the duration seed,
    /// `BkState::note_round`).
    pub round_duration_max_sec: i64,
}

/// The stdlib default thesis-death verdict: `Some(cause)` = the entry thesis
/// of a held position is DEAD this tick, `None` = alive. Pure over its inputs.
///
/// The three declared reverse conditions (issue #961), in audit order:
///
/// 1. `stale` (论点依赖字段消失/超时): the held token's BOOK is gone, carries
///    no price on either side, or its quote is older than `stale_ms`. The
///    thesis depends on a live two-sided market naming prices; when the
///    market stops quoting, the thesis has nothing left to stand on.
/// 2. `reversal` (盘口瞬时反转): the adverse move of the held token's own
///    price off `entry_price` reached the flat band `reversal_pct`. A long
///    position (either leg) loses when ITS OWN token's bid falls — for a
///    `down` holding the held token's falling bid IS the market moving
///    against the down thesis, so one formula covers both directions
///    ("bid/ask 与持仓方向背离" reads through the held leg's own book).
/// 3. `time_weighted` (轮次时间加权越界): with `reversal_pct_tight` > 0 the
///    death band tightens LINEARLY from `reversal_pct` at round start to
///    `reversal_pct_tight` as the round drains (the same time-weighting
///    lua_momentum's `tighten()` applies to its exit bands — binary pricing
///    converges to {0,1}, so a band sized for the full round is mispriced
///    late). Fires when the adverse move crosses the TIGHTENED band.
///
/// Fail direction: a corrupt/zero `entry_price` cannot judge a reversal, so
/// conditions 2/3 answer alive (never a forced close on degenerate data);
/// condition 1 still applies (a vanished market kills any thesis). Params
/// that do not parse fall back to the documented defaults — a hot-param typo
/// loosens the guard to its shipped shape, it never disables the check.
pub fn thesis_death_default(f: &ThesisDeathFacts<'_>) -> Option<&'static str> {
    const DEFAULT_STALE_MS: i64 = 30_000;
    let pct = |name: &str, fallback: Decimal| -> Decimal {
        f.params
            .get(name)
            .and_then(|s| Decimal::from_str_exact(s.trim()).ok())
            .filter(|d| *d >= Decimal::ZERO)
            .unwrap_or(fallback)
    };
    // Shipped stdlib defaults: a 25% flat reversal band, the time-weighted
    // tightening OFF (opt-in), a 30s quoting timeout. A package narrows these
    // through its own manifest tunables (they land in the initial params bag).
    let reversal_pct = pct("thesis_death_reversal_pct", Decimal::new(25, 0));
    let tight_pct = pct("thesis_death_reversal_pct_tight", Decimal::ZERO);
    let stale_ms = f
        .params
        .get("thesis_death_stale_ms")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|v| *v >= 0)
        .unwrap_or(DEFAULT_STALE_MS);

    // Condition 1 — fields vanished / timed out. A stale quote past the
    // timeout is a thesis with no living evidence, even before any price
    // judgement; `0` disables the timeout (book-gone / price-gone still fire).
    let quoted = f.best_bid.or(f.best_ask);
    if quoted.is_none() || (stale_ms > 0 && f.now_ms - f.book_ts_ms > stale_ms) {
        return Some("stale");
    }

    // Conditions 2/3 — the reversal bands, judged on the sellable price (the
    // bid when the book has one, else the only side quoted). entry <= 0
    // cannot name an adverse move: alive, per the fail direction above.
    if f.entry_price <= Decimal::ZERO {
        return None;
    }
    let price = f.best_bid.or(f.best_ask)?;
    if price >= f.entry_price {
        return None; // not underwater: no adverse move to judge
    }
    let adverse_pct = (f.entry_price - price) / f.entry_price * Decimal::from(100);
    if adverse_pct >= reversal_pct {
        return Some("reversal");
    }
    // Condition 3 — the time-weighted band. Needs both ends (tight < base) a
    // duration seed and a live round; anything else stays flat (= condition 2
    // already judged it). The fraction clamps to [0,1] so a clock glitch can
    // never widen the band past its base.
    if tight_pct <= Decimal::ZERO || tight_pct >= reversal_pct || f.round_duration_max_sec <= 0 {
        return None;
    }
    let (_, time_left_sec, _) = f.round?;
    let elapsed = (f.round_duration_max_sec - time_left_sec).clamp(0, f.round_duration_max_sec);
    let frac = Decimal::from(elapsed) / Decimal::from(f.round_duration_max_sec);
    let band = reversal_pct - (reversal_pct - tight_pct) * frac;
    if adverse_pct >= band {
        return Some("time_weighted");
    }
    None
}
