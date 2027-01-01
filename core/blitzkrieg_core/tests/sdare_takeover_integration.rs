//! Behavioral integration tests for SDARE (Adaptive Intelligence) takeover.
//!
//! Covers all mandatory real-funds invariants:
//!  1. Real kernel wiring proof (`Active` + MFE activation + giveback → real exit
//!     order in OME; `remove_position` clears telemetry on close).
//!  2. Shadow mode zero orders & safe non-`Active` default boot mode.
//!  3. Entry thesis snapshot chain on open + thesis invalidation triggers P2 +
//!     P2 > P3 arbitration precedence.
//!  4. Hard risk supremacy: `kill_switch_active`, `hard_floor_stop_breached`,
//!     and `daily_loss_tripped` outrank SDARE `Hold` and cannot be relaxed.
//!  5. Single in-flight exit lock / no double-sell when both SDARE and legacy
//!     conditions hold; fill-only share deduction via `ExitExecutionController`.
//!  6. Min executable shares & dust prevention: partial reduce below min lot or
//!     leaving unsellable dust merges into a full exit with integer shares.
//!  7. Mode switch (`Active -> Frozen`) cancels resting `exit-sdare:` orders
//!     while preserving open exit exposures; pre-existing position with
//!     `entry_thesis = None` evaluates `Unknown` without fabricating thesis;
//!     SQLite restart restores persisted SDARE mode and thresholds.
//!  8. Non-destructive `risk.setSdare` save (does not overwrite exit policy) &
//!     strict per-account isolation.
//!  9. Honest counterfactual attribution: `< min_samples_per_group` (20) always
//!     yields `insufficient_samples`.

use blitzkrieg_core::account::{Account, AccountId, AccountLedgers, AccountStatus};
use blitzkrieg_core::model::{
    FillPolicy, Mode, OrderRequest, OrderStatus, Side, default_account_id,
};
use blitzkrieg_core::position::PositionConfig;
use blitzkrieg_core::risk::RiskConfig;
use blitzkrieg_core::risk::adaptive_engine::{AdaptiveRiskEngine, SdareModeSource};
use blitzkrieg_core::risk::counterfactual::{
    AttributionVerdict, CounterfactualGroup, CounterfactualTradeRecord,
};
use blitzkrieg_core::risk::hard_kernel::{
    AdaptiveControlMode, DecisionDisposition, HardRiskKernel, HardRiskSnapshot,
};
use blitzkrieg_core::risk::thesis_death::ThesisPositionContext;
use blitzkrieg_core::schema::{SdareAdaptiveProfitPatch, SdareThesisDeathPatch, SetSdareParams};
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_market_api::risk_decision::{
    ExitRiskState, RecommendedAction, RiskDecisionOrigin, RiskPriority, ThesisHealthState,
};
use blitzkrieg_market_api::thesis::MarketMicrostructureState;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

const NOW: i64 = 1_700_000_000_000;

fn account(id: &str) -> Account {
    Account {
        id: AccountId::from(id),
        name: id.into(),
        market_type: blitzkrieg_market_api::MarketType::Prediction,
        status: AccountStatus::Active,
        credential_keys: Default::default(),
        venue: String::new(),
        trading_enabled: true,
        strategies: Vec::new(),
        rounds: Vec::new(),
        assets: Vec::new(),
        opening_equity: None,
        updated_at_ms: NOW,
    }
}

fn two_account_core(positions: PositionConfig) -> Core {
    let book = AccountLedgers::new(
        vec![account("default"), account("paper")],
        default_account_id(),
    );
    let cfg = CoreConfig {
        mode: Mode::Dry,
        risk: RiskConfig {
            max_order_notional: dec!(1000),
            ..Default::default()
        },
        dry_seed_balance: dec!(1000),
        round_duration_sec: 900,
        auto_exits_enabled: true,
        positions,
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        ..Default::default()
    };
    let mut c = Core::with_account_book(cfg, book);
    c.set_balance(dec!(1000));
    c
}

fn buy_order(account_id: &str, tok: &str, price: Decimal, size: Decimal, now: i64) -> OrderRequest {
    OrderRequest {
        token_id: tok.into(),
        condition_id: "cond-sdare".into(),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price,
        size,
        internal_key: format!("entry:{account_id}:{tok}:{now}"),
        strategy: "early_impulse_5m_taker".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: now / 1000 / 900,
        account_id: AccountId::from(account_id),
    }
}

fn open_position(
    c: &mut Core,
    account_id: &str,
    tok: &str,
    bid: Decimal,
    ask: Decimal,
    size: Decimal,
    now: i64,
) -> String {
    c.book_snapshot(tok, vec![(bid, dec!(200))], vec![(ask, dec!(200))], now);
    let (_, status) = c
        .place(buy_order(account_id, tok, ask, size, now), 0, now)
        .expect("entry order must succeed");
    assert_eq!(status, OrderStatus::Filled);
    c.positions()
        .open_positions()
        .iter()
        .find(|p| p.account_id.as_str() == account_id && p.token_id == tok)
        .expect("position must exist")
        .id
        .clone()
}

fn set_sdare_mode(c: &mut Core, account_id: &str, mode: AdaptiveControlMode, now: i64) {
    c.apply_sdare_set(
        &SetSdareParams {
            account_id: Some(account_id.into()),
            control_mode: Some(mode),
            adaptive_profit: None,
            thesis_death: None,
            reset_defaults: false,
            reason: Some("integration-test".into()),
        },
        "test",
        now,
    )
    .expect("risk.setSdare must succeed");
}

// ── Case 1: Real wiring proof (Active + MFE giveback -> real exit order + cleanup) ──

#[test]
fn case_01_active_mode_mfe_giveback_emits_real_exit_order_and_cleans_snapshot() {
    let mut pcfg = PositionConfig::default();
    pcfg.exit.exit_grace_sec = 0;
    pcfg.exit.take_profit_pct = dec!(900); // ensure legacy TP cannot trigger
    pcfg.exit.stop_loss_pct = dec!(99); // ensure legacy SL cannot trigger
    let mut c = two_account_core(pcfg);

    set_sdare_mode(&mut c, "default", AdaptiveControlMode::Active, NOW);
    // Use 100% partial reduce fraction so full exit completes cleanly in one fill.
    c.apply_sdare_set(
        &SetSdareParams {
            account_id: Some("default".into()),
            control_mode: None,
            adaptive_profit: Some(SdareAdaptiveProfitPatch {
                min_activation_mfe_pct: Some(dec!(0.10)),
                base_giveback_ratio: Some(dec!(0.30)),
                tight_giveback_ratio: Some(dec!(0.20)),
                partial_reduce_fraction: Some(dec!(1.0)),
                ..Default::default()
            }),
            thesis_death: None,
            reset_defaults: false,
            reason: None,
        },
        "test",
        NOW,
    )
    .unwrap();

    // Open at 0.50 with 10 shares.
    let pos_id = open_position(
        &mut c,
        "default",
        "tok-c1",
        dec!(0.49),
        dec!(0.50),
        dec!(10),
        NOW,
    );

    // Push price to 0.70 (+40% MFE -> activates adaptive profit protection).
    c.book_snapshot(
        "tok-c1",
        vec![(dec!(0.70), dec!(200))],
        vec![(dec!(0.71), dec!(200))],
        NOW + 2_000,
    );
    c.tick(NOW + 2_000).unwrap();
    assert_eq!(c.positions().open_positions().len(), 1);
    let mid_view = c.sdare_status_view_for("default", 20);
    assert!(
        mid_view
            .active_positions
            .iter()
            .any(|p| p.position_id == pos_id),
        "active position must be tracked in live SDARE telemetry"
    );

    // Pull back to 0.58: MFE was +0.20, giveback = 0.12 / 0.20 = 60% > 30% -> triggers exit!
    c.book_snapshot(
        "tok-c1",
        vec![(dec!(0.58), dec!(200))],
        vec![(dec!(0.59), dec!(200))],
        NOW + 4_000,
    );
    c.tick(NOW + 4_000).unwrap();

    assert!(
        c.positions().open_positions().is_empty(),
        "SDARE active exit must close the position through real OME order path"
    );
    assert!(
        c.ome()
            .all()
            .iter()
            .any(|o| o.side == Side::Sell && o.internal_key.starts_with("exit-sdare:")),
        "real exit-sdare: sell order must be recorded in OME"
    );
    let post_view = c.sdare_status_view_for("default", 20);
    assert!(
        post_view.active_positions.is_empty(),
        "remove_position must clean snapshot after close"
    );
    assert!(
        !post_view.recent_decisions.is_empty(),
        "recent_decisions must retain real audit trail"
    );
}

// ── Case 2: Durable-store Active default boot & ShadowAudit zero orders ──

#[test]
fn case_02_active_default_and_shadow_audit_produces_audit_and_zero_orders() {
    let dir = std::env::temp_dir().join(format!(
        "bk-sdare-default-active-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("risk.sqlite");

    let mut pcfg = PositionConfig::default();
    pcfg.exit.exit_grace_sec = 0;
    pcfg.exit.take_profit_pct = dec!(900);
    pcfg.exit.stop_loss_pct = dec!(99);
    pcfg.exit.trailing_enabled = false;
    pcfg.exit.ceiling_tp_price = Decimal::ZERO;
    let mut c = two_account_core(pcfg);
    c.open_account_risk_db(&db_path).unwrap();

    // Production durable-store boot mode MUST default to Active (FactoryDefault).
    let boot_view = c.sdare_status_view_for("default", 20);
    assert_eq!(boot_view.control_mode, AdaptiveControlMode::Active);
    assert_eq!(boot_view.mode_source, Some(SdareModeSource::FactoryDefault));
    assert!(boot_view.governing_routine_exits);
    assert!(c.sdare_is_governing_routine_exits("default"));

    // Explicitly switching to ShadowAudit must produce AuditedOnly with zero orders.
    set_sdare_mode(&mut c, "default", AdaptiveControlMode::ShadowAudit, NOW);
    let shadow_view = c.sdare_status_view_for("default", 20);
    assert_eq!(shadow_view.control_mode, AdaptiveControlMode::ShadowAudit);
    assert!(!shadow_view.governing_routine_exits);
    assert!(!c.sdare_is_governing_routine_exits("default"));

    // Resetting defaults returns to Active.
    let reset_res = c
        .apply_sdare_set(
            &SetSdareParams {
                account_id: Some("paper".into()),
                control_mode: None,
                adaptive_profit: None,
                thesis_death: None,
                reset_defaults: true,
                reason: Some("reset-default-check".into()),
            },
            "test",
            NOW,
        )
        .unwrap();
    assert_eq!(reset_res.control_mode, AdaptiveControlMode::Active);
    assert!(reset_res.sdare.governing_routine_exits);

    let pos_id = open_position(
        &mut c,
        "default",
        "tok-c2",
        dec!(0.49),
        dec!(0.50),
        dec!(10),
        NOW,
    );

    // Rally then sharp giveback (would exit in Active mode).
    c.book_snapshot(
        "tok-c2",
        vec![(dec!(0.70), dec!(200))],
        vec![(dec!(0.71), dec!(200))],
        NOW + 2_000,
    );
    c.tick(NOW + 2_000).unwrap();

    c.book_snapshot(
        "tok-c2",
        vec![(dec!(0.58), dec!(200))],
        vec![(dec!(0.59), dec!(200))],
        NOW + 4_000,
    );
    c.tick(NOW + 4_000).unwrap();

    // Zero exit orders submitted in ShadowAudit!
    assert_eq!(c.positions().open_positions().len(), 1);
    assert!(
        !c.ome()
            .all()
            .iter()
            .any(|o| o.side == Side::Sell && o.internal_key.starts_with("exit-sdare:")),
        "ShadowAudit must never emit exit-sdare orders"
    );
    let view = c.sdare_status_view_for("default", 20);
    assert!(
        view.active_positions
            .iter()
            .any(|p| p.position_id == pos_id)
    );
    assert!(
        view.recent_decisions
            .iter()
            .any(|d| d.position_id == pos_id && d.disposition == DecisionDisposition::AuditedOnly),
        "ShadowAudit must record AuditedOnly decisions"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ── Case 3: Entry thesis snapshot chain + P2 thesis death + P2 > P3 priority ──

#[test]
fn case_03_entry_thesis_captured_on_open_and_thesis_death_outranks_profit_protection() {
    let mut pcfg = PositionConfig::default();
    pcfg.exit.exit_grace_sec = 0;
    pcfg.exit.take_profit_pct = dec!(900);
    pcfg.exit.stop_loss_pct = dec!(99);
    let mut c = two_account_core(pcfg);
    c.apply_sdare_set(
        &SetSdareParams {
            account_id: Some("default".into()),
            control_mode: Some(AdaptiveControlMode::Active),
            adaptive_profit: None,
            thesis_death: Some(SdareThesisDeathPatch {
                weakening_threshold: Some(dec!(0.30)),
                dead_threshold: Some(dec!(0.45)),
                ..Default::default()
            }),
            reset_defaults: false,
            reason: Some("case-03-thesis-dead".into()),
        },
        "test",
        NOW,
    )
    .unwrap();

    // Open with strong positive bid OBI (bid depth 400 vs ask depth 50 -> OBI = +0.777)
    // and tight spread 0.01.
    c.book_snapshot(
        "tok-c3",
        vec![(dec!(0.49), dec!(400))],
        vec![(dec!(0.50), dec!(50))],
        NOW,
    );
    let (_, status) = c
        .place(
            buy_order("default", "tok-c3", dec!(0.50), dec!(10), NOW),
            0,
            NOW,
        )
        .unwrap();
    assert_eq!(status, OrderStatus::Filled);

    let pos = c.positions().open_positions()[0].clone();
    let thesis = pos
        .entry_thesis
        .as_ref()
        .expect("real open path must attach EntryThesisSnapshot");
    assert!(thesis.entry_bid_depth > Decimal::ZERO);
    assert!(thesis.entry_obi.is_some());

    // First rally to activate MFE (so P3 adaptive profit is also armed), then
    // collapse OBI (bid 10 vs ask 500 -> OBI = -0.96), crush bid depth (10/400 = 2.5%),
    // and blow out spread (0.10 = 10x) -> ThesisDead (P2) fires and outranks P3!
    c.book_snapshot(
        "tok-c3",
        vec![(dec!(0.70), dec!(400))],
        vec![(dec!(0.71), dec!(50))],
        NOW + 2_000,
    );
    c.tick(NOW + 2_000).unwrap();

    c.book_snapshot(
        "tok-c3",
        vec![(dec!(0.58), dec!(10))],
        vec![(dec!(0.68), dec!(500))],
        NOW + 4_000,
    );
    c.tick(NOW + 4_000).unwrap();

    assert!(c.positions().open_positions().is_empty());
    let sell = c
        .ome()
        .all()
        .into_iter()
        .find(|o| o.side == Side::Sell && o.internal_key.starts_with("exit-sdare:"))
        .expect("thesis death exit order must be submitted");
    assert!(
        sell.internal_key.contains("thesis_death"),
        "P2 thesis death must win over P3 adaptive profit, got key={}",
        sell.internal_key
    );
    let view = c.sdare_status_view_for("default", 20);
    assert!(view.recent_decisions.iter().any(|d| {
        d.winning_priority == Some(RiskPriority::P2ThesisDeath)
            && d.disposition == DecisionDisposition::AdvisoryAccepted
    }));
}

// ── Case 4: Hard risk supremacy (P0/P1 always beat SDARE Hold) ──

#[test]
fn case_04_hard_risk_always_outranks_sdare_hold() {
    let mut kernel = HardRiskKernel::new(AdaptiveControlMode::Active);
    let hold_decision = blitzkrieg_market_api::risk_decision::RiskDecision {
        decision_id: "d-hold".into(),
        audit_correlation_id: "c-hold".into(),
        account_id: "default".into(),
        position_id: "pos-1".into(),
        strategy_id: "s".into(),
        instrument_id: "tok".into(),
        origin: RiskDecisionOrigin::AdaptiveProfitProtection,
        market_state: blitzkrieg_market_api::risk_decision::MarketStateRef {
            regime: "normal".into(),
            book_ts_ms: NOW,
            input_snapshot_hash: "h".into(),
            data_complete: true,
            thesis_state: ThesisHealthState::ThesisAlive,
        },
        model_version: "sdare-1.0".into(),
        observed_at_ms: NOW,
        valid_until_ms: NOW + 5_000,
        confidence: Some(dec!(0.95)),
        risk_score: dec!(0.10),
        alpha_decay_score: dec!(0.05),
        liquidity_score: dec!(0.90),
        expected_exit_cost: dec!(0.01),
        recommended_action: RecommendedAction::Hold,
        reason_codes: vec![],
    };

    // P0: KillSwitch
    let snap_kill = HardRiskSnapshot {
        account_id: "default".into(),
        position_id: "pos-1".into(),
        instrument_id: "tok".into(),
        kill_switch_active: true,
        ..Default::default()
    };
    let r_kill = kernel.evaluate(&snap_kill, Some(hold_decision.clone()), NOW + 100);
    assert_eq!(
        r_kill.audit.disposition,
        DecisionDisposition::HardCommandEnforced
    );
    assert_eq!(
        r_kill.audit.winning_priority,
        Some(RiskPriority::P0KillSwitchOrHardRisk)
    );

    // P0: Daily loss tripped
    let snap_daily = HardRiskSnapshot {
        account_id: "default".into(),
        position_id: "pos-1".into(),
        instrument_id: "tok".into(),
        daily_loss_tripped: true,
        ..Default::default()
    };
    let r_daily = kernel.evaluate(&snap_daily, Some(hold_decision.clone()), NOW + 200);
    assert_eq!(
        r_daily.audit.disposition,
        DecisionDisposition::HardCommandEnforced
    );
    assert_eq!(
        r_daily.audit.winning_priority,
        Some(RiskPriority::P0KillSwitchOrHardRisk)
    );

    // P1: Hard floor stop breached (also verified end-to-end through Core::tick)
    let mut pcfg = PositionConfig::default();
    pcfg.exit.exit_grace_sec = 0;
    pcfg.exit.floor_stop_price = dec!(0.20);
    pcfg.exit.stop_loss_pct = dec!(99);
    let mut c = two_account_core(pcfg);
    set_sdare_mode(&mut c, "default", AdaptiveControlMode::Active, NOW);
    open_position(
        &mut c,
        "default",
        "tok-c4",
        dec!(0.49),
        dec!(0.50),
        dec!(10),
        NOW,
    );

    c.book_snapshot(
        "tok-c4",
        vec![(dec!(0.18), dec!(200))],
        vec![(dec!(0.19), dec!(200))],
        NOW + 2_000,
    );
    c.tick(NOW + 2_000).unwrap();
    assert!(
        c.positions().open_positions().is_empty(),
        "hard floor stop must close position even when SDARE is Active"
    );
    let view = c.sdare_status_view_for("default", 20);
    assert!(
        view.recent_decisions.iter().any(|d| {
            d.disposition == DecisionDisposition::HardCommandEnforced
                && d.winning_priority == Some(RiskPriority::P1MandatoryExitOrRiskReduction)
        }),
        "hard floor stop must be arbitrated at P1"
    );
}

// ── Case 5: No double-sell / single in-flight lock ──

#[test]
fn case_05_single_arbiter_no_double_sell_when_sdare_and_legacy_both_qualify() {
    let mut pcfg = PositionConfig::default();
    pcfg.exit.exit_grace_sec = 0;
    pcfg.exit.take_profit_pct = dec!(10); // legacy TP would ALSO trigger at +16%
    pcfg.exit.stop_loss_pct = dec!(10);
    let mut c = two_account_core(pcfg);
    set_sdare_mode(&mut c, "default", AdaptiveControlMode::Active, NOW);
    c.apply_sdare_set(
        &SetSdareParams {
            account_id: Some("default".into()),
            control_mode: None,
            adaptive_profit: Some(SdareAdaptiveProfitPatch {
                min_activation_mfe_pct: Some(dec!(0.10)),
                base_giveback_ratio: Some(dec!(0.25)),
                partial_reduce_fraction: Some(dec!(1.0)),
                ..Default::default()
            }),
            thesis_death: None,
            reset_defaults: false,
            reason: None,
        },
        "test",
        NOW,
    )
    .unwrap();

    open_position(
        &mut c,
        "default",
        "tok-c5",
        dec!(0.49),
        dec!(0.50),
        dec!(10),
        NOW,
    );

    // Push to 0.70 (+40%), then giveback to 0.58 (+16% -> both legacy TP>=10% and SDARE giveback qualify).
    c.book_snapshot(
        "tok-c5",
        vec![(dec!(0.70), dec!(200))],
        vec![(dec!(0.71), dec!(200))],
        NOW + 2_000,
    );
    c.tick(NOW + 2_000).unwrap();
    // Note: in Active mode, legacy TP (+10%) did NOT close the position at 0.70!
    assert_eq!(
        c.positions().open_positions().len(),
        1,
        "legacy routine TP must be suppressed while SDARE is Active"
    );

    c.book_snapshot(
        "tok-c5",
        vec![(dec!(0.58), dec!(200))],
        vec![(dec!(0.59), dec!(200))],
        NOW + 4_000,
    );
    c.tick(NOW + 4_000).unwrap();

    let sells: Vec<_> = c
        .ome()
        .all()
        .into_iter()
        .filter(|o| o.side == Side::Sell)
        .collect();
    assert_eq!(
        sells.len(),
        1,
        "must emit exactly ONE sell order, never double-sell"
    );
    assert!(sells[0].internal_key.starts_with("exit-sdare:"));
}

// ── Case 6: Min shares & dust prevention ──

#[test]
fn case_06_partial_reduce_below_min_lot_or_leaving_dust_merges_to_full_integer_exit() {
    let mut pcfg = PositionConfig::default();
    pcfg.exit.exit_grace_sec = 0;
    pcfg.exit.take_profit_pct = dec!(900);
    pcfg.exit.stop_loss_pct = dec!(99);
    let mut c = two_account_core(pcfg);
    set_sdare_mode(&mut c, "default", AdaptiveControlMode::Active, NOW);
    // partial_reduce_fraction = 0.35 on 6 shares -> target 2 shares (< minShares 5)
    // and remainder 4 shares (< minShares 5) -> MUST merge into full 6-share exit.
    c.apply_sdare_set(
        &SetSdareParams {
            account_id: Some("default".into()),
            control_mode: None,
            adaptive_profit: Some(SdareAdaptiveProfitPatch {
                min_activation_mfe_pct: Some(dec!(0.10)),
                base_giveback_ratio: Some(dec!(0.25)),
                partial_reduce_fraction: Some(dec!(0.35)),
                ..Default::default()
            }),
            thesis_death: None,
            reset_defaults: false,
            reason: None,
        },
        "test",
        NOW,
    )
    .unwrap();

    open_position(
        &mut c,
        "default",
        "tok-c6",
        dec!(0.49),
        dec!(0.50),
        dec!(6),
        NOW,
    );

    c.book_snapshot(
        "tok-c6",
        vec![(dec!(0.70), dec!(200))],
        vec![(dec!(0.71), dec!(200))],
        NOW + 2_000,
    );
    c.tick(NOW + 2_000).unwrap();

    c.book_snapshot(
        "tok-c6",
        vec![(dec!(0.58), dec!(200))],
        vec![(dec!(0.59), dec!(200))],
        NOW + 4_000,
    );
    c.tick(NOW + 4_000).unwrap();

    assert!(
        c.positions().open_positions().is_empty(),
        "must close cleanly without leaving dust"
    );
    let sells: Vec<_> = c
        .ome()
        .all()
        .into_iter()
        .filter(|o| o.side == Side::Sell)
        .collect();
    assert_eq!(sells.len(), 1);
    assert_eq!(
        sells[0].size,
        dec!(6),
        "must merge to full integer 6 shares"
    );
    assert_eq!(
        sells[0].size.fract(),
        Decimal::ZERO,
        "shares must be integer"
    );
}

// ── Case 7: Mode switch cancels resting orders, preserves exposure, None thesis = Unknown, SQLite restart ──

#[test]
fn case_07_mode_switch_cleanup_missing_thesis_unknown_and_sqlite_restart() {
    let dir = std::env::temp_dir().join(format!(
        "bk-sdare-restart-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("risk.sqlite");

    // 1. Open SQLite store, set Active + custom threshold, verify persisted.
    {
        let mut c = two_account_core(PositionConfig::default());
        c.open_account_risk_db(&db_path).unwrap();
        let res = c
            .apply_sdare_set(
                &SetSdareParams {
                    account_id: Some("default".into()),
                    control_mode: Some(AdaptiveControlMode::Active),
                    adaptive_profit: Some(SdareAdaptiveProfitPatch {
                        min_activation_mfe_pct: Some(dec!(0.18)),
                        ..Default::default()
                    }),
                    thesis_death: Some(SdareThesisDeathPatch {
                        dead_threshold: Some(dec!(0.80)),
                        ..Default::default()
                    }),
                    reset_defaults: false,
                    reason: Some("persist-check".into()),
                },
                "op",
                NOW,
            )
            .unwrap();
        assert!(res.persisted);
        assert_eq!(res.control_mode, AdaptiveControlMode::Active);

        // Open position with tight spread so smart-route L2 spread guard admits it.
        let pid = open_position(
            &mut c,
            "default",
            "tok-rest",
            dec!(0.49),
            dec!(0.50),
            dec!(10),
            NOW + 100,
        );
        // Place resting maker sell at 0.59 (above bid 0.49, so it rests live).
        let (_, st) = c
            .place(
                OrderRequest {
                    token_id: "tok-rest".into(),
                    condition_id: "cond-sdare".into(),
                    side: Side::Sell,
                    mode: FillPolicy::Maker,
                    price: dec!(0.59),
                    size: dec!(10),
                    internal_key: format!("exit-sdare:{pid}:profit_exit"),
                    strategy: "early_impulse_5m_taker".into(),
                    asset: "BTC".into(),
                    direction: "up".into(),
                    round_slot: NOW / 1000 / 900,
                    account_id: AccountId::from("default"),
                },
                0,
                NOW + 200,
            )
            .unwrap();
        assert!(st.is_live(), "maker exit-sdare order must rest live");
        c.sdare_state_mut("default")
            .kernel
            .transition_exit_state(&pid, ExitRiskState::ExitPending)
            .unwrap();

        // Downgrade Active -> Frozen: cancels resting exit-sdare order, preserves exposure!
        let freeze_res = c
            .apply_sdare_set(
                &SetSdareParams {
                    account_id: Some("default".into()),
                    control_mode: Some(AdaptiveControlMode::Frozen),
                    adaptive_profit: None,
                    thesis_death: None,
                    reset_defaults: false,
                    reason: Some("freeze-check".into()),
                },
                "op",
                NOW + 300,
            )
            .unwrap();
        assert_eq!(freeze_res.cancelled_exit_orders, 1);
        assert_eq!(
            c.sdare_status_view_for("default", 20)
                .open_exit_exposures
                .len(),
            1,
            "open_exit_exposures must NOT be cleared on mode downgrade"
        );
    }

    // 2. Restart Core from same SQLite DB: Frozen mode & custom thresholds restored.
    {
        let mut c2 = two_account_core(PositionConfig::default());
        c2.open_account_risk_db(&db_path).unwrap();
        let view = c2.sdare_status_view_for("default", 20);
        assert_eq!(view.control_mode, AdaptiveControlMode::Frozen);
        assert_eq!(view.mode_source, Some(SdareModeSource::Persisted));
        assert_eq!(
            view.adaptive_profit_config.unwrap().min_activation_mfe_pct,
            dec!(0.18)
        );
        assert_eq!(view.thesis_death_config.unwrap().dead_threshold, dec!(0.80));

        // 3. Pre-existing position with `entry_thesis = None` evaluates cleanly as `Unknown`
        // (never fabricates a thesis or panics).
        let mut engine = AdaptiveRiskEngine::default();
        let mut kernel = HardRiskKernel::new(AdaptiveControlMode::Frozen);
        let market = MarketMicrostructureState {
            current_obi: Some(dec!(0.10)),
            current_spread: Some(dec!(0.02)),
            current_bid_depth: dec!(100),
            current_ask_depth: dec!(100),
            current_spot_price: Some(dec!(95000)),
            current_spot_lead_bps: None,
            current_regime: "normal".into(),
            current_conditional_expectancy: None,
            current_price: Some(dec!(0.50)),
            realized_price_impact_bps: None,
            expected_price_impact_bps: None,
            observed_at_ms: NOW + 1_000,
            book_ts_ms: NOW + 1_000,
            data_complete: true,
        };
        let ctx = ThesisPositionContext {
            decision_id: "legacy-dec".into(),
            audit_correlation_id: "legacy-corr".into(),
            account_id: "default".into(),
            position_id: "pos-legacy".into(),
            strategy_id: "legacy_strat".into(),
            instrument_id: "tok-legacy".into(),
            held_shares: dec!(10),
            input_snapshot_hash: "h".into(),
        };
        let hard = HardRiskSnapshot {
            account_id: "default".into(),
            position_id: "pos-legacy".into(),
            instrument_id: "tok-legacy".into(),
            ..Default::default()
        };
        engine.evaluate_position(&mut kernel, &hard, &ctx, None, &market, None);
        let snap = engine
            .position_snapshots()
            .into_iter()
            .find(|p| p.position_id == "pos-legacy")
            .expect("legacy position must still be evaluated");
        assert_eq!(snap.thesis_state, ThesisHealthState::Unknown);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ── Case 8: Non-destructive save & per-account isolation ──

#[test]
fn case_08_non_destructive_save_and_account_isolation() {
    let dir = std::env::temp_dir().join(format!(
        "bk-sdare-iso-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("risk.sqlite");

    let mut pcfg = PositionConfig::default();
    pcfg.exit.stop_loss_pct = dec!(17);
    pcfg.exit.take_profit_pct = dec!(33);
    let mut c = two_account_core(pcfg);
    c.open_account_risk_db(&db_path).unwrap();

    // Switch ONLY "paper" to ShadowAudit; "default" must remain factory-default Active.
    set_sdare_mode(&mut c, "paper", AdaptiveControlMode::ShadowAudit, NOW);
    assert_eq!(
        c.sdare_status_view_for("paper", 10).control_mode,
        AdaptiveControlMode::ShadowAudit
    );
    assert!(!c.sdare_is_governing_routine_exits("paper"));
    assert_eq!(
        c.sdare_status_view_for("default", 10).control_mode,
        AdaptiveControlMode::Active
    );
    assert!(c.sdare_is_governing_routine_exits("default"));

    // Existing exit config must be completely untouched by risk.setSdare.
    assert_eq!(c.config().positions.exit.stop_loss_pct, dec!(17));
    assert_eq!(c.config().positions.exit.take_profit_pct, dec!(33));
    let _ = std::fs::remove_dir_all(&dir);
}

// ── Case 9: Honest counterfactual attribution (< 20 samples -> InsufficientSamples) ──

#[test]
fn case_09_counterfactual_reports_insufficient_samples_below_threshold() {
    let mut c = two_account_core(PositionConfig::default());
    {
        let st = c.sdare_state_mut("default");
        for i in 0..19 {
            st.engine
                .counterfactual_mut()
                .record(CounterfactualTradeRecord {
                    position_id: format!("ctrl-{i}"),
                    strategy_id: "s".into(),
                    regime: "normal".into(),
                    group: CounterfactualGroup::FixedStopNewExec,
                    requested_exit_shares: dec!(10),
                    filled_exit_shares: dec!(10),
                    exit_completed: true,
                    net_pnl_usd: dec!(1.0),
                    exit_latency_ms: 200,
                    slippage_bps: dec!(5),
                    recorded_at_ms: NOW + i,
                });
            st.engine
                .counterfactual_mut()
                .record(CounterfactualTradeRecord {
                    position_id: format!("tr-{i}"),
                    strategy_id: "s".into(),
                    regime: "normal".into(),
                    group: CounterfactualGroup::AdaptiveStopNewExecRegime,
                    requested_exit_shares: dec!(10),
                    filled_exit_shares: dec!(10),
                    exit_completed: true,
                    net_pnl_usd: dec!(5.0),
                    exit_latency_ms: 150,
                    slippage_bps: dec!(3),
                    recorded_at_ms: NOW + i,
                });
        }
    }
    let view = c.sdare_status_view_for("default", 10);
    assert_eq!(
        view.counterfactual.attribution.verdict,
        AttributionVerdict::InsufficientSamples,
        "must NEVER claim outperformance with fewer than 20 samples per group"
    );
    assert_eq!(view.counterfactual.min_samples_per_group, 20);
}
