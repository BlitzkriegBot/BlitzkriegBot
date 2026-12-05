# panic_range_break_snap_maker

**Panic Extreme Book Range-Break Maker** — `Extreme Panic (30-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt pure Maker (0.46-0.86) capturing >= 0.08 25s book dislocations backed by >= 12 bps (15s) and >= 3 bps (5s) spot follow-through.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=36 (33/3), 86.1% WR, +$41.10 (Tr +$34.00 / Va +$7.10), PF 2.39.
