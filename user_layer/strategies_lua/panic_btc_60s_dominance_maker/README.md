# panic_btc_60s_dominance_maker

**Panic BTC 60s Dominance Follow Maker** — `Panic (25-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.48-0.89) when BTC displaces >= 20 bps (60s) & >= 10 bps (15s) and asset 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=58 (52/6), 94.8% WR, +90.00 (Tr +81.00 / Va +9.00), PF 5.52.
