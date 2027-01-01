//! Campaign 3 acceptance tests:
//! 1. Multi-latency counterfactual evaluation (`50ms / 150ms / 300ms / 500ms`)
//!    detects real execution latency edge decay.
//! 2. Regime-adaptive auto-tuning proposes bounded `±3%` parameter changes under
//!    `KnobSpec` + `ImmutableConfig` locks when drawdown widens.
//! 3. 48-hour Strategy Graveyard automatically buries sustained-failure strategies
//!    and renders a complete 《影子进化日报》 Markdown report.

use blitzkrieg_core::exit_policy::ExitConfig;
use blitzkrieg_core::lifecycle_gate::{
    LifecycleGateConfig, LifecycleState, StrategyLifecycleRegistry,
};
use blitzkrieg_core::model::{CryptoMarket, OrderbookSnapshot, SignalDirection};
use blitzkrieg_core::shadow_daily_report::{
    CounterfactualEvent, DEFAULT_LATENCY_TIERS_MS, DailyEvolutionReport,
    propose_regime_knob_tuning, run_multi_latency_counterfactual,
};
use blitzkrieg_core::shadow_evolution::ImmutableConfig;
use blitzkrieg_core::signal::TradeSignal;
use blitzkrieg_core::spot_panic::SpotPanicLevel;
use blitzkrieg_core::strategies::shadow_twin::ShadowFactory;
use blitzkrieg_core::strategies::{EngineStrategy, StrategyCtx};
use blitzkrieg_core::trade::TradeRecord;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use strategy_logic::params::{KnobSpec, StrategyParams};

struct SensitivityStubStrategy {
    entry_limit: Decimal,
}

impl EngineStrategy for SensitivityStubStrategy {
    fn name(&self) -> &str {
        "stub_latency_alpha"
    }
    fn on_book(&mut self, _: &str, _: &OrderbookSnapshot, _: i64) {}
    fn on_round(&mut self, _: i64, _: i64, _: i64) {}
    fn find_candidates(&mut self, ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
        let Some(m) = ctx.markets().first() else {
            return vec![];
        };
        let Some(b) = ctx.fresh_book(&m.up_token_id) else {
            return vec![];
        };
        if b.best_ask > Decimal::ZERO && b.best_ask <= self.entry_limit {
            vec![TradeSignal {
                strategy: self.name().into(),
                account_id: blitzkrieg_market_api::DEFAULT_ACCOUNT_ID.into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: m.up_token_id.clone(),
                condition_id: m.condition_id.clone(),
                price: self.entry_limit,
                shares: None,
                reason: "stub-entry".into(),
                pair: None,
            }]
        } else {
            vec![]
        }
    }
}

struct SensitivityFactory;

impl ShadowFactory for SensitivityFactory {
    fn strategy(&self) -> String {
        "stub_latency_alpha".into()
    }
    fn knobs(&self) -> Vec<KnobSpec> {
        vec![KnobSpec {
            name: "entry_limit".into(),
            value: dec!(0.50),
            min: dec!(0.40),
            max: dec!(0.60),
        }]
    }
    fn make(&self, params: &StrategyParams) -> Option<Box<dyn EngineStrategy>> {
        let entry_limit = params.get("entry_limit").unwrap_or(dec!(0.50));
        Some(Box::new(SensitivityStubStrategy { entry_limit }))
    }
}

fn book(token: &str, bid: Decimal, ask: Decimal, ts: i64) -> OrderbookSnapshot {
    OrderbookSnapshot::from_levels(
        token.to_string(),
        vec![(bid, dec!(200))],
        vec![(ask, dec!(200))],
        ts,
    )
}

fn make_trade(strategy: &str, idx: i64, net_usd: Decimal) -> TradeRecord {
    let exit_time = 1_700_000_000_000 + idx * 60_000;
    TradeRecord {
        id: format!("tr-{strategy}-{idx}"),
        strategy: strategy.to_string(),
        asset: "BTC".to_string(),
        direction: "UP".to_string(),
        token_id: format!("tok-{idx}"),
        condition_id: format!("cond-{idx}"),
        account_id: blitzkrieg_core::account::default_account_id(),
        entry_price: dec!(0.50),
        exit_price: dec!(0.50) + (net_usd / dec!(10)),
        shares: dec!(10),
        cost_usd: dec!(5),
        gross_pnl_usd: net_usd,
        entry_fee_pct: Decimal::ZERO,
        exit_fee_pct: Decimal::ZERO,
        fees_usd: Decimal::ZERO,
        net_pnl_usd: net_usd,
        net_pnl_pct: net_usd * dec!(20),
        hold_time_sec: 30,
        entry_time: exit_time - 30_000,
        exit_time,
        exit_reason: "settlement".to_string(),
        was_maker_entry: true,
        was_maker_exit: true,
        market_price_at_entry: dec!(0.50),
        market_price_at_exit: Decimal::ZERO,
        high_pnl_pct: dec!(10),
        low_pnl_pct: dec!(-5),
        venue: "polymarket".to_string(),
        source: "live".to_string(),
        original_fallback_price: None,
        price_source: "gamma".to_string(),
        fallback_dust_shares: None,
    }
}

#[test]
fn multi_latency_counterfactual_auto_tuning_graveyard_and_daily_report_end_to_end() {
    let t0 = 1_700_000_000_000i64;
    let m1 = CryptoMarket {
        asset: "BTC".into(),
        condition_id: "c1".into(),
        question_id: "q1".into(),
        up_token_id: "up-1".into(),
        down_token_id: "dn-1".into(),
        up_price: dec!(0.49),
        down_price: dec!(0.51),
        expires_at_ms: t0 + 300_000,
        round_slot: 1,
        round_duration_sec: 300,
        archive_verdict: false,
        venue: String::new(),
        neg_risk: false,
        question: "BTC up or down".into(),
    };

    // Trajectory where buying at 0.495 (loose threshold 0.50) suffers a bad entry
    // on a losing round, while tightening entry_limit down -3% (0.485) skips the
    // loser and only enters the genuine 0.48 winner round!
    let m2 = CryptoMarket {
        condition_id: "c2".into(),
        question_id: "q2".into(),
        up_token_id: "up-2".into(),
        down_token_id: "dn-2".into(),
        expires_at_ms: t0 + 600_000,
        round_slot: 2,
        ..m1.clone()
    };

    let events = vec![
        // Round 1 (bad entry at 0.495 -> crashes to 0.30)
        CounterfactualEvent::Round {
            markets: vec![m1.clone()],
            seeds: vec![],
            now_ms: t0,
        },
        CounterfactualEvent::Book {
            markets: vec![m1.clone()],
            token_id: "up-1".into(),
            book: book("up-1", dec!(0.485), dec!(0.495), t0 + 1_000),
            round_slot: 1,
            time_left_sec: 200,
            now_ms: t0 + 1_000,
        },
        CounterfactualEvent::Book {
            markets: vec![m1.clone()],
            token_id: "up-1".into(),
            book: book("up-1", dec!(0.485), dec!(0.495), t0 + 1_600),
            round_slot: 1,
            time_left_sec: 199,
            now_ms: t0 + 1_600,
        },
        CounterfactualEvent::Book {
            markets: vec![m1.clone()],
            token_id: "up-1".into(),
            book: book("up-1", dec!(0.30), dec!(0.32), t0 + 10_000),
            round_slot: 1,
            time_left_sec: 190,
            now_ms: t0 + 10_000,
        },
        // Round 2 (good entry at 0.47 -> rallies to 0.80)
        CounterfactualEvent::Round {
            markets: vec![m2.clone()],
            seeds: vec![],
            now_ms: t0 + 301_000,
        },
        CounterfactualEvent::Book {
            markets: vec![m2.clone()],
            token_id: "up-2".into(),
            book: book("up-2", dec!(0.46), dec!(0.47), t0 + 302_000),
            round_slot: 2,
            time_left_sec: 200,
            now_ms: t0 + 302_000,
        },
        CounterfactualEvent::Book {
            markets: vec![m2.clone()],
            token_id: "up-2".into(),
            book: book("up-2", dec!(0.46), dec!(0.47), t0 + 302_600),
            round_slot: 2,
            time_left_sec: 199,
            now_ms: t0 + 302_600,
        },
        CounterfactualEvent::Book {
            markets: vec![m2.clone()],
            token_id: "up-2".into(),
            book: book("up-2", dec!(0.80), dec!(0.82), t0 + 310_000),
            round_slot: 2,
            time_left_sec: 190,
            now_ms: t0 + 310_000,
        },
    ];

    let mut base = StrategyParams::default();
    base.set("entry_limit", dec!(0.50));
    let exit_cfg = ExitConfig::default();

    let cf = run_multi_latency_counterfactual(
        &SensitivityFactory,
        &base,
        &exit_cfg,
        &events,
        &DEFAULT_LATENCY_TIERS_MS,
    )
    .expect("multi-latency counterfactual must run");
    assert_eq!(cf.tiers.len(), 4);
    assert!(cf.tiers[0].trades >= 2);

    // Regime auto-tuning must propose tightening entry_limit (0.50 -> 0.485) to
    // avoid the Round 1 loser and improve high-latency PnL + MaxDD.
    let proposal = propose_regime_knob_tuning(
        &SensitivityFactory,
        SpotPanicLevel::Elevated,
        &base,
        &exit_cfg,
        &events,
        &DEFAULT_LATENCY_TIERS_MS,
        dec!(0.50),
        dec!(0.05),
        &ImmutableConfig::default(),
    )
    .expect("regime auto-tuning must emit a verified proposal");
    assert_eq!(proposal.knob, "entry_limit");
    assert!(proposal.new_value < proposal.old_value);
    assert!(proposal.candidate_pnl_usd > proposal.baseline_pnl_usd);
    assert!(proposal.candidate_max_dd_usd <= proposal.baseline_max_dd_usd);

    // 48h Strategy Graveyard + Daily Report rendering
    let mut lifecycle = StrategyLifecycleRegistry::new(LifecycleGateConfig::default());
    let losing_trades: Vec<_> = (0..5)
        .map(|i| make_trade("legacy_bleeder", i, dec!(-0.50)))
        .collect();
    let _ = lifecycle.evaluate_and_apply("legacy_bleeder", &losing_trades, t0);
    let report = DailyEvolutionReport::build(
        "2026-12-11",
        t0 + 49 * 3_600_000,
        SpotPanicLevel::Elevated,
        &mut lifecycle,
        vec![cf],
        vec![proposal],
    );
    assert_eq!(report.newly_buried_graveyard.len(), 1);
    assert_eq!(report.newly_buried_graveyard[0].strategy, "legacy_bleeder");
    assert_eq!(
        lifecycle.state_of("legacy_bleeder"),
        LifecycleState::Retired
    );

    let md = report.render_markdown();
    assert!(md.contains("# 影子进化日报（2026-12-11）"));
    assert!(md.contains("stub_latency_alpha"));
    assert!(md.contains("legacy_bleeder"));
    assert!(md.contains("graveyard_48h_sustained_failure"));
}
