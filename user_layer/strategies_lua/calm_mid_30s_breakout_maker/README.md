# calm_mid_30s_breakout_maker

**Mid-Round 30s Spot Breakout Maker** — `Normal Mid (70-210s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round pure Maker (0.48-0.84) capturing sustained multi-horizon spot breakouts (30s >= 12 bps, 15s >= 7 bps, 5s >= 2 bps).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=64 (52/12), 82.8% WR, +$61.40 (Tr +$45.10 / Va +$16.30), PF 1.81.
