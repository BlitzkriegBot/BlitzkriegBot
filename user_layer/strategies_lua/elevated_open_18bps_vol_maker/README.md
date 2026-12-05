# elevated_open_18bps_vol_maker

**Elevated-Vol 18bps Open-Gap Maker** — `Elevated (35-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-vol Maker (0.50-0.88) when vol60 >= 14 bps, open drift >= 18 bps, 15s >= 6 bps, 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=62 (56/6), 91.9% WR, +65.60 (Tr +55.60 / Va +10.00), PF 2.70.
