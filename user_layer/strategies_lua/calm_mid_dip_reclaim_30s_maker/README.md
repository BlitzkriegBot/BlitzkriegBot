# calm_mid_dip_reclaim_30s_maker

**Mid-Round 30s Trend Dip-Reclaim Maker** — `Normal Mid (65-210s Left)`

- **Execution**: Pure 0%-fee Maker entry (`entry_maker = true`) + `@almach` hold-to-settlement (`holds_to_settlement = true`, `bk_thesis_death = false`).
- **Signal**: Mid-round pure Maker (0.44-0.82) buying >= 0.03 book dips during >= 10 bps (30s) spot trends with >= 2 bps (5s) confirmation.
- **107-Round 5m OOS Backtest (50/50 Train/Val, 10 shares, conservative touch-fill)**: N=83 (61/22), 77.1% WR, +$65.20 (Tr +$54.50 / Va +$10.70), PF 1.54.
