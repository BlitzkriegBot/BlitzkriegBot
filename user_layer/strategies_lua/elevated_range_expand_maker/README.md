# elevated_range_expand_maker

**Elevated-Vol Book Range-Expansion Maker** — `Elevated Volatility (50-210s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-volatility pure Maker (0.50-0.85) capturing >= 0.06 25s book range expansions backed by >= 10 bps (15s) and >= 10 bps open drift.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=42 (37/5), 85.7% WR, +$34.30 (Tr +$24.00 / Va +$10.30), PF 1.81.
