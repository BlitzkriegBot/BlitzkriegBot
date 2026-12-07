---
title: "calm_mid_30s_tri_sync_maker"
description: "[Normal / Calm (40-200s Left)] In calm mid-round windows, buys 0.50-0.74 value contracts when spot leads round open (>= 5 bps) with aligned 30s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker."
---

# `calm_mid_30s_tri_sync_maker`

> **家族**：多资产同步共振家族（3~4 币齐动） · **波动率分档**：低波动 / 平稳（Calm） · **版本**：`v0.2.0` · **来源**：`Original` · **状态**：**双半程正期望（H1+/H2+）**

[Normal / Calm (40-200s Left)] In calm mid-round windows, buys 0.50-0.74 value contracts when spot leads round open (>= 5 bps) with aligned 30s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker.

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.2.0`） |
| --- | --- | --- |
| **状态评级** | 双半程正期望 | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 29 笔（22 / 7） | **29 笔（22 / 7）** |
| **胜率（WR）** | 75.9% | **75.9%** |
| **盈亏比（Profit Factor）** | 1.59 | **1.59** |
| **总净利（Net PnL）** | +$415.0 | **+$415.0** |
| **前半程 H1 净利（34 轮）** | +$89.7 | **+$89.7** |
| **后半程 H2 净利（34 轮）** | +$325.3 | **+$325.3** |
| **单笔期望（EV / Trade）** | +$14.31 | **+$14.31** |
| **平均入场价 / 盈亏平衡胜率** | `0.682` / 68.2% | **`0.682` / 68.2%** |
| **胜率超额优势（WR − 盈亏平衡）** | +7.7% | **+7.7%** |
| **最大回撤（MDD）** | $200.0 | **$200.0** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**家族定位**：多资产同步共振家族（3~4 币齐动）（`Multi-Asset Swarm / Cascade`）——统计 BTC/ETH/SOL/XRP 四个资产 15 秒现货动量同时达标的数量（`aligned3 >= 3` 或 `4`），过滤单币假突破，仅在全市场共振时入场。

在每一轮 5 分钟二元合约中，策略仅在盘口与时间同时满足以下基础硬门槛后，才进入核心信号判定：

- **价格带**：`best_bid` 位于 **`0.50 ~ 0.74`**（避开 0.85+ 极低赔率追高区与 0.35 以下噪音区）
- **时间窗口**：距离本轮结算剩余 **`40s ~ 200s`**
- **点差上限**：`best_ask - best_bid <= 0.04`
- **单轮频控**：同一合约每轮最多入场 1 次，成交后持有至结算（`holds_to_settlement = true`）

**核心触发条件拆解**：

- 目标资产 30 秒现货动量（bps）确认趋势延续
- 目标资产 5 秒瞬时斜率（`sr5`）防止在动量衰竭/反抽瞬间追高
- 目标资产相对本轮开盘价具备正向现货缓冲（bps）

**源码核心信号表达式**（`user_layer/strategies_lua/calm_mid_30s_tri_sync_maker/strategy.lua`）：

```lua
if s_open >= 5 and sr30 >= 4 and sr5 >= 1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.50`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.74`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`40`** | `10` ~ `280` |
| `max_time_left` | `int` | **`200`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.04`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+7.7 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
