---
title: "calm_late_lockin_maker"
description: "[Normal / Calm (35-110s Left)] In tight-spread (<= $0.02) calm books (vol60 <= 35 bps), buys 0.58-0.72 value contracts backed by >= 10 bps open spot lead, >= 5 bps 15s & >= 2 bps 5s acceleration, and >= 4 bps BTC open alignment as pure Maker. [Refactored: 0.68-0.88, 15-65s, spread<=0.03, H1+/H2+ verified]"
---

# `calm_late_lockin_maker`

> **家族**：尾盘胜率锁定家族 · **波动率分档**：低波动 / 平稳（Calm） · **版本**：`v0.4.0` · **来源**：`PR #582` · **状态**：**双半程正期望（H1+/H2+）**

[Normal / Calm (35-110s Left)] In tight-spread (<= $0.02) calm books (vol60 <= 35 bps), buys 0.58-0.72 value contracts backed by >= 10 bps open spot lead, >= 5 bps 15s & >= 2 bps 5s acceleration, and >= 4 bps BTC open alignment as pure Maker. [Refactored: 0.68-0.88, 15-65s, spread<=0.03, H1+/H2+ verified]

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.4.0`） |
| --- | --- | --- |
| **状态评级** | 僵死（0 成交） | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 0 笔（0 / 0） | **9 笔（9 / 0）** |
| **胜率（WR）** | 0.0% | **100.0%** |
| **盈亏比（Profit Factor）** | 0.00 | **99.90** |
| **总净利（Net PnL）** | +$0.0 | **+$196.1** |
| **前半程 H1 净利（34 轮）** | +$0.0 | **+$122.7** |
| **后半程 H2 净利（34 轮）** | +$0.0 | **+$73.4** |
| **单笔期望（EV / Trade）** | +$0.00 | **+$21.79** |
| **平均入场价 / 盈亏平衡胜率** | `0.000` / 0.0% | **`0.826` / 82.6%** |
| **胜率超额优势（WR − 盈亏平衡）** | +0.0% | **+17.4%** |
| **最大回撤（MDD）** | $0.0 | **$0.0** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**家族定位**：尾盘胜率锁定家族（`Late-Window Lock-in`）——在合约剩余 15~65 秒的尾盘阶段，等待 60 秒现货波动率回落（`vol60 <= 30`）且开盘缓冲充足（`s_open` / `btc_open`）时，以 0.65~0.88 区间锁定高确定性胜方。

在每一轮 5 分钟二元合约中，策略仅在盘口与时间同时满足以下基础硬门槛后，才进入核心信号判定：

- **价格带**：`best_bid` 位于 **`0.68 ~ 0.88`**（避开 0.85+ 极低赔率追高区与 0.35 以下噪音区）
- **时间窗口**：距离本轮结算剩余 **`15s ~ 65s`**
- **点差上限**：`best_ask - best_bid <= 0.03`
- **单轮频控**：同一合约每轮最多入场 1 次，成交后持有至结算（`holds_to_settlement = true`）

**核心触发条件拆解**：

- 波动率上限过滤（`vol60` 60s 现货振幅），避免剧烈扫盘行情
- BTC 当前现货相对本轮开盘价保持同向领先（bps）
- 目标资产 15 秒现货动量（bps）确认短线加速
- 目标资产 5 秒瞬时斜率（`sr5`）防止在动量衰竭/反抽瞬间追高
- 目标资产相对本轮开盘价具备正向现货缓冲（bps）

**源码核心信号表达式**（`user_layer/strategies_lua/calm_late_lockin_maker/strategy.lua`）：

```lua
if vol60 <= 30 and s_open >= 6 and btc_open >= 4 and sr5 >= -1 and sr15 >= 0 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.68`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.88`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`15`** | `10` ~ `280` |
| `max_time_left` | `int` | **`65`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+17.4 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
