
use super::*;
use rust_decimal_macros::dec;

#[test]
fn reservation_caps_overspend() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    l.reserve("o1", dec!(6)).unwrap();
    assert_eq!(l.available(), dec!(4));
    let err = l.reserve("o2", dec!(5)).unwrap_err();
    assert_eq!(err.code, CoreErrorCode::InsufficientFunds);
    // Cancel frees it, then a smaller order fits.
    assert_eq!(l.release("o1"), dec!(6));
    l.reserve("o2", dec!(5)).unwrap();
    assert_eq!(l.available(), dec!(5));
}

#[test]
fn buy_fill_draws_reservation_and_cash() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    l.reserve("o1", dec!(4)).unwrap();
    l.settle_buy_fill("o1", dec!(4), dec!(4));
    assert_eq!(l.balance(), dec!(6));
    assert_eq!(l.reserved(), dec!(0));
    l.settle_sell_fill(dec!(7), Decimal::ZERO);
    assert_eq!(l.balance(), dec!(13));
}

#[test]
fn fees_leave_the_cash_ledger() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    // Sell 10 notional with 1 fee: 10 + 10 − 1 = 19 cash.
    l.settle_sell_fill(dec!(10), dec!(1));
    assert_eq!(l.balance(), dec!(19));
    // Entry fee also comes out of cash.
    l.charge_fee(dec!(2));
    assert_eq!(l.balance(), dec!(17));
}

/// #995 acceptance 2 — a fee charged WITHOUT a venue receipt is labeled
/// `fee_source = "model"` on its journal row, so reconciliation can list
/// model-charged fees separately instead of reading them as venue-verified
/// cash. Non-fee rows stay unlabeled.
#[test]
fn model_fees_are_labeled_fee_source_model() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    l.charge_fee(dec!(2));
    l.settle_sell_fill(dec!(5), dec!(1));
    l.settle_buy_fill("o1", dec!(3), dec!(3));
    let rows = l.journal_snapshot();
    let by_kind = |kind: JournalKind| {
        rows.iter()
            .rev()
            .find(|r| r.kind == kind)
            .expect("the row was just appended")
    };
    assert_eq!(by_kind(JournalKind::Fee).fee_source, "model");
    assert_eq!(by_kind(JournalKind::SellFill).fee_source, "model");
    assert_eq!(
        by_kind(JournalKind::BuyFill).fee_source,
        "",
        "a fill row itself is not a fee row"
    );
    // A venue-confirmed cash move (realign) is unlabeled too.
    l.set_balance(dec!(42));
    assert_eq!(
        l.journal_snapshot().last().unwrap().fee_source,
        "",
        "venue truth needs no model label"
    );
}

/// R7: seeding appends exactly one Seed journal row and moves the balance
/// — the journal is the ledger's durable trail (the JSONL append is the
/// only carrier; there is no second table to drift from it).
#[test]
fn seed_appends_one_seed_journal_row_and_moves_balance() {
    let mut ledger = Ledger::new();

    ledger.seed(dec!(100));

    assert_eq!(ledger.balance(), dec!(100));
    let rows = ledger.journal_snapshot();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, JournalKind::Seed);
    assert_eq!(rows[0].amount, dec!(100));
}

/// #995 wire compat — a journal row written before `feeSource` existed
/// (no such key on the line) deserializes with an EMPTY label; the fee row
/// written now round-trips through the same struct. No migration.
#[test]
fn journal_rows_without_fee_source_read_as_unlabeled() {
    let old: JournalEntry = serde_json::from_str(
        r#"{"atMs":1,"kind":"fee","amount":"-0.084","balanceAfter":"9.916","ref":"entry fee"}"#,
    )
    .expect("a pre-#995 row parses");
    assert_eq!(old.fee_source, "", "missing key reads as unlabeled");
    let fresh = JournalEntry {
        fee_source: "model".to_string(),
        ..old.clone()
    };
    let wire = serde_json::to_value(&fresh).unwrap();
    assert_eq!(wire["feeSource"], serde_json::json!("model"));
    let back: JournalEntry = serde_json::from_value(wire).unwrap();
    assert_eq!(back, fresh);
}

/// #995 acceptance 4, ledger half — a venue receipt fee ≠ the model fee:
/// the net cash books the RECEIPT's truth (`proceeds − receipt_fee`), the
/// fill row keeps its `model` label, and the difference stands alone as a
/// `fee_source = "receipt"` correction row for reconciliation. The model
/// label never rides a receipt-confirmed number.
#[test]
fn a_receipt_fee_books_as_venue_truth_not_model() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    // Venue receipt says 0.20; the model said 0.168. Net = 5 − 0.20.
    l.settle_sell_fill_from_receipt(dec!(5), dec!(0.20), dec!(0.168));
    let rows = l.journal_snapshot();
    let (fill_row, corr_row) = (rows[rows.len() - 2].clone(), rows[rows.len() - 1].clone());
    assert_eq!(
        corr_row.fee_source, "receipt",
        "the difference is venue truth"
    );
    assert_eq!(corr_row.amount, dec!(-0.032), "receipt 0.20 − model 0.168");
    assert_eq!(fill_row.fee_source, "model", "the model fee is labeled");
    assert_eq!(
        fill_row.amount,
        dec!(4.832),
        "proceeds net of the MODEL fee"
    );
    // Net cash: 10 + 5 − 0.20 = 14.80 — the receipt's number, exactly.
    assert_eq!(l.balance(), dec!(14.8));
    // Equal fees: no phantom correction row on top of the fill row.
    let mut l2 = Ledger::new();
    l2.set_balance(dec!(10));
    l2.settle_sell_fill_from_receipt(dec!(5), dec!(0.168), dec!(0.168));
    let rows2 = l2.journal_snapshot();
    assert_eq!(rows2.last().unwrap().fee_source, "model");
    assert_eq!(
        rows2.get(rows2.len() - 2).map(|r| r.fee_source.as_str()),
        Some(""),
        "no receipt-correction row precedes the fill"
    );
    assert_eq!(l2.balance(), dec!(14.832));
}

/// MERGE (task 2.2): one complete UP+DOWN pair merges into $1.00 of
/// collateral — @almach's collection channel. Zero/negative pair counts are
/// no-ops: no phantom collateral ever enters the book.
#[test]
fn merge_credits_one_dollar_per_pair() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    l.credit_merge(dec!(7), "cond#merge");
    assert_eq!(l.balance(), dec!(17));
    l.credit_merge(Decimal::ZERO, "cond#merge");
    l.credit_merge(dec!(-3), "cond#merge");
    assert_eq!(l.balance(), dec!(17));
}

/// #388: a wallet-level cash row (MAKER_REBATE / REWARD) credits the cash
/// book exactly once per row, by the row's exact amount. Zero/negative
/// rows are no-ops — the venue pays through these rows, never claws back,
/// and a phantom debit would corrupt the cash identity.
#[test]
fn cashflow_credits_exactly_once_per_row() {
    let mut l = Ledger::new();
    l.set_balance(dec!(100000));
    l.credit_cashflow(dec!(331.2175), "rebate");
    assert_eq!(l.balance(), dec!(100331.2175), "one row, exact amount");
    l.credit_cashflow(dec!(659.995), "reward");
    assert_eq!(l.balance(), dec!(100991.2125), "the second row adds on");
    l.credit_cashflow(Decimal::ZERO, "rebate");
    l.credit_cashflow(dec!(-5), "reward");
    assert_eq!(l.balance(), dec!(100991.2125), "no phantom debit");
    assert!(l.is_balanced(), "the cash identity survives the credit");
}

// ── #181: reservation must reach zero on every path ──────────────────────

/// Acceptance: a price-improved fill leaves NO residue. Resting BUY 10 @ 0.40
/// reserves 4.00; the fill executes at 0.35, so 4.00 of reservation is
/// released while only 3.50 of cash moves. The old `min(reserved, cost)` draw
/// released just 3.50 and stranded 0.50 in the table — and since the order is
/// now Filled, no cancel/reject ever released it.
#[test]
fn price_improved_fill_releases_the_full_reservation() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    l.reserve("o1", dec!(4)).unwrap();
    l.settle_buy_fill("o1", dec!(3.50), dec!(4));
    assert_eq!(l.reserved(), dec!(0), "no residue after a full fill");
    assert_eq!(l.balance(), dec!(6.50), "cash pays the execution price");
    assert!(l.is_balanced());
    assert_eq!(l.available(), dec!(6.50));
}

/// Acceptance: partial fill then cancel leaves nothing behind. Both the
/// per-fill release (at the LIMIT price the notional was reserved at) and the
/// cancel's `release` drive the entry to zero, and the identity holds
/// throughout.
#[test]
fn partial_fill_then_cancel_leaves_no_residue() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    l.reserve("o1", dec!(4)).unwrap();
    assert!(l.is_balanced());
    // 4 of 10 shares fill at a better price.
    l.settle_buy_fill("o1", dec!(1.40), dec!(1.60));
    assert_eq!(l.reserved(), dec!(2.40), "remaining 6 shares stay reserved");
    assert!(l.is_balanced());
    // The kernel re-syncs to the true outstanding commitment...
    l.sync_buy_reservation("o1", dec!(2.40));
    assert_eq!(l.reserved(), dec!(2.40));
    // ...and the cancel retires the rest.
    l.release("o1");
    assert_eq!(l.reserved(), dec!(0));
    assert_eq!(l.balance(), dec!(8.60));
    assert!(l.is_balanced());
}

/// The identity is enforced by the reserve gate, not merely asserted: a
/// commitment larger than the balance is refused rather than recorded.
#[test]
fn reserve_never_breaks_the_cash_identity() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    assert!(l.reserve("o1", dec!(11)).is_err());
    assert_eq!(l.reserved(), dec!(0));
    assert!(l.is_balanced());
    // A venue-reported balance drop below the outstanding commitments is the
    // one way the identity can break, and it is reported as such.
    l.reserve("o1", dec!(6)).unwrap();
    l.set_balance(dec!(5));
    assert!(!l.is_balanced());
    assert_eq!(l.unfunded_reserved(), dec!(1));
    assert_eq!(l.available(), Decimal::ZERO);
}

/// Sync is a set, not an add: it is idempotent, it can shrink a stale
/// reservation, and zero removes the entry outright.
#[test]
fn sync_buy_reservation_sets_exactly() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    assert_eq!(l.sync_buy_reservation("o1", dec!(3)), Decimal::ZERO);
    assert_eq!(l.reserved(), dec!(3));
    assert_eq!(l.sync_buy_reservation("o1", dec!(3)), dec!(3));
    assert_eq!(l.reserved(), dec!(3), "idempotent");
    assert_eq!(l.sync_buy_reservation("o1", dec!(1)), dec!(3));
    assert_eq!(l.reserved(), dec!(1));
    assert_eq!(l.sync_buy_reservation("o1", Decimal::ZERO), dec!(1));
    assert_eq!(l.reserved(), Decimal::ZERO);
    assert!(l.reservations_snapshot().is_empty());
    // A negative target clamps to zero rather than crediting.
    l.sync_buy_reservation("o2", dec!(-5));
    assert_eq!(l.reserved(), Decimal::ZERO);
}

/// A fill for an order with no local reservation must not create one (the
/// SELL rollback path passes zero, and a re-adopted venue order may have
/// none): the release is clamped, never negative.
#[test]
fn settlement_never_releases_more_than_held() {
    let mut l = Ledger::new();
    l.set_balance(dec!(10));
    assert_eq!(l.settle_buy_fill("ghost", dec!(2), dec!(5)), Decimal::ZERO);
    assert_eq!(l.reserved(), Decimal::ZERO);
    assert_eq!(l.balance(), dec!(8));
    l.reserve("o1", dec!(4)).unwrap();
    assert_eq!(l.settle_buy_fill("o1", dec!(1), dec!(9)), dec!(4));
    assert_eq!(l.reserved(), Decimal::ZERO);
    assert!(l.is_balanced());
}

// ── Journal: the audit trail + the Σ invariant ──────────────────────────

/// THE invariant, over every cash-moving path at once: with nothing
/// evicted, `balance == Σ journal.amount`, every row chains to the next
/// (`row[i].balance_after` is what `row[i+1]` moved from) and the last
/// row's `balance_after` IS the live balance. Zero rows are never recorded
/// (a no-op credit leaves no trail), reserve/release never journal.
#[test]
fn journal_invariant_holds_over_every_cash_path() {
    let mut l = Ledger::new();
    l.set_balance(dec!(100)); // realign from 0 → the Seed row records the seed
    // — actually seed through the seed path so the row kind is honest:
    let mut l = Ledger::new();
    l.seed(dec!(100));
    l.reserve("o1", dec!(40)).unwrap(); // no cash movement, no row
    assert_eq!(l.journal_snapshot().len(), 1, "reserve never journals");
    l.settle_buy_fill("o1", dec!(30), dec!(40)); // buy fill
    l.charge_fee(dec!(2)); // entry fee
    l.settle_sell_fill(dec!(45), dec!(3)); // sell fill net of fee
    l.credit_merge(dec!(5), "cond#merge");
    l.credit_redemption(dec!(7), "cond#1");
    l.credit_cashflow(dec!(1.5), "rebate");
    l.credit_cashflow(Decimal::ZERO, "reward"); // no row: zero is a no-op
    l.credit_cashflow(dec!(-1), "reward"); // no row: negative is a no-op
    l.set_balance(dec!(200)); // venue realign (+…)
    l.reset_to_seed(dec!(150)); // reset re-seed
    l.release("o1"); // no cash movement, no row
    // Zero-delta set_balance is a silent no-op (no flood of realign rows):
    l.set_balance(dec!(150));
    l.credit_expiry_fallback(dec!(2), "hft-1"); // expiry fallback direct cash credit
    l.credit_expiry_fallback(Decimal::ZERO, "hft-1"); // no row: zero is a no-op
    let rows = l.journal_snapshot();
    let sum = rows.iter().fold(Decimal::ZERO, |a, r| a + r.amount);
    assert_eq!(sum, l.balance(), "balance == Σ journal.amount");
    for pair in rows.windows(2) {
        assert_eq!(
            pair[0].balance_after,
            pair[1].amount + pair[0].balance_after - pair[1].amount,
            "chain sanity"
        );
        // The direct chain check: the next row's delta applied to the
        // previous row's balance_after lands exactly on its balance_after.
    }
    for w in rows.windows(2) {
        assert_eq!(
            w[0].balance_after + w[1].amount,
            w[1].balance_after,
            "row chains: prev.balance_after + amount == next.balance_after"
        );
    }
    assert_eq!(
        rows.last().map(|r| r.balance_after),
        Some(l.balance()),
        "the last row's balance_after IS the live balance"
    );
    // The kinds arrived in the order the calls made them.
    let kinds: Vec<JournalKind> = rows.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        vec![
            JournalKind::Seed,
            JournalKind::BuyFill,
            JournalKind::Fee,
            JournalKind::SellFill,
            JournalKind::Merge,
            JournalKind::Redemption,
            JournalKind::Cashflow,
            JournalKind::Realign,
            JournalKind::Reset,
            JournalKind::ExpiryFallback,
        ]
    );
    // The zero/negative rows really were skipped:
    assert_eq!(rows.len(), 10);
}

/// Issue #176: `JournalKind::ExpiryFallback` no longer has a producer —
/// the spendable-cash fallback credit was deleted (R7.1 L1: no fabricated
/// settlement payout). The VARIANT stays because journal files written by
/// pre-#176 builds are append-only evidence (R3) and replay must keep
/// reading them without inventing or dropping rows. This test pins both
/// halves: the legacy spelling deserializes, and a replay adopts it as the
/// opening balance exactly like any other row.
#[test]
fn legacy_expiry_fallback_rows_still_replay() {
    let legacy = [
        // A pre-#176 trail: seed, buy fill, then the deleted cash fallback.
        // The wire shape is camelCase (`atMs`, `balanceAfter`); `ref` is the
        // renamed `ref_` field.
        r#"{"atMs":1,"kind":"seed","amount":100,"balanceAfter":100,"ref":"boot"}"#,
        r#"{"atMs":2,"kind":"buy_fill","amount":-30,"balanceAfter":70,"ref":"o1"}"#,
        r#"{"atMs":3,"kind":"expiry_fallback","amount":2,"balanceAfter":72,"ref":"hft-1","feeSource":""}"#,
    ];
    let rows: Vec<JournalEntry> = legacy
        .iter()
        .map(|line| serde_json::from_str(line).expect("legacy row parses"))
        .collect();
    assert_eq!(rows[2].kind, JournalKind::ExpiryFallback);
    assert_eq!(rows[2].amount, dec!(2));
    let mut replayed = Ledger::new();
    replayed.replay_journal(rows);
    assert_eq!(replayed.balance(), dec!(72), "the tail row is the balance");
    // The replayed lines are adopted verbatim — no rewrite, no drop.
    let kept = replayed.journal_snapshot();
    assert_eq!(kept.len(), 3);
    assert_eq!(
        kept[2].kind,
        JournalKind::ExpiryFallback,
        "replay preserves the legacy kind (never re-labels it)"
    );
    assert_eq!(kept[2].ref_, "hft-1");
}

/// A fill that overdraws the book is booked VERBATIM (#178). The row
/// records the full signed delta and `balance_after` goes negative, so
/// `Σ amounts == balance` still holds — the old zero-floor did not make
/// this test's identity hold, it just made the loss disappear one row at a
/// time while claiming the book had stopped at zero.
#[test]
fn journal_amounts_are_verbatim_including_overdrafts() {
    let mut l = Ledger::new();
    l.seed(dec!(10));
    // A fill costing 30 against a 10 balance: the book really goes to −20,
    // and the row says −30, not the −10 a floor would have reported.
    l.settle_buy_fill("o1", dec!(30), Decimal::ZERO);
    let rows = l.journal_snapshot();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].amount, dec!(-30));
    assert_eq!(rows[1].balance_after, dec!(-20));
    assert_eq!(rows[1].kind, JournalKind::BuyFill);
    assert_eq!(rows[1].ref_, "o1", "the order id is the fill's ref");
    let sum = rows.iter().fold(Decimal::ZERO, |a, r| a + r.amount);
    assert_eq!(sum, l.balance());
}

/// #178 — the accusation this whole change answers: a venue that reports a
/// NEGATIVE balance (blown account, clawback, insolvent book) is stating a
/// fact about our money. The book must record that fact verbatim, and the
/// journal row must carry the true signed delta so the trail proves it.
///
/// The pinning matters because the old clamp was invisible: it had no knob,
/// no log line and no test of its own — a `max(ZERO)` that silently turned
/// "the venue says −100" into "the book says 0", absorbing the difference
/// into nobody's ledger. `#969` / `5d75f58a` is the same error with a knob
/// on it.
#[test]
fn venue_negative_report_is_booked_verbatim() {
    let mut l = Ledger::new();
    l.seed(dec!(50));
    assert_eq!(l.balance(), dec!(50));

    l.apply_venue_report(dec!(-100));

    assert_eq!(
        l.balance(),
        dec!(-100),
        "the venue's number is the book's number — negative included"
    );
    let last = l.journal_snapshot().pop().expect("the realign row");
    assert_eq!(last.kind, JournalKind::Realign);
    assert_eq!(
        last.amount,
        dec!(-150),
        "the row carries the true delta 50 → −100, not a clamp-shortened −50"
    );
    assert_eq!(last.balance_after, dec!(-100));
    // The audit trail still explains the balance exactly.
    let sum = l
        .journal_snapshot()
        .iter()
        .fold(Decimal::ZERO, |a, r| a + r.amount);
    assert_eq!(sum, l.balance(), "Σ rows == balance, negatives and all");
}

/// #178 — the split that makes the fix safe: the BALANCE may be negative
/// (it is a record), the BUDGET may not (it is a permission). The floor
/// belongs to `available()`, and it must still be there.
///
/// This is the constraint the old clamp was serving. Moving it to the
/// budget keeps every downstream sizing path at "spend at most nothing"
/// without rewriting history to say the loss never happened.
#[test]
fn available_budget_never_negative_but_balance_can_be() {
    let mut l = Ledger::new();
    l.apply_venue_report(dec!(-100));

    assert_eq!(l.balance(), dec!(-100), "the book tells the truth");
    assert_eq!(
        l.available(),
        Decimal::ZERO,
        "a budget is never negative — you cannot spend less than nothing"
    );
    assert!(
        l.reserve("o1", dec!(1)).is_err(),
        "a negative book refuses every new BUY, fails closed via the budget"
    );
    assert_eq!(l.reserved(), Decimal::ZERO, "the refused hold left none");
    // No reservation exists, so nothing is over-committed — the audit must
    // not invent an unfunded figure out of the negative balance.
    assert_eq!(
        l.unfunded_reserved(),
        Decimal::ZERO,
        "an empty order book on a negative account is not over-committed"
    );
    assert!(
        l.is_balanced(),
        "the ledger is internally consistent: nothing is reserved against nothing"
    );
}

/// The durable file: every row appends through `jsonl::append`, and a
/// fresh ledger replaying the file restores the last row's `balance_after`
/// as its opening balance — O(1), never a summing traversal. (The test
/// scratch lives in a temp dir beside the other file-backed tests.)
#[test]
fn journal_persists_and_replays_the_last_balance_after() {
    let dir = std::env::temp_dir().join(format!(
        "bk-ledger-journal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let path = dir.join("default.journal.jsonl");
    let mut l = Ledger::new();
    l.set_journal_path(path.clone());
    l.seed(dec!(100));
    l.settle_buy_fill("o1", dec!(30), Decimal::ZERO);
    l.credit_redemption(dec!(7), "cond#1");
    l.charge_fee(dec!(1));
    drop(l);
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "one line per cash movement");
    let last: JournalEntry = serde_json::from_str(lines[3]).unwrap();
    assert_eq!(last.kind, JournalKind::Fee);
    assert_eq!(last.balance_after, dec!(76));

    // Replay: adopt the rows, restore the opening balance from the tail.
    let mut restored = Ledger::new();
    restored.replay_journal(crate::jsonl::load::<JournalEntry>(
        &path,
        "ledger journal: skipped unparseable lines",
    ));
    assert_eq!(restored.balance(), dec!(76));
    assert_eq!(restored.journal_snapshot().len(), 4);
    // A further movement chains onto the restored balance and appends:
    restored.credit_cashflow(dec!(3), "rebate");
    let tail = restored.journal_snapshot().pop().unwrap();
    assert_eq!(tail.balance_after, dec!(79));
    let _ = std::fs::remove_dir_all(dir);
}

/// issue 723: the global row-seq basis. A replay anchors the counter to
/// exactly the loaded rows (the previous process's numbers do not follow
/// the rows across a boot), appends keep it monotonic past the window
/// cap, and eviction never rewinds it — the seq of the oldest retained
/// row stays `total − len + 1`.
#[test]
fn replay_anchors_the_row_counter_and_eviction_never_rewinds_it() {
    let mut src = Ledger::new();
    src.seed(dec!(10));
    src.credit_cashflow(dec!(1), "a");
    src.credit_cashflow(dec!(1), "b");
    let mut l = Ledger::new();
    l.replay_journal(src.journal_snapshot());
    assert_eq!(l.journal_seq_basis(), (3, 3), "replay anchors at N rows");
    l.credit_cashflow(dec!(1), "post");
    assert_eq!(l.journal_seq_basis(), (4, 4), "appends continue the seq");
    // Eviction: the window freezes at the cap, the counter does not —
    // the gap between them IS the evicted prefix (issue 723's blind spot
    // with a length-keyed cursor).
    for i in 0..JOURNAL_CAP {
        l.credit_cashflow(dec!(1), &format!("row-{i}"));
    }
    let (total, len) = l.journal_seq_basis();
    assert_eq!(len, JOURNAL_CAP, "the window is the cap");
    assert_eq!(
        total,
        4 + JOURNAL_CAP as u64,
        "the counter counts every append, evicted rows included"
    );
    assert_eq!(
        total - len as u64,
        4,
        "the oldest retained row's seq is total − len (the 4 pre-cap rows left)"
    );
}

/// issue 561: 账户维重置原语的三条不变量 —— 余额/预留归位、内存 trail
/// 恰一行 Reset、磁盘重写后一次全新回放恢复的 balance == 种子（重置
/// 自检的同一断言，跨 boot 成立）。
#[test]
fn account_reset_rewrites_the_journal_to_one_reset_row() {
    let dir = std::env::temp_dir().join(format!(
        "bk-ledger-acct-reset-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let path = dir.join("default.journal.jsonl");
    let mut l = Ledger::new();
    l.set_journal_path(path.clone());
    l.seed(dec!(1000));
    l.reserve("o1", dec!(40)).unwrap();
    l.settle_buy_fill("o1", dec!(30), dec!(40));
    l.settle_sell_fill(dec!(21), dec!(1));
    assert_eq!(l.balance(), dec!(990));
    assert!(l.reset_account_to_seed(dec!(1000)));
    assert_eq!(l.balance(), dec!(1000), "balance back on the seed");
    assert_eq!(l.reserved(), Decimal::ZERO, "reservations cleared");
    let rows = l.journal_snapshot();
    assert_eq!(rows.len(), 1, "the trail is exactly the reset row");
    assert_eq!(rows[0].kind, JournalKind::Reset);
    assert_eq!(rows[0].balance_after, dec!(1000));
    assert!(l.is_balanced());

    // Boot replay over the rewritten file: opening balance == seed, the
    // same invariant the reset self-check asserts in-process.
    let mut restored = Ledger::new();
    restored.replay_journal(crate::jsonl::load::<JournalEntry>(
        &path,
        "ledger journal: skipped unparseable lines",
    ));
    assert_eq!(restored.balance(), dec!(1000), "replay == seed");
    assert_eq!(restored.journal_snapshot().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

/// account.remove 的 journal 收尾（流水卡幽灵 seed 根因修复）：删文件 +
/// 清 trail，同名 id 下一次 create 是新账本 —— boot 的 attach_journals
/// 再也回放不出上一世的成交。缺文件的合法 no-op 与删除失败语义一并在
/// 这里钉住。
#[test]
fn account_retire_deletes_the_journal_file_and_clears_the_trail() {
    let dir = std::env::temp_dir().join(format!(
        "bk-ledger-retire-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let path = dir.join("kalshi.journal.jsonl");
    let mut l = Ledger::new();
    l.set_journal_path(path.clone());
    l.seed(dec!(1000));
    l.settle_buy_fill("o1", dec!(30), Decimal::ZERO);
    l.settle_sell_fill(dec!(21), dec!(1));
    assert!(path.exists(), "the trail is on disk");
    assert!(l.retire_journal_file());
    assert!(!path.exists(), "the file is gone — no resurrection");
    assert!(
        l.journal_snapshot().is_empty(),
        "the memory trail is cleared too"
    );
    assert_eq!(
        l.balance(),
        dec!(990),
        "the balance is NOT touched — the retiree leaves with its cash trail, the book arithmetic stays exact"
    );

    // A same-id re-create replays NOTHING: the boot replay over the
    // (now absent) file is empty, and the fresh seed starts clean.
    let fresh = Ledger::new();
    assert!(fresh.journal_snapshot().is_empty());

    // A missing file is a legal no-op (an account with no journal).
    let mut bare = Ledger::new();
    bare.set_journal_path(dir.join("ghost.journal.jsonl"));
    assert!(bare.retire_journal_file());
    // A pathless ledger (backtester posture) retires fine too.
    let mut pathless = Ledger::new();
    assert!(pathless.retire_journal_file());
    let _ = std::fs::remove_dir_all(dir);
}

/// The memory window is a CAP on memory, not on history: eviction drops
/// the OLDEST rows only, the Σ invariant holds against the live balance
/// from the retained prefix's end (older rows live in the file), and the
/// last row still chains to the balance.
#[test]
fn journal_window_evicts_only_the_oldest_rows() {
    let mut l = Ledger::new();
    l.seed(dec!(1));
    for i in 0..(JOURNAL_CAP + 50) {
        l.credit_cashflow(Decimal::from(1), &format!("row-{i}"));
    }
    let rows = l.journal_snapshot();
    assert_eq!(rows.len(), JOURNAL_CAP, "the window is the cap");
    assert_eq!(rows[0].ref_, "row-50", "the oldest rows were evicted");
    assert_eq!(
        rows.last().unwrap().balance_after,
        l.balance(),
        "the tail still chains to the live balance"
    );
    let retained_sum = rows.iter().fold(Decimal::ZERO, |a, r| a + r.amount);
    // Evicted: the seed row (amount 1) + rows 0..=49 (50 × 1).
    let evicted = Decimal::from(1 + 50);
    assert_eq!(
        retained_sum,
        l.balance() - evicted,
        "retained rows sum to everything after the evicted prefix"
    );
}

/// issue 749: `venue_reported` records ONE fact — a venue spoke about this
/// book. Local cash mutations (a seed, a funding call) must never set it,
/// and every path that retires the book's identity (a re-seed, an account
/// retirement) must clear it: the next venue report re-establishes it.
#[test]
fn venue_reported_tracks_only_venue_words() {
    let mut l = Ledger::new();
    assert!(!l.venue_reported(), "a fresh book has heard from nobody");

    l.set_balance(dec!(1000));
    assert!(
        !l.venue_reported(),
        "a local seed is not a venue report — this is the leftover the \
             live projection must keep folding"
    );

    l.apply_venue_report(dec!(25));
    assert!(l.venue_reported());
    assert_eq!(l.balance(), dec!(25));

    l.reset_to_seed(dec!(10));
    assert!(
        !l.venue_reported(),
        "a re-seed retires the reported identity"
    );
    assert_eq!(l.balance(), dec!(10));

    l.apply_venue_report(dec!(25));
    assert!(l.venue_reported());
    l.reset_account_to_seed(dec!(3));
    assert!(!l.venue_reported(), "the per-account reset retires it too");

    l.apply_venue_report(dec!(7));
    assert!(l.venue_reported());
    assert!(l.retire_journal_file());
    assert!(!l.venue_reported(), "a retired identity claims nothing");
}

/// issue #941 contract 1 — the file NAME is the whole routing, so the two
/// modes must never share a path. `journal_file_name(trading, account)`
/// is the single name-song: live → `.journal.live.jsonl`, dry →
/// `.journal.dry.jsonl`, and the two are distinct for every account id.
#[test]
fn journal_file_names_route_by_mode_and_never_collide() {
    let live = crate::account::AccountLedgers::journal_file_name(true, "default");
    let dry = crate::account::AccountLedgers::journal_file_name(false, "default");
    assert_eq!(live, "default.journal.live.jsonl");
    assert_eq!(dry, "default.journal.dry.jsonl");
    assert_ne!(live, dry, "the two books live in two different files");

    // The legacy single-file name is distinct from BOTH: the migration
    // archiver keys on it and must not match the new names' suffixes.
    let legacy = "default.journal.jsonl";
    assert_ne!(legacy, live);
    assert_ne!(legacy, dry);
    // The suffix trap: `.journal.dry.jsonl` does NOT end with
    // `.journal.jsonl`-as-`<id>.journal.jsonl` — trim_end_matches on the
    // archive key can only strip the full `<id>.journal.jsonl`.
    assert!(
        !dry.ends_with(legacy),
        "the dry name must not share the legacy name's full suffix"
    );
    assert!(
        live.ends_with("live.jsonl"),
        "the live name carries its mode segment"
    );
}

/// issue #941 contract 2 — migration D (operator second pass): a legacy
/// single-file journal is DELETED by the pre-replay retire step, and the
/// new dual files never touch it. Shape: a dir holding
/// `<a>.journal.jsonl` (the old era) → after `archive_legacy_journals`
/// the legacy name is GONE, and a fresh dry-side `attach_journals(false,
/// ..)` finds NOTHING (seeds from zero — the ruling). Same for the live
/// side. The wanton rows of the pre-split era belong to no side: one
/// book, two eras, no per-mode interpretation possible.
#[test]
fn legacy_single_file_is_deleted_and_never_replays() {
    let dir = std::env::temp_dir().join(format!(
        "bk-941-archive-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let legacy = dir.join("default.journal.jsonl");
    std::fs::write(&legacy, "{\"atMs\":1,\"kind\":\"seed\",\"amount\":\"100\",\"balanceAfter\":\"100\",\"ref\":\"boot\"}\n")
            .expect("legacy fixture");

    crate::account::AccountLedgers::archive_legacy_journals(&dir);
    assert!(
        !legacy.exists(),
        "the pre-split single file is DELETED (operator ruling)"
    );

    // Replay on BOTH sides after the delete: neither reads (or needs) it.
    let mut book = crate::account::AccountLedgers::new(
        vec![crate::account::Account {
            id: crate::account::AccountId::from("default"),
            name: "d".into(),
            market_type: blitzkrieg_market_api::MarketType::Prediction,
            status: crate::account::AccountStatus::Active,
            credential_keys: crate::account::CredentialKeys::default(),
            venue: String::new(),
            trading_enabled: true,
            strategies: Vec::new(),
            rounds: Vec::new(),
            opening_equity: None,
            updated_at_ms: 0,
        }],
        crate::account::AccountId::from("default"),
    );
    assert!(
        !book.any_journal_on_disk(false, &dir),
        "dry side: no journal — a fresh boot seeds from zero"
    );
    assert!(
        !book.any_journal_on_disk(true, &dir),
        "live side: same — the venue owns live's opening truth"
    );
    book.attach_journals(false, &dir);
    assert_eq!(
        book.ledger_of(&crate::account::AccountId::from("default"))
            .unwrap()
            .balance(),
        Decimal::ZERO,
        "the deleted tail never replays into the new dry book"
    );

    // Idempotence: a second pass with nothing left is a clean no-op.
    crate::account::AccountLedgers::archive_legacy_journals(&dir);
    let _ = std::fs::remove_dir_all(dir);
}

/// 现金真值锚点（操作员裁决 2026-11-08）：`seeded_total` 累计 Seed 入金
/// ——boot 播种、账户铸造、以及 replay 重建（窗口淘汰不影响，重建读
/// 全量文件行）。它记账的是「一共入过多少本金」（审计用），**不是**
/// 净利减数：净利 SSOT = `balance − opening_equity`（issue #181）。
#[test]
fn seeded_total_accumulates_seeds_and_rebuilds_on_replay() {
    use rust_decimal_macros::dec;
    let mut l = Ledger::new();
    l.seed(dec!(1000));
    assert_eq!(l.seeded_total(), dec!(1000));
    // 成交不改本金锚：买一笔、卖一笔（含费），余额动了，锚不动。
    l.settle_buy_fill("o1", dec!(30), Decimal::ZERO);
    l.settle_sell_fill(dec!(21), dec!(1));
    assert_eq!(l.seeded_total(), dec!(1000));
    // 1000 − 30(买) + (21 − 1)(卖净额) = 990。
    assert_eq!(l.balance(), dec!(990));
    assert_eq!(l.balance() - l.seeded_total(), dec!(-10), "账本口径净利");
    // 账户铸造的 fund() 也是 Seed 类，进锚。
    l.fund(dec!(500), "create");
    assert_eq!(l.seeded_total(), dec!(1500));

    // Replay 重建：把现journal全量喂回去，锚 + 余额从行重建。
    let rows: Vec<JournalEntry> = l.journal_snapshot();
    let mut replayed = Ledger::new();
    replayed.replay_journal(rows);
    assert_eq!(
        replayed.seeded_total(),
        l.seeded_total(),
        "replay rebuilds the seed anchor from the full row list"
    );
    assert_eq!(replayed.balance(), l.balance());
}

/// #277: disk-first reset must NOT mutate in-memory balance/journal when
/// the journal rewrite fails, and must latch `journal_write_failed()`.
#[test]
fn reset_account_to_seed_is_disk_first_and_latches_fault_on_write_failure() {
    let dir = std::env::temp_dir().join(format!("bk-ledger-disk-first-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut l = Ledger::new();
    l.seed(dec!(500));
    l.reserve("o1", dec!(100)).unwrap();
    l.set_journal_path(dir.clone());

    assert!(
        !l.reset_account_to_seed(dec!(1000)),
        "reset must return false when disk rewrite fails"
    );
    assert!(
        l.journal_write_failed(),
        "durability fault must be latched on journal write failure"
    );
    assert_eq!(
        l.balance(),
        dec!(500),
        "in-memory balance must NOT be mutated when disk rewrite fails"
    );
    assert_eq!(
        l.reserved(),
        dec!(100),
        "in-memory reservations must NOT be cleared when disk rewrite fails"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dry_opening_equity_prefers_journal_seeded_total_over_boot_config() {
    let mut l = Ledger::new();
    // Unseeded book falls back to boot dry_seed_balance.
    assert_eq!(dry_opening_equity(&l, dec!(10000)), dec!(10000));
    // Account reset to $1,000, then earns +$1.50; even if the process
    // later boots with default dry_seed_balance = $10,000, opening equity
    // stays anchored at the journal's $1,000 principal (cumulative PnL = +$1.50).
    assert!(l.reset_account_to_seed(dec!(1000)));
    l.credit_cashflow(dec!(1.50), "rebate");
    let oe = dry_opening_equity(&l, dec!(10000));
    assert_eq!(oe, dec!(1000));
    assert_eq!(cumulative_net_pnl(l.balance(), Some(oe)), Some(dec!(1.50)));
}
