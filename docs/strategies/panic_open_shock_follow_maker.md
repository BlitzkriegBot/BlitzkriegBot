---
title: "panic_open_shock_follow_maker"
description: "[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker. [Refactored: 0.45-0.72, 60-240s, spread<=0.03, H1+/H2+ verified]"
---

# `panic_open_shock_follow_maker`

> **家族**：5 秒极速脉冲与早期冲击家族 · **波动率分档**：高波动 / 恐慌（Panic） · **版本**：`v0.3.0` · **来源**：`PR #582` · **状态**：**双半程正期望（H1+/H2+）**

[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker. [Refactored: 0.45-0.72, 60-240s, spread<=0.03, H1+/H2+ verified]

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.3.0`） |
| --- | --- | --- |
| **状态评级** | 负期望 | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 10 笔（6 / 4） | **21 笔（17 / 4）** |
| **胜率（WR）** | 60.0% | **81.0%** |
| **盈亏比（Profit Factor）** | 0.81 | **2.17** |
| **总净利（Net PnL）** | -$76.3 | **+$468.1** |
| **前半程 H1 净利（34 轮）** | +$4.1 | **+$158.2** |
| **后半程 H2 净利（34 轮）** | -$80.4 | **+$309.9** |
| **单笔期望（EV / Trade）** | -$7.63 | **+$22.29** |
| **平均入场价 / 盈亏平衡胜率** | `0.680` / 68.0% | **`0.665` / 66.5%** |
| **胜率超额优势（WR − 盈亏平衡）** | -8.0% | **+14.5%** |
| **最大回撤（MDD）** | $214.1 | **$100.0** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**家族定位**：5 秒极速脉冲与早期冲击家族（`5s Flash Impulse / Early Shock`）——针对 BTC 5 秒现货爆发（`btc_sr5`）叠加目标币种 15 秒动量与开盘偏移，在盘口报价滞后于现货脉冲的数秒窗口内切入。

在每一轮 5 分钟二元合约中，策略仅在盘口与时间同时满足以下基础硬门槛后，才进入核心信号判定：

- **价格带**：`best_bid` 位于 **`0.45 ~ 0.72`**（避开 0.85+ 极低赔率追高区与 0.35 以下噪音区）
- **时间窗口**：距离本轮结算剩余 **`60s ~ 240s`**
- **点差上限**：`best_ask - best_bid <= 0.03`
- **单轮频控**：同一合约每轮最多入场 1 次，成交后持有至结算（`holds_to_settlement = true`）

**核心触发条件拆解**：

- 波动率下限过滤（`vol60` 60s 现货振幅），确保仅在具备足够波动动量的时段触发
- BTC 5 秒极速现货动量（bps）率先点火
- BTC 当前现货相对本轮开盘价保持同向领先（bps）
- 目标资产 15 秒现货动量（bps）确认短线加速
- 目标资产 5 秒瞬时斜率（`sr5`）防止在动量衰竭/反抽瞬间追高
- 目标资产相对本轮开盘价具备正向现货缓冲（bps）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_open_shock_follow_maker/strategy.lua`）：

```lua
if vol60 >= 6 and btc_sr5 >= 1.5 and sr15 >= 2 and s_open >= 2 and btc_open >= 2 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.45`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.72`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`60`** | `10` ~ `280` |
| `max_time_left` | `int` | **`240`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+14.5 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
