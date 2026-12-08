---
title: "calm_late_lockin_maker"
description: "[Normal / Calm (35-110s Left)] In tight-spread (<= $0.02) calm books (vol60 <= 35 bps), buys 0.58-0.72 value contracts backed by >= 10 bps open spot lead, >= 5 bps 15s & >= 2 bps 5s acceleration, and >= 4 bps BTC open alignment as pure Maker. [Tail-20% Ultra-Late Lock-in: 0.80-0.96, 15-60s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `calm_late_lockin_maker`

> **时机档位**：第 5 档 · 极限尾盘 20% 锁定（15–65s） · **版本**：`v0.6.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Normal / Calm (35-110s Left)] In tight-spread (<= $0.02) calm books (vol60 <= 35 bps), buys 0.58-0.72 value contracts backed by >= 10 bps open spot lead, >= 5 bps 15s & >= 2 bps 5s acceleration, and >= 4 bps BTC open alignment as pure Maker. [Tail-20% Ultra-Late Lock-in: 0.80-0.96, 15-60s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,499（1,364 / 135） | **440（416 / 24）** | **1,939（1,780 / 159）** |
| **实测胜率 / 盈亏平衡** | 91.0% / 89.9% | **94.5% / 89.8%** | **91.8% / 89.8%** |
| **显著性（z-score）** | `+1.44σ` | **`+3.31σ`** | **`+2.84σ`** |
| **盈亏比（PF）** | 1.15 | **2.00** | **1.28** |
| **净利（Net PnL）** | +$2,002.0 | **+$2,389.6** | **+$4,391.6** |
| **单笔期望（EV）** | +$1.34 | **+$5.43** | **+$2.26** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 5 档 · 极限尾盘 20% 锁定（15–65s）（`Tail-20% Ultra-Late Lock-in`）——在最后 1 分钟（`15 ~ 65s`）锁定高确定性胜方（`0.80 ~ 0.95`），8 天盲测胜率 92.8%、PF 达 1.61。

- **价格带**：`0.80 ~ 0.96` · **时间窗口**：`15s ~ 60s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 <= 35 and sr30 >= 0 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.96`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`15`** | `10` ~ `280` |
| `max_time_left` | `int` | **`60`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
