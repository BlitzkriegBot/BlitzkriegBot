# elevated_tight_spread_vol_maker

**Elevated-Vol Tight-Spread Impulse Maker** — `Elevated (40-235s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol tight-spread Maker (spread <= 0.02, 0.46-0.88) when vol60 >= 13 bps, 15s >= 9 bps, 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=71 (60/11), 84.5% WR, +60.00 (Tr +55.20 / Va +4.80), PF 1.86.
