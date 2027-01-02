//! Regression check: counterfactual `--backtest-knob` hot-params overrides
//! attached via `Core::set_engine_hot_params` must survive `rewire_hot_params`
//! calls triggered by Smart Routing admission or strategy enable toggles.

use std::sync::{Arc, Mutex};

use blitzkrieg_core::engine::{Engine, EngineConfig};
use blitzkrieg_core::model::OrderbookSnapshot;
use blitzkrieg_core::registry::ParamRegistry;
use blitzkrieg_core::scanner::ScannerConfig;
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_core::signal::TradeSignal;
use blitzkrieg_core::strategies::{EngineStrategy, StrategyCtx};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use strategy_logic::params::{KnobSpec, StrategyParams};

struct KnobProbe {
    observed: Arc<Mutex<Option<Decimal>>>,
    hot: Option<Arc<arc_swap::ArcSwap<StrategyParams>>>,
}

impl EngineStrategy for KnobProbe {
    fn name(&self) -> &str {
        "probe"
    }

    fn on_book(&mut self, _token_id: &str, _snap: &OrderbookSnapshot, _now_ms: i64) {}

    fn on_round(&mut self, _slot: i64, _time_left_sec: i64, _now_ms: i64) {}

    fn set_hot_params(&mut self, registry: Option<Arc<ParamRegistry>>) {
        self.hot = registry.as_ref().and_then(|r| r.handle_for("probe"));
        let val = self
            .hot
            .as_ref()
            .and_then(|cell| cell.load().get("threshold"));
        *self.observed.lock().expect("mutex") = val;
    }

    fn evolvable_knobs(&self) -> Vec<KnobSpec> {
        vec![KnobSpec::new(
            "threshold",
            dec!(0.50),
            dec!(0.05),
            dec!(0.95),
        )]
    }

    fn find_candidates(&mut self, _ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
        Vec::new()
    }
}

fn make_core(se_enabled: bool) -> (Core, Arc<Mutex<Option<Decimal>>>) {
    let observed = Arc::new(Mutex::new(None));
    let mut eng = Engine::new(EngineConfig {
        scanner: ScannerConfig {
            assets: vec!["BTC".into()],
            round_duration_sec: 300,
            min_round_age_sec: 0,
            min_time_left_sec: 0,
        },
        ..Default::default()
    });
    eng.register_user_strategy(
        Box::new(KnobProbe {
            observed: Arc::clone(&observed),
            hot: None,
        }),
        "test".into(),
    )
    .expect("register probe strategy");

    let mut core = Core::new(CoreConfig {
        engine_enabled: true,
        dry_seed_balance: dec!(1000),
        assets: vec!["BTC".into()],
        discovery_enabled: false,
        shadow_evolution_enabled: se_enabled,
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        near_miss_path: None,
        ..Default::default()
    });
    core.enable_engine(eng);
    if se_enabled {
        core.shadow_evolution_enable(1_700_000_000_000);
    }
    (core, observed)
}

#[test]
fn hot_params_override_survives_route_rewire_and_detaches_on_none() {
    let (mut core, observed) = make_core(false);

    let reg = Arc::new(ParamRegistry::new());
    let mut params = StrategyParams::new();
    params.set("threshold", dec!(0.77));
    reg.publish("probe", params);

    core.set_engine_hot_params(Some(Arc::clone(&reg)));
    assert!(core.has_hot_params());
    assert_eq!(*observed.lock().expect("mutex"), Some(dec!(0.77)));

    // Simulate Smart Routing transitions that call `rewire_hot_params`.
    assert!(core.set_strategy_route_admitted("probe", false));
    assert!(core.has_hot_params());
    assert_eq!(*observed.lock().expect("mutex"), Some(dec!(0.77)));

    assert!(core.set_strategy_enabled("probe", true));
    assert!(core.has_hot_params());
    assert_eq!(*observed.lock().expect("mutex"), Some(dec!(0.77)));

    // Explicit detach restores evolution-off behavior (no overlay attached).
    core.set_engine_hot_params(None);
    assert!(!core.has_hot_params());
    assert_eq!(*observed.lock().expect("mutex"), None);

    assert!(core.set_strategy_enabled("probe", false));
    assert!(!core.has_hot_params());
    assert_eq!(*observed.lock().expect("mutex"), None);
}

#[test]
fn hot_params_override_takes_precedence_over_shadow_evolution_rewire() {
    let (mut core, observed) = make_core(true);

    let reg = Arc::new(ParamRegistry::new());
    let mut params = StrategyParams::new();
    params.set("threshold", dec!(0.83));
    reg.publish("probe", params);

    core.set_engine_hot_params(Some(Arc::clone(&reg)));
    assert!(core.set_strategy_route_admitted("probe", false));
    assert!(core.has_hot_params());
    assert_eq!(*observed.lock().expect("mutex"), Some(dec!(0.83)));

    // Detaching clears the override so the next rewire re-attaches Shadow
    // Evolution's own registry instead of the detached override value.
    core.set_engine_hot_params(None);
    assert!(!core.has_hot_params());
    assert!(core.set_strategy_route_admitted("probe", true));
    assert!(core.has_hot_params());
    assert_ne!(*observed.lock().expect("mutex"), Some(dec!(0.83)));
}
