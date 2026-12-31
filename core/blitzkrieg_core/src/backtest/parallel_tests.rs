use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rust_decimal_macros::dec;

use super::EventBacktester;
use super::parallel::{
    ArchiveIndex, SweepAxis, run_parallel_assets, run_parallel_param_grid, run_parallel_strategies,
    run_parallel_time_segments,
};
use super::profile::StageHistogram;
use super::types::{BacktestConfig, Backtester, VecSource};
use crate::data_source::{TimedEvent, event_to_json, open_replay_all};
use crate::engine::DataEvent;
use crate::exit_policy::ExitConfig;
use crate::model::{CryptoMarket, Mode};
use crate::position::PositionConfig;
use crate::risk::RiskConfig;
use crate::service::CoreConfig;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("bk-bt-par-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture_strategy_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/strategies_lua")
}

fn round_market_for(asset: &str, slot: i64, start_ms: i64, dur_sec: i64) -> CryptoMarket {
    let expires_at_ms = start_ms + dur_sec * 1000;
    CryptoMarket {
        asset: asset.into(),
        condition_id: format!("0xcond-{asset}-{slot}"),
        question_id: format!("q-{asset}-{slot}"),
        up_token_id: format!("up-{asset}-{slot}"),
        down_token_id: format!("dn-{asset}-{slot}"),
        up_price: dec!(0.5),
        down_price: dec!(0.5),
        expires_at_ms,
        round_slot: slot,
        round_duration_sec: dur_sec,
        neg_risk: false,
        venue: "polymarket".into(),
        archive_verdict: false,
        question: format!("{asset} up or down"),
    }
}

fn write_jsonl(path: &std::path::Path, events: &[DataEvent]) {
    let mut out = String::new();
    for ev in events {
        let line = serde_json::to_string(&event_to_json(ev)).expect("encode event");
        out.push_str(&line);
        out.push('\n');
    }
    std::fs::write(path, out).expect("write jsonl");
}

fn multi_round_events() -> Vec<DataEvent> {
    let dur_sec = 300i64;
    let base_slot = 6_000_000i64;
    let mut evs = Vec::new();
    for r in 0..4i64 {
        let slot = base_slot + r;
        let t0 = slot * dur_sec * 1000;
        let btc = round_market_for("BTC", slot, t0, dur_sec);
        let eth = round_market_for("ETH", slot, t0, dur_sec);
        evs.push(DataEvent::RoundMarkets {
            markets: vec![btc.clone(), eth.clone()],
            now_ms: t0,
        });
        for i in 0..12i64 {
            let t = t0 + i * 1000;
            evs.push(DataEvent::Book {
                token_id: btc.up_token_id.clone(),
                bids: vec![(dec!(0.55), dec!(100))],
                asks: vec![(dec!(0.57), dec!(100))],
                now_ms: t,
            });
            evs.push(DataEvent::Book {
                token_id: eth.up_token_id.clone(),
                bids: vec![(dec!(0.54), dec!(100))],
                asks: vec![(dec!(0.56), dec!(100))],
                now_ms: t,
            });
        }
        let t_dip = t0 + 12_000;
        evs.push(DataEvent::Book {
            token_id: btc.up_token_id.clone(),
            bids: vec![(dec!(0.43), dec!(100))],
            asks: vec![(dec!(0.45), dec!(100))],
            now_ms: t_dip,
        });
        evs.push(DataEvent::Spot {
            asset: "BTC".into(),
            price: dec!(60000),
            now_ms: t_dip,
            trade_time: None,
        });
        evs.push(DataEvent::Book {
            token_id: eth.up_token_id.clone(),
            bids: vec![(dec!(0.42), dec!(100))],
            asks: vec![(dec!(0.44), dec!(100))],
            now_ms: t_dip,
        });
        evs.push(DataEvent::Spot {
            asset: "ETH".into(),
            price: dec!(3000),
            now_ms: t_dip,
            trade_time: None,
        });
        let t_tp = t0 + 19_000;
        evs.push(DataEvent::Book {
            token_id: btc.up_token_id.clone(),
            bids: vec![(dec!(0.99), dec!(100))],
            asks: vec![(dec!(1.00), dec!(100))],
            now_ms: t_tp,
        });
        evs.push(DataEvent::Book {
            token_id: eth.up_token_id.clone(),
            bids: vec![(dec!(0.99), dec!(100))],
            asks: vec![(dec!(1.00), dec!(100))],
            now_ms: t_tp,
        });
        let t_end = t0 + dur_sec * 1000 - 1_000;
        evs.push(DataEvent::Resolution {
            condition_id: btc.condition_id,
            payouts: vec![(btc.up_token_id, dec!(1)), (btc.down_token_id, dec!(0))],
            neg_risk: false,
            now_ms: t_end,
        });
        evs.push(DataEvent::Resolution {
            condition_id: eth.condition_id,
            payouts: vec![(eth.up_token_id, dec!(1)), (eth.down_token_id, dec!(0))],
            neg_risk: false,
            now_ms: t_end,
        });
    }
    evs
}

fn core_cfg_for_fixtures() -> CoreConfig {
    CoreConfig {
        mode: Mode::Dry,
        risk: RiskConfig {
            max_order_notional: dec!(100),
            ..Default::default()
        },
        dry_seed_balance: dec!(1000),
        engine_enabled: true,
        lua_strategy_dir: Some(fixture_strategy_dir().to_string_lossy().to_string()),
        enabled_strategies: vec!["spread_arb".into()],
        assets: vec!["BTC".into(), "ETH".into()],
        round_duration_sec: 300,
        default_round_duration_sec: 300,
        min_round_age_sec: 0,
        trend_confirm_sec: 5,
        trend_window_floor_ms: 0,
        auto_exits_enabled: true,
        positions: PositionConfig {
            exit: ExitConfig {
                min_time_left_sec: 0,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn stage_histogram_percentiles_and_merge_are_accurate() {
    let empty = StageHistogram::default();
    assert_eq!(empty.percentile_ns(5_000), 0);
    assert_eq!(empty.snapshot(1_000).count, 0);

    let mut a = StageHistogram::default();
    let mut b = StageHistogram::default();
    for i in 1..=100u64 {
        if i <= 50 {
            a.record_ns(i * 1_000);
        } else {
            b.record_ns(i * 1_000);
        }
    }
    a.merge(&b);
    assert_eq!(a.count, 100);
    assert_eq!(a.min_ns, 1_000);
    assert_eq!(a.max_ns, 100_000);
    assert_eq!(a.total_ns, 5_050_000);

    let snap = a.snapshot(10_000_000);
    assert!((snap.share_pct - 50.5).abs() < 0.01);
    assert!(
        snap.p50_us >= 47.0 && snap.p50_us <= 54.0,
        "p50={}",
        snap.p50_us
    );
    assert!(
        snap.p90_us >= 86.0 && snap.p90_us <= 95.0,
        "p90={}",
        snap.p90_us
    );
    assert!(
        snap.p99_us >= 95.0 && snap.p99_us <= 100.0,
        "p99={}",
        snap.p99_us
    );
}

#[test]
fn profile_enabled_produces_byte_identical_trades_sha256() {
    let events: Vec<TimedEvent> = multi_round_events()
        .into_iter()
        .map(|event| TimedEvent {
            at_ms: crate::data_source::event_at_ms(&event),
            event,
        })
        .collect();
    let run = |prof: bool| {
        EventBacktester::new(
            BacktestConfig {
                core: core_cfg_for_fixtures(),
                tick_ms: 50,
                tail_ms: 5_000,
                hot_params: Vec::new(),
                progress: None,
                auto_route: false,
                mode: String::new(),
            },
            Box::new(VecSource::new(events.clone())),
        )
        .with_profile(prof)
        .run()
        .expect("backtest runs")
    };

    let off = run(false);
    let on = run(true);
    assert!(off.profile.is_none());
    assert!(on.profile.is_some());
    assert_eq!(off.trades_sha256, on.trades_sha256);
    assert_eq!(off.trades.closed, on.trades.closed);
    assert_eq!(off.trades.net_pnl_usd, on.trades.net_pnl_usd);

    let p = on.profile.expect("profile present");
    assert!(p.io_parse.count > 0);
    assert!(p.book_rebuild.count > 0);
    assert!(p.tick_ctx_marshal.count > 0);
    assert!(p.lua_evaluate.count > 0);
    assert!(p.sim_match_risk_exits.count > 0);
    assert!(p.ledger_events_drain.count > 0);
}

#[test]
fn parallel_strategies_matches_serial_sha256_byte_for_byte() {
    let tmp = TempDirGuard::new("strats");
    let archive = tmp.path().join("events.jsonl");
    write_jsonl(&archive, &multi_round_events());
    let strats = vec!["spread_arb".to_string(), "lua_momentum".to_string()];

    let serial = run_parallel_strategies(
        &archive,
        core_cfg_for_fixtures(),
        strats.clone(),
        50,
        5_000,
        &[],
        "",
        1,
        false,
    )
    .expect("serial strategies");
    let parallel = run_parallel_strategies(
        &archive,
        core_cfg_for_fixtures(),
        strats,
        50,
        5_000,
        &[],
        "",
        2,
        false,
    )
    .expect("parallel strategies");
    assert_eq!(serial.entries.len(), parallel.entries.len());
    for (s, p) in serial.entries.iter().zip(parallel.entries.iter()) {
        assert_eq!(s.label, p.label);
        assert_eq!(s.report.trades_sha256, p.report.trades_sha256);
        assert_eq!(s.report.trades.net_pnl_usd, p.report.trades.net_pnl_usd);
    }
}

#[test]
fn parallel_assets_matches_serial_sha256_byte_for_byte() {
    let tmp = TempDirGuard::new("assets");
    let archive = tmp.path().join("events.jsonl");
    write_jsonl(&archive, &multi_round_events());
    let assets = vec!["BTC".to_string(), "ETH".to_string()];

    let serial = run_parallel_assets(
        &archive,
        core_cfg_for_fixtures(),
        assets.clone(),
        50,
        5_000,
        &[],
        "",
        false,
        1,
        false,
    )
    .expect("serial assets");
    let parallel = run_parallel_assets(
        &archive,
        core_cfg_for_fixtures(),
        assets,
        50,
        5_000,
        &[],
        "",
        false,
        2,
        false,
    )
    .expect("parallel assets");
    assert_eq!(serial.entries.len(), parallel.entries.len());
    for (s, p) in serial.entries.iter().zip(parallel.entries.iter()) {
        assert_eq!(s.label, p.label);
        assert_eq!(s.report.trades_sha256, p.report.trades_sha256);
        assert_eq!(s.report.trades.net_pnl_usd, p.report.trades.net_pnl_usd);
        for t in &p.report.trade_lines {
            assert_eq!(
                t.asset, p.label,
                "asset worker {} must only trade its own asset",
                p.label
            );
        }
    }
}

#[test]
fn parallel_param_grid_matches_serial_sha256_byte_for_byte() {
    let tmp = TempDirGuard::new("grid");
    let archive = tmp.path().join("events.jsonl");
    write_jsonl(&archive, &multi_round_events());
    let axes = vec![
        SweepAxis {
            strategy: "spread_arb".into(),
            knob: "entry_dip_max_pct".into(),
            values: vec!["9".into(), "15".into()],
        },
        SweepAxis {
            strategy: "spread_arb".into(),
            knob: "entry_min_obi".into(),
            values: vec!["0".into(), "0.5".into()],
        },
    ];

    let serial = run_parallel_param_grid(
        &archive,
        core_cfg_for_fixtures(),
        &[],
        &axes,
        50,
        5_000,
        "",
        false,
        1,
        false,
    )
    .expect("serial grid");
    let parallel = run_parallel_param_grid(
        &archive,
        core_cfg_for_fixtures(),
        &[],
        &axes,
        50,
        5_000,
        "",
        false,
        4,
        false,
    )
    .expect("parallel grid");
    assert_eq!(serial.entries.len(), 4);
    assert_eq!(parallel.entries.len(), 4);
    for (s, p) in serial.entries.iter().zip(parallel.entries.iter()) {
        assert_eq!(s.label, p.label);
        assert_eq!(s.report.trades_sha256, p.report.trades_sha256);
        assert_eq!(s.report.trades.net_pnl_usd, p.report.trades.net_pnl_usd);
    }
}

#[test]
fn parallel_time_segments_matches_serial_on_independent_rounds() {
    let tmp = TempDirGuard::new("time");
    let archive = tmp.path().join("events.jsonl");
    write_jsonl(&archive, &multi_round_events());

    let idx = ArchiveIndex::scan(&archive).expect("scan index");
    assert_eq!(idx.round_count(), 4);
    let plans = idx.plan_segments(2, 0);
    assert_eq!(plans.len(), 2);

    let serial = EventBacktester::new(
        BacktestConfig {
            core: core_cfg_for_fixtures(),
            tick_ms: 50,
            tail_ms: 5_000,
            hot_params: Vec::new(),
            progress: None,
            auto_route: false,
            mode: String::new(),
        },
        Box::new(open_replay_all(&archive.to_string_lossy()).expect("open archive")),
    )
    .run()
    .expect("serial replay");

    let parallel = run_parallel_time_segments(
        &archive,
        core_cfg_for_fixtures(),
        50,
        5_000,
        0,
        &[],
        "",
        false,
        2,
        true,
    )
    .expect("parallel replay");

    assert_eq!(parallel.trades.closed, serial.trades.closed);
    assert_eq!(parallel.trades.net_pnl_usd, serial.trades.net_pnl_usd);
    assert!(parallel.profile.is_some());
}

#[test]
fn shared_buffer_bkbin_parallel_time_and_strategies_match_serial() {
    let tmp = TempDirGuard::new("bkbin-shared");
    let jsonl = tmp.path().join("events.jsonl");
    let bkbin = tmp.path().join("events.bkbin");
    write_jsonl(&jsonl, &multi_round_events());
    crate::data_source::convert_jsonl_to_bkbin(&jsonl, &bkbin).expect("convert to bkbin");

    let serial = EventBacktester::new(
        BacktestConfig {
            core: core_cfg_for_fixtures(),
            tick_ms: 50,
            tail_ms: 5_000,
            hot_params: Vec::new(),
            progress: None,
            auto_route: false,
            mode: String::new(),
        },
        crate::data_source::open_replay_auto(&bkbin.to_string_lossy()).expect("open bkbin"),
    )
    .run()
    .expect("serial bkbin replay");

    let shared = super::shared_source::SharedEventBuffer::try_load(&bkbin)
        .expect("load shared")
        .expect("within size limit");
    assert_eq!(shared.plan_time_segments(2, 0).len(), 2);

    let from_slice = EventBacktester::new(
        BacktestConfig {
            core: core_cfg_for_fixtures(),
            tick_ms: 50,
            tail_ms: 5_000,
            hot_params: Vec::new(),
            progress: None,
            auto_route: false,
            mode: String::new(),
        },
        Box::new(shared.full_source()),
    )
    .run()
    .expect("slice replay");
    assert_eq!(from_slice.trades_sha256, serial.trades_sha256);
    assert_eq!(from_slice.trades.net_pnl_usd, serial.trades.net_pnl_usd);

    let par_time = run_parallel_time_segments(
        &bkbin,
        core_cfg_for_fixtures(),
        50,
        5_000,
        0,
        &[],
        "",
        false,
        2,
        true,
    )
    .expect("parallel bkbin time segments");
    assert_eq!(par_time.trades.closed, serial.trades.closed);
    assert_eq!(par_time.trades.net_pnl_usd, serial.trades.net_pnl_usd);
    assert!(par_time.profile.is_some());
}

#[test]
fn cashflow_owned_once_across_parallel_time_segments() {
    let tmp = TempDirGuard::new("cashflow-owned-once");
    let archive = tmp.path().join("events.jsonl");

    let mut evs = multi_round_events();
    let dur_sec = 300i64;
    let base_slot = 6_000_000i64;
    // Place rebates and rewards in every round, including warmup overlap and
    // boundary timestamps, so overlapping segments would double-count without
    // per-segment cashflow ownership filtering.
    for r in 0..4i64 {
        let t0 = (base_slot + r) * dur_sec * 1000;
        evs.push(DataEvent::Cashflow {
            which: crate::engine::CashflowKind::Rebate,
            amount_usd: dec!(1.25),
            now_ms: t0 + 15_000,
        });
        evs.push(DataEvent::Cashflow {
            which: crate::engine::CashflowKind::Reward,
            amount_usd: dec!(2.50),
            now_ms: t0 + 150_000,
        });
    }
    evs.sort_by_key(crate::data_source::event_at_ms);
    write_jsonl(&archive, &evs);

    let serial = run_parallel_time_segments(
        &archive,
        core_cfg_for_fixtures(),
        50,
        5_000,
        300,
        &[],
        "",
        false,
        1,
        false,
    )
    .expect("serial replay");

    assert_eq!(serial.cashflows.rebates, 4);
    assert_eq!(serial.cashflows.rebates_usd, dec!(5.00));
    assert_eq!(serial.cashflows.rewards, 4);
    assert_eq!(serial.cashflows.rewards_usd, dec!(10.00));

    for warmup_sec in [0i64, 300i64] {
        let parallel = run_parallel_time_segments(
            &archive,
            core_cfg_for_fixtures(),
            50,
            5_000,
            warmup_sec,
            &[],
            "",
            false,
            2,
            false,
        )
        .expect("parallel replay");

        assert_eq!(
            parallel.cashflows.rebates, serial.cashflows.rebates,
            "rebate count mismatch for warmup={warmup_sec}"
        );
        assert_eq!(
            parallel.cashflows.rebates_usd, serial.cashflows.rebates_usd,
            "rebate usd mismatch for warmup={warmup_sec}"
        );
        assert_eq!(
            parallel.cashflows.rewards, serial.cashflows.rewards,
            "reward count mismatch for warmup={warmup_sec}"
        );
        assert_eq!(
            parallel.cashflows.rewards_usd, serial.cashflows.rewards_usd,
            "reward usd mismatch for warmup={warmup_sec}"
        );
    }
}

#[test]
fn sleeping_worker_timing_reports_sum_wall_not_cpu() {
    let (_out, wall_ns, sum_worker_wall_ns) =
        super::parallel::run_jobs_parallel(2, vec![0usize, 1usize], |_, _| {
            std::thread::sleep(std::time::Duration::from_millis(30));
        });

    assert!(
        sum_worker_wall_ns >= 50_000_000,
        "sum_worker_wall_ns should sum both sleeping workers' wall durations: {sum_worker_wall_ns}"
    );
    assert!(
        sum_worker_wall_ns >= wall_ns,
        "sum_worker_wall_ns ({sum_worker_wall_ns}) should be >= outer wall_ns ({wall_ns}) for parallel sleepers"
    );

    let report = super::profile::BacktestProfiler::new().finalize_with_wall(
        10,
        wall_ns,
        sum_worker_wall_ns,
        2,
        "time_segments",
    );
    let table = report.render_table();
    assert!(
        table.contains("sum-wall "),
        "rendered profile table must label worker wall sum as sum-wall: {table}"
    );
    assert!(
        !table.contains("sum-cpu"),
        "rendered profile table must not claim sum-cpu: {table}"
    );

    let json = serde_json::to_value(&report).expect("serialize profile report");
    assert!(json.get("sumWorkerWallMs").is_some());
    assert!(json.get("parallelEfficiencyPct").is_some());
    assert!(json.get("sumWorkerCpuMs").is_none());
    assert!(json.get("cpuEfficiencyPct").is_none());
}
