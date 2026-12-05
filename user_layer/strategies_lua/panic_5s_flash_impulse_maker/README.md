# panic_5s_flash_impulse_maker

**Panic 5s Flash Impulse Maker** — `Panic (25-250s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt Maker (0.45-0.88) capturing violent 5s flash moves (>= 7 bps) aligned with >= 12 bps (15s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=28 (21/7), 96.4% WR, +46.60 (Tr +32.90 / Va +13.70), PF 9.79.
