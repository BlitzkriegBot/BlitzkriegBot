# calm_tight_spread_30s_trend_maker

**Tight-Spread 30s Trend Maker** — `Normal (40-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Tight-spread Maker (spread <= 0.02, 0.48-0.88) riding >= 12 bps (30s) and >= 6 bps (15s) trends.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=90 (72/18), 87.8% WR, +105.60 (Tr +81.00 / Va +24.60), PF 2.41.
