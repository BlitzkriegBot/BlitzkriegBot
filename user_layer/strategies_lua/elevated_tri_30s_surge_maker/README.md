# elevated_tri_30s_surge_maker

**Elevated-Vol Tri-Asset 30s Surge Maker** — `Elevated (40-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.48-0.86) when vol60 >= 13 bps, BTC+ETH+SOL all >= 10 bps (30s), and 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=67 (56/11), 83.6% WR, +77.90 (Tr +61.20 / Va +16.70), PF 2.07.
