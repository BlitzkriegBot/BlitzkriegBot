//! End-to-end verification for:
//! 1. All 4 new Smart Routing v3 regime-specialist Lua strategy packages
//!    (`elevated_mid_surge_5m_maker`, `chop_reclaim_5m_maker`,
//!    `calm_drift_anchor_5m_maker`, `trend_pullback_5m_maker`);
//! 2. Multi-strategy regime coverage across every tradeable Smart Routing v3 state;
//! 3. Position-size-scaled multi-tier smart TP/SL ladders + collective drawdown acceleration;
//! 4. Depth-aware batched scale-in entry planning (small atomic vs heavy multi-batch)
//!    and adverse-move auto-abort + thin-bid exit batching.

use std::collections::HashMap;
use std::path::PathBuf;

use blitzkrieg_core::exit_policy::{
    BookView, ExitConfig, PositionScaleTier, plan_entry_batches, plan_exit_sell_batch,
};
use blitzkrieg_core::model::{
    CryptoMarket, ExitReason, OrderRole, OrderbookSnapshot, SignalDirection, default_account_id,
};
use blitzkrieg_core::position::{OpenParams, PositionConfig, PositionManager};
use blitzkrieg_core::spot_panic::{
    AssetSpotRegime, AssetVolTier, STRATEGY_ROUTE_PROFILES, SpotPanicGuard, SpotPanicLevel,
    is_permanently_excluded_strategy, strategy_allowed_for_asset_state,
    strategy_allowed_in_token_regime, strategy_route_profile,
};
use blitzkrieg_core::strategies::{EngineStrategy, HeldPosition, StrategyCtx};
use blitzkrieg_core::strategy_engine::lua_loader::{LuaEngineAdapter, load_lua_package};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use strategy_logic::market_regime::Regime;

const SLOT: i64 = 5_700_200;
const BASE_MS: i64 = SLOT * 300_000;

fn load_adapter(name: &str) -> (LuaEngineAdapter, bool, bool) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../user_layer/strategies_lua")
        .join(name);
    let loaded = load_lua_package(&dir)
        .unwrap_or_else(|e| panic!("failed to load Lua strategy `{name}`: {e}"));
    let entry_maker = loaded.entry_maker;
    let holds = loaded.holds_to_settlement;
    (
        LuaEngineAdapter::new(loaded.strategy, loaded.tunables),
        entry_maker,
        holds,
    )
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
fn smart_routing_v3_covers_every_tradeable_state_with_multiple_strategies() {
    let tradeable_cells = [
        (
            "CalmRange x DeadCalm",
            SpotPanicLevel::Normal,
            AssetSpotRegime::CalmRange,
            AssetVolTier::DeadCalm,
        ),
        (
            "CalmRange x Active",
            SpotPanicLevel::Normal,
            AssetSpotRegime::CalmRange,
            AssetVolTier::Active,
        ),
        (
            "TrendClean x DeadCalm",
            SpotPanicLevel::Normal,
            AssetSpotRegime::TrendClean,
            AssetVolTier::DeadCalm,
        ),
        (
            "TrendClean x Active",
            SpotPanicLevel::Normal,
            AssetSpotRegime::TrendClean,
            AssetVolTier::Active,
        ),
        (
            "VolExpansion x HighVol",
            SpotPanicLevel::Normal,
            AssetSpotRegime::VolExpansion,
            AssetVolTier::HighVol,
        ),
        (
            "Macro Elevated x VolExpansion",
            SpotPanicLevel::Elevated,
            AssetSpotRegime::VolExpansion,
            AssetVolTier::HighVol,
        ),
        (
            "ChopWhipsaw x Active",
            SpotPanicLevel::Normal,
            AssetSpotRegime::ChopWhipsaw,
            AssetVolTier::Active,
        ),
        (
            "ChopWhipsaw x DeadCalm",
            SpotPanicLevel::Normal,
            AssetSpotRegime::ChopWhipsaw,
            AssetVolTier::DeadCalm,
        ),
    ];

    for (label, macro_lv, sr, vt) in tradeable_cells {
        let active: Vec<&str> = STRATEGY_ROUTE_PROFILES
            .iter()
            .filter(|p| strategy_allowed_for_asset_state(p.strategy, macro_lv, sr, vt))
            .map(|p| p.strategy)
            .collect();
        assert!(
            active.len() >= 2,
            "Smart Routing v3 cell `{label}` must have >= 2 orthogonal strategies, found: {active:?}"
        );
    }

    // Fail-closed states must admit zero strategies.
    for (macro_lv, sr, vt) in [
        (
            SpotPanicLevel::Panic,
            AssetSpotRegime::TrendClean,
            AssetVolTier::Active,
        ),
        (
            SpotPanicLevel::Unsure,
            AssetSpotRegime::CalmRange,
            AssetVolTier::Active,
        ),
        (
            SpotPanicLevel::Normal,
            AssetSpotRegime::LiquidityStress,
            AssetVolTier::Active,
        ),
        (
            SpotPanicLevel::Normal,
            AssetSpotRegime::VolExpansion,
            AssetVolTier::Shock,
        ),
    ] {
        let active: Vec<&str> = STRATEGY_ROUTE_PROFILES
            .iter()
            .filter(|p| strategy_allowed_for_asset_state(p.strategy, macro_lv, sr, vt))
            .map(|p| p.strategy)
            .collect();
        assert!(
            active.is_empty(),
            "fail-closed state ({macro_lv:?}, {sr:?}, {vt:?}) must allow 0 strategies, got {active:?}"
        );
    }
}

#[test]
fn new_four_regime_specialist_lua_strategies_fire_and_honor_thesis_death() {
    let exp = BASE_MS + 300_000;
    let markets = vec![make_market("BTC", exp), make_market("ETH", exp)];

    // 1. elevated_mid_surge_5m_maker: fires on high-vol mid-high band surge & honors -8 bps thesis death.
    {
        let (mut a, entry_maker, holds) = load_adapter("elevated_mid_surge_5m_maker");
        assert!(entry_maker);
        assert!(holds);
        let ts0 = BASE_MS + 60_000; // tl=240
        a.on_round(SLOT, 240, ts0);
        let mut books = HashMap::new();
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.79), dec!(0.81), ts0),
        );
        books.insert(
            "tok-btc-down".into(),
            make_book("tok-btc-down", dec!(0.19), dec!(0.21), ts0),
        );
        a.on_spot("BTC:RAW", dec!(100_000), ts0);
        feed_books(&mut a, &books, ts0);
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 240, ts0, &|t| {
            books.get(t).cloned()
        }));

        // Create 25 bps range + +23 bps open surge + +10 bps 15s return at tl=150s.
        let ts1 = BASE_MS + 120_000;
        a.on_spot("BTC:RAW", dec!(99_950), ts1);
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 180, ts1, &|t| {
            books.get(t).cloned()
        }));
        let ts2 = BASE_MS + 150_000; // tl=150s in [45, 245]
        a.on_spot("BTC:RAW", dec!(100_230), ts2); // sop=+23 bps >= 16, v3=28 bps >= 11, snr=0.82 >= 0.20, r15>=+10 bps
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.79), dec!(0.81), ts2),
        );
        feed_books(&mut a, &books, ts2);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 150, ts2, &|t| {
            books.get(t).cloned()
        }));
        assert_eq!(cands.len(), 1, "elevated_mid_surge must fire: {cands:?}");
        assert_eq!(cands[0].price, dec!(0.80));

        let held = vec![HeldPosition {
            strategy: "elevated_mid_surge_5m_maker".into(),
            account_id: default_account_id().to_string(),
            condition_id: "cond-btc".into(),
            token_id: "tok-btc-up".into(),
            direction: "up".into(),
            shares: "20".into(),
            entry_price: "0.80".into(),
            round_slot: SLOT,
        }];
        let ts3 = ts2 + 10_000;
        a.on_spot("BTC:RAW", dec!(99_900), ts3); // -10 bps <= -8 bps
        let _ = a.find_candidates(
            &StrategyCtx::new(&markets, SLOT, 140, ts3, &|t| books.get(t).cloned())
                .with_positions(&held),
        );
        let exits = a.take_exit_intents();
        assert!(exits.iter().any(|e| e.reason == "thesis_death_exit"));
    }

    // 2. chop_reclaim_5m_maker: fires on discounted book after spot reclaims positive territory.
    {
        let (mut a, entry_maker, holds) = load_adapter("chop_reclaim_5m_maker");
        assert!(entry_maker);
        assert!(holds);
        let ts0 = BASE_MS + 165_000; // tl=135s
        a.on_round(SLOT, 135, ts0);
        let mut books = HashMap::new();
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.76), dec!(0.78), ts0),
        );
        books.insert(
            "tok-btc-down".into(),
            make_book("tok-btc-down", dec!(0.22), dec!(0.24), ts0),
        );
        a.on_spot("BTC:RAW", dec!(100_000), ts0);
        feed_books(&mut a, &books, ts0);
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 135, ts0, &|t| {
            books.get(t).cloned()
        }));

        // Dip to -4 bps, then reclaim to +28 bps (+32 bps 15s, +8 bps 5s) at tl=90s while UP lags at 0.77 (bs_edge >= 0.08)!
        let ts1 = BASE_MS + 195_000;
        a.on_spot("BTC:RAW", dec!(99_960), ts1);
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 105, ts1, &|t| {
            books.get(t).cloned()
        }));
        let ts2 = BASE_MS + 205_000;
        a.on_spot("BTC:RAW", dec!(100_200), ts2);
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 95, ts2, &|t| {
            books.get(t).cloned()
        }));
        let ts3 = BASE_MS + 210_000; // tl=90s
        a.on_spot("BTC:RAW", dec!(100_280), ts3); // sop=+28 bps, r15=+32 bps, r5=+8 bps
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.76), dec!(0.78), ts3),
        );
        feed_books(&mut a, &books, ts3);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 90, ts3, &|t| {
            books.get(t).cloned()
        }));
        assert_eq!(cands.len(), 1, "chop_reclaim_5m_maker must fire: {cands:?}");
        assert_eq!(cands[0].price, dec!(0.77));
    }

    // 3. calm_drift_anchor_5m_maker: fires in DeadCalm/CalmRange on steady drift.
    {
        let (mut a, entry_maker, holds) = load_adapter("calm_drift_anchor_5m_maker");
        assert!(entry_maker);
        assert!(holds);
        let ts0 = BASE_MS + 150_000;
        a.on_round(SLOT, 150, ts0);
        let mut books = HashMap::new();
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.82), dec!(0.84), ts0),
        );
        books.insert(
            "tok-btc-down".into(),
            make_book("tok-btc-down", dec!(0.16), dec!(0.18), ts0),
        );
        a.on_spot("BTC:RAW", dec!(100_000), ts0);
        feed_books(&mut a, &books, ts0);
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 150, ts0, &|t| {
            books.get(t).cloned()
        }));

        let ts1 = BASE_MS + 190_000;
        a.on_spot("BTC:RAW", dec!(100_090), ts1);
        feed_books(&mut a, &books, ts1); // keep calm sample so mid MAD = 0.005 < 0.010
        let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 110, ts1, &|t| {
            books.get(t).cloned()
        }));
        let ts2 = BASE_MS + 210_000; // tl=90s, sop=+12 bps, v3=12 bps, r30=+12 bps, r15=+3 bps
        a.on_spot("BTC:RAW", dec!(100_120), ts2);
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.83), dec!(0.85), ts2),
        );
        feed_books(&mut a, &books, ts2);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 90, ts2, &|t| {
            books.get(t).cloned()
        }));
        assert_eq!(cands.len(), 1, "calm_drift_anchor must fire: {cands:?}");
        assert_eq!(cands[0].price, dec!(0.84));
    }

    // 4. trend_pullback_5m_maker: fires on >=2c book pullback during clean spot trend.
    {
        let (mut a, entry_maker, holds) = load_adapter("trend_pullback_5m_maker");
        assert!(entry_maker);
        assert!(holds);
        let ts0 = BASE_MS + 100_000;
        a.on_round(SLOT, 200, ts0);
        // Build calm 1c-step trend (max drop < 0.02 before ts2) then finish 3c pullback at ts2
        // so 25s mid MAD = 0.0075 < 0.010 and drop25 = 0.03 >= 0.02 without firing early.
        let mut books = HashMap::new();
        let warm = [
            (
                BASE_MS + 100_000,
                200,
                dec!(100_000),
                dec!(0.79),
                dec!(0.81),
            ),
            (
                BASE_MS + 118_000,
                182,
                dec!(100_040),
                dec!(0.80),
                dec!(0.82),
            ),
            (
                BASE_MS + 124_000,
                176,
                dec!(100_080),
                dec!(0.80),
                dec!(0.82),
            ),
            (
                BASE_MS + 130_000,
                170,
                dec!(100_110),
                dec!(0.80),
                dec!(0.82),
            ),
            (
                BASE_MS + 135_000,
                165,
                dec!(100_140),
                dec!(0.79),
                dec!(0.81),
            ),
            (
                BASE_MS + 138_000,
                162,
                dec!(100_145),
                dec!(0.79),
                dec!(0.81),
            ),
        ];
        for (ts, tl, spot, bid, ask) in warm {
            a.on_spot("BTC:RAW", spot, ts);
            books.insert("tok-btc-up".into(), make_book("tok-btc-up", bid, ask, ts));
            books.insert(
                "tok-btc-down".into(),
                make_book("tok-btc-down", Decimal::ONE - ask, Decimal::ONE - bid, ts),
            );
            feed_books(&mut a, &books, ts);
            let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, tl, ts, &|t| {
                books.get(t).cloned()
            }));
        }

        // Book finishes 3c pullback from 0.81 mid to 0.78 mid while spot remains +15 bps & r30=+15 bps.
        let ts2 = BASE_MS + 142_000; // tl=158s
        a.on_spot("BTC:RAW", dec!(100_150), ts2);
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.77), dec!(0.79), ts2),
        );
        feed_books(&mut a, &books, ts2);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 158, ts2, &|t| {
            books.get(t).cloned()
        }));
        assert_eq!(cands.len(), 1, "trend_pullback must fire on dip: {cands:?}");
        assert_eq!(cands[0].price, dec!(0.78));
    }
}

#[test]
fn all_non_excluded_repo_lua_strategies_are_wired_into_smart_routing_v3() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../user_layer/strategies_lua");
    let mut active_manifest_names = Vec::new();
    for entry in std::fs::read_dir(&root).expect("read user_layer/strategies_lua") {
        let entry = entry.expect("dir entry");
        let manifest_path = entry.path().join("manifest.json");
        if !manifest_path.is_file() {
            continue;
        }
        let raw = std::fs::read_to_string(&manifest_path).expect("read manifest.json");
        let doc: serde_json::Value = serde_json::from_str(&raw).expect("parse manifest.json");
        let name = doc["name"].as_str().expect("manifest.name").to_string();
        if is_permanently_excluded_strategy(&name) {
            continue;
        }
        active_manifest_names.push((name.clone(), doc));
    }

    assert!(
        active_manifest_names.len() >= 14,
        "expected >= 14 active repo strategies, found {}",
        active_manifest_names.len()
    );

    for (name, doc) in &active_manifest_names {
        assert!(
            SpotPanicGuard::is_canonical_managed_strategy(name),
            "active repo Lua strategy `{name}` is missing from CANONICAL_MANAGED_STRATEGIES"
        );
        let profile = strategy_route_profile(name).unwrap_or_else(|| {
            panic!("active repo Lua strategy `{name}` is missing from STRATEGY_ROUTE_PROFILES")
        });

        let tunables = &doc["tunables"];
        let px_max_str = tunables["px_max"]["default"]
            .as_str()
            .or_else(|| tunables["max_px"]["default"].as_str())
            .or_else(|| tunables["max_price"]["default"].as_str());
        if let Some(s) = px_max_str
            && let Ok(manifest_px_max) = s.parse::<Decimal>()
        {
            // Smart Routing v3 enforces an intentional 0.90 asymmetric-tail ceiling
            // across managed profiles even when individual manifests default up to 0.92-0.93.
            let effective_cap = manifest_px_max.min(dec!(0.90));
            assert!(
                profile.max_entry_px >= effective_cap,
                "Smart Routing profile max_entry_px ({}) clips `{name}` effective px_max ({effective_cap})",
                profile.max_entry_px
            );
        }
        if let Some(s) = tunables["max_spread"]["default"].as_str()
            && let Ok(manifest_max_spread) = s.parse::<Decimal>()
        {
            assert!(
                profile.max_spread >= manifest_max_spread,
                "Smart Routing profile max_spread ({}) clips `{name}` manifest max_spread ({manifest_max_spread})",
                profile.max_spread
            );
        }
    }

    // Volatile orderbook regime must have an explicit specialist admitted in Smart Routing v3.
    let volatile_admitted: Vec<&str> = STRATEGY_ROUTE_PROFILES
        .iter()
        .filter(|p| {
            strategy_allowed_for_asset_state(
                p.strategy,
                SpotPanicLevel::Normal,
                AssetSpotRegime::VolExpansion,
                AssetVolTier::HighVol,
            ) && strategy_allowed_in_token_regime(p.strategy, Some(Regime::Volatile))
        })
        .map(|p| p.strategy)
        .collect();
    assert!(
        volatile_admitted.contains(&"volatile_shock_fade_5m_maker"),
        "volatile_shock_fade_5m_maker must cover Volatile books: {volatile_admitted:?}"
    );
}

#[test]
fn volatile_shock_fade_and_hype_bnb_late_anchor_fire_and_honor_thesis_death() {
    let exp = BASE_MS + 300_000;

    // 1. volatile_shock_fade_5m_maker: fires on dislocated Volatile pullback rebound & honors -10 bps thesis death.
    {
        let markets = vec![make_market("BTC", exp)];
        let (mut a, entry_maker, holds) = load_adapter("volatile_shock_fade_5m_maker");
        assert!(entry_maker);
        assert!(holds);

        let ts0 = BASE_MS + 200_000; // tl=100s
        a.on_round(SLOT, 100, ts0);
        let mut books = HashMap::new();
        // Oscillate UP mid 0.89 -> 0.79 -> 0.90 -> 0.80 -> 0.81 (MAD >= 0.08, |eff| < 0.25, pullback = 0.09 >= 0.08)
        // while BTC spot finishes at +25 bps (>= 20 bps), r5 >= +1.5 bps, BS prob > 0.82 at tl=65s.
        let samples = [
            (ts0, 100, dec!(100_000), dec!(0.87), dec!(0.91)),
            (ts0 + 10_000, 90, dec!(99_900), dec!(0.77), dec!(0.81)),
            (ts0 + 20_000, 80, dec!(100_080), dec!(0.88), dec!(0.92)),
            (ts0 + 30_000, 70, dec!(99_950), dec!(0.78), dec!(0.82)),
        ];
        for (ts, tl, spot, bid, ask) in samples {
            a.on_spot("BTC:RAW", spot, ts);
            books.insert("tok-btc-up".into(), make_book("tok-btc-up", bid, ask, ts));
            books.insert(
                "tok-btc-down".into(),
                make_book("tok-btc-down", Decimal::ONE - ask, Decimal::ONE - bid, ts),
            );
            feed_books(&mut a, &books, ts);
            let _ = a.find_candidates(&StrategyCtx::new(&markets, SLOT, tl, ts, &|t| {
                books.get(t).cloned()
            }));
        }

        let ts_fire = ts0 + 35_000; // tl=65s, sop=+25 bps >= 20, r5=+30 bps >= 1.5, spread=0.04, qpx=0.80
        a.on_spot("BTC:RAW", dec!(100_250), ts_fire);
        books.insert(
            "tok-btc-up".into(),
            make_book("tok-btc-up", dec!(0.79), dec!(0.83), ts_fire),
        );
        books.insert(
            "tok-btc-down".into(),
            make_book("tok-btc-down", dec!(0.17), dec!(0.21), ts_fire),
        );
        feed_books(&mut a, &books, ts_fire);
        let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, 65, ts_fire, &|t| {
            books.get(t).cloned()
        }));
        assert_eq!(
            cands.len(),
            1,
            "volatile_shock_fade_5m_maker must fire on volatile pullback rebound: {cands:?}"
        );
        assert_eq!(cands[0].token_id, "tok-btc-up");
        assert_eq!(cands[0].price, dec!(0.80));

        let held = vec![HeldPosition {
            strategy: "volatile_shock_fade_5m_maker".into(),
            account_id: default_account_id().to_string(),
            condition_id: "cond-btc".into(),
            token_id: "tok-btc-up".into(),
            direction: "up".into(),
            shares: "20".into(),
            entry_price: "0.80".into(),
            round_slot: SLOT,
        }];
        let ts_td = ts_fire + 10_000;
        a.on_spot("BTC:RAW", dec!(99_880), ts_td); // -12 bps <= -10 bps
        let _ = a.find_candidates(
            &StrategyCtx::new(&markets, SLOT, 55, ts_td, &|t| books.get(t).cloned())
                .with_positions(&held),
        );
        let exits = a.take_exit_intents();
        assert!(
            exits.iter().any(|e| e.reason == "thesis_death_exit"),
            "volatile_shock_fade_5m_maker must honor -10 bps thesis death: {exits:?}"
        );
    }

    // 2. hype_bnb_late_anchor_5m_maker: fires on HYPE wide-spread late anchor & honors -5 bps thesis death.
    {
        let markets = vec![make_market("BTC", exp), make_market("HYPE", exp)];
        let (mut a, entry_maker, holds) = load_adapter("hype_bnb_late_anchor_5m_maker");
        assert!(entry_maker);
        assert!(holds);

        let ts0 = BASE_MS + 180_000; // tl=120s
        a.on_round(SLOT, 120, ts0);
        let mut books = HashMap::new();
        for (idx, (ts, tl, btc_px, hype_px, bid, ask)) in [
            (ts0, 120, dec!(100_000), dec!(20.00), dec!(0.80), dec!(0.88)),
            (
                ts0 + 20_000,
                100,
                dec!(100_040),
                dec!(20.015),
                dec!(0.81),
                dec!(0.89),
            ),
            (
                ts0 + 40_000,
                80,
                dec!(100_060),
                dec!(20.025),
                dec!(0.82),
                dec!(0.90),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            a.on_spot("BTC:RAW", btc_px, ts);
            a.on_spot("HYPE:RAW", hype_px, ts);
            books.insert("tok-hype-up".into(), make_book("tok-hype-up", bid, ask, ts));
            books.insert(
                "tok-hype-down".into(),
                make_book("tok-hype-down", Decimal::ONE - ask, Decimal::ONE - bid, ts),
            );
            feed_books(&mut a, &books, ts);
            let cands = a.find_candidates(&StrategyCtx::new(&markets, SLOT, tl, ts, &|t| {
                books.get(t).cloned()
            }));
            if idx == 2 {
                // At idx==2: HYPE sop=+12.5 bps (>=12), r30=+12.5 bps (>=0), BTC sop=+6 bps (>=5),
                // spread=0.08 (<=0.12), mad=0.01 (<=0.015) -> passive quote at 0.83!
                assert_eq!(
                    cands.len(),
                    1,
                    "hype_bnb_late_anchor_5m_maker must fire on HYPE wide-spread late anchor: {cands:?}"
                );
                assert_eq!(cands[0].token_id, "tok-hype-up");
                assert_eq!(cands[0].price, dec!(0.83));
            }
        }

        let held = vec![HeldPosition {
            strategy: "hype_bnb_late_anchor_5m_maker".into(),
            account_id: default_account_id().to_string(),
            condition_id: "cond-hype".into(),
            token_id: "tok-hype-up".into(),
            direction: "up".into(),
            shares: "20".into(),
            entry_price: "0.83".into(),
            round_slot: SLOT,
        }];
        let ts_td = ts0 + 50_000; // tl=70s >= td_min_tl=25s
        a.on_spot("HYPE:RAW", dec!(19.988), ts_td); // -6 bps <= -5 bps
        let _ = a.find_candidates(
            &StrategyCtx::new(&markets, SLOT, 70, ts_td, &|t| books.get(t).cloned())
                .with_positions(&held),
        );
        let exits = a.take_exit_intents();
        assert!(
            exits.iter().any(|e| e.reason == "thesis_death_exit"),
            "hype_bnb_late_anchor_5m_maker must honor -5 bps thesis death: {exits:?}"
        );
    }
}

#[test]
fn size_scaled_tp_sl_and_collective_drawdown_behave_proportionally() {
    let cfg = PositionConfig {
        exit: ExitConfig {
            holder_stop_pct: dec!(60),
            stop_loss_pct: dec!(60),
            simple_exit_enabled: true,
            exit_grace_sec: 5,
            partial_stop_enabled: true,
            trailing_enabled: false,
            ceiling_tp_price: dec!(0.98),
            ..ExitConfig::default()
        },
        ..PositionConfig::default()
    };
    let mut pm = PositionManager::new(cfg);
    let acct = default_account_id();
    pm.set_account_equity(&acct, dec!(1000));
    let mut holder_map = HashMap::new();
    holder_map.insert("test_strat".to_string(), dec!(60));
    pm.set_holder_stop_overrides(holder_map);

    let entered_ms = 1_000_000i64;
    let expires_ms = entered_ms + 240_000;
    let open_filled = |pm: &mut PositionManager,
                       asset: &str,
                       tok: &str,
                       cond: &str,
                       px: Decimal,
                       shares: Decimal|
     -> String {
        let p = pm.open(
            OpenParams {
                strategy: "test_strat".into(),
                asset: asset.to_string(),
                direction: SignalDirection::Up,
                token_id: tok.into(),
                condition_id: cond.into(),
                account_id: acct.clone(),
                venue: "polymarket".into(),
                partner_token_id: String::new(),
                entry_price: px,
                expires_at_ms: expires_ms,
                was_maker: true,
                target_exit_price: None,
                round_duration_sec: 300,
                round_slot: SLOT,
            },
            entered_ms,
        );
        pm.apply_entry_fill(&p.id, shares, px, Decimal::ZERO, OrderRole::Maker);
        p.id
    };

    // 1. Small position ($20 = 2% equity): stays atomic at +40% upside (no partial TP).
    let small_id = open_filled(
        &mut pm,
        "BTC",
        "tok-small",
        "cond-small",
        dec!(0.50),
        dec!(40),
    );
    let small_book = |t: &str| {
        (t == "tok-small").then(|| {
            BookView::from_snapshot(&OrderbookSnapshot::from_levels(
                t.to_string(),
                vec![(dec!(0.78), dec!(500))],
                vec![(dec!(0.79), dec!(500))],
                entered_ms + 20_000,
            ))
        })
    };
    assert!(
        pm.check_exits(&small_book, entered_ms + 20_000).is_empty(),
        "small position ($20) must not emit partial TP"
    );
    let _ = pm.close(
        &small_id,
        dec!(0.78),
        ExitReason::TakeProfit,
        true,
        entered_ms + 21_000,
        "test",
    );

    // 2. SuperHeavy position ($200 = 20% equity, 400 shares at 0.50): emits T1 partial TP at 0.65 (30% upside),
    //    then T2 at 0.78 (55% upside, ratcheting stop floor to breakeven 0.50!), then breaches breakeven floor!
    let heavy_id = open_filled(
        &mut pm,
        "BTC",
        "tok-heavy",
        "cond-heavy",
        dec!(0.50),
        dec!(400),
    );
    assert_eq!(
        PositionScaleTier::classify(dec!(200), dec!(400), dec!(1000)),
        PositionScaleTier::SuperHeavy
    );

    let book_at = |px: Decimal, ts: i64| {
        move |t: &str| {
            (t == "tok-heavy").then(|| {
                BookView::from_snapshot(&OrderbookSnapshot::from_levels(
                    t.to_string(),
                    vec![(px, dec!(500))],
                    vec![(px + dec!(0.01), dec!(500))],
                    ts,
                ))
            })
        }
    };
    // T1: bid 0.65 -> closes 25% = 100 integer shares via 0%-fee Maker.
    let reqs1 = pm.check_exits(
        &book_at(dec!(0.65), entered_ms + 15_000),
        entered_ms + 15_000,
    );
    assert_eq!(reqs1.len(), 1);
    assert_eq!(reqs1[0].reason, ExitReason::TakeProfit);
    assert!(reqs1[0].use_maker);
    assert_eq!(reqs1[0].close_shares, Some(dec!(100)));
    assert!(pm.has_partial_stop_fired(&heavy_id));

    // T2: bid 0.78 -> closes 33% of remaining and raises stop floor to breakeven (0.50).
    let reqs2 = pm.check_exits(
        &book_at(dec!(0.78), entered_ms + 25_000),
        entered_ms + 25_000,
    );
    assert_eq!(reqs2.len(), 1);
    assert_eq!(reqs2[0].reason, ExitReason::TakeProfit);
    let t2_shares = reqs2[0].close_shares.expect("T2 partial TP tranche");
    pm.apply_exit_fill(
        &heavy_id,
        t2_shares,
        dec!(0.78),
        Decimal::ZERO,
        OrderRole::Maker,
        Decimal::ZERO,
    )
    .unwrap();

    // Pullback to 0.49 breaches the ratcheted breakeven stop floor (0.50) -> closes remaining!
    let reqs3 = pm.check_exits(
        &book_at(dec!(0.49), entered_ms + 35_000),
        entered_ms + 35_000,
    );
    assert_eq!(reqs3.len(), 1);
    assert_eq!(reqs3[0].reason, ExitReason::BreakevenLock);
    assert_eq!(reqs3[0].close_shares, None);
    let _ = pm.close(
        &heavy_id,
        dec!(0.49),
        ExitReason::BreakevenLock,
        false,
        entered_ms + 36_000,
        "test",
    );

    // 3. Collective correlated drawdown: 2 sibling mid-band UP positions in same round both down -15%
    //    promote Medium -> Heavy and trigger accelerated Tier-1 partial SL immediately!
    let _p1 = open_filled(
        &mut pm,
        "BTC",
        "tok-btc-col",
        "cond-btc-col",
        dec!(0.60),
        dec!(70),
    );
    let _p2 = open_filled(
        &mut pm,
        "ETH",
        "tok-eth-col",
        "cond-eth-col",
        dec!(0.60),
        dec!(70),
    );
    // Both down -15% (0.60 -> 0.51): under collective drawdown stop cap is tightened to 40%,
    // promoted tier is Heavy (T1 trigger = 30% of 40% = -12%), so BOTH emit T1 partial SL!
    let col_books = |t: &str| {
        if t == "tok-btc-col" || t == "tok-eth-col" {
            Some(BookView::from_snapshot(&OrderbookSnapshot::from_levels(
                t.to_string(),
                vec![(dec!(0.51), dec!(500))],
                vec![(dec!(0.52), dec!(500))],
                entered_ms + 20_000,
            )))
        } else {
            None
        }
    };
    let col_reqs = pm.check_exits(&col_books, entered_ms + 20_000);
    assert_eq!(
        col_reqs.len(),
        2,
        "both correlated losing siblings must trigger accelerated Tier-1 partial SL: {col_reqs:?}"
    );
    for r in &col_reqs {
        assert_eq!(r.reason, ExitReason::StopLoss);
        assert!(
            r.close_shares
                .is_some_and(|s| s >= dec!(5) && s < dec!(70) && s.fract().is_zero()),
            "partial SL tranche must be an integer >= 5 shares: {r:?}"
        );
    }

    // 4. Verify depth-aware entry & exit batch integer invariants across scales.
    let e_batches = plan_entry_batches(dec!(240), dec!(0.80), dec!(1000), Some(dec!(180)), dec!(5));
    assert!(e_batches.len() >= 4);
    assert_eq!(e_batches.iter().copied().sum::<Decimal>(), dec!(240));
    assert!(
        e_batches
            .iter()
            .all(|b| b.fract().is_zero() && *b >= dec!(5))
    );

    let x_batch = plan_exit_sell_batch(dec!(200), dec!(0.75), dec!(120), dec!(5));
    assert_eq!(x_batch, dec!(54)); // floor(120 * 0.45) = 54
}
