---
title: "panic_v_reversal_maker"
description: "[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps), buys 0.50-0.78 contracts when both BTC open lead (>= 8 bps) and own open lead (>= 8 bps) align with BTC+ETH 15s momentum (>= 3 bps) as pure Maker. [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 60-150s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `panic_v_reversal_maker`

> **时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s） · **版本**：`v0.5.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps), buys 0.50-0.78 contracts when both BTC open lead (>= 8 bps) and own open lead (>= 8 bps) align with BTC+ETH 15s momentum (>= 3 bps) as pure Maker. [Tail-50% Dip Rebound / V-Reversal: 0.26-0.42, 60-150s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 673（244 / 429） | **431（173 / 258）** | **1,104（417 / 687）** |
| **实测胜率 / 盈亏平衡** | 36.3% / 33.8% | **40.1% / 34.0%** | **37.8% / 33.9%** |
| **显著性（z-score）** | `+1.33σ` | **`+2.69σ`** | **`+2.72σ`** |
| **盈亏比（PF）** | 1.12 | **1.30** | **1.19** |
| **净利（Net PnL）** | +$5,043.2 | **+$7,687.4** | **+$12,730.7** |
| **单笔期望（EV）** | +$7.49 | **+$17.84** | **+$11.53** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 3 档 · 尾部 50% 超跌反转（30–150s）（`Tail-50% Dip Rebound / V-Reversal`）——聚焦后半程（`30 ~ 150s`）深跌 V 反，彻底避开前半程噪音，平静档实证达 +3.95σ / +$25,166，单笔期望最高。

- **价格带**：`0.26 ~ 0.42` · **时间窗口**：`60s ~ 150s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 >= 14 and drop25 >= 0.04 and rebound25 >= 0.02 and sr5 >= -1 then signal_ok = true end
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
