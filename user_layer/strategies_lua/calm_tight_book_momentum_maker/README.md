# Tight Book Momentum Maker (`calm_tight_book_momentum_maker`)

Single-best-asset tight-spread (<= 0.02) confirmed momentum maker.

- Band: `0.68..0.82`, spread `<= 0.02`
- Window: `20..100s` (per-market `expires_at_ms` guarded)
- Exposure: single best asset per round (`(1 - bid) * 100 + sr30 + sr15`)
