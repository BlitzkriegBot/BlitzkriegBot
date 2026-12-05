# calm_tight_spread_burst_maker

**Tight-Spread 15s Spot Burst Maker** — `Normal (45-235s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Tight-spread Maker (spread <= 0.02, 0.46-0.86) capturing >= 9 bps (15s) and >= 3 bps (5s) bursts.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=52 (44/8), 92.3% WR, +84.60 (Tr +67.80 / Va +16.80), PF 4.20.
