# panic_sharp_30s_flush_maker

**Panic 30s Liquidity Flush Follow Maker** — `Extreme Panic (25-240s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt pure Maker (0.48-0.88) following violent 30s spot flushes (>= 18 bps) confirmed by 15s (>= 10 bps) and 5s (>= 2 bps).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=45 (39/6), 91.1% WR, +$47.70 (Tr +$44.70 / Va +$3.00), PF 2.57.
