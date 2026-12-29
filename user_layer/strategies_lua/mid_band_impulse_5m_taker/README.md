# mid_band_impulse_5m_taker

Latency-resilient mid-band fast-impulse 5m Taker targeting the balanced `0.55-0.76` binary ask zone across all tracked crypto assets (`BTC/ETH/SOL/XRP/DOGE/BNB/HYPE`).

- **Entry**: `tl 35-240s`, `ask 0.55-0.76`, `spread <= 0.04`, `ask_depth >= 30`, `:RAW` spot `|sop| >= 6 * scale bps`, `r5 >= 6 bps`, `r15 >= 0 bps`, BTC direction alignment (`>= 3.5 bps`), strict `+2c` marketable limit capped at `px_max = 0.76`.
- **Exit**: Hold-to-settlement paired with kernel mid-band stop protection and `-18 bps` (`* 1.5` alts) spot-reversal `bk_thesis_death`.
