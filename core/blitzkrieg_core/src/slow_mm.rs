//! Latency-tolerant passive market making (Slow-MM, 200ms–1000ms RTT).
//!
//! Designed for non-colocated networks where winning a 5ms cancel race is
//! impossible. Instead of quoting tight top-of-book and racing to cancel,
//! Slow-MM prices an explicit latency safety cushion (`k_lat * sigma_1s * sqrt(rtt_p95)`),
//! applies Avellaneda-Stoikov inventory skew bounded to `[0.01, 0.99]`,
//! enforces a requote deadband (hysteresis) + strict `post_only` in-flight
//! state machine, gates fresh quotes on [`HedgeMarketRegime`], and audits
//! fill quality via `+5s` and `+30s` markout feedback.
//!
//! Phase 0 scope (observation / shadow validation only — zero live funds):
//!  - [`SlowMmPreset`] & [`SlowMmConfig`]: 3 operator presets for 200–1000ms RTT.
//!  - [`RttTracker`]: rolling `p50` / `p95` RTT estimator + Dead-Man's Switch.
//!  - [`compute_quote_plan`]: latency-aware A-S reservation price & spread model.
//!  - [`ShadowMmSimulator`]: honest shadow simulator that models one-way wire
//!    latency (`PendingNew` and `PendingCancel` vulnerability), fill markouts
//!    at `+5s` / `+30s`, toxicity spread widening, and Phase 0 Go/No-Go report.

use crate::service::HedgeMarketRegime;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const MIN_PRICE: f64 = 0.01;
const MAX_PRICE: f64 = 0.99;
const TICK_SIZE: f64 = 0.01;
const MARKOUT_SHORT_MS: i64 = 5_000;
const MARKOUT_LONG_MS: i64 = 30_000;
const MAX_RTT_SAMPLES: usize = 128;
const MAX_MARKOUT_HISTORY: usize = 64;

/// Built-in Slow-MM presets aligned with `docs/SLOW_MARKET_MAKING_RFC.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlowMmPreset {
    /// 500–1000ms RTT: wider minimum spread, stronger latency cushion, higher deadband.
    ConservativeHighLatency,
    /// 200–500ms RTT: balanced spread, standard A-S inventory skew.
    BalancedMidLatency,
    /// 200–600ms RTT: tighter reward-band quoting with smaller clip & faster toxicity guard.
    RewardHarvester,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlowMmConfig {
    pub preset: SlowMmPreset,
    /// Minimum half-spread floor in probability points (e.g. `0.02` = 2¢).
    pub min_half_spread: f64,
    /// Maximum half-spread cap so quotes remain meaningful.
    pub max_half_spread: f64,
    /// Latency safety cushion multiplier `k_lat` applied to `sigma_1s * sqrt(rtt_p95_sec)`.
    pub latency_cushion_k: f64,
    /// Avellaneda-Stoikov risk aversion parameter `gamma`.
    pub gamma: f64,
    /// Minimum price drift required before cancelling and replacing a live quote (hysteresis).
    pub requote_deadband: f64,
    /// Maximum age of a live quote before periodic refresh (ms).
    pub max_quote_ttl_ms: i64,
    /// Base order size per side (in shares).
    pub base_order_shares: f64,
    /// Hard inventory cap per market (absolute shares).
    pub max_inventory_shares: f64,
    /// Stop quoting fresh orders when time-to-expiry is below this cutoff (seconds).
    pub expiry_cutoff_sec: i64,
    /// Dead-Man's Switch: pull all quotes if measured `RTT_p95` exceeds this threshold (ms).
    pub dead_man_rtt_ms: u64,
    /// Estimated maker rebate per filled share in USD (used in Phase 0 EV report; 0 if none).
    pub est_maker_rebate_per_share_usd: f64,
    /// Rolling `+30s` markout threshold (per-share probability points) below which toxicity widens spread.
    pub toxicity_markout_floor: f64,
    /// Cooldown duration (ms) when toxicity escalates severely.
    pub toxicity_cooldown_ms: i64,
}

impl SlowMmConfig {
    pub fn from_preset(preset: SlowMmPreset) -> Self {
        match preset {
            SlowMmPreset::ConservativeHighLatency => Self {
                preset,
                min_half_spread: 0.03,
                max_half_spread: 0.14,
                latency_cushion_k: 2.2,
                gamma: 0.35,
                requote_deadband: 0.02,
                max_quote_ttl_ms: 25_000,
                base_order_shares: 10.0,
                max_inventory_shares: 50.0,
                expiry_cutoff_sec: 60,
                dead_man_rtt_ms: 1_200,
                est_maker_rebate_per_share_usd: 0.001,
                toxicity_markout_floor: -0.010,
                toxicity_cooldown_ms: 60_000,
            },
            SlowMmPreset::BalancedMidLatency => Self {
                preset,
                min_half_spread: 0.02,
                max_half_spread: 0.12,
                latency_cushion_k: 1.6,
                gamma: 0.30,
                requote_deadband: 0.015,
                max_quote_ttl_ms: 20_000,
                base_order_shares: 15.0,
                max_inventory_shares: 80.0,
                expiry_cutoff_sec: 45,
                dead_man_rtt_ms: 1_200,
                est_maker_rebate_per_share_usd: 0.001,
                toxicity_markout_floor: -0.008,
                toxicity_cooldown_ms: 60_000,
            },
            SlowMmPreset::RewardHarvester => Self {
                preset,
                min_half_spread: 0.015,
                max_half_spread: 0.10,
                latency_cushion_k: 1.8,
                gamma: 0.40,
                requote_deadband: 0.015,
                max_quote_ttl_ms: 18_000,
                base_order_shares: 8.0,
                max_inventory_shares: 40.0,
                expiry_cutoff_sec: 60,
                dead_man_rtt_ms: 1_000,
                est_maker_rebate_per_share_usd: 0.002,
                toxicity_markout_floor: -0.006,
                toxicity_cooldown_ms: 90_000,
            },
        }
    }
}

impl Default for SlowMmConfig {
    fn default() -> Self {
        Self::from_preset(SlowMmPreset::BalancedMidLatency)
    }
}

/// Rolling API round-trip latency tracker (`p50` / `p95` in milliseconds).
#[derive(Debug, Clone, Default)]
pub struct RttTracker {
    samples: VecDeque<u64>,
}

impl RttTracker {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(MAX_RTT_SAMPLES),
        }
    }

    pub fn record(&mut self, rtt_ms: u64) {
        if rtt_ms == 0 {
            return;
        }
        if self.samples.len() >= MAX_RTT_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(rtt_ms);
    }

    pub fn p50_ms(&self) -> u64 {
        self.percentile(0.50)
    }

    pub fn p95_ms(&self) -> u64 {
        self.percentile(0.95)
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    fn percentile(&self, p: f64) -> u64 {
        if self.samples.is_empty() {
            return 0;
        }
        let mut sorted: Vec<u64> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() as f64 * p).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1);
        sorted[idx]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteSide {
    Bid,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotePullReason {
    RegimeTrendShock,
    ExpiryGammaShield,
    DeadManRttExceeded,
    ToxicityCooldown,
    InvalidBook,
}

/// Single-tick market observation fed into the Slow-MM pricing & shadow engine.
#[derive(Debug, Clone, Copy)]
pub struct MarketTick {
    pub ts_ms: i64,
    pub best_bid: Decimal,
    pub best_ask: Decimal,
    /// Realized 1-second mid-price standard deviation in probability points (e.g. `0.012`).
    pub sigma_1s: f64,
    /// Seconds remaining until binary market expiry (use e.g. `3600` for 1h markets).
    pub time_left_sec: i64,
    pub regime: HedgeMarketRegime,
    /// Measured API RTT at this tick (ms).
    pub rtt_ms: u64,
}

impl MarketTick {
    pub fn mid_f64(&self) -> Option<f64> {
        let b = self.best_bid.to_f64()?;
        let a = self.best_ask.to_f64()?;
        if !b.is_finite() || !a.is_finite() || b <= 0.0 || a <= 0.0 || a < b {
            return None;
        }
        Some((b + a) * 0.5)
    }
}

/// Target two-sided quote plan produced by [`compute_quote_plan`].
#[derive(Debug, Clone, PartialEq)]
pub struct QuotePlan {
    pub reservation_price: Decimal,
    pub half_spread: Decimal,
    pub bid_price: Option<Decimal>,
    pub bid_shares: f64,
    pub ask_price: Option<Decimal>,
    pub ask_shares: f64,
    pub pull_reason: Option<QuotePullReason>,
}

/// Compute latency-aware Avellaneda-Stoikov two-sided quotes bounded to `[0.01, 0.99]`.
pub fn compute_quote_plan(
    cfg: &SlowMmConfig,
    tick: &MarketTick,
    inventory_shares: f64,
    rtt_p95_ms: u64,
    toxicity_mult: f64,
    in_toxicity_cooldown: bool,
) -> QuotePlan {
    let empty = |reason: QuotePullReason| QuotePlan {
        reservation_price: dec!(0.50),
        half_spread: Decimal::ZERO,
        bid_price: None,
        bid_shares: 0.0,
        ask_price: None,
        ask_shares: 0.0,
        pull_reason: Some(reason),
    };

    if tick.regime == HedgeMarketRegime::TrendShock {
        return empty(QuotePullReason::RegimeTrendShock);
    }
    if tick.time_left_sec < cfg.expiry_cutoff_sec {
        return empty(QuotePullReason::ExpiryGammaShield);
    }
    if rtt_p95_ms > cfg.dead_man_rtt_ms {
        return empty(QuotePullReason::DeadManRttExceeded);
    }
    if in_toxicity_cooldown {
        return empty(QuotePullReason::ToxicityCooldown);
    }

    let Some(mid) = tick.mid_f64() else {
        return empty(QuotePullReason::InvalidBook);
    };
    let best_bid = tick.best_bid.to_f64().unwrap_or(mid);
    let best_ask = tick.best_ask.to_f64().unwrap_or(mid);

    let sigma = tick.sigma_1s.max(0.001);
    // Variance over remaining horizon (capped at 600s so multi-day events stay bounded).
    let horizon_var = sigma * sigma * (tick.time_left_sec.max(1) as f64).min(600.0);
    let max_inv = cfg.max_inventory_shares.max(1.0);
    let inv_ratio = (inventory_shares / max_inv).clamp(-1.5, 1.5);

    // Avellaneda-Stoikov inventory skew: positive inventory lowers reservation price to encourage sells.
    let skew = inv_ratio * cfg.gamma * horizon_var;
    let reservation = (mid - skew).clamp(MIN_PRICE, MAX_PRICE);

    let rtt_sec = (rtt_p95_ms.max(1) as f64) / 1_000.0;
    let latency_cushion = cfg.latency_cushion_k * sigma * rtt_sec.sqrt();
    let base_as_half = 0.5 * cfg.gamma * horizon_var;

    let regime_mult = match tick.regime {
        HedgeMarketRegime::Chop => 1.0,
        HedgeMarketRegime::Transition => 1.35,
        HedgeMarketRegime::TrendShock => unreachable!(),
    };
    let tox_mult = toxicity_mult.clamp(1.0, 2.5);

    let raw_half =
        (base_as_half + latency_cushion).max(cfg.min_half_spread) * regime_mult * tox_mult;
    let half_spread = raw_half.clamp(cfg.min_half_spread, cfg.max_half_spread);

    let size_regime_scale = if tick.regime == HedgeMarketRegime::Transition {
        0.5
    } else {
        1.0
    };

    // 3-tier inventory gating:
    //  - |ratio| < 0.40: symmetric base size
    //  - 0.40 <= |ratio| < 0.80: halve overweight side, keep underweight side full
    //  - |ratio| >= 0.80: halt overweight side completely
    let abs_ratio = inv_ratio.abs();
    let (mut bid_shares, mut ask_shares) = (
        cfg.base_order_shares * size_regime_scale,
        cfg.base_order_shares * size_regime_scale,
    );
    let mut bid_extra_offset = 0.0;
    let mut ask_extra_offset = 0.0;

    if inventory_shares > 0.0 {
        if abs_ratio >= 0.80 {
            bid_shares = 0.0;
        } else if abs_ratio >= 0.40 {
            bid_shares *= 0.5;
            bid_extra_offset = TICK_SIZE;
        }
    } else if inventory_shares < 0.0 {
        if abs_ratio >= 0.80 {
            ask_shares = 0.0;
        } else if abs_ratio >= 0.40 {
            ask_shares *= 0.5;
            ask_extra_offset = TICK_SIZE;
        }
    }

    // Post-only clamping: bid strictly below best_ask, ask strictly above best_bid.
    let raw_bid = floor_tick(reservation - half_spread - bid_extra_offset)
        .min(floor_tick(best_ask - TICK_SIZE))
        .clamp(MIN_PRICE, MAX_PRICE);
    let raw_ask = ceil_tick(reservation + half_spread + ask_extra_offset)
        .max(ceil_tick(best_bid + TICK_SIZE))
        .clamp(MIN_PRICE, MAX_PRICE);

    let (bid_price, ask_price) = if raw_bid < raw_ask {
        (
            (bid_shares > 0.0).then(|| to_dec2(raw_bid)),
            (ask_shares > 0.0).then(|| to_dec2(raw_ask)),
        )
    } else {
        (None, None)
    };

    QuotePlan {
        reservation_price: to_dec4(reservation),
        half_spread: to_dec4(half_spread),
        bid_price,
        bid_shares: if bid_price.is_some() { bid_shares } else { 0.0 },
        ask_price,
        ask_shares: if ask_price.is_some() { ask_shares } else { 0.0 },
        pull_reason: None,
    }
}

#[derive(Debug, Clone)]
enum SideOrderState {
    Empty,
    PendingNew {
        price: Decimal,
        shares: f64,
        activates_at_ms: i64,
    },
    Live {
        price: Decimal,
        shares: f64,
        placed_at_ms: i64,
    },
    /// Cancel sent on the wire; order remains VULNERABLE to adverse fills until `cancels_at_ms`.
    PendingCancel {
        price: Decimal,
        shares: f64,
        cancels_at_ms: i64,
    },
}

#[derive(Debug, Clone)]
struct PendingMarkout {
    side: QuoteSide,
    fill_price: f64,
    shares: f64,
    fill_ts_ms: i64,
    eval_5s_done: bool,
    eval_30s_done: bool,
}

/// Phase 0 Shadow Market-Making Go/No-Go evaluation summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlowMmReport {
    pub preset: SlowMmPreset,
    pub total_ticks: u64,
    pub quotes_submitted: u64,
    pub quotes_cancelled: u64,
    pub post_only_rejects: u64,
    pub total_fills: u64,
    /// Fills that occurred while a cancel was already in-flight (latency adverse selection).
    pub in_flight_adverse_fills: u64,
    pub final_inventory_shares: f64,
    pub realized_and_mtm_pnl_usd: f64,
    pub est_maker_rebate_usd: f64,
    pub net_ev_with_rebate_usd: f64,
    pub mean_markout_5s_cents: f64,
    pub mean_markout_30s_cents: f64,
    pub rtt_p50_ms: u64,
    pub rtt_p95_ms: u64,
    pub toxicity_multiplier: f64,
    pub go_no_go_passed: bool,
}

/// Honest Phase 0 shadow simulator modeling wire delay, post-only rejection,
/// in-flight cancel vulnerability, and `+5s / +30s` markout feedback.
#[derive(Debug, Clone)]
pub struct ShadowMmSimulator {
    cfg: SlowMmConfig,
    rtt: RttTracker,
    bid: SideOrderState,
    ask: SideOrderState,
    inventory_shares: f64,
    cash_usd: f64,
    last_mid: f64,
    total_ticks: u64,
    quotes_submitted: u64,
    quotes_cancelled: u64,
    post_only_rejects: u64,
    total_fills: u64,
    in_flight_adverse_fills: u64,
    pending_markouts: VecDeque<PendingMarkout>,
    markout_5s_history: VecDeque<f64>,
    markout_30s_history: VecDeque<f64>,
    toxicity_mult: f64,
    toxicity_cooldown_until_ms: i64,
}

impl ShadowMmSimulator {
    pub fn new(cfg: SlowMmConfig) -> Self {
        Self {
            cfg,
            rtt: RttTracker::new(),
            bid: SideOrderState::Empty,
            ask: SideOrderState::Empty,
            inventory_shares: 0.0,
            cash_usd: 0.0,
            last_mid: 0.50,
            total_ticks: 0,
            quotes_submitted: 0,
            quotes_cancelled: 0,
            post_only_rejects: 0,
            total_fills: 0,
            in_flight_adverse_fills: 0,
            pending_markouts: VecDeque::new(),
            markout_5s_history: VecDeque::with_capacity(MAX_MARKOUT_HISTORY),
            markout_30s_history: VecDeque::with_capacity(MAX_MARKOUT_HISTORY),
            toxicity_mult: 1.0,
            toxicity_cooldown_until_ms: 0,
        }
    }

    pub fn on_tick(&mut self, tick: &MarketTick) -> QuotePlan {
        self.total_ticks = self.total_ticks.saturating_add(1);
        self.rtt.record(tick.rtt_ms);
        let one_way_ms = (tick.rtt_ms.max(2) / 2) as i64;

        if let Some(mid) = tick.mid_f64() {
            self.last_mid = mid;
            self.evaluate_markouts(tick.ts_ms, mid);
        }

        // 1. Advance in-flight state transitions (PendingNew -> Live, PendingCancel -> Empty)
        //    and check passive fills against the current orderbook.
        //    CRITICAL: check fills BEFORE PendingCancel completes if ts_ms < cancels_at_ms!
        self.advance_and_fill_side(QuoteSide::Bid, tick);
        self.advance_and_fill_side(QuoteSide::Ask, tick);

        // 2. Compute desired latency-aware quote plan.
        let rtt_p95 = self.rtt.p95_ms().max(tick.rtt_ms);
        let in_cooldown = tick.ts_ms < self.toxicity_cooldown_until_ms;
        let plan = compute_quote_plan(
            &self.cfg,
            tick,
            self.inventory_shares,
            rtt_p95,
            self.toxicity_mult,
            in_cooldown,
        );

        // 3. Reconcile resting orders with hysteresis deadband.
        self.reconcile_side(
            QuoteSide::Bid,
            plan.bid_price,
            plan.bid_shares,
            tick.ts_ms,
            one_way_ms,
        );
        self.reconcile_side(
            QuoteSide::Ask,
            plan.ask_price,
            plan.ask_shares,
            tick.ts_ms,
            one_way_ms,
        );

        plan
    }

    pub fn inventory_shares(&self) -> f64 {
        self.inventory_shares
    }

    pub fn report(&self) -> SlowMmReport {
        let mtm_pnl = self.cash_usd + self.inventory_shares * self.last_mid;
        let rebate = (self.total_fills as f64)
            * self.cfg.base_order_shares
            * self.cfg.est_maker_rebate_per_share_usd;
        let net_ev = mtm_pnl + rebate;
        let m5 = mean(&self.markout_5s_history) * 100.0;
        let m30 = mean(&self.markout_30s_history) * 100.0;
        let go_no_go_passed = self.total_fills > 0 && net_ev > 0.0 && m30 >= -0.5;

        SlowMmReport {
            preset: self.cfg.preset,
            total_ticks: self.total_ticks,
            quotes_submitted: self.quotes_submitted,
            quotes_cancelled: self.quotes_cancelled,
            post_only_rejects: self.post_only_rejects,
            total_fills: self.total_fills,
            in_flight_adverse_fills: self.in_flight_adverse_fills,
            final_inventory_shares: round4(self.inventory_shares),
            realized_and_mtm_pnl_usd: round4(mtm_pnl),
            est_maker_rebate_usd: round4(rebate),
            net_ev_with_rebate_usd: round4(net_ev),
            mean_markout_5s_cents: round4(m5),
            mean_markout_30s_cents: round4(m30),
            rtt_p50_ms: self.rtt.p50_ms(),
            rtt_p95_ms: self.rtt.p95_ms(),
            toxicity_multiplier: round4(self.toxicity_mult),
            go_no_go_passed,
        }
    }

    fn advance_and_fill_side(&mut self, side: QuoteSide, tick: &MarketTick) {
        let current = match side {
            QuoteSide::Bid => std::mem::replace(&mut self.bid, SideOrderState::Empty),
            QuoteSide::Ask => std::mem::replace(&mut self.ask, SideOrderState::Empty),
        };

        let next = match current {
            SideOrderState::Empty => SideOrderState::Empty,
            SideOrderState::PendingNew {
                price,
                shares,
                activates_at_ms,
            } => {
                if tick.ts_ms < activates_at_ms {
                    SideOrderState::PendingNew {
                        price,
                        shares,
                        activates_at_ms,
                    }
                } else if would_cross_post_only(side, price, tick.best_bid, tick.best_ask) {
                    self.post_only_rejects = self.post_only_rejects.saturating_add(1);
                    SideOrderState::Empty
                } else {
                    SideOrderState::Live {
                        price,
                        shares,
                        placed_at_ms: tick.ts_ms,
                    }
                }
            }
            SideOrderState::Live {
                price,
                shares,
                placed_at_ms,
            } => {
                if book_crosses_resting(side, price, tick.best_bid, tick.best_ask) {
                    self.record_fill(side, price, shares, tick.ts_ms, false);
                    SideOrderState::Empty
                } else {
                    SideOrderState::Live {
                        price,
                        shares,
                        placed_at_ms,
                    }
                }
            }
            SideOrderState::PendingCancel {
                price,
                shares,
                cancels_at_ms,
            } => {
                if tick.ts_ms < cancels_at_ms {
                    // Cancel is STILL on the wire: order can be picked off by toxic flow!
                    if book_crosses_resting(side, price, tick.best_bid, tick.best_ask) {
                        self.record_fill(side, price, shares, tick.ts_ms, true);
                        SideOrderState::Empty
                    } else {
                        SideOrderState::PendingCancel {
                            price,
                            shares,
                            cancels_at_ms,
                        }
                    }
                } else {
                    // Cancel landed: transition to Empty so reconcile_side quotes at the fresh plan.
                    SideOrderState::Empty
                }
            }
        };

        match side {
            QuoteSide::Bid => self.bid = next,
            QuoteSide::Ask => self.ask = next,
        }
    }

    fn reconcile_side(
        &mut self,
        side: QuoteSide,
        target_price: Option<Decimal>,
        target_shares: f64,
        now_ms: i64,
        one_way_ms: i64,
    ) {
        let current = match side {
            QuoteSide::Bid => std::mem::replace(&mut self.bid, SideOrderState::Empty),
            QuoteSide::Ask => std::mem::replace(&mut self.ask, SideOrderState::Empty),
        };

        let next = match (current, target_price) {
            (SideOrderState::Empty, Some(px)) if target_shares > 0.0 => {
                self.quotes_submitted = self.quotes_submitted.saturating_add(1);
                SideOrderState::PendingNew {
                    price: px,
                    shares: target_shares,
                    activates_at_ms: now_ms.saturating_add(one_way_ms),
                }
            }
            (
                SideOrderState::Live {
                    price,
                    shares,
                    placed_at_ms: _,
                },
                None,
            ) => {
                self.quotes_cancelled = self.quotes_cancelled.saturating_add(1);
                SideOrderState::PendingCancel {
                    price,
                    shares,
                    cancels_at_ms: now_ms.saturating_add(one_way_ms),
                }
            }
            (
                SideOrderState::Live {
                    price,
                    shares,
                    placed_at_ms,
                },
                Some(target_px),
            ) => {
                let drift = (target_px - price).abs().to_f64().unwrap_or(0.0);
                let expired = now_ms.saturating_sub(placed_at_ms) >= self.cfg.max_quote_ttl_ms;
                if drift >= self.cfg.requote_deadband || expired {
                    self.quotes_cancelled = self.quotes_cancelled.saturating_add(1);
                    SideOrderState::PendingCancel {
                        price,
                        shares,
                        cancels_at_ms: now_ms.saturating_add(one_way_ms),
                    }
                } else {
                    SideOrderState::Live {
                        price,
                        shares,
                        placed_at_ms,
                    }
                }
            }
            (other, _) => other,
        };

        match side {
            QuoteSide::Bid => self.bid = next,
            QuoteSide::Ask => self.ask = next,
        }
    }

    fn record_fill(
        &mut self,
        side: QuoteSide,
        price: Decimal,
        shares: f64,
        ts_ms: i64,
        was_in_flight_cancel: bool,
    ) {
        let px = price.to_f64().unwrap_or(0.50);
        self.total_fills = self.total_fills.saturating_add(1);
        if was_in_flight_cancel {
            self.in_flight_adverse_fills = self.in_flight_adverse_fills.saturating_add(1);
        }
        match side {
            QuoteSide::Bid => {
                self.inventory_shares += shares;
                self.cash_usd -= px * shares;
            }
            QuoteSide::Ask => {
                self.inventory_shares -= shares;
                self.cash_usd += px * shares;
            }
        }
        self.pending_markouts.push_back(PendingMarkout {
            side,
            fill_price: px,
            shares,
            fill_ts_ms: ts_ms,
            eval_5s_done: false,
            eval_30s_done: false,
        });
    }

    fn evaluate_markouts(&mut self, now_ms: i64, current_mid: f64) {
        let mut updated_30s = false;
        for pm in &mut self.pending_markouts {
            let elapsed = now_ms.saturating_sub(pm.fill_ts_ms);
            let edge_per_share = match pm.side {
                QuoteSide::Bid => current_mid - pm.fill_price,
                QuoteSide::Ask => pm.fill_price - current_mid,
            };
            let _ = pm.shares;
            if !pm.eval_5s_done && elapsed >= MARKOUT_SHORT_MS {
                pm.eval_5s_done = true;
                push_capped(&mut self.markout_5s_history, edge_per_share);
            }
            if !pm.eval_30s_done && elapsed >= MARKOUT_LONG_MS {
                pm.eval_30s_done = true;
                push_capped(&mut self.markout_30s_history, edge_per_share);
                updated_30s = true;
            }
        }
        while self
            .pending_markouts
            .front()
            .is_some_and(|m| m.eval_30s_done)
        {
            self.pending_markouts.pop_front();
        }
        if updated_30s && self.markout_30s_history.len() >= 3 {
            let avg_30s = mean(&self.markout_30s_history);
            if avg_30s < self.cfg.toxicity_markout_floor * 2.0 {
                self.toxicity_mult = (self.toxicity_mult + 0.35).min(2.5);
                self.toxicity_cooldown_until_ms =
                    now_ms.saturating_add(self.cfg.toxicity_cooldown_ms);
            } else if avg_30s < self.cfg.toxicity_markout_floor {
                self.toxicity_mult = (self.toxicity_mult + 0.20).min(2.5);
            } else if avg_30s > 0.0 {
                self.toxicity_mult = (self.toxicity_mult - 0.10).max(1.0);
            }
        }
    }
}

fn would_cross_post_only(
    side: QuoteSide,
    price: Decimal,
    best_bid: Decimal,
    best_ask: Decimal,
) -> bool {
    match side {
        QuoteSide::Bid => price >= best_ask,
        QuoteSide::Ask => price <= best_bid,
    }
}

fn book_crosses_resting(
    side: QuoteSide,
    resting_price: Decimal,
    best_bid: Decimal,
    best_ask: Decimal,
) -> bool {
    match side {
        // Our resting bid gets filled when market ask drops to/through our bid.
        QuoteSide::Bid => best_ask <= resting_price,
        // Our resting ask gets filled when market bid rises to/through our ask.
        QuoteSide::Ask => best_bid >= resting_price,
    }
}

fn floor_tick(v: f64) -> f64 {
    ((v + 1e-9) / TICK_SIZE).floor() * TICK_SIZE
}

fn ceil_tick(v: f64) -> f64 {
    ((v - 1e-9) / TICK_SIZE).ceil() * TICK_SIZE
}

fn to_dec2(v: f64) -> Decimal {
    let cents = (v * 100.0).round() as i64;
    Decimal::new(cents, 2)
}

fn to_dec4(v: f64) -> Decimal {
    let bps = (v * 10_000.0).round() as i64;
    Decimal::new(bps, 4)
}

fn push_capped(q: &mut VecDeque<f64>, v: f64) {
    if q.len() >= MAX_MARKOUT_HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

fn mean(q: &VecDeque<f64>) -> f64 {
    if q.is_empty() {
        return 0.0;
    }
    q.iter().sum::<f64>() / (q.len() as f64)
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tick(ts_ms: i64, bid: Decimal, ask: Decimal, rtt_ms: u64) -> MarketTick {
        MarketTick {
            ts_ms,
            best_bid: bid,
            best_ask: ask,
            sigma_1s: 0.015,
            time_left_sec: 300,
            regime: HedgeMarketRegime::Chop,
            rtt_ms,
        }
    }

    #[test]
    fn latency_cushion_widens_half_spread_monotonically_with_rtt() {
        let cfg = SlowMmConfig::from_preset(SlowMmPreset::BalancedMidLatency);
        let tick = sample_tick(1_000, dec!(0.49), dec!(0.51), 200);
        let q_200 = compute_quote_plan(&cfg, &tick, 0.0, 200, 1.0, false);
        let q_800 = compute_quote_plan(&cfg, &tick, 0.0, 800, 1.0, false);
        assert!(q_800.half_spread > q_200.half_spread);
        assert!(q_800.bid_price.unwrap() <= q_200.bid_price.unwrap());
        assert!(q_800.ask_price.unwrap() >= q_200.ask_price.unwrap());
    }

    #[test]
    fn inventory_skew_shifts_quotes_and_halts_overweight_side_at_80pct_cap() {
        let cfg = SlowMmConfig::from_preset(SlowMmPreset::BalancedMidLatency);
        let tick = sample_tick(1_000, dec!(0.49), dec!(0.51), 400);

        let neutral = compute_quote_plan(&cfg, &tick, 0.0, 400, 1.0, false);
        let long_mid = compute_quote_plan(&cfg, &tick, 40.0, 400, 1.0, false);
        assert!(long_mid.reservation_price < neutral.reservation_price);
        assert!(long_mid.bid_shares < neutral.bid_shares);
        assert_eq!(long_mid.ask_shares, neutral.ask_shares);

        // At >= 80% max inventory (64 / 80), bid side shuts off completely
        let long_heavy = compute_quote_plan(&cfg, &tick, 68.0, 400, 1.0, false);
        assert!(long_heavy.bid_price.is_none());
        assert_eq!(long_heavy.bid_shares, 0.0);
        assert!(long_heavy.ask_price.is_some());
    }

    #[test]
    fn guards_pull_all_quotes_on_trend_shock_expiry_or_dead_man_rtt() {
        let cfg = SlowMmConfig::from_preset(SlowMmPreset::ConservativeHighLatency);

        let mut shock_tick = sample_tick(1_000, dec!(0.49), dec!(0.51), 500);
        shock_tick.regime = HedgeMarketRegime::TrendShock;
        let q_shock = compute_quote_plan(&cfg, &shock_tick, 0.0, 500, 1.0, false);
        assert_eq!(q_shock.pull_reason, Some(QuotePullReason::RegimeTrendShock));
        assert!(q_shock.bid_price.is_none() && q_shock.ask_price.is_none());

        let mut expiry_tick = sample_tick(1_000, dec!(0.49), dec!(0.51), 500);
        expiry_tick.time_left_sec = 45; // < 60s cutoff
        let q_exp = compute_quote_plan(&cfg, &expiry_tick, 0.0, 500, 1.0, false);
        assert_eq!(q_exp.pull_reason, Some(QuotePullReason::ExpiryGammaShield));

        let normal_tick = sample_tick(1_000, dec!(0.49), dec!(0.51), 1_500);
        let q_rtt = compute_quote_plan(&cfg, &normal_tick, 0.0, 1_500, 1.0, false);
        assert_eq!(q_rtt.pull_reason, Some(QuotePullReason::DeadManRttExceeded));
    }

    #[test]
    fn hysteresis_deadband_suppresses_cancel_churn_on_small_noise() {
        let cfg = SlowMmConfig::from_preset(SlowMmPreset::ConservativeHighLatency);
        let mut sim = ShadowMmSimulator::new(cfg);

        // Initial quote submitted at t=0, activates after 300ms (rtt=600ms)
        sim.on_tick(&sample_tick(0, dec!(0.49), dec!(0.51), 600));
        sim.on_tick(&sample_tick(400, dec!(0.49), dec!(0.51), 600));
        assert_eq!(sim.report().quotes_submitted, 2);
        assert_eq!(sim.report().quotes_cancelled, 0);

        // Small 1-cent mid wiggle within 2-cent deadband must NOT trigger cancel/replace
        sim.on_tick(&sample_tick(2_000, dec!(0.50), dec!(0.52), 600));
        sim.on_tick(&sample_tick(4_000, dec!(0.49), dec!(0.51), 600));
        assert_eq!(sim.report().quotes_cancelled, 0);
    }

    #[test]
    fn shadow_sim_honestly_captures_in_flight_cancel_adverse_fill_and_negative_markout() {
        let cfg = SlowMmConfig::from_preset(SlowMmPreset::BalancedMidLatency);
        let mut sim = ShadowMmSimulator::new(cfg);

        // Quote placed at t=0 (rtt=800ms -> one-way=400ms), becomes Live at t=500ms
        sim.on_tick(&sample_tick(0, dec!(0.49), dec!(0.51), 800));
        sim.on_tick(&sample_tick(500, dec!(0.49), dec!(0.51), 800));

        // At t=1000ms, TrendShock triggers cancel (will not land until t=1400ms)
        let mut shock = sample_tick(1_000, dec!(0.49), dec!(0.51), 800);
        shock.regime = HedgeMarketRegime::TrendShock;
        sim.on_tick(&shock);

        // At t=1200ms (cancel STILL in flight!), market crashes through our resting bid
        let mut crash = sample_tick(1_200, dec!(0.35), dec!(0.37), 800);
        crash.regime = HedgeMarketRegime::TrendShock;
        sim.on_tick(&crash);

        // 35s later, price stays crashed -> negative +5s and +30s markout recorded
        sim.on_tick(&sample_tick(7_000, dec!(0.35), dec!(0.37), 800));
        sim.on_tick(&sample_tick(35_000, dec!(0.35), dec!(0.37), 800));

        let rep = sim.report();
        assert_eq!(rep.total_fills, 1);
        assert_eq!(rep.in_flight_adverse_fills, 1);
        assert!(rep.mean_markout_5s_cents < 0.0);
        assert!(rep.mean_markout_30s_cents < 0.0);
        assert!(!rep.go_no_go_passed);
    }

    #[test]
    fn choppy_range_bound_oscillation_produces_positive_ev_and_passes_phase0_gate() {
        let cfg = SlowMmConfig::from_preset(SlowMmPreset::BalancedMidLatency);
        let mut sim = ShadowMmSimulator::new(cfg);

        // Establish live quotes around mid=0.50 (with rtt=500ms -> half-spread ~0.02, bid~0.48, ask~0.52)
        sim.on_tick(&sample_tick(0, dec!(0.49), dec!(0.51), 500));
        sim.on_tick(&sample_tick(400, dec!(0.49), dec!(0.51), 500));

        // Market dips briefly to 0.45/0.47 (fills our bid ~0.48) then reverts to 0.50
        sim.on_tick(&sample_tick(1_000, dec!(0.45), dec!(0.47), 500));
        sim.on_tick(&sample_tick(6_500, dec!(0.49), dec!(0.51), 500));
        // Allow replacement ask quote (one-way 250ms) to activate before bounce
        sim.on_tick(&sample_tick(7_000, dec!(0.49), dec!(0.51), 500));
        // Market bounces to 0.53/0.55 (fills our ask ~0.52) then reverts to 0.50
        sim.on_tick(&sample_tick(8_000, dec!(0.53), dec!(0.55), 500));
        sim.on_tick(&sample_tick(14_000, dec!(0.49), dec!(0.51), 500));
        // Advance past +30s markout window at stable 0.50 mid
        sim.on_tick(&sample_tick(45_000, dec!(0.49), dec!(0.51), 500));

        let rep = sim.report();
        assert!(rep.total_fills >= 2);
        assert_eq!(rep.in_flight_adverse_fills, 0);
        assert!(rep.realized_and_mtm_pnl_usd > 0.0);
        assert!(rep.mean_markout_30s_cents > 0.0);
        assert!(rep.go_no_go_passed);
    }
}
