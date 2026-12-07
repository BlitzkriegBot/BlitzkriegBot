---
title: "whale_follow"
description: "Whale-follow for 5-minute binary rounds, market-side only: when a round is past its open (elapsed inside [entry_elapsed_min_sec, entry_elapsed_max_sec], default 90-240s of 300) and ONE leg's own mid has ESTABLISHED a direction (at/above min_entry_price 0.55, moved >= min_established_move 0.05 off the round-open reference, sitting AT its round running high) and reached that level as a PLATEAU, not a spike (|move over drift_window_sec 60s| <= max_drift_60s 0.10), lift that leg's ask once (band [0.55, 0.88]) and HOLD TO SETTLEMENT (holds_to_settlement; exits and breaks are always empty). The plateau-vs-spike wall is the evidence-pinned discriminator between mid-round continuation and top-ticking: on an unbiased 450-round BTC 5m tape corpus (real taker prints, gamma settlement truth) the EST shape runs WR 88.8% / EV +0.074 per share legacy (+0.068 official 0.07*p(1-p)), n=161, both chronological halves positive, while the same action entering mid-spike (|60s drift| >= 0.15) collapses to EV +0.012 legacy / +0.003 official (n=444) — the naive chase this package refuses is exactly lua_momentum's 7.5%-WR up leg. Whale anchors: 6meteor 9/9 BTC/ETH 5m main legs (tracker vs REDEEM truth, offsets 41-175s, VWAP 0.48-0.83, BUY-only), 5 independent wallets 8/8 the same day, and 267 distinct BUY-only whales (>= $300/round) on the tape whose offset-120-240s entries win 76.4% vs 63.9% early. Ceiling disclosed: there is NO on-chain whale feed in bk.* — the established level IS the proxy trigger; the round-open reference is the leg's own first fresh mid (a mid-round start leaves the leg unqualified, fail-closed); the drift gate needs a full 60s ring (fail-closed); the corpus is BTC 5m (assets tunable, round_sec rescales the window; other horizons untested). One attempt per condition and one opening per round; the manifest waives ONLY the kernel timing floor (timing_min_time_left_sec 60, the window's own edge) and keeps the momentum veto at full strength. Fail-closed on a missing fee schedule. Signal-only: the kernel adjudicates, sizes, funds-gates and posts every intent. Thesis death (issue 961 convergence, form B): declares BK_THESIS_DEATH_ENABLE = true — the stdlib default predicate (the held token's own bid reversed >= thesis_death_reversal_pct, default 25, sliding linearly to thesis_death_reversal_pct_tight, default 0 = off, as the round drains; or its quoting fields vanished/stale past thesis_death_stale_ms, default 30000) — enforced by the runtime as an unconditional same-tick full-taker close (exit_reason thesis_death_exit)."
---

# `whale_follow`

> **家族**：自定义状态机与聪明钱家族 · **波动率分档**：全波动率通用（All-Regime） · **版本**：`v1.2.0` · **来源**：`Original` · **状态**：**双半程正期望（H1+/H2+）**

Whale-follow for 5-minute binary rounds, market-side only: when a round is past its open (elapsed inside [entry_elapsed_min_sec, entry_elapsed_max_sec], default 90-240s of 300) and ONE leg's own mid has ESTABLISHED a direction (at/above min_entry_price 0.55, moved >= min_established_move 0.05 off the round-open reference, sitting AT its round running high) and reached that level as a PLATEAU, not a spike (|move over drift_window_sec 60s| <= max_drift_60s 0.10), lift that leg's ask once (band [0.55, 0.88]) and HOLD TO SETTLEMENT (holds_to_settlement; exits and breaks are always empty). The plateau-vs-spike wall is the evidence-pinned discriminator between mid-round continuation and top-ticking: on an unbiased 450-round BTC 5m tape corpus (real taker prints, gamma settlement truth) the EST shape runs WR 88.8% / EV +0.074 per share legacy (+0.068 official 0.07*p(1-p)), n=161, both chronological halves positive, while the same action entering mid-spike (|60s drift| >= 0.15) collapses to EV +0.012 legacy / +0.003 official (n=444) — the naive chase this package refuses is exactly lua_momentum's 7.5%-WR up leg. Whale anchors: 6meteor 9/9 BTC/ETH 5m main legs (tracker vs REDEEM truth, offsets 41-175s, VWAP 0.48-0.83, BUY-only), 5 independent wallets 8/8 the same day, and 267 distinct BUY-only whales (>= $300/round) on the tape whose offset-120-240s entries win 76.4% vs 63.9% early. Ceiling disclosed: there is NO on-chain whale feed in bk.* — the established level IS the proxy trigger; the round-open reference is the leg's own first fresh mid (a mid-round start leaves the leg unqualified, fail-closed); the drift gate needs a full 60s ring (fail-closed); the corpus is BTC 5m (assets tunable, round_sec rescales the window; other horizons untested). One attempt per condition and one opening per round; the manifest waives ONLY the kernel timing floor (timing_min_time_left_sec 60, the window's own edge) and keeps the momentum veto at full strength. Fail-closed on a missing fee schedule. Signal-only: the kernel adjudicates, sizes, funds-gates and posts every intent. Thesis death (issue 961 convergence, form B): declares BK_THESIS_DEATH_ENABLE = true — the stdlib default predicate (the held token's own bid reversed >= thesis_death_reversal_pct, default 25, sliding linearly to thesis_death_reversal_pct_tight, default 0 = off, as the round drains; or its quoting fields vanished/stale past thesis_death_stale_ms, default 30000) — enforced by the runtime as an unconditional same-tick full-taker close (exit_reason thesis_death_exit).

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v1.2.0`） |
| --- | --- | --- |
| **状态评级** | 双半程正期望 | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 192 笔（145 / 47） | **192 笔（145 / 47）** |
| **胜率（WR）** | 75.5% | **75.5%** |
| **盈亏比（Profit Factor）** | 1.19 | **1.19** |
| **总净利（Net PnL）** | +$878.1 | **+$878.1** |
| **前半程 H1 净利（34 轮）** | +$599.4 | **+$599.4** |
| **后半程 H2 净利（34 轮）** | +$278.7 | **+$278.7** |
| **单笔期望（EV / Trade）** | +$4.57 | **+$4.57** |
| **平均入场价 / 盈亏平衡胜率** | `0.725` / 72.5% | **`0.725` / 72.5%** |
| **胜率超额优势（WR − 盈亏平衡）** | +3.0% | **+3.0%** |
| **最大回撤（MDD）** | $412.0 | **$412.0** |

## 2. 策略逻辑与执行架构

### 核心算法机理（自定义模板）

实时监听 Polymarket 链上聪明钱 / 鲸鱼地址在当前 5 分钟轮次中的大额方向性下单，当同向累计资金流与盘口价格区间、点差和剩余时间满足门槛时，以 Maker/限价方式顺势跟随并持有至结算。

- **所属家族**：自定义状态机与聪明钱家族（`Custom State-Machine / Smart Money`）
- **波动率定位**：全波动率通用（All-Regime）
- **执行方式**：Taker / 限价
- **持有至结算**：是（Hold to Settlement，无中途割肉止损）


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

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+3.0 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
