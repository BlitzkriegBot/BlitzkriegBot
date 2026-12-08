# Trend Pullback Entry Maker (`calm_trend_pullback_entry_maker`)

Single-best-asset strong-trend value entry in 0.58-0.74 band.

- Band: `0.58..0.74`, spread `<= 0.03`
- Window: `30..120s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
