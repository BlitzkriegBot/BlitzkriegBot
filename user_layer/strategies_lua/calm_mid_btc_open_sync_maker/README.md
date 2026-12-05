# calm_mid_btc_open_sync_maker

**Mid-Round BTC/ETH Open-Drift Sync Maker** — `Normal Mid (75-210s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round pure Maker (0.48-0.84) when both BTC and ETH hold >= 10 bps from round open and target asset moves >= 6 bps (15s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=60 (50/10), 85.0% WR, +$49.20 (Tr +$38.60 / Va +$10.60), PF 1.73.
