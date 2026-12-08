# Dual Confirm Value Maker (`calm_dual_confirm_value_maker`)

Single-best-asset dual BTC + own-asset trend confirmation value maker.

- Band: `0.64..0.80`, spread `<= 0.03`
- Window: `25..120s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
