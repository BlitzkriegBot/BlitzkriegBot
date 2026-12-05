# elevated_consensus_surge_maker

**Elevated-Vol 3-Asset Consensus Surge Maker** — `Elevated Volatility (55-225s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Elevated-volatility pure Maker (0.48-0.85) when vol60 >= 15 bps, >= 3 assets align >= 5 bps (15s), and target surges >= 9 bps (15s) & >= 10 bps (30s).
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=50 (43/7), 82.0% WR, +$39.20 (Tr +$23.20 / Va +$16.00), PF 1.69.
