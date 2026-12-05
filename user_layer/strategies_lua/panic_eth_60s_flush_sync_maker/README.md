# panic_eth_60s_flush_sync_maker

**Panic ETH 60s Flush Sync Maker** — `Panic (25-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.48-0.89) when ETH displaces >= 22 bps (60s) & >= 10 bps (15s) and asset 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=26 (22/4), 96.2% WR, +48.70 (Tr +40.60 / Va +8.10), PF 10.55.
