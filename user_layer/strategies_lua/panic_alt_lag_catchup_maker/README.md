# panic_alt_lag_catchup_maker

**Panic Altcoin BTC-Lead Catchup Maker** — `Extreme Panic (30-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt pure Maker (0.42-0.84) on SOL/XRP when BTC flushes >= 16 bps (30s) & >= 10 bps (15s) and altcoin begins confirming (>= 2 bps in 5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=14 (12/2), 100.0% WR, +$36.80 (Tr +$28.60 / Va +$8.20), PF inf.
