# thin_book_spread_5m_maker

Microstructure-triggered 5m post-only Maker strategy designed for thin-book wide-spread regimes (`spread ∈ [0.02, 0.07]`), naturally covering BNB, DOGE, HYPE, and XRP without hardcoding asset names while staying orthogonal to tight-spread BTC/ETH markets.

- **Entry**: `min(best_bid + 0.01, best_ask - 0.01)` (post-only Maker, 0% fee + rebate) in `[0.80, 0.89]`, `tl ∈ [25, 140]s`, unconditional calm-book stability gate (`120s MAD < 0.015`, non-falling `net >= -0.01`, not `TrendDown`, `min_book_samples >= 3`) + `spot v3 <= 35 bps` (blocks `Volatile` whipsaw & `TrendDown` adverse selection), `|sop| >= max(10 bps, 3.0 * vol30_bps)`, `r30 >= 0`, fail-closed `btc_align >= 6 bps`.
- **Exit**: `bk_thesis_death` on spot reversal `<= -4 bps` with `>= 25s` left; final 25s rides to 0%-fee settlement.
