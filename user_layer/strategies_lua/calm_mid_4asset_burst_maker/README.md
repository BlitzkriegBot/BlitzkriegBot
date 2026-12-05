# calm_mid_4asset_burst_maker

**Mid-Round 4-Asset Synchronized Burst Maker** — `Normal Mid (60-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round pure Maker (0.46-0.85) firing when all 4 crypto spot feeds align >= 5 bps (15s) and target asset >= 7 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=63 (52/11), 82.5% WR, +$65.50 (Tr +$48.50 / Va +$17.00), PF 1.93.
