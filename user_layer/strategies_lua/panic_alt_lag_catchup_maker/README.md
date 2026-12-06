# panic_alt_lag_catchup_maker

[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps) with active book range expansion (range25 >= $0.08), buys 0.48-0.76 contracts backed by >= 8 bps open lead and positive 15s/5s spot flow as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Panic / High-Vol (25-190s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if vol60 >= 10 and range25 >= 0.08 and s_open >= 8 and sr15 >= 3 and sr5 >= 1 then signal_ok = true end`
