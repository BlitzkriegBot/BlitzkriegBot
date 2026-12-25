//! Hot-path latency & jitter micro-benchmark + equivalence test.
//!
//! Measures p50 / p90 / p99 / p99.9 latency (in microseconds) for:
//! 1. `Core::tick()` + `run_exit_checks()` with active open positions and closed history
//! 2. `Core::list_orders_window(50, 0)` with 1,500 orders in OME history
//! 3. `Core::book_snapshot()` L2 ingestion on active tokens
//!
//! Run with `--nocapture` in release mode for clean timings:
//! `cargo test --release -p blitzkrieg-core --test hft_hotpath_bench -- --nocapture`

use blitzkrieg_core::model::{FillPolicy, Mode, OrderRequest, Side};
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_core::sim::FillModel;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::time::Instant;

fn bench_cfg() -> CoreConfig {
    CoreConfig {
        mode: Mode::Dry,
        fill_model: FillModel::default(),
        dry_seed_balance: dec!(100_000),
        auto_exits_enabled: true,
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        ..Default::default()
    }
}

fn percentiles_us(samples: &mut [u128]) -> (u128, u128, u128, u128) {
    samples.sort_unstable();
    let n = samples.len();
    let at = |q: f64| {
        samples[((n as f64 * q).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1)]
    };
    (at(0.50), at(0.90), at(0.99), at(0.999))
}

fn make_buy(idx: usize, asset: &str, token: &str, price: Decimal, size: Decimal) -> OrderRequest {
    OrderRequest {
        token_id: token.to_string(),
        condition_id: format!("cond-{idx}"),
        side: Side::Buy,
        mode: FillPolicy::Taker,
        price,
        size,
        internal_key: format!("bench-buy-{idx}"),
        strategy: "hft_bench".to_string(),
        asset: asset.to_string(),
        direction: "up".to_string(),
        round_slot: 1 + (idx as i64),
        account_id: blitzkrieg_core::model::default_account_id(),
    }
}

fn make_sell(idx: usize, asset: &str, token: &str, price: Decimal, size: Decimal) -> OrderRequest {
    OrderRequest {
        token_id: token.to_string(),
        condition_id: format!("cond-{idx}"),
        side: Side::Sell,
        mode: FillPolicy::Taker,
        price,
        size,
        internal_key: format!("bench-sell-{idx}"),
        strategy: "hft_bench".to_string(),
        asset: asset.to_string(),
        direction: "up".to_string(),
        round_slot: 1 + (idx as i64),
        account_id: blitzkrieg_core::model::default_account_id(),
    }
}

#[test]
fn hotpath_latency_percentiles_and_accounting_equivalence() {
    let mut core = Core::new(bench_cfg());
    let mut now_ms = 1_700_000_000_000i64;

    // Seed 50 closed positions + 1,000+ OME order rows (500 buys + 500 sells)
    // to exercise realistic session-length history and median notional stats.
    for i in 0..500usize {
        let tok = format!("tok-hist-{i}");
        core.book_snapshot(
            &tok,
            vec![(dec!(0.75), dec!(500)), (dec!(0.74), dec!(500))],
            vec![(dec!(0.55), dec!(500)), (dec!(0.56), dec!(500))],
            now_ms,
        );
        core.place(make_buy(i, "BTC", &tok, dec!(0.55), dec!(10)), 0, now_ms)
            .expect("hist buy");
        now_ms += 100;
        core.place(make_sell(i, "BTC", &tok, dec!(0.75), dec!(10)), 0, now_ms)
            .expect("hist sell");
        now_ms += 120_000;
    }

    // Open 8 concurrent active positions for `tick()` + `run_exit_checks()`.
    let open_assets = ["BTC", "ETH", "SOL", "XRP", "DOGE", "BNB", "HYPE", "AVAX"];
    let open_tokens: Vec<String> = (0..8).map(|i| format!("tok-open-{i}")).collect();
    for (idx, tok) in open_tokens.iter().enumerate() {
        core.book_snapshot(
            tok,
            vec![
                (dec!(0.79), dec!(200)),
                (dec!(0.78), dec!(300)),
                (dec!(0.77), dec!(500)),
            ],
            vec![
                (dec!(0.80), dec!(200)),
                (dec!(0.81), dec!(300)),
                (dec!(0.82), dec!(500)),
            ],
            now_ms,
        );
        core.place(
            make_buy(10_000 + idx, open_assets[idx], tok, dec!(0.80), dec!(10)),
            0,
            now_ms,
        )
        .expect("open buy");
    }
    assert_eq!(core.positions().open_positions().len(), 8);

    // 1. Benchmark `Core::tick()` with 8 open positions + 500 closed history
    let mut tick_us = Vec::with_capacity(400);
    for _ in 0..400 {
        now_ms += 10;
        let t0 = Instant::now();
        core.tick(now_ms).expect("tick");
        tick_us.push(t0.elapsed().as_micros());
    }
    let (t50, t90, t99, t999) = percentiles_us(&mut tick_us);

    // 2. Benchmark `Core::list_orders_window(50, 0)` with 1,008 OME orders
    let mut list_us = Vec::with_capacity(200);
    for _ in 0..200 {
        let t0 = Instant::now();
        let (rows, total) = core.list_orders_window(50, 0);
        assert_eq!(rows.len(), 50);
        assert_eq!(total, 1008);
        list_us.push(t0.elapsed().as_micros());
    }
    let (l50, l90, l99, l999) = percentiles_us(&mut list_us);

    // 3. Benchmark `Core::book_snapshot()` L2 ingest
    let mut book_us = Vec::with_capacity(500);
    for i in 0..500usize {
        now_ms += 5;
        let tok = &open_tokens[i % open_tokens.len()];
        let t0 = Instant::now();
        core.book_snapshot(
            tok,
            vec![
                (dec!(0.79), dec!(200)),
                (dec!(0.78), dec!(300)),
                (dec!(0.77), dec!(500)),
            ],
            vec![
                (dec!(0.80), dec!(200)),
                (dec!(0.81), dec!(300)),
                (dec!(0.82), dec!(500)),
            ],
            now_ms,
        );
        book_us.push(t0.elapsed().as_micros());
    }
    let (b50, b90, b99, b999) = percentiles_us(&mut book_us);

    println!(
        "HFT_BENCH tick_8open_us:       p50={t50} p90={t90} p99={t99} p99.9={t999}\n\
         HFT_BENCH list_orders_1008_us: p50={l50} p90={l90} p99={l99} p99.9={l999}\n\
         HFT_BENCH book_snapshot_us:    p50={b50} p90={b90} p99={b99} p99.9={b999}"
    );

    assert!(core.run_accounting_audit(now_ms).ok);
}
