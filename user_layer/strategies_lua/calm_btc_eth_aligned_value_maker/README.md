# BTC-ETH Aligned Value Maker (`calm_btc_eth_aligned_value_maker`)

Single-best-asset BTC/ETH aligned trend value maker in 0.64-0.78 band.

- Band: `0.64..0.78`, spread `<= 0.03`
- Window: `25..110s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
