//! Release-mode performance benchmark for Unified Execution Architecture.
//!
//! Measures P50, P95, P99, P99.9, Max latency (microseconds) and throughput
//! (ops/sec) across all 6 execution stages and 5 required workloads.
//!
//! Run with:
//!   cargo run --release -p blitzkrieg-core --example unified_exec_bench

use blitzkrieg_core::sim_exchange::{SimBookLevel, SimExchangeConfig, SimulatedExchange};
use blitzkrieg_core::unified_kernel::{
    UnifiedExecutionKernel, UnifiedOrderIntent, UnifiedRiskLimits,
};
use blitzkrieg_market_api::types::Side;
use blitzkrieg_market_api::unified_execution::capabilities::{
    ImmutableCapabilitySnapshot, VenueCapabilities,
};
use blitzkrieg_market_api::unified_execution::ids::{ClientOrderId, RuleVersionId};
use blitzkrieg_market_api::unified_execution::rules::{
    CapabilitySupport, FeeScheduleRule, FillReportRules, InstrumentTradingRules, OrderSemantic,
    OrderSubmissionRules, UnifiedOrderType, validate_and_normalize_order,
};
use rust_decimal::Decimal;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn bench_rules(inst: &str) -> InstrumentTradingRules {
    InstrumentTradingRules {
        venue_id: "sim_exchange".to_string(),
        instrument_id: inst.to_string(),
        rule_version: RuleVersionId::new("bench:v1"),
        effective_from_ms: 0,
        effective_until_ms: None,
        submission: OrderSubmissionRules {
            min_order_size: dec("1"),
            max_order_size: Some(dec("10000")),
            quantity_step: dec("1"),
            price_tick: dec("0.01"),
            min_notional: Some(dec("0.01")),
            supported_order_types: vec![
                UnifiedOrderType::LimitGtc,
                UnifiedOrderType::LimitPostOnly,
                UnifiedOrderType::FillAndKill,
            ],
            reduce_only_allows_below_min_size: true,
            full_close_allows_dust_sweep: false,
        },
        fill_report: FillReportRules {
            min_fill_size: Some(dec("1")),
            fill_quantity_step: Some(dec("1")),
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: dec("0"),
            taker_fee_bps: dec("175"),
            fee_curve_id: Some("binary_variance_curve".to_string()),
        },
    }
}

fn print_stats(label: &str, mut samples_ns: Vec<u64>, total_elapsed_ns: u128) {
    samples_ns.sort_unstable();
    let n = samples_ns.len();
    let pct = |p: f64| -> f64 {
        let idx = (((n as f64) * p).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1);
        samples_ns[idx] as f64 / 1_000.0
    };
    let max_us = *samples_ns.last().unwrap_or(&0) as f64 / 1_000.0;
    let ops_sec = (n as f64) / (total_elapsed_ns as f64 / 1_000_000_000.0);
    println!(
        "{label:<36} | n={n:<6} | P50={:>7.2}us | P95={:>7.2}us | P99={:>7.2}us | P99.9={:>7.2}us | Max={:>8.2}us | {:>10.0} ops/s",
        pct(0.50),
        pct(0.95),
        pct(0.99),
        pct(0.999),
        max_us,
        ops_sec
    );
}

#[tokio::main]
async fn main() {
    println!("=== BlitzkriegBot Unified Execution Architecture Release Benchmark ===");

    // ── Stage 0: Hot-path ImmutableCapabilitySnapshot (zero remote I/O) ──────
    let cap_snapshot = ImmutableCapabilitySnapshot::new(VenueCapabilities::from_legacy(
        "sim_exchange",
        "sim_exchange:caps:v1",
        CapabilitySupport::default(),
        false,
        true,
        true,
        true,
        true,
        true,
    ));
    let mut s0 = Vec::with_capacity(10_000);
    let t_cap = Instant::now();
    for i in 0..10_000i64 {
        let t0 = Instant::now();
        cap_snapshot
            .validate_order_intent(
                UnifiedOrderType::LimitPostOnly,
                OrderSemantic::Open,
                1_000 + i,
            )
            .unwrap();
        s0.push(t0.elapsed().as_nanos() as u64);
    }
    print_stats(
        "Stage0 CapabilitySnapshot (0-IO)",
        s0,
        t_cap.elapsed().as_nanos(),
    );

    // ── Stage 1: Intent -> RiskGate (validate_and_normalize_order) ───────────
    let rules = bench_rules("tok-0");
    let mut s1 = Vec::with_capacity(10_000);
    let t_all = Instant::now();
    for i in 0..10_000i64 {
        let t0 = Instant::now();
        let _ = validate_and_normalize_order(
            Some(&rules),
            UnifiedOrderType::LimitGtc,
            dec("0.50"),
            dec("10.4"),
            OrderSemantic::Open,
            1_000 + i,
        )
        .unwrap();
        s1.push(t0.elapsed().as_nanos() as u64);
    }
    print_stats("Stage1 Intent->RiskGate", s1, t_all.elapsed().as_nanos());

    // ── Workload 1 + Stages 2/3/4/5/6: Single-Strategy (2,000 full cycles) ───
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    sim.register_rules(bench_rules("tok-0"));
    sim.seed_account_cash("acct-0", dec("1000000"));
    sim.apply_book_snapshot(
        "tok-0",
        vec![SimBookLevel {
            price: dec("0.45"),
            size: dec("100000"),
        }],
        vec![SimBookLevel {
            price: dec("0.55"),
            size: dec("100000"),
        }],
        1_000,
    )
    .unwrap();
    let limits = UnifiedRiskLimits {
        max_order_notional_usd: dec("100000"),
        max_account_open_notional_usd: dec("1000000"),
        max_pending_orders: 10_000,
        ..Default::default()
    };
    let mut kernel = UnifiedExecutionKernel::new(sim.clone(), limits.clone());
    kernel.seed_account_cash("acct-0", dec("1000000"));

    let mut s_place = Vec::with_capacity(2_000);
    let mut s_report = Vec::with_capacity(2_000);
    let mut s_cancel = Vec::with_capacity(2_000);
    let t_w1 = Instant::now();
    for i in 0..2_000i64 {
        let cid = ClientOrderId::new(format!("w1-{i}"));
        let t0 = Instant::now();
        kernel
            .submit_intent(UnifiedOrderIntent {
                client_order_id: cid.clone(),
                account_id: "acct-0".to_string(),
                instrument_id: "tok-0".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec("0.50"),
                quantity: dec("5"),
                semantic: OrderSemantic::Open,
                created_at_ms: 2_000 + i,
            })
            .await
            .unwrap();
        s_place.push(t0.elapsed().as_nanos() as u64);

        let t1 = Instant::now();
        kernel.poll_and_apply_reports("acct-0").await.unwrap();
        s_report.push(t1.elapsed().as_nanos() as u64);

        let t2 = Instant::now();
        kernel
            .request_cancel("acct-0", &cid, "bench_cancel", 2_000 + i)
            .await
            .unwrap();
        kernel.poll_and_apply_reports("acct-0").await.unwrap();
        s_cancel.push(t2.elapsed().as_nanos() as u64);
    }
    let w1_elapsed = t_w1.elapsed().as_nanos();
    print_stats("Stage2+3 Reserve->Venue (place)", s_place, w1_elapsed);
    print_stats("Stage4 ExecutionReport->Ledger", s_report, w1_elapsed);
    print_stats("Stage5 Cancel->Venue+Ack", s_cancel, w1_elapsed);

    // ── Stage 6: Reconciliation (500 passes) ─────────────────────────────────
    let mut s_rec = Vec::with_capacity(500);
    let t_rec = Instant::now();
    for _ in 0..500 {
        let t0 = Instant::now();
        let _ = kernel.reconcile_with_venue("acct-0").await.unwrap();
        s_rec.push(t0.elapsed().as_nanos() as u64);
    }
    print_stats("Stage6 Reconciliation", s_rec, t_rec.elapsed().as_nanos());

    // ── Workload 2: Multi-Account x Multi-Market (10 accounts x 10 markets) ──
    let sim2 = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    let mut k2 = UnifiedExecutionKernel::new(sim2.clone(), limits.clone());
    for m in 0..10 {
        let inst = format!("mkt-{m}");
        sim2.register_rules(bench_rules(&inst));
        sim2.apply_book_snapshot(
            &inst,
            vec![SimBookLevel {
                price: dec("0.48"),
                size: dec("100000"),
            }],
            vec![SimBookLevel {
                price: dec("0.50"),
                size: dec("100000"),
            }],
            1_000,
        )
        .unwrap();
    }
    for a in 0..10 {
        let acct = format!("acct-{a}");
        sim2.seed_account_cash(&acct, dec("1000000"));
        k2.seed_account_cash(&acct, dec("1000000"));
    }
    let mut w2_samples = Vec::with_capacity(2_000);
    let t_w2 = Instant::now();
    for i in 0..2_000i64 {
        let acct = format!("acct-{}", i % 10);
        let inst = format!("mkt-{}", (i / 10) % 10);
        let t0 = Instant::now();
        k2.submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new(format!("w2-{i}")),
            account_id: acct.clone(),
            instrument_id: inst,
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 2_000 + i,
        })
        .await
        .unwrap();
        k2.poll_and_apply_reports(&acct).await.unwrap();
        w2_samples.push(t0.elapsed().as_nanos() as u64);
    }
    print_stats(
        "Workload2 MultiAcct(10)xMkt(10)",
        w2_samples,
        t_w2.elapsed().as_nanos(),
    );

    // ── Workload 4: Heavy Partial Fills (500 orders x 4 partial fills = 2000) ─
    let sim4 = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    sim4.register_rules(bench_rules("pf-tok"));
    sim4.seed_account_cash("pf-acct", dec("1000000"));
    let mut k4 = UnifiedExecutionKernel::new(sim4.clone(), limits.clone());
    k4.seed_account_cash("pf-acct", dec("1000000"));
    let mut w4_samples = Vec::with_capacity(500);
    let t_w4 = Instant::now();
    let mut ts = 2_000i64;
    for i in 0..500i64 {
        let t0 = Instant::now();
        k4.submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new(format!("w4-{i}")),
            account_id: "pf-acct".to_string(),
            instrument_id: "pf-tok".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("4"),
            semantic: OrderSemantic::Open,
            created_at_ms: ts,
        })
        .await
        .unwrap();
        for _ in 0..4 {
            ts += 1;
            sim4.apply_book_snapshot(
                "pf-tok",
                vec![],
                vec![SimBookLevel {
                    price: dec("0.50"),
                    size: dec("1"),
                }],
                ts,
            )
            .unwrap();
            k4.poll_and_apply_reports("pf-acct").await.unwrap();
        }
        w4_samples.push(t0.elapsed().as_nanos() as u64);
    }
    print_stats(
        "Workload4 HeavyPartialFills(x4)",
        w4_samples,
        t_w4.elapsed().as_nanos(),
    );
    k4.verify_ledger_invariants("pf-acct").unwrap();

    // ── Workload 5: Queue Congestion / Backpressure (1,000 bursts at limit) ──
    let sim5 = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    sim5.register_rules(bench_rules("q-tok"));
    sim5.seed_account_cash("q-acct", dec("100000"));
    let q_limits = UnifiedRiskLimits {
        max_pending_orders: 10,
        ..Default::default()
    };
    let mut k5 = UnifiedExecutionKernel::new(sim5, q_limits);
    k5.seed_account_cash("q-acct", dec("100000"));
    for i in 0..10i64 {
        k5.submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new(format!("q-base-{i}")),
            account_id: "q-acct".to_string(),
            instrument_id: "q-tok".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.40"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000 + i,
        })
        .await
        .unwrap();
    }
    let mut w5_samples = Vec::with_capacity(2_000);
    let t_w5 = Instant::now();
    for i in 0..2_000i64 {
        let t0 = Instant::now();
        let res = k5
            .submit_intent(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new(format!("q-over-{i}")),
                account_id: "q-acct".to_string(),
                instrument_id: "q-tok".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec("0.40"),
                quantity: dec("5"),
                semantic: OrderSemantic::Open,
                created_at_ms: 2_000 + i,
            })
            .await;
        assert!(res.is_err());
        w5_samples.push(t0.elapsed().as_nanos() as u64);
    }
    print_stats(
        "Workload5 QueueBackpressure",
        w5_samples,
        t_w5.elapsed().as_nanos(),
    );
    k5.verify_ledger_invariants("q-acct").unwrap();
    assert_eq!(k5.venue().venue_id(), "sim_exchange");
}
