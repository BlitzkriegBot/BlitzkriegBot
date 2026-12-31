//! Native Rust dual-track implementations for the 2 specialist strategies:
//! - `elevated_vol_breakout_maker` (uses `on_book` for 500ms mid history)
//! - `mined_panic_flight_winner_g1_1` (exact `Decimal` BPS comparison path)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use super::common::*;
use crate::model::OrderbookSnapshot;
use crate::signal::TradeSignal;
use crate::strategies::{EngineStrategy, GateExemptions, StrategyCtx, StrategyExitIntent};

// ── elevated_vol_breakout_maker ──────────────────────────────────────────────

struct ElevatedVolParams {
    min_px: f64,
    max_px: f64,
    min_tl: i64,
    max_tl: i64,
    max_spread: f64,
    min_ask_depth: f64,
    max_entries: i64,
}

impl ElevatedVolParams {
    fn from_bag(p: &ParamBag) -> Self {
        Self {
            min_px: p.num("min_px", 0.80),
            max_px: p.num("max_px", 0.88),
            min_tl: p.int_floor("min_time_left", 60),
            max_tl: p.int_floor("max_time_left", 230),
            max_spread: p.num("max_spread", 0.045),
            min_ask_depth: p.num("min_ask_depth", 200.0),
            max_entries: p.int_floor("max_entries_per_round", 1),
        }
    }
}

pub struct NativeElevatedVolBreakoutMaker {
    name: String,
    account_id: String,
    holds_to_settlement: bool,
    entry_maker: bool,
    atomic_batch: bool,
    trailing_exit: Option<bool>,
    gate_exemptions: GateExemptions,
    params: ParamBag,
    cached_params: ElevatedVolParams,
    spot_feed: SpotFeed,
    spot_hist: SpotHistory,
    mid_hist: TokMidHistory,
    round_entries: HashMap<String, i64>,
    slot_seen: Option<i64>,
    exits: Vec<StrategyExitIntent>,
    rejects: BTreeMap<String, u64>,
    cached_assets_csv: String,
    cached_filter: AssetFilter,
}

impl NativeElevatedVolBreakoutMaker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        account_id: String,
        holds_to_settlement: bool,
        entry_maker: bool,
        atomic_batch: bool,
        trailing_exit: Option<bool>,
        gate_exemptions: GateExemptions,
        defaults: HashMap<String, String>,
        string_names: Vec<String>,
        knob_specs: Vec<strategy_logic::params::KnobSpec>,
    ) -> Self {
        let params = ParamBag::new(defaults, string_names).with_knob_specs(knob_specs);
        let cached_params = ElevatedVolParams::from_bag(&params);
        let default_csv = params.str_or("assets", "ALL").to_string();
        let cached_filter = AssetFilter::from_csv(&default_csv, false);
        Self {
            name,
            account_id,
            holds_to_settlement,
            entry_maker,
            atomic_batch,
            trailing_exit,
            gate_exemptions,
            params,
            cached_params,
            spot_feed: SpotFeed::default(),
            spot_hist: SpotHistory::default(),
            mid_hist: TokMidHistory::default(),
            round_entries: HashMap::new(),
            slot_seen: None,
            exits: Vec::new(),
            rejects: BTreeMap::new(),
            cached_assets_csv: default_csv,
            cached_filter,
        }
    }

    fn reset_slot(&mut self, slot: i64) {
        if self.slot_seen != Some(slot) {
            self.slot_seen = Some(slot);
            self.mid_hist.clear();
            self.spot_hist.reset_round();
            self.round_entries.clear();
        }
    }
}

impl EngineStrategy for NativeElevatedVolBreakoutMaker {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_scripted(&self) -> bool {
        true
    }

    fn needs_shared_tick_view(&self) -> bool {
        false
    }

    fn needs_on_book(&self) -> bool {
        true
    }

    fn needs_on_spot(&self) -> bool {
        false
    }

    fn needs_full_on_book_snapshot(&self) -> bool {
        false
    }

    fn may_emit_breaks(&self) -> bool {
        false
    }

    fn on_book(&mut self, token_id: &str, snap: &OrderbookSnapshot, now_ms: i64) {
        let mid = snap.mid_price.to_f64().unwrap_or(0.0);
        let t = if snap.timestamp > 0 {
            snap.timestamp
        } else {
            now_ms
        };
        if mid > 0.0 && t > 0 {
            self.mid_hist.record_on_book(token_id, mid, t);
        }
    }

    fn on_book_mid(&mut self, token_id: &str, mid: Decimal, now_ms: i64) {
        let mid_f = mid.to_f64().unwrap_or(0.0);
        if mid_f > 0.0 && now_ms > 0 {
            self.mid_hist.record_on_book(token_id, mid_f, now_ms);
        }
    }

    fn on_round(&mut self, slot: i64, _time_left_sec: i64, _now_ms: i64) {
        self.reset_slot(slot);
    }

    fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        self.spot_feed.on_spot(asset, price, now_ms);
    }

    fn set_spot_freshness_max_ms(&mut self, max_ms: Option<i64>) {
        self.spot_feed.set_freshness_max_ms(max_ms);
    }

    fn gate_exemptions(&self) -> GateExemptions {
        self.gate_exemptions
    }

    fn holds_to_settlement(&self) -> bool {
        self.holds_to_settlement
    }

    fn reads_wall_clock(&self) -> bool {
        false
    }

    fn input_revision(&self) -> u64 {
        self.params.input_revision()
    }

    fn wants_trailing_exit(&self) -> Option<bool> {
        self.trailing_exit
    }

    fn entry_maker(&self) -> bool {
        self.entry_maker
    }

    fn atomic_batch(&self) -> bool {
        self.atomic_batch
    }

    fn take_exit_intents(&mut self) -> Vec<StrategyExitIntent> {
        std::mem::take(&mut self.exits)
    }

    fn reject_counts(&self) -> BTreeMap<String, u64> {
        self.rejects.clone()
    }

    fn set_hot_params(&mut self, registry: Option<Arc<crate::registry::ParamRegistry>>) {
        self.params
            .set_hot_params(registry.as_ref().and_then(|r| r.handle_for(&self.name)));
    }

    fn set_string_params(&mut self, overrides: &[(String, String)]) {
        self.params.set_string_params(overrides);
    }

    fn string_tunable_names(&self) -> Vec<String> {
        self.params.string_tunable_names()
    }

    fn evolvable_knobs(&self) -> Vec<strategy_logic::params::KnobSpec> {
        self.params.evolvable_knobs()
    }

    fn instance_account(&self) -> String {
        self.account_id.clone()
    }

    fn find_candidates(&mut self, ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
        let now_ms = ctx.now_ms();
        self.reset_slot(ctx.round_slot());
        if self.params.sync() {
            self.cached_params = ElevatedVolParams::from_bag(&self.params);
            let csv = self.params.str_or("assets", "ALL");
            if csv != self.cached_assets_csv {
                self.cached_assets_csv = csv.to_string();
                self.cached_filter = AssetFilter::from_csv(&self.cached_assets_csv, false);
            }
        }
        if now_ms <= 0 {
            return Vec::new();
        }
        let min_px = self.cached_params.min_px;
        let max_px = self.cached_params.max_px;
        let min_tl = self.cached_params.min_tl;
        let max_tl = self.cached_params.max_tl;
        let max_spread = self.cached_params.max_spread;
        let min_ask_depth = self.cached_params.min_ask_depth;
        let max_entries = self.cached_params.max_entries;

        let feed = ctx.spot_feed().unwrap_or(&self.spot_feed);
        let markets = ctx.markets();
        let ret = SpotRetention::AgeNoUpdateTail {
            min_dt_ms: 1000,
            cutoff_ms: 65_000,
        };
        let mut btc_sp: Option<f64> = None;
        for (mi, m) in markets.iter().enumerate() {
            if let Some(sp) = feed.read_raw_or_base(&m.asset, now_ms) {
                self.spot_hist.record(&m.asset, sp, now_ms, ret);
                if m.asset == "BTC" {
                    btc_sp = Some(sp);
                }
            }
            for (is_up, tok) in [
                (true, m.up_token_id.as_str()),
                (false, m.down_token_id.as_str()),
            ] {
                if let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok)
                    && b.fresh
                    && b.mid > 0.0
                {
                    self.mid_hist.record_on_book(tok, b.mid, now_ms);
                }
            }
        }

        let mut out = Vec::new();
        if ctx.time_left_sec() < min_tl || ctx.time_left_sec() > max_tl {
            bump(&mut self.rejects, "tl_window");
        } else {
            let holdings = ctx.held_positions();
            let held_toks: HashSet<&str> = if holdings.is_empty() {
                HashSet::new()
            } else {
                holdings.iter().map(|h| h.token_id.as_str()).collect()
            };
            for (mi, m) in markets.iter().enumerate() {
                let cid = m.condition_id.as_str();
                let used = self.round_entries.get(cid).copied().unwrap_or(0);
                if !self.cached_filter.allows(&m.asset)
                    || used >= max_entries
                    || (!held_toks.is_empty()
                        && (held_toks.contains(m.up_token_id.as_str())
                            || held_toks.contains(m.down_token_id.as_str())))
                {
                    continue;
                }
                let sp = feed.read_raw_or_base(&m.asset, now_ms);
                for (tok, is_up, ds) in [
                    (m.up_token_id.as_str(), true, 1.0),
                    (m.down_token_id.as_str(), false, -1.0),
                ] {
                    let Some(b) =
                        fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                    else {
                        bump(&mut self.rejects, "book_stale");
                        continue;
                    };
                    if !b.has_bid || !b.has_ask || b.mid <= 0.0 {
                        bump(&mut self.rejects, "book_stale");
                    } else if !(b.best_bid >= min_px && b.best_bid <= max_px) {
                        bump(&mut self.rejects, "px_band");
                    } else if b.ask_depth < min_ask_depth {
                        bump(&mut self.rejects, "depth");
                    } else if b.best_ask - b.best_bid < 0.0 || b.best_ask - b.best_bid > max_spread
                    {
                        bump(&mut self.rejects, "spread");
                    } else {
                        let Some(sp_val) = sp else {
                            bump(&mut self.rejects, "no_spot");
                            continue;
                        };
                        let sr5 = self
                            .spot_hist
                            .ret_bps_for_cur(&m.asset, sp_val, now_ms, 5_000)
                            * ds;
                        let sr15 = self
                            .spot_hist
                            .ret_bps_for_cur(&m.asset, sp_val, now_ms, 15_000)
                            * ds;
                        let s_open =
                            self.spot_hist.open_ret_bps(&m.asset, sp_val).unwrap_or(0.0) * ds;
                        let vol60 = self.spot_hist.vol_range_bps_rev3(&m.asset, now_ms, 60_000);
                        let btc_open = btc_sp
                            .and_then(|bs| self.spot_hist.open_ret_bps("BTC", bs))
                            .unwrap_or(0.0)
                            * ds;
                        let btc_ok = m.asset == "BTC" || (btc_sp.is_some() && btc_open >= 2.0);
                        if !(18.0..=120.0).contains(&vol60) {
                            bump(&mut self.rejects, "v3_band");
                        } else if s_open < 8.0 {
                            bump(&mut self.rejects, "sop_band");
                        } else if !(sr15 >= 10.0 && sr5 >= 3.0) {
                            bump(&mut self.rejects, "r30");
                        } else if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if b.best_bid >= 0.02 && b.best_bid < b.best_ask {
                            self.round_entries.insert(cid.to_string(), used + 1);
                            out.push(make_signal(
                                &self.name,
                                &self.account_id,
                                m,
                                is_up,
                                clamped_cent_decimal(b.best_bid),
                                "elevated-vol-breakout",
                            ));
                            break;
                        }
                    }
                }
            }
        }

        // Thesis death scan (matches Lua: td_min_tl = 30, rev <= -10.0 bps).
        let holdings = ctx.held_positions();
        if !holdings.is_empty() && ctx.time_left_sec() >= 30 {
            let slot = ctx.round_slot();
            for h in holdings {
                if !holding_is_active_for_thesis_death(h, markets, slot, now_ms) {
                    continue;
                }
                let Some((asset, ds)) = holding_asset_dir(h, markets) else {
                    continue;
                };
                let Some(sp) = feed.read_raw_or_base(asset, now_ms) else {
                    continue;
                };
                let Some(&op) = self.spot_hist.open.get(asset) else {
                    continue;
                };
                if op > 0.0 && ((sp - op) / op) * 10_000.0 * ds <= -10.0 {
                    self.exits.retain(|e| e.token_id != h.token_id);
                    self.exits
                        .push(make_thesis_death_exit(&self.account_id, &h.token_id));
                }
            }
        }
        out
    }
}

// ── mined_panic_flight_winner_g1_1 ───────────────────────────────────────────

struct MinedPanicParams {
    min_px: Decimal,
    max_px: Decimal,
    min_tl: i64,
    max_tl: i64,
    max_spread: Decimal,
    min_ask_depth: Decimal,
    min_sop: Decimal,
    alt_sop_scale: Decimal,
    btc_align_bps: Decimal,
    retry_cd: i64,
    max_att: i64,
}

impl MinedPanicParams {
    fn from_bag(p: &ParamBag) -> Self {
        Self {
            min_px: p.dec("min_px", Decimal::new(78, 2)),
            max_px: p.dec("max_px", Decimal::new(85, 2)),
            min_tl: p.int_floor("min_time_left", 30),
            max_tl: p.int_floor("max_time_left", 240),
            max_spread: p.dec("max_spread", Decimal::new(45, 3)),
            min_ask_depth: p.dec("min_ask_depth", Decimal::from(200)),
            min_sop: p.dec("min_spot_open_bps", Decimal::from(22)),
            alt_sop_scale: p.dec("alt_sop_scale", Decimal::new(15, 1)),
            btc_align_bps: p.dec("btc_align_bps", Decimal::from(6)),
            retry_cd: p.int_floor("retry_cooldown_ms", 4000),
            max_att: p.int_floor("max_round_attempts", 3),
        }
    }
}

pub struct NativeMinedPanicFlightWinner {
    name: String,
    account_id: String,
    holds_to_settlement: bool,
    entry_maker: bool,
    atomic_batch: bool,
    trailing_exit: Option<bool>,
    gate_exemptions: GateExemptions,
    params: ParamBag,
    cached_params: MinedPanicParams,
    spot_feed: SpotFeed,
    open_spot: HashMap<String, Decimal>,
    round: RoundState,
    exits: Vec<StrategyExitIntent>,
    rejects: BTreeMap<String, u64>,
    cached_assets_csv: String,
    cached_filter: AssetFilter,
}

impl NativeMinedPanicFlightWinner {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        account_id: String,
        holds_to_settlement: bool,
        entry_maker: bool,
        atomic_batch: bool,
        trailing_exit: Option<bool>,
        gate_exemptions: GateExemptions,
        defaults: HashMap<String, String>,
        string_names: Vec<String>,
        knob_specs: Vec<strategy_logic::params::KnobSpec>,
    ) -> Self {
        let params = ParamBag::new(defaults, string_names).with_knob_specs(knob_specs);
        let cached_params = MinedPanicParams::from_bag(&params);
        let default_csv = params.str_or("assets", "ALL").to_string();
        let cached_filter = AssetFilter::from_csv(&default_csv, false);
        Self {
            name,
            account_id,
            holds_to_settlement,
            entry_maker,
            atomic_batch,
            trailing_exit,
            gate_exemptions,
            params,
            cached_params,
            spot_feed: SpotFeed::default(),
            open_spot: HashMap::new(),
            round: RoundState::default(),
            exits: Vec::new(),
            rejects: BTreeMap::new(),
            cached_assets_csv: default_csv,
            cached_filter,
        }
    }

    fn reset_slot(&mut self, slot: i64) {
        if self.round.maybe_reset(slot) {
            self.open_spot.clear();
        }
    }

    #[inline]
    fn bps_ge(sp: Decimal, osp: Decimal, is_up: bool, thresh_bps: Decimal) -> bool {
        let delta = if is_up { sp - osp } else { osp - sp };
        let lhs = delta * Decimal::from(10_000);
        let rhs = thresh_bps * osp;
        lhs >= rhs
    }

    #[inline]
    fn bps_le(sp: Decimal, osp: Decimal, is_up: bool, thresh_bps: Decimal) -> bool {
        let delta = if is_up { sp - osp } else { osp - sp };
        let lhs = delta * Decimal::from(10_000);
        let rhs = thresh_bps * osp;
        lhs <= rhs
    }
}

impl EngineStrategy for NativeMinedPanicFlightWinner {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_scripted(&self) -> bool {
        true
    }

    fn needs_shared_tick_view(&self) -> bool {
        false
    }

    fn needs_on_book(&self) -> bool {
        false
    }

    fn needs_on_spot(&self) -> bool {
        false
    }

    fn may_emit_breaks(&self) -> bool {
        false
    }

    fn on_book(&mut self, _token_id: &str, _snap: &OrderbookSnapshot, _now_ms: i64) {}

    fn on_round(&mut self, slot: i64, _time_left_sec: i64, _now_ms: i64) {
        self.reset_slot(slot);
    }

    fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        self.spot_feed.on_spot(asset, price, now_ms);
    }

    fn set_spot_freshness_max_ms(&mut self, max_ms: Option<i64>) {
        self.spot_feed.set_freshness_max_ms(max_ms);
    }

    fn gate_exemptions(&self) -> GateExemptions {
        self.gate_exemptions
    }

    fn holds_to_settlement(&self) -> bool {
        self.holds_to_settlement
    }

    fn reads_wall_clock(&self) -> bool {
        false
    }

    fn input_revision(&self) -> u64 {
        self.params.input_revision()
    }

    fn wants_trailing_exit(&self) -> Option<bool> {
        self.trailing_exit
    }

    fn entry_maker(&self) -> bool {
        self.entry_maker
    }

    fn atomic_batch(&self) -> bool {
        self.atomic_batch
    }

    fn take_exit_intents(&mut self) -> Vec<StrategyExitIntent> {
        std::mem::take(&mut self.exits)
    }

    fn reject_counts(&self) -> BTreeMap<String, u64> {
        self.rejects.clone()
    }

    fn set_hot_params(&mut self, registry: Option<Arc<crate::registry::ParamRegistry>>) {
        self.params
            .set_hot_params(registry.as_ref().and_then(|r| r.handle_for(&self.name)));
    }

    fn set_string_params(&mut self, overrides: &[(String, String)]) {
        self.params.set_string_params(overrides);
    }

    fn string_tunable_names(&self) -> Vec<String> {
        self.params.string_tunable_names()
    }

    fn evolvable_knobs(&self) -> Vec<strategy_logic::params::KnobSpec> {
        self.params.evolvable_knobs()
    }

    fn instance_account(&self) -> String {
        self.account_id.clone()
    }

    fn find_candidates(&mut self, ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
        let now_ms = ctx.now_ms();
        let slot = ctx.round_slot();
        self.reset_slot(slot);
        if self.params.sync() {
            self.cached_params = MinedPanicParams::from_bag(&self.params);
            let csv = self.params.str_or("assets", "ALL");
            if csv != self.cached_assets_csv {
                self.cached_assets_csv = csv.to_string();
                self.cached_filter = AssetFilter::from_csv(&self.cached_assets_csv, false);
            }
        }
        if now_ms <= 0 {
            return Vec::new();
        }
        let markets = ctx.markets();
        let mut held_map: HashSet<&str> = HashSet::new();
        for h in ctx.held_positions() {
            held_map.insert(h.condition_id.as_str());
            self.round.filled_cond.insert(h.condition_id.clone());
        }

        let min_px = self.cached_params.min_px;
        let max_px = self.cached_params.max_px;
        let min_tl = self.cached_params.min_tl;
        let max_tl = self.cached_params.max_tl;
        let max_spread = self.cached_params.max_spread;
        let min_ask_depth = self.cached_params.min_ask_depth;
        let min_sop = self.cached_params.min_sop;
        let alt_sop_scale = self.cached_params.alt_sop_scale;
        let btc_align_bps = self.cached_params.btc_align_bps;
        let retry_cd = self.cached_params.retry_cd;
        let max_att = self.cached_params.max_att;

        let feed = ctx.spot_feed().unwrap_or(&self.spot_feed);
        let btc_now = feed.read_raw_or_base_dec("BTC", now_ms);
        if let Some(btc_sp) = btc_now
            && !self.open_spot.contains_key("BTC")
        {
            self.open_spot.insert("BTC".to_string(), btc_sp);
        }
        for m in markets {
            let sym = asset_upper_cow(&m.asset);
            if let Some(sp) = feed.read_raw_or_base_dec(sym.as_ref(), now_ms)
                && !self.open_spot.contains_key(sym.as_ref())
            {
                self.open_spot.insert(sym.into_owned(), sp);
            }
        }
        let btc_osp = self.open_spot.get("BTC").copied();

        let tick = Decimal::new(1, 2);
        let late_max_px = Decimal::new(90, 2);
        let min_clamp = Decimal::new(1, 2);
        let max_clamp = Decimal::new(99, 2);

        let mut out = Vec::new();
        for (mi, m) in markets.iter().enumerate() {
            let asset = asset_upper_cow(&m.asset);
            let cid = m.condition_id.as_str();
            if !self.cached_filter.allows(asset.as_ref())
                || self.round.filled_cond.contains(cid)
                || (!held_map.is_empty() && held_map.contains(cid))
                || !self.round.retry_ok(cid, now_ms, max_att, retry_cd)
            {
                continue;
            }
            let (Some(sp), Some(&osp)) = (
                feed.read_raw_or_base_dec(asset.as_ref(), now_ms),
                self.open_spot.get(asset.as_ref()),
            ) else {
                bump(&mut self.rejects, "no_spot");
                continue;
            };
            if osp <= Decimal::ZERO {
                bump(&mut self.rejects, "no_spot");
                continue;
            }
            let (tl_ok, is_late) = if m.expires_at_ms > 0 {
                let m_tl_ms = m.expires_at_ms - now_ms;
                (
                    m_tl_ms >= min_tl * 1000 && m_tl_ms <= max_tl * 1000,
                    m_tl_ms <= 45_000,
                )
            } else {
                let t = ctx.time_left_sec();
                (t >= min_tl && t <= max_tl, t <= 45)
            };
            if !tl_ok {
                bump(&mut self.rejects, "tl_window");
                continue;
            }
            for (tok, is_up) in [
                (m.up_token_id.as_str(), true),
                (m.down_token_id.as_str(), false),
            ] {
                let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                else {
                    bump(&mut self.rejects, "book_stale");
                    continue;
                };
                let (Some(bb), Some(ba)) = (b.best_bid_dec, b.best_ask_dec) else {
                    bump(&mut self.rejects, "depth");
                    continue;
                };
                let ad = b.ask_depth_dec;
                if bb <= Decimal::ZERO || ba < bb || ad < min_ask_depth {
                    bump(&mut self.rejects, "depth");
                    continue;
                }
                let spread = ba - bb;
                let req_sop = if asset == "BTC" {
                    min_sop
                } else {
                    min_sop * alt_sop_scale
                };
                let btc_ok = asset == "BTC"
                    || (btc_now.is_some()
                        && btc_osp.is_some()
                        && btc_osp.unwrap() > Decimal::ZERO
                        && Self::bps_ge(btc_now.unwrap(), btc_osp.unwrap(), is_up, btc_align_bps));
                let ba_minus_tick = ba - tick;
                let maker_px = if ba > bb && ba_minus_tick < bb {
                    ba_minus_tick
                } else {
                    bb
                };
                let eff_max_px = if is_late && max_px < late_max_px {
                    late_max_px
                } else {
                    max_px
                };
                let spread_ok = spread <= max_spread;
                let px_ok = maker_px >= min_px && maker_px <= eff_max_px && ba <= eff_max_px;
                let sop_ok = Self::bps_ge(sp, osp, is_up, req_sop);
                if btc_ok && spread_ok && px_ok && sop_ok {
                    self.round.record_attempt(cid, now_ms);
                    let clamped = maker_px.clamp(min_clamp, max_clamp).round_dp(2);
                    out.push(make_signal(
                        &self.name,
                        &self.account_id,
                        m,
                        is_up,
                        clamped,
                        "mined-panic-flight-winner-g1-1",
                    ));
                    break;
                } else if !btc_ok {
                    bump(&mut self.rejects, "btc_align");
                } else if !spread_ok {
                    bump(&mut self.rejects, "spread");
                } else if !px_ok {
                    bump(&mut self.rejects, "px_band");
                } else {
                    bump(&mut self.rejects, "sop_band");
                }
            }
        }

        // Exact Decimal thesis-death scan (td_min_tl = 30, <= -10 bps).
        let holdings = ctx.held_positions();
        if !holdings.is_empty() && ctx.time_left_sec() >= 30 {
            let td_bps = Decimal::from(-10);
            for h in holdings {
                if !holding_is_active_for_thesis_death(h, markets, slot, now_ms) {
                    continue;
                }
                let Some((raw_asset, ds)) = holding_asset_dir(h, markets) else {
                    continue;
                };
                let asset = asset_upper_cow(raw_asset);
                let is_up = ds > 0.0;
                let Some(sp) = feed.read_raw_or_base_dec(asset.as_ref(), now_ms) else {
                    continue;
                };
                let Some(&osp) = self.open_spot.get(asset.as_ref()) else {
                    continue;
                };
                if osp > Decimal::ZERO && Self::bps_le(sp, osp, is_up, td_bps) {
                    self.exits.retain(|e| e.token_id != h.token_id);
                    self.exits
                        .push(make_thesis_death_exit(&self.account_id, &h.token_id));
                }
            }
        }
        out
    }
}
