---
title: "elevated_rebound_snap_maker"
description: "[Elevated Volatility (40-210s Left)] Elevated-volatility pure Maker (0.44-0.84) catching >= 0.04 off-low book rebounds once spot confirms >= 8 bps (15s) and >= 2 bps (5s) in vol60 >= 14 bps. [Refactored: 0.42-0.72, 50-210s, spread<=0.03, H1+/H2+ verified]"
---

# `elevated_rebound_snap_maker`

> **家族**：回撤反弹与 V 型反转家族 · **波动率分档**：中高波动（Elevated） · **版本**：`v0.2.0` · **来源**：`PR #582` · **状态**：**双半程正期望（H1+/H2+）**

[Elevated Volatility (40-210s Left)] Elevated-volatility pure Maker (0.44-0.84) catching >= 0.04 off-low book rebounds once spot confirms >= 8 bps (15s) and >= 2 bps (5s) in vol60 >= 14 bps. [Refactored: 0.42-0.72, 50-210s, spread<=0.03, H1+/H2+ verified]

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.2.0`） |
| --- | --- | --- |
| **状态评级** | 负期望 | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 14 笔（7 / 7） | **27 笔（23 / 4）** |
| **胜率（WR）** | 50.0% | **85.2%** |
| **盈亏比（Profit Factor）** | 0.64 | **3.46** |
| **总净利（Net PnL）** | -$250.8 | **+$984.8** |
| **前半程 H1 净利（34 轮）** | +$63.3 | **+$388.5** |
| **后半程 H2 净利（34 轮）** | -$314.1 | **+$596.3** |
| **单笔期望（EV / Trade）** | -$17.91 | **+$36.47** |
| **平均入场价 / 盈亏平衡胜率** | `0.653` / 65.3% | **`0.632` / 63.2%** |
| **胜率超额优势（WR − 盈亏平衡）** | -15.3% | **+22.0%** |
| **最大回撤（MDD）** | $314.1 | **$200.0** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**家族定位**：回撤反弹与 V 型反转家族（`Dip Reclaim / V-Reversal`）——捕捉盘口在 25 秒窗口内发生短期超卖回撤（`drop25`）后出现实质性反弹（`rebound25`），且现货 30 秒动量（`sr30`）、开盘偏移（`s_open`）与 5 秒斜率（`sr5`）同步转正的二次确认买点。

在每一轮 5 分钟二元合约中，策略仅在盘口与时间同时满足以下基础硬门槛后，才进入核心信号判定：

- **价格带**：`best_bid` 位于 **`0.42 ~ 0.72`**（避开 0.85+ 极低赔率追高区与 0.35 以下噪音区）
- **时间窗口**：距离本轮结算剩余 **`50s ~ 210s`**
- **点差上限**：`best_ask - best_bid <= 0.03`
- **单轮频控**：同一合约每轮最多入场 1 次，成交后持有至结算（`holds_to_settlement = true`）

**核心触发条件拆解**：

- 波动率下限过滤（`vol60` 60s 现货振幅），确保仅在具备足够波动动量的时段触发
- 盘口 25s 窗口内先出现回撤（`drop25`）
- 盘口自 25s 局部低点出现有效反弹（`rebound25`），拒绝接飞刀
- 目标资产 30 秒现货动量（bps）确认趋势延续
- 目标资产 5 秒瞬时斜率（`sr5`）防止在动量衰竭/反抽瞬间追高
- 目标资产相对本轮开盘价具备正向现货缓冲（bps）

**源码核心信号表达式**（`user_layer/strategies_lua/elevated_rebound_snap_maker/strategy.lua`）：

```lua
if vol60 >= 4 and drop25 >= 0.02 and rebound25 >= 0.01 and sr30 >= 4 and s_open >= 2 and sr5 >= 1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.42`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.72`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`50`** | `10` ~ `280` |
| `max_time_left` | `int` | **`210`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+22.0 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
