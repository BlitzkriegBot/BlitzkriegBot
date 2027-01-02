//! Position-size-scaled multi-tier smart Take-Profit / Stop-Loss ladders and
//! depth-aware integer batch planning for large entries and exits.
//!
//! Design principles (mode-agnostic across Live, Dry, and Backtest):
//! 1. Small orders stay atomic (`Small` = 1 tier, 1 batch — no micro-slicing).
//! 2. Larger positions automatically unlock progressively more TP and SL tiers
//!    (`Medium` = 2 tiers, `Heavy` = 3 tiers, `SuperHeavy` = 4 tiers) so
//!    profits are banked incrementally while stop floors ratchet upward, and
//!    adverse moves are trimmed progressively instead of suffering a single
//!    catastrophic full-size liquidation.
//! 3. Collective correlated drawdown across sibling positions in the same round
//!    and direction automatically promotes effective tier severity and tightens
//!    the stop cap to prevent synchronized multi-asset blowups.
//! 4. Every planned tranche or batch is strictly an integer share quantity
//!    respecting the venue minimum share step (`>= min_shares`) with zero
//!    untradeable dust remainders.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::OnceLock;

/// Minimum integer shares required on a position before multi-tier splitting
/// activates at each scale tier.
pub const MEDIUM_MIN_SHARES: Decimal = dec!(15);
pub const HEAVY_MIN_SHARES: Decimal = dec!(25);
pub const SUPER_HEAVY_MIN_SHARES: Decimal = dec!(40);

/// Dollar cost-at-risk thresholds (USD) for size-scaled tiering.
pub const MEDIUM_COST_USD: Decimal = dec!(25);
pub const HEAVY_COST_USD: Decimal = dec!(75);
pub const SUPER_HEAVY_COST_USD: Decimal = dec!(180);

/// Account-equity weight thresholds for scale-invariant tiering.
pub const MEDIUM_EQUITY_FRAC: Decimal = dec!(0.025);
pub const HEAVY_EQUITY_FRAC: Decimal = dec!(0.06);
pub const SUPER_HEAVY_EQUITY_FRAC: Decimal = dec!(0.12);

/// Maximum fraction of live visible L2 ask depth consumed by a single entry batch.
pub const ENTRY_BATCH_MAX_DEPTH_FRAC: Decimal = dec!(0.35);
/// Maximum fraction of live visible L2 bid depth consumed by a single large exit batch.
pub const EXIT_BATCH_MAX_DEPTH_FRAC: Decimal = dec!(0.45);
/// Minimum share count and dollar notional for depth-aware batched exit slicing.
pub const EXIT_BATCH_MIN_SHARES: Decimal = dec!(20);
pub const EXIT_BATCH_MIN_NOTIONAL_USD: Decimal = dec!(25);
/// Maximum number of progressive entry batches for one signal intent.
pub const MAX_ENTRY_BATCHES: usize = 5;
/// Default spacing (ms) between consecutive progressive entry batches (virtual clock).
pub const ENTRY_BATCH_INTERVAL_MS: i64 = 1_500;
/// Maximum ask price chase above initial entry price before aborting remaining BUY batches.
pub const ENTRY_BATCH_MAX_CHASE_USD: Decimal = dec!(0.03);
/// Maximum adverse bid drop below initial entry price before aborting remaining BUY batches.
pub const ENTRY_BATCH_MAX_ADVERSE_USD: Decimal = dec!(0.04);
/// Minimum remaining round seconds required to release a follow-up entry batch.
pub const ENTRY_BATCH_MIN_TIME_LEFT_SEC: i64 = 25;

/// Minimum concurrent losing sibling positions in the same `(account, round, direction)`
/// required to activate collective correlated drawdown acceleration.
pub const COLLECTIVE_DRAWDOWN_MIN_SIBLINGS: usize = 2;
/// Unrealized drawdown threshold (%) at which a sibling position counts toward
/// collective drawdown stress.
pub const COLLECTIVE_DRAWDOWN_LOSS_PCT: Decimal = dec!(-12);
/// Hard stop-loss cap (%) enforced on losing siblings during collective drawdown.
pub const COLLECTIVE_DRAWDOWN_STOP_CAP_PCT: Decimal = dec!(40);

/// Feature toggle (`BK_TIERED_SCALE_EXEC=on|off`, default `on`).
pub fn tiered_scale_exec_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("BK_TIERED_SCALE_EXEC")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "off" | "0" | "false"
        )
    })
}

/// Position-size classification driving TP/SL tier count and batched execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PositionScaleTier {
    /// Atomic small position (1 TP tier, 1 SL tier, 1 entry batch).
    Small,
    /// Medium position (2 TP tiers, 2 SL tiers, up to 2 entry batches).
    Medium,
    /// Heavy position (3 TP tiers, 3 SL tiers, up to 3 entry batches).
    Heavy,
    /// Super-heavy position (4 TP tiers, 4 SL tiers, up to 4 entry batches).
    SuperHeavy,
}

impl PositionScaleTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Heavy => "heavy",
            Self::SuperHeavy => "super_heavy",
        }
    }

    /// Total conceptual TP/SL ladder tiers assigned to this position scale.
    pub fn tier_count(self) -> u8 {
        match self {
            Self::Small => 1,
            Self::Medium => 2,
            Self::Heavy => 3,
            Self::SuperHeavy => 4,
        }
    }

    /// Classify a position or order by dollar cost-at-risk, integer share count,
    /// and account equity weight. Small orders always stay atomic (`Small`).
    pub fn classify(cost_usd: Decimal, shares: Decimal, account_equity: Decimal) -> Self {
        if shares < MEDIUM_MIN_SHARES || cost_usd <= Decimal::ZERO {
            return Self::Small;
        }
        let eq_frac = if account_equity > Decimal::ZERO {
            cost_usd / account_equity
        } else {
            Decimal::ZERO
        };
        if shares >= SUPER_HEAVY_MIN_SHARES
            && (cost_usd > SUPER_HEAVY_COST_USD || eq_frac >= SUPER_HEAVY_EQUITY_FRAC)
        {
            Self::SuperHeavy
        } else if shares >= HEAVY_MIN_SHARES
            && (cost_usd > HEAVY_COST_USD || eq_frac >= HEAVY_EQUITY_FRAC)
        {
            Self::Heavy
        } else if cost_usd > MEDIUM_COST_USD || eq_frac >= MEDIUM_EQUITY_FRAC {
            Self::Medium
        } else {
            Self::Small
        }
    }

    /// Escalate one scale level (used under collective correlated drawdown)
    /// while respecting minimum share floor so dust tranches never form.
    pub fn promote_for_collective_stress(self, shares: Decimal) -> Self {
        match self {
            Self::Small if shares >= MEDIUM_MIN_SHARES => Self::Medium,
            Self::Medium if shares >= HEAVY_MIN_SHARES => Self::Heavy,
            Self::Heavy if shares >= SUPER_HEAVY_MIN_SHARES => Self::SuperHeavy,
            other => other,
        }
    }

    /// Pre-settlement partial Take-Profit tranches for this scale tier.
    /// The final remaining tranche rides to ceiling TP, 0%-fee profit-hedge
    /// Maker, or `$1.00` binary settlement.
    pub fn tp_schedule(self) -> &'static [ScaleTpStep] {
        match self {
            Self::Small => &[],
            Self::Medium => &MEDIUM_TP_STEPS,
            Self::Heavy => &HEAVY_TP_STEPS,
            Self::SuperHeavy => &SUPER_HEAVY_TP_STEPS,
        }
    }

    /// Pre-full-stop partial Stop-Loss tranches for this scale tier.
    /// The final remaining tranche exits at 100% of effective `stop_pct`.
    pub fn sl_schedule(self, collective_drawdown: bool) -> &'static [ScaleSlStep] {
        match (self, collective_drawdown) {
            (Self::Small, _) => &[],
            (Self::Medium, false) => &MEDIUM_SL_STEPS,
            (Self::Medium, true) => &MEDIUM_SL_STEPS_COLLECTIVE,
            (Self::Heavy, false) => &HEAVY_SL_STEPS,
            (Self::Heavy, true) => &HEAVY_SL_STEPS_COLLECTIVE,
            (Self::SuperHeavy, false) => &SUPER_HEAVY_SL_STEPS,
            (Self::SuperHeavy, true) => &SUPER_HEAVY_SL_STEPS_COLLECTIVE,
        }
    }
}

/// One partial Take-Profit tranche specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScaleTpStep {
    /// 1-based monotonic tier identifier.
    pub tier: u8,
    /// Required fraction of remaining binary upside `(bid - entry) / (1.00 - entry)`.
    pub trigger_upside_frac: Decimal,
    /// Minimum per-share dollar gain `(bid - entry)` so late high-price bets
    /// never crumb-sell for sub-4c ticks.
    pub min_gain_usd: Decimal,
    /// Fraction of currently held shares closed at this tier.
    pub close_ratio: Decimal,
    /// Optional stop-floor offset (%) relative to `entry_price` armed once
    /// this TP tranche fires (`0` = breakeven, `-12` = -12% floor, `+15` = +15% lock).
    pub stop_floor_offset_pct: Option<Decimal>,
}

/// One partial Stop-Loss tranche specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScaleSlStep {
    /// 1-based monotonic tier identifier.
    pub tier: u8,
    /// Fraction of effective `stop_loss_pct` at which this partial trim fires.
    pub trigger_stop_frac: Decimal,
    /// Fraction of currently held shares trimmed at this tier.
    pub close_ratio: Decimal,
}

const MEDIUM_TP_STEPS: [ScaleTpStep; 1] = [ScaleTpStep {
    tier: 1,
    trigger_upside_frac: dec!(0.55),
    min_gain_usd: dec!(0.06),
    close_ratio: dec!(0.40),
    stop_floor_offset_pct: Some(Decimal::ZERO),
}];

const HEAVY_TP_STEPS: [ScaleTpStep; 2] = [
    ScaleTpStep {
        tier: 1,
        trigger_upside_frac: dec!(0.40),
        min_gain_usd: dec!(0.05),
        close_ratio: dec!(0.30),
        stop_floor_offset_pct: Some(dec!(-12)),
    },
    ScaleTpStep {
        tier: 2,
        trigger_upside_frac: dec!(0.68),
        min_gain_usd: dec!(0.08),
        close_ratio: dec!(0.50),
        stop_floor_offset_pct: Some(dec!(2)),
    },
];

const SUPER_HEAVY_TP_STEPS: [ScaleTpStep; 3] = [
    ScaleTpStep {
        tier: 1,
        trigger_upside_frac: dec!(0.30),
        min_gain_usd: dec!(0.04),
        close_ratio: dec!(0.25),
        stop_floor_offset_pct: Some(dec!(-15)),
    },
    ScaleTpStep {
        tier: 2,
        trigger_upside_frac: dec!(0.55),
        min_gain_usd: dec!(0.07),
        close_ratio: dec!(0.33),
        stop_floor_offset_pct: Some(Decimal::ZERO),
    },
    ScaleTpStep {
        tier: 3,
        trigger_upside_frac: dec!(0.75),
        min_gain_usd: dec!(0.10),
        close_ratio: dec!(0.50),
        stop_floor_offset_pct: Some(dec!(15)),
    },
];

const MEDIUM_SL_STEPS: [ScaleSlStep; 1] = [ScaleSlStep {
    tier: 1,
    trigger_stop_frac: dec!(0.50),
    close_ratio: dec!(0.40),
}];

const MEDIUM_SL_STEPS_COLLECTIVE: [ScaleSlStep; 1] = [ScaleSlStep {
    tier: 1,
    trigger_stop_frac: dec!(0.38),
    close_ratio: dec!(0.45),
}];

const HEAVY_SL_STEPS: [ScaleSlStep; 2] = [
    ScaleSlStep {
        tier: 1,
        trigger_stop_frac: dec!(0.40),
        close_ratio: dec!(0.30),
    },
    ScaleSlStep {
        tier: 2,
        trigger_stop_frac: dec!(0.70),
        close_ratio: dec!(0.50),
    },
];

const HEAVY_SL_STEPS_COLLECTIVE: [ScaleSlStep; 2] = [
    ScaleSlStep {
        tier: 1,
        trigger_stop_frac: dec!(0.30),
        close_ratio: dec!(0.35),
    },
    ScaleSlStep {
        tier: 2,
        trigger_stop_frac: dec!(0.55),
        close_ratio: dec!(0.50),
    },
];

const SUPER_HEAVY_SL_STEPS: [ScaleSlStep; 3] = [
    ScaleSlStep {
        tier: 1,
        trigger_stop_frac: dec!(0.30),
        close_ratio: dec!(0.25),
    },
    ScaleSlStep {
        tier: 2,
        trigger_stop_frac: dec!(0.55),
        close_ratio: dec!(0.33),
    },
    ScaleSlStep {
        tier: 3,
        trigger_stop_frac: dec!(0.80),
        close_ratio: dec!(0.50),
    },
];

const SUPER_HEAVY_SL_STEPS_COLLECTIVE: [ScaleSlStep; 3] = [
    ScaleSlStep {
        tier: 1,
        trigger_stop_frac: dec!(0.22),
        close_ratio: dec!(0.30),
    },
    ScaleSlStep {
        tier: 2,
        trigger_stop_frac: dec!(0.42),
        close_ratio: dec!(0.35),
    },
    ScaleSlStep {
        tier: 3,
        trigger_stop_frac: dec!(0.65),
        close_ratio: dec!(0.50),
    },
];

/// Compute an exact whole-integer partial tranche size that is at least
/// `min_shares` AND leaves at least `min_shares` open (zero fractional shares,
/// zero untradeable dust).
pub fn compute_integer_tranche(
    current_shares: Decimal,
    close_ratio: Decimal,
    min_shares: Decimal,
) -> Option<Decimal> {
    let min_int = min_shares.trunc().max(Decimal::ONE);
    let held_int = current_shares.trunc();
    if held_int < min_int * dec!(2) || close_ratio <= Decimal::ZERO || close_ratio >= Decimal::ONE {
        return None;
    }
    let tranche = (held_int * close_ratio).trunc();
    if tranche < min_int || (held_int - tranche) < min_int {
        return None;
    }
    Some(tranche)
}

/// Evaluate whether the next scale-TP step triggers for `(entry_price, bid)`.
pub fn next_scale_tp_step(
    tier: PositionScaleTier,
    done_tier: u8,
    entry_price: Decimal,
    bid_price: Decimal,
) -> Option<ScaleTpStep> {
    if entry_price <= Decimal::ZERO || entry_price >= Decimal::ONE || bid_price <= entry_price {
        return None;
    }
    let remaining_upside = Decimal::ONE - entry_price;
    if remaining_upside <= Decimal::ZERO {
        return None;
    }
    let gain = bid_price - entry_price;
    let upside_frac = gain / remaining_upside;
    for &step in tier.tp_schedule() {
        if step.tier <= done_tier {
            continue;
        }
        if upside_frac >= step.trigger_upside_frac && gain >= step.min_gain_usd {
            return Some(step);
        }
        // Steps are ordered; stop at the first unmet step.
        break;
    }
    None
}

/// Early proactive TP only applies while at least this many seconds remain.
pub const EARLY_PROACTIVE_TP_MIN_TIME_LEFT_SEC: i64 = 90;

/// Stored-tier offset so early tiers never collide with size-scaled tiers.
pub const EARLY_TP_TIER_BASE: u8 = 100;

/// One early proactive take-profit tranche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EarlyTpStep {
    /// Value to persist in the done-tier map (`EARLY_TP_TIER_BASE + 1..=3`).
    pub stored_tier: u8,
    pub close_ratio: Decimal,
}

/// Three-tier early high-price take-profit (`0.90 / 0.94 / 0.97`). Only fires
/// with `time_left_sec >= 90`; later rounds rely on the existing ceiling TP.
pub fn next_early_high_tp_step(
    done_tier: u8,
    entry_price: Decimal,
    bid_price: Decimal,
    time_left_sec: i64,
) -> Option<EarlyTpStep> {
    if time_left_sec < EARLY_PROACTIVE_TP_MIN_TIME_LEFT_SEC
        || entry_price <= Decimal::ZERO
        || entry_price >= Decimal::ONE
        || bid_price <= entry_price
    {
        return None;
    }
    let gain = bid_price - entry_price;
    let u = gain / (Decimal::ONE - entry_price);
    let t1 =
        (bid_price >= dec!(0.90) && gain >= dec!(0.03)) || (u >= dec!(0.35) && gain >= dec!(0.04));
    let t2 =
        (bid_price >= dec!(0.94) && gain >= dec!(0.05)) || (u >= dec!(0.65) && gain >= dec!(0.06));
    let t3 = (bid_price >= dec!(0.97) && gain >= dec!(0.06)) || u >= dec!(0.85);
    let (tier, ratio) = if t3 {
        (3u8, Decimal::ONE)
    } else if t2 {
        (2, dec!(0.50))
    } else if t1 {
        (1, dec!(0.50))
    } else {
        return None;
    };
    let stored = EARLY_TP_TIER_BASE + tier;
    if done_tier >= stored {
        return None;
    }
    Some(EarlyTpStep {
        stored_tier: stored,
        close_ratio: ratio,
    })
}

/// Compute absolute stop-floor price corresponding to `offset_pct` relative to
/// `entry_price`, clamped to legal `[0.01, 0.99]` binary ticks.
pub fn stop_floor_price(entry_price: Decimal, offset_pct: Decimal) -> Decimal {
    let raw = entry_price * (Decimal::ONE + offset_pct / Decimal::ONE_HUNDRED);
    raw.round_dp(2).clamp(dec!(0.01), dec!(0.99))
}

/// Plan integer-share progressive BUY batches for an opening order.
///
/// - Small orders stay 1 atomic order (`vec![total_shares]`).
/// - Medium orders split into 2 batches only when notional exceeds `$50` or
///   the order exceeds 35% of live visible L2 ask depth.
/// - Heavy orders split into 3+ batches; SuperHeavy orders split into 4+ batches.
/// - Every returned batch is a whole integer `>= min_shares`, strictly summing
///   to `total_shares.trunc()`.
pub fn plan_entry_batches(
    total_shares: Decimal,
    price: Decimal,
    account_equity: Decimal,
    ask_depth_shares: Option<Decimal>,
    min_shares: Decimal,
) -> Vec<Decimal> {
    let total_int = total_shares.trunc();
    let min_int = min_shares.trunc().max(Decimal::ONE);
    if total_int <= Decimal::ZERO || price <= Decimal::ZERO {
        return Vec::new();
    }
    if total_int < min_int * dec!(2) {
        return vec![total_int];
    }
    let notional = total_int * price;
    let tier = PositionScaleTier::classify(notional, total_int, account_equity);

    let depth_cap = ask_depth_shares
        .filter(|d| *d > Decimal::ZERO)
        .map(|d| (d * ENTRY_BATCH_MAX_DEPTH_FRAC).trunc().max(min_int));
    let depth_constrained = depth_cap.is_some_and(|cap| total_int > cap);

    let base_batches: usize = match tier {
        PositionScaleTier::Small => 1,
        PositionScaleTier::Medium => {
            if notional > dec!(50) || depth_constrained {
                2
            } else {
                1
            }
        }
        PositionScaleTier::Heavy => 3,
        PositionScaleTier::SuperHeavy => 4,
    };

    let depth_batches: usize = if tier == PositionScaleTier::Small {
        1
    } else if let Some(cap) = depth_cap
        && cap > Decimal::ZERO
        && total_int > cap
    {
        let needed = (total_int / cap).ceil();
        needed.to_string().parse::<usize>().unwrap_or(1)
    } else {
        1
    };

    let max_feasible = (total_int / min_int)
        .trunc()
        .to_string()
        .parse::<usize>()
        .unwrap_or(1);
    let target_batches = base_batches
        .max(depth_batches)
        .min(MAX_ENTRY_BATCHES)
        .min(max_feasible)
        .max(1);

    if target_batches <= 1 {
        return vec![total_int];
    }

    // Front-loaded weights so Batch 1 captures immediate alpha while later
    // batches scale in safely only if the thesis stays intact.
    let weights: &[Decimal] = match target_batches {
        2 => &[dec!(0.55), dec!(0.45)],
        3 => &[dec!(0.40), dec!(0.35), dec!(0.25)],
        4 => &[dec!(0.30), dec!(0.25), dec!(0.25), dec!(0.20)],
        _ => &[dec!(0.24), dec!(0.22), dec!(0.20), dec!(0.18), dec!(0.16)],
    };

    let mut out = Vec::with_capacity(weights.len());
    let mut remaining = total_int;
    for (idx, &w) in weights.iter().enumerate() {
        let slots_left = weights.len() - idx - 1;
        if slots_left == 0 {
            if remaining >= min_int {
                out.push(remaining);
            } else if let Some(last) = out.last_mut() {
                *last += remaining;
            }
            remaining = Decimal::ZERO;
            break;
        }
        let reserve_for_rest = min_int * Decimal::from(slots_left as u64);
        let max_this = (remaining - reserve_for_rest).max(min_int);
        let raw = (total_int * w).trunc().max(min_int).min(max_this);
        out.push(raw);
        remaining -= raw;
    }
    if remaining > Decimal::ZERO
        && let Some(last) = out.last_mut()
    {
        *last += remaining;
    }
    out
}

/// Plan the integer-share direct SELL batch size for an exit order so large
/// exits do not sweep through thin resting bid books in a single catastrophic
/// impact candle. Small exits (`< 20` shares or `<= $25`) remain atomic.
pub fn plan_exit_sell_batch(
    requested_shares: Decimal,
    price: Decimal,
    avail_bid_depth: Decimal,
    min_shares: Decimal,
) -> Decimal {
    let req_int = requested_shares.trunc();
    let min_int = min_shares.trunc().max(Decimal::ONE);
    if req_int < EXIT_BATCH_MIN_SHARES
        || req_int * price <= EXIT_BATCH_MIN_NOTIONAL_USD
        || avail_bid_depth <= Decimal::ZERO
    {
        return req_int;
    }
    let cap = (avail_bid_depth * EXIT_BATCH_MAX_DEPTH_FRAC)
        .trunc()
        .max(min_int);
    if req_int <= cap {
        return req_int;
    }
    // Never leave untradeable `< min_int` dust on the position.
    if req_int - cap < min_int {
        return req_int;
    }
    cap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_tiers_increase_monotonically_with_position_size() {
        assert_eq!(
            PositionScaleTier::classify(dec!(20), dec!(30), dec!(1000)),
            PositionScaleTier::Small
        );
        assert_eq!(
            PositionScaleTier::classify(dec!(45), dec!(60), dec!(1000)),
            PositionScaleTier::Medium
        );
        assert_eq!(
            PositionScaleTier::classify(dec!(100), dec!(140), dec!(1000)),
            PositionScaleTier::Heavy
        );
        assert_eq!(
            PositionScaleTier::classify(dec!(240), dec!(320), dec!(1000)),
            PositionScaleTier::SuperHeavy
        );
        // Micro share counts never over-slice even if cost is high.
        assert_eq!(
            PositionScaleTier::classify(dec!(12), dec!(12), dec!(100)),
            PositionScaleTier::Small
        );
        assert_eq!(PositionScaleTier::Small.tp_schedule().len(), 0);
        assert_eq!(PositionScaleTier::Medium.tp_schedule().len(), 1);
        assert_eq!(PositionScaleTier::Heavy.tp_schedule().len(), 2);
        assert_eq!(PositionScaleTier::SuperHeavy.tp_schedule().len(), 3);
        assert_eq!(PositionScaleTier::Small.sl_schedule(false).len(), 0);
        assert_eq!(PositionScaleTier::Medium.sl_schedule(false).len(), 1);
        assert_eq!(PositionScaleTier::Heavy.sl_schedule(false).len(), 2);
        assert_eq!(PositionScaleTier::SuperHeavy.sl_schedule(false).len(), 3);
    }

    #[test]
    fn entry_batching_keeps_small_atomic_and_splits_heavy_into_integers() {
        let small = plan_entry_batches(dec!(20), dec!(0.80), dec!(1000), Some(dec!(500)), dec!(5));
        assert_eq!(small, vec![dec!(20)]);

        let heavy = plan_entry_batches(dec!(150), dec!(0.70), dec!(1000), Some(dec!(300)), dec!(5));
        assert_eq!(heavy.len(), 3);
        assert_eq!(heavy.iter().copied().sum::<Decimal>(), dec!(150));
        assert!(heavy.iter().all(|b| b.fract().is_zero() && *b >= dec!(5)));

        let super_heavy =
            plan_entry_batches(dec!(300), dec!(0.75), dec!(1000), Some(dec!(200)), dec!(5));
        assert!(super_heavy.len() >= 4);
        assert_eq!(super_heavy.iter().copied().sum::<Decimal>(), dec!(300));
        assert!(
            super_heavy
                .iter()
                .all(|b| b.fract().is_zero() && *b >= dec!(5))
        );
    }

    #[test]
    fn exit_batching_caps_large_sells_against_thin_bids_without_dust() {
        // Small exit remains atomic.
        assert_eq!(
            plan_exit_sell_batch(dec!(15), dec!(0.70), dec!(20), dec!(5)),
            dec!(15)
        );
        // Large exit into thin 100-share bid book caps at 45 shares (45% of depth).
        assert_eq!(
            plan_exit_sell_batch(dec!(120), dec!(0.70), dec!(100), dec!(5)),
            dec!(45)
        );
        // Never leaves < 5 share dust remainder.
        assert_eq!(
            plan_exit_sell_batch(dec!(48), dec!(0.70), dec!(100), dec!(5)),
            dec!(48)
        );
    }

    #[test]
    fn collective_drawdown_accelerates_sl_triggers_and_promotes_tier() {
        let base = PositionScaleTier::Medium;
        let promoted = base.promote_for_collective_stress(dec!(40));
        assert_eq!(promoted, PositionScaleTier::Heavy);
        let normal_t1 = promoted.sl_schedule(false)[0].trigger_stop_frac;
        let stress_t1 = promoted.sl_schedule(true)[0].trigger_stop_frac;
        assert!(stress_t1 < normal_t1);
    }

    #[test]
    fn early_high_tp_three_tier_progression_and_time_gate() {
        let e = dec!(0.86);
        assert!(next_early_high_tp_step(0, e, dec!(0.89), 120).is_none());
        let s1 = next_early_high_tp_step(0, e, dec!(0.91), 120).unwrap();
        assert_eq!(s1.stored_tier, 101);
        assert_eq!(s1.close_ratio, dec!(0.50));
        assert!(next_early_high_tp_step(101, e, dec!(0.91), 120).is_none());
        let s2 = next_early_high_tp_step(101, e, dec!(0.95), 120).unwrap();
        assert_eq!(s2.stored_tier, 102);
        let s3 = next_early_high_tp_step(102, e, dec!(0.98), 120).unwrap();
        assert_eq!(s3.stored_tier, 103);
        assert_eq!(s3.close_ratio, Decimal::ONE);
        assert!(next_early_high_tp_step(0, e, dec!(0.95), 60).is_none());
    }

    #[test]
    fn next_scale_tp_step_ratchets_monotonically_and_respects_min_gain() {
        // Heavy position entered at 0.50: upside = 0.50; T1 needs 40% upside => 0.70.
        assert!(next_scale_tp_step(PositionScaleTier::Heavy, 0, dec!(0.50), dec!(0.68)).is_none());
        let s1 = next_scale_tp_step(PositionScaleTier::Heavy, 0, dec!(0.50), dec!(0.70))
            .expect("tier 1 should fire");
        assert_eq!(s1.tier, 1);
        assert_eq!(s1.stop_floor_offset_pct, Some(dec!(-12)));
        // T2 needs 68% upside => 0.84.
        assert!(next_scale_tp_step(PositionScaleTier::Heavy, 1, dec!(0.50), dec!(0.80)).is_none());
        let s2 = next_scale_tp_step(PositionScaleTier::Heavy, 1, dec!(0.50), dec!(0.84))
            .expect("tier 2 should fire");
        assert_eq!(s2.tier, 2);
        assert_eq!(s2.stop_floor_offset_pct, Some(dec!(2)));
    }
}
