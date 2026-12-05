# elevated_btc_5s_vol_snap_maker

**Elevated-Vol BTC 5s Snap Maker** — `Elevated (45-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.48-0.87) when BTC vol60 >= 10 bps, BTC 5s >= 4 bps, BTC 15s >= 8 bps, self 15s >= 4 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=68 (64/4), 88.2% WR, +92.90 (Tr +77.10 / Va +15.80), PF 2.94.
