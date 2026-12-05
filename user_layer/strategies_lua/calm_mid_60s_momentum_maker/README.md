# calm_mid_60s_momentum_maker

**Mid-Round 60s Persistent Momentum Maker** — `Normal Mid (60-195s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round pure Maker (0.50-0.86) riding 60s persistent spot trends (>= 12 bps) reinforced by 15s (>= 6 bps) and 5s (>= 2 bps) flow.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=84 (66/18), 79.8% WR, +$42.10 (Tr +$11.60 / Va +$30.50), PF 1.38.
