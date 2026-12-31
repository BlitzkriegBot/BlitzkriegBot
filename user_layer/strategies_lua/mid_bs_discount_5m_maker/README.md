# Mid-Band BS-Discount 5m Maker (`mid_bs_discount_5m_maker`)

- Role: Maker (post-only passive, 0% fee + maker rebate)
- Assets: `BTC,ETH,SOL,XRP,DOGE,BNB` (excludes `HYPE`)
- Smart Routing v3 niche: Normal/Elevated macro x (CalmRange | TrendClean | VolExpansion | ChopWhipsaw) x (DeadCalm | Active | HighVol) x (Range | TrendUp | Volatile)
- Window: `tl 120-280s`, `px 0.48-0.58` (Smart Routing `orthogonal_strategy_weight = 0.50`)
- Entry edge: `sop >= 6.0 bps`, `btc_align >= 2.0 bps`, `r15 >= 0.0 bps`, `max_spread <= 0.040`, `min_ask_depth >= 15`, `max_tok_mad <= 0.025`, `min_bs_edge >= 0.05`
- Thesis death: early-round guard (`td_min_tl = 240s`, strike reversal `<= -4.0 bps` or 15s return `<= -8.0 bps`); holds to settlement after `tl < 240s`
- Holds to settlement: `true`
