---
title: "panic_open_shock_follow_maker"
description: "[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker. [Early-Round Shock Favorite: 0.80-0.96, 155-265s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `panic_open_shock_follow_maker`

> **时机档位**：第 1 档 · 开盘早期强势锁定（150–270s） · **版本**：`v0.5.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker. [Early-Round Shock Favorite: 0.80-0.96, 155-265s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 6,156（5,447 / 709） | **2,819（2,507 / 312）** | **8,975（7,954 / 1,021）** |
| **实测胜率 / 盈亏平衡** | 88.5% / 87.5% | **88.9% / 87.4%** | **88.6% / 87.4%** |
| **显著性（z-score）** | `+2.39σ` | **`+2.52σ`** | **`+3.40σ`** |
| **盈亏比（PF）** | 1.10 | **1.16** | **1.12** |
| **净利（Net PnL）** | +$7,089.8 | **+$5,070.7** | **+$12,160.5** |
| **单笔期望（EV）** | +$1.15 | **+$1.80** | **+$1.35** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 1 档 · 开盘早期强势锁定（150–270s）（`Early-Round Shock Favorite`）——针对开盘前 2.5 分钟（`150 ~ 270s`）现货已出现剧烈方向性冲击的合约，在 `0.78 ~ 0.95` 顺势锁定强势惯性（25.6 天 11,416 笔实证 +3.21σ）。

- **价格带**：`0.80 ~ 0.96` · **时间窗口**：`155s ~ 265s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if sr30 >= 2 and s_open >= 4 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.96`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`155`** | `10` ~ `280` |
| `max_time_left` | `int` | **`265`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
