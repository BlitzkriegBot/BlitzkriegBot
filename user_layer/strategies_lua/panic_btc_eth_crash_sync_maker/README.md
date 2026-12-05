# panic_btc_eth_crash_sync_maker

**Panic BTC+ETH Crash Sync Maker** — `Panic (25-240s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.48-0.88) when BTC & ETH both displace >= 12 bps (15s) and self 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=18 (13/5), 88.9% WR, +24.50 (Tr +13.60 / Va +10.90), PF 3.15.
