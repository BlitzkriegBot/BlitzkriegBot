# elevated_8bps_swarm_vol_maker

**Elevated-Vol 8bps Multi-Asset Swarm Maker** — `Elevated (40-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.46-0.87) when vol60 >= 12 bps, >= 3 assets clear >= 8 bps (15s), and self 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=49 (45/4), 89.8% WR, +75.20 (Tr +59.70 / Va +15.50), PF 3.31.
