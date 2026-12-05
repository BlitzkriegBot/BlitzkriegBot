# calm_open_15s_impulse_maker

**Early-Round 15s Spot Impulse Maker** — `Normal Early (160-275s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Early-round pure Maker (0.46-0.82) entering when 15s spot impulse >= 10 bps, 5s >= 3 bps, and open drift >= 6 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=54 (44/10), 85.2% WR, +$72.60 (Tr +$64.80 / Va +$7.80), PF 2.28.
