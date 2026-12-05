# calm_sol_open_lead_maker

**SOL+ETH Open-Drift Sync Maker** — `Normal (50-220s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.46-0.86) when ETH & SOL open drift >= 12 bps and target 15s >= 6 bps & 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=50 (41/9), 92.0% WR, +63.90 (Tr +57.60 / Va +6.30), PF 2.93.
