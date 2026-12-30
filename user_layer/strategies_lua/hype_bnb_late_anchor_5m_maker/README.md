# hype_bnb_late_anchor_5m_maker

Dedicated HYPE & BNB 5m late-window settlement anchor 0%-fee passive Maker (`tl 20..120s`, `px 0.72..0.92`, `spread 0.01..0.12`) gated by spot displacement (`sop >= 10 bps`, `r30 >= 0 bps`), BTC macro alignment (`>= 5 bps`), and 120s book stability (`MAD <= 0.040`) with `-5 bps` spot-reversal thesis-death exit.
