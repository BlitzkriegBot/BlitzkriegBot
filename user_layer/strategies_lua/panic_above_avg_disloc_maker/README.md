# panic_above_avg_disloc_maker

**Panic Above-Avg Book Dislocation Maker** — `Panic (25-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.48-0.89) when mid exceeds 25s avg by >= 0.04 backed by >= 12 bps (15s) & >= 3 bps (5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=31 (28/3), 90.3% WR, +38.40 (Tr +33.40 / Va +5.00), PF 3.02.
