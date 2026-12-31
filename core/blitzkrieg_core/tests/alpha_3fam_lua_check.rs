//! Integration verification for the 3 orthogonal alpha Lua strategies
//! transferred from `scripts/walkforward-30d-ci-gate.py`:
//! - `spot_pm_lead_lag`: 8-15 bps spot move while PM book still lags (<= 0.60)
//! - `late_spot_drift`: late-window (20-120s) spot drift >= 8 bps from round open

use std::collections::HashMap;
use std::path::PathBuf;

use blitzkrieg_core::model::{CryptoMarket, OrderbookSnapshot, default_account_id};
use blitzkrieg_core::strategies::{EngineStrategy, HeldPosition, StrategyCtx};
use blitzkrieg_core::strategy_engine::lua_loader::{LuaEngineAdapter, load_lua_package};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

const SLOT: i64 = 5_700_100;
const BASE_MS: i64 = SLOT * 300_000;

fn strategy_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../user_layer/strategies_lua")
        .join(name)
}

fn load_optional_adapter(name: &str) -> Option<LuaEngineAdapter> {
    let dir = strategy_dir(name);
    if !dir.join("manifest.json").exists() {
        eprintln!("skipping optional example strategy `{name}`: manifest.json not present");
        return None;
    }
    let loaded = load_lua_package(&dir)
        .unwrap_or_else(|e| panic!("failed to load Lua strategy `{name}`: {e}"));
    Some(LuaEngineAdapter::new(loaded.strategy, loaded.tunables))
}

fn make_market(asset: &str, expires_at_ms: i64) -> CryptoMarket {
    let lo = asset.to_ascii_lowercase();
    CryptoMarket {
        asset: asset.to_string(),
        condition_id: format!("cond-{lo}"),
        question_id: format!("q-{lo}"),
        up_token_id: format!("tok-{lo}-up"),
        down_token_id: format!("tok-{lo}-down"),
        up_price: dec!(0.50),
        down_price: dec!(0.50),
        expires_at_ms,
        round_slot: SLOT,
        round_duration_sec: 300,
        archive_verdict: false,
        venue: String::new(),
        neg_risk: false,
        question: format!("{asset} 5m up or down"),
    }
}

fn make_book(token: &str, bid: Decimal, ask: Decimal, ts: i64) -> OrderbookSnapshot {
    OrderbookSnapshot::from_levels(
        token.to_string(),
        vec![(bid, dec!(400))],
        vec![(ask, dec!(400))],
        ts,
    )
}

fn feed_books(a: &mut LuaEngineAdapter, books: &HashMap<String, OrderbookSnapshot>, ts: i64) {
    for (tok, snap) in books {
        a.on_book(tok, snap, ts);
    }
}

#[test]
fn spot_pm_lead_lag_fires_on_lagged_move_and_honors_thesis_death() {
    let Some(mut a) = load_optional_adapter("spot_pm_lead_lag") else {
        return;
    };
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp)];
    a.on_round(SLOT, 240, BASE_MS + 60_000);

    let ts0 = BASE_MS + 60_000;
    let mut books = HashMap::new();
    books.insert(
        "tok-btc-up".into(),
        make_book("tok-btc-up", dec!(0.54), dec!(0.56), ts0),
    );
    books.insert(
        "tok-btc-down".into(),
        make_book("tok-btc-down", dec!(0.44), dec!(0.46), ts0),
    );
    a.on_spot("BTC:RAW", dec!(60000), ts0);
    feed_books(&mut a, &books, ts0);
    let fresh0 = |t: &str| books.get(t).cloned();
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 240, ts0, &fresh0))
            .is_empty(),
        "must stay silent at round open before spot moves"
    );

    // +3 bps is below min_sop_bps (8 bps) -> still silent.
    let ts1 = ts0 + 10_000;
    a.on_spot("BTC:RAW", dec!(60018), ts1);
    books.insert(
        "tok-btc-up".into(),
        make_book("tok-btc-up", dec!(0.54), dec!(0.56), ts1),
    );
    feed_books(&mut a, &books, ts1);
    let fresh1 = |t: &str| books.get(t).cloned();
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 230, ts1, &fresh1))
            .is_empty(),
        "must stay silent on +3 bps move"
    );

    // +12 bps while PM UP mid = 0.55 (<= 0.60) -> fires passively at best_bid (0.54).
    let ts2 = ts1 + 10_000;
    a.on_spot("BTC:RAW", dec!(60072), ts2);
    books.insert(
        "tok-btc-up".into(),
        make_book("tok-btc-up", dec!(0.54), dec!(0.56), ts2),
    );
    feed_books(&mut a, &books, ts2);
    let fresh2 = |t: &str| books.get(t).cloned();
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 220, ts2, &fresh2));
    assert_eq!(cands.len(), 1, "expected 1 lead-lag entry: {cands:?}");
    assert_eq!(cands[0].token_id, "tok-btc-up");
    assert_eq!(cands[0].price, dec!(0.54));

    // Reversal to -15 bps with >= 30s left triggers thesis_death_exit.
    let held = vec![HeldPosition {
        strategy: "spot_pm_lead_lag".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.54".into(),
        round_slot: SLOT,
    }];
    let ts3 = ts2 + 10_000;
    a.on_spot("BTC:RAW", dec!(59910), ts3);
    let _ = a.find_candidates(
        &StrategyCtx::new(&markets, SLOT, 210, ts3, &fresh2).with_positions(&held),
    );
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "expected thesis_death_exit on reversal: {exits:?}"
    );
}

#[test]
fn late_spot_drift_fires_only_inside_late_window() {
    let Some(mut a) = load_optional_adapter("late_spot_drift") else {
        return;
    };
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("SOL", exp)];
    a.on_round(SLOT, 200, BASE_MS + 100_000);

    let ts0 = BASE_MS + 100_000;
    let mut books = HashMap::new();
    books.insert(
        "tok-btc-up".into(),
        make_book("tok-btc-up", dec!(0.79), dec!(0.81), ts0),
    );
    books.insert(
        "tok-btc-down".into(),
        make_book("tok-btc-down", dec!(0.19), dec!(0.21), ts0),
    );
    books.insert(
        "tok-sol-up".into(),
        make_book("tok-sol-up", dec!(0.79), dec!(0.81), ts0),
    );
    books.insert(
        "tok-sol-down".into(),
        make_book("tok-sol-down", dec!(0.19), dec!(0.21), ts0),
    );
    a.on_spot("BTC:RAW", dec!(100_000.00), ts0);
    a.on_spot("SOL:RAW", dec!(150.00), ts0);
    feed_books(&mut a, &books, ts0);
    let fresh0 = |t: &str| books.get(t).cloned();
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 200, ts0, &fresh0))
            .is_empty()
    );

    // +10 bps at time_left = 180s (outside 20-120s window) -> silent.
    let ts1 = ts0 + 20_000;
    a.on_spot("BTC:RAW", dec!(100_100.00), ts1);
    a.on_spot("SOL:RAW", dec!(150.15), ts1);
    books.insert(
        "tok-btc-up".into(),
        make_book("tok-btc-up", dec!(0.79), dec!(0.81), ts1),
    );
    books.insert(
        "tok-sol-up".into(),
        make_book("tok-sol-up", dec!(0.79), dec!(0.81), ts1),
    );
    feed_books(&mut a, &books, ts1);
    let fresh1 = |t: &str| books.get(t).cloned();
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 180, ts1, &fresh1))
            .is_empty(),
        "must stay silent outside 20-120s late window"
    );

    // Same +10 bps at time_left = 60s (inside 20-120s window) -> fires passively on BTC only (SOL stays silent under BTC,ETH allowlist).
    let ts2 = BASE_MS + 240_000;
    a.on_spot("BTC:RAW", dec!(100_100.00), ts2);
    a.on_spot("SOL:RAW", dec!(150.15), ts2);
    books.insert(
        "tok-btc-up".into(),
        make_book("tok-btc-up", dec!(0.79), dec!(0.81), ts2),
    );
    books.insert(
        "tok-sol-up".into(),
        make_book("tok-sol-up", dec!(0.79), dec!(0.81), ts2),
    );
    feed_books(&mut a, &books, ts2);
    let fresh2 = |t: &str| books.get(t).cloned();
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 60, ts2, &fresh2));
    assert_eq!(
        cands.len(),
        1,
        "expected 1 late drift entry (BTC only, SOL silent): {cands:?}"
    );
    assert_eq!(cands[0].token_id, "tok-btc-up");
    assert_eq!(cands[0].price, dec!(0.79));

    // Reversal to -15 bps with >= 30s left triggers thesis_death_exit.
    let held = vec![HeldPosition {
        strategy: "late_spot_drift".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.79".into(),
        round_slot: SLOT,
    }];
    let ts3 = ts2 + 10_000;
    a.on_spot("BTC:RAW", dec!(99_850.00), ts3);
    let _ = a
        .find_candidates(&StrategyCtx::new(&markets, SLOT, 50, ts3, &fresh2).with_positions(&held));
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "expected thesis_death_exit on -15 bps reversal: {exits:?}"
    );
}

#[test]
fn core_favorite_strategies_fire_thesis_death_without_lua_scoping_errors() {
    for (pkg, token_id, direction, reversal_spot) in [
        (
            "mined_panic_flight_winner_g1_1",
            "tok-btc-down",
            "down",
            dec!(100_150.00), // +15 bps against DOWN -> -15 bps signed
        ),
        (
            "elevated_vol_breakout_maker",
            "tok-btc-up",
            "up",
            dec!(99_850.00), // -15 bps against UP
        ),
    ] {
        let Some(mut a) = load_optional_adapter(pkg) else {
            continue;
        };
        let exp = BASE_MS + 300_000;
        let markets = vec![make_market("BTC", exp)];
        let ts0 = BASE_MS + 60_000;
        a.on_round(SLOT, 240, ts0);

        let mut books = HashMap::new();
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.50), dec!(0.52), ts0),
        );
        books.insert(
            "tok-btc-down".into(),
            make_book("tok-btc-down", dec!(0.48), dec!(0.50), ts0),
        );
        a.on_spot("BTC:RAW", dec!(100_000.00), ts0);
        a.on_spot("BTC", dec!(100_000.00), ts0);
        feed_books(&mut a, &books, ts0);
        let fresh0 = |t: &str| books.get(t).cloned();
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 240, ts0, &fresh0));

        // Now hold the leg and reverse spot by -15 bps against the held direction with 90s left.
        let held = vec![HeldPosition {
            strategy: pkg.into(),
            account_id: default_account_id().to_string(),
            condition_id: "cond-btc".into(),
            token_id: token_id.into(),
            direction: direction.into(),
            shares: "10".into(),
            entry_price: "0.86".into(),
            round_slot: SLOT,
        }];
        let ts1 = BASE_MS + 210_000;
        a.on_spot("BTC:RAW", reversal_spot, ts1);
        a.on_spot("BTC", reversal_spot, ts1);
        let _ = a.find_candidates(
            &StrategyCtx::new(&markets, SLOT, 90, ts1, &fresh0).with_positions(&held),
        );
        let exits = a.take_exit_intents();
        assert!(
            exits
                .iter()
                .any(|e| e.reason == "thesis_death_exit" && e.token_id == token_id),
            "{pkg}: expected thesis_death_exit on -15 bps spot reversal, got {exits:?}"
        );
    }
}

#[test]
fn hf_5m_orthogonal_specialists_fire_on_signal_and_honor_thesis_death() {
    let cases = [
        (
            "btc_vol_breakout_5m_taker",
            "BTC",
            "tok-btc-up",
            "up",
            120i64,
            dec!(0.85),
            dec!(0.86),
            dec!(100_200.00), // +20 bps -> v3 >= 14, sop >= 10, imp >= 4
            dec!(99_700.00),  // -30 bps -> <= -25 bps thesis death
        ),
        (
            "early_impulse_5m_taker",
            "BTC",
            "tok-btc-up",
            "up",
            220i64,
            dec!(0.78),
            dec!(0.79),
            dec!(100_180.00), // +18 bps -> sop >= 16, imp >= 4
            dec!(99_880.00),  // -12 bps -> <= -2 bps thesis death
        ),
    ];

    for (pkg, asset, token_id, direction, tl, bid, ask, surge_spot, rev_spot) in cases {
        let mut a = load_optional_adapter(pkg)
            .unwrap_or_else(|| panic!("expected canonical 5m specialist `{pkg}` to load"));
        let exp = BASE_MS + 300_000;
        let markets = vec![make_market(asset, exp)];
        let open_spot = match asset {
            "BTC" => dec!(100_000.00),
            "ETH" => dec!(3_000.00),
            _ => dec!(100.00),
        };
        let ts0 = BASE_MS + 30_000;
        a.on_round(SLOT, 270, ts0);
        let mut books = HashMap::new();
        books.insert(
            format!("tok-{}-up", asset.to_ascii_lowercase()),
            make_book(
                &format!("tok-{}-up", asset.to_ascii_lowercase()),
                bid,
                ask,
                ts0,
            ),
        );
        books.insert(
            format!("tok-{}-down", asset.to_ascii_lowercase()),
            make_book(
                &format!("tok-{}-down", asset.to_ascii_lowercase()),
                Decimal::ONE - ask,
                Decimal::ONE - bid,
                ts0,
            ),
        );
        a.on_spot(&format!("{asset}:RAW"), open_spot, ts0);
        a.on_spot(asset, open_spot, ts0);
        feed_books(&mut a, &books, ts0);
        let fresh0 = |t: &str| books.get(t).cloned();
        assert!(
            a.find_candidates(&StrategyCtx::new(&markets, SLOT, 270, ts0, &fresh0))
                .is_empty(),
            "{pkg}: must stay flat at open before spot displacement"
        );

        let ts1 = exp - tl * 1_000;
        a.on_spot(&format!("{asset}:RAW"), surge_spot, ts1);
        a.on_spot(asset, surge_spot, ts1);
        books.insert(
            format!("tok-{}-up", asset.to_ascii_lowercase()),
            make_book(
                &format!("tok-{}-up", asset.to_ascii_lowercase()),
                bid,
                ask,
                ts1,
            ),
        );
        feed_books(&mut a, &books, ts1);
        let fresh1 = |t: &str| books.get(t).cloned();
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, tl, ts1, &fresh1));
        assert_eq!(
            cands.len(),
            1,
            "{pkg}: expected 1 entry candidate, got {cands:?}"
        );
        assert_eq!(cands[0].token_id, token_id);
        assert!(
            cands[0].price >= ask,
            "{pkg}: marketable taker limit {} must cover ask {ask}",
            cands[0].price
        );

        let held = vec![HeldPosition {
            strategy: pkg.into(),
            account_id: default_account_id().to_string(),
            condition_id: format!("cond-{}", asset.to_ascii_lowercase()),
            token_id: token_id.into(),
            direction: direction.into(),
            shares: "10".into(),
            entry_price: ask.to_string(),
            round_slot: SLOT,
        }];
        let ts2 = ts1 + 5_000;
        let tl2 = (tl - 5).max(30);
        a.on_spot(&format!("{asset}:RAW"), rev_spot, ts2);
        a.on_spot(asset, rev_spot, ts2);
        let _ = a.find_candidates(
            &StrategyCtx::new(&markets, SLOT, tl2, ts2, &fresh1).with_positions(&held),
        );
        let exits = a.take_exit_intents();
        assert!(
            exits
                .iter()
                .any(|e| e.reason == "thesis_death_exit" && e.token_id == token_id),
            "{pkg}: expected thesis_death_exit on reversal, got {exits:?}"
        );
    }
}

#[test]
fn unified_seven_pair_strategy_enforces_btc_macro_alignment_on_altcoins() {
    let mut a = load_optional_adapter("btc_vol_breakout_5m_taker")
        .expect("btc_vol_breakout_5m_taker must load");
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("DOGE", exp)];
    let ts0 = BASE_MS + 30_000;
    a.on_round(SLOT, 270, ts0);

    let mut books = HashMap::new();
    books.insert(
        "tok-doge-up".into(),
        make_book("tok-doge-up", dec!(0.85), dec!(0.86), ts0),
    );
    books.insert(
        "tok-doge-down".into(),
        make_book("tok-doge-down", dec!(0.14), dec!(0.15), ts0),
    );
    a.on_spot("BTC:RAW", dec!(100_000.00), ts0);
    a.on_spot("DOGE:RAW", dec!(0.2000), ts0);
    feed_books(&mut a, &books, ts0);
    let fresh0 = |t: &str| books.get(t).cloned();
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 270, ts0, &fresh0))
            .is_empty()
    );

    // DOGE surges +25 bps while BTC stays flat (+0 bps < btc_align_bps=6.0) -> blocked!
    let ts1 = exp - 120_000;
    a.on_spot("BTC:RAW", dec!(100_000.00), ts1);
    a.on_spot("DOGE:RAW", dec!(0.2005), ts1);
    books.insert(
        "tok-doge-up".into(),
        make_book("tok-doge-up", dec!(0.85), dec!(0.86), ts1),
    );
    feed_books(&mut a, &books, ts1);
    let fresh1 = |t: &str| books.get(t).cloned();
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 120, ts1, &fresh1))
            .is_empty(),
        "DOGE breakout must wait for BTC macro alignment"
    );

    // BTC aligns (+7 bps >= 6.0) -> unified parameterized strategy fires on DOGE without copy-pasting!
    let ts2 = exp - 110_000;
    a.on_spot("BTC:RAW", dec!(100_070.00), ts2);
    a.on_spot("DOGE:RAW", dec!(0.2005), ts2);
    books.insert(
        "tok-doge-up".into(),
        make_book("tok-doge-up", dec!(0.85), dec!(0.86), ts2),
    );
    feed_books(&mut a, &books, ts2);
    let fresh2 = |t: &str| books.get(t).cloned();
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 110, ts2, &fresh2));
    assert!(
        cands.iter().any(|c| c.token_id == "tok-doge-up"),
        "expected unified strategy to fire on DOGE once BTC aligns: {cands:?}"
    );
}

#[test]
fn early_impulse_5m_enforces_persistence_whipsaw_mad_and_prompt_thesis_death() {
    let mut a =
        load_optional_adapter("early_impulse_5m_taker").expect("early_impulse_5m_taker must load");
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("SOL", exp)];
    let ts0 = BASE_MS + 30_000; // tl = 270s
    a.on_round(SLOT, 270, ts0);

    let mut books = HashMap::new();
    let set_pair = |books: &mut HashMap<String, OrderbookSnapshot>,
                    asset_lc: &str,
                    bid: Decimal,
                    ask: Decimal,
                    ts: i64| {
        books.insert(
            format!("tok-{asset_lc}-up"),
            make_book(&format!("tok-{asset_lc}-up"), bid, ask, ts),
        );
        books.insert(
            format!("tok-{asset_lc}-down"),
            make_book(
                &format!("tok-{asset_lc}-down"),
                Decimal::ONE - ask,
                Decimal::ONE - bid,
                ts,
            ),
        );
    };
    set_pair(&mut books, "btc", dec!(0.50), dec!(0.51), ts0);
    set_pair(&mut books, "sol", dec!(0.50), dec!(0.51), ts0);
    a.on_spot("BTC:RAW", dec!(100_000.00), ts0);
    a.on_spot("SOL:RAW", dec!(100.00), ts0);
    feed_books(&mut a, &books, ts0);
    let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 270, ts0, &|t| {
        books.get(t).cloned()
    }));

    // 1) Choppy/whipsaw BTC token mid (step jumps >= 7c -> MAD > max_tok_mad=0.025) must block entry.
    for (i, (bid, ask, spot_px)) in [
        (dec!(0.65), dec!(0.66), dec!(100_000.00)),
        (dec!(0.73), dec!(0.74), dec!(100_000.00)),
        (dec!(0.66), dec!(0.67), dec!(100_160.00)),
        (dec!(0.75), dec!(0.76), dec!(100_180.00)),
    ]
    .into_iter()
    .enumerate()
    {
        let ts = BASE_MS + 50_000 + (i as i64) * 2_000; // tl = 250..244s
        let tl = (exp - ts) / 1_000;
        a.on_spot("BTC:RAW", spot_px, ts);
        a.on_spot("SOL:RAW", dec!(100.05), ts);
        set_pair(&mut books, "btc", bid, ask, ts);
        feed_books(&mut a, &books, ts);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, tl, ts, &|t| {
            books.get(t).cloned()
        }));
        assert!(
            cands.is_empty(),
            "whipsaw BTC book (step {i}, MAD > 0.025) must block early_impulse entry, got {cands:?}"
        );
    }

    // 2) Fresh round: fading impulse (r60 = +16 bps, but r30 = -4 bps < min_r30=2.0) must be blocked.
    let slot2 = SLOT + 1;
    let exp2 = exp + 300_000;
    let markets2 = vec![make_market("BTC", exp2), make_market("SOL", exp2)];
    let s2_t0 = exp + 10_000; // tl = 290s
    a.on_round(slot2, 290, s2_t0);
    a.on_spot("BTC:RAW", dec!(100_000.00), s2_t0);
    a.on_spot("SOL:RAW", dec!(100.00), s2_t0);
    set_pair(&mut books, "btc", dec!(0.50), dec!(0.51), s2_t0);
    set_pair(&mut books, "sol", dec!(0.50), dec!(0.51), s2_t0);
    feed_books(&mut a, &books, s2_t0);
    let _ = a.find_candidates(&StrategyCtx::new(&markets2, slot2, 290, s2_t0, &|t| {
        books.get(t).cloned()
    }));

    // Spike +20 bps at tl=275s (outside max_tl=235s), then fade to +15 bps at tl=240s (r30 = -5 bps).
    let s2_t1 = exp + 25_000; // tl = 275s
    a.on_spot("BTC:RAW", dec!(100_200.00), s2_t1);
    set_pair(&mut books, "btc", dec!(0.73), dec!(0.74), s2_t1);
    feed_books(&mut a, &books, s2_t1);
    let _ = a.find_candidates(&StrategyCtx::new(&markets2, slot2, 275, s2_t1, &|t| {
        books.get(t).cloned()
    }));

    let s2_t2 = exp + 60_000; // tl = 240s (35s after peak)
    a.on_spot("BTC:RAW", dec!(100_150.00), s2_t2); // sop=+15 bps, r60=+15 bps, r30=-5 bps
    set_pair(&mut books, "btc", dec!(0.73), dec!(0.74), s2_t2);
    feed_books(&mut a, &books, s2_t2);
    let cands_fade = a.find_candidates(&StrategyCtx::new(&markets2, slot2, 240, s2_t2, &|t| {
        books.get(t).cloned()
    }));
    assert!(
        cands_fade.is_empty(),
        "fading impulse (r30 = -5 bps < min_r30) must be blocked, got {cands_fade:?}"
    );

    // 3) Price > px_max (0.87 > 0.84) must be blocked even when momentum resumes.
    let s2_t3 = exp + 95_000; // tl = 205s
    a.on_spot("BTC:RAW", dec!(100_220.00), s2_t3); // r30 = +7 bps
    set_pair(&mut books, "btc", dec!(0.86), dec!(0.87), s2_t3);
    feed_books(&mut a, &books, s2_t3);
    let cands_hi = a.find_candidates(&StrategyCtx::new(&markets2, slot2, 205, s2_t3, &|t| {
        books.get(t).cloned()
    }));
    assert!(
        cands_hi.is_empty(),
        "ask 0.87 > px_max=0.84 must be blocked, got {cands_hi:?}"
    );

    // 4) Valid calm persistent entry at 0.79 (inside [0.78, 0.80]) fires, and prompt -2.5 bps reversal triggers thesis_death_exit.
    let s2_t4 = exp + 97_000; // tl = 203s
    a.on_spot("BTC:RAW", dec!(100_220.00), s2_t4);
    set_pair(&mut books, "btc", dec!(0.78), dec!(0.79), s2_t4);
    feed_books(&mut a, &books, s2_t4);
    let cands_ok = a.find_candidates(&StrategyCtx::new(&markets2, slot2, 203, s2_t4, &|t| {
        books.get(t).cloned()
    }));
    assert_eq!(
        cands_ok.len(),
        1,
        "valid persistent calm BTC impulse must fire"
    );

    let held = vec![HeldPosition {
        strategy: "early_impulse_5m_taker".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.79".into(),
        round_slot: slot2,
    }];
    let s2_t5 = exp + 110_000; // tl = 190s
    a.on_spot("BTC:RAW", dec!(99_975.00), s2_t5); // -2.5 bps <= td_rev_bps (-2.0)
    let _ = a.find_candidates(
        &StrategyCtx::new(&markets2, slot2, 190, s2_t5, &|t| books.get(t).cloned())
            .with_positions(&held),
    );
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "expected prompt thesis_death_exit at -2.5 bps (<= -2.0), got {exits:?}"
    );
}

#[test]
fn thin_book_spread_5m_maker_blocks_whipsaw_falling_and_high_price_books() {
    let mut a = load_optional_adapter("thin_book_spread_5m_maker")
        .expect("thin_book_spread_5m_maker must load");
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("BNB", exp)];
    let ts0 = BASE_MS + 100_000; // tl = 200s
    a.on_round(SLOT, 200, ts0);

    let mut books = HashMap::new();
    let set_pair = |books: &mut HashMap<String, OrderbookSnapshot>,
                    asset_lc: &str,
                    bid: Decimal,
                    ask: Decimal,
                    ts: i64| {
        books.insert(
            format!("tok-{asset_lc}-up"),
            make_book(&format!("tok-{asset_lc}-up"), bid, ask, ts),
        );
        books.insert(
            format!("tok-{asset_lc}-down"),
            make_book(
                &format!("tok-{asset_lc}-down"),
                Decimal::ONE - ask,
                Decimal::ONE - bid,
                ts,
            ),
        );
    };
    a.on_spot("BTC:RAW", dec!(100_000.00), ts0);
    a.on_spot("BNB:RAW", dec!(600.00), ts0);
    set_pair(&mut books, "btc", dec!(0.50), dec!(0.51), ts0);
    set_pair(&mut books, "bnb", dec!(0.50), dec!(0.52), ts0);
    feed_books(&mut a, &books, ts0);
    let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 200, ts0, &|t| {
        books.get(t).cloned()
    }));

    // Seed 30s-ago spot baseline at tl=150s so r30 is well-defined and spot drift is calm (v3 <= 35 bps).
    let ts_pre = BASE_MS + 150_000; // tl = 150s
    a.on_spot("BTC:RAW", dec!(100_050.00), ts_pre);
    a.on_spot("BNB:RAW", dec!(600.60), ts_pre); // +10 bps
    set_pair(&mut books, "bnb", dec!(0.82), dec!(0.84), ts_pre);
    feed_books(&mut a, &books, ts_pre);
    let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 150, ts_pre, &|t| {
        books.get(t).cloned()
    }));

    // 1) Whipsaw BNB book (step jumps of 5c -> MAD > 0.015) must block passive Maker entry.
    for (i, (bid, ask)) in [
        (dec!(0.78), dec!(0.80)),
        (dec!(0.86), dec!(0.88)),
        (dec!(0.81), dec!(0.83)),
        (dec!(0.85), dec!(0.87)),
    ]
    .into_iter()
    .enumerate()
    {
        let ts = BASE_MS + 180_000 + (i as i64) * 2_000; // tl = 120..114s
        let tl = (exp - ts) / 1_000;
        a.on_spot("BTC:RAW", dec!(100_090.00), ts); // +9 bps >= 6
        a.on_spot("BNB:RAW", dec!(600.90), ts); // +15 bps >= max(10, 3*4=12)
        set_pair(&mut books, "bnb", bid, ask, ts);
        feed_books(&mut a, &books, ts);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, tl, ts, &|t| {
            books.get(t).cloned()
        }));
        assert!(
            cands.is_empty(),
            "whipsaw BNB book (step {i}, MAD >= 0.015) must block thin_book_spread_5m_maker, got {cands:?}"
        );
    }

    // 2) Fresh round: calm steady BNB book (MAD < 0.015), calm 180s spot baseline (vol30 = 3.75 bps -> req_sop = 11.25 bps),
    //    valid quote at 0.85 fires inside-spread Maker BUY, and -5 bps reversal triggers thesis_death_exit.
    let slot2 = SLOT + 1;
    let exp2 = exp + 300_000;
    let markets2 = vec![make_market("BTC", exp2), make_market("BNB", exp2)];
    a.on_round(slot2, 240, exp + 60_000);
    for offset_ms in [60_000i64, 90_000, 120_000] {
        let ts = exp + offset_ms;
        let tl = (exp2 - ts) / 1_000;
        a.on_spot("BTC:RAW", dec!(100_000.00), ts);
        a.on_spot("BNB:RAW", dec!(600.00), ts);
        set_pair(&mut books, "btc", dec!(0.50), dec!(0.51), ts);
        set_pair(&mut books, "bnb", dec!(0.83), dec!(0.85), ts);
        feed_books(&mut a, &books, ts);
        let _ = a.find_candidates(&StrategyCtx::new(&markets2, slot2, tl, ts, &|t| {
            books.get(t).cloned()
        }));
    }

    // Build 3 calm book samples (1c gentle rise, MAD < 0.015) before entering window.
    for (i, (bid, ask)) in [
        (dec!(0.83), dec!(0.85)),
        (dec!(0.84), dec!(0.86)),
        (dec!(0.84), dec!(0.86)),
    ]
    .into_iter()
    .enumerate()
    {
        let ts = exp + 150_000 + (i as i64) * 2_000; // tl = 150..146s (outside max_tl=140s)
        let tl = (exp2 - ts) / 1_000;
        a.on_spot("BTC:RAW", dec!(100_020.00), ts);
        a.on_spot("BNB:RAW", dec!(600.18), ts); // +3 bps
        set_pair(&mut books, "bnb", bid, ask, ts);
        feed_books(&mut a, &books, ts);
        let _ = a.find_candidates(&StrategyCtx::new(&markets2, slot2, tl, ts, &|t| {
            books.get(t).cloned()
        }));
    }

    // Valid calm quote inside [0.80, 0.89] (best_bid=0.84, best_ask=0.86 -> qpx=0.85) fires!
    let ts_ok = exp + 185_000; // tl = 115s
    a.on_spot("BTC:RAW", dec!(100_090.00), ts_ok); // +9 bps >= 6
    a.on_spot("BNB:RAW", dec!(600.90), ts_ok); // +15 bps >= req_sop=11.25 bps, r30=+12 bps >= 0, v3=15 <= 35
    set_pair(&mut books, "bnb", dec!(0.84), dec!(0.86), ts_ok);
    feed_books(&mut a, &books, ts_ok);
    let cands_ok = a.find_candidates(&StrategyCtx::new(&markets2, slot2, 115, ts_ok, &|t| {
        books.get(t).cloned()
    }));
    assert_eq!(
        cands_ok.len(),
        1,
        "calm thin-book BNB setup must fire inside-spread Maker quote, got {cands_ok:?}"
    );
    assert_eq!(cands_ok[0].token_id, "tok-bnb-up");
    assert_eq!(cands_ok[0].price, dec!(0.85));

    // Prompt -5 bps spot reversal (<= td_rev_bps=-4.0) triggers thesis_death_exit.
    let held = vec![HeldPosition {
        strategy: "thin_book_spread_5m_maker".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-bnb".into(),
        token_id: "tok-bnb-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.85".into(),
        round_slot: slot2,
    }];
    let ts_rev = exp + 210_000; // tl = 90s >= 25s
    a.on_spot("BNB:RAW", dec!(599.70), ts_rev); // -5 bps <= -4.0
    let _ = a.find_candidates(
        &StrategyCtx::new(&markets2, slot2, 90, ts_rev, &|t| books.get(t).cloned())
            .with_positions(&held),
    );
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-bnb-up"),
        "expected prompt thesis_death_exit at -5 bps (<= -4.0), got {exits:?}"
    );

    // 3) Fresh calm round at 0.92/0.94 (qpx = 0.93 > px_max = 0.92) must be blocked.
    let slot3 = SLOT + 2;
    let exp3 = exp2 + 300_000;
    let markets3 = vec![make_market("BTC", exp3), make_market("BNB", exp3)];
    a.on_round(slot3, 240, exp2 + 60_000);
    for offset_ms in [60_000i64, 90_000, 120_000] {
        let ts = exp2 + offset_ms;
        let tl = (exp3 - ts) / 1_000;
        a.on_spot("BTC:RAW", dec!(100_000.00), ts);
        a.on_spot("BNB:RAW", dec!(600.00), ts);
        set_pair(&mut books, "btc", dec!(0.50), dec!(0.51), ts);
        set_pair(&mut books, "bnb", dec!(0.92), dec!(0.94), ts);
        feed_books(&mut a, &books, ts);
        let _ = a.find_candidates(&StrategyCtx::new(&markets3, slot3, tl, ts, &|t| {
            books.get(t).cloned()
        }));
    }
    for i in 0..3 {
        let ts = exp2 + 150_000 + i * 2_000;
        let tl = (exp3 - ts) / 1_000;
        a.on_spot("BTC:RAW", dec!(100_020.00), ts);
        a.on_spot("BNB:RAW", dec!(600.18), ts);
        set_pair(&mut books, "bnb", dec!(0.92), dec!(0.94), ts);
        feed_books(&mut a, &books, ts);
        let _ = a.find_candidates(&StrategyCtx::new(&markets3, slot3, tl, ts, &|t| {
            books.get(t).cloned()
        }));
    }
    let ts_hi = exp2 + 185_000;
    a.on_spot("BTC:RAW", dec!(100_090.00), ts_hi);
    a.on_spot("BNB:RAW", dec!(600.90), ts_hi);
    set_pair(&mut books, "bnb", dec!(0.92), dec!(0.94), ts_hi);
    feed_books(&mut a, &books, ts_hi);
    let cands_hi = a.find_candidates(&StrategyCtx::new(&markets3, slot3, 115, ts_hi, &|t| {
        books.get(t).cloned()
    }));
    assert!(
        cands_hi.is_empty(),
        "qpx 0.93 > px_max=0.92 must be blocked even on calm book, got {cands_hi:?}"
    );
}
