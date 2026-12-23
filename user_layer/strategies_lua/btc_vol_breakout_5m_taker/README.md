# btc_vol_breakout_5m_taker

BTC elevated-volatility momentum breakout 5m taker specialist (`0.62–0.92`, `25–210s` left, `BTC` primary).

- **Target Regimes**: `Balanced`, `VolSqueeze`, `Trending`, `Divergence`, and `HighVol` (suppressed in `ChopWhipsaw` and `ThinBookStress`).
- **Entry**: 3m realized range `v3 >= 14 bps`, `|sop| >= 8 bps`, aligned 30s/60s spot impulse `>= 4 bps`, marketable limit cap `min(px_max, ceil(best_ask, 0.01) + 0.01)`.
- **Thesis Death**: exits early when signed spot reverses `<= -8.0 bps` with `>= 25s` remaining; final `25s` rides to 0%-fee settlement.
