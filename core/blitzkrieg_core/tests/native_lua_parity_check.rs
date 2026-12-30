//! Golden parity check: opt-in native Rust dual-track implementations of all
//! 14 canonical 5m Smart Routing strategies must match their Lua counterparts
//! byte-for-byte on candidates, thesis-death exits, and full backtest replay
//! `tradesSha256`.

use std::collections::HashMap;
use std::path::PathBuf;

use blitzkrieg_core::backtest::{BacktestConfig, Backtester, EventBacktester};
use blitzkrieg_core::data_source::{DataSource, SourceStats, TimedEvent};
use blitzkrieg_core::engine::DataEvent;
use blitzkrieg_core::model::{CryptoMarket, OrderbookSnapshot};
use blitzkrieg_core::service::CoreConfig;
use blitzkrieg_core::spot_panic::SpotPanicGuard;
use blitzkrieg_core::strategies::native_5m::{has_native_5m, try_load_native_5m_package};
use blitzkrieg_core::strategies::{EngineStrategy, HeldPosition, StrategyCtx};
use blitzkrieg_core::strategy_engine::lua_loader::{LuaEngineAdapter, load_lua_package};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

struct VecSource {
    iter: std::vec::IntoIter<TimedEvent>,
    delivered: u64,
}

impl VecSource {
    fn new(events: Vec<TimedEvent>) -> Self {
        Self {
            iter: events.into_iter(),
            delivered: 0,
        }
    }
}

impl DataSource for VecSource {
    fn next_event(&mut self) -> Option<TimedEvent> {
        let ev = self.iter.next();
        if ev.is_some() {
            self.delivered += 1;
        }
        ev
    }
    fn describe(&self) -> String {
        "native-lua-parity-vec".into()
    }
    fn stats(&self) -> SourceStats {
        SourceStats {
            events: self.delivered,
            ..Default::default()
        }
    }
}

fn strategies_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../user_layer/strategies_lua")
}

fn make_market(asset: &str, slot: i64, expires_at_ms: i64) -> CryptoMarket {
    let lo = asset.to_ascii_lowercase();
    CryptoMarket {
        asset: asset.to_string(),
        condition_id: format!("cond-{lo}-{slot}"),
        question_id: format!("q-{lo}-{slot}"),
        up_token_id: format!("tok-{lo}-up-{slot}"),
        down_token_id: format!("tok-{lo}-dn-{slot}"),
        up_price: dec!(0.50),
        down_price: dec!(0.50),
        expires_at_ms,
        round_slot: slot,
        round_duration_sec: 300,
        archive_verdict: false,
        venue: "polymarket".to_string(),
        neg_risk: false,
        question: format!("{asset} Up or Down"),
    }
}

fn make_snap(
    token_id: &str,
    bid: Decimal,
    ask: Decimal,
    size: Decimal,
    ts: i64,
) -> OrderbookSnapshot {
    OrderbookSnapshot::from_sorted_levels(
        token_id.to_string(),
        vec![(bid, size)],
        vec![(ask, size)],
        ts,
    )
}

#[test]
fn all_14_canonical_strategies_have_native_dual_track() {
    let dir = strategies_dir();
    for name in SpotPanicGuard::CANONICAL_MANAGED_STRATEGIES {
        assert!(
            has_native_5m(name),
            "missing native_5m registration for {name}"
        );
        let pkg = dir.join(name);
        let loaded = try_load_native_5m_package(&pkg, "default")
            .unwrap_or_else(|| panic!("try_load_native_5m_package returned None for {name}"))
            .unwrap_or_else(|e| panic!("failed to load native_5m for {name}: {e}"));
        assert_eq!(loaded.name, *name);
        assert!(loaded.strategy.is_scripted());
        assert!(!loaded.strategy.needs_shared_tick_view());
    }
}

#[test]
fn native_and_lua_produce_identical_candidates_and_thesis_death_across_all_14() {
    let dir = strategies_dir();
    let slot = 5_900_000i64;
    let base_ms = slot * 300_000;
    let expires_at_ms = base_ms + 300_000;

    for name in SpotPanicGuard::CANONICAL_MANAGED_STRATEGIES {
        let pkg = dir.join(name);
        let lua_loaded = load_lua_package(&pkg).expect("load lua");
        let mut lua = LuaEngineAdapter::new(lua_loaded.strategy, lua_loaded.tunables)
            .declare(lua_loaded.holds_to_settlement, lua_loaded.gate_exemptions)
            .declare_entry_maker(lua_loaded.entry_maker);
        let mut native = try_load_native_5m_package(&pkg, "default")
            .expect("native present")
            .expect("native load")
            .strategy;

        assert_eq!(
            lua.holds_to_settlement(),
            native.holds_to_settlement(),
            "{name} holds"
        );
        assert_eq!(
            lua.entry_maker(),
            native.entry_maker(),
            "{name} entry_maker"
        );
        assert_eq!(
            lua.gate_exemptions(),
            native.gate_exemptions(),
            "{name} exemptions"
        );
        assert_eq!(
            lua.needs_on_book(),
            native.needs_on_book(),
            "{name} needs_on_book"
        );

        let markets = vec![
            make_market("BTC", slot, expires_at_ms),
            make_market("ETH", slot, expires_at_ms),
            make_market("SOL", slot, expires_at_ms),
            make_market("XRP", slot, expires_at_ms),
            make_market("BNB", slot, expires_at_ms),
            make_market("HYPE", slot, expires_at_ms),
        ];

        lua.on_round(slot, 300, base_ms);
        native.on_round(slot, 300, base_ms);

        // Drive 200 seconds of deterministic spot rally + pullback ticks and compare every tick.
        for step in 0..100i64 {
            let now_ms = base_ms + step * 2_000;
            let tl = ((expires_at_ms - now_ms) / 1000).max(0);
            let drift = Decimal::from(step) * dec!(0.15);
            let btc_px = dec!(50000) + drift * dec!(12);
            let eth_px = dec!(2000) + drift * dec!(0.6);
            let sol_px = dec!(100) + drift * dec!(0.05);
            let xrp_px = dec!(1.0) + drift * dec!(0.0005);
            let bnb_px = dec!(500) + drift * dec!(0.15);
            let hype_px = dec!(20) + drift * dec!(0.01);

            for (asset, px) in [
                ("BTC", btc_px),
                ("ETH", eth_px),
                ("SOL", sol_px),
                ("XRP", xrp_px),
                ("BNB", bnb_px),
                ("HYPE", hype_px),
            ] {
                lua.on_spot(asset, px, now_ms);
                native.on_spot(asset, px, now_ms);
            }

            let mut books: HashMap<String, OrderbookSnapshot> = HashMap::new();
            let wobble = if step % 2 == 0 {
                dec!(0.02)
            } else {
                dec!(-0.02)
            };
            for m in &markets {
                let up_b = (dec!(0.76) + wobble).clamp(dec!(0.40), dec!(0.88));
                let up_a = up_b + dec!(0.02);
                let dn_b = dec!(0.20);
                let dn_a = dec!(0.22);
                let su = make_snap(&m.up_token_id, up_b, up_a, dec!(300), now_ms);
                let sd = make_snap(&m.down_token_id, dn_b, dn_a, dec!(300), now_ms);
                if lua.needs_on_book() {
                    lua.on_book(&m.up_token_id, &su, now_ms);
                    lua.on_book(&m.down_token_id, &sd, now_ms);
                    native.on_book(&m.up_token_id, &su, now_ms);
                    native.on_book(&m.down_token_id, &sd, now_ms);
                }
                books.insert(m.up_token_id.clone(), su);
                books.insert(m.down_token_id.clone(), sd);
            }

            let fresh = |tok: &str| books.get(tok).cloned();
            let ctx = StrategyCtx::new(&markets, slot, tl, now_ms, &fresh);
            let lc = lua.find_candidates(&ctx);
            let nc = native.find_candidates(&ctx);
            assert_eq!(
                lc.len(),
                nc.len(),
                "{name} step={step} candidate count mismatch: lua={lc:?} native={nc:?}"
            );
            for (a, b) in lc.iter().zip(nc.iter()) {
                assert_eq!(a.token_id, b.token_id, "{name} step={step} token mismatch");
                assert_eq!(a.price, b.price, "{name} step={step} price mismatch");
                assert_eq!(
                    a.direction, b.direction,
                    "{name} step={step} direction mismatch"
                );
            }
        }

        // Now crash BTC spot to verify identical thesis-death exits on an open BTC UP holding.
        let crash_ms = base_ms + 210_000;
        let crash_tl = (expires_at_ms - crash_ms) / 1000;
        lua.on_spot("BTC", dec!(49000), crash_ms);
        native.on_spot("BTC", dec!(49000), crash_ms);
        let held = vec![HeldPosition {
            strategy: (*name).to_string(),
            account_id: "default".into(),
            condition_id: markets[0].condition_id.clone(),
            token_id: markets[0].up_token_id.clone(),
            direction: "up".into(),
            shares: "10".into(),
            entry_price: "0.80".into(),
            round_slot: slot,
        }];
        let empty = |_: &str| None;
        let ctx_td =
            StrategyCtx::new(&markets, slot, crash_tl, crash_ms, &empty).with_positions(&held);
        let _ = lua.find_candidates(&ctx_td);
        let _ = native.find_candidates(&ctx_td);
        let le = lua.take_exit_intents();
        let ne = native.take_exit_intents();
        assert_eq!(
            le.len(),
            ne.len(),
            "{name} thesis-death exit count mismatch: lua={le:?} native={ne:?}"
        );
        for (a, b) in le.iter().zip(ne.iter()) {
            assert_eq!(a.token_id, b.token_id, "{name} exit token mismatch");
            assert_eq!(a.reason, b.reason, "{name} exit reason mismatch");
        }
    }
}

#[test]
fn native_and_lua_full_backtest_match_trades_sha256() {
    let slot = 5_900_100i64;
    let base_ms = slot * 300_000;
    let exp_ms = base_ms + 300_000;
    let m = make_market("BTC", slot, exp_ms);

    let mut events = vec![TimedEvent {
        at_ms: base_ms,
        event: DataEvent::RoundMarkets {
            markets: vec![m.clone()],
            now_ms: base_ms,
        },
    }];
    for step in 0..140i64 {
        let ts = base_ms + step * 2_000;
        let px = if step < 100 {
            dec!(50000) + Decimal::from(step) * dec!(1.8)
        } else {
            dec!(50180) - Decimal::from(step - 100) * dec!(4.0)
        };
        events.push(TimedEvent {
            at_ms: ts,
            event: DataEvent::Spot {
                asset: "BTC".into(),
                price: px,
                now_ms: ts,
                trade_time: Some(ts),
            },
        });
        let bid = if step < 100 { dec!(0.80) } else { dec!(0.60) };
        let ask = bid + dec!(0.02);
        events.push(TimedEvent {
            at_ms: ts + 100,
            event: DataEvent::Books {
                books: vec![
                    (
                        m.up_token_id.clone(),
                        vec![(bid, dec!(400))],
                        vec![(ask, dec!(400))],
                    ),
                    (
                        m.down_token_id.clone(),
                        vec![(dec!(0.18), dec!(400))],
                        vec![(dec!(0.20), dec!(400))],
                    ),
                ],
                now_ms: ts + 100,
            },
        });
    }

    let run = |prefer_native: bool| {
        let cfg = CoreConfig {
            engine_enabled: true,
            default_round_duration_sec: 300,
            lua_strategy_dir: Some(strategies_dir().to_string_lossy().to_string()),
            prefer_native_strategies: prefer_native,
            enabled_strategies: vec!["btc_vol_breakout_5m_taker".into()],
            ..Default::default()
        };
        let mut bt = EventBacktester::new(
            BacktestConfig {
                core: cfg,
                tick_ms: 250,
                tail_ms: 1000,
                hot_params: vec![],
                progress: None,
                auto_route: false,
                mode: String::new(),
            },
            Box::new(VecSource::new(events.clone())),
        );
        bt.run().expect("backtest succeeds")
    };

    let lua_rep = run(false);
    let nat_rep = run(true);
    assert_eq!(lua_rep.trades.closed, nat_rep.trades.closed);
    assert_eq!(lua_rep.trades.net_pnl_usd, nat_rep.trades.net_pnl_usd);
    assert_eq!(lua_rep.trades_sha256, nat_rep.trades_sha256);
}
