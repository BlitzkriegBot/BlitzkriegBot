//! Native Rust dual-track implementation for `kline_structure_edge_5m_maker`,
//! the first strategy built on the unified `MarketFeatureView` (`bk.features(asset)`)
//! interface. Bit-for-bit parity with `user_layer/strategies_lua/kline_structure_edge_5m_maker/strategy.lua`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;

use super::common::*;
use crate::model::OrderbookSnapshot;
use crate::signal::TradeSignal;
use crate::strategies::{EngineStrategy, GateExemptions, StrategyCtx, StrategyExitIntent};

pub struct NativeKlineStructureEdgeMaker {
    name: String,
    account_id: String,
    holds_to_settlement: bool,
    entry_maker: bool,
    atomic_batch: bool,
    trailing_exit: Option<bool>,
    gate_exemptions: GateExemptions,
    params: ParamBag,
    round: RoundState,
    exits: Vec<StrategyExitIntent>,
    rejects: BTreeMap<String, u64>,
    cached_assets_csv: String,
    cached_filter: AssetFilter,
}

impl NativeKlineStructureEdgeMaker {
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
        let default_csv = params.str_or("assets", "BTC,ETH,SOL,XRP").to_string();
        let cached_filter = AssetFilter::from_csv(&default_csv, true);
        Self {
            name,
            account_id,
            holds_to_settlement,
            entry_maker,
            atomic_batch,
            trailing_exit,
            gate_exemptions,
            params,
            round: RoundState::default(),
            exits: Vec::new(),
            rejects: BTreeMap::new(),
            cached_assets_csv: default_csv,
            cached_filter,
        }
    }

    fn reset_slot(&mut self, slot: i64) {
        self.round.maybe_reset(slot);
    }

    fn refresh_filter(&mut self) {
        let csv = self.params.str_or("assets", "BTC,ETH,SOL,XRP");
        if csv != self.cached_assets_csv {
            self.cached_assets_csv.clear();
            self.cached_assets_csv.push_str(csv);
            self.cached_filter = AssetFilter::from_csv(&self.cached_assets_csv, true);
        }
    }

    fn eval_thesis_death(&mut self, ctx: &StrategyCtx<'_>) {
        let holdings = ctx.held_positions();
        if holdings.is_empty() || ctx.market_features().is_none() {
            return;
        }
        let td_min_tl = self.params.int_floor("td_min_tl", 25);
        let td_rev_bps = self.params.num("td_rev_bps", -3.0);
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
            let Some(f) = ctx.market_feature(&asset) else {
                continue;
            };
            let scale = if asset == "BTC" { 1.0 } else { 1.5 };
            if (f.spot_from_open_bps * dir_sign) <= (td_rev_bps * scale) {
                self.exits.retain(|e| e.token_id != h.token_id);
                self.exits
                    .push(make_thesis_death_exit(&self.account_id, &h.token_id));
            }
        }
    }
}

impl EngineStrategy for NativeKlineStructureEdgeMaker {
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
    fn on_spot(&mut self, _asset: &str, _price: Decimal, _now_ms: i64) {}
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
        if ctx.market_features().is_none() {
            return Vec::new();
        }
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

        let min_tl = self.params.int_floor("min_tl", 25) as f64;
        let max_tl = self.params.int_floor("max_tl", 130) as f64;
        let min_bars_1m = self.params.int_floor("min_bars_1m", 3);
        let min_sop = self.params.num("min_sop", 8.0);
        let alt_sop_scale = self.params.num("alt_sop_scale", 1.35);
        let btc_align_bps = self.params.num("btc_align_bps", 2.0);
        let min_eff = self.params.num("min_eff", 0.40);
        let min_cur_body = self.params.num("min_cur_body", -1.0);
        let max_adv_wick = self.params.num("max_adv_wick", 0.55);
        let min_vwap_bps = self.params.num("min_vwap_bps", 0.0);
        let max_vol_squeeze = self.params.num("max_vol_squeeze", 2.2);
        let min_mispricing_bps = self.params.num("min_mispricing_bps", -500.0);
        let min_obi_skew = self.params.num("min_obi_skew", -1.0);
        let px_min = self.params.num("px_min", 0.70);
        let px_max = self.params.num("px_max", 0.88);
        let max_spread = self.params.num("max_spread", 0.05);
        let min_ask_depth = self.params.num("min_ask_depth", 15.0);
        let retry_cd = self.params.int_floor("retry_cooldown_ms", 4500);
        let max_att = self.params.int_floor("max_round_attempts", 3);

        let btc_sop = ctx.market_feature("BTC").map(|f| f.spot_from_open_bps);
        let mut out = Vec::new();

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
            let Some(f) = ctx.market_feature(&asset) else {
                bump(&mut self.rejects, "warmup");
                continue;
            };
            if i64::from(f.bar_count_1m) < min_bars_1m {
                bump(&mut self.rejects, "warmup");
                continue;
            }
            let sop = f.spot_from_open_bps;
            let scale = if asset == "BTC" { 1.0 } else { alt_sop_scale };
            if sop.abs() < min_sop * scale {
                bump(&mut self.rejects, "sop_band");
                continue;
            }
            let is_up = sop > 0.0;
            let dir = if is_up { 1.0 } else { -1.0 };
            let btc_ok = asset == "BTC" || btc_sop.is_some_and(|b| b * dir >= btc_align_bps);
            let adv_wick = if is_up {
                f.upper_wick_ratio_1m
            } else {
                f.lower_wick_ratio_1m
            };
            let cur_body = f.cur_body_ratio_1m * dir;
            let eff = f.trend_efficiency_5m;
            let vwap_align = f.vwap_dist_bps * dir;
            let vol_sq = f.vol_squeeze_ratio;
            let misp = f.book_mispricing_bps * dir;
            let obi = f.obi_skew * dir;

            if !btc_ok {
                bump(&mut self.rejects, "btc_align");
            } else if eff < min_eff {
                bump(&mut self.rejects, "low_eff");
            } else if cur_body < min_cur_body {
                bump(&mut self.rejects, "weak_body");
            } else if adv_wick > max_adv_wick {
                bump(&mut self.rejects, "adv_wick");
            } else if vwap_align < min_vwap_bps {
                bump(&mut self.rejects, "vwap_against");
            } else if vol_sq > max_vol_squeeze {
                bump(&mut self.rejects, "vol_spike");
            } else if misp < min_mispricing_bps {
                bump(&mut self.rejects, "no_edge");
            } else if obi < min_obi_skew {
                bump(&mut self.rejects, "obi_against");
            } else {
                let tok = if is_up {
                    m.up_token_id.as_str()
                } else {
                    m.down_token_id.as_str()
                };
                let Some(b) = fresh_market_book_summary(ctx, mi, is_up, tok).filter(|x| x.fresh)
                else {
                    bump(&mut self.rejects, "book_stale");
                    continue;
                };
                if !b.has_bid || !b.has_ask || b.best_bid <= 0.0 || b.best_ask <= b.best_bid {
                    bump(&mut self.rejects, "book_stale");
                } else if (b.best_ask - b.best_bid) > (max_spread + 1e-9) {
                    bump(&mut self.rejects, "spread");
                } else if b.ask_depth < min_ask_depth {
                    bump(&mut self.rejects, "depth");
                } else {
                    let raw_q = if (b.best_ask - b.best_bid) >= 0.02 - 1e-9 {
                        (b.best_bid + 0.01).min(b.best_ask - 0.01)
                    } else {
                        b.best_bid
                    };
                    let qpx = round_cent_f64(raw_q);
                    if qpx < (b.best_ask - 1e-9) && qpx >= (px_min - 1e-9) && qpx <= (px_max + 1e-9)
                    {
                        self.round.record_attempt(cid, now_ms);
                        out.push(make_signal(
                            &self.name,
                            &self.account_id,
                            m,
                            is_up,
                            clamped_cent_decimal(qpx),
                            "kline-structure-edge-5m-maker",
                        ));
                    } else {
                        bump(&mut self.rejects, "px_band");
                    }
                }
            }
        }

        self.eval_thesis_death(ctx);
        out
    }
}
