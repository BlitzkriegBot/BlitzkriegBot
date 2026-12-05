# panic_rebound_rocket_maker

**Panic Violent Rebound Rocket Maker** — `Panic (30-235s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.42-0.86) catching >= 0.05 off-low book snaps backed by >= 12 bps (15s) & >= 3 bps (5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=37 (33/4), 89.2% WR, +48.60 (Tr +41.80 / Va +6.80), PF 3.09.
