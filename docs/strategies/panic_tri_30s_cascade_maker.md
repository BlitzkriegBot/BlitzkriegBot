---
title: "panic_tri_30s_cascade_maker"
description: "[Panic (25-240s Left)] Panic-exempt Maker (0.46-0.89) when BTC+ETH+SOL all surge >= 10 bps (30s), self 30s >= 16 bps, 5s >= 3 bps. [Mid-Round Contrarian Rebound: 0.26-0.42, 60-200s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `panic_tri_30s_cascade_maker`

> **时机档位**：第 2 档 · 中段箱体与共振反弹（60–210s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Panic (25-240s Left)] Panic-exempt Maker (0.46-0.89) when BTC+ETH+SOL all surge >= 10 bps (30s), self 30s >= 16 bps, 5s >= 3 bps. [Mid-Round Contrarian Rebound: 0.26-0.42, 60-200s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,819（662 / 1,157） | **786（306 / 480）** | **2,605（968 / 1,637）** |
| **实测胜率 / 盈亏平衡** | 36.4% / 33.8% | **38.9% / 33.9%** | **37.2% / 33.8%** |
| **显著性（z-score）** | `+2.30σ` | **`+3.01σ`** | **`+3.57σ`** |
| **盈亏比（PF）** | 1.12 | **1.25** | **1.16** |
| **净利（Net PnL）** | +$13,611.9 | **+$12,163.2** | **+$25,775.1** |
| **单笔期望（EV）** | +$7.48 | **+$15.47** | **+$9.89** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 2 档 · 中段箱体与共振反弹（60–210s）（`Mid-Round Contrarian Rebound`）——针对轮次中段（`60 ~ 210s`）箱体震荡与跨币情绪偏离，在 `0.25 ~ 0.44` 低价区承接急跌企稳反弹（25.6 天实证 +3.06σ）。

- **价格带**：`0.26 ~ 0.42` · **时间窗口**：`60s ~ 200s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if drop25 >= 0.06 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`60`** | `10` ~ `280` |
| `max_time_left` | `int` | **`200`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
