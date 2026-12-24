# early_impulse_5m_taker

Unified multi-asset early-round opening impulse 5m Taker specialist.

- **Window**: `155–265s` remaining (`35–145s` into each 5m round, orthogonal to late-confirm windows).
- **Entry**: `sop >= 12 bps` (`2.5x` on altcoins), `max(r30, r60) >= 5 bps` + `r30 >= 2 bps` persistence (never chase fading spikes), `v3 <= 85 bps`, 20s causal token-mid MAD `<= 0.025` (anti-whipsaw book gate), fail-closed BTC macro-alignment `>= 12 bps` on non-BTC assets, `best_ask in [0.60, 0.84]`, `spread <= 0.015`, `ask_depth >= 300`.
- **Exit**: `bk_thesis_death` on `-2 bps` spot reversal (`>= 25s` left) + kernel `A+B < 1.00` Merge lock and StopLoss.
