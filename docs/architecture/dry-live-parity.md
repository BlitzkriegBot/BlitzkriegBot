# Dry / Live Parity & Unified Kernel Invariants

## Hard Rule: Zero Dry-Only Privileges or Relaxed Trading Rules

Dry and Live **MUST** execute 100% identical trading rules across the entire kernel. Any Dry-only exemption, relaxed risk check, or alternate trading rule is **strictly forbidden** — both in existing code and in all future PRs.

### What MUST Be Identical Between Dry and Live

1. **Order Admission & Risk Gates (`AdmissionPolicy`)**
   - `enforce_taker_liquidity_preflight`: always `true`.
   - `enforce_mm_shadow_gate_without_engine`: always `true`.
   - Strategy entry isolation (`CoreConfig::entry_isolated_strategies`): mode-agnostic; any isolated strategy blocks new entries identically in Dry and Live while preserving exit permissions.
2. **Position Sizing & Floor Skips (`SizingPolicy`)**
   - `ratchet_peak_only_when_flat`: always `true`.
   - `floor_skip_rule`: always `FloorSkipRule::SevereThrottleOnly`.
   - `warn_on_floor_skip`: always `true`.
3. **Escalation & Chase Slip Caps (`EscalationPolicy`)**
   - `default_entry_chase_slip_cap`: always `Some(0.08)` (8¢).
4. **Protective Exit Execution & Partial Fills**
   - `submit_exit_jobs` runs the exact same liquidity-aware partial exit path (`marketable_walk_up_to` with integer-share flooring) in both Dry and Live.
   - Dry's `LocalSimulator` enforces FAK partial-fill semantics on closing Taker SELLs, matching Live Polymarket's `SdkOrderType::FAK`.
   - `ExitExecutionController` and `ExitAuditLogger` are 100% mode-agnostic.

### What MAY Differ (Physical Execution Transport Only)

`KernelPolicies::from_config` is the **single composition boundary** where `Mode` is translated into orthogonal capability policies. `Mode` may only select physical execution/settlement transport mechanics:

- Execution backend: `ExecutionBackendKind::LocalSimulator` (Dry) vs `ExternalVenue` (Live) vs `RefuseAll` (ReadOnly).
- Cash authority: `CashAuthority::LocalBook` vs `CashAuthority::VenueSync`.
- Venue credentials requirement (`enforce_venue_credentials`), network reconcile grace windows (`single_order_empty_open_grace_ms`, `partial_fill_ghost_grace_ms`, `defensive_venue_cancel_on_ghost`), and on-chain NegRisk auto-merge capability.
- Persistence durability and journal namespace (`live` vs `dry` log separation).

### Code Review Checklist

- Reject any new `if mode == Mode::Live` / `if is_live` / `if is_dry` check inside trading logic, risk admission, sizing, escalation, or exit controllers.
- Reject any transitional Dry-only or grayscale-stage gating that forks Dry and Live trading behavior.
