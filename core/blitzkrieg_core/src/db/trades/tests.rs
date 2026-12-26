use super::*;
use crate::db::test_support::TempDb;
use crate::model::{ExitReason, OrderRole, SignalDirection};
use crate::position::ClosedPosition;
use rust_decimal_macros::dec;

fn log(db: &TempDb, mode: Mode) -> TradeLog {
    TradeLog::new(db.db().clone(), mode)
}

fn close(id: &str, exit_time: i64, net: Decimal) -> TradeRecord {
    let c = ClosedPosition {
        id: id.into(),
        strategy: "spread_arb".into(),
        asset: "BTC".into(),
        direction: SignalDirection::Up,
        token_id: "tok".into(),
        condition_id: "cond".into(),
        entry_price: dec!(0.40),
        exit_price: dec!(0.60),
        shares: dec!(10),
        cost_usd: dec!(4),
        was_maker_entry: true,
        was_maker_exit: false,
        entry_fee_pct: Decimal::ZERO,
        exit_fee_pct: dec!(0.5),
        maker_rebate_usd: Decimal::ZERO,
        pnl_usd: dec!(2),
        pnl_pct: dec!(50),
        net_pnl_usd: net,
        net_pnl_pct: dec!(49.25),
        high_pnl_pct: dec!(52),
        low_pnl_pct: dec!(-3),
        hold_time_sec: 64,
        exit_reason: ExitReason::TakeProfit,
        entered_at_ms: exit_time - 64_000,
        exited_at_ms: exit_time,
        entry_role: OrderRole::Maker,
        exit_role: OrderRole::Taker,
        dust_shares: Decimal::ZERO,
        account_id: crate::model::default_account_id(),
        venue: String::new(),
        source: String::new(),
        original_fallback_price: None,
        price_source: String::new(),
    };
    TradeRecord::from_closed(&c)
}

fn close_for(account: &str, id: &str, exit_time: i64, net: Decimal) -> TradeRecord {
    let mut rec = close(id, exit_time, net);
    rec.account_id = AccountId::from(account);
    // `from_closed` derives gross from net + fees; set it explicitly here so
    // a totals assertion can never pass because of a fee-side coincidence.
    rec.gross_pnl_usd = net;
    rec
}

fn append(l: &TradeLog, rec: &TradeRecord) -> Result<WriteOutcome, StoreError> {
    l.write(|tx| {
        let scope = AccountScope {
            account: &rec.account_id,
        };
        l.append_trade(tx, scope, rec)
    })
}

#[test]
fn append_then_read_roundtrips_every_field() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let rec = close("hft-1", 65_000, dec!(1.97));
    append(&l, &rec).expect("append lands");

    let rows = l
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(10).unwrap(),
        )
        .expect("read back");
    assert_eq!(rows.len(), 1);
    // The payload is stored verbatim, so a whole-value compare is the only
    // honest check that the read face reproduces the write.
    let roundtrip = serde_json::to_value(&rows[0]).unwrap();
    let original = serde_json::to_value(&rec).unwrap();
    assert_eq!(roundtrip, original, "every field survives the carrier");
}

#[test]
fn dry_and_live_books_do_not_mix() {
    // The defect this guards: one database file, two modes. If `mode` were
    // not part of the row address a live panel would render dry rows.
    let db = TempDb::new();
    let dry = log(&db, Mode::Dry);
    let live = log(&db, Mode::Live);
    append(&dry, &close("hft-1", 1_000, dec!(1))).unwrap();
    append(&live, &close("hft-2", 2_000, dec!(2))).unwrap();

    let dry_rows = dry
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(10).unwrap(),
        )
        .unwrap();
    let live_rows = live
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(10).unwrap(),
        )
        .unwrap();
    assert_eq!(dry_rows.len(), 1);
    assert_eq!(live_rows.len(), 1);
    assert_eq!(dry_rows[0].id, "hft-1");
    assert_eq!(live_rows[0].id, "hft-2");

    // Totals are per book too, not a fold over both.
    assert_eq!(
        dry.trade_totals(TradeScope::AllAccounts).unwrap().net_pnl,
        dec!(1)
    );
    assert_eq!(
        live.trade_totals(TradeScope::AllAccounts).unwrap().net_pnl,
        dec!(2)
    );
}

#[test]
fn merge_legs_read_back_bucketable_by_exit_day_and_condition() {
    // The daily dry-vs-backtest export folds the DRY book by
    // (exit day, conditionId): both legs of ONE merged pair must read back
    // in the same day bucket carrying the merge exit reason, a next-day
    // close must land in its own bucket, and none of it may reach the live
    // book that shares the database file.
    const DAY_MS: i64 = 86_400_000;
    let db = TempDb::new();
    let dry = log(&db, Mode::Dry);
    let live = log(&db, Mode::Live);

    let mut leg_a = close("hft-1", DAY_MS + 65_000, dec!(1.92));
    leg_a.condition_id = "cond-merge".into();
    leg_a.exit_reason = "merge".into();
    let mut leg_b = close("hft-2", DAY_MS + 65_003, dec!(-23.18));
    leg_b.condition_id = "cond-merge".into();
    leg_b.exit_reason = "merge".into();
    let mut next_day = close("hft-3", 2 * DAY_MS + 65_000, dec!(0.5));
    next_day.condition_id = "cond-next".into();

    append(&dry, &leg_a).unwrap();
    append(&dry, &leg_b).unwrap();
    append(&dry, &next_day).unwrap();

    let rows = dry
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(u32::MAX).unwrap(),
        )
        .unwrap();
    assert_eq!(rows.len(), 3);

    let mut groups: std::collections::HashMap<(i64, String), Vec<&TradeRecord>> =
        std::collections::HashMap::new();
    for r in &rows {
        groups
            .entry((r.exit_time / DAY_MS, r.condition_id.clone()))
            .or_default()
            .push(r);
    }
    assert_eq!(groups.len(), 2, "two positions across two days");
    let day1 = &groups[&(1, "cond-merge".to_string())];
    assert_eq!(day1.len(), 2, "one merged position = two legs");
    assert!(day1.iter().all(|r| r.exit_reason == "merge"));
    let day2 = &groups[&(2, "cond-next".to_string())];
    assert_eq!(day2.len(), 1);

    let live_rows = live
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(u32::MAX).unwrap(),
        )
        .unwrap();
    assert!(
        live_rows.is_empty(),
        "a dry close must never surface in the live book"
    );
}

#[test]
fn the_same_close_cannot_be_appended_twice() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let rec = close("hft-1", 5_000, dec!(1));
    append(&l, &rec).unwrap();
    let err = append(&l, &rec).expect_err("a duplicate close is refused");
    let text = format!("{err:?}");
    assert!(
        text.contains("already exists"),
        "the refusal must name the collision, got: {text}"
    );
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        1,
        "a refused insert must not have written anything"
    );
}

#[test]
fn a_reissued_id_at_a_new_exit_time_is_a_different_close() {
    // #942: the position book reuses hft-N across restarts, so the same id
    // at a different exit_time is a legitimate second close.
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close("hft-1", 1_000, dec!(1))).unwrap();
    append(&l, &close("hft-1", 2_000, dec!(2)))
        .expect("same id, different close time is a new row");
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        2
    );
}

#[test]
fn scope_mismatch_is_refused_rather_than_written() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let rec = close_for("alpha", "hft-1", 1_000, dec!(1));
    let other = AccountId::from("beta");
    let err = l
        .write(|tx| l.append_trade(tx, AccountScope { account: &other }, &rec))
        .expect_err("writing alpha's close into beta's scope must be refused");
    assert!(format!("{err:?}").contains("scope mismatch"));
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        0
    );
}

#[test]
fn totals_split_wins_losses_flats_and_keep_flats_out_of_the_rate() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(5))).unwrap();
    append(&l, &close_for("alpha", "hft-2", 2_000, dec!(-3))).unwrap();
    append(&l, &close_for("alpha", "hft-3", 3_000, Decimal::ZERO)).unwrap();

    let t = l
        .trade_totals(TradeScope::Account(AccountScope {
            account: &AccountId::from("alpha"),
        }))
        .unwrap();
    assert_eq!(t.total_trades, 3);
    assert_eq!(t.tally.wins, 1);
    assert_eq!(t.tally.losses, 1);
    assert_eq!(t.tally.flats, 1);
    // flats excluded from the denominator (Tally::win_rate, one formula)
    assert_eq!(t.tally.win_rate(), Some(0.5));
    assert_eq!(t.net_pnl, dec!(2));
    assert_eq!(t.gross_pnl, dec!(2));
    assert_eq!(t.best_trade_pnl, Some(dec!(5)));
    assert_eq!(t.worst_trade_pnl, Some(dec!(-3)));
    // Mean hold over ALL closes, not only the decided ones (fork 1).
    assert_eq!(t.avg_hold_time_sec, Some(64.0));
    assert_eq!(t.account.as_ref().map(|a| a.as_str()), Some("alpha"));
}

#[test]
fn an_account_with_no_trades_has_no_fabricated_best_or_rate() {
    // The fork this settles: `fold_into` started best at 0.0, so an account
    // with no trades reported a best of 0.00 — a trade it never made.
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let t = l
        .trade_totals(TradeScope::Account(AccountScope {
            account: &AccountId::from("nobody"),
        }))
        .unwrap();
    assert_eq!(t.total_trades, 0);
    assert_eq!(t.best_trade_pnl, None);
    assert_eq!(t.worst_trade_pnl, None);
    assert_eq!(t.avg_hold_time_sec, None);
    assert_eq!(
        t.tally.win_rate(),
        None,
        "no decided trades = unknown, not 0%"
    );
    assert_eq!(
        t.unverified, None,
        "no unverified closes is a fact, not zero"
    );
    assert_eq!(t.net_pnl, Decimal::ZERO);
}

#[test]
fn fallback_closes_are_counted_in_the_headline_and_broken_out_separately() {
    // R7.1: the unverified slice is a SUBSET of net, never subtracted —
    // subtracting it would make the book look better than it is (L3).
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let mut fallback = close_for("alpha", "hft-1", 1_000, dec!(-10));
    fallback.source = "fallback".into();
    fallback.price_source = "unobserved".into();
    append(&l, &fallback).unwrap();
    append(&l, &close_for("alpha", "hft-2", 2_000, dec!(4))).unwrap();

    let t = l
        .trade_totals(TradeScope::Account(AccountScope {
            account: &AccountId::from("alpha"),
        }))
        .unwrap();
    assert_eq!(
        t.net_pnl,
        dec!(-6),
        "the fallback loss is inside the headline"
    );
    let u = t.unverified.expect("the unverified slice is reported");
    assert_eq!(u.trades, 1);
    assert_eq!(u.net_pnl, dec!(-10));
    // It is a subset: subtracting it gives 4, which is NOT the book's
    // realized PnL and must never be presented as one.
    assert_eq!(t.net_pnl - u.net_pnl, dec!(4));
}

#[test]
fn page_returns_the_newest_window_in_chronological_order() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    for i in 1..=5 {
        append(&l, &close(&format!("hft-{i}"), i * 1_000, dec!(1))).unwrap();
    }
    let page = l
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(2).unwrap(),
        )
        .unwrap();
    // Newest window = hft-5, hft-4; inside the window oldest→newest.
    assert_eq!(
        page.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["hft-4", "hft-5"]
    );
    let next = l
        .load_trades(
            TradeScope::AllAccounts,
            2,
            std::num::NonZeroU32::new(2).unwrap(),
        )
        .unwrap();
    assert_eq!(
        next.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["hft-2", "hft-3"]
    );
    // Past the oldest row is an empty page, NOT an error.
    let past = l
        .load_trades(
            TradeScope::AllAccounts,
            99,
            std::num::NonZeroU32::new(2).unwrap(),
        )
        .unwrap();
    assert!(past.is_empty());
}

#[test]
fn account_scope_pages_only_that_books_rows() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(1))).unwrap();
    append(&l, &close_for("beta", "hft-2", 2_000, dec!(2))).unwrap();
    append(&l, &close_for("alpha", "hft-3", 3_000, dec!(3))).unwrap();

    let alpha = l
        .load_trades(
            TradeScope::Account(AccountScope {
                account: &AccountId::from("alpha"),
            }),
            0,
            std::num::NonZeroU32::new(10).unwrap(),
        )
        .unwrap();
    assert_eq!(
        alpha.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["hft-1", "hft-3"]
    );
}

#[test]
fn retract_removes_exactly_one_row_and_reports_absence() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(1))).unwrap();
    let identity = TradeIdentity {
        id: "hft-1".into(),
        exit_time: 1_000,
    };
    let scope = AccountId::from("alpha");
    l.write(|tx| l.retract_trade(tx, AccountScope { account: &scope }, &identity, 0))
        .expect("first retraction finds the row");
    // Second time: absent is a fact the caller can tell apart from a carrier
    // failure (StoreError::NotFound, not a silent ()).
    let err = l
        .write(|tx| l.retract_trade(tx, AccountScope { account: &scope }, &identity, 0))
        .expect_err("a second retraction has nothing to remove");
    assert!(matches!(err, StoreError::NotFound), "got {err:?}");
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        0
    );
}

#[test]
fn retract_cannot_remove_another_accounts_trade() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(1))).unwrap();
    let beta = AccountId::from("beta");
    let identity = TradeIdentity {
        id: "hft-1".into(),
        exit_time: 1_000,
    };
    let err = l
        .write(|tx| l.retract_trade(tx, AccountScope { account: &beta }, &identity, 0))
        .expect_err("scoped retraction must not reach into another book");
    assert!(matches!(err, StoreError::NotFound));
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        1,
        "alpha's row survives"
    );
}

#[test]
fn amend_moves_net_and_gross_and_leaves_fees_alone() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let mut rec = close_for("alpha", "hft-1", 1_000, dec!(-10));
    rec.fees_usd = dec!(0.5);
    append(&l, &rec).unwrap();

    let scope = AccountId::from("alpha");
    let identity = TradeIdentity {
        id: "hft-1".into(),
        exit_time: 1_000,
    };
    l.write(|tx| {
        l.amend_trade_net_pnl(
            tx,
            AccountScope { account: &scope },
            &identity,
            dec!(-10),
            dec!(7), // venue said the real payout was -3
            9_999,
        )
    })
    .expect("the amendment applies");

    let rows = l
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(5).unwrap(),
        )
        .unwrap();
    assert_eq!(rows[0].net_pnl_usd, dec!(-3));
    assert_eq!(rows[0].gross_pnl_usd, dec!(-3));
    assert_eq!(rows[0].fees_usd, dec!(0.5), "only the payout was estimated");
    // The aggregate leg moved with the payload (they must not disagree).
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts).unwrap().net_pnl,
        dec!(-3)
    );
}

#[test]
fn amend_refuses_when_the_booked_value_moved() {
    // The compare-and-swap that replaces the JSONL match triple: a second
    // amendment against a stale expectation must not compound.
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(-10))).unwrap();
    let scope = AccountId::from("alpha");
    let identity = TradeIdentity {
        id: "hft-1".into(),
        exit_time: 1_000,
    };
    l.write(|tx| {
        l.amend_trade_net_pnl(
            tx,
            AccountScope { account: &scope },
            &identity,
            dec!(-10),
            dec!(7),
            1,
        )
    })
    .unwrap();
    // Second call still believes the booked net is -10.
    let err = l
        .write(|tx| {
            l.amend_trade_net_pnl(
                tx,
                AccountScope { account: &scope },
                &identity,
                dec!(-10),
                dec!(7),
                2,
            )
        })
        .expect_err("a stale expectation is refused");
    let text = format!("{err:?}");
    assert!(
        text.contains("another amendment already moved it"),
        "{text}"
    );
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts).unwrap().net_pnl,
        dec!(-3),
        "the refused amendment wrote nothing"
    );
}

#[test]
fn amend_of_a_missing_row_is_not_found() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let scope = AccountId::from("alpha");
    let identity = TradeIdentity {
        id: "hft-9".into(),
        exit_time: 1,
    };
    let err = l
        .write(|tx| {
            l.amend_trade_net_pnl(
                tx,
                AccountScope { account: &scope },
                &identity,
                dec!(1),
                dec!(1),
                0,
            )
        })
        .expect_err("no row to amend");
    assert!(matches!(err, StoreError::NotFound));
}

#[test]
fn retract_account_archives_what_it_erases_and_spares_other_accounts() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(1))).unwrap();
    append(&l, &close_for("alpha", "hft-2", 2_000, dec!(2))).unwrap();
    append(&l, &close_for("beta", "hft-3", 3_000, dec!(3))).unwrap();

    let alpha = AccountId::from("alpha");
    let receipt = l
        .write(|tx| l.retract_account_trades(tx, AccountScope { account: &alpha }, 42))
        .expect("the wipe reports its receipt");
    assert_eq!(receipt.removed, 2);
    assert_eq!(receipt.at_ms, 42);
    assert!(
        receipt.archived_to.contains("trades_archive"),
        "the receipt must say WHERE the rows went, got {}",
        receipt.archived_to
    );

    // The live book lost alpha's rows and kept beta's.
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        1
    );
    // The archive kept every erased row (issue #1253).
    let archived: i64 = db
        .connection()
        .query_row("SELECT COUNT(*) FROM trades_archive", [], |r| r.get(0))
        .unwrap();
    assert_eq!(archived, 2, "both erased rows are auditable");
    let archived_net: String = db
        .connection()
        .query_row(
            "SELECT net_pnl_usd FROM trades_archive WHERE id = 'hft-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(archived_net, "1", "the archived row keeps its booked value");
}

#[test]
fn retracting_an_account_that_never_traded_is_a_zero_receipt() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let empty = AccountId::from("never-traded");
    let receipt = l
        .write(|tx| l.retract_account_trades(tx, AccountScope { account: &empty }, 7))
        .expect("an empty reset is a success");
    assert_eq!(receipt.removed, 0);
}

#[test]
fn max_id_tail_sees_every_account_and_ignores_non_hft_ids() {
    // #942: it seeds the position counter for the whole book, so it must not
    // be account-scoped, and a non-hft id must not poison it.
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-7", 1_000, dec!(1))).unwrap();
    append(&l, &close_for("beta", "hft-42", 2_000, dec!(1))).unwrap();
    append(&l, &close_for("beta", "manual-99", 3_000, dec!(1))).unwrap();
    assert_eq!(l.max_trade_id_tail().unwrap(), Some(42));

    // A different book has its own memory.
    let live = log(&db, Mode::Live);
    assert_eq!(live.max_trade_id_tail().unwrap(), None);
}

// -- the importer: refusal is the whole point ---------------------------

fn write_jsonl(dir: &std::path::Path, name: &str, records: &[TradeRecord]) -> std::path::PathBuf {
    let path = dir.join(name);
    let mut body = String::new();
    for rec in records {
        body.push_str(&serde_json::to_string(rec).unwrap());
        body.push('\n');
    }
    std::fs::write(&path, body).unwrap();
    path
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "bk-{tag}-{}-{}",
        std::process::id(),
        crate::db::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_clean_jsonl_import_lands_every_row_in_one_transaction() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let recs = vec![
        close_for("alpha", "hft-1", 1_000, dec!(1)),
        close_for("alpha", "hft-2", 2_000, dec!(2)),
        close_for("beta", "hft-3", 3_000, dec!(3)),
    ];
    let dir = temp_dir("import-clean");
    let path = write_jsonl(&dir, "trades.jsonl", &recs);

    let report = l.import_jsonl(&path).expect("clean import succeeds");
    assert_eq!(report.imported, 3);
    assert!(report.refused.is_empty());
    assert!(!report.is_refusal());
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        3
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_colliding_jsonl_import_writes_nothing_and_names_the_collision() {
    // The measured shape of the real data/trades/trades.jsonl: the same
    // (account, id, exit_time) repeated many times. A naive import hits the
    // primary key here, so the operator gets a refusal list, not a partial
    // write.
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let mut recs = Vec::new();
    for _ in 0..6 {
        recs.push(close_for("paper", "hft-1", 1_700_000_003_500, dec!(-0.01)));
    }
    recs.push(close_for("paper", "hft-2", 1_700_000_003_500, dec!(0.01)));
    let dir = temp_dir("import-collide");
    let path = write_jsonl(&dir, "trades.jsonl", &recs);

    let report = l.import_jsonl(&path).expect("a refusal is not an io error");
    assert!(report.is_refusal(), "the collision must be reported");
    assert_eq!(report.imported, 0, "NOT ONE row lands on a collision");
    assert_eq!(
        report.refused.len(),
        5,
        "every duplicate after the first is named"
    );
    let lines = report.refusal_lines();
    assert!(
        lines
            .iter()
            .all(|l| l.contains("duplicate (account, id, exit_time)")),
        "the detail must say what collided: {lines:?}"
    );
    // The decisive assertion: the ledger is untouched.
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reimporting_an_already_imported_file_is_refused_not_silently_skipped() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let recs = vec![close_for("alpha", "hft-1", 1_000, dec!(1))];
    let dir = temp_dir("import-rerun");
    let path = write_jsonl(&dir, "trades.jsonl", &recs);

    assert_eq!(l.import_jsonl(&path).unwrap().imported, 1);
    let second = l.import_jsonl(&path).expect("re-run reports, not errors");
    assert!(second.is_refusal());
    assert_eq!(second.imported, 0);
    assert!(
        second.refused[0]
            .reason
            .contains("already in the dry ledger"),
        "{}",
        second.refused[0].reason
    );
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        1,
        "the ledger still holds exactly one row"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unparseable_line_refuses_the_whole_import() {
    // A half-import is worse than no import: the operator cannot tell which
    // history is missing.
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    let dir = temp_dir("import-broken");
    let path = dir.join("trades.jsonl");
    let good = serde_json::to_string(&close_for("alpha", "hft-1", 1_000, dec!(1))).unwrap();
    std::fs::write(&path, format!("{good}\n{{not json\n")).unwrap();

    let report = l.import_jsonl(&path).unwrap();
    assert!(report.is_refusal());
    assert_eq!(report.imported, 0);
    assert_eq!(report.refused[0].line, 2);
    assert!(report.refused[0].reason.contains("unparseable"));
    assert_eq!(
        l.trade_totals(TradeScope::AllAccounts)
            .unwrap()
            .total_trades,
        0,
        "the parseable line did NOT land on its own"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_writes_a_chronological_node_compatible_file_and_reimports() {
    let db = TempDb::new();
    let l = log(&db, Mode::Dry);
    append(&l, &close_for("alpha", "hft-1", 1_000, dec!(1))).unwrap();
    append(&l, &close_for("alpha", "hft-2", 2_000, dec!(2))).unwrap();
    let dir = temp_dir("export");
    let path = dir.join("export.jsonl");
    let n = l.export_jsonl(&path).expect("export lands");
    assert_eq!(n, 2);

    let body = std::fs::read_to_string(&path).unwrap();
    let mut ids = Vec::new();
    for line in body.lines() {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        // camelCase wire shape, unchanged from the JSONL era
        assert!(v.get("netPnlUsd").is_some(), "Node-compatible shape");
        ids.push(v["id"].as_str().unwrap().to_string());
    }
    assert_eq!(ids, vec!["hft-1", "hft-2"], "chronological, oldest first");

    // And the export is re-importable into a fresh book (round trip).
    let db2 = TempDb::new();
    let l2 = log(&db2, Mode::Dry);
    let report = l2.import_jsonl(&path).unwrap();
    assert_eq!(report.imported, 2);
    assert_eq!(
        l2.trade_totals(TradeScope::AllAccounts).unwrap().net_pnl,
        dec!(3)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mark_fallback_reconciled_persists_to_sqlite_without_mutating_pnl() {
    let db = TempDb::new();
    let l = log(&db, Mode::Live);
    let mut fb_cond = close_for("polysimulator", "hft-10", 1_000, dec!(-8.59));
    fb_cond.condition_id = "cond-a".into();
    fb_cond.token_id = "tok-a".into();
    fb_cond.source = "fallback".into();
    let mut fb_tok = close_for("polysimulator", "hft-11", 2_000, dec!(-3.33));
    fb_tok.condition_id = "cond-b".into();
    fb_tok.token_id = "tok-b".into();
    fb_tok.source = "fallback".into();
    let mut venue_row = close_for("polysimulator", "hft-12", 3_000, dec!(1.20));
    venue_row.condition_id = "cond-a".into();
    venue_row.token_id = "tok-a".into();
    venue_row.source = "venue".into();
    append(&l, &fb_cond).unwrap();
    append(&l, &fb_tok).unwrap();
    append(&l, &venue_row).unwrap();

    let flipped_cond = l
        .mark_fallback_reconciled_by_condition("cond-a", 9_000)
        .unwrap();
    assert_eq!(flipped_cond, 1);
    assert_eq!(
        l.mark_fallback_reconciled_by_condition("cond-a", 9_001)
            .unwrap(),
        0
    );

    let mut tokens = std::collections::HashSet::new();
    tokens.insert("tok-b");
    let flipped_tok = l
        .mark_fallback_reconciled_by_tokens(&tokens, 9_002)
        .unwrap();
    assert_eq!(flipped_tok, 1);

    let rows = l
        .load_trades(
            TradeScope::AllAccounts,
            0,
            std::num::NonZeroU32::new(10).unwrap(),
        )
        .unwrap();
    let by_id: std::collections::HashMap<&str, &TradeRecord> =
        rows.iter().map(|r| (r.id.as_str(), r)).collect();
    assert_eq!(by_id["hft-10"].source, "reconciled");
    assert_eq!(by_id["hft-10"].net_pnl_usd, dec!(-8.59));
    assert_eq!(by_id["hft-11"].source, "reconciled");
    assert_eq!(by_id["hft-12"].source, "venue");
    let u = l
        .trade_totals(TradeScope::AllAccounts)
        .unwrap()
        .unverified
        .expect("reconciled rows keep fallback-estimated prices and stay in unverified");
    assert_eq!(u.trades, 2);
    assert_eq!(u.net_pnl, dec!(-11.92));
}
