# calm_mid_8bps_swarm_maker

**Mid-Round 8bps Multi-Asset Swarm Maker** — `Normal (50-235s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.46-0.86) when >= 3 assets surge >= 8 bps (15s) and self 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=50 (46/4), 88.0% WR, +68.30 (Tr +52.80 / Va +15.50), PF 2.69.
