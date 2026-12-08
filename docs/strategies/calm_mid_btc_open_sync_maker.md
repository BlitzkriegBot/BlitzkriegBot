---
title: "calm_mid_btc_open_sync_maker"
description: "[Normal Mid (60-180s Left)] Mid-round pure Maker (0.54-0.74, spread <= $0.03) when BTC & ETH hold >= 12 bps from round open, target holds >= 10 bps open with >= 6 bps (15s) & >= 2 bps (5s) momentum, BTC 15s >= 4 bps, and vol60 <= 38 bps. [Early-Round Shock Favorite: 0.80-0.95, 155-265s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `calm_mid_btc_open_sync_maker`

> **时机档位**：第 1 档 · 开盘早期强势锁定（150–270s） · **版本**：`v0.5.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Normal Mid (60-180s Left)] Mid-round pure Maker (0.54-0.74, spread <= $0.03) when BTC & ETH hold >= 12 bps from round open, target holds >= 10 bps open with >= 6 bps (15s) & >= 2 bps (5s) momentum, BTC 15s >= 4 bps, and vol60 <= 38 bps. [Early-Round Shock Favorite: 0.80-0.95, 155-265s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 6,294（5,536 / 758） | **2,813（2,486 / 327）** | **9,107（8,022 / 1,085）** |
| **实测胜率 / 盈亏平衡** | 88.0% / 86.9% | **88.4% / 86.8%** | **88.1% / 86.9%** |
| **显著性（z-score）** | `+2.55σ` | **`+2.41σ`** | **`+3.46σ`** |
| **盈亏比（PF）** | 1.10 | **1.15** | **1.12** |
| **净利（Net PnL）** | +$7,751.7 | **+$4,906.4** | **+$12,658.1** |
| **单笔期望（EV）** | +$1.23 | **+$1.74** | **+$1.39** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 1 档 · 开盘早期强势锁定（150–270s）（`Early-Round Shock Favorite`）——针对开盘前 2.5 分钟（`150 ~ 270s`）现货已出现剧烈方向性冲击的合约，在 `0.78 ~ 0.95` 顺势锁定强势惯性（25.6 天 11,416 笔实证 +3.21σ）。

- **价格带**：`0.80 ~ 0.95` · **时间窗口**：`155s ~ 265s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if sr30 >= 2 and s_open >= 0 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.95`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`155`** | `10` ~ `280` |
| `max_time_left` | `int` | **`265`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
