---
title: "elevated_dual_major_sync_maker"
description: "[Elevated Volatility (45-215s Left)] Elevated-volatility pure Maker (0.48-0.86) when BTC 60s vol >= 10 bps, BTC & ETH both surge >= 8 bps (15s), and asset confirms >= 2 bps (5s). [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 30-140s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `elevated_dual_major_sync_maker`

> **时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Elevated Volatility (45-215s Left)] Elevated-volatility pure Maker (0.48-0.86) when BTC 60s vol >= 10 bps, BTC & ETH both surge >= 8 bps (15s), and asset confirms >= 2 bps (5s). [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 30-140s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,376（518 / 858） | **616（243 / 373）** | **1,992（761 / 1,231）** |
| **实测胜率 / 盈亏平衡** | 37.6% / 33.9% | **39.4% / 33.9%** | **38.2% / 33.9%** |
| **显著性（z-score）** | `+2.92σ` | **`+2.92σ`** | **`+4.05σ`** |
| **盈亏比（PF）** | 1.18 | **1.27** | **1.21** |
| **净利（Net PnL）** | +$15,563.4 | **+$9,974.6** | **+$25,538.0** |
| **单笔期望（EV）** | +$11.31 | **+$16.19** | **+$12.82** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s）（`Tail-50% Dip Rebound / V-Reversal`）——聚焦后半程（`30 ~ 150s`）深跌 V 反，彻底避开前半程噪音，平静档实证达 +3.95σ / +$25,166，单笔期望最高。

- **价格带**：`0.26 ~ 0.42` · **时间窗口**：`30s ~ 140s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 >= 8 and drop25 >= 0.05 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`30`** | `10` ~ `280` |
| `max_time_left` | `int` | **`140`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
