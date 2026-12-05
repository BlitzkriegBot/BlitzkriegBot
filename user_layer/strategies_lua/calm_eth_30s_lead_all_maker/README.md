# calm_eth_30s_lead_all_maker

**ETH 30s Lead Cross-Asset Maker** — `Normal (55-230s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round Maker (0.48-0.86) when ETH leads >= 14 bps (30s) & >= 7 bps (15s) and target 5s >= 2 bps.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=45 (37/8), 88.9% WR, +72.90 (Tr +61.20 / Va +11.70), PF 3.22.
