# calm_open_18bps_trend_maker

**Persistent Open-Gap 18bps Trend Maker** — `Normal (45-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.50-0.88) when round open drift >= 18 bps with >= 6 bps (15s) and >= 2 bps (5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=72 (62/10), 90.3% WR, +66.90 (Tr +50.20 / Va +16.70), PF 2.20.
