---
title: "mid_spot_accel_maker"
description: "[Mid-Round Trend (60-170s Left)] In mid-round (60-170s left), enters 0.56-0.74 pure Maker (spread <= $0.03) when open spot >= 14 bps with multi-horizon 30s/15s/5s acceleration (>= 8/7/3 bps), BTC 15s confirmation (>= 4 bps), and vol60 <= 40 bps. [Early-Round Shock Favorite: 0.80-0.96, 155-265s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `mid_spot_accel_maker`

> **时机档位**：第 1 档 · 开盘早期强势锁定（150–270s） · **版本**：`v0.5.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Mid-Round Trend (60-170s Left)] In mid-round (60-170s left), enters 0.56-0.74 pure Maker (spread <= $0.03) when open spot >= 14 bps with multi-horizon 30s/15s/5s acceleration (>= 8/7/3 bps), BTC 15s confirmation (>= 4 bps), and vol60 <= 40 bps. [Early-Round Shock Favorite: 0.80-0.96, 155-265s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 6,551（5,781 / 770） | **2,917（2,587 / 330）** | **9,468（8,368 / 1,100）** |
| **实测胜率 / 盈亏平衡** | 88.2% / 87.2% | **88.7% / 87.2%** | **88.4% / 87.2%** |
| **显著性（z-score）** | `+2.50σ` | **`+2.46σ`** | **`+3.45σ`** |
| **盈亏比（PF）** | 1.10 | **1.15** | **1.12** |
| **净利（Net PnL）** | +$7,671.0 | **+$5,046.5** | **+$12,717.4** |
| **单笔期望（EV）** | +$1.17 | **+$1.73** | **+$1.34** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 1 档 · 开盘早期强势锁定（150–270s）（`Early-Round Shock Favorite`）——针对开盘前 2.5 分钟（`150 ~ 270s`）现货已出现剧烈方向性冲击的合约，在 `0.78 ~ 0.95` 顺势锁定强势惯性（25.6 天 11,416 笔实证 +3.21σ）。

- **价格带**：`0.80 ~ 0.96` · **时间窗口**：`155s ~ 265s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if sr30 >= 2 and s_open >= 0 and sr5 >= -1 then signal_ok = true end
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
