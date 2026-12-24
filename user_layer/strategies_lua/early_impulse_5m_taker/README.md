# early_impulse_5m_taker

Unified multi-asset early-round opening impulse 5m Taker specialist.

- **Window**: `155–265s` remaining (`35–145s` into each 5m round, orthogonal to late-confirm windows).
- **Entry**: `sop >= 10 bps` (`1.25x` on altcoins), `max(r30, r60) >= 5 bps`, BTC macro-alignment `>= 4 bps` on non-BTC assets, `best_ask in [0.60, 0.86]`, `spread <= 0.04`.
- **Exit**: `bk_thesis_death` on `-8 bps` spot reversal (`>= 25s` left) + kernel `A+B < 1.00` Merge lock and StopLoss.
