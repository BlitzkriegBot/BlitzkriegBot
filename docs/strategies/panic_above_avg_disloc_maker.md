---
title: "panic_above_avg_disloc_maker"
description: "[Panic (25-230s Left)] Panic-exempt Maker (0.48-0.89) when mid exceeds 25s avg by >= 0.04 backed by >= 12 bps (15s) & >= 3 bps (5s). [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 60-150s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `panic_above_avg_disloc_maker`

> **时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Panic (25-230s Left)] Panic-exempt Maker (0.48-0.89) when mid exceeds 25s avg by >= 0.04 backed by >= 12 bps (15s) & >= 3 bps (5s). [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 60-150s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 691（252 / 439） | **440（175 / 265）** | **1,131（427 / 704）** |
| **实测胜率 / 盈亏平衡** | 36.5% / 33.9% | **39.8% / 34.0%** | **37.8% / 33.9%** |
| **显著性（z-score）** | `+1.45σ` | **`+2.55σ`** | **`+2.72σ`** |
| **盈亏比（PF）** | 1.13 | **1.28** | **1.18** |
| **净利（Net PnL）** | +$5,499.6 | **+$7,362.2** | **+$12,861.8** |
| **单笔期望（EV）** | +$7.96 | **+$16.73** | **+$11.37** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s）（`Tail-50% Dip Rebound / V-Reversal`）——聚焦后半程（`30 ~ 150s`）深跌 V 反，彻底避开前半程噪音，平静档实证达 +3.95σ / +$25,166，单笔期望最高。

- **价格带**：`0.26 ~ 0.42` · **时间窗口**：`60s ~ 150s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 >= 14 and drop25 >= 0.03 and rebound25 >= 0.02 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`60`** | `10` ~ `280` |
| `max_time_left` | `int` | **`150`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
