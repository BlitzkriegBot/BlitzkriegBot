---
title: "panic_eth_60s_flush_sync_maker"
description: "[Panic (25-230s Left)] Panic-exempt Maker (0.48-0.89) when ETH displaces >= 22 bps (60s) & >= 10 bps (15s) and asset 5s >= 2 bps. [Tail-33% Favorite Lock-in: 0.80-0.96, 15-100s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `panic_eth_60s_flush_sync_maker`

> **时机档位**：第 4 档 · 尾盘 33% 胜率锁定（15–100s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Panic (25-230s Left)] Panic-exempt Maker (0.48-0.89) when ETH displaces >= 22 bps (60s) & >= 10 bps (15s) and asset 5s >= 2 bps. [Tail-33% Favorite Lock-in: 0.80-0.96, 15-100s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 2,583（2,356 / 227） | **1,182（1,084 / 98）** | **3,765（3,440 / 325）** |
| **实测胜率 / 盈亏平衡** | 91.2% / 89.7% | **91.7% / 89.6%** | **91.4% / 89.6%** |
| **显著性（z-score）** | `+2.61σ` | **`+2.36σ`** | **`+3.48σ`** |
| **盈亏比（PF）** | 1.21 | **1.29** | **1.23** |
| **净利（Net PnL）** | +$4,710.3 | **+$2,827.1** | **+$7,537.4** |
| **单笔期望（EV）** | +$1.82 | **+$2.39** | **+$2.00** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 4 档 · 尾盘 33% 胜率锁定（15–100s）（`Tail-33% Favorite Lock-in`）——在最后 100 秒内吃二元期权 Favorite-Longshot Bias（`0.80 ~ 0.96`, `sr30 >= 0`），双阶段均超 +2.2σ。

- **价格带**：`0.80 ~ 0.96` · **时间窗口**：`15s ~ 100s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if sr30 >= 0 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.96`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`15`** | `10` ~ `280` |
| `max_time_left` | `int` | **`100`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
