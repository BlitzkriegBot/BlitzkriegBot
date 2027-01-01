//! Native Rust dual-track implementations for the 5 canonical 5m taker strategies:
//! - `early_impulse_5m_taker`
//! - `mid_band_impulse_5m_taker`
//! - `btc_vol_breakout_5m_taker`
//! - `sol_xrp_late_confirm_taker`
//! - `mid_reversion_5m_taker`

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;

use super::common::*;
use crate::model::{CryptoMarket, OrderbookSnapshot};
use crate::signal::TradeSignal;
use crate::strategies::{EngineStrategy, GateExemptions, StrategyCtx, StrategyExitIntent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakerKind {
    EarlyImpulse,
    MidBandImpulse,
    BtcVolBreakout,
    SolXrpLateConfirm,
    MidReversion,
}

impl TakerKind {
    fn retention(self) -> SpotRetention {
        match self {
            TakerKind::EarlyImpulse | TakerKind::BtcVolBreakout => {
                SpotRetention::MaxLenUpdateTail {
                    min_dt_ms: 1000,
                    max_len: 200,
                }
            }
            TakerKind::MidBandImpulse => SpotRetention::MaxLenUpdateTail {
                min_dt_ms: 500,
                max_len: 240,
            },
            TakerKind::SolXrpLateConfirm => SpotRetention::MaxLenUpdateTail {
                min_dt_ms: 1000,
                max_len: 185,
            },
            TakerKind::MidReversion => SpotRetention::CutoffUpdateTail {
                min_dt_ms: 1000,
                cutoff_ms: 125_000,
            },
        }
    }

    fn reason(self) -> &'static str {
        match self {
            TakerKind::EarlyImpulse => "early-impulse-5m-taker",
            TakerKind::MidBandImpulse => "mid-band-impulse-5m-taker",
            TakerKind::BtcVolBreakout => "btc-vol-breakout-5m-taker",
            TakerKind::SolXrpLateConfirm => "late-bs-fair-value-taker",
            TakerKind::MidReversion => "mid-reversion-5m-taker",
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum TakerParams {
    EarlyImpulse {
        min_tl: f64,
        max_tl: f64,
        min_sop: f64,
        min_imp: f64,
        min_r30: f64,
        alt_sop_scale: f64,
        btc_align_bps: f64,
        max_v3: f64,
        min_snr: f64,
        max_tok_mad: f64,
        min_bs_edge: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        slip: i64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    MidBandImpulse {
        min_tl: f64,
        max_tl: f64,
        min_sop: f64,
        min_r5: f64,
        min_r15: f64,
        max_v3: f64,
        alt_sop_scale: f64,
        btc_align_bps: f64,
        min_snr: f64,
        max_tok_mad: f64,
        min_bs_edge: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        slip: i64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    BtcVolBreakout {
        min_tl: f64,
        max_tl: f64,
        min_v3: f64,
        max_v3: f64,
        min_sop: f64,
        min_imp: f64,
        alt_sop_scale: f64,
        btc_align_bps: f64,
        min_snr: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        slip: i64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    SolXrpLateConfirm {
        min_tl: f64,
        max_tl: f64,
        min_sop: f64,
        min_d30: f64,
        btc_align_bps: f64,
        min_snr: f64,
        min_v3: f64,
        max_v3: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        deep_ask_depth: f64,
        bs_min_edge: f64,
        max_tok_mad: f64,
        min_book_samples: i64,
        slip: i64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    MidReversion {
        min_px: f64,
        max_px: f64,
        min_tl: i64,
        max_tl: i64,
        min_reclaim: f64,
        max_reclaim: f64,
        min_sr15: f64,
        min_sr5: f64,
        min_bs_edge: f64,
        max_tok_mad: f64,
        btc_align_bps: f64,
        max_vol60: f64,
        max_spread: f64,
        min_ask_depth: f64,
        max_pair_sum: f64,
        max_entries: i64,
        slip: i64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
}

impl TakerParams {
    fn from_bag(kind: TakerKind, p: &ParamBag) -> Self {
        match kind {
            TakerKind::EarlyImpulse => Self::EarlyImpulse {
                min_tl: p.int_round("min_tl", 155) as f64,
                max_tl: p.int_round("max_tl", 235) as f64,
                min_sop: p.num("min_sop", 15.0),
                min_imp: p.num("min_imp", 5.0),
                min_r30: p.num("min_r30", 4.0),
                alt_sop_scale: p.num("alt_sop_scale", 2.5),
                btc_align_bps: p.num("btc_align_bps", 12.0),
                max_v3: p.num("max_v3", 70.0),
                min_snr: p.num("min_snr", 0.30),
                max_tok_mad: p.num("max_tok_mad", 0.025),
                min_bs_edge: p.num("min_bs_edge", -1.0),
                px_min: p.num("px_min", 0.60),
                px_max: p.num("px_max", 0.84),
                max_spread: p.num("max_spread", 0.015),
                min_ask_depth: p.num("min_ask_depth", 300.0),
                slip: p.int_round("taker_slip_ticks", 2),
                retry_cd: p.int_round("retry_cooldown_ms", 4000),
                max_att: p.int_round("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -2.0),
            },
            TakerKind::MidBandImpulse => Self::MidBandImpulse {
                min_tl: p.int_round("min_tl", 35) as f64,
                max_tl: p.int_round("max_tl", 240) as f64,
                min_sop: p.num("min_sop", 8.0),
                min_r5: p.num("min_r5", 6.0),
                min_r15: p.num("min_r15", 2.0),
                max_v3: p.num("max_v3", 80.0),
                alt_sop_scale: p.num("alt_sop_scale", 1.50),
                btc_align_bps: p.num("btc_align_bps", 3.5),
                min_snr: p.num("min_snr", 0.0),
                max_tok_mad: p.num("max_tok_mad", 9.0),
                min_bs_edge: p.num("min_bs_edge", -1.0),
                px_min: p.num("px_min", 0.55),
                px_max: p.num("px_max", 0.76),
                max_spread: p.num("max_spread", 0.04),
                min_ask_depth: p.num("min_ask_depth", 30.0),
                slip: p.int_round("taker_slip_ticks", 2),
                retry_cd: p.int_round("retry_cooldown_ms", 4000),
                max_att: p.int_round("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -18.0),
            },
            TakerKind::BtcVolBreakout => Self::BtcVolBreakout {
                min_tl: p.int_round("min_tl", 25) as f64,
                max_tl: p.int_round("max_tl", 210) as f64,
                min_v3: p.num("min_v3", 14.0),
                max_v3: p.num("max_v3", 160.0),
                min_sop: p.num("min_sop", 10.0),
                min_imp: p.num("min_imp", 4.0),
                alt_sop_scale: p.num("alt_sop_scale", 1.75),
                btc_align_bps: p.num("btc_align_bps", 7.0),
                min_snr: p.num("min_snr", 0.0),
                px_min: p.num("px_min", 0.80),
                px_max: p.num("px_max", 0.91),
                max_spread: p.num("max_spread", 0.015),
                min_ask_depth: p.num("min_ask_depth", 300.0),
                slip: p.int_round("taker_slip_ticks", 2),
                retry_cd: p.int_round("retry_cooldown_ms", 4000),
                max_att: p.int_round("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -8.0),
            },
            TakerKind::SolXrpLateConfirm => Self::SolXrpLateConfirm {
                min_tl: p.int_round("min_tl", 15) as f64,
                max_tl: p.int_round("max_tl", 120) as f64,
                min_sop: p.num("min_sop", 2.0),
                min_d30: p.num("min_d30", -999.0),
                btc_align_bps: p.num("btc_align_bps", -999.0),
                min_snr: p.num("min_snr", 0.0),
                min_v3: p.num("min_v3", 0.0),
                max_v3: p.num("max_v3", 260.0),
                px_min: p.num("px_min", 0.65),
                px_max: p.num("px_max", 0.92),
                max_spread: p.num("max_spread", 0.04),
                deep_ask_depth: p.num("deep_ask_depth", 25.0),
                bs_min_edge: p.num("bs_min_edge", 0.04),
                max_tok_mad: p.num("max_tok_mad", 9.0),
                min_book_samples: p.int_round("min_book_samples", 3),
                slip: p.int_round("taker_slip_ticks", 2),
                retry_cd: p.int_round("retry_cooldown_ms", 4000),
                max_att: p.int_round("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -10.0),
            },
            TakerKind::MidReversion => Self::MidReversion {
                min_px: p.num("min_px", 0.42),
                max_px: p.num("max_px", 0.58),
                min_tl: p.int_floor("min_time_left", 70),
                max_tl: p.int_floor("max_time_left", 230),
                min_reclaim: p.num("min_reclaim_open_bps", 3.0),
                max_reclaim: p.num("max_reclaim_open_bps", 32.0),
                min_sr15: p.num("min_spot_ret15_bps", 7.0),
                min_sr5: p.num("min_spot_ret5_bps", 2.5),
                min_bs_edge: p.num("min_bs_edge", 0.08),
                max_tok_mad: p.num("max_tok_mad", 9.0),
                btc_align_bps: p.num("btc_align_bps", 3.0),
                max_vol60: p.num("max_vol60_bps", 45.0),
                max_spread: p.num("max_spread", 0.03),
                min_ask_depth: p.num("min_ask_depth", 30.0),
                max_pair_sum: p.num("max_pair_sum", 1.04),
                max_entries: p.int_floor("max_entries_per_round", 1),
                slip: p.int_round("taker_slip_ticks", 1),
                retry_cd: p.int_round("retry_cooldown_ms", 5000),
                max_att: p.int_round("max_round_attempts", 2),
                td_min_tl: p.int_round("td_min_tl", 30),
                td_rev_bps: p.num("td_rev_bps", -5.0),
            },
        }
    }

    #[inline]
    fn td(self) -> (i64, f64) {
        match self {
            Self::EarlyImpulse {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::MidBandImpulse {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::BtcVolBreakout {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::SolXrpLateConfirm {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::MidReversion {
                td_min_tl,
                td_rev_bps,
                ..
            } => (td_min_tl, td_rev_bps),
        }
    }
}

pub struct NativeTaker5m {
    name: String,
    kind: TakerKind,
    account_id: String,
    holds_to_settlement: bool,
    entry_maker: bool,
    atomic_batch: bool,
    trailing_exit: Option<bool>,
    gate_exemptions: GateExemptions,
    params: ParamBag,
    cached_params: TakerParams,
    spot_feed: SpotFeed,
    spot_hist: SpotHistory,
    tok_mid: TokMidHistory,
    round: RoundState,
    total_round_filled: i64,
    last_global_attempt_ms: i64,
    exits: Vec<StrategyExitIntent>,
    rejects: BTreeMap<String, u64>,
    cached_assets_csv: String,
    cached_filter: AssetFilter,
}

impl NativeTaker5m {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        kind: TakerKind,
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
        let cached_params = TakerParams::from_bag(kind, &params);
        let default_csv = params.str_or("assets", "ALL").to_string();
        let star = matches!(kind, TakerKind::EarlyImpulse);
        let cached_filter = AssetFilter::from_csv(&default_csv, star);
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
            cached_params,
            spot_feed: SpotFeed::default(),
            spot_hist: SpotHistory::default(),
            tok_mid: TokMidHistory::default(),
            round: RoundState::default(),
            total_round_filled: 0,
            last_global_attempt_ms: 0,
            exits: Vec::new(),
            rejects: BTreeMap::new(),
            cached_assets_csv: default_csv,
            cached_filter,
        }
    }

    fn reset_slot(&mut self, slot: i64) {
        if self.round.maybe_reset(slot) {
            self.spot_hist.reset_round();
            if matches!(
                self.kind,
                TakerKind::EarlyImpulse
                    | TakerKind::MidBandImpulse
                    | TakerKind::SolXrpLateConfirm
                    | TakerKind::MidReversion
            ) {
                self.tok_mid.clear();
            }
            self.total_round_filled = 0;
            self.last_global_attempt_ms = 0;
        }
    }

    fn refresh_filter(&mut self) {
        let csv = self.params.str_or("assets", "ALL");
        if csv != self.cached_assets_csv {
            self.cached_assets_csv = csv.to_string();
            let star = matches!(self.kind, TakerKind::EarlyImpulse);
            self.cached_filter = AssetFilter::from_csv(&self.cached_assets_csv, star);
        }
    }

    fn record_market_spots(
        &mut self,
        shared_feed: Option<&SpotFeed>,
        markets: &[CryptoMarket],
        now_ms: i64,
    ) {
        let feed = shared_feed.unwrap_or(&self.spot_feed);
        let ret = self.kind.retention();
        if let Some(sp) = feed.read_raw_or_base("BTC", now_ms) {
            self.spot_hist.record("BTC", sp, now_ms, ret);
        }
        for m in markets {
            let asset = m.asset.as_str();
            let upper = asset_upper_cow(asset);
            if let Some(sp) = feed.read_raw_or_base(&upper, now_ms) {
                self.spot_hist.record(&upper, sp, now_ms, ret);
            }
        }
    }

    fn eval_thesis_death(&mut self, ctx: &StrategyCtx<'_>) {
        let holdings = ctx.held_positions();
        if holdings.is_empty() {
            return;
        }
        let feed = ctx.spot_feed().unwrap_or(&self.spot_feed);
        let (td_min_tl, td_rev_bps) = self.cached_params.td();
        if ctx.time_left_sec() < td_min_tl {
            return;
        }
        let now_ms = ctx.now_ms();
        let slot = ctx.round_slot();
        let markets = ctx.markets();
        for h in holdings {
            if !holding_is_active_for_thesis_death(h, markets, slot, now_ms) {
                continue;
            }
            let Some((raw_asset, dir_sign)) = holding_asset_dir(h, markets) else {
                continue;
            };
            let asset = asset_upper_cow(raw_asset);
            let dead = match self.kind {
                TakerKind::MidReversion => {
                    let Some(sp) = feed.read_raw_or_base(&asset, now_ms) else {
                        continue;
                    };
                    let Some(sop) = self.spot_hist.open_ret_bps(&asset, sp) else {
                        continue;
                    };
                    let scale = if asset == "BTC" { 1.0 } else { 1.4 };
                    sop * dir_sign <= td_rev_bps * scale
                }
                TakerKind::MidBandImpulse | TakerKind::BtcVolBreakout => {
                    let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                        continue;
                    };
                    let scale = if asset == "BTC" { 1.0 } else { 1.5 };
                    sop * dir_sign <= td_rev_bps * scale
                }
                TakerKind::EarlyImpulse | TakerKind::SolXrpLateConfirm => {
                    let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                        continue;
                    };
                    sop * dir_sign <= td_rev_bps
                }
            };
            if dead {
                self.exits.retain(|e| e.token_id != h.token_id);
                self.exits
                    .push(make_thesis_death_exit(&self.account_id, &h.token_id));
            }
        }
    }
}

impl EngineStrategy for NativeTaker5m {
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
            self.cached_params = TakerParams::from_bag(self.kind, &self.params);
            self.refresh_filter();
        }
        if now_ms <= 0 {
            return Vec::new();
        }
        let markets = ctx.markets();
        let mut held_map: HashSet<&str> = HashSet::new();
        for h in ctx.held_positions() {
            held_map.insert(h.condition_id.as_str());
            if self.round.filled_cond.insert(h.condition_id.clone()) {
                self.total_round_filled += 1;
            }
        }
        self.record_market_spots(ctx.spot_feed(), markets, now_ms);
        let taker_mid_cutoff = match self.kind {
            TakerKind::MidBandImpulse | TakerKind::MidReversion => Some(30_000),
            TakerKind::SolXrpLateConfirm => Some(180_000),
            TakerKind::EarlyImpulse | TakerKind::BtcVolBreakout => None,
        };
        if let Some(cutoff) = taker_mid_cutoff {
            for (mi, m) in markets.iter().enumerate() {
                for (is_up, tok) in [
                    (true, m.up_token_id.as_str()),
                    (false, m.down_token_id.as_str()),
                ] {
                    if let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok)
                        && b.fresh
                        && b.has_bid
                        && b.has_ask
                    {
                        self.tok_mid
                            .record_cutoff(tok, now_ms, b.best_bid, b.best_ask, cutoff);
                    }
                }
            }
        }

        let mut out = Vec::new();
        match self.cached_params {
            TakerParams::EarlyImpulse {
                min_tl,
                max_tl,
                min_sop,
                min_imp,
                min_r30,
                alt_sop_scale,
                btc_align_bps,
                max_v3,
                min_snr,
                max_tok_mad,
                min_bs_edge,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                slip,
                retry_cd,
                max_att,
                ..
            } => {
                for (mi, m) in markets.iter().enumerate() {
                    for (is_up, tok) in [
                        (true, m.up_token_id.as_str()),
                        (false, m.down_token_id.as_str()),
                    ] {
                        if let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok)
                            && b.fresh
                            && b.has_bid
                            && b.has_ask
                        {
                            self.tok_mid
                                .record_maxlen(tok, now_ms, b.best_bid, b.best_ask, 35);
                        }
                    }
                }
                let btc_sop = self.spot_hist.from_open_bps("BTC");

                for (mi, m) in markets.iter().enumerate() {
                    let asset = asset_upper_cow(&m.asset);
                    let cid = m.condition_id.as_str();
                    if !self.cached_filter.allows(&asset)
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
                    if !(m_tl >= min_tl && m_tl <= max_tl) {
                        bump(&mut self.rejects, "tl_window");
                        continue;
                    }
                    let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                        bump(&mut self.rejects, "no_spot");
                        continue;
                    };
                    let v3 = self.spot_hist.vol_range_bps(&asset, now_ms, 180_000);
                    let scale = if asset == "BTC" { 1.0 } else { alt_sop_scale };
                    if v3.is_nan() || v3 > max_v3 {
                        bump(&mut self.rejects, "v3_band");
                    } else if sop.abs() < min_sop * scale {
                        bump(&mut self.rejects, "sop_band");
                    } else if min_snr > 0.0 && (sop.abs() / v3.max(10.0)) < min_snr {
                        bump(&mut self.rejects, "snr");
                    } else {
                        let is_up = sop > 0.0;
                        let ds = if is_up { 1.0 } else { -1.0 };
                        let btc_ok =
                            asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align_bps);
                        let r30 = self.spot_hist.ret_bps_default0(&asset, now_ms, 30_000) * ds;
                        let r60 = self.spot_hist.ret_bps_default0(&asset, now_ms, 60_000) * ds;
                        if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if !(r30.max(r60) >= min_imp * scale && r30 >= min_r30) {
                            bump(&mut self.rejects, "r30");
                        } else {
                            let tok = if is_up {
                                m.up_token_id.as_str()
                            } else {
                                m.down_token_id.as_str()
                            };
                            let Some(b) =
                                fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                            else {
                                bump(&mut self.rejects, "book_stale");
                                continue;
                            };
                            if !b.has_bid
                                || !b.has_ask
                                || b.best_bid <= 0.0
                                || b.best_ask < b.best_bid
                            {
                                bump(&mut self.rejects, "book_stale");
                            } else if (b.best_ask - b.best_bid) > max_spread {
                                bump(&mut self.rejects, "spread");
                            } else if b.ask_depth < min_ask_depth {
                                bump(&mut self.rejects, "depth");
                            } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 3)
                                > max_tok_mad
                            {
                                bump(&mut self.rejects, "mad");
                            } else if b.best_ask < px_min || b.best_ask > px_max {
                                bump(&mut self.rejects, "px_band");
                            } else if min_bs_edge > -0.99
                                && (bs_fair_prob(
                                    sop.abs(),
                                    self.spot_hist.vol_range_bps(&asset, now_ms, 60_000),
                                    m_tl,
                                ) - b.best_ask
                                    - pm_taker_fee(b.best_ask))
                                    < min_bs_edge
                            {
                                bump(&mut self.rejects, "bs_edge");
                            } else {
                                self.round.record_attempt(cid, now_ms);
                                let px = marketable_taker_px_dec(b.best_ask, px_max, slip);
                                out.push(make_signal(
                                    &self.name,
                                    &self.account_id,
                                    m,
                                    is_up,
                                    px,
                                    self.kind.reason(),
                                ));
                            }
                        }
                    }
                }
            }
            TakerParams::MidBandImpulse {
                min_tl,
                max_tl,
                min_sop,
                min_r5,
                min_r15,
                max_v3,
                alt_sop_scale,
                btc_align_bps,
                min_snr,
                max_tok_mad,
                min_bs_edge,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                slip,
                retry_cd,
                max_att,
                ..
            } => {
                let btc_sop = self.spot_hist.from_open_bps("BTC");

                for (mi, m) in markets.iter().enumerate() {
                    let asset = asset_upper_cow(&m.asset);
                    let cid = m.condition_id.as_str();
                    if !self.cached_filter.allows(&asset)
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
                    if !(m_tl >= min_tl && m_tl <= max_tl) {
                        bump(&mut self.rejects, "tl_window");
                        continue;
                    }
                    let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                        bump(&mut self.rejects, "no_spot");
                        continue;
                    };
                    let v3 = self.spot_hist.vol_range_bps(&asset, now_ms, 180_000);
                    let v60 = self.spot_hist.vol_range_bps(&asset, now_ms, 60_000);
                    let scale = if asset == "BTC" { 1.0 } else { alt_sop_scale };
                    if v3 > max_v3 {
                        bump(&mut self.rejects, "v3_cap");
                    } else if sop.abs() < min_sop * scale {
                        bump(&mut self.rejects, "sop_band");
                    } else if min_snr > 0.0 && (sop.abs() / v3.max(10.0)) < min_snr {
                        bump(&mut self.rejects, "snr");
                    } else {
                        let is_up = sop > 0.0;
                        let ds = if is_up { 1.0 } else { -1.0 };
                        let btc_ok =
                            asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align_bps);
                        let r5 = self
                            .spot_hist
                            .ret_bps_fallback_60pct(&asset, now_ms, 5_000)
                            .map(|v| v * ds);
                        let r15 = self
                            .spot_hist
                            .ret_bps_fallback_60pct(&asset, now_ms, 15_000)
                            .map(|v| v * ds)
                            .unwrap_or(0.0);
                        if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if r5.is_none_or(|v| v < min_r5) {
                            bump(&mut self.rejects, "r5_impulse");
                        } else if r15 < min_r15 {
                            bump(&mut self.rejects, "r15_confirm");
                        } else {
                            let tok = if is_up {
                                m.up_token_id.as_str()
                            } else {
                                m.down_token_id.as_str()
                            };
                            let Some(b) =
                                fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                            else {
                                bump(&mut self.rejects, "book_stale");
                                continue;
                            };
                            if !b.has_bid
                                || !b.has_ask
                                || b.best_bid <= 0.0
                                || b.best_ask < b.best_bid
                            {
                                bump(&mut self.rejects, "book_stale");
                            } else if (b.best_ask - b.best_bid) > max_spread {
                                bump(&mut self.rejects, "spread");
                            } else if b.ask_depth < min_ask_depth {
                                bump(&mut self.rejects, "depth");
                            } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 3)
                                > max_tok_mad
                            {
                                bump(&mut self.rejects, "mad");
                            } else if b.best_ask < px_min || b.best_ask > px_max {
                                bump(&mut self.rejects, "px_band");
                            } else if min_bs_edge > -0.99
                                && (bs_fair_prob(sop.abs(), v60, m_tl)
                                    - b.best_ask
                                    - pm_taker_fee(b.best_ask))
                                    < min_bs_edge
                            {
                                bump(&mut self.rejects, "bs_edge");
                            } else {
                                self.round.record_attempt(cid, now_ms);
                                let px = marketable_taker_px_dec(b.best_ask, px_max, slip);
                                out.push(make_signal(
                                    &self.name,
                                    &self.account_id,
                                    m,
                                    is_up,
                                    px,
                                    self.kind.reason(),
                                ));
                            }
                        }
                    }
                }
            }
            TakerParams::BtcVolBreakout {
                min_tl,
                max_tl,
                min_v3,
                max_v3,
                min_sop,
                min_imp,
                alt_sop_scale,
                btc_align_bps,
                min_snr,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                slip,
                retry_cd,
                max_att,
                ..
            } => {
                let btc_sop = self.spot_hist.from_open_bps("BTC");

                for (mi, m) in markets.iter().enumerate() {
                    let asset = asset_upper_cow(&m.asset);
                    let cid = m.condition_id.as_str();
                    if !self.cached_filter.allows(&asset)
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
                    if !(m_tl >= min_tl && m_tl <= max_tl) {
                        bump(&mut self.rejects, "tl_window");
                        continue;
                    }
                    let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                        bump(&mut self.rejects, "no_spot");
                        continue;
                    };
                    let v3 = self.spot_hist.vol_range_bps(&asset, now_ms, 180_000);
                    let scale = if asset == "BTC" { 1.0 } else { alt_sop_scale };
                    let snr = if v3 > 0.0 { sop.abs() / v3 } else { 0.0 };
                    if !(v3 >= min_v3 && v3 <= max_v3) {
                        bump(&mut self.rejects, "v3_band");
                    } else if sop.abs() < min_sop * scale {
                        bump(&mut self.rejects, "sop_band");
                    } else if min_snr > 0.0 && snr < min_snr {
                        bump(&mut self.rejects, "snr");
                    } else {
                        let is_up = sop > 0.0;
                        let ds = if is_up { 1.0 } else { -1.0 };
                        let btc_ok =
                            asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align_bps);
                        let r15 = self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000) * ds;
                        let r30 = self.spot_hist.ret_bps_default0(&asset, now_ms, 30_000) * ds;
                        let r60 = self.spot_hist.ret_bps_default0(&asset, now_ms, 60_000) * ds;
                        if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if !(r30 >= 0.0 && r15 >= -3.0 && r30.max(r60) >= min_imp * scale) {
                            bump(&mut self.rejects, "r30");
                        } else {
                            let tok = if is_up {
                                m.up_token_id.as_str()
                            } else {
                                m.down_token_id.as_str()
                            };
                            let Some(b) =
                                fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                            else {
                                bump(&mut self.rejects, "book_stale");
                                continue;
                            };
                            if !b.has_bid
                                || !b.has_ask
                                || b.best_bid <= 0.0
                                || b.best_ask < b.best_bid
                            {
                                bump(&mut self.rejects, "book_stale");
                            } else if (b.best_ask - b.best_bid) > max_spread {
                                bump(&mut self.rejects, "spread");
                            } else if b.ask_depth < min_ask_depth {
                                bump(&mut self.rejects, "depth");
                            } else if b.best_ask < px_min || b.best_ask > px_max {
                                bump(&mut self.rejects, "px_band");
                            } else {
                                self.round.record_attempt(cid, now_ms);
                                let px = marketable_taker_px_dec(b.best_ask, px_max, slip);
                                out.push(make_signal(
                                    &self.name,
                                    &self.account_id,
                                    m,
                                    is_up,
                                    px,
                                    self.kind.reason(),
                                ));
                            }
                        }
                    }
                }
            }
            TakerParams::SolXrpLateConfirm {
                min_tl,
                max_tl,
                min_sop,
                min_d30,
                btc_align_bps,
                min_snr,
                min_v3,
                max_v3,
                px_min,
                px_max,
                max_spread,
                deep_ask_depth,
                bs_min_edge,
                max_tok_mad,
                min_book_samples,
                slip,
                retry_cd,
                max_att,
                ..
            } => {
                let btc_sop = self.spot_hist.from_open_bps("BTC");

                for (mi, m) in markets.iter().enumerate() {
                    let asset = asset_upper_cow(&m.asset);
                    let cid = m.condition_id.as_str();
                    if !self.cached_filter.allows(&asset)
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
                    let v3 = self.spot_hist.vol_range_bps(&asset, now_ms, 180_000);
                    if v3 < min_v3 || v3 > max_v3 {
                        bump(&mut self.rejects, "v3_band");
                    } else if sop.abs() < min_sop {
                        bump(&mut self.rejects, "sop_band");
                    } else if v3 > 0.0 && (sop.abs() / v3) < min_snr {
                        bump(&mut self.rejects, "snr");
                    } else {
                        let is_up = sop > 0.0;
                        let ds = if is_up { 1.0 } else { -1.0 };
                        let btc_ok = asset == "BTC"
                            || btc_align_bps <= -900.0
                            || btc_sop.is_some_and(|b| b * ds >= btc_align_bps);
                        let d30 = self
                            .spot_hist
                            .ret_bps_stale(&asset, now_ms, 30_000)
                            .map(|v| v * ds);
                        let r5 = self
                            .spot_hist
                            .ret_bps_stale(&asset, now_ms, 5_000)
                            .map(|v| v * ds);
                        if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if d30.is_none_or(|v| v < min_d30) || r5.is_none_or(|v| v < 0.0) {
                            bump(&mut self.rejects, "r30");
                        } else {
                            let Some(fv) = self.spot_hist.bs_fair_value(&asset, ds, m_tl) else {
                                bump(&mut self.rejects, "bs_edge");
                                continue;
                            };
                            let tok = if is_up {
                                m.up_token_id.as_str()
                            } else {
                                m.down_token_id.as_str()
                            };
                            let Some(b) =
                                fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                            else {
                                bump(&mut self.rejects, "book_stale");
                                continue;
                            };
                            if !b.has_bid
                                || !b.has_ask
                                || b.best_bid <= 0.0
                                || b.best_ask < b.best_bid
                                || b.ask_depth < deep_ask_depth
                            {
                                bump(&mut self.rejects, "depth");
                            } else if (b.best_ask - b.best_bid) > max_spread {
                                bump(&mut self.rejects, "spread");
                            } else if b.best_ask < px_min || b.best_ask > px_max {
                                bump(&mut self.rejects, "px_band");
                            } else if max_tok_mad < 8.0
                                && self
                                    .tok_mid
                                    .mad_opt(tok, now_ms, 120_000, min_book_samples)
                                    .is_none_or(|v| v > max_tok_mad)
                            {
                                bump(&mut self.rejects, "mad");
                            } else if (fv - b.best_ask - pm_taker_fee(b.best_ask)) < bs_min_edge {
                                bump(&mut self.rejects, "bs_edge");
                            } else {
                                self.round.record_attempt(cid, now_ms);
                                let px = marketable_taker_px_dec(b.best_ask, px_max, slip);
                                out.push(make_signal(
                                    &self.name,
                                    &self.account_id,
                                    m,
                                    is_up,
                                    px,
                                    self.kind.reason(),
                                ));
                            }
                        }
                    }
                }
            }
            TakerParams::MidReversion {
                min_px,
                max_px,
                min_tl,
                max_tl,
                min_reclaim,
                max_reclaim,
                min_sr15,
                min_sr5,
                min_bs_edge,
                max_tok_mad,
                btc_align_bps,
                max_vol60,
                max_spread,
                min_ask_depth,
                max_pair_sum,
                max_entries,
                slip,
                retry_cd,
                max_att,
                ..
            } => {
                if ctx.time_left_sec() < min_tl || ctx.time_left_sec() > max_tl {
                    bump(&mut self.rejects, "tl_window");
                } else if self.total_round_filled < max_entries
                    && (self.last_global_attempt_ms <= 0
                        || now_ms - self.last_global_attempt_ms >= retry_cd)
                {
                    let feed = ctx.spot_feed().unwrap_or(&self.spot_feed);
                    let btc_sp = feed.read_raw_or_base("BTC", now_ms);
                    let btc_sop = btc_sp.and_then(|s| self.spot_hist.open_ret_bps("BTC", s));
                    let held_toks: HashSet<&str> = ctx
                        .held_positions()
                        .iter()
                        .map(|h| h.token_id.as_str())
                        .collect();
                    'outer: for (mi, m) in markets.iter().enumerate() {
                        let asset = asset_upper_cow(&m.asset);
                        let cid = m.condition_id.as_str();
                        let Some(sp) = feed.read_raw_or_base(&asset, now_ms) else {
                            continue;
                        };
                        if !self.cached_filter.allows(&asset)
                            || self.round.filled_cond.contains(cid)
                            || !self.round.retry_ok(cid, now_ms, max_att, retry_cd)
                            || held_toks.contains(m.up_token_id.as_str())
                            || held_toks.contains(m.down_token_id.as_str())
                        {
                            continue;
                        }
                        let m_tl = if m.expires_at_ms > 0 {
                            (m.expires_at_ms - now_ms) as f64 / 1000.0
                        } else {
                            ctx.time_left_sec() as f64
                        };
                        let vol60 = self.spot_hist.vol_range_bps(&asset, now_ms, 60_000);
                        if m_tl < min_tl as f64 || m_tl > max_tl as f64 {
                            bump(&mut self.rejects, "tl_window");
                            continue;
                        }
                        if vol60 > max_vol60 {
                            bump(&mut self.rejects, "vol60");
                            continue;
                        }
                        let Some(sop) = self.spot_hist.open_ret_bps(&asset, sp) else {
                            bump(&mut self.rejects, "no_spot");
                            continue;
                        };
                        let sr15_raw = self.spot_hist.ret_bps_for_cur(&asset, sp, now_ms, 15_000);
                        let sr5_raw = self.spot_hist.ret_bps_for_cur(&asset, sp, now_ms, 5_000);
                        for (tok, opp_tok, is_up, ds) in [
                            (m.up_token_id.as_str(), m.down_token_id.as_str(), true, 1.0),
                            (
                                m.down_token_id.as_str(),
                                m.up_token_id.as_str(),
                                false,
                                -1.0,
                            ),
                        ] {
                            let s_signed = sop * ds;
                            let sr15 = sr15_raw * ds;
                            let sr5 = sr5_raw * ds;
                            let btc_ok =
                                asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align_bps);
                            if !(s_signed >= min_reclaim && s_signed <= max_reclaim) {
                                bump(&mut self.rejects, "sop_band");
                            } else if sr15 < min_sr15 {
                                bump(&mut self.rejects, "r15");
                            } else if sr5 < min_sr5 {
                                bump(&mut self.rejects, "r5");
                            } else if !btc_ok {
                                bump(&mut self.rejects, "btc_align");
                            } else {
                                let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok)
                                    .filter(|x| x.fresh)
                                else {
                                    bump(&mut self.rejects, "book_stale");
                                    continue;
                                };
                                let oask = fresh_market_book_summary(ctx, mi, !is_up, opp_tok)
                                    .filter(|x| x.fresh && x.has_ask)
                                    .map(|x| x.best_ask);
                                if !b.has_bid
                                    || !b.has_ask
                                    || b.best_bid <= 0.0
                                    || b.best_ask < b.best_bid
                                {
                                    bump(&mut self.rejects, "book_stale");
                                } else if b.best_ask < min_px || b.best_ask > max_px {
                                    bump(&mut self.rejects, "px_band");
                                } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                                    bump(&mut self.rejects, "spread");
                                } else if oask.is_some_and(|oa| b.best_ask + oa > max_pair_sum) {
                                    bump(&mut self.rejects, "pair_sum");
                                } else if b.ask_depth < min_ask_depth {
                                    bump(&mut self.rejects, "depth");
                                } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 3)
                                    > max_tok_mad
                                {
                                    bump(&mut self.rejects, "mad");
                                } else if (bs_fair_prob(s_signed, vol60, m_tl)
                                    - b.best_ask
                                    - pm_taker_fee(b.best_ask))
                                    < min_bs_edge
                                {
                                    bump(&mut self.rejects, "bs_edge");
                                } else {
                                    self.round.record_attempt(cid, now_ms);
                                    self.last_global_attempt_ms = now_ms;
                                    let px = strict_taker_px_dec(b.best_ask, max_px, slip);
                                    out.push(make_signal(
                                        &self.name,
                                        &self.account_id,
                                        m,
                                        is_up,
                                        px,
                                        self.kind.reason(),
                                    ));
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
            }
        }

        self.eval_thesis_death(ctx);
        out
    }
}
