# calm_mid_spot_drift_maker

[Normal / Calm (35-200s Left)] Buys 0.46-0.72 contracts after a >= $0.04 25s quote pullback while spot still leads round open (>= 6 bps) and 5s momentum turns positive (>= 1 bps) as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Normal / Calm (35-200s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if s_open >= 6 and drop25 >= 0.04 and sr5 >= 1 then signal_ok = true end`
