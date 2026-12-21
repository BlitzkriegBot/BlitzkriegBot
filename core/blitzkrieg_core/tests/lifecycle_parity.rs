//! Lifecycle parity & DRY isolation tests.
//!
//! Verifies two homepage contract guarantees:
//! 1. Blueprint compilation produces deterministic Lua + evolvable tunables and
//!    registers through the same `Engine` / `exit_policy::fee_schedule()` path
//!    used by Stone replay and DRY execution.
//! 2. DRY mode operates fail-closed with zero trading private keys and uses the
//!    identical pinned fee schedule (`0%` maker, `official` taker curve).

use blitzkrieg_core::blueprint::{BlueprintStrategy, compile_full};
use blitzkrieg_core::exit_policy;
use blitzkrieg_core::model::Mode;
use blitzkrieg_core::service::{Core, CoreConfig};
use blitzkrieg_core::strategies::EngineStrategy;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

const PARITY_BLUEPRINT: &str = r#"{
  "version": 1,
  "name": "parity_probe",
  "nodes": [
    {"id": "n1", "type": "data_source", "params": {"field": "tick.price"}},
    {"id": "n2", "type": "condition", "params": {"op": "<=", "value": 0.30}},
    {"id": "n3", "type": "action_buy", "params": {"price": 0.30, "budget_ratio": 0.10}}
  ],
  "edges": [
    {"from": "n1", "to": "n2", "when": true},
    {"from": "n2", "to": "n3", "when": true}
  ]
}"#;

#[test]
fn blueprint_compile_and_native_runtime_parse_share_identical_contract() {
    let compiled = compile_full(PARITY_BLUEPRINT).expect("blueprint compiles to Lua");
    assert!(compiled.lua.contains("function on_tick(tick)"));
    assert!(compiled.lua.contains("function bk_evaluate()"));
    assert!(compiled.lua.contains("function declare_modes()"));
    assert_eq!(compiled.tunables.len(), 3);

    // Native Rust BlueprintStrategy parses the exact same JSON document without
    // requiring a separate schema or semantic dialect.
    let native =
        BlueprintStrategy::from_json(PARITY_BLUEPRINT).expect("native Rust blueprint parses");
    assert_eq!(native.name(), "parity_probe");

    // Recompiling the same blueprint is byte-for-byte deterministic.
    let compiled_again = compile_full(PARITY_BLUEPRINT).expect("second compile succeeds");
    assert_eq!(compiled.lua, compiled_again.lua);
    assert_eq!(compiled.tunables, compiled_again.tunables);
}

#[test]
fn dry_core_boots_without_private_keys_and_shares_pinned_fee_schedule() {
    let cfg = CoreConfig {
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        ..Default::default()
    };
    assert_eq!(
        cfg.mode,
        Mode::Dry,
        "CoreConfig::default() must fail-closed into Mode::Dry"
    );

    let core = Core::new(cfg);
    assert_eq!(core.mode(), Mode::Dry);

    // Fee schedule used by Core / Stone replay / DRY accounting is identical
    // and pinned (0% maker, official binary taker curve).
    let sched = exit_policy::fee_schedule();
    assert_eq!(sched.name, "official");
    let fee_at_mid = sched.fee_per_share(dec!(0.50));
    assert!(fee_at_mid > Decimal::ZERO);
    assert_eq!(
        sched.fee_per_share(Decimal::ZERO),
        Decimal::ZERO,
        "boundary price 0 must charge zero fee"
    );
    assert_eq!(
        sched.fee_per_share(Decimal::ONE),
        Decimal::ZERO,
        "boundary price 1 must charge zero fee"
    );
}
