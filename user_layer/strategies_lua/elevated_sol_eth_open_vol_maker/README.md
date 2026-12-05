# elevated_sol_eth_open_vol_maker

**Elevated-Vol SOL+ETH Open Sync Maker** — `Elevated (40-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.46-0.86) when vol60 >= 12 bps, ETH & SOL open >= 12 bps, and self 15s >= 6 bps & 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=53 (45/8), 94.3% WR, +80.80 (Tr +76.50 / Va +4.30), PF 4.21.
