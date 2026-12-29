#![cfg(test)]
//! P-1.2: the dry matcher honours the configured [`crate::sim::FillModel`]. The
//! default is the identity (existing tests cover it); these pin down the opt-in
//! deviations and the maker-only nature of the latency/probability gates.

use super::*;
use crate::risk::RiskConfig;
use crate::sim::FillModel;
use rust_decimal_macros::dec;

fn core_with(model: FillModel) -> Core {
    Core::new(CoreConfig {
        mode: Mode::Dry,
        risk: RiskConfig {
            max_order_notional: dec!(100),
            ..Default::default()
        },
        dry_seed_balance: dec!(1000),
        auto_exits_enabled: false,
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        fill_model: model,
        ..Default::default()
    })
}

fn buy(mode: FillPolicy, price: Decimal, size: Decimal) -> OrderRequest {
    OrderRequest {
        token_id: "tok".into(),
        condition_id: "cond".into(),
        side: Side::Buy,
        mode,
        price,
        size,
        internal_key: "k1".into(),
        strategy: "spread_arb".into(),
        asset: "BTC".into(),
        direction: "up".into(),
        round_slot: 1,
        account_id: crate::model::default_account_id(),
    }
}

#[test]
fn default_model_fills_a_crossing_maker_at_its_own_limit() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    c.book_snapshot(
        "tok",
        vec![(dec!(0.39), dec!(100))],
        vec![(dec!(0.40), dec!(100))],
        1_100,
    );
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Filled);
    let pos = &c.positions().open_positions()[0];
    assert_eq!(
        pos.entry_price,
        dec!(0.40),
        "a maker fill is priced by your own quote"
    );
}

#[test]
fn taker_slippage_worsens_the_fill_price() {
    let mut c = core_with(FillModel {
        taker_slippage_ticks: 2,
        ..FillModel::default()
    });
    // Ask rests AT the buy limit: the walk prices 0.40, and the slippage
    // dial prices the impact of our own 10 shares on top of it.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(500))], 900);
    let (id, st) = c
        .place(buy(FillPolicy::Taker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    assert_eq!(st, OrderStatus::Filled);
    // 2 ticks = 0.02: a taker buy pays up rather than filling at the limit.
    assert_eq!(c.ome().get(&id).unwrap().avg_fill_price, Some(dec!(0.42)));
    assert_eq!(c.positions().open_positions()[0].entry_price, dec!(0.42));
}

#[test]
fn maker_latency_delays_the_crossing_fill() {
    let mut c = core_with(FillModel {
        maker_latency_ms: 5_000,
        ..FillModel::default()
    });
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    // Crossed 100 ms after submission: the venue could not have the order yet.
    c.book_snapshot(
        "tok",
        vec![(dec!(0.39), dec!(100))],
        vec![(dec!(0.40), dec!(100))],
        1_100,
    );
    assert_eq!(
        c.positions().open_positions().len(),
        0,
        "no fill inside the latency window"
    );
    assert!(
        c.ome().get(&id).unwrap().status.is_live(),
        "the order stays live"
    );
    // Crossed again after the window: fills.
    c.book_snapshot(
        "tok",
        vec![(dec!(0.39), dec!(100))],
        vec![(dec!(0.40), dec!(100))],
        6_100,
    );
    assert_eq!(
        c.positions().open_positions().len(),
        1,
        "fills once the latency has elapsed"
    );
    assert_eq!(c.positions().open_positions()[0].entry_price, dec!(0.40));
}

#[test]
fn zero_fill_probability_never_fills_on_a_crossing() {
    let mut c = core_with(FillModel {
        maker_fill_prob_bps: 0,
        ..FillModel::default()
    });
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    for t in [1_100i64, 2_000, 9_000] {
        c.book_snapshot(
            "tok",
            vec![(dec!(0.39), dec!(100))],
            vec![(dec!(0.40), dec!(100))],
            t,
        );
    }
    assert_eq!(
        c.positions().open_positions().len(),
        0,
        "a losing queue draw keeps the order unfilled"
    );
    assert!(c.ome().get(&id).unwrap().status.is_live());
    assert_eq!(c.ome().get(&id).unwrap().filled_size, Decimal::ZERO);
}

// ── #351 反向验收 · a taker with latency is a two-stage in-flight leg ───
//
// With the latency dials engaged a taker is IN FLIGHT between decision and
// venue: it must not fill at decision time, it must match the book as it
// stands at execute_at (never the decision quote), and its ledger effects
// land at report_at. Each test below is RED against the historic
// fill-at-decision behaviour it replaces.

/// The lifecycle pins the three timestamps: decision 1000, match 1100,
/// report 1150 — no position and no cash movement before report_at.
#[test]
fn an_inflight_taker_does_not_fill_at_decision_time() {
    let mut c = core_with(FillModel {
        taker_latency_ms: 100,
        taker_rtt_ms: 50,
        ..FillModel::default()
    });
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(500))], 900);
    let (id, st) = c
        .place(buy(FillPolicy::Taker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    assert_eq!(
        st,
        OrderStatus::Pending,
        "in flight: the venue has not acked yet"
    );
    assert!(c.positions().open_positions().is_empty());
    assert_eq!(
        c.ledger().reserved(),
        dec!(4),
        "the FOK reservation holds while the leg is in flight"
    );

    // Before execute_at: still nothing — the leg has not reached the venue.
    c.tick(1_050).unwrap();
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Pending);
    assert!(c.positions().open_positions().is_empty());

    // At execute_at the venue MATCHES (the book still crosses) but the
    // report has not landed: no position, reservation still held.
    c.tick(1_100).unwrap();
    assert_eq!(
        c.ome().get(&id).unwrap().status,
        OrderStatus::Pending,
        "matched at the venue, not yet reported locally"
    );
    assert!(c.positions().open_positions().is_empty());

    // At report_at the fill books: decision 1000, match 1100, report 1150.
    c.tick(1_150).unwrap();
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Filled);
    assert_eq!(c.positions().open_positions()[0].entry_price, dec!(0.40));
    // Taker entry: 4.00 notional + the 4.2% official taker fee (0.168, #995).
    assert_eq!(c.ledger().balance(), dec!(1000) - dec!(4) - dec!(0.168));
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);
}

/// The decision book offered 500 shares at 0.40; the venue's book at
/// execute_at does not. A FOK that cannot fill on arrival dies — the
/// decision-time quote is not a fill.
#[test]
fn an_inflight_taker_matches_the_execute_at_book_not_the_decision_book() {
    let mut c = core_with(FillModel {
        taker_latency_ms: 100,
        taker_rtt_ms: 50,
        ..FillModel::default()
    });
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(500))], 900);
    let (id, _) = c
        .place(buy(FillPolicy::Taker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    // The ask is pulled before the order could arrive at the venue.
    c.book_snapshot("tok", vec![], vec![], 1_050);
    c.tick(1_100).unwrap(); // execute_at: nothing to walk → the venue kills it
    c.tick(1_150).unwrap(); // report_at: the kill reports
    assert_eq!(
        c.ome().get(&id).unwrap().status,
        OrderStatus::Rejected,
        "a FOK that cannot fill at execute_at dies, whatever the decision book had"
    );
    assert!(c.positions().open_positions().is_empty());
    assert_eq!(
        c.ledger().balance(),
        dec!(1000),
        "the reservation is released"
    );
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);
}

/// A cancel that wins the race leaves no ghost fill: the dead leg is
/// dropped at its next drain, whatever the book does afterwards.
#[test]
fn a_cancel_that_wins_the_race_leaves_no_ghost_fill() {
    let mut c = core_with(FillModel {
        taker_latency_ms: 100,
        taker_rtt_ms: 50,
        ..FillModel::default()
    });
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(500))], 900);
    let (id, _) = c
        .place(buy(FillPolicy::Taker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    c.cancel(&id, 1_050).unwrap();
    c.tick(1_100).unwrap(); // execute_at passes — for a dead order
    c.tick(1_200).unwrap(); // report_at passes
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Cancelled);
    assert!(
        c.positions().open_positions().is_empty(),
        "no fill may report for an order the venue was told to forget"
    );
    assert_eq!(c.ledger().balance(), dec!(1000));
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);
}

// ── #183 · a dry maker fills at most what the book offers ──────────────
//
// Before this, a crossing maker filled its WHOLE size at once, so a dry run
// could never reproduce the partial fills live hits on day one and every
// backtest read as a 100% fill rate.

/// ACCEPTANCE (#183): a maker only trades the crossing depth, and the three
/// records of that fact — order, position and ledger — agree.
#[test]
fn crossing_depth_limits_the_maker_fill_and_the_books_agree() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    // Only 4 shares rest at the crossing ask. That is the whole of what a
    // maker can trade on this book.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(4))], 1_100);

    let o = c.ome().get(&id).unwrap();
    assert_eq!(o.filled_size, dec!(4), "depth, not order size: {o:?}");
    assert_eq!(o.status, OrderStatus::PartiallyFilled);
    assert_eq!(c.ome().remaining(&id), dec!(6), "the rest is still working");
    // What the fill cost is what the ledger moved: 4 × 0.40.
    assert_eq!(
        c.ledger().balance(),
        dec!(1000) - dec!(1.6),
        "cash follows the fill, not the order"
    );
    assert_eq!(
        c.ledger().reserved(),
        dec!(2.4),
        "0.40 × 6 unfilled shares stay committed while the order rests"
    );
    assert_eq!(c.ledger().available(), c.ledger().balance() - dec!(2.4));
    assert!(c.ledger().is_balanced());
    // The position holds the shares that actually traded.
    let pos = &c.positions().open_positions()[0];
    assert_eq!(pos.shares, dec!(4), "position = filled size");
    assert_eq!(pos.entry_price, dec!(0.40));
    assert_eq!(pos.cost_usd, dec!(1.6), "basis = cash actually spent");
    let audit = c.run_accounting_audit(1_200);
    assert!(audit.ok, "{}", audit.note);
}

/// ACCEPTANCE (#183): the remainder of a partially filled maker is a real,
/// cancellable order — the entry that live leaves half-open must be
/// closable in dry too.
#[test]
fn a_partially_filled_maker_keeps_its_remainder_cancellable() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(4))], 1_100);

    c.cancel(&id, 1_200).unwrap();

    let o = c.ome().get(&id).unwrap();
    assert_eq!(o.status, OrderStatus::Cancelled);
    assert_eq!(o.filled_size, dec!(4), "cancelling never unwinds a fill");
    assert_eq!(c.ledger().reserved(), Decimal::ZERO, "2.4 released");
    assert_eq!(
        c.ledger().available(),
        c.ledger().balance(),
        "stranded cash is unusable cash"
    );
    assert!(c.ledger().is_balanced());
    // The filled half stays a position worth exactly what was paid.
    let pos = &c.positions().open_positions()[0];
    assert_eq!(pos.shares, dec!(4));
    assert_eq!(pos.cost_usd, dec!(1.6));
    assert_eq!(c.ledger().balance(), dec!(1000) - dec!(1.6));
    let audit = c.run_accounting_audit(1_300);
    assert!(audit.ok, "{}", audit.note);
}

/// ACCEPTANCE (#183): successive books keep filling the order up to each
/// book's depth until it is whole — a partial fill is not a terminal state.
#[test]
fn partial_maker_fills_accumulate_until_the_order_is_whole() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();

    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(4))], 1_100);
    assert_eq!(c.ome().get(&id).unwrap().filled_size, dec!(4));
    // A shallower book a moment later adds only what it offers.
    c.book_snapshot("tok", vec![], vec![(dec!(0.39), dec!(3))], 1_200);
    assert_eq!(c.ome().get(&id).unwrap().filled_size, dec!(7));
    assert_eq!(
        c.ome().get(&id).unwrap().status,
        OrderStatus::PartiallyFilled
    );
    // The third book covers the remaining 3: the order ends whole.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(10))], 1_300);

    let o = c.ome().get(&id).unwrap();
    assert_eq!(o.filled_size, dec!(10));
    assert_eq!(o.status, OrderStatus::Filled);
    assert_eq!(c.ome().remaining(&id), Decimal::ZERO);
    assert_eq!(c.ledger().reserved(), Decimal::ZERO);
    assert_eq!(c.ledger().balance(), dec!(1000) - dec!(4));
    // Every chunk was a maker fill at the resting limit, so the average is
    // the quote itself and no taker fee was ever charged.
    assert_eq!(o.avg_fill_price, Some(dec!(0.40)));
    assert_eq!(c.positions().open_positions()[0].shares, dec!(10));
    let audit = c.run_accounting_audit(1_400);
    assert!(audit.ok, "{}", audit.note);
}

/// Two chunks inside the SAME millisecond are two executions, not one
/// revised report: each carries its own trade identity, so the second books
/// on top of the first instead of being swallowed as a downward revision.
#[test]
fn two_partial_chunks_in_one_millisecond_both_book() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(3))], 1_100);
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(4))], 1_100);

    assert_eq!(
        c.ome().get(&id).unwrap().filled_size,
        dec!(7),
        "3 + 4 in the same millisecond: the second chunk is a second trade"
    );
    assert_eq!(c.ledger().balance(), dec!(1000) - dec!(2.8));
    assert!(c.ledger().is_balanced());
}

/// A crossing book whose levels are empty offers nothing to take: the order
/// stays whole and resting rather than filling against zero volume.
#[test]
fn a_crossing_book_with_no_volume_leaves_the_maker_resting() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), Decimal::ZERO)], 1_100);

    let o = c.ome().get(&id).unwrap();
    assert!(o.status.is_live(), "no volume traded: {o:?}");
    assert_eq!(o.filled_size, Decimal::ZERO);
    assert!(c.positions().open_positions().is_empty());
    assert_eq!(c.ledger().reserved(), dec!(4), "still committed");
}

/// The queue-share dial scales a maker fill below the depth as well, so a
/// backtest can price being behind the queue. Identity is its ceiling.
#[test]
fn depth_share_dial_scales_the_maker_fill() {
    let mut c = core_with(FillModel {
        maker_depth_share_bps: 5_000,
        ..FillModel::default()
    });
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    // Deep book: the dial, not the depth, is the binding constraint.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(100))], 1_100);

    let filled = c.ome().get(&id).unwrap().filled_size;
    assert!(
        filled > Decimal::ZERO && filled <= dec!(5),
        "a 50% queue share of a 10-share order: {filled}"
    );
    assert_eq!(c.positions().open_positions()[0].shares, filled);
    assert_eq!(c.ledger().balance(), dec!(1000) - filled * dec!(0.40));
    assert!(c.ledger().is_balanced());
    let audit = c.run_accounting_audit(1_200);
    assert!(audit.ok, "{}", audit.note);
}

// ── #464: DRY post-only 对齐 LIVE —— 提交瞬间穿价的 maker 单被拒 ────────

/// #464 acceptance: a maker (post-only) BUY submitted with the ask ALREADY
/// at or inside its limit is refused, exactly as the venue refuses the
/// same POST live (`WouldCross`). Before this, dry filled it at its own
/// limit with a zero maker fee — maker economics for an order live would
/// only have executed by paying a taker fee, a systematically optimistic
/// bias. A MakerThenTaker entry then escalates to taker on the same book
/// through `reject_live_result`'s existing WouldCross branch.
#[test]
fn a_post_only_maker_that_crosses_at_submission_is_refused_like_live() {
    let mut c = core_with(FillModel::default());
    // The ask (0.40) is AT the buy limit — the venue's post-only check
    // crosses on `<=`, and so does `Book::crosses`.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(100))], 900);
    let (id, status) = c
        .place(
            buy(FillPolicy::MakerThenTaker, dec!(0.40), dec!(10)),
            60_000,
            1_000,
        )
        .unwrap();
    // The passive leg itself is refused…
    assert_eq!(status, OrderStatus::Rejected, "the POST is refused");
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Rejected);
    // …and the MakerThenTaker contract takes over on the SAME tick: the
    // escalation places a taker leg and fills it at the book's price —
    // LIVE's own WouldCross reaction, reached through the same
    // `reject_live_result` branch.
    assert_eq!(c.positions().open_positions().len(), 1);
    let pos = &c.positions().open_positions()[0];
    assert_eq!(pos.entry_price, dec!(0.40));
    assert!(
        pos.flows.entry_fee_usd > Decimal::ZERO,
        "the escalation pays the taker fee (dry: {})",
        pos.flows.entry_fee_usd
    );
    // The refused leg's BUY reservation was released, not stranded: the
    // books carry only the escalated leg's commitment.
    assert!(c.ledger().is_balanced());
}

#[test]
fn would_cross_entry_escalation_caps_slippage_at_two_cents_above_quoted_price() {
    let mut c = core_with(FillModel::default());
    // Thin ask: 2 shares at 0.40, remaining depth jumped to 0.55 (+15c slippage).
    // A MakerThenTaker BUY quoted at 0.40 for 10 shares hits WouldCross, and its
    // entry escalation MUST cap the chase at 0.42 (never sweeping 0.55..0.99).
    c.book_snapshot(
        "tok",
        vec![],
        vec![(dec!(0.40), dec!(2)), (dec!(0.55), dec!(100))],
        900,
    );
    let (_, status) = c
        .place(
            buy(FillPolicy::MakerThenTaker, dec!(0.40), dec!(10)),
            60_000,
            1_000,
        )
        .unwrap();
    assert_eq!(status, OrderStatus::Rejected);
    assert!(
        c.positions().open_positions().is_empty(),
        "entry WouldCross escalation must not sweep past signal + 2c slippage cap"
    );
    assert_eq!(c.ledger().balance(), dec!(1000));

    // When depth sits within 2c (2 shares @ 0.40 + 20 shares @ 0.42), escalation fills cleanly.
    c.book_snapshot(
        "tok",
        vec![],
        vec![(dec!(0.40), dec!(2)), (dec!(0.42), dec!(20))],
        1_500,
    );
    let mut req2 = buy(FillPolicy::MakerThenTaker, dec!(0.40), dec!(10));
    req2.internal_key = "test-capped-ok".into();
    let (_, status2) = c.place(req2, 60_000, 1_600).unwrap();
    assert_eq!(status2, OrderStatus::Rejected);
    assert_eq!(c.positions().open_positions().len(), 1);
    assert!(
        c.positions().open_positions()[0].entry_price <= dec!(0.42),
        "escalated entry fill must stay within 2c cap"
    );
}

#[test]
fn would_cross_entry_escalation_shrinks_to_available_depth_within_cap_when_at_least_five_shares() {
    let mut c = core_with(FillModel::default());
    // Real-world 5m thin-book shape: strategy requests 102.48 shares @ 0.63,
    // while book has only 5 @ 0.63 + 10 @ 0.64 + 30 @ 0.65 = 45.00 shares <= 0.65
    // (+2c cap) and 125.4 @ 0.66. Escalation must shrink-chase 45.00 shares
    // instead of abandoning the entire order.
    c.book_snapshot(
        "tok",
        vec![(dec!(0.62), dec!(50))],
        vec![
            (dec!(0.63), dec!(5)),
            (dec!(0.64), dec!(10)),
            (dec!(0.65), dec!(30)),
            (dec!(0.66), dec!(125.4)),
        ],
        900,
    );
    let (_, status) = c
        .place(
            buy(FillPolicy::MakerThenTaker, dec!(0.63), dec!(102.48)),
            5_000,
            1_000,
        )
        .unwrap();
    assert_eq!(status, OrderStatus::Rejected);
    assert_eq!(c.positions().open_positions().len(), 1);
    let pos = &c.positions().open_positions()[0];
    assert_eq!(pos.shares, dec!(45));
    assert!(
        pos.entry_price <= dec!(0.65),
        "shrunk chase must stay within +2c cap, got {}",
        pos.entry_price
    );
    assert!(c.ledger().is_balanced());
}

#[test]
fn crossing_maker_then_taker_entry_upgrades_directly_to_taker_bounded_by_depth() {
    let mut c = core_with(FillModel::default());
    c.book_snapshot(
        "tok",
        vec![(dec!(0.62), dec!(50))],
        vec![
            (dec!(0.63), dec!(5)),
            (dec!(0.64), dec!(10)),
            (dec!(0.65), dec!(30)),
            (dec!(0.66), dec!(125.4)),
        ],
        900,
    );
    let mut req = buy(FillPolicy::MakerThenTaker, dec!(0.63), dec!(102.48));
    c.upgrade_crossing_maker_then_taker_entry(&mut req, 1_000);
    assert_eq!(req.mode, FillPolicy::Taker);
    assert_eq!(req.price, dec!(0.65));
    assert_eq!(req.size, dec!(45));

    // Passive MakerThenTaker below best_ask must stay MakerThenTaker.
    let mut passive = buy(FillPolicy::MakerThenTaker, dec!(0.62), dec!(20));
    c.upgrade_crossing_maker_then_taker_entry(&mut passive, 1_000);
    assert_eq!(passive.mode, FillPolicy::MakerThenTaker);
    assert_eq!(passive.price, dec!(0.62));
    assert_eq!(passive.size, dec!(20));
}

/// A plain `Maker` order has no escalation contract: the same crossing
/// POST is refused, nothing fills, no position exists — the live parity
/// for pure passive orders.
#[test]
fn a_refused_pure_maker_crossing_places_nothing() {
    let mut c = core_with(FillModel::default());
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(100))], 900);
    let (_, status) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    assert_eq!(status, OrderStatus::Rejected);
    assert!(c.positions().open_positions().is_empty());
    assert_eq!(c.ledger().balance(), dec!(1000), "no cash committed");
    assert_eq!(
        c.last_error.as_ref().map(|e| e.code),
        Some(CoreErrorCode::WouldCross)
    );
}

/// Reverse acceptance: a maker that does NOT cross at submission keeps
/// the historic path untouched — it rests and fills at its own limit when
/// a later tick crosses it (the honest maker fill the old tests pin).
#[test]
fn a_maker_that_rests_first_keeps_its_honest_fill() {
    let mut c = core_with(FillModel::default());
    // No ask at the limit when the order posts.
    c.book_snapshot("tok", vec![], vec![(dec!(0.41), dec!(100))], 900);
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    assert!(
        c.ome().get(&id).unwrap().status.is_live(),
        "rested, not refused"
    );
    // The ask comes down INTO the limit on a later tick: maker fill at
    // the resting limit, zero fee.
    c.book_snapshot(
        "tok",
        vec![(dec!(0.39), dec!(100))],
        vec![(dec!(0.40), dec!(100))],
        1_500,
    );
    assert_eq!(c.ome().get(&id).unwrap().status, OrderStatus::Filled);
    let pos = &c.positions().open_positions()[0];
    assert_eq!(pos.entry_price, dec!(0.40));
    assert_eq!(pos.flows.entry_fee_usd, Decimal::ZERO);
}

/// PRE-FIX: the weighted-average term `(cur + price * effective) / capped`
/// overflows `Decimal::mul` — a PANIC — for an out-of-band venue fill price.
/// The fill itself must still land; only the derived average is skipped.
#[test]
fn an_absurd_fill_price_does_not_panic_the_avg_price_update() {
    let mut c = core_with(FillModel::default());
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    let report = |trade: &str, size: Decimal, price: Decimal| Fill {
        order_id: id.clone(),
        trade_id: Some(trade.into()),
        token_id: "tok".into(),
        side: Side::Buy,
        price,
        size,
        status: FillStatus::Confirmed,
        ts_ms: 2_000,
        tx_hash: None,
        maker: None,
        account_id: crate::model::default_account_id(),

        venue_fee_usd: None,
    };
    // A normal partial fill: the average is 0.40.
    c.ome
        .apply_fill_report(report("t1", dec!(5), dec!(0.40)), 2_000)
        .unwrap();
    assert_eq!(c.ome().get(&id).unwrap().avg_fill_price, Some(dec!(0.40)));

    // The absurd remainder (2e28 × 5 shares overflows the weighted term):
    // no panic; the fill lands and the previous average stands.
    c.ome
        .apply_fill_report(
            report("t2", dec!(5), dec!(20000000000000000000000000000)),
            3_000,
        )
        .unwrap();
    let o = c.ome().get(&id).unwrap();
    assert_eq!(o.filled_size, dec!(10), "the fill still lands");
    assert_eq!(
        o.avg_fill_price,
        Some(dec!(0.40)),
        "the overflowing derived average is skipped, not fabricated"
    );
}

// ── #862 · maker 仅 trade-through 成交 ─────────────────────────────────────
//
// The l2-delay model's maker rule: a resting order fills only when the market
// has gone strictly THROUGH its price. A touch at the exact limit fills
// nothing — the order may be anywhere in that price's queue, and a replay
// that books a maker fill for being touched is systematically optimistic
// against the shadow ledger it must reconcile with.

/// A touch at the limit is not a fill under the rule: the order keeps resting,
/// its size whole, its cash still reserved.
#[test]
fn trade_through_maker_is_not_filled_by_a_touch() {
    let mut c = core_with(FillModel {
        maker_fill_rule: crate::sim::MakerFillRule::TradeThrough,
        ..FillModel::default()
    });
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    // The ask comes down to EXACTLY the limit — a touch, not a trade-through.
    c.book_snapshot(
        "tok",
        vec![(dec!(0.39), dec!(100))],
        vec![(dec!(0.40), dec!(100))],
        1_100,
    );
    let o = c.ome().get(&id).unwrap();
    assert!(
        o.status.is_live(),
        "a touch fills nothing under the rule: {o:?}"
    );
    assert_eq!(o.filled_size, Decimal::ZERO);
    assert!(c.positions().open_positions().is_empty());
    assert_eq!(c.ledger().reserved(), dec!(4), "still committed");
    // The Touch rule WOULD have filled this exact book — the rules differ on
    // this book and on no other, which is what makes the rule a model choice.
    let mut touch = core_with(FillModel::default());
    let (tid, _) = touch
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    touch.book_snapshot(
        "tok",
        vec![(dec!(0.39), dec!(100))],
        vec![(dec!(0.40), dec!(100))],
        1_100,
    );
    assert_eq!(
        touch.ome().get(&tid).unwrap().status,
        OrderStatus::Filled,
        "the identity rule fills the same touch (deep-enough book)"
    );
}

/// The market trading strictly through the resting price IS the fill: at the
/// maker's own limit, zero fee, capped by the depth that reached it (#183).
#[test]
fn trade_through_maker_fills_when_the_market_pierces_the_price() {
    let mut c = core_with(FillModel {
        maker_fill_rule: crate::sim::MakerFillRule::TradeThrough,
        ..FillModel::default()
    });
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    // The ask goes strictly BELOW the resting bid: the quote was consumed.
    c.book_snapshot(
        "tok",
        vec![(dec!(0.38), dec!(100))],
        vec![(dec!(0.39), dec!(100))],
        1_100,
    );
    let o = c.ome().get(&id).unwrap();
    assert_eq!(o.status, OrderStatus::Filled);
    let pos = &c.positions().open_positions()[0];
    assert_eq!(
        pos.entry_price,
        dec!(0.40),
        "a maker fills at its own resting limit, not at the piercing price"
    );
    assert_eq!(pos.flows.entry_fee_usd, Decimal::ZERO, "maker economics");
    assert!(c.ledger().is_balanced());
}

/// The #464 submission gate is venue parity, not the fill rule: a post-only
/// POST that would cross is still refused under trade-through — the venue
/// refuses it whatever the replay believes about fills.
#[test]
fn trade_through_keeps_the_post_only_submission_refusal() {
    let mut c = core_with(FillModel {
        maker_fill_rule: crate::sim::MakerFillRule::TradeThrough,
        ..FillModel::default()
    });
    // Ask at the limit at POST time: the venue's post-only check crosses.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(100))], 900);
    let (_, status) = c
        .place(buy(FillPolicy::Maker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    assert_eq!(status, OrderStatus::Rejected, "the POST is still refused");
    assert!(c.positions().open_positions().is_empty());
}

/// The l2-delay preset end-to-end: a taker leg is in flight for 150 ms and
/// matches the book as it stands THEN (a pulled quote is a kill, not a fill
/// at the decision price), while a maker fills only on a real trade-through.
#[test]
fn l2_delay_preset_delays_the_taker_and_gates_the_maker() {
    let mut c = core_with(crate::sim::fill_model_preset("l2-delay").unwrap());
    // Taker: decision 1_000 → execute_at 1_150 → report_at 1_300.
    c.book_snapshot("tok", vec![], vec![(dec!(0.40), dec!(500))], 900);
    let (taker, st) = c
        .place(buy(FillPolicy::Taker, dec!(0.40), dec!(10)), 0, 1_000)
        .unwrap();
    assert_eq!(
        st,
        OrderStatus::Pending,
        "the leg has not reached the venue"
    );
    c.tick(1_100).unwrap();
    assert_eq!(
        c.ome().get(&taker).unwrap().status,
        OrderStatus::Pending,
        "before execute_at the venue has not even matched it"
    );
    c.tick(1_150).unwrap();
    assert_eq!(
        c.ome().get(&taker).unwrap().status,
        OrderStatus::Pending,
        "matched at 150 ms, not yet reported"
    );
    c.tick(1_300).unwrap();
    assert_eq!(c.ome().get(&taker).unwrap().status, OrderStatus::Filled);
    assert_eq!(c.positions().open_positions()[0].entry_price, dec!(0.40));

    // Maker (a second token: one open position per asset): rests below the
    // then-standing ask (no #464 crossing at POST), and a touch at its limit
    // does not fill it.
    c.book_snapshot("tok2", vec![], vec![(dec!(0.43), dec!(100))], 1_350);
    let mut mk = buy(FillPolicy::Maker, dec!(0.42), dec!(10));
    mk.token_id = "tok2".into();
    mk.condition_id = "cond2".into();
    mk.asset = "ETH".into();
    mk.internal_key = "k2".into();
    let (maker, _) = c.place(mk, 0, 1_400).unwrap();
    assert!(c.ome().get(&maker).unwrap().status.is_live(), "rested");
    // Touch: the ask comes down to EXACTLY the limit.
    c.book_snapshot("tok2", vec![], vec![(dec!(0.42), dec!(100))], 1_500);
    assert!(
        c.ome().get(&maker).unwrap().status.is_live(),
        "touch ≠ fill under the preset's maker rule"
    );
    // The market trading through it does.
    c.book_snapshot("tok2", vec![], vec![(dec!(0.41), dec!(100))], 1_600);
    assert_eq!(c.ome().get(&maker).unwrap().status, OrderStatus::Filled);
}

#[test]
fn l2_strict_prevents_double_fill_on_unchanged_book_and_rejects_crossing_arrival() {
    // 1. Partial maker fill on book snapshot ts=2_000 must NOT double-fill on a
    //    repeated tick while book.received_ms is still 2_000.
    let mut c = core_with(FillModel {
        maker_fill_rule: crate::sim::MakerFillRule::TradeThrough,
        ..FillModel::default()
    });
    c.book_snapshot("tok", vec![], vec![(dec!(0.45), dec!(100))], 1_000);
    let (id, _) = c
        .place(buy(FillPolicy::Maker, dec!(0.42), dec!(10)), 0, 1_100)
        .unwrap();
    // Only 3 shares trade strictly through 0.42 on snapshot ts=2_000.
    c.book_snapshot("tok", vec![], vec![(dec!(0.41), dec!(3))], 2_000);
    assert_eq!(c.ome().get(&id).unwrap().filled_size, dec!(3));
    // Re-running tick at 2_050 without a new book snapshot must NOT consume those 3 shares again.
    c.tick(2_050).unwrap();
    assert_eq!(
        c.ome().get(&id).unwrap().filled_size,
        dec!(3),
        "unchanged book snapshot must not double-fill resting maker depth"
    );
    // A genuinely new book snapshot at ts=2_500 with 4 fresh shares advances the fill to 7.
    c.book_snapshot("tok", vec![], vec![(dec!(0.41), dec!(4))], 2_500);
    assert_eq!(c.ome().get(&id).unwrap().filled_size, dec!(7));

    // 2. Under l2-strict (maker_latency_ms=150 + TradeThrough), a maker bid whose
    //    price crosses best_ask upon arrival is rejected WouldCross.
    let mut strict = core_with(crate::sim::fill_model_preset("l2-strict").unwrap());
    strict.book_snapshot("tok_s", vec![], vec![(dec!(0.52), dec!(100))], 1_000);
    let mut ord = buy(FillPolicy::Maker, dec!(0.50), dec!(10));
    ord.token_id = "tok_s".into();
    ord.internal_key = "k_strict".into();
    let (sid, st) = strict.place(ord, 0, 1_000).unwrap();
    assert!(st.is_live());
    // At arrival (1_200 >= 1_150), ask has already crossed down to 0.49 <= 0.50.
    strict.book_snapshot("tok_s", vec![], vec![(dec!(0.49), dec!(100))], 1_200);
    assert_eq!(
        strict.ome().get(&sid).unwrap().status,
        OrderStatus::Rejected,
        "l2-strict must reject post-only maker that crosses the book upon arrival"
    );
}

#[test]
fn always_on_live_toxicity_pauses_strategy_even_when_shadow_evolution_disabled() {
    let mut c = Core::new(CoreConfig {
        shadow_evolution_enabled: false,
        ..Default::default()
    });
    assert!(!c.shadow_evolution.is_enabled());
    c.book_snapshot(
        "tok_tox",
        vec![(dec!(0.50), dec!(100))],
        vec![(dec!(0.52), dec!(100))],
        1_000,
    );
    // Feed 10 toxic maker fills where bid crashes -0.10 within 5s.
    for i in 0..10 {
        let fill_t = 2_000 + i * 10_000;
        c.pending_toxicity_checks
            .push_back(crate::service::PendingToxicityCheck {
                strategy: "reversion_fade_5m_maker".to_string(),
                token_id: "tok_tox".to_string(),
                account_id: "default".to_string(),
                fill_price: dec!(0.50),
                fill_mid: Some(dec!(0.51)),
                filled_at_ms: fill_t,
            });
        c.book_snapshot(
            "tok_tox",
            vec![(dec!(0.40), dec!(100))],
            vec![(dec!(0.42), dec!(100))],
            fill_t + 5_000,
        );
        c.run_post_fill_toxicity_watch(fill_t + 5_000);
    }
    assert!(
        c.toxic_paused_until_ms
            .contains_key("reversion_fade_5m_maker"),
        "always-on toxicity monitor must pause strategy even when shadow_evolution is off"
    );
}

#[test]
fn l2_strict_repeated_identical_book_delivery_does_not_inflate_maker_fills() {
    let mut strict = core_with(crate::sim::fill_model_preset("l2-strict").unwrap());
    // Seed passive book so the post-only maker rests cleanly on submission and
    // passes the 150ms arrival check without crossing.
    strict.engine_on_books(
        vec![(
            "tok_dedup".into(),
            vec![(dec!(0.49), dec!(100))],
            vec![(dec!(0.52), dec!(100))],
        )],
        1_000,
    );
    let mut ord = buy(FillPolicy::Maker, dec!(0.50), dec!(20));
    ord.token_id = "tok_dedup".into();
    ord.internal_key = "k_dedup".into();
    let (id, st) = strict.place(ord, 0, 1_000).unwrap();
    assert!(st.is_live());

    // Arrival check at 1_200 (>= 1_150) on unchanged passive book rests cleanly.
    strict.engine_on_books(
        vec![(
            "tok_dedup".into(),
            vec![(dec!(0.49), dec!(100))],
            vec![(dec!(0.52), dec!(100))],
        )],
        1_200,
    );
    assert_eq!(strict.ome().get(&id).unwrap().filled_size, Decimal::ZERO);

    // First delivery of a 10-share piercing ask at 0.49 fills once according to
    // the l2-strict queue-share model (strictly bounded below the 10-share depth).
    let model = crate::sim::fill_model_preset("l2-strict").unwrap();
    let expected_first = model.maker_fill_size(&id, dec!(20), dec!(10));
    assert!(
        expected_first > Decimal::ZERO && expected_first < dec!(10),
        "l2-strict queue share must produce a partial fill against 10 piercing shares: {expected_first}"
    );
    let piercing_bids = vec![(dec!(0.48), dec!(50))];
    let piercing_asks = vec![(dec!(0.49), dec!(10)), (dec!(0.50), dec!(20))];
    strict.engine_on_books(
        vec![(
            "tok_dedup".into(),
            piercing_bids.clone(),
            piercing_asks.clone(),
        )],
        1_300,
    );
    assert_eq!(
        strict.ome().get(&id).unwrap().filled_size,
        expected_first,
        "first piercing delivery must fill exactly one l2-strict chunk"
    );
    let seq_after_first = strict.book_snapshot_seq["tok_dedup"];

    // Deliver the exact same unchanged book 9 more times (10 total deliveries):
    // seq must NOT advance, filled_size must stay at expected_first (never 20),
    // and received_ms must keep refreshing so the quiet book stays fresh.
    for i in 1..=9_i64 {
        strict.engine_on_books(
            vec![(
                "tok_dedup".into(),
                piercing_bids.clone(),
                piercing_asks.clone(),
            )],
            1_300 + i * 100,
        );
    }
    assert_eq!(
        strict.book_snapshot_seq["tok_dedup"], seq_after_first,
        "repeated identical deliveries must not advance book_snapshot_seq"
    );
    assert_eq!(
        strict.books["tok_dedup"].received_ms, 2_200,
        "repeated identical deliveries must still refresh received_ms"
    );
    assert_eq!(
        strict.ome().get(&id).unwrap().filled_size,
        expected_first,
        "10 identical deliveries of 10-share piercing depth must not inflate fills"
    );

    // Reversed level order (e.g. REST vs WS sort direction) for the exact same
    // levels is still treated as unchanged.
    strict.book_snapshot(
        "tok_dedup",
        piercing_bids.clone(),
        vec![(dec!(0.50), dec!(20)), (dec!(0.49), dec!(10))],
        2_250,
    );
    assert_eq!(strict.book_snapshot_seq["tok_dedup"], seq_after_first);
    assert_eq!(strict.ome().get(&id).unwrap().filled_size, expected_first);

    // A genuinely new book revision (15 piercing shares) DOES advance
    // book_snapshot_seq and fills the next chunk cleanly.
    let expected_second = model.maker_fill_size(&id, dec!(20) - expected_first, dec!(15));
    assert!(expected_second > Decimal::ZERO);
    strict.engine_on_books(
        vec![(
            "tok_dedup".into(),
            piercing_bids,
            vec![(dec!(0.49), dec!(15)), (dec!(0.50), dec!(20))],
        )],
        2_300,
    );
    assert_eq!(strict.book_snapshot_seq["tok_dedup"], seq_after_first + 1);
    assert_eq!(
        strict.ome().get(&id).unwrap().filled_size,
        expected_first + expected_second,
        "a genuine new piercing book revision must advance the partial fill"
    );
}

#[test]
fn stale_cross_channel_rest_book_never_rolls_back_ws_or_triggers_dry_maker_fill() {
    use blitzkrieg_market_api::BookUpdate;

    let mut strict = core_with(crate::sim::fill_model_preset("l2-strict").unwrap());
    strict.enable_engine(crate::engine::Engine::new(
        crate::engine::EngineConfig::default(),
    ));

    // 1. Live WS update establishes the book at ask=0.60 with venue_ts=2000.
    let ws_live = BookUpdate {
        token_id: "tok_mono".into(),
        bids: vec![(dec!(0.58), dec!(50))],
        asks: vec![(dec!(0.60), dec!(50))],
        ts_ms: 1_000,
        min_order_size: None,
        source_ts_ms: Some(1_700_000_002_000),
        source_priority: Some(BookUpdate::SOURCE_PRIORITY_WS),
    };
    assert_eq!(
        strict.engine_on_book_updates(vec![ws_live.clone()], 1_000),
        1
    );

    let mut ord = buy(FillPolicy::Maker, dec!(0.50), dec!(10));
    ord.token_id = "tok_mono".into();
    ord.internal_key = "k_mono".into();
    let (id, st) = strict.place(ord, 0, 1_000).unwrap();
    assert!(st.is_live());

    // Pass arrival check at t=1_200 on the same live WS quote.
    assert_eq!(
        strict.engine_on_book_updates(vec![ws_live.clone()], 1_200),
        1
    );
    let seq_after_ws = strict.book_snapshot_seq["tok_mono"];
    assert_eq!(strict.ome().get(&id).unwrap().filled_size, Decimal::ZERO);

    // 2. In-flight REST snapshot taken earlier (venue_ts=1500) arrives later with
    //    a stale ask=0.45 that would pierce our 0.50 bid. It MUST be rejected,
    //    must NOT roll back asks, and must NOT trigger a DRY maker fill, while
    //    still recording its explicit min_order_size metadata.
    let stale_rest = BookUpdate {
        token_id: "tok_mono".into(),
        bids: vec![(dec!(0.44), dec!(50))],
        asks: vec![(dec!(0.45), dec!(50))],
        ts_ms: 1_300,
        min_order_size: Some(dec!(5)),
        source_ts_ms: Some(1_700_000_001_500),
        source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
    };
    assert_eq!(strict.engine_on_book_updates(vec![stale_rest], 1_300), 0);
    assert_eq!(
        strict.books["tok_mono"].asks,
        vec![(dec!(0.60), dec!(50))],
        "older REST snapshot must never roll back newer WS quotes"
    );
    assert_eq!(
        strict.ome().get(&id).unwrap().filled_size,
        Decimal::ZERO,
        "older REST snapshot must never trigger a bogus DRY maker fill"
    );
    assert_eq!(
        strict.engine().unwrap().venue_min_shares("tok_mono"),
        Some(dec!(5)),
        "explicit min_order_size metadata is still absorbed safely"
    );

    // 3. Conflicting same-ms REST snapshot (venue_ts=2000, REST < WS, different ask)
    //    must also be rejected.
    let same_ms_conflict_rest = BookUpdate {
        token_id: "tok_mono".into(),
        bids: vec![(dec!(0.44), dec!(50))],
        asks: vec![(dec!(0.45), dec!(50))],
        ts_ms: 1_350,
        min_order_size: Some(dec!(5)),
        source_ts_ms: Some(1_700_000_002_000),
        source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
    };
    assert_eq!(
        strict.engine_on_book_updates(vec![same_ms_conflict_rest], 1_350),
        0
    );
    assert_eq!(strict.ome().get(&id).unwrap().filled_size, Decimal::ZERO);

    // 4. Quiet-book identical REST poll (venue_ts=2000, same levels) refreshes
    //    received_ms without bumping seq or downgrading WS priority.
    let quiet_rest = BookUpdate {
        token_id: "tok_mono".into(),
        bids: vec![(dec!(0.58), dec!(50))],
        asks: vec![(dec!(0.60), dec!(50))],
        ts_ms: 1_400,
        min_order_size: Some(dec!(5)),
        source_ts_ms: Some(1_700_000_002_000),
        source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
    };
    assert_eq!(strict.engine_on_book_updates(vec![quiet_rest], 1_400), 1);
    assert_eq!(strict.books["tok_mono"].received_ms, 1_400);
    assert_eq!(strict.book_snapshot_seq["tok_mono"], seq_after_ws);

    // 5. Genuinely newer REST revision (venue_ts=3000) advances the book and
    //    legitimately fills the resting maker order per the l2-strict queue share.
    let model = crate::sim::fill_model_preset("l2-strict").unwrap();
    let expected_fill = model.maker_fill_size(&id, dec!(10), dec!(50));
    assert!(expected_fill > Decimal::ZERO);
    let newer_rest = BookUpdate {
        token_id: "tok_mono".into(),
        bids: vec![(dec!(0.47), dec!(50))],
        asks: vec![(dec!(0.48), dec!(50))],
        ts_ms: 1_500,
        min_order_size: Some(dec!(5)),
        source_ts_ms: Some(1_700_000_003_000),
        source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
    };
    assert_eq!(strict.engine_on_book_updates(vec![newer_rest], 1_500), 1);
    assert_eq!(strict.books["tok_mono"].asks, vec![(dec!(0.48), dec!(50))]);
    assert_eq!(strict.ome().get(&id).unwrap().filled_size, expected_fill);
}
