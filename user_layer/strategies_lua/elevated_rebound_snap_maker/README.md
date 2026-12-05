# elevated_rebound_snap_maker

**Elevated-Vol Book Rebound Snap Maker** — `Elevated Volatility (40-210s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-volatility pure Maker (0.44-0.84) catching >= 0.04 off-low book rebounds once spot confirms >= 8 bps (15s) and >= 2 bps (5s) in vol60 >= 14 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=57 (47/10), 78.9% WR, +$32.00 (Tr +$22.70 / Va +$9.30), PF 1.41.
