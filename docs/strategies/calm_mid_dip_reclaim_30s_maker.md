---
title: "calm_mid_dip_reclaim_30s_maker"
description: "[Normal Mid (65-210s Left)] Mid-round pure Maker (0.44-0.82) buying >= 0.03 book dips during >= 10 bps (30s) spot trends with >= 2 bps (5s) confirmation. [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 30-150s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `calm_mid_dip_reclaim_30s_maker`

> **时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Normal Mid (65-210s Left)] Mid-round pure Maker (0.44-0.82) buying >= 0.03 book dips during >= 10 bps (30s) spot trends with >= 2 bps (5s) confirmation. [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 30-150s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,511（572 / 939） | **508（203 / 305）** | **2,019（775 / 1,244）** |
| **实测胜率 / 盈亏平衡** | 37.9% / 34.0% | **40.0% / 33.9%** | **38.4% / 34.0%** |
| **显著性（z-score）** | `+3.17σ` | **`+2.87σ`** | **`+4.18σ`** |
| **盈亏比（PF）** | 1.19 | **1.29** | **1.21** |
| **净利（Net PnL）** | +$17,533.8 | **+$8,740.1** | **+$26,274.0** |
| **单笔期望（EV）** | +$11.60 | **+$17.20** | **+$13.01** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s）（`Tail-50% Dip Rebound / V-Reversal`）——聚焦后半程（`30 ~ 150s`）深跌 V 反，彻底避开前半程噪音，平静档实证达 +3.95σ / +$25,166，单笔期望最高。

- **价格带**：`0.26 ~ 0.42` · **时间窗口**：`30s ~ 150s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 <= 35 and drop25 >= 0.04 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`30`** | `10` ~ `280` |
| `max_time_left` | `int` | **`150`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
