//! End-to-end tests for the single-source-of-truth risk profile, true
//! per-account isolation, atomic `risk.setProfile`, and SQLite restart parity.

use blitzkrieg_core::account::{Account, AccountId, AccountLedgers, AccountStatus};
use blitzkrieg_core::model::{FillPolicy, Mode, OrderRequest, Side, default_account_id};
use blitzkrieg_core::schema::{SetExitParams, SetRiskProfileParams, SetSystemicLimitsParams};
use blitzkrieg_core::service::{Core, CoreConfig};
use rust_decimal_macros::dec;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("bk-risk-ssot-{label}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create tempdir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_account(id: &str, venue: &str) -> Account {
    Account {
        id: AccountId::from(id),
        name: id.to_string(),
        market_type: blitzkrieg_market_api::MarketType::Prediction,
        status: AccountStatus::Active,
        credential_keys: Default::default(),
        venue: venue.to_string(),
        trading_enabled: true,
        strategies: Vec::new(),
        rounds: Vec::new(),
        assets: Vec::new(),
        opening_equity: None,
        updated_at_ms: 1_000,
    }
}

fn two_account_core(db_path: PathBuf) -> Core {
    let book = AccountLedgers::new(
        vec![
            make_account("default", ""),
            make_account("acct_b", "polymarket"),
        ],
        default_account_id(),
    );
    let cfg = CoreConfig {
        mode: Mode::Dry,
        db_path: Some(db_path),
        dry_seed_balance: dec!(1000),
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        ..Default::default()
    };
    let mut core = Core::with_account_book(cfg, book);
    core.set_balance(dec!(1000));
    core
}

#[test]
fn per_account_daily_loss_and_per_asset_cap_are_strictly_isolated() {
    let tmp = TempDir::new("isolation");
    let db = tmp.path().join("store.sqlite");
    let mut core = two_account_core(db);

    let default_id = default_account_id().to_string();
    core.apply_systemic_limits(
        &SetSystemicLimitsParams {
            account_id: Some(default_id.clone()),
            max_daily_drawdown_usd: Some(dec!(80)),
            max_positions_per_asset: Some(2),
            ..Default::default()
        },
        "test",
        1_000,
    )
    .expect("apply default limits");

    core.apply_systemic_limits(
        &SetSystemicLimitsParams {
            account_id: Some("acct_b".to_string()),
            max_daily_drawdown_usd: Some(dec!(25)),
            max_positions_per_asset: Some(4),
            ..Default::default()
        },
        "test",
        1_001,
    )
    .expect("apply acct_b limits");

    assert_eq!(
        core.config().positions.max_daily_loss_usd_for(&default_id),
        dec!(80)
    );
    assert_eq!(
        core.config().positions.max_daily_loss_usd_for("acct_b"),
        dec!(25)
    );
    assert_eq!(
        core.config()
            .positions
            .max_positions_per_asset_for(&default_id),
        2
    );
    assert_eq!(
        core.config()
            .positions
            .max_positions_per_asset_for("acct_b"),
        4
    );

    // Changing maxPositions must not clobber max_positions_per_asset.
    core.apply_systemic_limits(
        &SetSystemicLimitsParams {
            account_id: Some("acct_b".to_string()),
            max_positions: Some(12),
            ..Default::default()
        },
        "test",
        1_002,
    )
    .expect("apply acct_b max_positions");
    assert_eq!(
        core.config()
            .positions
            .max_positions_per_asset_for("acct_b"),
        4
    );
}

#[test]
fn risk_set_profile_is_atomic_and_survives_restart_without_default_100_shadow() {
    let tmp = TempDir::new("atomic-restart");
    let db = tmp.path().join("store.sqlite");
    let default_id = default_account_id().to_string();

    let mut core = two_account_core(db.clone());

    // Invalid exit field must refuse the entire request without mutating systemic.
    let bad = core.apply_risk_profile(
        &SetRiskProfileParams {
            account_id: Some(default_id.clone()),
            systemic: Some(SetSystemicLimitsParams {
                max_order_notional_usd: Some(dec!(333)),
                ..Default::default()
            }),
            exit: Some(SetExitParams {
                stop_loss_pct: Some(dec!(-0.1)),
                ..Default::default()
            }),
            policy: None,
            reason: Some("atomicity test".into()),
        },
        "test",
        2_000,
    );
    assert!(
        bad.is_err(),
        "invalid exit field must refuse whole profile write"
    );
    assert_eq!(
        core.effective_risk_profile(&default_id)
            .per_order_cap_usd
            .value,
        "0",
        "rejected atomic profile write must leave unlimited default intact"
    );

    // Valid atomic update persists systemic + exit + policy and clears ghost max_budget_usd.
    let upd = core
        .apply_risk_profile(
            &SetRiskProfileParams {
                account_id: Some(default_id.clone()),
                systemic: Some(SetSystemicLimitsParams {
                    max_order_notional_usd: Some(dec!(250)),
                    max_daily_drawdown_usd: Some(dec!(55)),
                    max_positions_per_asset: Some(3),
                    bulkhead_enabled: Some(false),
                    ..Default::default()
                }),
                exit: Some(SetExitParams {
                    stop_loss_pct: Some(dec!(0.15)),
                    ..Default::default()
                }),
                policy: Some(blitzkrieg_core::schema::SetRiskProfilePolicyParams {
                    min_budget_usd: Some(dec!(5)),
                    min_equity_usd: Some(dec!(20)),
                    rules: Some(Vec::new()),
                }),
                reason: Some("ssot save".into()),
            },
            "test",
            2_001,
        )
        .expect("valid atomic profile write must succeed");
    assert!(upd.persisted);
    assert_eq!(upd.persistence, "store");
    assert_eq!(upd.profile.per_order_cap_usd.value, "250");
    assert_eq!(upd.profile.per_order_cap_usd.source, "sqlite");
    assert_eq!(upd.profile.max_daily_loss_usd.value, "55");
    assert_eq!(upd.profile.max_positions_per_asset.value, "3");
    assert!(!upd.profile.bulkhead.enabled);

    drop(core);

    // Reboot a fresh Core with default RiskConfig (max_order_notional = 0, explicit = false).
    let mut restarted = two_account_core(db);
    let prof = restarted.effective_risk_profile(&default_id);
    assert_eq!(prof.per_order_cap_usd.value, "250");
    assert_eq!(prof.max_daily_loss_usd.value, "55");
    assert_eq!(prof.max_positions_per_asset.value, "3");

    // Verify RiskGate and live Core::place admit a $200 BUY order under the restored $250 cap.
    let now = 1_000_000_000_000i64;
    restarted.book_snapshot(
        "tok-ssot",
        vec![(dec!(0.49), dec!(1000))],
        vec![(dec!(0.50), dec!(1000))],
        now,
    );
    let req = OrderRequest {
        token_id: "tok-ssot".into(),
        condition_id: "cond-ssot".into(),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price: dec!(0.50),
        size: dec!(400),
        internal_key: "ssot-200-buy".into(),
        strategy: "ssot_test".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: now / 1000 / 900,
        account_id: default_account_id(),
    };
    let (_oid, _status) = restarted
        .place(req, 0, now)
        .expect("$200 order must be admitted after SQLite restart with $250 cap");
}

#[test]
fn unconfigured_core_has_no_default_100_per_order_cap() {
    let tmp = TempDir::new("no-default-100");
    let db = tmp.path().join("store.sqlite");
    let default_id = default_account_id().to_string();
    let mut core = two_account_core(db);

    let prof = core.effective_risk_profile(&default_id);
    assert_eq!(prof.per_order_cap_usd.value, "0");
    assert_eq!(prof.per_order_cap_usd.source, "default");
    assert!(prof.per_order_cap_usd.note.is_none());

    let now = 1_000_000_000_000i64;
    core.book_snapshot(
        "tok-uncapped",
        vec![(dec!(0.49), dec!(1000))],
        vec![(dec!(0.50), dec!(1000))],
        now,
    );
    let req = OrderRequest {
        token_id: "tok-uncapped".into(),
        condition_id: "cond-uncapped".into(),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price: dec!(0.50),
        size: dec!(400),
        internal_key: "uncapped-200-buy".into(),
        strategy: "ssot_test".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: now / 1000 / 900,
        account_id: default_account_id(),
    };
    core.place(req, 0, now)
        .expect("$200 order must pass out of the box with no $100 factory cap");
}
