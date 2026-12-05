# panic_4asset_8bps_swarm_maker

**Panic 4-Asset 8bps Swarm Maker** — `Panic (25-245s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.45-0.88) when >= 3 assets clear >= 8 bps (15s) and self 30s >= 14 bps & 5s >= 3 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=47 (44/3), 91.5% WR, +70.10 (Tr +63.20 / Va +6.90), PF 3.61.
