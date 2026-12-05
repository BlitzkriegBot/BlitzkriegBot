# elevated_btc_eth_open_vol_maker

**Elevated-Vol BTC+ETH Open-Drift Maker** — `Elevated (45-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.48-0.86) when vol60 >= 12 bps, BTC & ETH open >= 10 bps, and self 15s >= 7 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=59 (51/8), 91.5% WR, +79.30 (Tr +64.90 / Va +14.40), PF 3.15.
