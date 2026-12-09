# late_favorite

Near-settlement BTC favorite strategy (`user_layer/strategies_lua/late_favorite/`).
With 30–60 seconds remaining in a 5-minute round, buys the BTC side priced
inside `0.85–0.92` once spread, OBI, bid depth, 60s spot volatility, dynamic
spot buffer, and confirmation duration all pass, then holds to settlement
(guarded by `bid + mid` confirmed `bk_thesis_death`). One attempt per condition
per round; a fill or cancel is not re-entered.

The registry id is `late_favorite`. The loader does not require a `lua_`
prefix; the directory name must equal `manifest.name`.

`DRY_RUN` stays `true` by default, and the package is not in the default
enabled set. Enable per account in the WebUI Strategies page, or pass
`--enable-strategy late_favorite` directly to `blitzkrieg-core`.

## Factory Tunables (`manifest.json` & `strategy.lua`)

| tunable | default | meaning |
|---|---|---|
| `maker_entry` | `0` | `0` = taker at the ask (`late-taker`); `1` = post-only bid cancelled below `min_time_left` |
| `min_px` / `max_px` | `0.85` / `0.92` | inclusive entry price band |
| `min_time_left` / `max_time_left` | `30` / `60` | seconds remaining entry window |
| `max_spread` | `0.03` | maximum allowed top-of-book spread |
| `min_spot_bps` | `10` | minimum spot lead over round open (dynamically raised to `max(min_spot_bps, 0.5 * spot_range_60s_bps)`) |
| `max_spot_vol_60s_bps` | `45` | 60s spot range cap (bps); halts new entries at/above threshold |
| `min_obi` | `0.15` | minimum orderbook imbalance |
| `min_bid_depth` | `50` | minimum bid-side depth (shares) |
| `confirm_ms` | `2000` | continuous signal confirmation duration (ms) |
| `thesis_exit_bid` | `0` | absolute thesis-death bid floor (`0` = disabled) |
| `thesis_exit_drop_pct` | `25` | relative drop (%) from entry triggering thesis-death exit when both `best_bid` and `mid` breach (`35` Lua fallback if omitted) |
| `thesis_exit_confirm_ms` | `3000` | continuous breach confirmation duration (ms) |

## Evaluation & Scope

- Designed for **5-minute (`300s`)** rounds as part of the 64-strategy
  `SpotPanicGuard` smart-routed pool (`Normal` / `Elevated` regimes; halted in
  `Panic` and `Unsure`).
- Always evaluate with the official Stone backtest engine
  (`blitzkrieg-core --backtest --backtest-mode verify --round-sec 300`) on real
  5m L2 archives — never on outdated 15m 3-level test fixtures or third-party
  re-implementations.
- See `docs/late-favorite.md` and `docs/strategy-ev-refactor-report.md` for
  historical audit corrections and full documentation.
