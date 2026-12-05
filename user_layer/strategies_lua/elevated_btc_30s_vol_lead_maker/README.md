# elevated_btc_30s_vol_lead_maker

**Elevated-Vol BTC 30s Lead Maker** — `Elevated (40-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.48-0.87) when BTC vol60 >= 10 bps, BTC 30s >= 13 bps, BTC 15s >= 7 bps, and self 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=82 (62/20), 87.8% WR, +113.00 (Tr +97.40 / Va +15.60), PF 2.63.
