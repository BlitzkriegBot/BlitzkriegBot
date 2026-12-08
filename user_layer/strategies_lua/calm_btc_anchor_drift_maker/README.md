# BTC Anchor Drift Maker (`calm_btc_anchor_drift_maker`)

Single-best-asset BTC-anchored spot drift maker in golden 0.62-0.78 R:R band.

- Band: `0.62..0.78`, spread `<= 0.03`
- Window: `20..120s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
