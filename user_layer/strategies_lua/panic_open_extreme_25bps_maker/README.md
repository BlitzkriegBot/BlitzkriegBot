# panic_open_extreme_25bps_maker

**Panic Extreme 25bps Open-Gap Maker** — `Panic (25-240s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.50-0.90) when round open displacement exceeds >= 25 bps with >= 8 bps (15s) & >= 2 bps (5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=54 (48/6), 94.4% WR, +53.00 (Tr +46.20 / Va +6.80), PF 3.28.
