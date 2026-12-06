# panic_v_reversal_maker

[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps), buys 0.50-0.78 contracts when both BTC open lead (>= 8 bps) and own open lead (>= 8 bps) align with BTC+ETH 15s momentum (>= 3 bps) as pure Maker.

- **Version**: `0.2.0`
- **Regime**: Panic / High-Vol (25-190s Left)
- **Entry**: Pure 0%-fee Maker (`entry_maker: true`), holds to settlement (`holds_to_settlement: true`)
- **Signal**: `if vol60 >= 10 and btc_open >= 8 and s_open >= 8 and btc_sr15 >= 3 and eth_sr15 >= 3 then signal_ok = true end`
