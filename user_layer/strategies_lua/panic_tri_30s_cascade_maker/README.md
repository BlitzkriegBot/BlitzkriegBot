# panic_tri_30s_cascade_maker

**Panic Tri-Asset 30s Cascade Maker** — `Panic (25-240s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.46-0.89) when BTC+ETH+SOL all surge >= 10 bps (30s), self 30s >= 16 bps, 5s >= 3 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=52 (46/6), 84.6% WR, +34.70 (Tr +30.80 / Va +3.90), PF 1.64.
