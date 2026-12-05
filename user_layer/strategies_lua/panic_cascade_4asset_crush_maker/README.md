# panic_cascade_4asset_crush_maker

**Panic Multi-Asset Cascade Crush Maker** — `Extreme Panic (25-250s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt pure Maker (0.45-0.88) firing during synchronized multi-asset cascades (>= 3 assets >= 10 bps in 15s, target >= 12 bps & 5s >= 3 bps).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=24 (21/3), 100.0% WR, +$48.60 (Tr +$41.70 / Va +$6.90), PF inf.
