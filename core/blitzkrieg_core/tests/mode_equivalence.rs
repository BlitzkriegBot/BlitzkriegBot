//! Three-mode equivalence & mode-agnostic kernel verification.
//!
//! Proves that DRY (`live-vps` realistic friction), Backtest (`live-vps`), and
//! simulated LIVE (`ExternalVenue` callbacks) share the exact same kernel
//! decision path, fee schedule, PnL calculation, and accounting-audit
//! invariants, while `Mode::ReadOnly` fails closed with zero execution.

use blitzkrieg_core::model::{
    CoreErrorCode, Fill, FillPolicy, FillStatus, Mode, OrderRequest, Side,
};
use blitzkrieg_core::service::policies::{
    CashAuthority, ExecutionBackendKind, KernelPolicies, PositionDurability,
};
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_core::sim::FillModel;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

fn base_cfg(mode: Mode) -> CoreConfig {
    CoreConfig {
        mode,
        fill_model: FillModel::from_measured_rtt_ms(300),
        dry_seed_balance: dec!(1000),
        auto_exits_enabled: false,
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        ..Default::default()
    }
}

fn mirror_book(core: &mut Core, token: &str, bid: Decimal, ask: Decimal, ts_ms: i64) {
    core.book_snapshot(token, vec![(bid, dec!(100))], vec![(ask, dec!(100))], ts_ms);
}

fn make_order(key: &str, token: &str, side: Side, price: Decimal, size: Decimal) -> OrderRequest {
    OrderRequest {
        token_id: token.to_string(),
        condition_id: "cond-equiv-1".to_string(),
        side,
        mode: FillPolicy::Taker,
        price,
        size,
        internal_key: key.to_string(),
        strategy: "mode_equiv_probe".to_string(),
        asset: "BTC".to_string(),
        direction: "up".to_string(),
        round_slot: 1,
        account_id: blitzkrieg_core::model::default_account_id(),
    }
}

#[test]
fn kernel_policies_compose_cleanly_at_boot_for_all_modes() {
    let dry = KernelPolicies::from_config(&base_cfg(Mode::Dry));
    assert_eq!(dry.execution.backend, ExecutionBackendKind::LocalSimulator);
    assert!(dry.execution.is_local_sim());
    assert!(!dry.execution.is_external_venue());
    assert!(dry.admission.execution_enabled);
    assert!(!dry.admission.enforce_venue_credentials);
    assert!(matches!(
        dry.cash_authority,
        CashAuthority::LocalBook { seed_balance } if seed_balance == dec!(1000)
    ));
    assert_eq!(
        dry.persistence.position_durability,
        PositionDurability::AsyncBuffered
    );
    assert_eq!(dry.persistence.order_id_prefix, "dry");

    let live = KernelPolicies::from_config(&base_cfg(Mode::Live));
    assert_eq!(live.execution.backend, ExecutionBackendKind::ExternalVenue);
    assert!(live.execution.is_external_venue());
    assert!(live.execution.book_venue_overfill);
    assert!(live.execution.require_book_timestamp);
    assert!(live.admission.execution_enabled);
    assert!(live.admission.enforce_venue_credentials);
    assert!(live.admission.enforce_taker_liquidity_preflight);
    assert!(live.cash_authority.is_venue_synced());
    assert_eq!(
        live.persistence.position_durability,
        PositionDurability::SyncAfterFill
    );
    assert_eq!(live.persistence.order_id_prefix, "live");

    let ro = KernelPolicies::from_config(&base_cfg(Mode::ReadOnly));
    assert_eq!(ro.execution.backend, ExecutionBackendKind::RefuseAll);
    assert!(!ro.admission.execution_enabled);
    assert_eq!(ro.persistence.order_id_prefix, "readonly");
}

#[test]
fn three_mode_buy_sell_round_trip_produces_identical_fees_pnl_and_clean_audit() {
    let token = "tok-equiv-btc-up";
    let t0 = 1_700_000_000_000i64;
    let seed = dec!(1000);

    // 1. DRY with realistic live-vps friction (300ms latency + TradeThrough)
    let mut dry = Core::new(base_cfg(Mode::Dry));
    mirror_book(&mut dry, token, dec!(0.54), dec!(0.55), t0);
    dry.place(
        make_order("equiv-buy", token, Side::Buy, dec!(0.55), dec!(10)),
        0,
        t0,
    )
    .expect("dry buy accepted");
    // Advance past live-vps 300ms latency so the inflight taker executes and reports.
    dry.tick(t0 + 500).expect("dry buy tick");
    assert_eq!(dry.positions().open_positions().len(), 1);
    dry.place(
        make_order("equiv-sell", token, Side::Sell, dec!(0.54), dec!(10)),
        0,
        t0 + 1_000,
    )
    .expect("dry sell accepted");
    dry.tick(t0 + 1_500).expect("dry sell tick");
    assert_eq!(dry.positions().open_positions().len(), 0);
    assert_eq!(dry.positions().closed_positions().len(), 1);

    // 2. Backtest (replay core with identical live-vps FillModel)
    let mut bt = Core::new(base_cfg(Mode::Dry));
    mirror_book(&mut bt, token, dec!(0.54), dec!(0.55), t0);
    bt.place(
        make_order("equiv-buy", token, Side::Buy, dec!(0.55), dec!(10)),
        0,
        t0,
    )
    .expect("backtest buy accepted");
    bt.tick(t0 + 500).expect("backtest buy tick");
    bt.place(
        make_order("equiv-sell", token, Side::Sell, dec!(0.54), dec!(10)),
        0,
        t0 + 1_000,
    )
    .expect("backtest sell accepted");
    bt.tick(t0 + 1_500).expect("backtest sell tick");
    assert_eq!(bt.positions().open_positions().len(), 0);
    assert_eq!(bt.positions().closed_positions().len(), 1);

    // 3. Simulated LIVE (ExternalVenue executor with venue-synced cash + fills)
    let mut live = Core::new(base_cfg(Mode::Live));
    live.realign_venue_cash("polymarket", seed);
    mirror_book(&mut live, token, dec!(0.54), dec!(0.55), t0);
    let (buy_id, _) = live
        .place(
            make_order("equiv-buy", token, Side::Buy, dec!(0.55), dec!(10)),
            0,
            t0,
        )
        .expect("live buy accepted");
    live.bind_venue(&buy_id, "v-buy-1".into(), t0 + 100)
        .expect("live buy bound");
    live.ingest_fill(
        Fill {
            order_id: buy_id,
            trade_id: Some("t-buy-1".into()),
            token_id: token.into(),
            side: Side::Buy,
            price: dec!(0.55),
            size: dec!(10),
            status: FillStatus::Confirmed,
            ts_ms: t0 + 300,
            tx_hash: None,
            maker: Some(false),
            account_id: blitzkrieg_core::model::default_account_id(),
            venue_fee_usd: None,
        },
        t0 + 300,
    )
    .expect("live buy fill applied");
    assert_eq!(live.positions().open_positions().len(), 1);

    let (sell_id, _) = live
        .place(
            make_order("equiv-sell", token, Side::Sell, dec!(0.54), dec!(10)),
            0,
            t0 + 1_000,
        )
        .expect("live sell accepted");
    live.bind_venue(&sell_id, "v-sell-1".into(), t0 + 1_100)
        .expect("live sell bound");
    live.ingest_fill(
        Fill {
            order_id: sell_id,
            trade_id: Some("t-sell-1".into()),
            token_id: token.into(),
            side: Side::Sell,
            price: dec!(0.54),
            size: dec!(10),
            status: FillStatus::Confirmed,
            ts_ms: t0 + 1_300,
            tx_hash: None,
            maker: Some(false),
            account_id: blitzkrieg_core::model::default_account_id(),
            venue_fee_usd: None,
        },
        t0 + 1_300,
    )
    .expect("live sell fill applied");
    assert_eq!(live.positions().open_positions().len(), 0);
    assert_eq!(live.positions().closed_positions().len(), 1);

    // Assert 3-way equivalence on every economic & accounting invariant.
    let c_dry = &dry.positions().closed_positions()[0];
    let c_bt = &bt.positions().closed_positions()[0];
    let c_live = &live.positions().closed_positions()[0];

    for (label, c) in [("backtest", c_bt), ("live", c_live)] {
        assert_eq!(c.entry_price, c_dry.entry_price, "{label} entry_price");
        assert_eq!(c.exit_price, c_dry.exit_price, "{label} exit_price");
        assert_eq!(c.shares, c_dry.shares, "{label} shares");
        assert_eq!(c.cost_usd, c_dry.cost_usd, "{label} cost_usd");
        assert_eq!(c.pnl_usd, c_dry.pnl_usd, "{label} pnl_usd");
        assert_eq!(c.net_pnl_usd, c_dry.net_pnl_usd, "{label} net_pnl_usd");
        assert_eq!(
            c.entry_fee_pct, c_dry.entry_fee_pct,
            "{label} entry_fee_pct"
        );
        assert_eq!(c.exit_fee_pct, c_dry.exit_fee_pct, "{label} exit_fee_pct");
    }

    assert_eq!(dry.ledger().balance(), seed + c_dry.net_pnl_usd);
    assert_eq!(bt.ledger().balance(), seed + c_bt.net_pnl_usd);
    assert_eq!(live.ledger().balance(), seed + c_live.net_pnl_usd);
    assert_eq!(dry.ledger().balance(), live.ledger().balance());

    assert!(dry.run_accounting_audit(t0 + 2_000).ok);
    assert!(bt.run_accounting_audit(t0 + 2_000).ok);
    assert!(live.run_accounting_audit(t0 + 2_000).ok);
}

#[test]
fn readonly_mode_refuses_execution_fail_closed() {
    let token = "tok-ro-btc-up";
    let t0 = 1_700_000_000_000i64;
    let mut ro = Core::new(base_cfg(Mode::ReadOnly));
    mirror_book(&mut ro, token, dec!(0.54), dec!(0.55), t0);

    let err = ro
        .place(
            make_order("ro-buy", token, Side::Buy, dec!(0.55), dec!(10)),
            0,
            t0,
        )
        .expect_err("read-only mode must refuse execution");
    assert_eq!(err.code, CoreErrorCode::ReadOnlyNoExecution);
    assert!(ro.positions().open_positions().is_empty());
    assert_eq!(ro.ledger().balance(), dec!(1000));
    assert!(ro.run_accounting_audit(t0 + 1_000).ok);
}
