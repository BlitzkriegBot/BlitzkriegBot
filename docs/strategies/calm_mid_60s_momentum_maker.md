---
title: "calm_mid_60s_momentum_maker"
description: "[Normal Mid (60-195s Left)] Mid-round pure Maker (0.50-0.86) riding 60s persistent spot trends (>= 12 bps) reinforced by 15s (>= 6 bps) and 5s (>= 2 bps) flow. [Tail-33% Favorite Lock-in: 0.80-0.96, 15-100s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `calm_mid_60s_momentum_maker`

> **时机档位**：第 4 档 · 尾盘 33% 胜率锁定（15–100s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Normal Mid (60-195s Left)] Mid-round pure Maker (0.50-0.86) riding 60s persistent spot trends (>= 12 bps) reinforced by 15s (>= 6 bps) and 5s (>= 2 bps) flow. [Tail-33% Favorite Lock-in: 0.80-0.96, 15-100s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 2,367（2,160 / 207） | **817（750 / 67）** | **3,184（2,910 / 274）** |
| **实测胜率 / 盈亏平衡** | 91.3% / 89.7% | **91.8% / 89.5%** | **91.4% / 89.6%** |
| **显著性（z-score）** | `+2.51σ` | **`+2.16σ`** | **`+3.25σ`** |
| **盈亏比（PF）** | 1.21 | **1.32** | **1.24** |
| **净利（Net PnL）** | +$4,298.9 | **+$2,171.0** | **+$6,470.0** |
| **单笔期望（EV）** | +$1.82 | **+$2.66** | **+$2.03** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 4 档 · 尾盘 33% 胜率锁定（15–100s）（`Tail-33% Favorite Lock-in`）——在最后 100 秒内吃二元期权 Favorite-Longshot Bias（`0.80 ~ 0.96`, `sr30 >= 0`），双阶段均超 +2.2σ。

- **价格带**：`0.80 ~ 0.96` · **时间窗口**：`15s ~ 100s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 <= 35 and sr30 >= 0 and sr5 >= -1 then signal_ok = true end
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
