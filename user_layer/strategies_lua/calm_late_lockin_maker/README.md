# calm_late_lockin_maker

[Normal / Calm (40-210s Left)] In tight-spread (<= $0.02) books, buys 0.50-0.74 value contracts backed by >= 5 bps open spot lead and >= 3 bps 15s spot acceleration as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Normal / Calm (40-210s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if s_open >= 5 and sr15 >= 3 and spread <= 0.02 then signal_ok = true end`
