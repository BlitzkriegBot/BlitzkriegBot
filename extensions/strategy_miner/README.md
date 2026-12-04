# BlitzkriegBot Strategy Mining Engine (`blitzkrieg-strategy-miner`)

Standalone strategy mining & evolutionary generation plugin for BlitzkriegBot. It abstracts the empirical strategy discovery workflow into a reusable, closed-loop engine that pairs with **Shadow Engine**, **Shadow Evolution**, and **Smart Trading** (`execution_policy` + live `strategy.*` IPC).

## Architecture

1. **Corpus Cleaner & Regime Profiler (`corpus.rs`)**:
   - Filters raw mixed-cadence `data/archive/events*.jsonl` into clean single-family 300s/900s Polymarket corpora.
   - Safely trims L2 orderbooks (`b[-10:]` for ascending bids, `a[:10]` for ascending asks) without losing top-of-book depth.
   - Extracts 2-second microstructure snapshots (spot 5s/15s/30s/open momentum, 60s volatility, cross-asset BTC/ETH/SOL alignment, 25s book drop/range/mean, OBI) and exact binary settlement outcomes.
2. **Evolutionary Genome Engine (`genome.rs`)**:
   - Covers 8 distinct market regimes (`CalmLowVol`, `OpeningMicrostructure`, `MidRoundTrend`, `LateRoundSettlement`, `ElevatedVolatility`, `PanicExtremeVol`, `CrossAssetSync`, `UnderdogValue`).
   - Ships 27 curated regime seed genomes and mutates verified champions across generations (`genealogy.json`).
3. **Fast Empirical Pre-Screener (`screener.rs`)**:
   - Evaluates candidate genomes in milliseconds over the parsed corpus and selects a regime-diverse `+EV` top-N cohort.
4. **Compliant Lua Package Emitter & Signer (`emitter.rs`)**:
   - Emits complete `user_layer/strategies_lua/<id>/` packages: `strategy.lua` (with `common/decimal.lua` embedded byte-identically and explicit `bk_thesis_death`), `manifest.json` (exact SHA-256 + Shadow-Evolution-compatible `tunables`), `blueprint.json` v2, `README.md`, and `mining_provenance.json`.
5. **Authoritative Stone Backtest Verifier (`stone_verifier.rs`)**:
   - Executes real `blitzkrieg-core --engine --backtest` replay in parallel batches (`--max-daily-loss 10000 --max-daily-loss-pct 100`).
   - Enforces strict `+EV` gates (`min_trades`, `min_net_pnl_usd`, `min_ev_per_trade_usd`, `min_profit_factor`, `max_drawdown_usd`) and automatically prunes any candidate that fails verification.
6. **Closed-Loop IPC Bridge (`ipc_bridge.rs` & `pipeline.rs`)**:
   - Connects over Unix-domain-socket JSON-RPC 2.0 to a live `blitzkrieg-core` instance:
     - Reads active strategies (`strategy.list`), Shadow Evolution state (`shadow_evolution.status`), and Smart Execution policies (`execution_policy.list`).
     - Hot-reloads newly verified `+EV` Lua packages (`strategy.packages.reload`).
     - Opt-in enables verified winners (`strategy.enable`) and activates Shadow Evolution (`shadow_evolution.enable` + `shadow_evolution.set_auto`) so live parameter twins continuously self-evolve.

## Quick Start

### One-shot mining & real Stone verification
```bash
cargo run --release --bin blitzkrieg-strategy-miner -- \
  --archive-dir data/archive \
  --lua-strategy-dir user_layer/strategies_lua \
  --blitzkrieg-bin target/release/blitzkrieg-core \
  --state-dir data/strategy_miner \
  --max-candidates 24 --min-trades 3 --min-ev 0.01 --min-pf 1.10
```

### Continuous closed-loop daemon (with Shadow Engine, Shadow Evolution & Smart Trading)
```bash
blitzkrieg-strategy-miner \
  --archive-dir data/archive \
  --socket /tmp/blitzkrieg-core.sock \
  --auto-enable \
  --enable-shadow-evolution \
  --loop-interval-sec 3600
```
