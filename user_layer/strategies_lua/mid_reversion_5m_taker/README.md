# mid_reversion_5m_taker

High-volatility chop mid-band (`0.34–0.48`) confirmed-rebound Taker mean-reversion strategy designed to complement trend-following breakout takers.

- **Entry**: Confirmed-rebound Taker BUY on legs that overshoot downward (`>= 0.08` drop from 25s high) and confirm rebound (`>= 0.04` off 25s low, 15s spot `>= +3 bps`) while underlying spot has not broken out against the leg (`>= -6 bps` from open).
- **Profit Lock**: Relies on kernel 0%-fee `A + B < 1.00` opposite-leg profit-hedge Maker merge on snapbacks (`+25%` to `+45%`).
- **Protection**: `bk_thesis_death` cuts early if underlying spot breaks out `<= -18 bps` against the held leg with `>= 35s` remaining.
