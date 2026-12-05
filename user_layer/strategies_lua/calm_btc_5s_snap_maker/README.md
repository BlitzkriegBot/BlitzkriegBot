# calm_btc_5s_snap_maker

**BTC-Anchored 5s Snap Maker** — `Normal (55-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.48-0.86) when BTC flashes >= 4 bps (5s) & >= 8 bps (15s) and target confirms >= 4 bps (15s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=66 (61/5), 87.9% WR, +90.00 (Tr +72.50 / Va +17.50), PF 2.88.
