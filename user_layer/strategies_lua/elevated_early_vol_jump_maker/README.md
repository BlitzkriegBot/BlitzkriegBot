# elevated_early_vol_jump_maker

**Elevated-Vol Early Opening Jump Maker** — `Elevated Early (150-275s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Early-round elevated-vol pure Maker (0.45-0.82) when 60s spot vol >= 14 bps and opening impulse hits >= 10 bps (15s) / >= 3 bps (5s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=54 (46/8), 83.3% WR, +$64.90 (Tr +$61.80 / Va +$3.10), PF 2.04.
