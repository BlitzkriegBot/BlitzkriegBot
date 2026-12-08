# Steady Trend Value Maker (`calm_steady_trend_value_maker`)

Single-best-asset steady trend value maker targeting 0.60-0.76 R:R sweet spot.

- Band: `0.60..0.76`, spread `<= 0.03`
- Window: `30..120s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
