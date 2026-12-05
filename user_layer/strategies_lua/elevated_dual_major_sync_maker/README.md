# elevated_dual_major_sync_maker

**Elevated-Vol BTC+ETH Dual Major Sync Maker** — `Elevated Volatility (45-215s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-volatility pure Maker (0.48-0.86) when BTC 60s vol >= 10 bps, BTC & ETH both surge >= 8 bps (15s), and asset confirms >= 2 bps (5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=42 (35/7), 88.1% WR, +$71.30 (Tr +$43.00 / Va +$28.30), PF 3.33.
