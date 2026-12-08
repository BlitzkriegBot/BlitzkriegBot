---
title: "calm_mid_30s_breakout_maker"
description: "[Normal Mid (70-210s Left)] Mid-round pure Maker (0.48-0.84) capturing sustained multi-horizon spot breakouts (30s >= 12 bps, 15s >= 7 bps, 5s >= 2 bps). [Mid-Round Contrarian Rebound: 0.26-0.42, 70-200s, spread<=0.03, 25.6d Train+Blind verified]"
---

# `calm_mid_30s_breakout_maker`

> **时机档位**：第 2 档 · 中段箱体与共振反弹（60–210s） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

[Normal Mid (70-210s Left)] Mid-round pure Maker (0.48-0.84) capturing sustained multi-horizon spot breakouts (30s >= 12 bps, 15s >= 7 bps, 5s >= 2 bps). [Mid-Round Contrarian Rebound: 0.26-0.42, 70-200s, spread<=0.03, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,786（659 / 1,127） | **599（234 / 365）** | **2,385（893 / 1,492）** |
| **实测胜率 / 盈亏平衡** | 36.9% / 34.0% | **39.1% / 33.9%** | **37.4% / 34.0%** |
| **显著性（z-score）** | `+2.60σ` | **`+2.68σ`** | **`+3.59σ`** |
| **盈亏比（PF）** | 1.14 | **1.26** | **1.17** |
| **净利（Net PnL）** | +$15,389.9 | **+$9,502.7** | **+$24,892.5** |
| **单笔期望（EV）** | +$8.62 | **+$15.86** | **+$10.44** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 2 档 · 中段箱体与共振反弹（60–210s）（`Mid-Round Contrarian Rebound`）——针对轮次中段（`60 ~ 210s`）箱体震荡与跨币情绪偏离，在 `0.25 ~ 0.44` 低价区承接急跌企稳反弹（25.6 天实证 +3.06σ）。

- **价格带**：`0.26 ~ 0.42` · **时间窗口**：`70s ~ 200s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

```lua
if vol60 <= 35 and drop25 >= 0.04 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`70`** | `10` ~ `280` |
| `max_time_left` | `int` | **`200`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
