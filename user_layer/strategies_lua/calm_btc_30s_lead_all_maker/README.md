# calm_btc_30s_lead_all_maker

**BTC 30s Lead Cross-Asset Maker** — `Normal (55-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.48-0.86) when BTC leads >= 12 bps (30s) & >= 7 bps (15s) and target 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=88 (66/22), 87.5% WR, +109.80 (Tr +89.80 / Va +20.00), PF 2.43.
