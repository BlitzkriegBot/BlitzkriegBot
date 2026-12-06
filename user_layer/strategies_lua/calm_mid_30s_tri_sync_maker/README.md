# calm_mid_30s_tri_sync_maker

[Normal / Calm (40-200s Left)] In calm mid-round windows, buys 0.50-0.74 value contracts when spot leads round open (>= 5 bps) with aligned 30s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Normal / Calm (40-200s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if s_open >= 5 and sr30 >= 4 and sr5 >= 1 then signal_ok = true end`
