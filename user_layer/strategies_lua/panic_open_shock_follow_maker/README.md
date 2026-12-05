# panic_open_shock_follow_maker

**Panic Early-Round Opening Shock Follow Maker** — `Extreme Panic Early (140-275s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Panic-exempt early pure Maker (0.45-0.84) capturing violent opening shocks (open >= 15 bps, 15s >= 12 bps, 5s >= 3 bps).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=41 (33/8), 87.8% WR, +$51.90 (Tr +$48.00 / Va +$3.90), PF 2.43.
