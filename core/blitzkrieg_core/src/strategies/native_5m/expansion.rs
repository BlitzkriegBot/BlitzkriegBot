//! Native Rust dual-track implementations for the 4 verified orthogonal 5m
//! expansion strategies:
//! - `late_lockin_5m_taker`
//! - `btc_lead_alt_catchup_5m_taker`
//! - `eth_major_lag_5m_maker`
//! - `mid_bs_discount_5m_maker`

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;

use super::common::*;
use crate::model::{CryptoMarket, OrderbookSnapshot};
use crate::signal::TradeSignal;
use crate::strategies::{EngineStrategy, GateExemptions, StrategyCtx, StrategyExitIntent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionKind {
    LateLockinTaker,
    BtcLeadAltCatchupTaker,
    EthMajorLagMaker,
    MidBsDiscountMaker,
}

impl ExpansionKind {
    pub fn reason(self) -> &'static str {
        match self {
            Self::LateLockinTaker => "late-lockin-5m-taker",
            Self::BtcLeadAltCatchupTaker => "btc-lead-alt-catchup-5m-taker",
            Self::EthMajorLagMaker => "eth-major-lag-5m-maker",
            Self::MidBsDiscountMaker => "mid-bs-discount-5m-maker",
        }
    }

    fn is_maker(self) -> bool {
        matches!(self, Self::EthMajorLagMaker | Self::MidBsDiscountMaker)
    }

    fn exclude_btc(self) -> bool {
        matches!(self, Self::BtcLeadAltCatchupTaker)
    }

    fn use_btc_lead(self) -> bool {
        matches!(self, Self::BtcLeadAltCatchupTaker)
    }

    fn td_check_btc(self) -> bool {
        matches!(self, Self::BtcLeadAltCatchupTaker)
    }

    fn default_assets(self) -> &'static str {
        match self {
            Self::LateLockinTaker => "ALL",
            Self::BtcLeadAltCatchupTaker => "ETH,SOL,XRP,DOGE,BNB,HYPE",
            Self::EthMajorLagMaker => "ETH,BTC,BNB",
            Self::MidBsDiscountMaker => "BTC,ETH,SOL,XRP,DOGE,BNB",
        }
    }

    fn defaults(self) -> ExpansionDefaults {
        match self {
            Self::LateLockinTaker => ExpansionDefaults {
                min_tl: 15,
                max_tl: 105,
                min_sop: 14.0,
                btc_align_bps: 4.0,
                min_btc_sop: 0.0,
                min_btc_r15: -100.0,
                min_r15: 0.0,
                min_r30: -100.0,
                min_r5: -100.0,
                px_min: 0.74,
                px_max: 0.92,
                max_spread: 0.04,
                max_tok_mad: 0.025,
                min_bs_edge: 0.03,
                taker_slip_ticks: 1,
                retry_cd: 3500,
                td_min_tl: 20,
                td_rev_bps: -5.0,
                td_r15_bps: -8.0,
                td_btc_rev_bps: -5.0,
            },
            Self::BtcLeadAltCatchupTaker => ExpansionDefaults {
                min_tl: 40,
                max_tl: 185,
                min_sop: 8.0,
                btc_align_bps: 0.0,
                min_btc_sop: 15.0,
                min_btc_r15: 2.0,
                min_r15: 0.0,
                min_r30: -100.0,
                min_r5: -100.0,
                px_min: 0.82,
                px_max: 0.90,
                max_spread: 0.04,
                max_tok_mad: 0.012,
                min_bs_edge: 0.02,
                taker_slip_ticks: 1,
                retry_cd: 4000,
                td_min_tl: 25,
                td_rev_bps: -6.0,
                td_r15_bps: -100.0,
                td_btc_rev_bps: -6.0,
            },
            Self::EthMajorLagMaker => ExpansionDefaults {
                min_tl: 45,
                max_tl: 180,
                min_sop: 18.0,
                btc_align_bps: 3.0,
                min_btc_sop: 0.0,
                min_btc_r15: -100.0,
                min_r15: 0.0,
                min_r30: -100.0,
                min_r5: -100.0,
                px_min: 0.84,
                px_max: 0.92,
                max_spread: 0.05,
                max_tok_mad: 0.010,
                min_bs_edge: 0.02,
                taker_slip_ticks: 0,
                retry_cd: 4000,
                td_min_tl: 25,
                td_rev_bps: -6.0,
                td_r15_bps: -10.0,
                td_btc_rev_bps: -6.0,
            },
            Self::MidBsDiscountMaker => ExpansionDefaults {
                min_tl: 120,
                max_tl: 280,
                min_sop: 6.0,
                btc_align_bps: 2.0,
                min_btc_sop: 0.0,
                min_btc_r15: -100.0,
                min_r15: 0.0,
                min_r30: -100.0,
                min_r5: -100.0,
                px_min: 0.48,
                px_max: 0.58,
                max_spread: 0.04,
                max_tok_mad: 0.025,
                min_bs_edge: 0.05,
                taker_slip_ticks: 0,
                retry_cd: 3500,
                td_min_tl: 240,
                td_rev_bps: -4.0,
                td_r15_bps: -8.0,
                td_btc_rev_bps: -4.0,
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ExpansionDefaults {
    min_tl: i64,
    max_tl: i64,
    min_sop: f64,
    btc_align_bps: f64,
    min_btc_sop: f64,
    min_btc_r15: f64,
    min_r15: f64,
    min_r30: f64,
    min_r5: f64,
    px_min: f64,
    px_max: f64,
    max_spread: f64,
    max_tok_mad: f64,
    min_bs_edge: f64,
    taker_slip_ticks: i64,
    retry_cd: i64,
    td_min_tl: i64,
    td_rev_bps: f64,
    td_r15_bps: f64,
    td_btc_rev_bps: f64,
}

pub struct NativeExpansion5m {
    name: String,
    kind: ExpansionKind,
    account_id: String,
    holds_to_settlement: bool,
    entry_maker: bool,
    atomic_batch: bool,
    trailing_exit: Option<bool>,
    gate_exemptions: GateExemptions,
    params: ParamBag,
    spot_feed: SpotFeed,
    spot_hist: SpotHistory,
    tok_mid: TokMidHistory,
    round: RoundState,
    exits: Vec<StrategyExitIntent>,
    rejects: BTreeMap<String, u64>,
    cached_assets_csv: String,
    cached_filter: AssetFilter,
}

impl NativeExpansion5m {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        kind: ExpansionKind,
        account_id: String,
        holds_to_settlement: bool,
        entry_maker: bool,
        atomic_batch: bool,
        trailing_exit: Option<bool>,
        gate_exemptions: GateExemptions,
        defaults: std::collections::HashMap<String, String>,
        string_names: Vec<String>,
        knob_specs: Vec<strategy_logic::params::KnobSpec>,
    ) -> Self {
        let params = ParamBag::new(defaults, string_names).with_knob_specs(knob_specs);
        let default_csv = params.str_or("assets", kind.default_assets()).to_string();
        let cached_filter = AssetFilter::from_csv(&default_csv, true);
        Self {
            name,
            kind,
            account_id,
            holds_to_settlement,
            entry_maker,
            atomic_batch,
            trailing_exit,
            gate_exemptions,
            params,
            spot_feed: SpotFeed::default(),
            spot_hist: SpotHistory::default(),
            tok_mid: TokMidHistory::default(),
            round: RoundState::default(),
            exits: Vec::new(),
            rejects: BTreeMap::new(),
            cached_assets_csv: default_csv,
            cached_filter,
        }
    }

    fn reset_slot(&mut self, slot: i64) {
        if self.round.maybe_reset(slot) {
            self.spot_hist.reset_round();
            self.tok_mid.clear();
        }
    }

    fn refresh_filter(&mut self) {
        let csv = self.params.str_or("assets", self.kind.default_assets());
        if csv != self.cached_assets_csv {
            self.cached_assets_csv.clear();
            self.cached_assets_csv.push_str(csv);
            self.cached_filter = AssetFilter::from_csv(&self.cached_assets_csv, true);
        }
    }

    fn record_spots_and_mids(
        &mut self,
        ctx: &StrategyCtx<'_>,
        markets: &[CryptoMarket],
        now_ms: i64,
    ) {
        let feed = ctx.spot_feed().unwrap_or(&self.spot_feed);
        let ret = SpotRetention::CutoffUpdateTail {
            min_dt_ms: 1000,
            cutoff_ms: 190_000,
        };
        if let Some(sp) = feed.read_raw_or_base("BTC", now_ms) {
            self.spot_hist.record("BTC", sp, now_ms, ret);
        }
        for (mi, m) in markets.iter().enumerate() {
            let asset = asset_upper_cow(&m.asset);
            if let Some(sp) = feed.read_raw_or_base(&asset, now_ms) {
                self.spot_hist.record(&asset, sp, now_ms, ret);
            }
            for (is_up, tok) in [
                (true, m.up_token_id.as_str()),
                (false, m.down_token_id.as_str()),
            ] {
                if let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                    && b.has_bid
                    && b.has_ask
                {
                    self.tok_mid
                        .record_cutoff(tok, now_ms, b.best_bid, b.best_ask, 35_000);
                }
            }
        }
    }

    fn eval_thesis_death(&mut self, ctx: &StrategyCtx<'_>) {
        let holdings = ctx.held_positions();
        if holdings.is_empty() {
            return;
        }
        let defs = self.kind.defaults();
        let td_min_tl = self.params.int_round("td_min_tl", defs.td_min_tl);
        let td_rev_bps = self.params.num("td_rev_bps", defs.td_rev_bps);
        let td_r15_bps = self.params.num("td_r15_bps", defs.td_r15_bps);
        let td_btc_rev_bps = self.params.num("td_btc_rev_bps", defs.td_btc_rev_bps);
        if ctx.time_left_sec() < td_min_tl {
            return;
        }
        let now_ms = ctx.now_ms();
        let slot = ctx.round_slot();
        let markets = ctx.markets();
        let btc_sop = self.spot_hist.from_open_bps("BTC");
        for h in holdings {
            if !holding_is_active_for_thesis_death(h, markets, slot, now_ms) {
                continue;
            }
            let Some((raw_asset, dir_sign)) = holding_asset_dir(h, markets) else {
                continue;
            };
            let asset = asset_upper_cow(raw_asset);
            let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                continue;
            };
            let dead = if sop * dir_sign <= td_rev_bps {
                true
            } else if self.kind.td_check_btc() {
                btc_sop.is_some_and(|b| b * dir_sign <= td_btc_rev_bps)
            } else if now_ms > 0 && td_r15_bps > -99.0 {
                self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000) * dir_sign <= td_r15_bps
            } else {
                false
            };
            if dead {
                self.exits.retain(|e| e.token_id != h.token_id);
                self.exits
                    .push(make_thesis_death_exit(&self.account_id, &h.token_id));
            }
        }
    }
}

impl EngineStrategy for NativeExpansion5m {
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
        self.params.sync();
        self.refresh_filter();
        if now_ms <= 0 {
            return Vec::new();
        }
        let markets = ctx.markets();
        let mut held_map: HashSet<&str> = HashSet::new();
        for h in ctx.held_positions() {
            held_map.insert(h.condition_id.as_str());
            self.round.filled_cond.insert(h.condition_id.clone());
        }
        self.record_spots_and_mids(ctx, markets, now_ms);

        let defs = self.kind.defaults();
        let min_tl = self.params.int_round("min_tl", defs.min_tl) as f64;
        let max_tl = self.params.int_round("max_tl", defs.max_tl) as f64;
        let min_sop = self.params.num("min_sop", defs.min_sop);
        let btc_align_bps = self.params.num("btc_align_bps", defs.btc_align_bps);
        let min_btc_sop = self.params.num("min_btc_sop", defs.min_btc_sop);
        let min_btc_r15 = self.params.num("min_btc_r15", defs.min_btc_r15);
        let min_r15 = self.params.num("min_r15", defs.min_r15);
        let min_r30 = self.params.num("min_r30", defs.min_r30);
        let min_r5 = self.params.num("min_r5", defs.min_r5);
        let px_min = self.params.num("px_min", defs.px_min);
        let px_max = self.params.num("px_max", defs.px_max);
        let max_spread = self.params.num("max_spread", defs.max_spread);
        let min_ask_depth = self.params.num("min_ask_depth", 15.0);
        let max_tok_mad = self.params.num("max_tok_mad", defs.max_tok_mad);
        let min_bs_edge = self.params.num("min_bs_edge", defs.min_bs_edge);
        let taker_slip_ticks = self
            .params
            .int_round("taker_slip_ticks", defs.taker_slip_ticks);
        let retry_cd = self.params.int_round("retry_cooldown_ms", defs.retry_cd);
        let max_att = self.params.int_round("max_round_attempts", 3);
        let is_maker = self.kind.is_maker();
        let exclude_btc = self.kind.exclude_btc();
        let use_btc_lead = self.kind.use_btc_lead();

        let btc_sop = self.spot_hist.from_open_bps("BTC");
        let btc_r15 = self.spot_hist.ret_bps_default0("BTC", now_ms, 15_000);
        let mut out = Vec::new();

        for (mi, m) in markets.iter().enumerate() {
            let asset = asset_upper_cow(&m.asset);
            let cid = m.condition_id.as_str();
            if (exclude_btc && asset == "BTC")
                || !self.cached_filter.allows(&asset)
                || self.round.filled_cond.contains(cid)
                || held_map.contains(cid)
                || !self.round.retry_ok(cid, now_ms, max_att, retry_cd)
            {
                continue;
            }
            let m_tl = if m.expires_at_ms > 0 {
                (m.expires_at_ms - now_ms) as f64 / 1000.0
            } else {
                ctx.time_left_sec() as f64
            };
            if m_tl < min_tl || m_tl > max_tl {
                bump(&mut self.rejects, "tl_window");
                continue;
            }
            let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                bump(&mut self.rejects, "no_spot");
                continue;
            };
            if sop.abs() < min_sop {
                bump(&mut self.rejects, "sop_band");
                continue;
            }
            let is_up = sop > 0.0;
            let ds = if is_up { 1.0 } else { -1.0 };
            let btc_ok = if use_btc_lead {
                btc_sop.is_some_and(|b| b * ds >= min_btc_sop) && btc_r15 * ds >= min_btc_r15
            } else if asset != "BTC" {
                btc_sop.is_some_and(|b| b * ds >= btc_align_bps)
            } else {
                true
            };
            if !btc_ok {
                bump(&mut self.rejects, "btc_align");
                continue;
            }
            let r5 = self.spot_hist.ret_bps_default0(&asset, now_ms, 5_000) * ds;
            let r15 = self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000) * ds;
            let r30 = self.spot_hist.ret_bps_default0(&asset, now_ms, 30_000) * ds;
            if r5 < min_r5 || r15 < min_r15 || r30 < min_r30 {
                bump(&mut self.rejects, "momentum");
                continue;
            }
            let tok = if is_up {
                m.up_token_id.as_str()
            } else {
                m.down_token_id.as_str()
            };
            let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh) else {
                bump(&mut self.rejects, "book_stale");
                continue;
            };
            if !b.has_bid || !b.has_ask || b.best_bid <= 0.0 || b.best_ask <= b.best_bid {
                bump(&mut self.rejects, "book_stale");
            } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                bump(&mut self.rejects, "spread");
            } else if b.ask_depth < min_ask_depth {
                bump(&mut self.rejects, "depth");
            } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 2) > max_tok_mad {
                bump(&mut self.rejects, "mad");
            } else {
                let v60 = self.spot_hist.vol_range_bps(&asset, now_ms, 60_000);
                let fair = bs_fair_prob(sop.abs(), v60, m_tl);
                if is_maker {
                    let raw_q = if (b.best_ask - b.best_bid) >= 0.02 - 1e-9 {
                        (b.best_bid + 0.01).min(b.best_ask - 0.01)
                    } else {
                        b.best_bid
                    };
                    let qpx = round_cent_f64(raw_q);
                    if !(qpx < (b.best_ask - 1e-9)
                        && qpx >= (px_min - 1e-9)
                        && qpx <= (px_max + 1e-9))
                    {
                        bump(&mut self.rejects, "px_band");
                    } else if (fair - qpx) < min_bs_edge {
                        bump(&mut self.rejects, "bs_edge");
                    } else {
                        self.round.record_attempt(cid, now_ms);
                        out.push(make_signal(
                            &self.name,
                            &self.account_id,
                            m,
                            is_up,
                            clamped_cent_decimal(qpx),
                            self.kind.reason(),
                        ));
                    }
                } else if !(b.best_ask >= (px_min - 1e-9) && b.best_ask <= (px_max + 1e-9)) {
                    bump(&mut self.rejects, "px_band");
                } else if (fair - b.best_ask - pm_taker_fee(b.best_ask)) < min_bs_edge {
                    bump(&mut self.rejects, "bs_edge");
                } else {
                    self.round.record_attempt(cid, now_ms);
                    out.push(make_signal(
                        &self.name,
                        &self.account_id,
                        m,
                        is_up,
                        marketable_taker_px_dec(b.best_ask, px_max, taker_slip_ticks),
                        self.kind.reason(),
                    ));
                }
            }
        }

        self.eval_thesis_death(ctx);
        out
    }
}
