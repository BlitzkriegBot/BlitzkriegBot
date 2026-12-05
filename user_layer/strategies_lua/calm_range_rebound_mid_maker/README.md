# calm_range_rebound_mid_maker

**Mid-Round Range + Rebound Maker** — `Normal (55-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.46-0.85) when 25s book range >= 0.05, rebound >= 0.025, 15s >= 8 bps, and 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=86 (69/17), 80.2% WR, +78.20 (Tr +56.20 / Va +22.00), PF 1.77.
