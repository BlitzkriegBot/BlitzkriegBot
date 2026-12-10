---
title: "fresh_breakout"
description: "Late-mid fresh breakout favorite for 5m binary rounds. Tracks legs that traded <= neutral_cap (default 0.55) earlier in the round, and with 45-60s left buys a leg staying continuously inside 0.88-0.94 for >= breakout_confirm_ms (default 4000ms) with >= min_spot_buffer_bps (default 10 bps) directional spot cushion beyond round open, then holds to settlement. [Tail-33% Favorite Lock-in: Maker 0.80-0.95, 15-100s, 25.6d Train+Blind verified]"
---

# `fresh_breakout`

> **时机档位**：第 4 档 · 尾盘 33% 胜率锁定（15–100s） · **版本**：`v0.5.0` · **验证基准**：**25.6 天链上（24,684 市场 · 18d 训练 + 8d 盲测）**

Late-mid fresh breakout favorite for 5m binary rounds. Tracks legs that traded <= neutral_cap (default 0.55) earlier in the round, and with 45-60s left buys a leg staying continuously inside 0.88-0.94 for >= breakout_confirm_ms (default 4000ms) with >= min_spot_buffer_bps (default 10 bps) directional spot cushion beyond round open, then holds to settlement. [Tail-33% Favorite Lock-in: Maker 0.80-0.95, 15-100s, 25.6d Train+Blind verified]

## 1. 25.6 天链上样本外回测表现

| 指标 | 前 18 天训练集 | 后 8 天盲测集 | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,995（1,823 / 172） | **1,063（978 / 85）** | **3,058（2,801 / 257）** |
| **实测胜率 / 盈亏平衡** | 91.4% / 89.7% | **92.0% / 89.7%** | **91.6% / 89.7%** |
| **显著性（z-score）** | `+2.51σ` | **`+2.48σ`** | **`+3.49σ`** |
| **盈亏比（PF）** | 1.23 | **1.33** | **1.27** |
| **净利（Net PnL）** | +$4,001.3 | **+$2,811.3** | **+$6,812.6** |
| **单笔期望（EV）** | +$2.01 | **+$2.64** | **+$2.23** |

## 2. 策略逻辑与适配时机

### 核心算法与入场时机

**适配时机档位**：第 4 档 · 尾盘 33% 胜率锁定（15–100s）（`Tail-33% Favorite Lock-in`）——在最后 100 秒内吃事件合约 Favorite-Longshot Bias（`0.80 ~ 0.96`, `sr30 >= 0`），双阶段均超 +2.2σ。

- **价格带**：`0.80 ~ 0.95` · **时间窗口**：`15s ~ 100s` · **点差上限**：`<= 0.03` · **模式**：0% Maker 持有至结算

（自定义状态机/链上流模板，参数已按本档位实证区间校准。）


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `neutral_cap` | `decimal` | **`0.60`** | `0.30` ~ `0.85` |
| `min_px` | `decimal` | **`0.80`** | `0.50` ~ `0.98` |
| `max_px` | `decimal` | **`0.95`** | `0.55` ~ `0.99` |
| `min_time_left` | `int` | **`15`** | `5` ~ `300` |
| `max_time_left` | `int` | **`100`** | `30` ~ `600` |
| `maker_entry` | `int` | **`1`** | `0` ~ `1` |
| `breakout_confirm_ms` | `int` | **`2000`** | `0` ~ `30000` |
| `min_spot_buffer_bps` | `decimal` | **`0`** | `0` ~ `100` |
| `max_spread` | `decimal` | **`0.03`** | `0.00` ~ `0.20` |
| `thesis_exit_bid` | `decimal` | **`0`** | `0` ~ `0.95` |
| `thesis_exit_drop_pct` | `decimal` | **`25`** | `0` ~ `50` |
| `thesis_exit_confirm_ms` | `int` | **`2000`** | `0` ~ `30000` |
| `max_spot_vol_60s_bps` | `decimal` | **`45`** | `0` ~ `500` |
| `min_obi` | `decimal` | **`0.00`** | `-1.0` ~ `1.0` |
| `min_bid_depth` | `decimal` | **`50`** | `0` ~ `5000` |

> [返回 64 策略 5 档时机总览](/strategies/) · [市场建模与 5 档时机实证](/strategies/market-modeling)
