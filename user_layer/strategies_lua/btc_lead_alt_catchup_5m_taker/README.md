# BTC-Lead Alt Catch-Up 5m Taker (`btc_lead_alt_catchup_5m_taker`)

- Role: Taker (marketable FOK)
- Assets: `ETH,SOL,XRP,DOGE,BNB,HYPE`
- Smart Routing v3 niche: Normal macro x (CalmRange | TrendClean | VolExpansion) x (DeadCalm | Active | HighVol) x (Range | TrendUp | Volatile)
- Window: `tl 40-185s`, `px 0.82-0.90`
- Entry edge: `sop >= 8.0 bps`, `max_tok_mad <= 0.012`, `min_bs_edge >= 0.02`, `max_spread <= 0.040`
- Thesis death: strike reversal `<= -6.0 bps` (`td_min_tl = 25s`)
- Holds to settlement: `true`
