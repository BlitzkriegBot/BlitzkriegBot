# calm_mid_30s_tri_sync_maker

**Mid-Round 30s Tri-Asset Sync Maker** — `Normal (60-215s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.48-0.86) when BTC+ETH+SOL all clear >= 10 bps (30s) and self 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=64 (53/11), 84.4% WR, +82.30 (Tr +52.20 / Va +30.10), PF 2.25.
