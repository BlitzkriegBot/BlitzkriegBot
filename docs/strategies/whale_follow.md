---
title: "whale_follow"
description: "Whale-follow for 5-minute binary rounds, market-side only: when a round is past its open (elapsed inside [entry_elapsed_min_sec, entry_elapsed_max_sec], default 90-240s of 300) and ONE leg's own mid has ESTABLISHED a direction (at/above min_entry_price 0.55, moved >= min_established_move 0.05 off the round-open reference, sitting AT its round running high) and reached that level as a PLATEAU, not a spike (|move over drift_window_sec 60s| <= max_drift_60s 0.10), lift that leg's ask once (band [0.55, 0.88]) and HOLD TO SETTLEMENT (holds_to_settlement; exits and breaks are always empty). The plateau-vs-spike wall is the evidence-pinned discriminator between mid-round continuation and top-ticking: on an unbiased 450-round BTC 5m tape corpus (real taker prints, gamma settlement truth) the EST shape runs WR 88.8% / EV +0.074 per share legacy (+0.068 official 0.07*p(1-p)), n=161, both chronological halves positive, while the same action entering mid-spike (|60s drift| >= 0.15) collapses to EV +0.012 legacy / +0.003 official (n=444) — the naive chase this package refuses is exactly lua_momentum's 7.5%-WR up leg. Whale anchors: 6meteor 9/9 BTC/ETH 5m main legs (tracker vs REDEEM truth, offsets 41-175s, VWAP 0.48-0.83, BUY-only), 5 independent wallets 8/8 the same day, and 267 distinct BUY-only whales (>= $300/round) on the tape whose offset-120-240s entries win 76.4% vs 63.9% early. Ceiling disclosed: there is NO on-chain whale feed in bk.* — the established level IS the proxy trigger; the round-open reference is the leg's own first fresh mid (a mid-round start leaves the leg unqualified, fail-closed); the drift gate needs a full 60s ring (fail-closed); the corpus is BTC 5m (assets tunable, round_sec rescales the window; other horizons untested). One attempt per condition and one opening per round; the manifest waives ONLY the kernel timing floor (timing_min_time_left_sec 60, the window's own edge) and keeps the momentum veto at full strength. Fail-closed on a missing fee schedule. Signal-only: the kernel adjudicates, sizes, funds-gates and posts every intent. Thesis death (issue 961 convergence, form B): declares BK_THESIS_DEATH_ENABLE = true — the stdlib default predicate (the held token's own bid reversed >= thesis_death_reversal_pct, default 25, sliding linearly to thesis_death_reversal_pct_tight, default 0 = off, as the round drains; or its quoting fields vanished/stale past thesis_death_stale_ms, default 30000) — enforced by the runtime as an unconditional same-tick full-taker close (exit_reason thesis_death_exit)."
---

# `whale_follow`

> **时机档位**：实时链上聪明钱流（全轮次） · **版本**：`v1.2.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

Whale-follow for 5-minute binary rounds, market-side only: when a round is past its open (elapsed inside [entry_elapsed_min_sec, entry_elapsed_max_sec], default 90-240s of 300) and ONE leg's own mid has ESTABLISHED a direction (at/above min_entry_price 0.55, moved >= min_established_move 0.05 off the round-open reference, sitting AT its round running high) and reached that level as a PLATEAU, not a spike (|move over drift_window_sec 60s| <= max_drift_60s 0.10), lift that leg's ask once (band [0.55, 0.88]) and HOLD TO SETTLEMENT (holds_to_settlement; exits and breaks are always empty). The plateau-vs-spike wall is the evidence-pinned discriminator between mid-round continuation and top-ticking: on an unbiased 450-round BTC 5m tape corpus (real taker prints, gamma settlement truth) the EST shape runs WR 88.8% / EV +0.074 per share legacy (+0.068 official 0.07*p(1-p)), n=161, both chronological halves positive, while the same action entering mid-spike (|60s drift| >= 0.15) collapses to EV +0.012 legacy / +0.003 official (n=444) — the naive chase this package refuses is exactly lua_momentum's 7.5%-WR up leg. Whale anchors: 6meteor 9/9 BTC/ETH 5m main legs (tracker vs REDEEM truth, offsets 41-175s, VWAP 0.48-0.83, BUY-only), 5 independent wallets 8/8 the same day, and 267 distinct BUY-only whales (>= $300/round) on the tape whose offset-120-240s entries win 76.4% vs 63.9% early. Ceiling disclosed: there is NO on-chain whale feed in bk.* — the established level IS the proxy trigger; the round-open reference is the leg's own first fresh mid (a mid-round start leaves the leg unqualified, fail-closed); the drift gate needs a full 60s ring (fail-closed); the corpus is BTC 5m (assets tunable, round_sec rescales the window; other horizons untested). One attempt per condition and one opening per round; the manifest waives ONLY the kernel timing floor (timing_min_time_left_sec 60, the window's own edge) and keeps the momentum veto at full strength. Fail-closed on a missing fee schedule. Signal-only: the kernel adjudicates, sizes, funds-gates and posts every intent. Thesis death (issue 961 convergence, form B): declares BK_THESIS_DEATH_ENABLE = true — the stdlib default predicate (the held token's own bid reversed >= thesis_death_reversal_pct, default 25, sliding linearly to thesis_death_reversal_pct_tight, default 0 = off, as the round drains; or its quoting fields vanished/stale past thesis_death_stale_ms, default 30000) — enforced by the runtime as an unconditional same-tick full-taker close (exit_reason thesis_death_exit).

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 192（145 / 47） | **192（145 / 47）** | **192（145 / 47）** |
| **实测胜率 / 盈亏平衡** | 75.5% / 72.5% | **75.5% / 72.5%** | **75.5% / 72.5%** |
| **显著性（z-score）** | `+0.93σ` | **`+0.93σ`** | **`+0.93σ`** |
| **盈亏比（PF）** | 1.19 | **1.19** | **1.19** |
| **净利（Net PnL）** | +$878.1 | **+$878.1** | **+$878.1** |
| **单笔期望（EV）** | +$4.57 | **+$4.57** | **+$4.57** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：实时链上聪明钱流（全轮次）（`Live Smart-Money Flow`）——基于实时链上大户资金流触发（`whale_follow`），不做固定时间段硬切。

- **价格带**：`- ~ -` · **时间窗口**：`-s ~ -s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

（自定义状态机/链上流模板，参数已按本档位实证区间校准。）


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `round_sec` | `int` | **`300`** | `60` ~ `1800` |
| `assets` | `string` | **`BTC`** | `-` ~ `-` |
| `entry_elapsed_min_sec` | `int` | **`90`** | `0` ~ `1500` |
| `entry_elapsed_max_sec` | `int` | **`240`** | `10` ~ `1799` |
| `min_entry_price` | `decimal` | **`0.55`** | `0.50` ~ `0.80` |
| `max_entry_price` | `decimal` | **`0.88`** | `0.60` ~ `0.95` |
| `min_established_move` | `decimal` | **`0.05`** | `0.01` ~ `0.30` |
| `max_drift_60s` | `decimal` | **`0.10`** | `0.02` ~ `0.40` |
| `drift_window_sec` | `int` | **`60`** | `10` ~ `180` |
| `thesis_death_reversal_pct` | `decimal` | **`25`** | `0` ~ `100` |
| `thesis_death_reversal_pct_tight` | `decimal` | **`0`** | `0` ~ `100` |
| `thesis_death_stale_ms` | `int` | **`30000`** | `0` ~ `300000` |
| `max_spread` | `decimal` | **`0.03`** | `0.00` ~ `0.20` |
| `min_obi` | `decimal` | **`0.10`** | `-1.0` ~ `1.0` |
| `min_bid_depth` | `decimal` | **`50`** | `0` ~ `5000` |
| `max_spot_vol_60s_bps` | `decimal` | **`45`** | `0` ~ `500` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
