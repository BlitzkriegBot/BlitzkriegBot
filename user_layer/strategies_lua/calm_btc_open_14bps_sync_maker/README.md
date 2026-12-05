# calm_btc_open_14bps_sync_maker

**BTC 14bps Open-Drift Sync Maker** — `Normal (45-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.48-0.87) when BTC open drift >= 14 bps, BTC 15s >= 6 bps, and target 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=78 (64/14), 85.9% WR, +70.90 (Tr +51.90 / Va +19.00), PF 1.91.
