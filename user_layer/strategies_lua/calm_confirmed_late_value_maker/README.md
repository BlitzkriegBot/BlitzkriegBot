# Confirmed Late Value Maker (`calm_confirmed_late_value_maker`)

Single-best-asset late-window (15-75s) BTC + own-asset confirmed trend maker.

- Band: `0.72..0.84`, spread `<= 0.03`
- Window: `15..75s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
