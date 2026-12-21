# Laravel-Style Equivalent Refactor Baseline & Module DAG Contract

This document records the Phase 0 audit baseline on `gitea/main` (`d2a8ee7c`) and the Phase 1 target architecture contract guiding BlitzkriegBot's behavior-preserving, zero-cost refactors.

## Phase 0 Audit Baseline (`gitea/main` @ `d2a8ee7c`)

Scope: `core/blitzkrieg_core/src` (**437 `.rs` files, 235,154 lines**).

### Largest Modules (Refactor Hotspots)

| File | Lines | Primary Responsibility |
| --- | ---: | --- |
| `service/engine_cycle/evaluate.rs` | 3,611 | Engine tick & strategy evaluation cycle |
| `service/risk_admission/exit_jobs.rs` | 2,982 | Exit job execution & merge/hedge orchestration |
| `spot_panic/mod.rs` | 2,357 | Macro/micro regime detector & Smart Routing gates |
| `service/tests/risk_bottom_line_963_tests.rs` | 2,279 | Risk bottom-line integration test suite |
| `service/risk_admission/exits/maintenance.rs` | 2,081 | Exit maintenance & escalation sweeps |
| `engine/mod.rs` | 2,034 | Strategy engine host |
| `strategies/shadow_twin.rs` | 1,947 | Shadow twin strategy evaluator |
| `exit_policy/tests.rs` | 1,919 | Exit policy contract tests |
| `slow_mm.rs` | 1,819 | Slow market-making engine |
| `service/risk_admission/admission/mod.rs` | 1,785 | Order admission funnel (`place_gated`) |
| `ledger.rs` | 1,761 | Double-entry cash & reservation ledger |
| `engine/submit.rs` | 1,682 | Engine intent submission |
| `position/mod.rs` | 1,674 | Open/closed position book |
| `engine/evaluate.rs` | 1,637 | Strategy evaluation loop |

### Code Hygiene Metrics

| Metric | Count | Notes |
| --- | ---: | --- |
| `TODO` / `FIXME` / `HACK` | 4 | Very clean |
| `#[allow(dead_code)]` | 13 | Mostly frozen contract phases (`contracts/`, `event_contract.rs`, `store/mod.rs`); 2 in `service/accounts/audit.rs` |
| `#[allow(clippy::...)]` | 61 | Candidates for signature/DTO tightening |
| `.clone()` calls | 2,504 | Hotspots: `exits/maintenance.rs` (68), `lua_loader.rs` (66), `ome.rs` (65), `engine/submit.rs` (57), `exit_jobs.rs` (52) |
| `.unwrap()` calls | 2,424 | Concentrated in tests and invariants |
| `legacy` mentions | 442 | Compatibility layers & historical slot handling |
| `.lock()` calls | 541 | Hotspot: `market/host.rs` (51) |

### Frozen Equivalence Replay Corpus

Located in `data/archive/`:
- `events.20261220T104003Z.jsonl` (256 MB)
- `events.20261220T141741Z.jsonl` (256 MB)
- `events.20261220T180118Z.jsonl` (256 MB)
- `events.20261220T213847Z.jsonl` (256 MB)
- `events.20261221T003732Z.jsonl` (256 MB)
- `events.jsonl` (active rotating stream)

## Phase 1 Target Module DAG & Boundaries

Dependency direction is strictly **acyclic and downward**. Hot-path execution uses **static dispatch only** (zero `Box<dyn>`, zero VM, zero GC, zero blocking I/O).

```text
Assembly / Shell Layer (IPC, WebUI, TUI, Config, Env)
  │
  ▼
Application Service Layer (Core)
  ├─ admission/mod.rs        (Single authoritative place funnel + Intent Ledger + OME submit)
  │    └─ admission/pipeline.rs (5 statically dispatched, zero-cost admission stages)
  ├─ exits/ & exit_jobs.rs   (Stop-loss, take-profit, hedge-merge & escalation)
  ├─ engine_cycle/           (Tick evaluation & strategy routing)
  └─ accounts/audit.rs       (Ledger/reservation invariants & halt gates)
  │
  ▼
Domain / Risk / Pricing Layer (Pure Rust, Zero I/O)
  ├─ risk/                   (RiskConfig, Limits, Bulkhead, SoulBaseline, RejectionLog)
  ├─ spot_panic/             (Regime detector & Smart Routing quality/L2/EV gates)
  ├─ fair_value.rs           (Fast-slow spot plane & Asian TWAP Student-t4 fair value)
  ├─ exit_policy/            (Fee schedule, stop/TP ladders, hedge exit caps)
  ├─ position/ & ledger.rs   (Authoritative position & cash reservation accounting)
  └─ round_id.rs             (Single authoritative slot index <-> Unix ms conversion)
  │
  ▼
Contracts / API Layer (blitzkrieg_market_api & contracts/)
  └─ Shared DTOs, error codes, event envelopes, venue traits
```

## Core Authoritative Entry Points & DTOs

| Capability | Single Authoritative Entry | Key DTO / Enum |
| --- | --- | --- |
| Order submission | `Core::place` / `Core::place_outcome` → `Core::place_inner` → `Core::place_gated` | `OrderRequest`, `PlaceOutcome`, `CoreError` |
| Order rejection audit | `RejectionLog::record` (called once inside `place_inner`) | `RejectedOrderRecord` |
| Round slot conversion | `crate::round_id::{round_slot_index, round_start_ms, round_window_ms, round_end_ms}` | `i64`, `(i64, i64)` |
| Admission stage context | `admission::pipeline::AdmissionContext` | Stack-only Copy/value struct |
| Strategy contract | `strategies::EngineStrategy` (`Send + Sync`) | `StrategyCtx<'a>`, `StrategyExitIntent`, `HeldPosition` |
| Hedge regime state | `service::hedge_regime::HedgeRegimeGuard` | `HedgeMarketRegime`, `HedgeRegimeTransition` |
| Accounting audit gate | `Core::audit_entry_gate_for` | `AuditInput`, `AuditReport` |

## Non-Negotiable Redlines

1. **Zero Risk Weakening**: Every order submission funnels through `Core::place_inner` → `Core::place_gated`. Read-only mode, LossBreaker, account freeze, venue halts, global kill, and position/portfolio gates remain non-bypassable.
2. **Hot-Path Purity**: No dynamic dispatch (`Box<dyn>`), no GC/VM, no blocking disk/network I/O, and no unnecessary heap allocations inside the admission stages.
3. **Approved Hedge Policy**: Opposite-leg hedging serves both stop-loss and take-profit, with bounded loss-state hedge-merge preserved.
4. **Soul Baseline & Parity**: Unified `soul_baseline` with conservative cold-start caps; no local/VPS risk fork; identical strategy contract across backtest, dry-run, and live.
5. **Verification Gate**: Every refactor PR must pass Outbox `fast_gates` (all static checks, `cargo fmt --check`, `cargo clippy -D warnings`) and `test_pkg(blitzkrieg-core)` with `"ok": true`.
