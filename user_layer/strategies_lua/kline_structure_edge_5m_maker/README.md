# kline_structure_edge_5m_maker

First strategy consuming the unified `bk.features(asset)` Market Feature Interface.

## Thesis
- **K-line Structure**: Requires warmed-up 1m/5m synthetic bars (`bar_count_1m >= min_bars_1m`), clean 5m Kaufman trend efficiency (`trend_efficiency_5m >= min_eff`), directional 1m body (`cur_body_ratio_1m * dir >= min_cur_body`), bounded adverse wick (`<= max_adv_wick`), 30m VWAP alignment, and non-parabolic ATR ratio (`vol_squeeze_ratio <= max_vol_squeeze`).
- **Binary Pricing & L2 Microstructure**: Enters only when Polymarket's L2 book underprices the realized-volatility binary fair probability (`book_mispricing_bps * dir >= min_mispricing_bps`) with supportive L2 OBI skew (`obi_skew * dir >= min_obi_skew`).
- **Execution**: 0%-fee passive Maker posting inside the spread (`min(best_bid + 0.01, best_ask - 0.01)` when spread >= 2c, else `best_bid`).
- **Thesis Death**: Unconditional taker exit when underlying spot reverses through round strike (`spot_from_open_bps * dir <= td_rev_bps * scale`) with `>= td_min_tl` remaining.
