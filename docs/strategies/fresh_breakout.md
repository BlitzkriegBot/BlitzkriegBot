---
title: "fresh_breakout"
description: "Late-mid fresh breakout favorite for 5m binary rounds. Tracks legs that traded <= neutral_cap (default 0.58) earlier in the round, and with 25-110s left enters as Maker inside 0.70-0.88 after >= 2000ms continuous dwell with >= 4 bps spot cushion and OBI >= 0.00, holding to settlement. [Refactored: H1+/H2+ verified]"
---

# `fresh_breakout`

> **家族**：自定义状态机与聪明钱家族 · **波动率分档**：全波动率通用（All-Regime） · **版本**：`v0.3.0` · **来源**：`PR #583` · **状态**：**双半程正期望（H1+/H2+）**

Late-mid fresh breakout favorite for 5m binary rounds. Tracks legs that traded <= neutral_cap (default 0.58) earlier in the round, and with 25-110s left enters as Maker inside 0.70-0.88 after >= 2000ms continuous dwell with >= 4 bps spot cushion and OBI >= 0.00, holding to settlement. [Refactored: H1+/H2+ verified]

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.3.0`） |
| --- | --- | --- |
| **状态评级** | 僵死（0 成交） | **双半程正期望（H1+/H2+）** |
| **总成交笔数（胜 / 负）** | 0 笔（0 / 0） | **17 笔（16 / 1）** |
| **胜率（WR）** | 0.0% | **94.1%** |
| **盈亏比（Profit Factor）** | 0.00 | **3.39** |
| **总净利（Net PnL）** | +$0.0 | **+$239.2** |
| **前半程 H1 净利（34 轮）** | +$0.0 | **+$185.8** |
| **后半程 H2 净利（34 轮）** | +$0.0 | **+$53.4** |
| **单笔期望（EV / Trade）** | +$0.00 | **+$14.07** |
| **平均入场价 / 盈亏平衡胜率** | `0.000` / 0.0% | **`0.825` / 82.5%** |
| **胜率超额优势（WR − 盈亏平衡）** | +0.0% | **+11.6%** |
| **最大回撤（MDD）** | $0.0 | **$100.0** |

## 2. 策略逻辑与执行架构

### 核心算法机理（自定义模板）

维护双阶段状态机：第一阶段追踪本轮中曾经在 `<= neutral_cap`（默认 `0.58`）中性区成交过的合约腿；第二阶段在剩余 `25~110s` 窗口内，要求价格连续驻留在 `0.70~0.88` 至少 `2000ms`（防单 tick 插针假突破，若从峰值回落超 `0.02` 则重置计时），同时满足点差 `<= 0.03`、`OBI >= 0.00`、现货相对开盘缓冲 `>= max(4 bps, 0.5 * vol60)` 且短斜率 `>= -1 bps`，以 Maker 挂单入场并持有至结算。

- **所属家族**：自定义状态机与聪明钱家族（`Custom State-Machine / Smart Money`）
- **波动率定位**：全波动率通用（All-Regime）
- **执行方式**：Maker 挂单（0% 手续费）
- **持有至结算**：是（Hold to Settlement，无中途割肉止损）


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `neutral_cap` | `decimal` | **`0.58`** | `0.30` ~ `0.85` |
| `min_px` | `decimal` | **`0.70`** | `0.50` ~ `0.98` |
| `max_px` | `decimal` | **`0.88`** | `0.55` ~ `0.99` |
| `min_time_left` | `int` | **`25`** | `5` ~ `300` |
| `max_time_left` | `int` | **`110`** | `30` ~ `600` |
| `maker_entry` | `int` | **`1`** | `0` ~ `1` |
| `breakout_confirm_ms` | `int` | **`2000`** | `0` ~ `30000` |
| `min_spot_buffer_bps` | `decimal` | **`4`** | `0` ~ `100` |
| `max_spread` | `decimal` | **`0.03`** | `0.00` ~ `0.20` |
| `thesis_exit_bid` | `decimal` | **`0`** | `0` ~ `0.95` |
| `thesis_exit_drop_pct` | `decimal` | **`25`** | `0` ~ `50` |
| `thesis_exit_confirm_ms` | `int` | **`2000`** | `0` ~ `30000` |
| `max_spot_vol_60s_bps` | `decimal` | **`45`** | `0` ~ `500` |
| `min_obi` | `decimal` | **`0.00`** | `-1.0` ~ `1.0` |
| `min_bid_depth` | `decimal` | **`50`** | `0` ~ `5000` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+11.6 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
