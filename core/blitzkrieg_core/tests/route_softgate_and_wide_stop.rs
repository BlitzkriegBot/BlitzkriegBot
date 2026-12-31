//! Integration tests for Smart Routing resident-VM soft-gating, dynamic pool
//! pattern enforcement, and spot-confirmed wide-spread stop-loss rescue.

use blitzkrieg_core::account::AccountLedgers;
use blitzkrieg_core::engine::{DataEvent, Engine, EngineConfig};
use blitzkrieg_core::exit_policy::ExitConfig;
use blitzkrieg_core::model::{
    CryptoMarket, ExitReason, FillPolicy, Mode, OrderRequest, Side, default_account_id,
};
use blitzkrieg_core::position::PositionConfig;
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_core::signal::{OrderbookSnapshot, SignalDirection, TradeSignal};
use blitzkrieg_core::spot_panic::{MarketPattern, SpotPanicConfig, SpotPanicGuard};
use blitzkrieg_core::strategies::{EngineStrategy, HeldPosition, StrategyCtx, StrategyExitIntent};
use rust_decimal_macros::dec;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const T0: i64 = 1_700_000_000_000;

struct StatefulProbeStrategy {
    name: &'static str,
    book_hits: Arc<AtomicU64>,
    eval_hits: Arc<AtomicU64>,
    pending_exits: Vec<StrategyExitIntent>,
}

impl EngineStrategy for StatefulProbeStrategy {
    fn name(&self) -> &str {
        self.name
    }

    fn is_scripted(&self) -> bool {
        true
    }

    fn on_round(&mut self, _slot: i64, _time_left_sec: i64, _now_ms: i64) {}

    fn on_book(&mut self, _token_id: &str, _book: &OrderbookSnapshot, _now_ms: i64) {
        self.book_hits.fetch_add(1, Ordering::SeqCst);
    }

    fn find_candidates(&mut self, ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
        self.eval_hits.fetch_add(1, Ordering::SeqCst);
        if let Some(pos) = ctx.held_positions().first() {
            self.pending_exits.push(StrategyExitIntent {
                token_id: pos.token_id.clone(),
                reason: "thesis_death_exit".to_string(),
                account_id: pos.account_id.clone(),
                use_maker: false,
                exit_price: None,
            });
        }
        // Only emit entry once the VM has observed at least 2 live book ticks.
        if self.book_hits.load(Ordering::SeqCst) < 2 {
            return Vec::new();
        }
        let Some(m) = ctx.markets().first() else {
            return Vec::new();
        };
        vec![TradeSignal {
            strategy: self.name.to_string(),
            account_id: default_account_id().to_string(),
            asset: m.asset.clone(),
            direction: SignalDirection::Up,
            token_id: m.up_token_id.clone(),
            condition_id: m.condition_id.clone(),
            price: dec!(0.60),
            reason: "stateful-warm-entry".to_string(),
            shares: None,
            pair: None,
        }]
    }

    fn take_exit_intents(&mut self) -> Vec<StrategyExitIntent> {
        std::mem::take(&mut self.pending_exits)
    }
}

struct HolderStubStrategy(&'static str);

impl EngineStrategy for HolderStubStrategy {
    fn name(&self) -> &str {
        self.0
    }

    fn holds_to_settlement(&self) -> bool {
        true
    }

    fn on_round(&mut self, _slot: i64, _time_left_sec: i64, _now_ms: i64) {}

    fn on_book(&mut self, _token_id: &str, _book: &OrderbookSnapshot, _now_ms: i64) {}

    fn find_candidates(&mut self, _ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
        Vec::new()
    }
}

fn btc_market(slot: i64, expires_at_ms: i64) -> CryptoMarket {
    CryptoMarket {
        asset: "BTC".into(),
        condition_id: "cond-btc".into(),
        question_id: "q-btc".into(),
        up_token_id: "tok-up".into(),
        down_token_id: "tok-dn".into(),
        up_price: dec!(0.60),
        down_price: dec!(0.40),
        expires_at_ms,
        round_slot: slot,
        round_duration_sec: 300,
        archive_verdict: false,
        venue: "polymarket".into(),
        neg_risk: false,
        question: "BTC 5m".into(),
    }
}

#[test]
fn route_soft_gate_preserves_resident_vm_without_rebuild_or_state_loss() {
    let book_hits = Arc::new(AtomicU64::new(0));
    let eval_hits = Arc::new(AtomicU64::new(0));
    let mut ecfg = EngineConfig::default();
    ecfg.scanner.min_round_age_sec = 0;
    ecfg.scanner.min_time_left_sec = 0;
    let mut e = Engine::new(ecfg);
    e.register_user_strategy(
        Box::new(StatefulProbeStrategy {
            name: "stateful_probe",
            book_hits: Arc::clone(&book_hits),
            eval_hits: Arc::clone(&eval_hits),
            pending_exits: Vec::new(),
        }),
        "test:non-rebuildable".to_string(),
    )
    .expect("register probe");
    assert!(e.set_strategy_enabled("stateful_probe", true));

    let slot = T0 / 1_000;
    e.on_data(DataEvent::RoundMarkets {
        markets: vec![btc_market(slot, T0 + 250_000)],
        now_ms: T0,
    });

    // 1. Soft-gate OFF with a failing builder: VM must NOT be dropped and
    //    scope_rebuild_skipped must stay 0.
    let kept = e.apply_route_admission("default", &[], &[], &mut |_, _| None);
    assert!(kept.is_empty());
    assert!(e.enabled_strategies().is_empty());
    assert_eq!(e.funnel_stats().scope_rebuild_skipped, 0);

    // 2. While soft-gated OFF and flat, book ticks STILL warm the resident VM,
    //    but evaluate() neither calls find_candidates nor emits opening orders.
    e.on_data(DataEvent::Book {
        token_id: "tok-up".into(),
        bids: vec![(dec!(0.59), dec!(100))],
        asks: vec![(dec!(0.61), dec!(100))],
        now_ms: T0 + 1_000,
    });
    e.on_data(DataEvent::Book {
        token_id: "tok-up".into(),
        bids: vec![(dec!(0.60), dec!(100))],
        asks: vec![(dec!(0.62), dec!(100))],
        now_ms: T0 + 2_000,
    });
    assert!(
        book_hits.load(Ordering::SeqCst) >= 2,
        "resident VM must stay warm via on_book while route-paused"
    );
    let paused_orders = e.evaluate(T0 + 2_500);
    assert!(paused_orders.is_empty());
    assert_eq!(
        eval_hits.load(Ordering::SeqCst),
        0,
        "flat route-paused VM must not burn one-shot find_candidates state"
    );

    // 3. Re-admit with a failing builder: MUST reuse the warm resident VM
    //    immediately without touching disk (scope_rebuild_skipped == 0).
    let kept2 = e.apply_route_admission(
        "default",
        &["stateful_probe".to_string()],
        &[],
        &mut |_, _| None,
    );
    assert!(kept2.is_empty());
    assert_eq!(e.enabled_strategies(), vec!["stateful_probe".to_string()]);
    assert_eq!(e.funnel_stats().scope_rebuild_skipped, 0);

    let live_orders = e.evaluate(T0 + 3_000);
    assert_eq!(
        live_orders.len(),
        1,
        "warm resident VM must immediately emit entry on re-admission"
    );

    // 4. Soft-gate OFF while holding an open position: exits keep flowing,
    //    opening entries stay blocked.
    e.set_positions_view(vec![HeldPosition {
        token_id: "tok-up".into(),
        condition_id: "cond-btc".into(),
        strategy: "stateful_probe".into(),
        account_id: default_account_id().to_string(),
        direction: "up".into(),
        shares: "10".into(),
        entry_price: "0.60".into(),
        round_slot: slot,
    }]);
    let kept3 = e.apply_route_admission(
        "default",
        &[],
        &["stateful_probe".to_string()],
        &mut |_, _| None,
    );
    assert_eq!(kept3, vec!["stateful_probe".to_string()]);
    let held_orders = e.evaluate(T0 + 4_000);
    assert!(
        held_orders.is_empty(),
        "route-paused held scope must emit zero opening entries"
    );
    let exits = e.drain_strategy_exits();
    assert_eq!(
        exits.len(),
        1,
        "route-paused held scope must still deliver thesis_death_exit"
    );
    assert_eq!(exits[0].reason, "thesis_death_exit");
}

#[test]
fn smart_route_active_pool_honors_registered_pool_and_defensive_mined_gate() {
    let mut guard = SpotPanicGuard::new(SpotPanicConfig::default());
    guard.set_registered_strategies(vec![
        "btc_vol_breakout_5m_taker".to_string(),
        "elevated_vol_breakout_maker".to_string(),
        "custom_balanced_specialist".to_string(),
        "pair_passive_bad".to_string(),
    ]);
    guard.on_spot("BTC", dec!(100_000), T0);
    guard.tick(T0 + 1_000);

    let pool = guard.smart_route_active_pool(T0 + 1_000);
    assert!(pool.contains(&"btc_vol_breakout_5m_taker".to_string()));
    assert!(
        pool.contains(&"elevated_vol_breakout_maker".to_string()),
        "elevated_vol_breakout_maker is admitted across non-toxic CalmRange/VolExpansion"
    );
    assert!(pool.contains(&"custom_balanced_specialist".to_string()));
    assert!(
        !pool.contains(&"pair_passive_bad".to_string()),
        "pair_passive* must always remain excluded"
    );
    assert!(guard.is_strategy_allowed_in_current_pattern("mined_new_probe"));

    // Drive ChopWhipsaw (>= 2 round-open flips + low ER < 0.30): unlisted
    // mined_* strategies must be blocked while allowlisted mined stays open.
    let mut g_chop = SpotPanicGuard::new(SpotPanicConfig::default());
    let chop_prices = [
        dec!(60000),
        dec!(60030),
        dec!(59970),
        dec!(60030),
        dec!(59970),
        dec!(60000),
    ];
    let mut ts = T0;
    for px in chop_prices {
        ts += 5_000;
        g_chop.on_spot("BTC", px, ts);
    }
    g_chop.tick(ts);
    assert_eq!(g_chop.market_pattern(), MarketPattern::ChopWhipsaw);
    assert!(
        !g_chop.is_strategy_allowed_in_current_pattern("mined_new_probe"),
        "unlisted mined_* must be blocked in defensive ChopWhipsaw"
    );
    assert!(
        g_chop.is_strategy_allowed_in_current_pattern("mid_reversion_5m_taker"),
        "explicitly allowlisted defensive mean-reversion strategy stays permitted in ChopWhipsaw"
    );
}

fn setup_xrp_down_holder_core(entry_px: rust_decimal::Decimal, hedge_exit_enabled: bool) -> Core {
    let mut book = AccountLedgers::single_default(0);
    book.account_mut(&default_account_id()).unwrap().venue = "polymarket".into();
    book.account_mut(&default_account_id()).unwrap().assets = vec!["XRP".into()];
    let exit_cfg = ExitConfig {
        holder_stop_pct: dec!(50),
        stop_loss_pct: dec!(50),
        stop_max_spread: dec!(0.05),
        stop_require_spot_flip: true,
        exit_grace_sec: 15,
        hedge_exit_enabled,
        ..Default::default()
    };
    let mut c = Core::with_account_book(
        CoreConfig {
            mode: Mode::Dry,
            dry_seed_balance: dec!(500),
            auto_exits_enabled: true,
            positions: PositionConfig {
                exit: exit_cfg,
                ..Default::default()
            },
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
    c.set_balance(dec!(500));

    let mut eng = Engine::new(EngineConfig::default());
    eng.register_user_strategy(
        Box::new(HolderStubStrategy("sol_xrp_conviction_drift")),
        "test:holder".to_string(),
    )
    .expect("register holder stub");
    assert!(eng.set_strategy_enabled("sol_xrp_conviction_drift", true));
    c.enable_engine(eng);

    let slot = T0 / 1_000;
    let xrp_mkt = CryptoMarket {
        asset: "XRP".into(),
        condition_id: "cond-xrp".into(),
        question_id: "q-xrp".into(),
        up_token_id: "xrp-up".into(),
        down_token_id: "xrp-dn".into(),
        up_price: dec!(0.14),
        down_price: dec!(0.86),
        expires_at_ms: T0 + 250_000,
        round_slot: slot,
        round_duration_sec: 300,
        archive_verdict: false,
        venue: "polymarket".into(),
        neg_risk: false,
        question: "XRP 5m".into(),
    };
    c.engine_on_data(
        DataEvent::RoundMarkets {
            markets: vec![xrp_mkt],
            now_ms: T0,
        },
        T0,
    );
    c.book_snapshot(
        "xrp-dn",
        vec![(entry_px - dec!(0.01), dec!(100))],
        vec![(entry_px, dec!(100))],
        T0 + 5_000,
    );
    c.book_snapshot(
        "xrp-up",
        vec![(dec!(1.00) - entry_px, dec!(100))],
        vec![(dec!(1.01) - entry_px, dec!(100))],
        T0 + 5_000,
    );

    // Open real XRP DOWN holder position via standard placement.
    c.place(
        OrderRequest {
            token_id: "xrp-dn".into(),
            condition_id: "cond-xrp".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: entry_px,
            size: dec!(20),
            internal_key: "sol_xrp_conviction_drift:XRP:down:1".into(),
            strategy: "sol_xrp_conviction_drift".into(),
            asset: "XRP".into(),
            direction: "down".into(),
            round_slot: slot,
            account_id: default_account_id(),
        },
        0,
        T0 + 5_000,
    )
    .expect("open xrp down position");
    assert_eq!(c.positions().open_positions().len(), 1);
    c
}

#[test]
fn spot_confirmed_wide_spread_stop_rescues_crash_without_shaking_out_wick() {
    let mut c = setup_xrp_down_holder_core(dec!(0.86), false);

    // Case 1: Spot is still FALLING (favorable for DOWN), while PM book shows a
    // wide-spread thin-book wick (bid=0.28, ask=0.36, spread=0.08 > 0.05).
    for (dt, px) in [
        (0, dec!(2.000)),
        (5_000, dec!(1.996)),
        (15_000, dec!(1.992)),
        (25_000, dec!(1.990)),
        (30_000, dec!(1.988)),
    ] {
        c.engine_on_data(
            DataEvent::Spot {
                asset: "XRP".into(),
                price: px,
                trade_time: Some(T0 + dt),
                now_ms: T0 + dt,
            },
            T0 + dt,
        );
    }
    c.book_snapshot(
        "xrp-dn",
        vec![(dec!(0.28), dec!(50))],
        vec![(dec!(0.36), dec!(50))],
        T0 + 30_000,
    );
    c.tick(T0 + 30_000).expect("tick under favorable spot");
    assert_eq!(
        c.positions().open_positions().len(),
        1,
        "wide-spread wick WITHOUT adverse CEX spot confirmation must NOT stop out"
    );

    // Case 2: CEX XRP spot rallies persistently against DOWN (+0.35% over 30s,
    // confirmed both 5s ago and now) while spread stays wide (0.08 > 0.05).
    for (dt, px) in [
        (40_000, dec!(2.002)),
        (50_000, dec!(2.008)),
        (60_000, dec!(2.012)),
        (65_000, dec!(2.014)),
    ] {
        c.engine_on_data(
            DataEvent::Spot {
                asset: "XRP".into(),
                price: px,
                trade_time: Some(T0 + dt),
                now_ms: T0 + dt,
            },
            T0 + dt,
        );
    }
    c.book_snapshot(
        "xrp-dn",
        vec![(dec!(0.28), dec!(50))],
        vec![(dec!(0.36), dec!(50))],
        T0 + 65_000,
    );
    c.tick(T0 + 65_000)
        .expect("tick under spot-confirmed crash");
    assert!(
        c.positions().open_positions().is_empty(),
        "spot-confirmed crash with spread=0.08 must rescue position instead of deadlocking"
    );
    assert_eq!(c.positions().closed_positions().len(), 1);
    assert_eq!(
        c.positions().closed_positions()[0].exit_reason,
        ExitReason::StopLoss
    );
}

#[test]
fn spot_confirmed_hollow_bid_stop_triggers_synthetic_hedge_rescue() {
    // Mid-band entry (0.60) where hollow held-leg bids can be rescued via
    // opposite-leg ask 0.75 (implied DOWN mark 0.25 -> -58.3% <= -50% stop,
    // combined cost 0.60 + 0.75 = 1.35 <= 1.38 red-line cap).
    let mut c = setup_xrp_down_holder_core(dec!(0.60), true);

    // CEX XRP spot rallies sharply against DOWN.
    for (dt, px) in [
        (0, dec!(2.000)),
        (10_000, dec!(2.005)),
        (20_000, dec!(2.010)),
        (30_000, dec!(2.015)),
        (35_000, dec!(2.018)),
    ] {
        c.engine_on_data(
            DataEvent::Spot {
                asset: "XRP".into(),
                price: px,
                trade_time: Some(T0 + dt),
                now_ms: T0 + dt,
            },
            T0 + dt,
        );
    }
    // Held DOWN leg bids are completely hollow; opposite UP leg has tight ask 0.75.
    c.book_snapshot("xrp-dn", vec![], vec![(dec!(0.28), dec!(50))], T0 + 35_000);
    c.book_snapshot(
        "xrp-up",
        vec![(dec!(0.73), dec!(100))],
        vec![(dec!(0.75), dec!(100))],
        T0 + 35_000,
    );
    c.tick(T0 + 35_000)
        .expect("tick on hollow bid with partner ask");
    assert!(
        c.positions().open_positions().is_empty(),
        "hollow-bid spot-confirmed crash must hedge-exit & auto-merge to flat"
    );
}
