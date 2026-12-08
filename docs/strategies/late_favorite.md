---
title: "late_favorite"
description: "Near-settlement favorite (BTC only). With 45-60 seconds left, buy the BTC side whose touch is inside 0.85-0.96 and hold it to settlement. One attempt per condition per round; a fill or a cancel is not re-entered. maker_entry 0 (default) crosses the ask as a taker (order reason late-taker). maker_entry 1 rests a post-only bid at the touch and cancels it once time_left falls below min_time_left. Not in the default enabled set. The strategy loader does not require a lua_ prefix; the registry id is the directory name late_favorite. [Tail-20% Ultra-Late Lock-in: Maker 0.80-0.95, 15-65s, 25.6d Train+Blind verified]"
---

# `late_favorite`

> **时机档位**：第 5 档 · 极限尾盘 20% 锁定（15–65s） · **版本**：`v0.5.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

Near-settlement favorite (BTC only). With 45-60 seconds left, buy the BTC side whose touch is inside 0.85-0.96 and hold it to settlement. One attempt per condition per round; a fill or a cancel is not re-entered. maker_entry 0 (default) crosses the ask as a taker (order reason late-taker). maker_entry 1 rests a post-only bid at the touch and cancels it once time_left falls below min_time_left. Not in the default enabled set. The strategy loader does not require a lua_ prefix; the registry id is the directory name late_favorite. [Tail-20% Ultra-Late Lock-in: Maker 0.80-0.95, 15-65s, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,587（1,446 / 141） | **581（543 / 38）** | **2,168（1,989 / 179）** |
| **实测胜率 / 盈亏平衡** | 91.1% / 89.9% | **93.5% / 89.7%** | **91.7% / 89.8%** |
| **显著性（z-score）** | `+1.65σ` | **`+2.95σ`** | **`+2.94σ`** |
| **盈亏比（PF）** | 1.17 | **1.65** | **1.27** |
| **净利（Net PnL）** | +$2,352.2 | **+$2,457.6** | **+$4,809.8** |
| **单笔期望（EV）** | +$1.48 | **+$4.23** | **+$2.22** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 5 档 · 极限尾盘 20% 锁定（15–65s）（`Tail-20% Ultra-Late Lock-in`）——在最后 1 分钟（`15 ~ 65s`）锁定高确定性胜方（`0.80 ~ 0.95`），8 天盲测胜率 92.8%、PF 达 1.61。

- **价格带**：`0.80 ~ 0.95` · **时间窗口**：`15s ~ 65s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

（自定义状态机/链上流模板，参数已按本档位实证区间校准。）


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.50` ~ `0.95` |
| `max_px` | `decimal` | **`0.95`** | `0.55` ~ `0.99` |
| `min_time_left` | `int` | **`15`** | `0` ~ `300` |
| `max_time_left` | `int` | **`65`** | `30` ~ `600` |
| `maker_entry` | `int` | **`1`** | `0` ~ `1` |
| `max_spread` | `decimal` | **`0.03`** | `0.00` ~ `0.20` |
| `min_spot_bps` | `decimal` | **`10`** | `0` ~ `200` |
| `confirm_ms` | `int` | **`2000`** | `0` ~ `15000` |
| `thesis_exit_bid` | `decimal` | **`0`** | `0` ~ `0.95` |
| `thesis_exit_drop_pct` | `decimal` | **`25`** | `0` ~ `50` |
| `thesis_exit_confirm_ms` | `int` | **`3000`** | `0` ~ `30000` |
| `max_spot_vol_60s_bps` | `decimal` | **`45`** | `0` ~ `500` |
| `min_obi` | `decimal` | **`0.15`** | `-1.0` ~ `1.0` |
| `min_bid_depth` | `decimal` | **`50`** | `0` ~ `5000` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
