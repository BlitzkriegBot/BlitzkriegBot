# Low Vol Leader Maker (`calm_low_vol_leader_maker`)

Single-best-asset low-volatility market leader maker with multi-asset consensus.

- Band: `0.66..0.82`, spread `<= 0.03`
- Window: `20..100s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
