//! Dry-mode fill simulation, ported from the Node engine's dry semantics so a
//! DRY run exercises the exact same OME/ledger/risk code path as LIVE.
//!
//!  - Taker fills like a live FOK: it walks the opposing side's resting levels
//!    (best first, no worse than its limit) and fills at the volume-weighted
//!    price; if that side cannot cover the full size, the order is rejected —
//!    all-or-nothing, the same way the venue would kill it
//!  - Maker rests post-only and fills only when the live book crosses the limit
//!    (BUY when best ask <= limit, SELL when best bid >= limit), and then only
//!    up to the size the crossing side actually offers at prices that cross
//!    that limit — a maker cannot trade more than reaches it (issue #183)
//!  - MakerThenTaker rests as maker and is escalated by the service tick after
//!    maker_timeout_ms.
//!
//! Pure functions over the L2 snapshot so they are unit-testable.

use crate::model::{FillPolicy, Side, TrackedOrder};
use rust_decimal::Decimal;

#[derive(Debug, Clone, Default)]
pub struct Book {
    /// (price, size); best-first ordering is enforced at insertion/query.
    pub bids: Vec<(Decimal, Decimal)>,
    pub asks: Vec<(Decimal, Decimal)>,
    /// #462: the epoch ms the snapshot was RECEIVED from the feed — the
    /// `DataEvent::Book`/`TopOfBook` `now_ms`, mirrored alongside the levels
    /// instead of dropped. Every freshness judgement downstream
    /// (`book_age_ms`/`book_is_fresh` and the pricing/escalation gates) reads
    /// THIS, so a feed outage ages the book out of pricing authority instead
    /// of letting a stale quote pass as fresh. `0` = never stamped (synthetic
    /// fixtures): the historical "age unknown counts as fresh" rule applies.
    pub received_ms: i64,
    /// Previous snapshot's best-ask depth for 10x toxic-flow sell-wall surge detection.
    pub prev_best_ask_size: Option<Decimal>,
}

impl Book {
    pub fn best_bid(&self) -> Option<Decimal> {
        self.bids.iter().map(|(p, _)| *p).max()
    }
    pub fn best_ask(&self) -> Option<Decimal> {
        self.asks.iter().map(|(p, _)| *p).min()
    }
    pub fn best_ask_size(&self) -> Option<Decimal> {
        let best = self.best_ask()?;
        let sum: Decimal = self
            .asks
            .iter()
            .filter(|(p, _)| *p == best)
            .map(|(_, s)| *s)
            .sum();
        (sum > Decimal::ZERO).then_some(sum)
    }
    /// Ratio of current best-ask depth to previous snapshot's best-ask depth.
    /// Requires a meaningful prior top-of-book wall (`>= 25` shares) so lifting
    /// a 5-share dust quote onto a normal resting level never triggers a false
    /// toxic-flow ask-surge rejection.
    pub fn ask_surge_ratio(&self) -> Option<Decimal> {
        let prev = self
            .prev_best_ask_size
            .filter(|s| *s >= Decimal::from(10))?;
        let cur = self.best_ask_size()?;
        Some(cur / prev)
    }
    pub fn mid(&self) -> Option<Decimal> {
        match (self.best_bid(), self.best_ask()) {
            (Some(b), Some(a)) if a > Decimal::ZERO => Some((b + a) / Decimal::TWO),
            _ => None,
        }
    }

    /// A resting maker order fills when the opposite side crosses its limit.
    pub fn crosses(&self, order: &TrackedOrder) -> bool {
        match order.side {
            Side::Buy => self.best_ask().map(|a| a <= order.price).unwrap_or(false),
            Side::Sell => self.best_bid().map(|b| b >= order.price).unwrap_or(false),
        }
    }

    /// #862 trade-through: the opposite side has gone strictly THROUGH the
    /// resting price — a buy maker fills only when the best ask is BELOW its
    /// limit, a sell maker only when the best bid is ABOVE it. A touch at the
    /// exact limit is not a fill under this rule (the order may be anywhere in
    /// that price's queue); the market trading through it is the evidence the
    /// quote was actually consumed.
    pub fn trades_through(&self, order: &TrackedOrder) -> bool {
        match order.side {
            Side::Buy => self.best_ask().map(|a| a < order.price).unwrap_or(false),
            Side::Sell => self.best_bid().map(|b| b > order.price).unwrap_or(false),
        }
    }

    /// #862 follow-up: the size a `TradeThrough` fill may take — the depth
    /// resting STRICTLY through `limit`. A level merely AT the limit is the
    /// touch the rule refuses to fill on, so `marketable_depth` (which
    /// retains levels at-or-through) overstates the tradeable volume for
    /// this rule (the acceptance: 50 shares filled against a pierced depth
    /// of 1 because limit-price levels got counted). Sum the same walk with
    /// the strict predicate so the fill's size cap reads exactly the book
    /// the fill decision pierced.
    pub fn strict_trade_through_depth(&self, side: Side, limit: Decimal) -> Decimal {
        match side {
            // A BUY maker trades against asks BELOW its limit.
            Side::Buy => self
                .asks
                .iter()
                .filter(|(p, _)| *p < limit)
                .map(|(_, s)| *s)
                .sum(),
            // A SELL maker trades against bids ABOVE its limit.
            Side::Sell => self
                .bids
                .iter()
                .filter(|(p, _)| *p > limit)
                .map(|(_, s)| *s)
                .sum(),
        }
    }

    /// The two questions [`Book::walk_marketable`] collapses into a single
    /// `None`, asked separately so a refusal can say WHICH one failed (#180):
    /// does any resting level cross `limit` at all, and how much size rests at
    /// or inside it.
    ///
    /// Defined through [`Book::crossing_levels`], the dry matcher's ONE depth
    /// reading (#183), so the refusal describes the walk that just failed
    /// instead of forming a second opinion about it.
    pub fn crossing_depth(&self, side: Side, limit: Decimal) -> (bool, Decimal) {
        let levels = self.crossing_levels(side, limit);
        let any = !levels.is_empty();
        // A level with no size can make the side "cross" without adding
        // anything to take, which is exactly the distinction the caller needs.
        let depth = levels
            .iter()
            .map(|(_, size)| *size)
            .filter(|size| *size > Decimal::ZERO)
            .sum();
        (any, depth)
    }

    /// The resting levels a `side` order priced at `limit` would trade
    /// against, best price first (lowest ask for a BUY, highest bid for a
    /// SELL).
    ///
    /// This is the ONE depth reading of the dry matcher: the taker walk
    /// ([`Book::walk_marketable`]) and the maker partial-fill cap
    /// ([`Book::marketable_depth`]) both start here, so "how much can trade"
    /// cannot drift into two different answers (issue #183).
    fn crossing_levels(&self, side: Side, limit: Decimal) -> Vec<(Decimal, Decimal)> {
        let mut levels = match side {
            Side::Buy => self.asks.clone(),
            Side::Sell => self.bids.clone(),
        };
        levels.sort();
        // Best first, per side: the best ask is the LOWEST ask, the best bid
        // is the HIGHEST bid. Ascending sort only serves the ask side; the bid
        // side must walk down from the top or a deep-but-worse level hides the
        // better ones behind an early `break`.
        if side == Side::Sell {
            levels.reverse();
        }
        // Best-first order makes the crossing levels a PREFIX of the walk, so
        // retaining them is exactly the `break` on the first non-crossing
        // price the walk used to take.
        levels.retain(|(p, _)| match side {
            Side::Buy => *p <= limit,
            Side::Sell => *p >= limit,
        });
        levels
    }

    /// Total resting size on the side a `side` order priced at `limit` would
    /// trade against — the volume that is actually there to be taken.
    ///
    /// A resting maker's fill is capped by this, not by its own `size`: the
    /// book can only trade what reaches the order (issue #183).
    pub fn marketable_depth(&self, side: Side, limit: Decimal) -> Decimal {
        self.crossing_levels(side, limit)
            .iter()
            .map(|(_, s)| *s)
            .sum()
    }

    /// Walk the book as a taker would: consume resting levels, best price
    /// first, while they are no worse than `limit`, until `size` is covered.
    ///
    /// Returns the volume-weighted average fill price and the worst level
    /// touched (the price a live limit request must state to guarantee this
    /// walk), or `None` when the crossing side cannot cover `size` within
    /// `limit` — a live FOK would be killed, so the dry path rejects too.
    pub fn walk_marketable(
        &self,
        side: Side,
        limit: Decimal,
        size: Decimal,
    ) -> Option<(Decimal, Decimal)> {
        if size <= Decimal::ZERO {
            return None;
        }
        let levels = self.crossing_levels(side, limit);
        let mut remaining = size;
        let mut notional = Decimal::ZERO;
        let mut worst: Option<Decimal> = None;
        for (price, level_size) in levels.iter() {
            if *level_size <= Decimal::ZERO {
                continue;
            }
            let take = (*level_size).min(remaining);
            notional += *price * take;
            remaining -= take;
            worst = Some(match worst {
                Some(prev) if side == Side::Buy => prev.max(*price),
                Some(prev) => prev.min(*price),
                None => *price,
            });
            if remaining <= Decimal::ZERO {
                break;
            }
        }
        if remaining > Decimal::ZERO {
            return None;
        }
        let vwap = notional / size;
        Some((vwap, worst?))
    }

    /// Top-`levels` Order-Book Imbalance `OBI = (bid_vol - ask_vol) / (bid_vol + ask_vol)`
    /// in `[-1, +1]`. Returns `None` if `levels == 0` or either side has zero
    /// positive-size liquidity so one-sided synthetic books never fabricate a
    /// spurious `-1.0` / `+1.0` imbalance.
    pub fn top_n_imbalance(&self, levels: usize) -> Option<Decimal> {
        if levels == 0 || self.bids.is_empty() || self.asks.is_empty() {
            return None;
        }
        let mut bids: Vec<(Decimal, Decimal)> = self
            .bids
            .iter()
            .copied()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .collect();
        let mut asks: Vec<(Decimal, Decimal)> = self
            .asks
            .iter()
            .copied()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .collect();
        if bids.is_empty() || asks.is_empty() {
            return None;
        }
        bids.sort_by_key(|b| std::cmp::Reverse(b.0));
        asks.sort_by_key(|a| a.0);
        let bid_vol: Decimal = bids.iter().take(levels).map(|(_, s)| *s).sum();
        let ask_vol: Decimal = asks.iter().take(levels).map(|(_, s)| *s).sum();
        let total = bid_vol + ask_vol;
        if total <= Decimal::ZERO {
            return None;
        }
        Some((bid_vol - ask_vol) / total)
    }

    /// Walk all resting ask levels best-first to estimate the true L2 VWAP
    /// execution price and market impact (`vwap - best_ask`) for a BUY of
    /// `size` shares. Returns `None` when `size <= 0`, the ask side is empty,
    /// or total ask depth cannot cover `size`.
    pub fn buy_sweep_vwap(&self, size: Decimal) -> Option<(Decimal, Decimal)> {
        if size <= Decimal::ZERO {
            return None;
        }
        let best_ask = self.best_ask().filter(|p| *p > Decimal::ZERO)?;
        let mut asks: Vec<(Decimal, Decimal)> = self
            .asks
            .iter()
            .copied()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .collect();
        asks.sort_by_key(|a| a.0);
        let mut remaining = size;
        let mut notional = Decimal::ZERO;
        for (price, level_size) in asks {
            let take = level_size.min(remaining);
            notional += price * take;
            remaining -= take;
            if remaining <= Decimal::ZERO {
                break;
            }
        }
        if remaining > Decimal::ZERO {
            return None;
        }
        let vwap = notional / size;
        Some((vwap, (vwap - best_ask).max(Decimal::ZERO)))
    }

    /// Walk all resting bid levels best-first (highest price down) to estimate
    /// the true L2 VWAP liquidation price and worst bid level touched for a
    /// SELL of `size` shares. Returns `None` when `size <= 0`, the bid side is
    /// empty, or total bid depth cannot cover `size` (fail-closed against
    /// air-pocket liquidation).
    pub fn sell_sweep_vwap(&self, size: Decimal) -> Option<(Decimal, Decimal)> {
        if size <= Decimal::ZERO {
            return None;
        }
        let mut bids: Vec<(Decimal, Decimal)> = self
            .bids
            .iter()
            .copied()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .collect();
        if bids.is_empty() {
            return None;
        }
        bids.sort_by_key(|b| std::cmp::Reverse(b.0));
        let mut remaining = size;
        let mut notional = Decimal::ZERO;
        let mut worst_bid = Decimal::ZERO;
        for (price, level_size) in bids {
            let take = level_size.min(remaining);
            notional += price * take;
            worst_bid = price;
            remaining -= take;
            if remaining <= Decimal::ZERO {
                break;
            }
        }
        if remaining > Decimal::ZERO || worst_bid <= Decimal::ZERO {
            return None;
        }
        Some((notional / size, worst_bid))
    }
}

pub fn rests_on_book(mode: FillPolicy) -> bool {
    matches!(mode, FillPolicy::Maker | FillPolicy::MakerThenTaker)
}

/// #862: how a resting maker order's crossing is judged at fill time.
///
///  - `Touch` (the default) is the historic behaviour: the opposite side
///    REACHING the limit (`Book::crosses`) counts as a fill — optimistic,
///    because a touch says nothing about where this order sat in the queue.
///  - `TradeThrough` (#862) fills only when the market has gone strictly
///    THROUGH the resting price (`Book::trades_through`): a buy maker needs
///    the best ask BELOW its limit, a sell maker the best bid ABOVE it. The
///    hanging quote the market merely touched may well never trade — a replay
///    that pays it for being touched books maker fills live would not have
///    given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MakerFillRule {
    #[default]
    Touch,
    TradeThrough,
}

impl MakerFillRule {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Touch => "touch",
            Self::TradeThrough => "trade-through",
        }
    }
}

/// Tradable price grid on the binary markets (1 tick = 0.01).
fn tick() -> Decimal {
    Decimal::new(1, 2)
}
fn price_min() -> Decimal {
    Decimal::new(1, 2)
}
fn price_max() -> Decimal {
    Decimal::new(99, 2)
}

/// Default for [`FillModel::maker_depth_share_bps`]: take the whole crossing
/// depth. Named so the serde default (used when an older config omits the
/// field) is the same identity value the in-code default carries — a plain
/// `0` would deserialize into "never take anything".
fn default_maker_depth_share_bps() -> u32 {
    10_000
}

/// Fill-realism model for the dry matcher (P-1.2 backtesting).
///
/// The default is the **identity** — no slippage, no latency, always fill — i.e.
/// exactly the behaviour the dry path has always had, so live/dry runs are
/// unaffected. A backtest raises these knobs to price in the friction the venue
/// adds (crossing the spread, queue position, being slow):
///
///  - `taker_slippage_ticks`: taker fills cross N extra ticks (buys pay up, sells
///    give up), clamped to the tradable grid.
///  - `maker_latency_ms`: a resting maker order cannot fill until this long after
///    it was submitted.
///  - `maker_fill_prob_bps`: chance a crossing maker order actually fills. The
///    draw is a hash of the order id, so a given replay is reproducible.
///  - `maker_depth_share_bps`: of the volume the crossing side actually offers
///    ([`Book::marketable_depth`]), how much this maker order gets — its place
///    in the queue behind everyone already resting. `10_000` (default) takes
///    all of it; lower values model being late to the front. The draw is a
///    salted hash of the order id, independent of the `maker_fill_prob_bps`
///    draw, so a replay is still reproducible and the two dials do not move
///    together.
///  - `taker_latency_ms` (#351): a TAKER order reaches the venue this long
///    after its decision, and fills against the book as it stands THEN —
///    never against the decision-time quote. `0` = the historic identity.
///  - `taker_rtt_ms` (#351): the venue's fill report travels back this long,
///    so the ledger/position effects land at `execute_at + taker_rtt_ms`.
///    `0` = effects apply at execution, the historic behaviour.
///
/// The depth cap itself is NOT a dial: a maker fill is always bounded by the
/// crossing depth (issue #183), because that is venue physics rather than
/// friction we choose to price.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillModel {
    pub taker_slippage_ticks: u32,
    pub maker_latency_ms: i64,
    pub maker_fill_prob_bps: u32,
    #[serde(default = "default_maker_depth_share_bps")]
    pub maker_depth_share_bps: u32,
    /// #351: how long a TAKER order takes to reach the venue (ms) — the leg
    /// fills against the book as it stands at `decision_at + taker_latency_ms`,
    /// never against the decision-time quote. `0` = the historic identity
    /// (fill immediately at the current book); the default keeps every existing
    /// replay bit-for-bit until a run raises the dial.
    #[serde(default)]
    pub taker_latency_ms: i64,
    /// #351: how long the venue's fill report takes to travel back (ms) — the
    /// ledger/position effects of a taker fill land at
    /// `execute_at + taker_rtt_ms`. `0` = effects apply at execution, the
    /// historic behaviour.
    #[serde(default)]
    pub taker_rtt_ms: i64,
    /// #862: the rule a resting maker's crossing is judged by — [`MakerFillRule::Touch`]
    /// (the historic reach-the-limit fill) or [`MakerFillRule::TradeThrough`]
    /// (the market must go strictly through the resting price). The default
    /// keeps every existing replay bit-for-bit.
    #[serde(default)]
    pub maker_fill_rule: MakerFillRule,
}

impl Default for FillModel {
    fn default() -> Self {
        Self {
            taker_slippage_ticks: 0,
            maker_latency_ms: 0,
            maker_fill_prob_bps: 10_000,
            maker_depth_share_bps: default_maker_depth_share_bps(),
            taker_latency_ms: 0,
            taker_rtt_ms: 0,
            maker_fill_rule: MakerFillRule::default(),
        }
    }
}

/// The `--fill-model` named presets the replay harness accepts (issue #862).
///
/// A preset is the WHOLE model, not a patch on the individual dials: the CLI
/// applies it over whatever the per-dial flags built, so an operator cannot
/// end up with a half-#862 chimera. `identity` is the historic behaviour and
/// the default when the flag is absent.
pub const FILL_MODEL_PRESET_NAMES: &[&str] = &[
    "identity",
    "l2-delay",
    "l2-strict",
    "live-vps",
    "live-vps-400",
    "live-vpn",
    "l2-delay-1s",
];

/// The named fill model for `--fill-model <name>`; `None` = unknown name.
pub fn fill_model_preset(name: &str) -> Option<FillModel> {
    match name {
        "identity" => Some(FillModel::default()),
        "l2-delay" => Some(FillModel {
            // The taker leg reaches the venue 150 ms late and matches against
            // the mirrored L2 as it stands THEN — the level-by-level FOK walk
            // (`Book::walk_marketable`), never the decision-time quote. A book
            // that no longer crosses or cannot cover the size on arrival is a
            // kill: the walk does not eat a price the market already passed
            // through. The report books another 150 ms later (`taker_rtt_ms`).
            taker_latency_ms: 150,
            taker_rtt_ms: 150,
            // No slippage overlay on top of the walk: the walk already crosses
            // the spread (its VWAP is the walked levels' own prices), and a
            // tick overlay would bill the spread twice.
            taker_slippage_ticks: 0,
            // A maker fills only when the market trades through its price.
            maker_fill_rule: MakerFillRule::TradeThrough,
            ..FillModel::default()
        }),
        "l2-strict" | "live-vps" => Some(FillModel {
            // ~300ms round-trip Hong Kong VPS profile: 150ms order travel +
            // 150ms report return, resting maker activation delay 150ms,
            // strict trade-through rule, and 35% queue depth share.
            taker_latency_ms: 150,
            taker_rtt_ms: 150,
            taker_slippage_ticks: 0,
            maker_latency_ms: 150,
            maker_depth_share_bps: 3_500,
            maker_fill_rule: MakerFillRule::TradeThrough,
            ..FillModel::default()
        }),
        "live-vps-400" => Some(FillModel {
            // 400ms stress-test VPS profile: 200ms one-way + 200ms return.
            taker_latency_ms: 200,
            taker_rtt_ms: 200,
            taker_slippage_ticks: 0,
            maker_latency_ms: 200,
            maker_depth_share_bps: 3_500,
            maker_fill_rule: MakerFillRule::TradeThrough,
            ..FillModel::default()
        }),
        "live-vpn" => Some(FillModel {
            // ~1000ms local VPN profile: 500ms one-way + 500ms return.
            taker_latency_ms: 500,
            taker_rtt_ms: 500,
            taker_slippage_ticks: 0,
            maker_latency_ms: 500,
            maker_depth_share_bps: 3_500,
            maker_fill_rule: MakerFillRule::TradeThrough,
            ..FillModel::default()
        }),
        "l2-delay-1s" => Some(FillModel {
            // Worst-case 1,000ms one-way execution latency stress profile
            // (1,000ms order travel + 1,000ms report return, 1,000ms maker
            // arrival delay, strict trade-through, 35% queue depth share).
            taker_latency_ms: 1_000,
            taker_rtt_ms: 1_000,
            taker_slippage_ticks: 0,
            maker_latency_ms: 1_000,
            maker_depth_share_bps: 3_500,
            maker_fill_rule: MakerFillRule::TradeThrough,
            ..FillModel::default()
        }),
        _ => None,
    }
}

impl FillModel {
    /// Derive a realistic DRY fill model from a measured round-trip latency to
    /// the venue (in ms), splitting RTT evenly across request/report flight and
    /// enabling `TradeThrough` + 35% resting queue depth share.
    pub fn from_measured_rtt_ms(rtt_ms: i64) -> Self {
        let clamped = rtt_ms.clamp(100, 3_000);
        let one_way = clamped / 2;
        let ret = clamped - one_way;
        Self {
            taker_latency_ms: one_way,
            taker_rtt_ms: ret,
            taker_slippage_ticks: 0,
            maker_latency_ms: one_way,
            maker_depth_share_bps: 3_500,
            maker_fill_rule: MakerFillRule::TradeThrough,
            ..Self::default()
        }
    }
    /// True when no friction dial is engaged (the default).
    ///
    /// Note this is about the DIALS only: the maker depth cap applies whatever
    /// the model says, because it is how the venue works, not a choice.
    pub fn is_identity(&self) -> bool {
        self.taker_slippage_ticks == 0
            && self.maker_latency_ms <= 0
            && self.maker_fill_prob_bps >= 10_000
            && self.maker_depth_share_bps >= 10_000
            && self.taker_latency_ms <= 0
            && self.taker_rtt_ms <= 0
            && self.maker_fill_rule == MakerFillRule::Touch
    }

    /// Price a taker fill would actually get, given the side.
    pub fn apply_slippage(&self, side: Side, price: Decimal) -> Decimal {
        if self.taker_slippage_ticks == 0 {
            return price;
        }
        let slip = tick() * Decimal::from(self.taker_slippage_ticks);
        let p = match side {
            Side::Buy => price + slip,
            Side::Sell => price - slip,
        };
        p.max(price_min()).min(price_max())
    }

    /// Earliest time a maker order may fill.
    pub fn maker_eligible_at_ms(&self, submitted_at_ms: i64) -> i64 {
        submitted_at_ms.saturating_add(self.maker_latency_ms.max(0))
    }

    /// Whether a crossing maker order fills (deterministic per order id).
    pub fn maker_fill_wins(&self, order_id: &str) -> bool {
        if self.maker_fill_prob_bps >= 10_000 {
            return true;
        }
        if self.maker_fill_prob_bps == 0 {
            return false;
        }
        draw(order_id) % 10_000 < self.maker_fill_prob_bps
    }

    /// How much of a crossing maker order actually trades this time.
    ///
    /// `remaining` is what is left of the order; `depth` is
    /// [`Book::marketable_depth`] on the side this order would consume. The cap
    /// is `depth`, never `remaining` alone — a maker fills only against volume
    /// that reaches its limit, so an order larger than the crossing depth is
    /// left partially filled rather than magically whole (issue #183).
    ///
    /// The result is deterministic for a given `(order_id, remaining, depth)`:
    /// the queue share is a salted hash of the order id, so the same replay
    /// always produces the same partial fills.
    pub fn maker_fill_size(&self, order_id: &str, remaining: Decimal, depth: Decimal) -> Decimal {
        if remaining <= Decimal::ZERO || depth <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let reachable =
            blitzkrieg_market_api::unified_execution::floor_binary_shares(remaining.min(depth));
        if reachable <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        if self.maker_depth_share_bps >= 10_000 {
            return reachable;
        }
        if self.maker_depth_share_bps == 0 {
            return Decimal::ZERO;
        }
        // A share in 1..=share_bps, floored to whole binary contract shares.
        let bps = 1 + (draw_salted(order_id, DEPTH_SHARE_SALT) % self.maker_depth_share_bps);
        let raw = (reachable * Decimal::from(bps) / Decimal::from(10_000u32))
            .min(reachable)
            .max(Decimal::ZERO);
        blitzkrieg_market_api::unified_execution::floor_binary_shares(raw)
    }
}

/// Salt for the queue-share draw, so it is statistically independent of the
/// fill-probability draw on the same order id.
const DEPTH_SHARE_SALT: u8 = 0x5d;

/// FNV-1a over the order id → a stable pseudo-random draw.
fn draw(order_id: &str) -> u32 {
    draw_salted(order_id, 0)
}

/// FNV-1a over the order id, mixed with `salt` first: one stable draw per
/// (id, salt) pair, so two dials on the same id do not move together.
fn draw_salted(order_id: &str, salt: u8) -> u32 {
    let mut h: u32 = 0x811c_9dc5 ^ (salt as u32).wrapping_mul(0x9e37_79b9);
    for b in order_id.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rust_decimal_macros::dec;

    fn order(side: Side, price: Decimal, mode: FillPolicy) -> TrackedOrder {
        TrackedOrder {
            order_id: "o".into(),
            internal_key: "k".into(),
            strategy: "s".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            token_id: "t".into(),
            condition_id: "c".into(),
            side,
            mode,
            price,
            size: dec!(10),
            filled_size: Decimal::ZERO,
            avg_fill_price: None,
            status: OrderStatus::Live,
            round_slot: 1,
            submitted_at_ms: 1,
            updated_at_ms: 1,
            decision_at_ms: 1,
            execute_at_ms: 1,
            report_at_ms: 1,
            venue_order_id: None,
            place_uncertain: false,
            escalate_at_ms: None,
            maker_timeout_ms: 0,
            role: OrderRole::Pending,
            account_id: crate::model::default_account_id(),
            venue: String::new(),
            round_duration_sec: 0,
            rejected_reason: None,
            cancel_requested: false,
            probe_attempts: 0,
            terminal_evidence: None,
        }
    }

    #[test]
    fn maker_crosses_on_book_touch() {
        let book = Book {
            bids: vec![(dec!(0.39), dec!(100))],
            asks: vec![(dec!(0.45), dec!(100))],
            ..Default::default()
        };
        assert!(book.crosses(&order(Side::Buy, dec!(0.45), FillPolicy::Maker)));
        assert!(!book.crosses(&order(Side::Buy, dec!(0.44), FillPolicy::Maker)));
        assert!(book.crosses(&order(Side::Sell, dec!(0.39), FillPolicy::Maker)));
        assert!(!book.crosses(&order(Side::Sell, dec!(0.40), FillPolicy::Maker)));
    }

    #[test]
    fn walk_consumes_levels_best_first_on_both_sides() {
        // Multi-level books: the walk must start at the BEST level of each
        // side (lowest ask / highest bid). A bid-side walk that started at the
        // WORST bid would break early on a below-limit level and reject an
        // order a live FOK would happily fill.
        let book = Book {
            bids: vec![(dec!(0.30), dec!(100)), (dec!(0.95), dec!(8))],
            asks: vec![(dec!(0.70), dec!(100)), (dec!(0.35), dec!(4))],
            ..Default::default()
        };
        // SELL walks bids from the top: 8 @ 0.95, then 2 @ 0.30.
        let (vwap, worst) = book
            .walk_marketable(Side::Sell, dec!(0.30), dec!(10))
            .expect("deep-enough bids fill the FOK");
        assert_eq!(
            vwap,
            (dec!(8) * dec!(0.95) + dec!(2) * dec!(0.30)) / dec!(10)
        );
        assert_eq!(worst, dec!(0.30));
        // The 0.95 level alone cannot cover 10 shares — the walk stays None
        // even though a live FOK at that limit would only have touched it.
        assert!(
            book.walk_marketable(Side::Sell, dec!(0.95), dec!(10))
                .is_none()
        );
        // BUY side walks asks from the bottom: 4 @ 0.35, then 6 @ 0.70.
        let (vwap3, worst3) = book
            .walk_marketable(Side::Buy, dec!(0.70), dec!(10))
            .expect("deep-enough asks fill the FOK");
        assert_eq!(
            vwap3,
            (dec!(4) * dec!(0.35) + dec!(6) * dec!(0.70)) / dec!(10)
        );
        assert_eq!(worst3, dec!(0.70));
    }

    #[test]
    fn walk_marketable_worst_tracks_only_consumed_levels_not_unreached_tail_asks() {
        // Live incident regression: when an opposite book has deep asks at $0.05
        // AND a resting tail ask at $0.99, walking 10 shares with limit 0.99 must
        // return worst = 0.05 (the last level actually consumed), NEVER 0.99.
        let book = Book {
            bids: vec![(dec!(0.95), dec!(500)), (dec!(0.01), dec!(500))],
            asks: vec![(dec!(0.05), dec!(500)), (dec!(0.99), dec!(500))],
            ..Default::default()
        };
        let (buy_vwap, buy_worst) = book
            .walk_marketable(Side::Buy, dec!(0.99), dec!(10))
            .expect("10 shares covered by 0.05 ask");
        assert_eq!(buy_vwap, dec!(0.05));
        assert_eq!(
            buy_worst,
            dec!(0.05),
            "unreached 0.99 tail ask must not inflate worst touched ask"
        );

        let (sell_vwap, sell_worst) = book
            .walk_marketable(Side::Sell, dec!(0.01), dec!(10))
            .expect("10 shares covered by 0.95 bid");
        assert_eq!(sell_vwap, dec!(0.95));
        assert_eq!(
            sell_worst,
            dec!(0.95),
            "unreached 0.01 tail bid must not drag down worst touched bid"
        );
    }

    #[test]
    fn crossing_depth_separates_no_crossing_from_not_enough_size() {
        // The two causes `walk_marketable` folds into one `None`, told apart for
        // the refusal message (#180): nothing crosses at all vs a crossing side
        // that is simply too thin for our size.
        let book = Book {
            bids: vec![(dec!(0.30), dec!(2)), (dec!(0.20), dec!(50))],
            asks: vec![(dec!(0.50), dec!(3))],
            ..Default::default()
        };
        // BUY 0.40: no ask at or inside the limit — the quote moved.
        let (crosses, depth) = book.crossing_depth(Side::Buy, dec!(0.40));
        assert!(!crosses);
        assert_eq!(depth, dec!(0));
        assert!(
            book.walk_marketable(Side::Buy, dec!(0.40), dec!(1))
                .is_none()
        );
        // BUY 0.50: it crosses, but only 3 shares rest there — thin book.
        let (crosses, depth) = book.crossing_depth(Side::Buy, dec!(0.50));
        assert!(crosses);
        assert_eq!(depth, dec!(3));
        assert!(
            book.walk_marketable(Side::Buy, dec!(0.50), dec!(5))
                .is_none()
        );
        assert!(
            book.walk_marketable(Side::Buy, dec!(0.50), dec!(3))
                .is_some()
        );
        // SELL 0.25: the 0.30 bid crosses (2 shares) and the 0.20 does not —
        // depth counts only what a walk at that limit could actually take.
        let (crosses, depth) = book.crossing_depth(Side::Sell, dec!(0.25));
        assert!(crosses);
        assert_eq!(depth, dec!(2));
        // An empty book is "nothing crosses", not a panic.
        let empty = Book::default();
        assert_eq!(
            empty.crossing_depth(Side::Buy, dec!(0.50)),
            (false, dec!(0))
        );
    }

    #[test]
    fn marketable_depth_counts_only_the_crossing_levels() {
        let book = Book {
            bids: vec![(dec!(0.30), dec!(100)), (dec!(0.39), dec!(7))],
            received_ms: 0,
            asks: vec![
                (dec!(0.45), dec!(100)),
                (dec!(0.40), dec!(3)),
                (dec!(0.41), dec!(2)),
            ],
            ..Default::default()
        };
        // BUY at 0.41 reaches the 0.40 and 0.41 asks; the 0.45 ask is out of
        // reach and must not inflate the depth.
        assert_eq!(book.marketable_depth(Side::Buy, dec!(0.41)), dec!(5));
        assert_eq!(book.marketable_depth(Side::Buy, dec!(0.45)), dec!(105));
        // SELL at 0.39 reaches only the 0.39 bid.
        assert_eq!(book.marketable_depth(Side::Sell, dec!(0.39)), dec!(7));
        assert_eq!(book.marketable_depth(Side::Sell, dec!(0.30)), dec!(107));
        // Nothing crosses at all.
        assert_eq!(book.marketable_depth(Side::Buy, dec!(0.39)), Decimal::ZERO);
        assert_eq!(book.marketable_depth(Side::Sell, dec!(0.45)), Decimal::ZERO);
    }

    /// Issue #183: the maker cap and the taker walk must read the SAME depth.
    /// Two different answers to "how much can trade" was the defect, so this
    /// pins them to each other rather than to a hard-coded number.
    #[test]
    fn maker_depth_and_taker_walk_agree_on_what_can_trade() {
        let book = Book {
            bids: vec![(dec!(0.55), dec!(4)), (dec!(0.50), dec!(6))],
            asks: vec![(dec!(0.60), dec!(3)), (dec!(0.65), dec!(7))],
            ..Default::default()
        };
        for (side, limit) in [
            (Side::Buy, dec!(0.65)),
            (Side::Buy, dec!(0.60)),
            (Side::Sell, dec!(0.55)),
            (Side::Sell, dec!(0.50)),
        ] {
            let depth = book.marketable_depth(side, limit);
            assert!(depth > Decimal::ZERO, "{side:?} @ {limit}: nothing crosses");
            // Exactly the depth is walkable; one share more is what a live FOK
            // gets killed for.
            assert!(
                book.walk_marketable(side, limit, depth).is_some(),
                "{side:?} @ {limit}: the measured depth {depth} must be walkable"
            );
            assert!(
                book.walk_marketable(side, limit, depth + dec!(0.01))
                    .is_none(),
                "{side:?} @ {limit}: more than the depth {depth} must be unfillable"
            );
        }
    }

    #[test]
    fn maker_fill_is_capped_by_the_crossing_depth_not_the_order_size() {
        let m = FillModel::default();
        // A 10-share maker meets 4 shares of crossing depth: 4 trade, 6 rest.
        assert_eq!(m.maker_fill_size("dry_1", dec!(10), dec!(4)), dec!(4));
        // Depth past the order size changes nothing: the order's own remaining
        // size is still the tighter bound (this is the unchanged behaviour every
        // deep-book case already relied on).
        assert_eq!(m.maker_fill_size("dry_1", dec!(10), dec!(100)), dec!(10));
        // Nothing to take, or nothing left to fill.
        assert_eq!(
            m.maker_fill_size("dry_1", dec!(10), Decimal::ZERO),
            Decimal::ZERO
        );
        assert_eq!(
            m.maker_fill_size("dry_1", Decimal::ZERO, dec!(10)),
            Decimal::ZERO
        );
    }

    #[test]
    fn depth_share_is_deterministic_and_bounded() {
        let half = FillModel {
            maker_depth_share_bps: 5_000,
            ..FillModel::default()
        };
        assert!(!half.is_identity());
        let first = half.maker_fill_size("dry_42", dec!(100), dec!(100));
        assert!(
            first > Decimal::ZERO && first <= dec!(50) && first.fract().is_zero(),
            "a 50% queue share must return a whole integer share inside (0, 50]: {first}"
        );
        // Same order id → the same partial fill, every time (replays are exact).
        for _ in 0..10 {
            assert_eq!(half.maker_fill_size("dry_42", dec!(100), dec!(100)), first);
        }
        // And the draw is not degenerate: the share spreads across ids rather
        // than pinning every order to the same fraction.
        let shares: Vec<Decimal> = (0..200)
            .map(|i| half.maker_fill_size(&format!("dry_{i}"), dec!(100), dec!(100)))
            .collect();
        assert!(
            shares
                .iter()
                .all(|s| *s >= Decimal::ZERO && *s <= dec!(50) && s.fract().is_zero()),
            "every share must be a whole integer inside [0, 50]"
        );
        let positive = shares.iter().filter(|s| **s > Decimal::ZERO).count();
        assert!(
            positive > 180,
            "most draws on 100 shares fill >= 1 share ({positive}/200)"
        );
        let below_max = shares.iter().filter(|s| **s < dec!(50)).count();
        assert!(
            below_max > 150,
            "the share must vary with the id, not sit at its ceiling ({below_max}/200 below max)"
        );

        // A zero share never fills; the ceiling share takes everything reachable
        // and is the identity.
        let none = FillModel {
            maker_depth_share_bps: 0,
            ..FillModel::default()
        };
        assert_eq!(
            none.maker_fill_size("dry_1", dec!(10), dec!(10)),
            Decimal::ZERO
        );
        assert!(!none.is_identity());
        let all = FillModel::default();
        assert_eq!(all.maker_fill_size("dry_1", dec!(10), dec!(10)), dec!(10));
        assert!(all.is_identity());
    }

    /// Replay reproducibility is a hard requirement: the partial size for
    /// an order id is a fixed whole-share number.
    #[test]
    fn depth_share_hash_is_pinned() {
        let m = FillModel {
            maker_depth_share_bps: 5_000,
            ..FillModel::default()
        };
        let got = m.maker_fill_size("dry_order_7", dec!(100), dec!(100));
        assert_eq!(
            got,
            dec!(3),
            "the queue-share draw changed: every archived dry replay would now fill differently"
        );
        // The share never depends on the probability dial: the two use
        // independent salts over the same id, so a backtest can vary one without
        // silently moving the other.
        let other_prob = FillModel {
            maker_fill_prob_bps: 1,
            ..m
        };
        assert_eq!(
            other_prob.maker_fill_size("dry_order_7", dec!(100), dec!(100)),
            got
        );
    }

    #[test]
    fn maker_fill_size_enforces_whole_integer_shares_on_fractional_depth() {
        let vps = FillModel {
            maker_depth_share_bps: 3_500,
            ..FillModel::default()
        };
        for i in 0..100 {
            let got = vps.maker_fill_size(&format!("ord_{i}"), dec!(25), dec!(17.8934));
            assert!(
                got.fract().is_zero() && got >= Decimal::ZERO && got <= dec!(17),
                "maker fill must be whole integer shares, got {got}"
            );
        }
        // Sub-unit crossing depth always floors to zero (never creates fractional dust).
        let full = FillModel::default();
        assert_eq!(
            full.maker_fill_size("ord_sub", dec!(10), dec!(0.99557568)),
            Decimal::ZERO
        );
        assert_eq!(
            full.maker_fill_size("ord_frac", dec!(10), dec!(7.89)),
            dec!(7)
        );
    }

    #[test]
    fn mode_classification() {
        assert!(FillPolicy::Taker.immediate());
        assert!(!FillPolicy::Maker.immediate());
        assert_eq!(FillPolicy::Taker.venue_order_type(), OrderType::Fok);
        assert!(FillPolicy::Maker.post_only());
        assert_eq!(
            FillPolicy::MakerThenTaker.venue_order_type(),
            OrderType::Gtc
        );
        assert!(rests_on_book(FillPolicy::MakerThenTaker));
        assert!(!rests_on_book(FillPolicy::Taker));
    }

    #[test]
    fn fill_model_default_is_the_identity() {
        let m = FillModel::default();
        assert!(m.is_identity());
        // No slippage: the requested price is the filled price, both sides.
        assert_eq!(m.apply_slippage(Side::Buy, dec!(0.42)), dec!(0.42));
        assert_eq!(m.apply_slippage(Side::Sell, dec!(0.42)), dec!(0.42));
        // No latency: eligible immediately; always fills.
        assert_eq!(m.maker_eligible_at_ms(1_000), 1_000);
        assert!(m.maker_fill_wins("dry_1"));
    }

    #[test]
    fn slippage_worsens_both_sides_and_clamps_to_the_grid() {
        let m = FillModel {
            taker_slippage_ticks: 2,
            maker_latency_ms: 0,
            maker_fill_prob_bps: 10_000,
            maker_depth_share_bps: 10_000,
            taker_latency_ms: 0,
            taker_rtt_ms: 0,
            maker_fill_rule: MakerFillRule::Touch,
        };
        assert_eq!(m.apply_slippage(Side::Buy, dec!(0.42)), dec!(0.44));
        assert_eq!(m.apply_slippage(Side::Sell, dec!(0.42)), dec!(0.40));
        // Clamped: a 5-tick slip cannot push the price off the tradable grid.
        let wide = FillModel {
            taker_slippage_ticks: 5,
            ..Default::default()
        };
        assert_eq!(wide.apply_slippage(Side::Buy, dec!(0.99)), dec!(0.99));
        assert_eq!(wide.apply_slippage(Side::Sell, dec!(0.01)), dec!(0.01));
    }

    #[test]
    fn latency_delays_maker_eligibility() {
        let m = FillModel {
            maker_latency_ms: 250,
            ..Default::default()
        };
        assert_eq!(m.maker_eligible_at_ms(10_000), 10_250);
        assert!(!m.is_identity());
    }

    #[test]
    fn fill_probability_is_deterministic_and_bounded() {
        let never = FillModel {
            maker_fill_prob_bps: 0,
            ..Default::default()
        };
        assert!(!never.maker_fill_wins("dry_1"));
        assert!(!never.maker_fill_wins("dry_2"));

        let always = FillModel {
            maker_fill_prob_bps: 10_000,
            ..Default::default()
        };
        assert!(always.maker_fill_wins("dry_1"));

        let half = FillModel {
            maker_fill_prob_bps: 5_000,
            ..Default::default()
        };
        // Same order id → same verdict on every call (replays are reproducible).
        let first = half.maker_fill_wins("dry_42");
        for _ in 0..10 {
            assert_eq!(half.maker_fill_wins("dry_42"), first);
        }
        // And the draw is not degenerate: over many ids roughly half win.
        let wins = (0..400)
            .filter(|i| half.maker_fill_wins(&format!("dry_{i}")))
            .count();
        assert!(
            (120..=280).contains(&wins),
            "expected ~50% wins, got {wins}/400"
        );
    }

    // ── #862 · maker trade-through ─────────────────────────────────────────

    #[test]
    fn trades_through_is_strict_on_both_sides() {
        // A BUY maker resting at 0.40: an ask AT 0.40 is a touch (no fill
        // under the rule); an ask BELOW 0.40 is the market trading through.
        let book = Book {
            bids: vec![(dec!(0.38), dec!(100))],
            asks: vec![(dec!(0.40), dec!(100))],
            ..Default::default()
        };
        assert!(!book.trades_through(&order(Side::Buy, dec!(0.40), FillPolicy::Maker)));
        assert!(
            book.crosses(&order(Side::Buy, dec!(0.40), FillPolicy::Maker)),
            "the touch the trade-through rule refuses is exactly what Touch fills"
        );
        let pierced = Book {
            bids: vec![(dec!(0.38), dec!(100))],
            asks: vec![(dec!(0.39), dec!(100))],
            ..Default::default()
        };
        assert!(pierced.trades_through(&order(Side::Buy, dec!(0.40), FillPolicy::Maker)));
        // A SELL maker resting at 0.42: a bid AT 0.42 is a touch; ABOVE it
        // is the trade-through.
        let sell_book = Book {
            bids: vec![(dec!(0.42), dec!(100))],
            asks: vec![],
            ..Default::default()
        };
        assert!(!sell_book.trades_through(&order(Side::Sell, dec!(0.42), FillPolicy::Maker)));
        let sell_pierced = Book {
            bids: vec![(dec!(0.43), dec!(100))],
            asks: vec![],
            ..Default::default()
        };
        assert!(sell_pierced.trades_through(&order(Side::Sell, dec!(0.42), FillPolicy::Maker)));
        // An empty book never trades through anything.
        let empty = Book::default();
        assert!(!empty.trades_through(&order(Side::Buy, dec!(0.40), FillPolicy::Maker)));
        assert!(!empty.trades_through(&order(Side::Sell, dec!(0.40), FillPolicy::Maker)));
    }

    #[test]
    fn strict_trade_through_depth_excludes_the_touched_price() {
        // #862 follow-up: a BUY maker resting at 0.40 with asks 0.39 (strictly
        // through, 1 share) and 0.40 (the touch, 49 shares) — the volume the
        // fill may take is the PIERCED depth (1), not the at-or-through 50
        // the acceptance saw fill.
        let book = Book {
            bids: vec![(dec!(0.38), dec!(100))],
            asks: vec![(dec!(0.40), dec!(49)), (dec!(0.39), dec!(1))],
            ..Default::default()
        };
        assert_eq!(
            book.marketable_depth(Side::Buy, dec!(0.40)),
            dec!(50),
            "the at-or-through reading is the old overstatement"
        );
        assert_eq!(
            book.strict_trade_through_depth(Side::Buy, dec!(0.40)),
            dec!(1)
        );
        // SELL symmetry: a maker resting at 0.42, bids 0.43 (strictly
        // through, 5) and 0.42 (touch, 95) — pierced depth is 5.
        let sell_book = Book {
            bids: vec![(dec!(0.42), dec!(95)), (dec!(0.43), dec!(5))],
            asks: vec![],
            ..Default::default()
        };
        assert_eq!(
            sell_book.strict_trade_through_depth(Side::Sell, dec!(0.42)),
            dec!(5)
        );
        // A book that only carries the touch has NOTHING to fill against.
        let touch_only = Book {
            bids: vec![(dec!(0.38), dec!(100))],
            asks: vec![(dec!(0.40), dec!(49))],
            ..Default::default()
        };
        assert_eq!(
            touch_only.strict_trade_through_depth(Side::Buy, dec!(0.40)),
            dec!(0),
            "a touch is not a fill under TradeThrough; its size is not tradeable"
        );
        // Rates above the limit never trade against it either way.
        let empty = Book::default();
        assert_eq!(
            empty.strict_trade_through_depth(Side::Buy, dec!(0.40)),
            dec!(0)
        );
    }

    #[test]
    fn fill_model_presets_are_whole_models() {
        // identity IS the default, bit-for-bit.
        assert_eq!(fill_model_preset("identity"), Some(FillModel::default()));
        assert!(fill_model_preset("identity").unwrap().is_identity());
        // l2-delay: the #862 execution model — 150 ms taker travel both ways
        // and the trade-through maker rule; everything else identity.
        let m = fill_model_preset("l2-delay").expect("l2-delay is a known preset");
        assert!(!m.is_identity());
        assert_eq!(m.taker_latency_ms, 150);
        assert_eq!(m.taker_rtt_ms, 150);
        assert_eq!(
            m.taker_slippage_ticks, 0,
            "the walk already crosses the spread (#879)"
        );
        assert_eq!(m.maker_fill_rule, MakerFillRule::TradeThrough);
        assert_eq!(m.maker_latency_ms, 0);
        assert_eq!(m.maker_fill_prob_bps, 10_000);
        // Unknown names refuse (the CLI turns them away at parse time).
        assert_eq!(fill_model_preset("slippy"), None);
        assert_eq!(fill_model_preset(""), None);

        // Live-aligned presets and measured-RTT builder.
        let vps = fill_model_preset("live-vps").expect("live-vps preset");
        assert_eq!(vps.taker_latency_ms, 150);
        assert_eq!(vps.taker_rtt_ms, 150);
        assert_eq!(vps.maker_latency_ms, 150);
        assert_eq!(vps.maker_depth_share_bps, 3_500);
        assert_eq!(vps.maker_fill_rule, MakerFillRule::TradeThrough);

        let vps400 = fill_model_preset("live-vps-400").expect("live-vps-400 preset");
        assert_eq!(vps400.taker_latency_ms, 200);
        assert_eq!(vps400.taker_rtt_ms, 200);

        let vpn = fill_model_preset("live-vpn").expect("live-vpn preset");
        assert_eq!(vpn.taker_latency_ms, 500);
        assert_eq!(vpn.taker_rtt_ms, 500);

        let delay1s = fill_model_preset("l2-delay-1s").expect("l2-delay-1s preset");
        assert_eq!(delay1s.taker_latency_ms, 1_000);
        assert_eq!(delay1s.taker_rtt_ms, 1_000);
        assert_eq!(delay1s.maker_latency_ms, 1_000);
        assert_eq!(delay1s.maker_depth_share_bps, 3_500);
        assert_eq!(delay1s.maker_fill_rule, MakerFillRule::TradeThrough);

        let measured = FillModel::from_measured_rtt_ms(320);
        assert_eq!(measured.taker_latency_ms, 160);
        assert_eq!(measured.taker_rtt_ms, 160);
        assert_eq!(measured.maker_latency_ms, 160);
        assert_eq!(measured.maker_fill_rule, MakerFillRule::TradeThrough);
        assert_eq!(FillModel::from_measured_rtt_ms(10).taker_latency_ms, 50);
        assert_eq!(
            FillModel::from_measured_rtt_ms(9_000).taker_latency_ms,
            1_500
        );
    }

    /// An old config/fixture that predates the field deserializes as Touch —
    /// every archived run keeps its exact economics (serde default, not a
    /// silent model change).
    #[test]
    fn maker_fill_rule_defaults_to_touch_when_absent() {
        let json = r#"{
            "takerSlippageTicks": 0,
            "makerLatencyMs": 0,
            "makerFillProbBps": 10000,
            "makerDepthShareBps": 10000,
            "takerLatencyMs": 0,
            "takerRttMs": 0
        }"#;
        let m: FillModel = serde_json::from_str(json).expect("a pre-#862 model loads");
        assert_eq!(m.maker_fill_rule, MakerFillRule::Touch);
        assert!(m.is_identity());
        // And the new field round-trips under its camelCase name.
        let m2 = fill_model_preset("l2-delay").unwrap();
        let back: FillModel = serde_json::to_value(m2)
            .map(|v| serde_json::from_value(v).unwrap())
            .unwrap();
        assert_eq!(back.maker_fill_rule, MakerFillRule::TradeThrough);
    }

    #[test]
    fn top_n_imbalance_measures_top_levels_and_returns_none_on_one_sided_book() {
        let one_sided = Book {
            bids: vec![],
            asks: vec![(dec!(0.50), dec!(100))],
            ..Default::default()
        };
        assert_eq!(one_sided.top_n_imbalance(3), None);
        assert_eq!(one_sided.top_n_imbalance(0), None);

        // Unsorted multi-level book: top 2 bids = 0.50(30) + 0.49(10) = 40;
        // top 2 asks = 0.51(60) + 0.52(100) = 160 (deep level 0.55(999) ignored).
        let book = Book {
            bids: vec![
                (dec!(0.40), dec!(500)),
                (dec!(0.50), dec!(30)),
                (dec!(0.49), dec!(10)),
            ],
            asks: vec![
                (dec!(0.55), dec!(999)),
                (dec!(0.51), dec!(60)),
                (dec!(0.52), dec!(100)),
            ],
            ..Default::default()
        };
        // OBI = (40 - 160) / (40 + 160) = -120 / 200 = -0.60
        assert_eq!(book.top_n_imbalance(2), Some(dec!(-0.6)));
    }

    #[test]
    fn buy_sweep_vwap_computes_exact_l2_impact_and_rejects_insufficient_depth() {
        let book = Book {
            bids: vec![(dec!(0.86), dec!(100))],
            asks: vec![(dec!(0.92), dec!(20)), (dec!(0.88), dec!(4))],
            ..Default::default()
        };
        // 4 @ 0.88 + 6 @ 0.92 = 9.04 / 10 = 0.904; impact = 0.904 - 0.88 = 0.024
        let (vwap, impact) = book
            .buy_sweep_vwap(dec!(10))
            .expect("total ask depth 24 covers 10 shares");
        assert_eq!(vwap, dec!(0.904));
        assert_eq!(impact, dec!(0.024));

        // Top-of-book covers 4 shares cleanly -> zero market impact.
        let (vwap_top, impact_top) = book
            .buy_sweep_vwap(dec!(4))
            .expect("top ask covers 4 shares");
        assert_eq!(vwap_top, dec!(0.88));
        assert_eq!(impact_top, Decimal::ZERO);

        // Request exceeding total book depth (25 > 24) returns None.
        assert_eq!(book.buy_sweep_vwap(dec!(25)), None);
        assert_eq!(book.buy_sweep_vwap(Decimal::ZERO), None);
    }

    #[test]
    fn sell_sweep_vwap_walks_l2_bid_depth_and_rejects_insufficient_depth() {
        let book = Book {
            bids: vec![(dec!(0.78), dec!(20)), (dec!(0.82), dec!(4))],
            asks: vec![(dec!(0.85), dec!(50))],
            ..Default::default()
        };
        // 4 @ 0.82 + 6 @ 0.78 = 7.96 / 10 = 0.796; worst_bid touched = 0.78
        let (vwap, worst) = book
            .sell_sweep_vwap(dec!(10))
            .expect("total bid depth 24 covers 10 shares");
        assert_eq!(vwap, dec!(0.796));
        assert_eq!(worst, dec!(0.78));

        // Top bid covers 4 shares cleanly.
        let (vwap_top, worst_top) = book
            .sell_sweep_vwap(dec!(4))
            .expect("top bid covers 4 shares");
        assert_eq!(vwap_top, dec!(0.82));
        assert_eq!(worst_top, dec!(0.82));

        // Thin bid book (25 > 24) or non-positive size fails closed.
        assert_eq!(book.sell_sweep_vwap(dec!(25)), None);
        assert_eq!(book.sell_sweep_vwap(Decimal::ZERO), None);
        assert_eq!(Book::default().sell_sweep_vwap(dec!(1)), None);
    }
}
