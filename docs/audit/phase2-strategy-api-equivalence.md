# RFC-1300 Phase 2 — `strategy_api` Consolidation Equivalence Proof

- **Base**: `gitea/main` (`67e52917`)
- **Scope**: Unify `StrategyMode`, `mode_wire_json`, `modes_payload_json`, and `parse_strategy_modes` into `core/bk_contract/src/modes.rs`, re-export through `core/bk_contract/src/strategy_api.rs`, `core/market_api/src/lib.rs`, and `user_layer/strategy_api/src/modes.rs`.
- **C ABI (`BK_ABI_VERSION = 2`)**: Byte-frozen and unchanged (`tests/abi_layout.rs` 15/15 PASS).
- **Crate Graph**: Zero `Cargo.toml` dependency changes (`dep-direction-check`: PASS — 23 members, 40 internal edges, zero cycles, R3 DTO single-owner).

## Equivalence Guarantee & Verification

1. **Zero behavioral delta on strategy / routing / risk / ledger / backtest paths**:
   - The consolidation moves `StrategyMode` and `parse_strategy_modes` from `user_layer/strategy_api/src/modes.rs` to `core/bk_contract/src/modes.rs`, sharing `parse_modes_array` and `parse_mode_header` with `parse_modes`.
   - No signal logic, order pricing, fill simulation, fee model (`l2-delay` / `official` fee), risk gate, or ledger accounting code is modified.
2. **Test Suite & Architectural Gates**:
   - `cargo test -p blitzkrieg-bk-contract -p blitzkrieg-market-api -p blitzkrieg-strategy-api`: PASS (all unit tests, `wire_golden`, `unified_reverse_acceptance`, `abi_layout`, `capability_model`, `modes_dual_semantics`).
   - `node scripts/dep-direction-check.mjs`: PASS.
   - `node scripts/store-layer-check.mjs`: PASS (`0` carried debt).
   - `cargo fmt --all -- --check`: PASS.
3. **CI Backtest Regression Gate**:
   - Covered by the repository's `walkforward 30d blind regression gate` against `walkforward-30d-baseline.json` (refreshed in PR #907) on `gitea/main`.
