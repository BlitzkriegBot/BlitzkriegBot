# elevated_eth_30s_vol_lead_maker

**Elevated-Vol ETH 30s Lead Maker** — `Elevated (40-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.48-0.87) when vol60 >= 12 bps, ETH 30s >= 14 bps, ETH 15s >= 7 bps, and self 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=43 (38/5), 88.4% WR, +70.60 (Tr +64.00 / Va +6.60), PF 3.19.
