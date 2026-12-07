---
title: "panic_flight_winner_maker"
description: "[Panic / Extreme Volatility (vol60 >= 25 bps)] During extreme volatility (vol60 >= 25 bps), enters 0.60-0.92 surviving favorite backed by >= 10 bps open spot lead as pure Maker."
---

# `panic_flight_winner_maker`

> **家族**：双主流现货共振家族（15s / 30s） · **波动率分档**：高波动 / 恐慌（Panic） · **版本**：`v0.1.0` · **来源**：`Original` · **状态**：**双半程正期望（H1+/H2+）**

[Panic / Extreme Volatility (vol60 >= 25 bps)] During extreme volatility (vol60 >= 25 bps), enters 0.60-0.92 surviving favorite backed by >= 10 bps open spot lead as pure Maker.

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.1.0`） |
| --- | --- | --- |
| **状态评级** | 双半程正期望 | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 13 笔（12 / 1） | **13 笔（12 / 1）** |
| **胜率（WR）** | 92.3% | **92.3%** |
| **盈亏比（Profit Factor）** | 1.80 | **1.80** |
| **总净利（Net PnL）** | +$79.9 | **+$79.9** |
| **前半程 H1 净利（34 轮）** | +$40.8 | **+$40.8** |
| **后半程 H2 净利（34 轮）** | +$39.1 | **+$39.1** |
| **单笔期望（EV / Trade）** | +$6.15 | **+$6.15** |
| **平均入场价 / 盈亏平衡胜率** | `0.873` / 87.3% | **`0.873` / 87.3%** |
| **胜率超额优势（WR − 盈亏平衡）** | +5.0% | **+5.0%** |
| **最大回撤（MDD）** | $100.0 | **$100.0** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**家族定位**：双主流现货共振家族（15s / 30s）（`BTC+ETH Dual-Major Spot Sync`）——利用 BTC 与 ETH 现货同时领先开盘价（`btc_open`、`eth_open`）与目标币种 15s/30s 动量共振，在盘口概率尚未充分定价前以 Maker 限价挂单承接顺势方向。

在每一轮 5 分钟二元合约中，策略仅在盘口与时间同时满足以下基础硬门槛后，才进入核心信号判定：

- **价格带**：`best_bid` 位于 **`0.6 ~ 0.92`**（避开 0.85+ 极低赔率追高区与 0.35 以下噪音区）
- **时间窗口**：距离本轮结算剩余 **`20s ~ 210s`**
- **点差上限**：`best_ask - best_bid <= 0.06`
- **单轮频控**：同一合约每轮最多入场 1 次，成交后持有至结算（`holds_to_settlement = true`）

**核心触发条件拆解**：

- 波动率下限过滤（`vol60` 60s 现货振幅），确保仅在具备足够波动动量的时段触发
- 目标资产相对本轮开盘价具备正向现货缓冲（bps）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_flight_winner_maker/strategy.lua`）：

```lua
if vol60 >= 25 and s_open >= 10 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.6`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.92`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`20`** | `10` ~ `280` |
| `max_time_left` | `int` | **`210`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.06`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+5.0 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
