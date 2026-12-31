//! Integration verification for the retained orthogonal Lua alpha strategies:
//! - `vol_squeeze_5m_maker`: volatility compression-to-expansion breakout
//! - `ask_exhaustion_5m_maker`: thin-ask absorption with bounded OBI
//! - High-vol & mined replacement makers (`elevated_vol_breakout_maker`, `elevated_range_expand_maker`, `mined_panic_flight_winner_g1_1`)

use std::collections::HashMap;
use std::path::PathBuf;

use blitzkrieg_core::model::{CryptoMarket, OrderbookSnapshot, default_account_id};
use blitzkrieg_core::strategies::{EngineStrategy, HeldPosition, StrategyCtx};
use blitzkrieg_core::strategy_engine::lua_loader::{LuaEngineAdapter, load_lua_package};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

const SLOT: i64 = 5_700_000;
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

fn make_book(
    token: &str,
    bid: Decimal,
    ask: Decimal,
    bid_sz: Decimal,
    ask_sz: Decimal,
    ts: i64,
) -> OrderbookSnapshot {
    OrderbookSnapshot::from_levels(
        token.to_string(),
        vec![(bid, bid_sz)],
        vec![(ask, ask_sz)],
        ts,
    )
}

fn all_four_markets(expires_at_ms: i64) -> Vec<CryptoMarket> {
    vec![
        make_market("BTC", expires_at_ms),
        make_market("ETH", expires_at_ms),
        make_market("SOL", expires_at_ms),
        make_market("XRP", expires_at_ms),
    ]
}

fn feed_books(a: &mut LuaEngineAdapter, books: &HashMap<String, OrderbookSnapshot>, ts: i64) {
    for (tok, snap) in books {
        a.on_book(tok, snap, ts);
    }
}

#[test]
fn vol_squeeze_fires_on_coil_breakout_stays_silent_in_chop_and_honors_thesis_death() {
    let Some(mut a) = load_optional_adapter("vol_squeeze_5m_maker") else {
        return;
    };
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("ETH", exp)];
    a.on_round(SLOT, 220, BASE_MS + 80_000);

    let mut books = HashMap::new();
    for m in &markets {
        books.insert(
            m.up_token_id.clone(),
            make_book(
                &m.up_token_id,
                dec!(0.57),
                dec!(0.58),
                dec!(300),
                dec!(300),
                BASE_MS + 80_000,
            ),
        );
        books.insert(
            m.down_token_id.clone(),
            make_book(
                &m.down_token_id,
                dec!(0.41),
                dec!(0.42),
                dec!(300),
                dec!(300),
                BASE_MS + 80_000,
            ),
        );
    }

    // 40s tight coil on BTC (range ~2 bps <= 7 bps), vs choppy 20 bps range on ETH (> 7 bps).
    for step in 0..16 {
        let ts = BASE_MS + 80_000 + step * 2_500;
        let btc_px = if step % 2 == 0 {
            dec!(60000)
        } else {
            dec!(60010)
        }; // 1.7 bps range
        let eth_px = if step % 2 == 0 {
            dec!(3000)
        } else {
            dec!(3006)
        }; // 20 bps chop
        a.on_spot("BTC:RAW", btc_px, ts);
        a.on_spot("ETH:RAW", eth_px, ts);
        feed_books(&mut a, &books, ts);
        let fresh = |t: &str| books.get(t).cloned();
        let cands = a.find_candidates(&StrategyCtx::new(
            &markets,
            SLOT,
            220 - step * 2,
            ts,
            &fresh,
        ));
        assert!(
            cands.is_empty(),
            "must remain silent during coil at step {step}"
        );
    }

    // Breakout: both BTC and ETH jump +8 bps past prior 40s high.
    // Only coiled BTC should fire; already-choppy ETH must stay silent!
    let ts_brk = BASE_MS + 125_000;
    a.on_spot("BTC:RAW", dec!(60060), ts_brk); // +8.3 bps above 60010 coil high
    a.on_spot("ETH:RAW", dec!(3009), ts_brk); // +10 bps above 3006, but coil_range was 20 bps
    feed_books(&mut a, &books, ts_brk);
    let fresh = |t: &str| books.get(t).cloned();
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 175, ts_brk, &fresh));
    assert_eq!(cands.len(), 1, "only coiled BTC should fire: {cands:?}");
    assert_eq!(cands[0].token_id, "tok-btc-up");

    // False breakout reversal -> thesis death.
    let held = vec![HeldPosition {
        strategy: "vol_squeeze_5m_maker".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.58".into(),
        round_slot: SLOT,
    }];
    let ts_fail = ts_brk + 4_000;
    a.on_spot("BTC:RAW", dec!(59960), ts_fail); // -16.6 bps crash
    let _ = a.find_candidates(
        &StrategyCtx::new(&markets, SLOT, 171, ts_fail, &fresh).with_positions(&held),
    );
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "false breakout must trigger thesis_death_exit: {exits:?}"
    );
}

#[test]
fn ask_exhaustion_fires_on_thin_ask_absorption_skips_extreme_obi_and_honors_thesis_death() {
    let Some(mut a) = load_optional_adapter("ask_exhaustion_5m_maker") else {
        return;
    };
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("SOL", exp)];
    a.on_round(SLOT, 180, BASE_MS + 120_000);

    let mut books = HashMap::new();
    // BTC UP: thin ask (60 <= 80), solid bid (260 >= 200), OBI = 200/320 = 0.625 in [0.35, 0.85) -> QUALIFIES
    books.insert(
        "tok-btc-up".to_string(),
        make_book(
            "tok-btc-up",
            dec!(0.53),
            dec!(0.54),
            dec!(260),
            dec!(60),
            BASE_MS + 120_000,
        ),
    );
    books.insert(
        "tok-btc-down".to_string(),
        make_book(
            "tok-btc-down",
            dec!(0.45),
            dec!(0.46),
            dec!(200),
            dec!(200),
            BASE_MS + 120_000,
        ),
    );
    // SOL UP: extreme OBI = (500-20)/520 = 0.923 >= 0.85 (belongs to obi_pressure, NOT ask_exhaustion) -> SKIP
    books.insert(
        "tok-sol-up".to_string(),
        make_book(
            "tok-sol-up",
            dec!(0.53),
            dec!(0.54),
            dec!(500),
            dec!(20),
            BASE_MS + 120_000,
        ),
    );
    books.insert(
        "tok-sol-down".to_string(),
        make_book(
            "tok-sol-down",
            dec!(0.45),
            dec!(0.46),
            dec!(200),
            dec!(200),
            BASE_MS + 120_000,
        ),
    );

    // Seed 10s favorable spot drift (+4 bps over 10s, +2 bps over 5s) for both BTC and SOL.
    let fresh_init = |t: &str| books.get(t).cloned();
    for (sec, btc_px, sol_px) in [
        (0, dec!(60000), dec!(150.00)),
        (5, dec!(60012), dec!(150.03)),
    ] {
        let ts = BASE_MS + 120_000 + sec * 1_000;
        a.on_spot("BTC:RAW", btc_px, ts);
        a.on_spot("SOL:RAW", sol_px, ts);
        feed_books(&mut a, &books, ts);
        let _ = a.find_candidates(&StrategyCtx::new(
            &markets,
            SLOT,
            180 - sec,
            ts,
            &fresh_init,
        ));
    }

    let ts_fire = BASE_MS + 129_000;
    a.on_spot("BTC:RAW", dec!(60024), ts_fire); // r10 = +4 bps, r5 = +2 bps
    a.on_spot("SOL:RAW", dec!(150.06), ts_fire); // r10 = +4 bps, r5 = +2 bps
    feed_books(&mut a, &books, ts_fire);
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 171, ts_fire, &fresh_init));
    assert_eq!(
        cands.len(),
        1,
        "only BTC (OBI 0.625) should fire; SOL (OBI 0.923 >= 0.85) must stay silent: {cands:?}"
    );
    assert_eq!(cands[0].token_id, "tok-btc-up");

    // Thesis death: ask refills (OBI <= -0.45) AND 5s spot reverses (<= -5 bps).
    let held = vec![HeldPosition {
        strategy: "ask_exhaustion_5m_maker".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.54".into(),
        round_slot: SLOT,
    }];
    let ts_rev = ts_fire + 4_000;
    let mut rev_books = books.clone();
    rev_books.insert(
        "tok-btc-up".to_string(),
        make_book(
            "tok-btc-up",
            dec!(0.50),
            dec!(0.51),
            dec!(80),
            dec!(350),
            ts_rev,
        ), // OBI = -270/430 = -0.628 <= -0.45
    );
    a.on_spot("BTC:RAW", dec!(59980), ts_rev); // r5 = -7.3 bps <= -5 bps
    feed_books(&mut a, &rev_books, ts_rev);
    let fresh_rev = |t: &str| rev_books.get(t).cloned();
    let _ = a.find_candidates(
        &StrategyCtx::new(&markets, SLOT, 167, ts_rev, &fresh_rev).with_positions(&held),
    );
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "adverse OBI flip + 5s spot reversal must trigger thesis_death_exit: {exits:?}"
    );
}

#[test]
fn high_vol_and_mined_replacement_makers_load_and_fire_on_impulse_and_panic_drop() {
    let exp = BASE_MS + 300_000;
    let markets = all_four_markets(exp);
    let make_books_for =
        |ts: i64, up_bid: Decimal, up_ask: Decimal, dn_bid: Decimal, dn_ask: Decimal| {
            let mut books = HashMap::new();
            for m in &markets {
                books.insert(
                    m.up_token_id.clone(),
                    make_book(&m.up_token_id, up_bid, up_ask, dec!(300), dec!(300), ts),
                );
                books.insert(
                    m.down_token_id.clone(),
                    make_book(&m.down_token_id, dn_bid, dn_ask, dec!(300), dec!(300), ts),
                );
            }
            books
        };
    for (name, tl_start, up_bid, up_ask, dn_bid, dn_ask) in [
        // `elevated_vol_breakout_maker` targets [0.82, 0.90] (tl 35-130s, spread <= 0.025).
        (
            "elevated_vol_breakout_maker",
            120_i64,
            dec!(0.85),
            dec!(0.86),
            dec!(0.13),
            dec!(0.14),
        ),
        // `mined_panic_flight_winner_g1_1` is a 30d OOS favorite-anchor strategy (px in [0.78, 0.85], up to 0.90 late).
        (
            "mined_panic_flight_winner_g1_1",
            200_i64,
            dec!(0.82),
            dec!(0.83),
            dec!(0.16),
            dec!(0.17),
        ),
    ] {
        let Some(mut a) = load_optional_adapter(name) else {
            continue;
        };
        let elapsed_start_ms = (300 - tl_start) * 1_000;
        a.on_round(SLOT, tl_start, BASE_MS + elapsed_start_ms);
        // Seed round open & flat baseline across 4 assets.
        for sec in [0, 5, 10] {
            let ts = BASE_MS + elapsed_start_ms + sec * 1_000;
            let books = make_books_for(ts, up_bid, up_ask, dn_bid, dn_ask);
            let fresh = |t: &str| books.get(t).cloned();
            a.on_spot("BTC", dec!(60000), ts);
            a.on_spot("ETH", dec!(3000), ts);
            a.on_spot("SOL", dec!(150), ts);
            a.on_spot("XRP", dec!(2.00), ts);
            feed_books(&mut a, &books, ts);
            let cands = a.find_candidates(&StrategyCtx::new(
                &markets,
                SLOT,
                tl_start - sec,
                ts,
                &fresh,
            ));
            assert!(cands.is_empty(), "{name} must stay silent on flat baseline");
        }

        // Synchronized +30 bps impulse across all 4 assets (satisfies vol60 >= 27,
        // sr15 >= 10, sr5 >= 3, s_open >= 20). Collect across both impulse ticks
        // in case a strategy fires on the first step and consumes its 1/round quota.
        let ts_mid = BASE_MS + elapsed_start_ms + 12_000;
        let books_mid = make_books_for(ts_mid, up_bid, up_ask, dn_bid, dn_ask);
        let fresh_mid = |t: &str| books_mid.get(t).cloned();
        a.on_spot("BTC", dec!(60090), ts_mid);
        a.on_spot("ETH", dec!(3004.5), ts_mid);
        a.on_spot("SOL", dec!(150.225), ts_mid);
        a.on_spot("XRP", dec!(2.0030), ts_mid);
        feed_books(&mut a, &books_mid, ts_mid);
        let mut cands = a.find_candidates(&StrategyCtx::new(
            &markets,
            SLOT,
            tl_start - 12,
            ts_mid,
            &fresh_mid,
        ));

        let ts_fire = BASE_MS + elapsed_start_ms + 15_000;
        let books_fire = make_books_for(ts_fire, up_bid, up_ask, dn_bid, dn_ask);
        let fresh_fire = |t: &str| books_fire.get(t).cloned();
        a.on_spot("BTC", dec!(60180), ts_fire); // +30 bps
        a.on_spot("ETH", dec!(3009.0), ts_fire); // +30 bps
        a.on_spot("SOL", dec!(150.45), ts_fire); // +30 bps
        a.on_spot("XRP", dec!(2.0060), ts_fire); // +30 bps
        feed_books(&mut a, &books_fire, ts_fire);
        cands.extend(a.find_candidates(&StrategyCtx::new(
            &markets,
            SLOT,
            tl_start - 15,
            ts_fire,
            &fresh_fire,
        )));
        assert!(
            !cands.is_empty(),
            "{name} should fire on synchronized +30 bps high-vol impulse"
        );
        assert!(
            cands.iter().all(|c| c.token_id.ends_with("-up")),
            "{name} must only fire on UP leg during +30 bps rally: {cands:?}"
        );
    }

    // Verify `elevated_range_expand_maker` loads cleanly when present.
    let _ = load_optional_adapter("elevated_range_expand_maker");
}

#[test]
fn mid_band_impulse_fires_in_balanced_ask_band_caps_limit_and_honors_thesis_death() {
    let mut a = load_optional_adapter("mid_band_impulse_5m_taker")
        .expect("mid_band_impulse_5m_taker must be present and loadable");
    let exp = BASE_MS + 300_000;
    let markets = all_four_markets(exp);
    let t0 = BASE_MS + 100_000; // tl = 200s
    a.on_round(SLOT, 200, t0);

    let make_mid_books = |ts: i64, up_bid: Decimal, up_ask: Decimal| {
        let mut books = HashMap::new();
        for m in &markets {
            books.insert(
                m.up_token_id.clone(),
                make_book(&m.up_token_id, up_bid, up_ask, dec!(100), dec!(100), ts),
            );
            books.insert(
                m.down_token_id.clone(),
                make_book(
                    &m.down_token_id,
                    Decimal::ONE - up_ask,
                    Decimal::ONE - up_bid,
                    dec!(100),
                    dec!(100),
                    ts,
                ),
            );
        }
        books
    };

    // Flat baseline -> must stay silent.
    for sec in [0_i64, 3, 6] {
        let ts = t0 + sec * 1_000;
        let books = make_mid_books(ts, dec!(0.64), dec!(0.66));
        let fresh = |t: &str| books.get(t).cloned();
        a.on_spot("BTC:RAW", dec!(60000), ts);
        a.on_spot("SOL:RAW", dec!(150), ts);
        feed_books(&mut a, &books, ts);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 200 - sec, ts, &fresh));
        assert!(cands.is_empty(), "must stay silent on flat baseline");
    }

    // Fast +12 bps 5s impulse on BTC & +18 bps on SOL at ask=0.75 -> limit must cap at px_max=0.76!
    let ts_imp = t0 + 12_000;
    let books_imp = make_mid_books(ts_imp, dec!(0.73), dec!(0.75));
    let fresh_imp = |t: &str| books_imp.get(t).cloned();
    a.on_spot("BTC:RAW", dec!(60072), ts_imp);
    a.on_spot("SOL:RAW", dec!(150.27), ts_imp);
    feed_books(&mut a, &books_imp, ts_imp);
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 188, ts_imp, &fresh_imp));
    assert!(
        !cands.is_empty(),
        "mid_band_impulse_5m_taker must fire on fast +12 bps mid-band impulse"
    );
    assert!(
        cands.iter().all(|c| c.token_id.ends_with("-up")),
        "impulse must only fire UP legs: {cands:?}"
    );
    assert!(
        cands.iter().all(|c| c.price <= dec!(0.76)),
        "marketable limit must never exceed px_max=0.76: {cands:?}"
    );

    // Spot reversal <= -20 bps from open -> thesis_death fires.
    let ts_rev = t0 + 25_000;
    a.on_spot("BTC:RAW", dec!(59880), ts_rev);
    let books_rev = make_mid_books(ts_rev, dec!(0.40), dec!(0.42));
    let fresh_rev = |t: &str| books_rev.get(t).cloned();
    let held = vec![HeldPosition {
        strategy: "mid_band_impulse_5m_taker".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "20".into(),
        entry_price: "0.75".into(),
        round_slot: SLOT,
    }];
    let _ = a.find_candidates(
        &StrategyCtx::new(&markets, SLOT, 175, ts_rev, &fresh_rev).with_positions(&held),
    );
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "expected thesis_death_exit on -20 bps reversal: {exits:?}"
    );
}

#[test]
fn mined_panic_flight_exact_decimal_boundaries_and_manifest_consistency() {
    let manifest_raw = std::fs::read_to_string(
        strategy_dir("mined_panic_flight_winner_g1_1").join("manifest.json"),
    )
    .expect("read mined_panic_flight_winner_g1_1 manifest.json");
    let manifest: serde_json::Value =
        serde_json::from_str(&manifest_raw).expect("parse manifest.json");
    let desc = manifest["description"]
        .as_str()
        .expect("manifest description");
    let default_spread = manifest["tunables"]["max_spread"]["default"]
        .as_str()
        .expect("max_spread default");
    assert_eq!(default_spread, "0.045");
    assert!(
        desc.contains("spread <= 0.045"),
        "manifest description must agree with max_spread default 0.045: {desc}"
    );

    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("ETH", exp)];
    let mk_books =
        |ts: i64, btc_bid: Decimal, btc_ask: Decimal, eth_bid: Decimal, eth_ask: Decimal| {
            let mut books = HashMap::new();
            books.insert(
                "tok-btc-up".into(),
                make_book("tok-btc-up", btc_bid, btc_ask, dec!(500), dec!(500), ts),
            );
            books.insert(
                "tok-btc-down".into(),
                make_book(
                    "tok-btc-down",
                    Decimal::ONE - btc_ask,
                    Decimal::ONE - btc_bid,
                    dec!(500),
                    dec!(500),
                    ts,
                ),
            );
            books.insert(
                "tok-eth-up".into(),
                make_book("tok-eth-up", eth_bid, eth_ask, dec!(500), dec!(500), ts),
            );
            books.insert(
                "tok-eth-down".into(),
                make_book(
                    "tok-eth-down",
                    Decimal::ONE - eth_ask,
                    Decimal::ONE - eth_bid,
                    dec!(500),
                    dec!(500),
                    ts,
                ),
            );
            books
        };

    let load = || {
        load_optional_adapter("mined_panic_flight_winner_g1_1")
            .expect("mined_panic_flight_winner_g1_1 package must load")
    };

    // Case 1: exact 0.045 spread (0.820 / 0.865, float subtraction gives 0.04500000000000004)
    // in the late window (tl=40s, eff_max_px=0.90) AND exact +22 bps BTC (90000 -> 90198)
    // AND exact +33 bps ETH (3000 -> 3009.9) must BOTH pass inclusively.
    let mut a = load();
    let t0 = BASE_MS + 255_000; // tl = 45s
    a.on_round(SLOT, 45, t0);
    let b0 = mk_books(t0, dec!(0.820), dec!(0.865), dec!(0.820), dec!(0.865));
    let f0 = |t: &str| b0.get(t).cloned();
    a.on_spot("BTC:RAW", dec!(90000), t0);
    a.on_spot("ETH:RAW", dec!(3000), t0);
    feed_books(&mut a, &b0, t0);
    assert!(
        a.find_candidates(&StrategyCtx::new(&markets, SLOT, 45, t0, &f0))
            .is_empty(),
        "flat open spot must not fire"
    );

    let t1 = t0 + 5_000; // tl = 40s (late window: eff_max_px = 0.90)
    let b1 = mk_books(t1, dec!(0.820), dec!(0.865), dec!(0.820), dec!(0.865));
    let f1 = |t: &str| b1.get(t).cloned();
    a.on_spot("BTC:RAW", dec!(90198), t1); // exact +22.0 bps
    a.on_spot("ETH:RAW", dec!(3009.9), t1); // exact +33.0 bps (= 22 * 1.50)
    feed_books(&mut a, &b1, t1);
    let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 40, t1, &f1));
    assert!(
        cands
            .iter()
            .any(|c| c.token_id == "tok-btc-up" && c.price == dec!(0.82)),
        "exact 0.045 spread and exact +22 bps must trigger BTC UP maker entry: {cands:?}"
    );
    assert!(
        cands
            .iter()
            .any(|c| c.token_id == "tok-eth-up" && c.price == dec!(0.82)),
        "exact 0.045 spread and exact +33 bps alt threshold must trigger ETH UP entry: {cands:?}"
    );

    // Case 2: exact +6 bps BTC alignment (90000 -> 90054) must allow ETH (+33 bps),
    // while +5.99 bps BTC alignment (90053.99) must reject ETH.
    let mut align_ok = load();
    align_ok.on_round(SLOT + 1, 45, t0);
    align_ok.on_spot("BTC:RAW", dec!(90000), t0);
    align_ok.on_spot("ETH:RAW", dec!(3000), t0);
    let _ = align_ok.find_candidates(&StrategyCtx::new(&markets, SLOT + 1, 45, t0, &f0));
    align_ok.on_spot("BTC:RAW", dec!(90054), t1); // exact +6.0 bps
    align_ok.on_spot("ETH:RAW", dec!(3009.9), t1); // exact +33.0 bps
    let cands_align = align_ok.find_candidates(&StrategyCtx::new(&markets, SLOT + 1, 40, t1, &f1));
    assert!(
        cands_align.iter().any(|c| c.token_id == "tok-eth-up"),
        "exact +6 bps BTC alignment must allow ETH entry: {cands_align:?}"
    );

    let mut align_rej = load();
    align_rej.on_round(SLOT + 2, 45, t0);
    align_rej.on_spot("BTC:RAW", dec!(90000), t0);
    align_rej.on_spot("ETH:RAW", dec!(3000), t0);
    let _ = align_rej.find_candidates(&StrategyCtx::new(&markets, SLOT + 2, 45, t0, &f0));
    align_rej.on_spot("BTC:RAW", dec!(90053.99), t1); // < +6.0 bps
    align_rej.on_spot("ETH:RAW", dec!(3009.9), t1);
    let cands_align_rej =
        align_rej.find_candidates(&StrategyCtx::new(&markets, SLOT + 2, 40, t1, &f1));
    assert!(
        cands_align_rej.is_empty(),
        "below +6 bps BTC alignment must reject ETH: {cands_align_rej:?}"
    );

    // Case 3: strictly outside boundaries (spread = 0.046 OR s_open = 21.999... bps) must reject.
    let mut spread_rej = load();
    spread_rej.on_round(SLOT + 3, 45, t0);
    spread_rej.on_spot("BTC:RAW", dec!(90000), t0);
    let b_wide = mk_books(t1, dec!(0.820), dec!(0.866), dec!(0.820), dec!(0.866));
    let f_wide = |t: &str| b_wide.get(t).cloned();
    let _ = spread_rej.find_candidates(&StrategyCtx::new(&markets, SLOT + 3, 45, t0, &f_wide));
    spread_rej.on_spot("BTC:RAW", dec!(90198), t1);
    assert!(
        spread_rej
            .find_candidates(&StrategyCtx::new(&markets, SLOT + 3, 40, t1, &f_wide))
            .is_empty(),
        "spread 0.046 > 0.045 must reject"
    );

    let mut sop_rej = load();
    sop_rej.on_round(SLOT + 4, 45, t0);
    sop_rej.on_spot("BTC:RAW", dec!(90000), t0);
    let _ = sop_rej.find_candidates(&StrategyCtx::new(&markets, SLOT + 4, 45, t0, &f0));
    sop_rej.on_spot("BTC:RAW", dec!(90197.99), t1);
    assert!(
        sop_rej
            .find_candidates(&StrategyCtx::new(&markets, SLOT + 4, 40, t1, &f1))
            .is_empty(),
        "s_open below +22 bps (90197.99 vs 90000) must reject"
    );

    // Case 4: exact -10 bps thesis-death boundary (90000 -> 89910) fires inclusively,
    // while 89910.01 (-9.9989 bps) does not.
    let held = vec![HeldPosition {
        strategy: "mined_panic_flight_winner_g1_1".into(),
        account_id: default_account_id().to_string(),
        condition_id: "cond-btc".into(),
        token_id: "tok-btc-up".into(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.82".into(),
        round_slot: SLOT,
    }];
    let t2 = t1 + 5_000; // tl = 35s
    let b2 = mk_books(t2, dec!(0.60), dec!(0.62), dec!(0.60), dec!(0.62));
    let f2 = |t: &str| b2.get(t).cloned();
    a.on_spot("BTC:RAW", dec!(89910.01), t2);
    let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 35, t2, &f2).with_positions(&held));
    assert!(
        a.take_exit_intents().is_empty(),
        "-9.9989 bps must not trigger -10 bps thesis death"
    );
    let t3 = t2 + 1_000; // tl = 34s
    let b3 = mk_books(t3, dec!(0.60), dec!(0.62), dec!(0.60), dec!(0.62));
    let f3 = |t: &str| b3.get(t).cloned();
    a.on_spot("BTC:RAW", dec!(89910), t3); // exact -10.0 bps
    let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 34, t3, &f3).with_positions(&held));
    let exits = a.take_exit_intents();
    assert!(
        exits
            .iter()
            .any(|e| e.reason == "thesis_death_exit" && e.token_id == "tok-btc-up"),
        "exact -10 bps reversal must trigger thesis_death_exit: {exits:?}"
    );
}
