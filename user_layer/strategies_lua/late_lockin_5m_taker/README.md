# Late Lock-In 5m Taker (`late_lockin_5m_taker`)

- Role: Taker (marketable FOK)
- Assets: `ALL`
- Smart Routing v3 niche: Normal/Elevated macro x (CalmRange | TrendClean | VolExpansion) x (DeadCalm | Active | HighVol) x (Range | TrendUp | Volatile)
- Window: `tl 15-105s`, `px 0.74-0.92`
- Entry edge: `sop >= 14.0 bps`, `max_tok_mad <= 0.025`, `min_bs_edge >= 0.03`, `max_spread <= 0.040`
- Thesis death: strike reversal `<= -5.0 bps` (`td_min_tl = 20s`)
- Holds to settlement: `true`
