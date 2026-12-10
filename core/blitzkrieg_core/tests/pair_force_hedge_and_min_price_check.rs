//! Acceptance checks for pair strategy low-price forced hedge (< 0.20)
//! and minimum leg price floor (>= 0.30) on the live pair_btc_mid_5m_maker package.

use std::path::PathBuf;

use blitzkrieg_core::model::{CryptoMarket, OrderbookSnapshot};
use blitzkrieg_core::strategies::{EngineStrategy, HeldPosition, StrategyCtx};
use blitzkrieg_core::strategy_engine::lua_loader::{LuaEngineAdapter, load_lua_package};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

const NOW: i64 = 1_700_000_000_000;
const ROUND_SEC: i64 = 300;
const UP: &str = "btc_up_tok";
const DOWN: &str = "btc_down_tok";

fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../user_layer/strategies_lua/pair_btc_mid_5m_maker")
}

fn adapter() -> LuaEngineAdapter {
    let loaded = load_lua_package(&package_dir()).expect("pair_btc_mid_5m_maker must load");
    LuaEngineAdapter::new(loaded.strategy, loaded.tunables)
}

fn market() -> CryptoMarket {
    CryptoMarket {
        asset: "BTC".into(),
        condition_id: "cond_btc_5m".into(),
        question_id: "q_btc_5m".into(),
        up_token_id: UP.into(),
        down_token_id: DOWN.into(),
        up_price: dec!(0.50),
        down_price: dec!(0.50),
        expires_at_ms: NOW + 200_000,
        round_slot: NOW / (ROUND_SEC * 1000),
        round_duration_sec: ROUND_SEC,
        archive_verdict: false,
        venue: String::new(),
        neg_risk: false,
        question: "BTC 5m up or down".into(),
    }
}

fn token_book(token: &str, bid: Decimal, ask: Decimal, ts: i64) -> OrderbookSnapshot {
    OrderbookSnapshot::from_levels(
        token.to_string(),
        vec![(bid, dec!(600))],
        vec![(ask, dec!(600))],
        ts,
    )
}

fn held_up(entry: &str, shares: &str) -> Vec<HeldPosition> {
    vec![HeldPosition {
        strategy: "pair_btc_mid_5m_maker".into(),
        account_id: blitzkrieg_core::model::default_account_id().to_string(),
        condition_id: "cond_btc_5m".into(),
        token_id: UP.into(),
        direction: "up".into(),
        shares: shares.into(),
        entry_price: entry.into(),
        round_slot: NOW / (ROUND_SEC * 1000),
    }]
}

#[test]
fn low_price_single_leg_triggers_force_hedge_outside_final_window() {
    let mut a = adapter();
    let markets = vec![market()];
    let up_book = token_book(UP, dec!(0.19), dec!(0.20), NOW);
    let down_book = token_book(DOWN, dec!(0.80), dec!(0.82), NOW);
    let fresh = move |t: &str| match t {
        UP => Some(up_book.clone()),
        DOWN => Some(down_book.clone()),
        _ => None,
    };
    let held = held_up("0.45", "10.00");
    // 200s remaining is well outside the final 90s force_hedge_sec window.
    let ctx = StrategyCtx::new(&markets, NOW / (ROUND_SEC * 1000), 200, NOW, &fresh)
        .with_positions(&held);
    let cands = a.find_candidates(&ctx);
    assert_eq!(
        cands.len(),
        1,
        "expected forced hedge on DOWN leg: {cands:?}"
    );
    assert_eq!(cands[0].token_id, DOWN);
    assert_eq!(cands[0].price, dec!(0.82));
    assert!(
        cands[0].reason.starts_with("gap-fill-taker"),
        "expected gap-fill-taker reason, got: {}",
        cands[0].reason
    );
}

#[test]
fn single_leg_above_threshold_does_not_force_hedge_outside_final_window() {
    let mut a = adapter();
    let markets = vec![market()];
    let up_book = token_book(UP, dec!(0.25), dec!(0.26), NOW);
    let down_book = token_book(DOWN, dec!(0.74), dec!(0.76), NOW);
    let fresh = move |t: &str| match t {
        UP => Some(up_book.clone()),
        DOWN => Some(down_book.clone()),
        _ => None,
    };
    let held = held_up("0.45", "10.00");
    // Held leg price 0.25 >= 0.20 outside final window -> must NOT emit gap-fill-taker
    // (passive maker gap-fill capped at top_up_cap - basis is still allowed).
    let ctx = StrategyCtx::new(&markets, NOW / (ROUND_SEC * 1000), 200, NOW, &fresh)
        .with_positions(&held);
    let cands = a.find_candidates(&ctx);
    assert!(
        cands
            .iter()
            .all(|c| !c.reason.starts_with("gap-fill-taker")),
        "must not force hedge when held leg price >= 0.20 outside final window: {cands:?}"
    );
}

#[test]
fn fresh_pair_entry_skips_leg_priced_below_0_30() {
    let mut a = adapter();
    let markets = vec![market()];

    // Case 1: UP ask 0.29 < 0.30 -> must skip fresh entry.
    let up_cheap = token_book(UP, dec!(0.28), dec!(0.29), NOW);
    let down_exp = token_book(DOWN, dec!(0.68), dec!(0.70), NOW);
    let fresh_cheap = move |t: &str| match t {
        UP => Some(up_cheap.clone()),
        DOWN => Some(down_exp.clone()),
        _ => None,
    };
    let ctx_cheap = StrategyCtx::new(&markets, NOW / (ROUND_SEC * 1000), 250, NOW, &fresh_cheap);
    let cands_cheap = a.find_candidates(&ctx_cheap);
    assert!(
        cands_cheap.is_empty(),
        "must not buy legs priced below 0.30: {cands_cheap:?}"
    );

    // Case 2: Both legs >= 0.30 and sum <= max_pair_cost -> emits both legs.
    let up_ok = token_book(UP, dec!(0.44), dec!(0.45), NOW + 1_000);
    let down_ok = token_book(DOWN, dec!(0.44), dec!(0.45), NOW + 1_000);
    let fresh_ok = move |t: &str| match t {
        UP => Some(up_ok.clone()),
        DOWN => Some(down_ok.clone()),
        _ => None,
    };
    let ctx_ok = StrategyCtx::new(
        &markets,
        NOW / (ROUND_SEC * 1000),
        249,
        NOW + 1_000,
        &fresh_ok,
    );
    let cands_ok = a.find_candidates(&ctx_ok);
    assert_eq!(
        cands_ok.len(),
        2,
        "balanced pair with both legs >= 0.30 must emit both legs: {cands_ok:?}"
    );
}
