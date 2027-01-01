//! Unified, mode-agnostic Smart Position Sizing engine for binary prediction
//! markets.
//!
//! Replaces the ad-hoc multi-factor sizing chain with five orthogonal,
//! non-contradictory pillars:
//! 1. **Strategy structural prior** — reflects verified structural edge and
//!    adverse-selection profile per strategy archetype.
//! 2. **Binary gamma time-window curve** — scaled proportionally to round
//!    duration so mid-round low-gamma windows receive full conviction while
//!    high-gamma whipsaw windows are compressed.
//! 3. **Unified binary payoff & variance curve** — single source of truth
//!    across cheap convexity, coin-flip max variance, mid-band momentum, core
//!    favorites, and extreme negative-skew tails.
//! 4. **Unified volatility & microstructure bucket** — combines spot regime,
//!    online causal token `MarketRegime`, and spot whipsaw turbulence via
//!    `min()` (never double-counting volatility) plus L2 OBI guards.
//! 5. **Causal per-strategy Bayesian performance & portfolio risk guards** —
//!    Bayesian-shrunk rolling realized return per `(strategy, account)`,
//!    smooth Fair-Value Kelly calibration tilt, drawdown, lifecycle probation,
//!    portfolio correlation/concentration, and L2 depth participation caps.
//!
//! Design invariants:
//! - Pure deterministic `Decimal` arithmetic with zero I/O, zero wall-clock
//!   access, and zero `Mode` branching (Live, Dry, and Backtest share the
//!   exact same sizing code path).
//! - Final combined scale is strictly bounded in `[scale_floor, 1.00]`:
//!   smart sizing allocates within the operator's configured budget ceiling
//!   and never silently amplifies above `size_pct` / `max_shares`.
//! - Outputs whole-integer binary contract shares only and honors venue
//!   minimum lot floors via [`FloorSkipRule`].

use blitzkrieg_market_api::unified_execution::floor_binary_shares;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::collections::VecDeque;
use strategy_logic::market_regime::{
    MarketRegimeConfig, PRICE_TICK, Regime, WindowStats, regime_from_stats,
};

use crate::service::policies::FloorSkipRule;

/// O(1)-amortized online token mid-price regime tracker bit-identical to
/// `strategy_logic::market_regime::MarketRegime` without scanning up to 4,096
/// samples on every L2 book update.
#[derive(Debug, Clone)]
pub struct FastTokenRegime {
    config: MarketRegimeConfig,
    samples: VecDeque<(i64, Decimal)>,
    running_path: Decimal,
    state: Regime,
    pending: Option<Regime>,
    pending_count: u32,
}

impl FastTokenRegime {
    pub fn new(config: MarketRegimeConfig) -> Self {
        Self {
            config,
            samples: VecDeque::new(),
            running_path: Decimal::ZERO,
            state: Regime::default(),
            pending: None,
            pending_count: 0,
        }
    }

    pub fn state(&self) -> Regime {
        self.state
    }

    /// Feed one mid-price sample in O(1) amortized time and return the
    /// hysteresis-confirmed regime.
    pub fn on_price(&mut self, at_ms: i64, mid: Decimal) -> Regime {
        if let Some(&(_, prev_mid)) = self.samples.back() {
            self.running_path += (mid - prev_mid).abs();
        }
        self.samples.push_back((at_ms, mid));

        let edge = at_ms - self.config.window_ms;
        let mut pruned = false;
        while let Some(&(front_ts, front_mid)) = self.samples.front() {
            if front_ts < edge {
                self.samples.pop_front();
                pruned = true;
                if let Some(&(_, next_mid)) = self.samples.front() {
                    self.running_path =
                        (self.running_path - (next_mid - front_mid).abs()).max(Decimal::ZERO);
                } else {
                    self.running_path = Decimal::ZERO;
                }
            } else {
                break;
            }
        }
        while self.samples.len() > self.config.max_samples {
            if let Some((_, front_mid)) = self.samples.pop_front() {
                pruned = true;
                if let Some(&(_, next_mid)) = self.samples.front() {
                    self.running_path =
                        (self.running_path - (next_mid - front_mid).abs()).max(Decimal::ZERO);
                } else {
                    self.running_path = Decimal::ZERO;
                }
            }
        }
        if pruned && self.samples.len() <= 1 {
            self.running_path = Decimal::ZERO;
        }

        let net = match (self.samples.front(), self.samples.back()) {
            (Some(&(_, first)), Some(&(_, last))) => last - first,
            _ => Decimal::ZERO,
        };
        let steps = self.samples.len().saturating_sub(1);
        let efficiency = if self.running_path.is_zero() {
            Decimal::ZERO
        } else {
            net / self.running_path
        };
        let mad = if steps == 0 {
            Decimal::ZERO
        } else {
            self.running_path / Decimal::from(steps)
        };
        let stats = WindowStats {
            net_ticks: net / PRICE_TICK,
            efficiency,
            mad_ticks: mad / PRICE_TICK,
            samples: self.samples.len(),
        };
        let raw = regime_from_stats(&stats, &self.config);
        if raw == self.state {
            self.pending = None;
            self.pending_count = 0;
        } else {
            if self.pending != Some(raw) {
                self.pending = Some(raw);
                self.pending_count = 0;
            }
            self.pending_count += 1;
            if self.pending_count >= self.config.confirmations.max(1) {
                self.state = raw;
                self.pending = None;
                self.pending_count = 0;
            }
        }
        self.state
    }
}

/// Rolling window of recent closed trades used for per-strategy Bayesian
/// performance shrinkage.
pub const PERF_WINDOW_TRADES: usize = 12;

/// Bayesian shrinkage prior weight (in pseudo-trades anchored at 0% EV) so
/// cold-start and small-sample strategies never swing wildly on 1-2 outcomes.
pub const PERF_PRIOR_WEIGHT: usize = 6;

/// Soft floor for Smart-Routed directional strategies so toxic gamma/volatile
/// setups can compress cleanly while A+ setups deploy full conviction budget.
pub const SMART_ROUTE_SCALE_FLOOR: Decimal = dec!(0.18);

/// Default floor for manual (non-Auto-Route) sizing.
pub const MANUAL_SCALE_FLOOR: Decimal = dec!(0.15);

/// Floor for manual contrarian strategies.
pub const MANUAL_CONTRARIAN_SCALE_FLOOR: Decimal = dec!(0.06);

/// High-level sizing archetype for a strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyArchetype {
    /// Core directional momentum/breakout takers (`early_impulse_5m_taker`,
    /// `btc_vol_breakout_5m_taker`, `mid_band_impulse_5m_taker`).
    PrimaryBreakoutTaker,
    /// Spread/liquidity capture maker (`thin_book_spread_5m_maker`).
    ThinBookMaker,
    /// Contrarian mean-reversion engines (`mid_reversion_5m_taker`,
    /// `reversion_fade_5m_maker`).
    Contrarian,
    /// Late-round confirmation taker (`sol_xrp_late_confirm_taker`).
    LateConfirmTaker,
    /// Elevated-volatility / panic-flight passive makers.
    DefensiveMaker,
    /// Other managed directional `*_maker`, `*_taker`, or `mined_*` strategies.
    StandardDirectional,
    /// Neutral/exempt strategies (`pair_*`, `*market_maker*`, `*slow_mm*`, or
    /// custom non-directional strategies).
    Exempt,
}

/// Reason a candidate order was skipped inside [`compute_smart_sizing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizingSkipReason {
    /// Spot panic / market-pattern regime scale is zero.
    RegimeZero,
    /// Strategy lifecycle probation scale is zero (quarantined/retired).
    ProbationZero,
    /// Scaled order size fell below the venue minimum share floor under an
    /// active floor-skip rule.
    BelowVenueFloor,
}

/// Full input snapshot consumed by [`compute_smart_sizing`].
#[derive(Debug, Clone, Copy)]
pub struct SmartSizingInput<'a> {
    pub strategy: &'a str,
    pub asset: &'a str,
    pub price: Decimal,
    pub raw_shares: Decimal,
    pub time_left_sec: i64,
    pub round_duration_sec: i64,
    pub guard_enabled: bool,
    pub auto_route_enabled: bool,
    /// Operator toggle (`BK_SPOT_PANIC_PAYOFF_SIZING`, default `true`) enabling
    /// Smart Sizing pillars (strategy prior, gamma time-window, payoff curve,
    /// and token-regime compression).
    pub payoff_sizing_enabled: bool,
    pub live_quant: bool,
    /// Spot panic & market-pattern regime scale (`<= 0` halts entry).
    pub spot_regime_scale: Decimal,
    pub pattern_is_defensive: bool,
    /// Causal online token mid-price regime (`MarketRegime::state()`).
    pub token_regime: Option<Regime>,
    /// Spot whipsaw sign flips around round open.
    pub whipsaw_flips: u32,
    /// Asset realized 180s spot volatility in bps.
    pub asset_vol_180s_bps: f64,
    /// Top-N L2 order-book imbalance (`[-1, +1]`), if available.
    pub obi: Option<Decimal>,
    /// Raw Fair-Value fractional Kelly scale (`<= 0` means non-positive edge).
    pub raw_kelly: Option<Decimal>,
    /// Online Fair-Value probability calibration scale (`(0, 1]`).
    pub calib_scale: Decimal,
    pub calib_cap_upside: bool,
    /// Optional L2 top-5 ask depth participation share cap (`35%` of visible
    /// top-5 asks for Taker BUYs), applied as an exact share cap rather than a
    /// double-counted multiplier.
    pub max_depth_shares: Option<Decimal>,
    /// Causal Bayesian-shrunk rolling performance tilt for `(strategy, account)`.
    pub strategy_perf_scale: Decimal,
    /// Recent account-wide consecutive directional losses inside the cooldown window.
    pub account_recent_losses: u32,
    /// Account total-equity drawdown scale (`(0, 1]`).
    pub dd_scale: Decimal,
    /// Strategy lifecycle probation scale (`0` = halted, `0.25` = probation, `1.0` = active).
    pub probation_scale: Decimal,
    /// Tighter of empirical correlation discount and structural directional concentration discount.
    pub corr_scale: Decimal,
    pub has_corr_peers: bool,
    /// Whether the target account trades on Polymarket (5-share minimum lot).
    pub is_polymarket: bool,
    /// Policy governing when sub-floor throttled orders skip vs clamp to floor.
    pub floor_skip_rule: FloorSkipRule,
}

/// Complete audit breakdown of every sizing pillar for logging and telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmartSizingBreakdown {
    pub archetype: StrategyArchetype,
    pub smart_routed: bool,
    pub strategy_prior: Decimal,
    pub asset_scale: Decimal,
    pub time_window_scale: Decimal,
    pub payoff_scale: Decimal,
    pub token_regime_scale: Decimal,
    pub spot_regime_scale: Decimal,
    pub turbulence_scale: Decimal,
    pub vol_bucket: Decimal,
    pub obi_scale: Decimal,
    pub strategy_perf_scale: Decimal,
    pub loss_streak_scale: Decimal,
    pub dd_scale: Decimal,
    pub dd_bucket: Decimal,
    pub kelly_scale: Decimal,
    pub probation_scale: Decimal,
    pub corr_scale: Decimal,
    pub calib_scale: Decimal,
    pub depth_scale: Decimal,
    pub combined_scale: Decimal,
    pub non_dd_scale: Decimal,
    pub venue_floor: Decimal,
    pub scaled_shares: Decimal,
    pub final_shares: Decimal,
}

/// Outcome returned by [`compute_smart_sizing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartSizingDecision {
    Admit {
        adjusted_shares: Decimal,
        breakdown: SmartSizingBreakdown,
    },
    Skip {
        reason: SizingSkipReason,
        breakdown: SmartSizingBreakdown,
    },
}

/// Classify a strategy name into its sizing archetype.
pub fn classify_strategy(strategy: &str) -> StrategyArchetype {
    if strategy.starts_with("pair_")
        || strategy.contains("market_maker")
        || strategy.contains("slow_mm")
    {
        return StrategyArchetype::Exempt;
    }
    match strategy {
        "early_impulse_5m_taker" | "btc_vol_breakout_5m_taker" | "mid_band_impulse_5m_taker" => {
            StrategyArchetype::PrimaryBreakoutTaker
        }
        "thin_book_spread_5m_maker" | "hype_bnb_late_anchor_5m_maker" => {
            StrategyArchetype::ThinBookMaker
        }
        "mid_reversion_5m_taker"
        | "chop_reclaim_5m_maker"
        | "volatile_shock_fade_5m_maker"
        | "reversion_fade_5m_maker" => StrategyArchetype::Contrarian,
        "sol_xrp_late_confirm_taker" => StrategyArchetype::LateConfirmTaker,
        "elevated_vol_breakout_maker"
        | "elevated_mid_surge_5m_maker"
        | "mined_panic_flight_winner_g1_1" => StrategyArchetype::DefensiveMaker,
        _ if strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_") =>
        {
            StrategyArchetype::StandardDirectional
        }
        _ => StrategyArchetype::Exempt,
    }
}

/// Pillar 1: Structural strategy prior reflecting verified edge & execution quality.
pub fn strategy_prior_scale(archetype: StrategyArchetype) -> Decimal {
    match archetype {
        StrategyArchetype::PrimaryBreakoutTaker => Decimal::ONE,
        StrategyArchetype::ThinBookMaker => dec!(0.75),
        StrategyArchetype::StandardDirectional => dec!(0.90),
        StrategyArchetype::Contrarian => dec!(0.85),
        StrategyArchetype::DefensiveMaker => dec!(0.80),
        StrategyArchetype::LateConfirmTaker => dec!(0.70),
        StrategyArchetype::Exempt => Decimal::ONE,
    }
}

/// Three-tier liquidity & beta risk allocation by underlying asset:
/// - Tier 1 (`BTC`): deepest 5m Polymarket L2 book (`beta = 1.00`) -> `1.00x`
/// - Tier 2 (`ETH`): intermediate depth, higher beta (`beta = 1.15`) -> `0.55x`
/// - Tier 3 (altcoins): thinner 5m L2 books (`beta >= 1.15`) -> `0.30x`
pub fn asset_liquidity_scale(asset: &str) -> Decimal {
    let trimmed = asset.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("BTC") {
        Decimal::ONE
    } else if trimmed.eq_ignore_ascii_case("ETH") {
        dec!(0.55)
    } else {
        dec!(0.30)
    }
}

/// Remaining round fraction in basis points (`0..=10_000`), or `None` when the
/// round clock is unavailable.
fn remaining_round_bps(time_left_sec: i64, round_duration_sec: i64) -> Option<i64> {
    if time_left_sec <= 0 || time_left_sec == i64::MAX || round_duration_sec <= 0 {
        return None;
    }
    Some(time_left_sec.saturating_mul(10_000) / round_duration_sec)
}

/// Pillar 2: Binary gamma time-window multiplier normalized to `round_duration_sec`.
///
/// On a 5-minute (`300s`) round:
/// - `4000..=6000 bps` corresponds to `120..=180s` remaining (mid-round golden
///   window: established direction, bounded reversal horizon).
/// - `> 6000 bps` corresponds to `> 180s` remaining (early-round window with
///   3+ minutes of diffusion/reversal risk: compressed to `0.60x`).
/// - `1500..4000 bps` corresponds to `46..119s` remaining (late convergence
///   window: high win rate, `0.85x`).
/// - `<= 1500 bps` corresponds to `<= 45s` remaining (terminal convergence).
pub fn gamma_time_window_scale(
    archetype: StrategyArchetype,
    time_left_sec: i64,
    round_duration_sec: i64,
) -> Decimal {
    if archetype == StrategyArchetype::Exempt {
        return Decimal::ONE;
    }
    let Some(frac_bps) = remaining_round_bps(time_left_sec, round_duration_sec) else {
        return Decimal::ONE;
    };
    if archetype == StrategyArchetype::Contrarian {
        if (4_000..=6_000).contains(&frac_bps) {
            Decimal::ONE
        } else if frac_bps > 6_000 {
            dec!(0.20)
        } else {
            dec!(0.18)
        }
    } else if (4_000..=6_000).contains(&frac_bps) {
        Decimal::ONE
    } else if frac_bps > 6_000 {
        dec!(0.95)
    } else if frac_bps > 1_500 {
        dec!(0.70)
    } else {
        dec!(0.80)
    }
}

/// Pillar 3: Unified binary payoff & variance curve across contract price `[0, 1]`.
pub fn unified_payoff_scale(archetype: StrategyArchetype, price: Decimal) -> Decimal {
    if archetype == StrategyArchetype::Exempt {
        return Decimal::ONE;
    }
    if archetype == StrategyArchetype::Contrarian {
        if price < dec!(0.25) {
            dec!(0.20)
        } else if price < dec!(0.35) {
            dec!(0.50)
        } else if price <= dec!(0.55) {
            dec!(0.75)
        } else {
            dec!(0.40)
        }
    } else if price < dec!(0.35) {
        dec!(0.55)
    } else if price < dec!(0.55) {
        dec!(0.35)
    } else if price < dec!(0.76) {
        dec!(0.95)
    } else if price <= dec!(0.88) {
        Decimal::ONE
    } else if price <= dec!(0.90) {
        dec!(0.65)
    } else {
        dec!(0.45)
    }
}

/// Pillar 4a: Causal online token `MarketRegime` sizing scale.
///
/// Compresses noisy `Volatile` binary orderbooks sharply (especially outside
/// the mid-round window) while leaving calm `Range` / directional `Trend`
/// books unpenalized.
pub fn token_regime_scale(
    regime: Option<Regime>,
    time_left_sec: i64,
    round_duration_sec: i64,
) -> Decimal {
    match regime {
        Some(Regime::Volatile) => {
            if remaining_round_bps(time_left_sec, round_duration_sec)
                .is_some_and(|bps| (4_000..=6_000).contains(&bps))
            {
                dec!(0.80)
            } else {
                dec!(0.65)
            }
        }
        _ => Decimal::ONE,
    }
}

/// Pillar 4b: Spot whipsaw & short-horizon realized volatility scale.
pub fn turbulence_scale(whipsaw_flips: u32, asset_vol_180s_bps: f64) -> Decimal {
    if whipsaw_flips >= 2 || asset_vol_180s_bps >= 35.0 {
        dec!(0.65)
    } else if whipsaw_flips == 1 || asset_vol_180s_bps >= 25.0 {
        dec!(0.85)
    } else {
        Decimal::ONE
    }
}

/// Pillar 4c: L2 order-book imbalance caution scale and upside cap flag.
pub fn obi_size_scale(obi: Option<Decimal>, auto_route_enabled: bool) -> (Decimal, bool) {
    let Some(obi) = obi else {
        return (Decimal::ONE, false);
    };
    let mut cap_upside = obi <= crate::spot_panic::SMART_ROUTE_ADVERSE_OBI_FLOOR;
    let scale = if obi <= crate::spot_panic::SMART_ROUTE_SEVERE_OBI_FLOOR {
        cap_upside = true;
        dec!(0.70)
    } else if auto_route_enabled && obi <= dec!(-0.50) {
        cap_upside = true;
        dec!(0.85)
    } else {
        Decimal::ONE
    };
    (scale, cap_upside)
}

/// Pillar 5a: Causal per-strategy Bayesian-shrunk rolling performance tilt.
///
/// Consumes up to [`PERF_WINDOW_TRADES`] newest closed-trade `net_pnl_pct`
/// values for the strategy on the target account, clamps each return to
/// `[-80%, +80%]`, shrinks toward `0%` with [`PERF_PRIOR_WEIGHT`] neutral
/// pseudo-observations, and maps smoothly to `[0.40, 1.20]`.
pub fn strategy_bayesian_perf_scale<I>(recent_net_pnl_pcts: I) -> Decimal
where
    I: IntoIterator<Item = Decimal>,
{
    let mut sum_ret = Decimal::ZERO;
    let mut count: usize = 0;
    for pnl_pct in recent_net_pnl_pcts.into_iter().take(PERF_WINDOW_TRADES) {
        let ret = (pnl_pct / Decimal::ONE_HUNDRED).clamp(dec!(-0.80), dec!(0.80));
        sum_ret += ret;
        count += 1;
    }
    if count == 0 {
        return Decimal::ONE;
    }
    let denom = Decimal::from(count + PERF_PRIOR_WEIGHT);
    let shrunk_ev = sum_ret / denom;
    (Decimal::ONE + shrunk_ev * dec!(2.5))
        .clamp(dec!(0.40), dec!(1.20))
        .round_dp(4)
}

/// Pillar 5b: Smooth Fair-Value Kelly calibration tilt (no cliff collapses on
/// calm Smart-Routed setups while preserving monotone execution-friction
/// sensitivity).
pub fn smooth_kelly_scale(
    archetype: StrategyArchetype,
    smart_routed: bool,
    raw_kelly: Option<Decimal>,
    clean_calm_window: bool,
) -> Decimal {
    let Some(raw) = raw_kelly else {
        return Decimal::ONE;
    };
    if archetype == StrategyArchetype::Contrarian {
        return Decimal::ONE;
    }
    if !smart_routed {
        return if raw <= Decimal::ZERO {
            dec!(0.40)
        } else {
            raw
        };
    }
    if raw <= Decimal::ZERO {
        if clean_calm_window {
            dec!(0.85)
        } else {
            dec!(0.80)
        }
    } else if raw < Decimal::ONE {
        (dec!(0.90) + dec!(0.10) * raw).round_dp(4)
    } else {
        raw.min(dec!(1.15)).round_dp(4)
    }
}

/// Pillar 5c: Mild account-wide consecutive directional loss brake.
pub fn account_loss_streak_scale(recent_losses: u32, smart_routed: bool) -> (Decimal, bool) {
    if !smart_routed {
        return (Decimal::ONE, false);
    }
    if recent_losses >= 2 {
        (dec!(0.80), true)
    } else if recent_losses == 1 {
        (dec!(0.90), true)
    } else {
        (Decimal::ONE, false)
    }
}

/// Evaluate all five Smart Sizing pillars and return an atomic Admit/Skip
/// decision along with a complete audit breakdown.
pub fn compute_smart_sizing(input: &SmartSizingInput<'_>) -> SmartSizingDecision {
    let archetype = classify_strategy(input.strategy);
    let smart_routed = input.guard_enabled
        && input.auto_route_enabled
        && input.payoff_sizing_enabled
        && archetype != StrategyArchetype::Exempt;
    let venue_floor = if input.is_polymarket {
        Decimal::from(5).min(input.raw_shares)
    } else {
        Decimal::ONE.min(input.raw_shares)
    };

    let empty_breakdown =
        |spot_regime_scale: Decimal, probation_scale: Decimal| -> SmartSizingBreakdown {
            SmartSizingBreakdown {
                archetype,
                smart_routed,
                strategy_prior: Decimal::ONE,
                asset_scale: Decimal::ONE,
                time_window_scale: Decimal::ONE,
                payoff_scale: Decimal::ONE,
                token_regime_scale: Decimal::ONE,
                spot_regime_scale,
                turbulence_scale: Decimal::ONE,
                vol_bucket: spot_regime_scale,
                obi_scale: Decimal::ONE,
                strategy_perf_scale: Decimal::ONE,
                loss_streak_scale: Decimal::ONE,
                dd_scale: Decimal::ONE,
                dd_bucket: Decimal::ONE,
                kelly_scale: Decimal::ONE,
                probation_scale,
                corr_scale: Decimal::ONE,
                calib_scale: Decimal::ONE,
                depth_scale: Decimal::ONE,
                combined_scale: Decimal::ZERO,
                non_dd_scale: Decimal::ZERO,
                venue_floor,
                scaled_shares: Decimal::ZERO,
                final_shares: Decimal::ZERO,
            }
        };

    if input.spot_regime_scale <= Decimal::ZERO {
        return SmartSizingDecision::Skip {
            reason: SizingSkipReason::RegimeZero,
            breakdown: empty_breakdown(input.spot_regime_scale, input.probation_scale),
        };
    }
    let probation_scale = if input.live_quant {
        input.probation_scale
    } else {
        Decimal::ONE
    };
    if probation_scale <= Decimal::ZERO {
        return SmartSizingDecision::Skip {
            reason: SizingSkipReason::ProbationZero,
            breakdown: empty_breakdown(input.spot_regime_scale, probation_scale),
        };
    }

    let strategy_prior = if smart_routed {
        strategy_prior_scale(archetype)
    } else {
        Decimal::ONE
    };
    let asset_scale = if smart_routed {
        asset_liquidity_scale(input.asset)
    } else {
        Decimal::ONE
    };
    let time_window_scale = if smart_routed {
        gamma_time_window_scale(archetype, input.time_left_sec, input.round_duration_sec)
    } else {
        Decimal::ONE
    };
    let payoff_scale = if smart_routed {
        unified_payoff_scale(archetype, input.price)
    } else {
        Decimal::ONE
    };
    let tok_reg_scale = if smart_routed {
        token_regime_scale(
            input.token_regime,
            input.time_left_sec,
            input.round_duration_sec,
        )
    } else {
        Decimal::ONE
    };

    let (
        turb_scale,
        obi_scale,
        obi_cap_upside,
        dd_scale,
        loss_streak_scale,
        loss_cap_upside,
        strategy_perf_scale,
        corr_scale,
        calib_scale,
        depth_scale,
    ) = if input.live_quant {
        let turb = if smart_routed {
            turbulence_scale(input.whipsaw_flips, input.asset_vol_180s_bps)
        } else {
            Decimal::ONE
        };
        let (obi_s, obi_cap) = obi_size_scale(input.obi, input.auto_route_enabled);
        let (loss_s, loss_cap) =
            account_loss_streak_scale(input.account_recent_losses, smart_routed);
        let perf_s = if smart_routed {
            input.strategy_perf_scale.clamp(dec!(0.40), dec!(1.20))
        } else {
            Decimal::ONE
        };
        (
            turb,
            obi_s,
            obi_cap,
            input.dd_scale.clamp(dec!(0.05), Decimal::ONE),
            loss_s,
            loss_cap,
            perf_s,
            input.corr_scale.clamp(dec!(0.10), Decimal::ONE),
            input.calib_scale.clamp(dec!(0.10), Decimal::ONE),
            if let Some(max_sh) = input.max_depth_shares
                && input.raw_shares > Decimal::ZERO
                && max_sh < input.raw_shares
            {
                (max_sh / input.raw_shares).clamp(dec!(0.05), Decimal::ONE)
            } else {
                Decimal::ONE
            },
        )
    } else {
        (
            Decimal::ONE,
            Decimal::ONE,
            false,
            Decimal::ONE,
            Decimal::ONE,
            false,
            Decimal::ONE,
            Decimal::ONE,
            Decimal::ONE,
            Decimal::ONE,
        )
    };

    // Orthogonal volatility & drawdown buckets: `min()` prevents double-counting
    // correlated volatility signals or stacking account drawdown with loss streaks.
    let vol_bucket = input.spot_regime_scale.min(tok_reg_scale).min(turb_scale);
    let dd_bucket = dd_scale.min(loss_streak_scale);

    let clean_calm_window = vol_bucket >= Decimal::ONE
        && time_window_scale >= dec!(0.85)
        && !input.pattern_is_defensive;
    let raw_kelly_scaled = if input.live_quant {
        smooth_kelly_scale(archetype, smart_routed, input.raw_kelly, clean_calm_window)
    } else {
        Decimal::ONE
    };

    let cap_upside = if smart_routed {
        vol_bucket < Decimal::ONE
            || dd_bucket < Decimal::ONE
            || probation_scale < Decimal::ONE
            || corr_scale < Decimal::ONE
            || input.has_corr_peers
            || calib_scale < Decimal::ONE
            || input.calib_cap_upside
            || obi_scale < Decimal::ONE
            || obi_cap_upside
            || loss_cap_upside
            || depth_scale < Decimal::ONE
            || time_window_scale < dec!(0.80)
            || payoff_scale < dec!(0.50)
            || input.pattern_is_defensive
    } else {
        input.has_corr_peers || input.calib_cap_upside || obi_cap_upside || loss_cap_upside
    };

    let kelly_scale = if cap_upside {
        raw_kelly_scaled.min(Decimal::ONE)
    } else {
        raw_kelly_scaled
    };
    let effective_perf_scale = if cap_upside {
        strategy_perf_scale.min(Decimal::ONE)
    } else {
        strategy_perf_scale
    };

    let scale_floor = if smart_routed {
        SMART_ROUTE_SCALE_FLOOR
    } else if archetype == StrategyArchetype::Contrarian {
        MANUAL_CONTRARIAN_SCALE_FLOOR
    } else {
        MANUAL_SCALE_FLOOR
    };

    let core_conviction =
        strategy_prior * asset_scale * time_window_scale * payoff_scale * vol_bucket * obi_scale;
    // Note: L2 depth participation is applied as an exact share cap below
    // rather than multiplied onto `combined_scale`, preventing double-shrinkage
    // of thin altcoin orderbooks.
    let non_dd_risk = probation_scale * corr_scale * calib_scale;
    let adaptive_tilt = effective_perf_scale * kelly_scale;

    let combined_scale = (core_conviction * dd_bucket * non_dd_risk * adaptive_tilt)
        .clamp(scale_floor, Decimal::ONE)
        .round_dp(4);

    // Exclude `dd_scale` from the hard venue-floor skip check so drawdown
    // throttling scales down larger tickets toward the Polymarket 5-share
    // minimum without acting as a silent account freeze on small bankrolls.
    let non_dd_scale = (core_conviction * loss_streak_scale * non_dd_risk * adaptive_tilt)
        .clamp(scale_floor, Decimal::ONE)
        .round_dp(4);

    let depth_cap_shares = if input.live_quant {
        input.max_depth_shares.map(floor_binary_shares)
    } else {
        None
    };

    let apply_depth_cap = |shares: Decimal| -> Decimal {
        match depth_cap_shares {
            Some(cap) if cap < shares => cap,
            _ => shares,
        }
    };

    let raw_scaled = if combined_scale != Decimal::ONE {
        floor_binary_shares(input.raw_shares * combined_scale)
    } else {
        input.raw_shares
    };
    let scaled_shares = apply_depth_cap(raw_scaled);

    let raw_scaled_non_dd = if non_dd_scale != Decimal::ONE {
        floor_binary_shares(input.raw_shares * non_dd_scale)
    } else {
        input.raw_shares
    };
    let scaled_non_dd = apply_depth_cap(raw_scaled_non_dd);

    let effective_downsize = scaled_shares < input.raw_shares || combined_scale != Decimal::ONE;
    let depth_throttled = depth_cap_shares.is_some_and(|cap| cap < raw_scaled_non_dd);
    let severe_risk_throttle = probation_scale < Decimal::ONE
        || calib_scale < Decimal::ONE
        || corr_scale < Decimal::ONE
        || depth_throttled;
    let should_skip_below_floor = match input.floor_skip_rule {
        FloorSkipRule::SevereThrottleOnly => {
            severe_risk_throttle && scaled_non_dd < venue_floor / Decimal::TWO
        }
        FloorSkipRule::SevereOrSoftHalf => {
            non_dd_scale <= dec!(0.50)
                || (severe_risk_throttle && scaled_non_dd < venue_floor / Decimal::TWO)
        }
    };

    if effective_downsize
        && input.is_polymarket
        && (non_dd_scale < Decimal::ONE || depth_throttled)
        && scaled_non_dd < venue_floor
        && should_skip_below_floor
    {
        return SmartSizingDecision::Skip {
            reason: SizingSkipReason::BelowVenueFloor,
            breakdown: SmartSizingBreakdown {
                archetype,
                smart_routed,
                strategy_prior,
                asset_scale,
                time_window_scale,
                payoff_scale,
                token_regime_scale: tok_reg_scale,
                spot_regime_scale: input.spot_regime_scale,
                turbulence_scale: turb_scale,
                vol_bucket,
                obi_scale,
                strategy_perf_scale: effective_perf_scale,
                loss_streak_scale,
                dd_scale,
                dd_bucket,
                kelly_scale,
                probation_scale,
                corr_scale,
                calib_scale,
                depth_scale,
                combined_scale,
                non_dd_scale,
                venue_floor,
                scaled_shares,
                final_shares: Decimal::ZERO,
            },
        };
    }

    let final_shares = if effective_downsize {
        let adjusted = scaled_shares.max(venue_floor).min(input.raw_shares);
        if adjusted > Decimal::ZERO {
            adjusted
        } else {
            input.raw_shares
        }
    } else {
        input.raw_shares
    };

    SmartSizingDecision::Admit {
        adjusted_shares: final_shares,
        breakdown: SmartSizingBreakdown {
            archetype,
            smart_routed,
            strategy_prior,
            asset_scale,
            time_window_scale,
            payoff_scale,
            token_regime_scale: tok_reg_scale,
            spot_regime_scale: input.spot_regime_scale,
            turbulence_scale: turb_scale,
            vol_bucket,
            obi_scale,
            strategy_perf_scale: effective_perf_scale,
            loss_streak_scale,
            dd_scale,
            dd_bucket,
            kelly_scale,
            probation_scale,
            corr_scale,
            calib_scale,
            depth_scale,
            combined_scale,
            non_dd_scale,
            venue_floor,
            scaled_shares,
            final_shares,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_smart_input<'a>(
        strategy: &'a str,
        price: Decimal,
        raw_shares: Decimal,
        time_left_sec: i64,
    ) -> SmartSizingInput<'a> {
        SmartSizingInput {
            strategy,
            asset: "BTC",
            price,
            raw_shares,
            time_left_sec,
            round_duration_sec: 300,
            guard_enabled: true,
            auto_route_enabled: true,
            payoff_sizing_enabled: true,
            live_quant: true,
            spot_regime_scale: Decimal::ONE,
            pattern_is_defensive: false,
            token_regime: Some(Regime::Range),
            whipsaw_flips: 0,
            asset_vol_180s_bps: 8.0,
            obi: Some(dec!(0.10)),
            raw_kelly: Some(Decimal::ONE),
            calib_scale: Decimal::ONE,
            calib_cap_upside: false,
            max_depth_shares: None,
            strategy_perf_scale: Decimal::ONE,
            account_recent_losses: 0,
            dd_scale: Decimal::ONE,
            probation_scale: Decimal::ONE,
            corr_scale: Decimal::ONE,
            has_corr_peers: false,
            is_polymarket: true,
            floor_skip_rule: FloorSkipRule::SevereThrottleOnly,
        }
    }

    #[test]
    fn golden_range_mid_round_deploys_high_conviction_while_gamma_cliff_compresses() {
        // Golden 120-180s Range favorite @ 0.86 -> 95% of budget ceiling.
        let golden = clean_smart_input("early_impulse_5m_taker", dec!(0.86), dec!(116), 150);
        let SmartSizingDecision::Admit {
            adjusted_shares: golden_sh,
            breakdown: gb,
        } = compute_smart_sizing(&golden)
        else {
            panic!("golden setup must admit");
        };
        assert_eq!(gb.time_window_scale, Decimal::ONE);
        assert_eq!(gb.payoff_scale, Decimal::ONE);
        assert!(
            golden_sh >= dec!(110) && golden_sh <= dec!(116),
            "expected high conviction size near ceiling, got {golden_sh}"
        );

        // Same setup inside the 46-119s window compresses to 70% of ceiling.
        let gamma_cliff = clean_smart_input("early_impulse_5m_taker", dec!(0.86), dec!(116), 90);
        let SmartSizingDecision::Admit {
            adjusted_shares: cliff_sh,
            breakdown: cb,
        } = compute_smart_sizing(&gamma_cliff)
        else {
            panic!("gamma cliff setup should downsize rather than skip without severe throttle");
        };
        assert_eq!(cb.time_window_scale, dec!(0.70));
        assert!(
            cliff_sh <= dec!(82),
            "late-mid setup must compress <= 82 shares, got {cliff_sh}"
        );
        assert!(golden_sh > cliff_sh);
    }

    #[test]
    fn volatile_token_regime_compresses_without_override() {
        let mut calm = clean_smart_input("btc_vol_breakout_5m_taker", dec!(0.87), dec!(100), 210);
        calm.token_regime = Some(Regime::Range);
        let mut volatile = calm;
        volatile.token_regime = Some(Regime::Volatile);

        let SmartSizingDecision::Admit {
            adjusted_shares: calm_sh,
            ..
        } = compute_smart_sizing(&calm)
        else {
            panic!("calm setup must admit");
        };
        let SmartSizingDecision::Admit {
            adjusted_shares: vol_sh,
            breakdown: vb,
        } = compute_smart_sizing(&volatile)
        else {
            panic!("volatile setup should downsize");
        };
        assert_eq!(vb.token_regime_scale, dec!(0.65));
        assert!(
            vol_sh < calm_sh,
            "volatile early breakout ({vol_sh}) must compress below calm range breakout ({calm_sh})"
        );
    }

    #[test]
    fn contrarian_sizes_up_in_mid_round_and_compresses_early_and_late() {
        let mid = clean_smart_input("mid_reversion_5m_taker", dec!(0.42), dec!(200), 150);
        let early = clean_smart_input("mid_reversion_5m_taker", dec!(0.42), dec!(200), 240);
        let late = clean_smart_input("mid_reversion_5m_taker", dec!(0.42), dec!(200), 80);

        let SmartSizingDecision::Admit {
            adjusted_shares: mid_sh,
            ..
        } = compute_smart_sizing(&mid)
        else {
            panic!("mid_reversion mid-round must admit");
        };
        let SmartSizingDecision::Admit {
            adjusted_shares: early_sh,
            ..
        } = compute_smart_sizing(&early)
        else {
            panic!("mid_reversion early must admit");
        };
        let SmartSizingDecision::Admit {
            adjusted_shares: late_sh,
            ..
        } = compute_smart_sizing(&late)
        else {
            panic!("mid_reversion late must admit");
        };
        assert!(
            mid_sh >= dec!(100),
            "mid-round contrarian should keep meaningful allocation, got {mid_sh}"
        );
        assert!(
            early_sh <= dec!(60) && late_sh <= dec!(60),
            "early ({early_sh}) and late ({late_sh}) contrarian must compress to Smart-Route floor"
        );
    }

    #[test]
    fn bayesian_performance_shrinkage_rewards_winners_and_starves_bleeders() {
        assert_eq!(
            strategy_bayesian_perf_scale(std::iter::empty()),
            Decimal::ONE
        );

        // 8 straight +15% wins -> shrunk upward near 1.20 cap.
        let hot = strategy_bayesian_perf_scale(std::iter::repeat_n(dec!(15), 8));
        assert!(hot > dec!(1.15) && hot <= dec!(1.20), "hot={hot}");

        // 6 straight -45% stop-outs -> shrunk downward near 0.40 floor.
        let cold = strategy_bayesian_perf_scale(std::iter::repeat_n(dec!(-45), 6));
        assert!(cold <= dec!(0.45) && cold >= dec!(0.40), "cold={cold}");

        // Single outlier win (+500%) is clamped at +80% and damped by N=6 prior.
        let one_lucky = strategy_bayesian_perf_scale([dec!(500)]);
        assert!(
            one_lucky <= dec!(1.20) && one_lucky > Decimal::ONE,
            "one_lucky={one_lucky}"
        );
    }

    #[test]
    fn late_confirm_and_tail_over_090_stay_strictly_bounded() {
        let late_confirm =
            clean_smart_input("sol_xrp_late_confirm_taker", dec!(0.85), dec!(115), 95);
        let SmartSizingDecision::Admit {
            adjusted_shares: lc_sh,
            breakdown: lcb,
        } = compute_smart_sizing(&late_confirm)
        else {
            panic!("late_confirm should downsize");
        };
        assert!(
            lcb.combined_scale <= dec!(0.50),
            "late_confirm scale must stay <= 0.50, got {}",
            lcb.combined_scale
        );
        assert!(lc_sh <= dec!(58), "late_confirm must compress, got {lc_sh}");

        let tail = clean_smart_input("btc_vol_breakout_5m_taker", dec!(0.94), dec!(105), 150);
        let SmartSizingDecision::Admit {
            adjusted_shares: tail_sh,
            breakdown: tb,
        } = compute_smart_sizing(&tail)
        else {
            panic!("tail >0.93 should downsize");
        };
        assert_eq!(tb.payoff_scale, dec!(0.45));
        assert!(
            tail_sh <= dec!(55),
            "tail >0.93 must compress, got {tail_sh}"
        );
    }

    #[test]
    fn asset_liquidity_scale_uses_three_tier_btc_eth_alt_weights() {
        assert_eq!(asset_liquidity_scale(""), Decimal::ONE);
        assert_eq!(asset_liquidity_scale("BTC"), Decimal::ONE);
        assert_eq!(asset_liquidity_scale("btc"), Decimal::ONE);
        assert_eq!(asset_liquidity_scale("ETH"), dec!(0.55));
        assert_eq!(asset_liquidity_scale("eth"), dec!(0.55));
        for alt in ["SOL", "DOGE", "HYPE", "BNB", "XRP"] {
            assert_eq!(
                asset_liquidity_scale(alt),
                dec!(0.30),
                "altcoin {alt} must use tier-3 0.30x liquidity scale"
            );
        }
    }

    #[test]
    fn non_5m_round_durations_scale_time_windows_proportionally() {
        // 15m round (900s): 450s left = 50% remaining -> golden mid-round window.
        assert_eq!(
            gamma_time_window_scale(StrategyArchetype::PrimaryBreakoutTaker, 450, 900),
            Decimal::ONE
        );
        // 15m round (900s): 270s left = 30% remaining -> late-mid scaled window.
        assert_eq!(
            gamma_time_window_scale(StrategyArchetype::PrimaryBreakoutTaker, 270, 900),
            dec!(0.70)
        );
    }

    #[test]
    fn small_account_polymarket_floor_never_deadlocks_on_soft_multipliers() {
        let mut small = clean_smart_input("early_impulse_5m_taker", dec!(0.86), dec!(5), 90);
        small.dd_scale = dec!(0.25);
        small.token_regime = Some(Regime::Volatile);
        let SmartSizingDecision::Admit {
            adjusted_shares, ..
        } = compute_smart_sizing(&small)
        else {
            panic!("soft multipliers + dd_scale must clamp to 5-share Polymarket floor");
        };
        assert_eq!(adjusted_shares, dec!(5));

        // Active severe risk throttle (probation = 0.25) below half-floor still skips.
        small.probation_scale = dec!(0.25);
        assert!(matches!(
            compute_smart_sizing(&small),
            SmartSizingDecision::Skip {
                reason: SizingSkipReason::BelowVenueFloor,
                ..
            }
        ));
    }

    #[test]
    fn exempt_and_manual_mode_preserve_budget_ceiling_without_smart_route_reweighting() {
        let mut manual = clean_smart_input("btc_vol_breakout_5m_taker", dec!(0.86), dec!(100), 90);
        manual.auto_route_enabled = false;
        let SmartSizingDecision::Admit {
            adjusted_shares,
            breakdown,
        } = compute_smart_sizing(&manual)
        else {
            panic!("manual mode must admit");
        };
        assert!(!breakdown.smart_routed);
        assert_eq!(adjusted_shares, dec!(100));

        let pair = clean_smart_input("pair_passive_5m_maker", dec!(0.48), dec!(100), 90);
        let SmartSizingDecision::Admit {
            adjusted_shares: pair_sh,
            breakdown: pb,
        } = compute_smart_sizing(&pair)
        else {
            panic!("pair exempt strategy must admit");
        };
        assert_eq!(pb.archetype, StrategyArchetype::Exempt);
        assert_eq!(pair_sh, dec!(100));
    }

    #[test]
    fn fast_token_regime_matches_reference_market_regime_tick_for_tick() {
        use strategy_logic::market_regime::MarketRegime;

        let cfg = MarketRegimeConfig {
            max_samples: 64,
            window_ms: 30_000,
            ..MarketRegimeConfig::default()
        };
        let mut ref_m = MarketRegime::new(cfg.clone());
        let mut fast_m = FastTokenRegime::new(cfg);

        // Deterministic pseudo-random path covering calm range, sustained trend,
        // sharp volatile chop, window pruning, and max_samples eviction.
        let mut price_cents: i64 = 50;
        let mut seed: u64 = 0x5EED_CAFE_1234_5678;
        let mut ts: i64 = 1_700_000_000_000;
        for step in 0..600 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let delta = match step {
                0..=99 => ((seed >> 32) % 3) as i64 - 1, // gentle range
                100..=199 => 1,                          // clean trend up
                200..=299 => {
                    if step % 2 == 0 {
                        4
                    } else {
                        -4
                    }
                } // big volatile chop
                300..=399 => -1,                         // clean trend down
                _ => ((seed >> 33) % 7) as i64 - 3,      // mixed noise
            };
            price_cents = (price_cents + delta).clamp(5, 95);
            ts += 250 + ((seed >> 40) % 750) as i64;
            let mid = Decimal::new(price_cents, 2);
            let expected = ref_m.on_price(ts, mid);
            let actual = fast_m.on_price(ts, mid);
            assert_eq!(
                actual, expected,
                "FastTokenRegime diverged at step {step} ts={ts} mid={mid}"
            );
        }
    }
}
