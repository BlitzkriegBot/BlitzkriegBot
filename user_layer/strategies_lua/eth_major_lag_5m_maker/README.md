# ETH/Major Spot-Lag 5m Maker (`eth_major_lag_5m_maker`)

- Role: Maker (post-only passive)
- Assets: `ETH,BTC,BNB`
- Smart Routing v3 niche: Normal macro x (CalmRange | TrendClean) x (DeadCalm | Active) x (Range | TrendUp)
- Window: `tl 45-180s`, `px 0.84-0.92`
- Entry edge: `sop >= 18.0 bps`, `max_tok_mad <= 0.010`, `min_bs_edge >= 0.02`, `max_spread <= 0.050`
- Thesis death: strike reversal `<= -6.0 bps` (`td_min_tl = 25s`)
- Holds to settlement: `true`
