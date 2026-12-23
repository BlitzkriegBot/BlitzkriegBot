# z_drift_mid_5m_taker

Volatility-normalized Brownian z-score mid-band 5m taker specialist (`0.60–0.78`, `25–160s` left, `BTC/ETH/SOL/XRP`).

- **Target Regimes**: `Balanced`, `Trending`, `Divergence` (suppressed in `ChopWhipsaw`, `ThinBookStress`, and `HighVol`).
- **Entry**: `|z| = |sop| / (max(vol_floor_bps, v3 * 0.81) * sqrt(tl / 300)) >= min_z` (`1.15`) with aligned 30s/60s spot momentum (`>= 1.5 bps`) and marketable limit cap `min(px_max, ceil(best_ask, 0.01) + 0.01)`.
- **Thesis Death**: exits early when signed spot reverses `<= -6.0 bps` with `>= 25s` remaining; final `25s` rides to 0%-fee settlement.
