# mid_reversion_5m_taker

High-volatility chop mid-band (`0.34–0.56`) 0%-fee Maker mean-reversion strategy designed to complement trend-following breakout takers.

- **Entry**: 0%-fee Maker BUY on legs that overshoot downward (`>= 0.07` drop from 25s high) and show initial rebound (`>= 0.01` off 25s low) while underlying spot has not broken out against the leg.
- **Profit Lock**: Relies on kernel 0%-fee `A + B < 1.00` opposite-leg profit-hedge Maker merge on snapbacks (`+25%` to `+45%`).
- **Protection**: `bk_thesis_death` cuts early if underlying spot breaks out `<= -18 bps` against the held leg with `>= 35s` remaining.
