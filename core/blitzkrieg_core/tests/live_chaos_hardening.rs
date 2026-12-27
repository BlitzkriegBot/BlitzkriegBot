//! Live-hardening chaos & regime-transition regression suite (v0.4.6 Phase 4).
//!
//! Exercises production failure modes end-to-end through the public `Core` API:
//!  1. Hard crash/restart with both a partially-filled resting order and an
//!     already-filled position preserves reservations, positions, and fill
//!     idempotency with zero accounting drift.
//!  2. Partial fill + cancel + racing overfill keeps terminal status, caps
//!     booked shares at order size, and leaves zero stranded reservation.
//!  3. `SpotPanicGuard` panic transition drains resting opening BUY orders and
//!     blocks new BUY entries while never blocking SELL exits.
//!  4. Per-account `risk.trading_windows` persists across restarts and gates
//!     only new entries inside the configured deny window.

use blitzkrieg_core::engine::DataEvent;
use blitzkrieg_core::model::{
    Fill, FillPolicy, FillStatus, Mode, OrderRequest, OrderStatus, Side, default_account_id,
};
use blitzkrieg_core::risk::RiskConfig;
use blitzkrieg_core::risk::trading_window::{
    AccountTradingWindows, TimeInterval, TradingWindowMode, TradingWindowPolicy,
};
use blitzkrieg_core::service::{Core, CoreConfig};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SEED: Decimal = dec!(100000);

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("bk-chaos-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn join(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().to_string()
}

fn persistent_config(dir: &Path) -> CoreConfig {
    CoreConfig {
        mode: Mode::Dry,
        dry_seed_balance: SEED,
        auto_exits_enabled: false,
        order_log_path: Some(join(dir, "orders.jsonl")),
        position_log_path: Some(join(dir, "positions.jsonl")),
        trade_log_path: Some(join(dir, "trades.jsonl")),
        db_path: Some(dir.join("store.sqlite")),
        risk: RiskConfig {
            max_order_notional: dec!(100000),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn req(side: Side, size: Decimal, price: Decimal, key: &str) -> OrderRequest {
    OrderRequest {
        token_id: "tok".into(),
        condition_id: "cond".into(),
        side,
        mode: FillPolicy::Maker,
        price,
        size,
        internal_key: key.into(),
        strategy: "chaos_test".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: 1,
        account_id: default_account_id(),
    }
}

fn fill(order_id: &str, trade: &str, side: Side, price: Decimal, size: Decimal) -> Fill {
    Fill {
        order_id: order_id.into(),
        trade_id: Some(trade.into()),
        token_id: "tok".into(),
        side,
        price,
        size,
        status: FillStatus::Confirmed,
        ts_ms: 0,
        tx_hash: None,
        maker: Some(true),
        account_id: default_account_id(),
        venue_fee_usd: None,
    }
}

#[test]
fn crash_restart_preserves_resting_order_and_open_positions_with_zero_drift() {
    let dir = tmp_dir("crash-restart");
    let mut c = Core::new(persistent_config(&dir));
    c.set_balance(SEED);

    // Order 1: partially filled (8/20) and still resting on book.
    let (id1, _) = c
        .place_pending(req(Side::Buy, dec!(20), dec!(0.6), "chaos:partial"), 1_000)
        .unwrap();
    c.confirm_live(&id1, 1_000).unwrap();
    c.ingest_fill(fill(&id1, "chaos-t1", Side::Buy, dec!(0.6), dec!(8)), 1_100)
        .unwrap();

    // Order 2: fully filled (10/10) position on a second token.
    let mut req2 = req(Side::Buy, dec!(10), dec!(0.5), "chaos:full");
    req2.token_id = "tok-2".into();
    req2.condition_id = "cond-2".into();
    let (id2, _) = c.place_pending(req2, 1_200).unwrap();
    c.confirm_live(&id2, 1_200).unwrap();
    let mut f2 = fill(&id2, "chaos-t2", Side::Buy, dec!(0.5), dec!(10));
    f2.token_id = "tok-2".into();
    c.ingest_fill(f2.clone(), 1_300).unwrap();

    // Simulate abrupt process crash & restart on the same durable state.
    drop(c);

    let mut c2 = Core::new(persistent_config(&dir));
    c2.set_balance(SEED);
    assert_eq!(c2.restore_orders(), 1, "only resting order is re-adopted");
    assert_eq!(
        c2.restore_positions(),
        Ok(2),
        "both open positions survive restart"
    );
    assert_eq!(
        c2.ledger().reserved(),
        dec!(7.2),
        "12 unfilled shares @ 0.60 stay reserved after restart"
    );

    // Re-delivering both fills after restart must be strict no-ops.
    c2.ingest_fill(fill(&id1, "chaos-t1", Side::Buy, dec!(0.6), dec!(8)), 2_000)
        .unwrap();
    c2.ingest_fill(f2, 2_001).unwrap();

    assert_eq!(c2.ledger().reserved(), dec!(7.2));
    assert!(c2.ledger().is_balanced());
    let audit = c2.run_accounting_audit(2_100);
    assert!(audit.ok, "{}", audit.note);
    assert_eq!(audit.drift_usd, Decimal::ZERO);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn partial_fill_cancel_race_with_overfill_preserves_cash_identity() {
    let mut c = Core::new(CoreConfig {
        mode: Mode::Dry,
        dry_seed_balance: SEED,
        auto_exits_enabled: false,
        risk: RiskConfig {
            max_order_notional: dec!(100000),
            ..Default::default()
        },
        ..Default::default()
    });
    c.set_balance(SEED);

    let (id, _) = c
        .place_pending(req(Side::Buy, dec!(20), dec!(0.5), "chaos:race"), 1_000)
        .unwrap();
    c.confirm_live(&id, 1_000).unwrap();

    // Partial fill of 5 shares, then operator/strategy cancels remaining 15.
    c.ingest_fill(fill(&id, "race-t1", Side::Buy, dec!(0.5), dec!(5)), 1_100)
        .unwrap();
    c.cancel(&id, 1_200).unwrap();
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Cancelled);
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);

    // Racing late venue report over-reports 25 total shares on a 20-share order.
    c.ingest_fill(fill(&id, "race-t2", Side::Buy, dec!(0.5), dec!(25)), 1_300)
        .unwrap();

    let o = c.ome().get(&id).unwrap();
    assert_eq!(
        o.status,
        OrderStatus::Cancelled,
        "terminal Cancelled status must never be revived"
    );
    assert_eq!(
        o.filled_size,
        dec!(20),
        "order filled counter stays capped at the order's own size"
    );
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);
    // R6 unified overfill semantics: both Dry and Live book the full 30-share
    // venue fill fact (5 + 25 @ 0.50 = 15 USD) so cash and positions stay
    // reconciled with venue truth while preserving zero accounting drift.
    assert_eq!(c.ledger().balance(), SEED - dec!(15));
    assert!(c.ledger().is_balanced());

    let audit = c.run_accounting_audit(1_400);
    assert!(audit.ok, "{}", audit.note);
    assert_eq!(audit.drift_usd, Decimal::ZERO);
}

#[test]
fn panic_regime_drains_resting_buys_and_never_blocks_exits() {
    let mut c = Core::new(CoreConfig {
        mode: Mode::Dry,
        dry_seed_balance: SEED,
        auto_exits_enabled: false,
        risk: RiskConfig {
            max_order_notional: dec!(100000),
            ..Default::default()
        },
        ..Default::default()
    });
    c.set_balance(SEED);

    // Seed normal BTC spot price at 100,000.
    c.engine_on_data(
        DataEvent::Spot {
            asset: "BTC".into(),
            price: dec!(100000),
            now_ms: 10_000,
            trade_time: None,
        },
        10_000,
    );

    // Place a resting opening BUY order.
    let (buy_id, _) = c
        .place_pending(
            req(Side::Buy, dec!(10), dec!(0.5), "chaos:panic-buy"),
            10_100,
        )
        .unwrap();
    c.confirm_live(&buy_id, 10_100).unwrap();
    assert_eq!(c.ledger().reserved(), dec!(5));

    // Crash BTC by -7% in 10 seconds to trigger SpotPanicGuard::Panic.
    c.engine_on_data(
        DataEvent::Spot {
            asset: "BTC".into(),
            price: dec!(93000),
            now_ms: 20_000,
            trade_time: None,
        },
        20_000,
    );
    c.tick(20_500).unwrap();

    // Resting opening BUY must be drained cleanly with zero stranded reservation.
    assert_eq!(
        c.ome().get(&buy_id).unwrap().status,
        OrderStatus::Cancelled,
        "panic drain must cancel resting opening BUY orders"
    );
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);

    // SELL exits must remain allowed even during Panic regime.
    let exit_res = c.place_pending(
        req(Side::Sell, dec!(10), dec!(0.4), "chaos:panic-exit"),
        20_600,
    );
    assert!(
        exit_res.is_ok(),
        "SELL exits must never be blocked during panic regime: {exit_res:?}"
    );
    assert!(c.ledger().is_balanced());
}

#[test]
fn trading_window_policy_persists_across_restart_and_gates_entries() {
    let dir = tmp_dir("tw-persist");
    let mut c = Core::new(persistent_config(&dir));
    c.set_balance(SEED);

    let policy = AccountTradingWindows {
        account: Some(TradingWindowPolicy {
            enabled: true,
            mode: TradingWindowMode::Deny,
            tz_offset_min: 480,
            timezone: Some("Asia/Shanghai".into()),
            intervals: vec![TimeInterval {
                start_min: 0,
                end_min: 240,
                weekdays: vec![],
            }],
            label: Some("overnight-deny".into()),
        }),
        groups: vec![],
        strategies: std::collections::BTreeMap::new(),
    };

    c.trading_windows_set_persisting("default", policy.clone())
        .expect("persist trading window");
    drop(c);

    let c2 = Core::new(persistent_config(&dir));
    let restored = c2.trading_windows_get("default");
    assert_eq!(restored, policy, "trading_windows must survive restart");

    // 2026-12-06T18:00:00Z == 2026-12-07 02:00:00 UTC+8 (inside 00:00-04:00 deny).
    let at_0200_cst: i64 = 1_796_580_000_000;
    assert!(
        restored.check_entry("any_strategy", at_0200_cst).is_err(),
        "entries at 02:00 UTC+8 must be denied"
    );
    // 2026-12-06T21:00:00Z == 2026-12-07 05:00:00 UTC+8 (outside 00:00-04:00 deny).
    let at_0500_cst: i64 = 1_796_590_800_000;
    assert!(
        restored.check_entry("any_strategy", at_0500_cst).is_ok(),
        "entries at 05:00 UTC+8 must be allowed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
