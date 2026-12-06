# panic_btc_60s_dominance_maker

[Panic / High-Vol (20-190s Left)] During elevated volatility (vol60 >= 10 bps), buys 0.50-0.78 contracts backed by strong 60s spot drive (>= 10 bps), >= 8 bps open lead, and >= 3 bps 15s continuation as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Panic / High-Vol (20-190s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if vol60 >= 10 and s_open >= 8 and sr60 >= 10 and sr15 >= 3 then signal_ok = true end`
