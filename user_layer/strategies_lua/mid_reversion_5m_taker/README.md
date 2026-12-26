# mid_reversion_5m_taker

High-volatility chop mid-band (`0.34–0.46` ask) confirmed-rebound Taker mean-reversion strategy designed to complement trend-following breakout takers.

- **Entry**: Confirmed-rebound Taker BUY (`ask ∈ [0.34, 0.46]`, `spread <= 0.015`, `ask_depth >= 300`, `taker_px = min(max_px, ask + 0.01)`) on overshoots (`drop25 >= 0.08`, `rebound25 >= 0.04`, `sr15 >= +3 bps` on BTC; `2.0x` book and `3.5x` spot-rebound scaling plus active BTC rebound `>= +6 bps` on alts), capped at 1 cross-asset fill per round.
- **Profit Lock**: Relies on kernel 0%-fee `A + B < 1.00` opposite-leg profit-hedge Maker merge (`120% / 65% / 15pp` comfort zone) preserving right-tail convexity.
- **Protection**: Kernel `40%` holder stop cap matches mid-band R:R, and `bk_thesis_death` cuts early if underlying spot breaks out `<= -18 bps` (`-27 bps` on alts) against the held leg with `>= 35s` remaining.
