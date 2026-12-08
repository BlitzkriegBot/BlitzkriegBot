---
title: "elevated_early_vol_jump_maker"
description: "[Elevated Early (150-275s Left)] Early-round elevated-vol pure Maker (0.45-0.82) when 60s spot vol >= 14 bps and opening impulse hits >= 10 bps (15s) / >= 3 bps (5s). [Early-Round Shock Favorite: 0.80-0.96, 155-265s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `elevated_early_vol_jump_maker`

> **时机档位**：第 1 档 · 开盘早期强势锁定（150–270s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Elevated Early (150-275s Left)] Early-round elevated-vol pure Maker (0.45-0.82) when 60s spot vol >= 14 bps and opening impulse hits >= 10 bps (15s) / >= 3 bps (5s). [Early-Round Shock Favorite: 0.80-0.96, 155-265s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 6,356（5,613 / 743） | **2,902（2,573 / 329）** | **9,258（8,186 / 1,072）** |
| **实测胜率 / 盈亏平衡** | 88.3% / 87.3% | **88.7% / 87.2%** | **88.4% / 87.3%** |
| **显著性（z-score）** | `+2.45σ` | **`+2.37σ`** | **`+3.36σ`** |
| **盈亏比（PF）** | 1.10 | **1.15** | **1.11** |
| **净利（Net PnL）** | +$7,394.2 | **+$4,833.3** | **+$12,227.5** |
| **单笔期望（EV）** | +$1.16 | **+$1.67** | **+$1.32** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 1 档 · 开盘早期强势锁定（150–270s）（`Early-Round Shock Favorite`）——针对开盘前 2.5 分钟（`150 ~ 270s`）现货已出现剧烈方向性冲击的合约，在 `0.78 ~ 0.95` 顺势锁定强势惯性（25.6 天 11,416 笔实证 +3.21σ）。

- **价格带**：`0.80 ~ 0.96` · **时间窗口**：`155s ~ 265s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 >= 8 and sr30 >= 2 and s_open >= 0 and sr5 >= -1 then signal_ok = true end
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
