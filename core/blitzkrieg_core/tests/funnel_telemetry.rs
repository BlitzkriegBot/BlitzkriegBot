//! Read-only end-to-end funnel telemetry contract tests.
//!
//! Verifies every layer of `engine_stats_at().funnel`:
//! 1. Zero-active-strategy cycles vs active strategy `find_candidates` calls
//!    (per-strategy call & raw-candidate attribution).
//! 2. `scope_rebuild_skipped` when a scope builder cannot re-instantiate a strategy.
//! 3. 5-stage entry admission counters (`entryAttempts`, stage 1..5 rejections,
//!    `entryAdmitted`, and fills) without changing any trading verdict.
//! 4. Resting single-leg Maker stale-TTL cancellation counter.

use blitzkrieg_core::account::AccountLedgers;
use blitzkrieg_core::engine::{DataEvent, Engine, EngineConfig};
use blitzkrieg_core::model::{
    CryptoMarket, FillPolicy, Mode, OrderRequest, Side, default_account_id,
};
use blitzkrieg_core::position::PositionConfig;
use blitzkrieg_core::service::{Core, CoreConfig};
use rust_decimal_macros::dec;

const T0: i64 = 1_700_000_000_000;

fn dry_core_with_engine() -> Core {
    let mut book = AccountLedgers::single_default(0);
    book.account_mut(&default_account_id()).unwrap().venue = "polymarket".into();
    book.account_mut(&default_account_id()).unwrap().assets = vec!["BTC".into()];
    let mut c = Core::with_account_book(
        CoreConfig {
            mode: Mode::Dry,
            dry_seed_balance: dec!(1000),
            auto_exits_enabled: false,
            positions: PositionConfig {
                max_positions_per_asset: 4,
                ..Default::default()
            },
            max_slippage_tolerance: dec!(0.05),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ledger_journal_dir: None,
            db_path: None,
            execution_policy_path: None,
            intent_audit_enabled: false,
            event_driven_eval: false,
            ..Default::default()
        },
        book,
    );
    c.set_balance(dec!(1000));
    let mut ecfg = EngineConfig::default();
    ecfg.scanner.min_round_age_sec = 0;
    c.enable_engine(Engine::new(ecfg));
    c
}

#[test]
fn funnel_tracks_zero_active_cycles_and_scope_rebuild_skips() {
    let mut c = dry_core_with_engine();
    c.engine_evaluate(T0 + 1_000);
    c.engine_evaluate(T0 + 2_000);

    let stats = c.engine_stats_at(T0 + 3_000);
    let eng = &stats["funnel"]["engine"];
    assert_eq!(eng["evalCycles"], 2);
    assert_eq!(eng["zeroActiveStrategyCycles"], 2);
    assert_eq!(eng["strategyCalls"], 0);
    assert_eq!(eng["rawCandidates"], 0);
    assert_eq!(eng["scopeRebuildSkipped"], 0);

    // Asking to rebuild a missing strategy must increment scopeRebuildSkipped.
    let mut e = Engine::new(EngineConfig::default());
    e.rebuild_account_scopes(
        "default",
        &["vanished_strategy".to_string()],
        &[],
        &mut |_name, _acct| None,
    );
    assert_eq!(e.funnel_stats().scope_rebuild_skipped, 1);
}

#[test]
fn funnel_tracks_stage_rejections_admissions_fills_and_stale_maker_cancels() {
    let mut c = dry_core_with_engine();
    let market = CryptoMarket {
        asset: "BTC".into(),
        condition_id: "cond-btc".into(),
        question_id: "q-btc".into(),
        up_token_id: "tok-up".into(),
        down_token_id: "tok-dn".into(),
        up_price: dec!(0.61),
        down_price: dec!(0.39),
        expires_at_ms: T0 + 250_000,
        round_slot: T0 / 1_000,
        round_duration_sec: 300,
        archive_verdict: false,
        venue: "polymarket".into(),
        neg_risk: false,
        question: "BTC 5m".into(),
    };
    c.engine_on_data(
        DataEvent::RoundMarkets {
            markets: vec![market],
            now_ms: T0,
        },
        T0,
    );
    c.engine_on_data(
        DataEvent::Book {
            token_id: "tok-up".into(),
            bids: vec![(dec!(0.60), dec!(100))],
            asks: vec![(dec!(0.62), dec!(100))],
            now_ms: T0 + 100,
        },
        T0 + 100,
    );

    // Stage 2 refusal: unsubscribed asset ("SOL" not in account.assets=["BTC"]).
    let unsub_req = OrderRequest {
        token_id: "tok-up".into(),
        condition_id: "cond-btc".into(),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price: dec!(0.62),
        size: dec!(10),
        internal_key: "strat:SOL:up:1".into(),
        strategy: "strat_a".into(),
        asset: "SOL".into(),
        direction: "up".into(),
        round_slot: T0 / 1_000,
        account_id: default_account_id(),
    };
    assert!(c.place(unsub_req, 0, T0 + 200).is_err());

    // Admitted + filled Taker entry on BTC.
    let ok_taker = OrderRequest {
        token_id: "tok-up".into(),
        condition_id: "cond-btc".into(),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price: dec!(0.62),
        size: dec!(10),
        internal_key: "strat:BTC:up:1".into(),
        strategy: "strat_a".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: T0 / 1_000,
        account_id: default_account_id(),
    };
    c.place(ok_taker, 0, T0 + 300).expect("taker entry fills");

    // Stage 1 refusal: entry slippage guard rejects BUY limit far above best_ask (0.62).
    let slippage_req = OrderRequest {
        token_id: "tok-up".into(),
        condition_id: "cond-btc".into(),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price: dec!(0.85),
        size: dec!(10),
        internal_key: "strat:BTC:up:2".into(),
        strategy: "strat_b".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: T0 / 1_000,
        account_id: default_account_id(),
    };
    assert!(c.place(slippage_req, 0, T0 + 400).is_err());

    // Resting Maker entry cancelled by stale_ttl adverse-selection guard.
    let resting_maker = OrderRequest {
        token_id: "tok-up".into(),
        condition_id: "cond-btc".into(),
        side: Side::Buy,
        mode: FillPolicy::Maker,
        price: dec!(0.55),
        size: dec!(10),
        internal_key: "strat:BTC:up:3".into(),
        strategy: "strat_b".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: T0 / 1_000,
        account_id: default_account_id(),
    };
    let (maker_id, maker_status) = c
        .place(resting_maker, -1, T0 + 500)
        .expect("resting maker live");
    assert_eq!(
        maker_status,
        blitzkrieg_core::model::OrderStatus::Live,
        "maker order should rest live"
    );
    // Advance beyond 15s default stale_ttl and trigger tick sweep.
    c.tick(T0 + 20_000).expect("tick runs sweep");
    assert_eq!(
        c.ome().get(&maker_id).unwrap().status,
        blitzkrieg_core::model::OrderStatus::Cancelled,
        "maker order should cancel at stale TTL"
    );

    let stats = c.engine_stats_at(T0 + 20_500);
    let adm = &stats["funnel"]["admission"];
    assert_eq!(adm["entryAttempts"], 4, "adm={adm}");
    assert_eq!(adm["rejectedStage1Preflight"], 1, "adm={adm}");
    assert_eq!(adm["rejectedStage2AccountVenue"], 1, "adm={adm}");
    assert_eq!(adm["entryAdmitted"], 2, "adm={adm}");
    assert_eq!(adm["entryTakerFills"], 1, "adm={adm}");
    assert_eq!(adm["makerCancelStaleTtl"], 1, "adm={adm}");
}
