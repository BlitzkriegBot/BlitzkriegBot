# panic_open_shock_follow_maker

[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Panic / High-Vol (25-210s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if vol60 >= 8 and s_open >= 6 and sr15 >= 4 and sr5 >= 1 then signal_ok = true end`
