//! Native Rust dual-track implementations for the 7 canonical 5m maker strategies:
//! - `thin_book_spread_5m_maker`
//! - `calm_drift_anchor_5m_maker`
//! - `trend_pullback_5m_maker`
//! - `hype_bnb_late_anchor_5m_maker`
//! - `elevated_mid_surge_5m_maker`
//! - `chop_reclaim_5m_maker`
//! - `volatile_shock_fade_5m_maker`

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;

use super::common::*;
use crate::model::{CryptoMarket, OrderbookSnapshot};
use crate::signal::TradeSignal;
use crate::strategies::{EngineStrategy, GateExemptions, StrategyCtx, StrategyExitIntent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MakerKind {
    ThinBookSpread,
    CalmDriftAnchor,
    TrendPullback,
    HypeBnbLateAnchor,
    ElevatedMidSurge,
    ChopReclaim,
    VolatileShockFade,
}

impl MakerKind {
    fn retention(self) -> SpotRetention {
        match self {
            MakerKind::ThinBookSpread
            | MakerKind::VolatileShockFade
            | MakerKind::HypeBnbLateAnchor => SpotRetention::CutoffNoUpdateTail {
                min_dt_ms: 500,
                cutoff_ms: 240_000,
            },
            MakerKind::CalmDriftAnchor
            | MakerKind::TrendPullback
            | MakerKind::ElevatedMidSurge
            | MakerKind::ChopReclaim => SpotRetention::CutoffUpdateTail {
                min_dt_ms: 1000,
                cutoff_ms: 190_000,
            },
        }
    }

    fn star_is_all(self) -> bool {
        matches!(
            self,
            MakerKind::ThinBookSpread | MakerKind::HypeBnbLateAnchor | MakerKind::VolatileShockFade
        )
    }

    fn reason(self) -> &'static str {
        match self {
            MakerKind::ThinBookSpread => "thin-book-spread-5m-maker",
            MakerKind::CalmDriftAnchor => "calm-drift-anchor-5m-maker",
            MakerKind::TrendPullback => "trend-pullback-5m-maker",
            MakerKind::HypeBnbLateAnchor => "hype-bnb-late-anchor-5m-maker",
            MakerKind::ElevatedMidSurge => "elevated-mid-surge-5m-maker",
            MakerKind::ChopReclaim => "chop-reclaim-5m-maker",
            MakerKind::VolatileShockFade => "volatile-shock-fade-5m-maker",
        }
    }

    fn default_assets(self) -> &'static str {
        match self {
            MakerKind::ThinBookSpread => "ALL",
            MakerKind::CalmDriftAnchor | MakerKind::VolatileShockFade | MakerKind::ChopReclaim => {
                "BTC,ETH,SOL,XRP,DOGE"
            }
            MakerKind::TrendPullback | MakerKind::ElevatedMidSurge => "BTC,SOL,XRP,DOGE",
            MakerKind::HypeBnbLateAnchor => "HYPE,BNB",
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum MakerParams {
    ThinBookSpread {
        min_tl: f64,
        max_tl: f64,
        min_spread: f64,
        max_spread: f64,
        px_min: f64,
        px_max: f64,
        min_sop: f64,
        vol_mult: f64,
        vol_floor: f64,
        min_r30: f64,
        btc_align: f64,
        min_ask_depth: f64,
        max_v3: f64,
        max_tok_mad: f64,
        trend_net: f64,
        trend_eff: f64,
        min_samples: i64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    CalmDriftAnchor {
        min_tl: f64,
        max_tl: f64,
        max_v3: f64,
        deadcalm_v3: f64,
        min_sop_dc: f64,
        min_sop_act: f64,
        alt_scale: f64,
        btc_align: f64,
        min_r30: f64,
        min_r15: f64,
        max_tok_mad: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    TrendPullback {
        min_tl: f64,
        max_tl: f64,
        min_sop: f64,
        alt_scale: f64,
        btc_align: f64,
        min_r30: f64,
        min_r15: f64,
        min_drop25: f64,
        max_tok_mad: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    HypeBnbLateAnchor {
        min_tl: f64,
        max_tl: f64,
        min_sop: f64,
        min_r30: f64,
        max_v3: f64,
        btc_align: f64,
        max_tok_mad: f64,
        min_samples: i64,
        px_min: f64,
        px_max: f64,
        min_spread: f64,
        max_spread: f64,
        min_ask_depth: f64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    ElevatedMidSurge {
        min_tl: f64,
        max_tl: f64,
        min_v3: f64,
        max_v3: f64,
        min_sop: f64,
        alt_scale: f64,
        btc_align: f64,
        min_r15: f64,
        min_snr: f64,
        max_tok_mad: f64,
        min_bs_edge: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    ChopReclaim {
        min_tl: f64,
        max_tl: f64,
        min_sop: f64,
        max_sop: f64,
        alt_scale: f64,
        btc_align: f64,
        min_r15: f64,
        min_r5: f64,
        min_bs_edge: f64,
        max_tok_mad: f64,
        px_min: f64,
        px_max: f64,
        max_spread: f64,
        min_ask_depth: f64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
    VolatileShockFade {
        min_tl: f64,
        max_tl: f64,
        min_v3: f64,
        max_v3: f64,
        min_tok_mad: f64,
        max_abs_eff: f64,
        min_samples: i64,
        min_pullback: f64,
        min_r5_reb: f64,
        min_sop_floor: f64,
        min_bs_edge: f64,
        px_min: f64,
        px_max: f64,
        min_spread: f64,
        max_spread: f64,
        min_ask_depth: f64,
        retry_cd: i64,
        max_att: i64,
        td_min_tl: i64,
        td_rev_bps: f64,
    },
}

impl MakerParams {
    fn from_bag(kind: MakerKind, p: &ParamBag) -> Self {
        match kind {
            MakerKind::ThinBookSpread => Self::ThinBookSpread {
                min_tl: p.int_round("min_tl", 25) as f64,
                max_tl: p.int_round("max_tl", 140) as f64,
                min_spread: p.num("min_spread", 0.02),
                max_spread: p.num("max_spread", 0.07),
                px_min: p.num("px_min", 0.80),
                px_max: p.num("px_max", 0.85),
                min_sop: p.num("min_sop", 4.0),
                vol_mult: p.num("vol_mult", 1.5),
                vol_floor: p.num("vol_floor_bps", 2.0),
                min_r30: p.num("min_r30", 0.0),
                btc_align: p.num("btc_align_bps", 2.0),
                min_ask_depth: p.num("min_ask_depth", 20.0),
                max_v3: p.num("max_v3", 90.0),
                max_tok_mad: p.num("max_tok_mad", 0.015),
                trend_net: p.num("trend_net_min", 0.03),
                trend_eff: p.num("trend_eff_min", 0.50),
                min_samples: p.int_round("min_book_samples", 3),
                retry_cd: p.int_round("retry_cooldown_ms", 6000),
                max_att: p.int_round("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -4.0),
            },
            MakerKind::CalmDriftAnchor => Self::CalmDriftAnchor {
                min_tl: p.int_floor("min_tl", 25) as f64,
                max_tl: p.int_floor("max_tl", 150) as f64,
                max_v3: p.num("max_v3", 32.0),
                deadcalm_v3: p.num("deadcalm_v3", 10.0),
                min_sop_dc: p.num("min_sop_deadcalm", 6.5),
                min_sop_act: p.num("min_sop_active", 9.0),
                alt_scale: p.num("alt_sop_scale", 1.30),
                btc_align: p.num("btc_align_bps", 4.5),
                min_r30: p.num("min_r30", 1.8),
                min_r15: p.num("min_r15", 0.0),
                max_tok_mad: p.num("max_tok_mad", 0.020),
                px_min: p.num("px_min", 0.74),
                px_max: p.num("px_max", 0.88),
                max_spread: p.num("max_spread", 0.03),
                min_ask_depth: p.num("min_ask_depth", 25.0),
                retry_cd: p.int_floor("retry_cooldown_ms", 5000),
                max_att: p.int_floor("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 20),
                td_rev_bps: p.num("td_rev_bps", -2.5),
            },
            MakerKind::TrendPullback => Self::TrendPullback {
                min_tl: p.int_floor("min_tl", 30) as f64,
                max_tl: p.int_floor("max_tl", 235) as f64,
                min_sop: p.num("min_sop", 10.0),
                alt_scale: p.num("alt_sop_scale", 1.45),
                btc_align: p.num("btc_align_bps", 3.5),
                min_r30: p.num("min_r30", 2.0),
                min_r15: p.num("min_r15", 0.0),
                min_drop25: p.num("min_drop25", 0.02),
                max_tok_mad: p.num("max_tok_mad", 0.025),
                px_min: p.num("px_min", 0.72),
                px_max: p.num("px_max", 0.86),
                max_spread: p.num("max_spread", 0.05),
                min_ask_depth: p.num("min_ask_depth", 15.0),
                retry_cd: p.int_floor("retry_cooldown_ms", 4500),
                max_att: p.int_floor("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -2.5),
            },
            MakerKind::HypeBnbLateAnchor => Self::HypeBnbLateAnchor {
                min_tl: p.int_round("min_tl", 20) as f64,
                max_tl: p.int_round("max_tl", 120) as f64,
                min_sop: p.num("min_sop", 10.0),
                min_r30: p.num("min_r30", 0.0),
                max_v3: p.num("max_v3", 140.0),
                btc_align: p.num("btc_align_bps", 5.0),
                max_tok_mad: p.num("max_tok_mad", 0.040),
                min_samples: p.int_round("min_book_samples", 3),
                px_min: p.num("px_min", 0.72),
                px_max: p.num("px_max", 0.92),
                min_spread: p.num("min_spread", 0.01),
                max_spread: p.num("max_spread", 0.12),
                min_ask_depth: p.num("min_ask_depth", 5.0),
                retry_cd: p.int_round("retry_cooldown_ms", 4500),
                max_att: p.int_round("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -5.0),
            },
            MakerKind::ElevatedMidSurge => Self::ElevatedMidSurge {
                min_tl: p.int_floor("min_tl", 45) as f64,
                max_tl: p.int_floor("max_tl", 245) as f64,
                min_v3: p.num("min_v3", 11.0),
                max_v3: p.num("max_v3", 300.0),
                min_sop: p.num("min_sop", 11.0),
                alt_scale: p.num("alt_sop_scale", 1.30),
                btc_align: p.num("btc_align_bps", 3.0),
                min_r15: p.num("min_r15", 3.5),
                min_snr: p.num("min_snr", 0.0),
                max_tok_mad: p.num("max_tok_mad", 9.0),
                min_bs_edge: p.num("min_bs_edge", -1.0),
                px_min: p.num("px_min", 0.70),
                px_max: p.num("px_max", 0.82),
                max_spread: p.num("max_spread", 0.055),
                min_ask_depth: p.num("min_ask_depth", 15.0),
                retry_cd: p.int_floor("retry_cooldown_ms", 4500),
                max_att: p.int_floor("max_round_attempts", 3),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -4.0),
            },
            MakerKind::ChopReclaim => Self::ChopReclaim {
                min_tl: p.int_floor("min_tl", 50) as f64,
                max_tl: p.int_floor("max_tl", 250) as f64,
                min_sop: p.num("min_sop", 4.0),
                max_sop: p.num("max_sop", 32.0),
                alt_scale: p.num("alt_sop_scale", 1.5),
                btc_align: p.num("btc_align_bps", 2.5),
                min_r15: p.num("min_r15", 5.5),
                min_r5: p.num("min_r5", 3.5),
                min_bs_edge: p.num("min_bs_edge", 0.12),
                max_tok_mad: p.num("max_tok_mad", 9.0),
                px_min: p.num("px_min", 0.42),
                px_max: p.num("px_max", 0.68),
                max_spread: p.num("max_spread", 0.05),
                min_ask_depth: p.num("min_ask_depth", 15.0),
                retry_cd: p.int_floor("retry_cooldown_ms", 3500),
                max_att: p.int_floor("max_round_attempts", 4),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -5.0),
            },
            MakerKind::VolatileShockFade => Self::VolatileShockFade {
                min_tl: p.int_round("min_tl", 35) as f64,
                max_tl: p.int_round("max_tl", 230) as f64,
                min_v3: p.num("min_v3", 18.0),
                max_v3: p.num("max_v3", 320.0),
                min_tok_mad: p.num("min_tok_mad", 0.014),
                max_abs_eff: p.num("max_abs_eff", 0.55),
                min_samples: p.int_round("min_book_samples", 4),
                min_pullback: p.num("min_pullback", 0.04),
                min_r5_reb: p.num("min_r5_rebound", 1.0),
                min_sop_floor: p.num("min_sop_floor", -8.0),
                min_bs_edge: p.num("min_bs_edge", -1.0),
                px_min: p.num("px_min", 0.35),
                px_max: p.num("px_max", 0.78),
                min_spread: p.num("min_spread", 0.02),
                max_spread: p.num("max_spread", 0.08),
                min_ask_depth: p.num("min_ask_depth", 15.0),
                retry_cd: p.int_round("retry_cooldown_ms", 4000),
                max_att: p.int_round("max_round_attempts", 4),
                td_min_tl: p.int_round("td_min_tl", 25),
                td_rev_bps: p.num("td_rev_bps", -6.0),
            },
        }
    }

    #[inline]
    fn td(self) -> (i64, f64) {
        match self {
            Self::ThinBookSpread {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::CalmDriftAnchor {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::TrendPullback {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::HypeBnbLateAnchor {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::ElevatedMidSurge {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::ChopReclaim {
                td_min_tl,
                td_rev_bps,
                ..
            }
            | Self::VolatileShockFade {
                td_min_tl,
                td_rev_bps,
                ..
            } => (td_min_tl, td_rev_bps),
        }
    }
}

pub struct NativeMaker5m {
    name: String,
    kind: MakerKind,
    account_id: String,
    holds_to_settlement: bool,
    entry_maker: bool,
    atomic_batch: bool,
    trailing_exit: Option<bool>,
    gate_exemptions: GateExemptions,
    params: ParamBag,
    cached_params: MakerParams,
    spot_feed: SpotFeed,
    spot_hist: SpotHistory,
    tok_mid: TokMidHistory,
    round: RoundState,
    exits: Vec<StrategyExitIntent>,
    rejects: BTreeMap<String, u64>,
    cached_assets_csv: String,
    cached_filter: AssetFilter,
}

impl NativeMaker5m {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        kind: MakerKind,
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
        let cached_params = MakerParams::from_bag(kind, &params);
        let default_csv = params.str_or("assets", kind.default_assets()).to_string();
        let cached_filter = AssetFilter::from_csv(&default_csv, kind.star_is_all());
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
            self.cached_assets_csv = csv.to_string();
            self.cached_filter =
                AssetFilter::from_csv(&self.cached_assets_csv, self.kind.star_is_all());
        }
    }

    fn record_spots_and_mids(
        &mut self,
        ctx: &StrategyCtx<'_>,
        markets: &[CryptoMarket],
        now_ms: i64,
    ) {
        let feed = ctx.spot_feed().unwrap_or(&self.spot_feed);
        let ret = self.kind.retention();
        if !matches!(self.kind, MakerKind::VolatileShockFade)
            && let Some(sp) = feed.read_raw_or_base("BTC", now_ms)
        {
            self.spot_hist.record("BTC", sp, now_ms, ret);
        }
        let mid_cutoff = match self.kind {
            MakerKind::ThinBookSpread
            | MakerKind::HypeBnbLateAnchor
            | MakerKind::VolatileShockFade => Some(180_000),
            MakerKind::CalmDriftAnchor | MakerKind::ElevatedMidSurge | MakerKind::ChopReclaim => {
                Some(30_000)
            }
            MakerKind::TrendPullback => Some(35_000),
        };
        for (mi, m) in markets.iter().enumerate() {
            let asset = asset_upper_cow(&m.asset);
            if let Some(sp) = feed.read_raw_or_base(&asset, now_ms) {
                self.spot_hist.record(&asset, sp, now_ms, ret);
            }
            if let Some(cutoff) = mid_cutoff {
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
    }

    fn eval_thesis_death(&mut self, ctx: &StrategyCtx<'_>) {
        let holdings = ctx.held_positions();
        if holdings.is_empty() {
            return;
        }
        let alt_scale = match self.kind {
            MakerKind::ThinBookSpread => 1.0,
            MakerKind::CalmDriftAnchor => 1.4,
            MakerKind::TrendPullback => 1.5,
            MakerKind::HypeBnbLateAnchor => 1.0,
            MakerKind::ElevatedMidSurge => 1.3,
            MakerKind::ChopReclaim => 1.4,
            MakerKind::VolatileShockFade => 1.0,
        };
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
            let Some(sop) = self.spot_hist.from_open_bps(&asset) else {
                continue;
            };
            let scale = if asset == "BTC" { 1.0 } else { alt_scale };
            if sop * dir_sign <= td_rev_bps * scale {
                self.exits.retain(|e| e.token_id != h.token_id);
                self.exits
                    .push(make_thesis_death_exit(&self.account_id, &h.token_id));
            }
        }
    }
}

impl EngineStrategy for NativeMaker5m {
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
            self.cached_params = MakerParams::from_bag(self.kind, &self.params);
            self.refresh_filter();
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
        self.record_spots_and_mids(ctx, markets, now_ms);
        let btc_sop = self.spot_hist.from_open_bps("BTC");

        let mut out = Vec::new();
        match self.cached_params {
            MakerParams::ThinBookSpread {
                min_tl,
                max_tl,
                min_spread,
                max_spread,
                px_min,
                px_max,
                min_sop,
                vol_mult,
                vol_floor,
                min_r30,
                btc_align,
                min_ask_depth,
                max_v3,
                max_tok_mad,
                trend_net,
                trend_eff,
                min_samples,
                retry_cd,
                max_att,
                ..
            } => {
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
                    if v3 > max_v3 {
                        bump(&mut self.rejects, "v3_band");
                        continue;
                    }
                    let v30 = self.spot_hist.vol30_bps(&asset, now_ms, vol_floor);
                    if sop.abs() < min_sop.max(vol_mult * v30) {
                        bump(&mut self.rejects, "sop_band");
                        continue;
                    }
                    let is_up = sop > 0.0;
                    let ds = if is_up { 1.0 } else { -1.0 };
                    let btc_ok = asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align);
                    let r30 = self.spot_hist.ret_bps_stale(&asset, now_ms, 30_000);
                    if !btc_ok {
                        bump(&mut self.rejects, "btc_align");
                    } else if r30.is_none_or(|v| v * ds < min_r30) {
                        bump(&mut self.rejects, "r30");
                    } else {
                        let tok = if is_up {
                            m.up_token_id.as_str()
                        } else {
                            m.down_token_id.as_str()
                        };
                        if !self.tok_mid.book_regime_ok(
                            tok,
                            now_ms,
                            120_000,
                            min_samples,
                            max_tok_mad,
                            trend_net,
                            trend_eff,
                        ) {
                            bump(&mut self.rejects, "mad");
                            continue;
                        }
                        let Some(b) =
                            fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                        else {
                            bump(&mut self.rejects, "book_stale");
                            continue;
                        };
                        if !b.has_bid
                            || !b.has_ask
                            || b.best_bid <= 0.0
                            || b.best_ask <= b.best_bid
                            || b.ask_depth < min_ask_depth
                        {
                            bump(&mut self.rejects, "depth");
                            continue;
                        }
                        let spread = b.best_ask - b.best_bid;
                        if spread < (min_spread - 1e-9) || spread > (max_spread + 1e-9) {
                            bump(&mut self.rejects, "spread");
                            continue;
                        }
                        let qpx = round_cent_f64((b.best_bid + 0.01).min(b.best_ask - 0.01));
                        if qpx < (b.best_ask - 1e-9)
                            && qpx >= (px_min - 1e-9)
                            && qpx <= (px_max + 1e-9)
                        {
                            self.round.record_attempt(cid, now_ms);
                            out.push(make_signal(
                                &self.name,
                                &self.account_id,
                                m,
                                is_up,
                                clamped_cent_decimal(qpx),
                                self.kind.reason(),
                            ));
                        } else {
                            bump(&mut self.rejects, "px_band");
                        }
                    }
                }
            }
            MakerParams::CalmDriftAnchor {
                min_tl,
                max_tl,
                max_v3,
                deadcalm_v3,
                min_sop_dc,
                min_sop_act,
                alt_scale,
                btc_align,
                min_r30,
                min_r15,
                max_tok_mad,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                retry_cd,
                max_att,
                ..
            } => {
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
                    let scale = if asset == "BTC" { 1.0 } else { alt_scale };
                    let req_sop = (if v3 <= deadcalm_v3 {
                        min_sop_dc
                    } else {
                        min_sop_act
                    }) * scale;
                    if v3 > max_v3 {
                        bump(&mut self.rejects, "v3_cap");
                    } else if sop.abs() < req_sop {
                        bump(&mut self.rejects, "sop_band");
                    } else {
                        let is_up = sop > 0.0;
                        let ds = if is_up { 1.0 } else { -1.0 };
                        let btc_ok = asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align);
                        let r30 = self.spot_hist.ret_bps_default0(&asset, now_ms, 30_000) * ds;
                        let r15 = self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000) * ds;
                        if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if r30 < min_r30 || r15 < min_r15 {
                            bump(&mut self.rejects, "momentum");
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
                                || b.best_ask <= b.best_bid
                            {
                                bump(&mut self.rejects, "book_stale");
                            } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                                bump(&mut self.rejects, "spread");
                            } else if b.ask_depth < min_ask_depth {
                                bump(&mut self.rejects, "depth");
                            } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 2)
                                > max_tok_mad
                            {
                                bump(&mut self.rejects, "mad");
                            } else {
                                let raw_q = if (b.best_ask - b.best_bid) >= 0.02 - 1e-9 {
                                    (b.best_bid + 0.01).min(b.best_ask - 0.01)
                                } else {
                                    b.best_bid
                                };
                                let qpx = round_cent_f64(raw_q);
                                if qpx < (b.best_ask - 1e-9)
                                    && qpx >= (px_min - 1e-9)
                                    && qpx <= (px_max + 1e-9)
                                {
                                    self.round.record_attempt(cid, now_ms);
                                    out.push(make_signal(
                                        &self.name,
                                        &self.account_id,
                                        m,
                                        is_up,
                                        clamped_cent_decimal(qpx),
                                        self.kind.reason(),
                                    ));
                                } else {
                                    bump(&mut self.rejects, "px_band");
                                }
                            }
                        }
                    }
                }
            }
            MakerParams::TrendPullback {
                min_tl,
                max_tl,
                min_sop,
                alt_scale,
                btc_align,
                min_r30,
                min_r15,
                min_drop25,
                max_tok_mad,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                retry_cd,
                max_att,
                ..
            } => {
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
                    let scale = if asset == "BTC" { 1.0 } else { alt_scale };
                    if sop.abs() < min_sop * scale {
                        bump(&mut self.rejects, "sop_band");
                        continue;
                    }
                    let is_up = sop > 0.0;
                    let ds = if is_up { 1.0 } else { -1.0 };
                    let btc_ok = asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align);
                    let r30 = self.spot_hist.ret_bps_default0(&asset, now_ms, 30_000) * ds;
                    let r15 = self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000) * ds;
                    if !btc_ok {
                        bump(&mut self.rejects, "btc_align");
                    } else if r30 < min_r30 || r15 < min_r15 {
                        bump(&mut self.rejects, "momentum");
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
                        if !b.has_bid || !b.has_ask || b.best_bid <= 0.0 || b.best_ask <= b.best_bid
                        {
                            bump(&mut self.rejects, "book_stale");
                        } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                            bump(&mut self.rejects, "spread");
                        } else if b.ask_depth < min_ask_depth {
                            bump(&mut self.rejects, "depth");
                        } else {
                            let mid = 0.5 * (b.best_bid + b.best_ask);
                            let (drop25, mad25) = self.tok_mid.pullback_25s(tok, now_ms, mid);
                            if drop25 < (min_drop25 - 1e-9) {
                                bump(&mut self.rejects, "no_pullback");
                            } else if mad25 > max_tok_mad {
                                bump(&mut self.rejects, "mad");
                            } else {
                                let raw_q = if (b.best_ask - b.best_bid) >= 0.02 - 1e-9 {
                                    (b.best_bid + 0.01).min(b.best_ask - 0.01)
                                } else {
                                    b.best_bid
                                };
                                let qpx = round_cent_f64(raw_q);
                                if qpx < (b.best_ask - 1e-9)
                                    && qpx >= (px_min - 1e-9)
                                    && qpx <= (px_max + 1e-9)
                                {
                                    self.round.record_attempt(cid, now_ms);
                                    out.push(make_signal(
                                        &self.name,
                                        &self.account_id,
                                        m,
                                        is_up,
                                        clamped_cent_decimal(qpx),
                                        self.kind.reason(),
                                    ));
                                } else {
                                    bump(&mut self.rejects, "px_band");
                                }
                            }
                        }
                    }
                }
            }
            MakerParams::HypeBnbLateAnchor {
                min_tl,
                max_tl,
                min_sop,
                min_r30,
                max_v3,
                btc_align,
                max_tok_mad,
                min_samples,
                px_min,
                px_max,
                min_spread,
                max_spread,
                min_ask_depth,
                retry_cd,
                max_att,
                ..
            } => {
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
                    let sop = self.spot_hist.from_open_bps(&asset);
                    let r30 = self.spot_hist.ret_bps_stale(&asset, now_ms, 30_000);
                    let v3 = self.spot_hist.vol_range_bps(&asset, now_ms, 180_000);
                    let (Some(sop), Some(r30), Some(btc_s)) = (sop, r30, btc_sop) else {
                        bump(&mut self.rejects, "no_spot");
                        continue;
                    };
                    if v3 > max_v3 {
                        bump(&mut self.rejects, "v3_cap");
                        continue;
                    }
                    let is_up = sop >= 0.0;
                    let ds = if is_up { 1.0 } else { -1.0 };
                    if sop * ds < min_sop {
                        bump(&mut self.rejects, "sop_band");
                    } else if r30 * ds < min_r30 {
                        bump(&mut self.rejects, "r30");
                    } else if btc_s * ds < btc_align {
                        bump(&mut self.rejects, "btc_align");
                    } else {
                        let tok = if is_up {
                            m.up_token_id.as_str()
                        } else {
                            m.down_token_id.as_str()
                        };
                        let mad = self.tok_mid.mad_opt(tok, now_ms, 120_000, min_samples);
                        if mad.is_none_or(|v| v > max_tok_mad) {
                            bump(&mut self.rejects, "mad");
                            continue;
                        }
                        let Some(b) =
                            fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                        else {
                            bump(&mut self.rejects, "book_stale");
                            continue;
                        };
                        if !b.has_bid
                            || !b.has_ask
                            || b.best_bid <= 0.0
                            || b.best_ask <= b.best_bid
                            || b.ask_depth < min_ask_depth
                        {
                            bump(&mut self.rejects, "depth");
                            continue;
                        }
                        let spread = b.best_ask - b.best_bid;
                        if spread < (min_spread - 1e-9) || spread > (max_spread + 1e-9) {
                            bump(&mut self.rejects, "spread");
                            continue;
                        }
                        let raw_q = if spread >= 0.02 - 1e-9 {
                            (b.best_bid + 0.01).min(b.best_ask - 0.01)
                        } else {
                            b.best_bid
                        };
                        let qpx = round_cent_f64(raw_q);
                        if qpx < (b.best_ask - 1e-9)
                            && qpx >= (px_min - 1e-9)
                            && qpx <= (px_max + 1e-9)
                        {
                            self.round.record_attempt(cid, now_ms);
                            out.push(make_signal(
                                &self.name,
                                &self.account_id,
                                m,
                                is_up,
                                clamped_cent_decimal(qpx),
                                self.kind.reason(),
                            ));
                        } else {
                            bump(&mut self.rejects, "px_band");
                        }
                    }
                }
            }
            MakerParams::ElevatedMidSurge {
                min_tl,
                max_tl,
                min_v3,
                max_v3,
                min_sop,
                alt_scale,
                btc_align,
                min_r15,
                min_snr,
                max_tok_mad,
                min_bs_edge,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                retry_cd,
                max_att,
                ..
            } => {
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
                    let v60 = self.spot_hist.vol_range_bps(&asset, now_ms, 60_000);
                    let scale = if asset == "BTC" { 1.0 } else { alt_scale };
                    if v3 < min_v3 || v3 > max_v3 {
                        bump(&mut self.rejects, "v3_band");
                    } else if sop.abs() < min_sop * scale {
                        bump(&mut self.rejects, "sop_band");
                    } else if min_snr > 0.0 && (sop.abs() / v3.max(10.0)) < min_snr {
                        bump(&mut self.rejects, "snr");
                    } else {
                        let is_up = sop > 0.0;
                        let ds = if is_up { 1.0 } else { -1.0 };
                        let btc_ok = asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align);
                        let r15 = self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000) * ds;
                        if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if r15 < min_r15 {
                            bump(&mut self.rejects, "r15");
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
                                || b.best_ask <= b.best_bid
                            {
                                bump(&mut self.rejects, "book_stale");
                            } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                                bump(&mut self.rejects, "spread");
                            } else if b.ask_depth < min_ask_depth {
                                bump(&mut self.rejects, "depth");
                            } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 3)
                                > max_tok_mad
                            {
                                bump(&mut self.rejects, "mad");
                            } else {
                                let raw_q = if (b.best_ask - b.best_bid) >= 0.02 - 1e-9 {
                                    (b.best_bid + 0.01).min(b.best_ask - 0.01)
                                } else {
                                    b.best_bid
                                };
                                let qpx = round_cent_f64(raw_q);
                                if qpx < (b.best_ask - 1e-9)
                                    && qpx >= (px_min - 1e-9)
                                    && qpx <= (px_max + 1e-9)
                                {
                                    if (bs_fair_prob(sop.abs(), v60, m_tl) - qpx) >= min_bs_edge {
                                        self.round.record_attempt(cid, now_ms);
                                        out.push(make_signal(
                                            &self.name,
                                            &self.account_id,
                                            m,
                                            is_up,
                                            clamped_cent_decimal(qpx),
                                            self.kind.reason(),
                                        ));
                                    } else {
                                        bump(&mut self.rejects, "bs_edge");
                                    }
                                } else {
                                    bump(&mut self.rejects, "px_band");
                                }
                            }
                        }
                    }
                }
            }
            MakerParams::ChopReclaim {
                min_tl,
                max_tl,
                min_sop,
                max_sop,
                alt_scale,
                btc_align,
                min_r15,
                min_r5,
                min_bs_edge,
                max_tok_mad,
                px_min,
                px_max,
                max_spread,
                min_ask_depth,
                retry_cd,
                max_att,
                ..
            } => {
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
                    let r15_raw = self.spot_hist.ret_bps_default0(&asset, now_ms, 15_000);
                    let r5_raw = self.spot_hist.ret_bps_default0(&asset, now_ms, 5_000);
                    let v60 = self.spot_hist.vol_range_bps(&asset, now_ms, 60_000);
                    let scale = if asset == "BTC" { 1.0 } else { alt_scale };
                    for (tok, is_up, ds) in [
                        (m.up_token_id.as_str(), true, 1.0),
                        (m.down_token_id.as_str(), false, -1.0),
                    ] {
                        let s_signed = sop * ds;
                        let r15 = r15_raw * ds;
                        let r5 = r5_raw * ds;
                        let btc_ok = asset == "BTC" || btc_sop.is_some_and(|b| b * ds >= btc_align);
                        if !(s_signed >= min_sop * scale && s_signed <= max_sop * scale) {
                            bump(&mut self.rejects, "sop_band");
                        } else if !btc_ok {
                            bump(&mut self.rejects, "btc_align");
                        } else if r15 < min_r15 * scale {
                            bump(&mut self.rejects, "r15");
                        } else if r5 < min_r5 {
                            bump(&mut self.rejects, "r5");
                        } else {
                            let Some(b) =
                                fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                            else {
                                bump(&mut self.rejects, "book_stale");
                                continue;
                            };
                            if !b.has_bid
                                || !b.has_ask
                                || b.best_bid <= 0.0
                                || b.best_ask <= b.best_bid
                            {
                                bump(&mut self.rejects, "book_stale");
                            } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                                bump(&mut self.rejects, "spread");
                            } else if b.ask_depth < min_ask_depth {
                                bump(&mut self.rejects, "depth");
                            } else if self.tok_mid.mad_default0(tok, now_ms, 20_000, 3)
                                > max_tok_mad
                            {
                                bump(&mut self.rejects, "mad");
                            } else {
                                let raw_q = if (b.best_ask - b.best_bid) >= 0.02 - 1e-9 {
                                    (b.best_bid + 0.01).min(b.best_ask - 0.01)
                                } else {
                                    b.best_bid
                                };
                                let qpx = round_cent_f64(raw_q);
                                if qpx < (b.best_ask - 1e-9)
                                    && qpx >= (px_min - 1e-9)
                                    && qpx <= (px_max + 1e-9)
                                {
                                    if (bs_fair_prob(s_signed, v60, m_tl) - qpx) >= min_bs_edge {
                                        self.round.record_attempt(cid, now_ms);
                                        out.push(make_signal(
                                            &self.name,
                                            &self.account_id,
                                            m,
                                            is_up,
                                            clamped_cent_decimal(qpx),
                                            self.kind.reason(),
                                        ));
                                        break;
                                    } else {
                                        bump(&mut self.rejects, "bs_edge");
                                    }
                                } else {
                                    bump(&mut self.rejects, "px_band");
                                }
                            }
                        }
                    }
                }
            }
            MakerParams::VolatileShockFade {
                min_tl,
                max_tl,
                min_v3,
                max_v3,
                min_tok_mad,
                max_abs_eff,
                min_samples,
                min_pullback,
                min_r5_reb,
                min_sop_floor,
                min_bs_edge,
                px_min,
                px_max,
                min_spread,
                max_spread,
                min_ask_depth,
                retry_cd,
                max_att,
                ..
            } => {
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
                    let sop = self.spot_hist.from_open_bps(&asset);
                    let v3 = self.spot_hist.vol_range_bps(&asset, now_ms, 180_000);
                    let v60 = self.spot_hist.vol_range_bps(&asset, now_ms, 60_000);
                    let r5 = self.spot_hist.ret_bps_stale(&asset, now_ms, 5_000);
                    let (Some(sop), Some(r5)) = (sop, r5) else {
                        bump(&mut self.rejects, "no_spot");
                        continue;
                    };
                    if v3 < min_v3 || v3 > max_v3 {
                        bump(&mut self.rejects, "v3_band");
                        continue;
                    }
                    for (tok, is_up, ds) in [
                        (m.up_token_id.as_str(), true, 1.0),
                        (m.down_token_id.as_str(), false, -1.0),
                    ] {
                        let Some((mad, eff, pullback)) =
                            self.tok_mid
                                .volatile_stats(tok, now_ms, 120_000, min_samples)
                        else {
                            bump(&mut self.rejects, "warmup");
                            continue;
                        };
                        if mad < min_tok_mad || eff.abs() >= max_abs_eff {
                            bump(&mut self.rejects, "not_volatile");
                        } else if pullback < min_pullback {
                            bump(&mut self.rejects, "no_pullback");
                        } else if sop * ds < min_sop_floor || r5 * ds < min_r5_reb {
                            bump(&mut self.rejects, "no_rebound");
                        } else {
                            let Some(b) =
                                fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                            else {
                                bump(&mut self.rejects, "book_stale");
                                continue;
                            };
                            if !b.has_bid
                                || !b.has_ask
                                || b.best_bid <= 0.0
                                || b.best_ask <= b.best_bid
                                || b.ask_depth < min_ask_depth
                            {
                                bump(&mut self.rejects, "depth");
                            } else {
                                let spread = b.best_ask - b.best_bid;
                                if spread < (min_spread - 1e-9) || spread > (max_spread + 1e-9) {
                                    bump(&mut self.rejects, "spread");
                                } else {
                                    let qpx =
                                        round_cent_f64((b.best_bid + 0.01).min(b.best_ask - 0.01));
                                    if qpx < (b.best_ask - 1e-9)
                                        && qpx >= (px_min - 1e-9)
                                        && qpx <= (px_max + 1e-9)
                                    {
                                        if (bs_fair_prob(sop * ds, v60, m_tl) - qpx) >= min_bs_edge
                                        {
                                            self.round.record_attempt(cid, now_ms);
                                            out.push(make_signal(
                                                &self.name,
                                                &self.account_id,
                                                m,
                                                is_up,
                                                clamped_cent_decimal(qpx),
                                                self.kind.reason(),
                                            ));
                                            break;
                                        } else {
                                            bump(&mut self.rejects, "bs_edge");
                                        }
                                    } else {
                                        bump(&mut self.rejects, "px_band");
                                    }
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
