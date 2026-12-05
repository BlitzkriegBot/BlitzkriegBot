# panic_sharp_60s_trend_maker

**Panic 60s Sharp Crash/Rally Trend Maker** — `Extreme Panic (25-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt pure Maker (0.52-0.90) riding extreme 60s spot displacements (>= 25 bps) confirmed by 15s (>= 8 bps) and open (>= 15 bps).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=43 (39/4), 97.7% WR, +$60.60 (Tr +$54.80 / Va +$5.80), PF 8.21.
