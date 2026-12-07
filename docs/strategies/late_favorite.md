---
title: "late_favorite"
description: "Near-settlement favorite (BTC only). With 45-60 seconds left, buy the BTC side whose touch is inside 0.85-0.96 and hold it to settlement. One attempt per condition per round; a fill or a cancel is not re-entered. maker_entry 0 (default) crosses the ask as a taker (order reason late-taker). maker_entry 1 rests a post-only bid at the touch and cancels it once time_left falls below min_time_left. Not in the default enabled set. The strategy loader does not require a lua_ prefix; the registry id is the directory name late_favorite."
---

# `late_favorite`

> **家族**：自定义状态机与聪明钱家族 · **波动率分档**：全波动率通用（All-Regime） · **版本**：`v0.2.0` · **来源**：`Original` · **状态**：**正净利（单半程偏弱）**

Near-settlement favorite (BTC only). With 45-60 seconds left, buy the BTC side whose touch is inside 0.85-0.96 and hold it to settlement. One attempt per condition per round; a fill or a cancel is not re-entered. maker_entry 0 (default) crosses the ask as a taker (order reason late-taker). maker_entry 1 rests a post-only bid at the touch and cancels it once time_left falls below min_time_left. Not in the default enabled set. The strategy loader does not require a lua_ prefix; the registry id is the directory name late_favorite.

## 1. 回测表现（2026-12-07 纯净 5m 语料）

回测口径：68 轮 / 269 个结算市场（前半程 H1 = 34 轮，后半程 H2 = 34 轮），单笔名义本金 $100，0% Maker 手续费，持有至结算。

| 指标 | 重构前（`main` 基线） | 当前版本（`v0.2.0`） |
| --- | --- | --- |
| **状态评级** | 单半程偏弱 | **正净利（单半程偏弱）** |
| **总成交笔数（胜 / 负）** | 8 笔（7 / 1） | **8 笔（7 / 1）** |
| **胜率（WR）** | 87.5% | **87.5%** |
| **盈亏比（Profit Factor）** | 1.07 | **1.07** |
| **总净利（Net PnL）** | +$6.5 | **+$6.5** |
| **前半程 H1 净利（34 轮）** | +$75.0 | **+$75.0** |
| **后半程 H2 净利（34 轮）** | -$68.4 | **-$68.4** |
| **单笔期望（EV / Trade）** | +$0.81 | **+$0.81** |
| **平均入场价 / 盈亏平衡胜率** | `0.868` / 86.8% | **`0.868` / 86.8%** |
| **胜率超额优势（WR − 盈亏平衡）** | +0.7% | **+0.7%** |
| **最大回撤（MDD）** | $100.0 | **$100.0** |

## 2. 策略逻辑与执行架构

### 核心算法机理（自定义模板）

尾盘高胜率领跑者策略：在合约临近结算窗口内，筛选盘口隐含胜率显著占优且现货具备足够安全垫的领跑方，严格过滤宽点差与高波动反转风险后持有至结算。

- **所属家族**：自定义状态机与聪明钱家族（`Custom State-Machine / Smart Money`）
- **波动率定位**：全波动率通用（All-Regime）
- **执行方式**：Taker / 限价
- **持有至结算**：是（Hold to Settlement，无中途割肉止损）


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.85`** | `0.50` ~ `0.95` |
| `max_px` | `decimal` | **`0.92`** | `0.55` ~ `0.99` |
| `min_time_left` | `int` | **`30`** | `0` ~ `300` |
| `max_time_left` | `int` | **`60`** | `30` ~ `600` |
| `maker_entry` | `int` | **`0`** | `0` ~ `1` |
| `max_spread` | `decimal` | **`0.03`** | `0.00` ~ `0.20` |
| `min_spot_bps` | `decimal` | **`10`** | `0` ~ `200` |
| `confirm_ms` | `int` | **`2000`** | `0` ~ `15000` |
| `thesis_exit_bid` | `decimal` | **`0`** | `0` ~ `0.95` |
| `thesis_exit_drop_pct` | `decimal` | **`25`** | `0` ~ `50` |
| `thesis_exit_confirm_ms` | `int` | **`3000`** | `0` ~ `30000` |
| `max_spot_vol_60s_bps` | `decimal` | **`45`** | `0` ~ `500` |
| `min_obi` | `decimal` | **`0.15`** | `-1.0` ~ `1.0` |
| `min_bid_depth` | `decimal` | **`50`** | `0` ~ `5000` |

## 4. 风险边界与组合建议

- **核心风险来源**：二元期权持有至结算具有非对称 payoff（单笔最大亏损固定为 100% 投入本金，单笔盈利为 `(1 - p) / p`）。当入场价格 `p` 偏高时，连续 1~2 笔反转即会产生明显回撤；本策略通过收紧价格上限与现货/盘口双确认将实测胜率抬升至盈亏平衡胜率之上 **+0.7 个百分点**。
- **执行纪律**：严禁对二元期权策略附加盘中割肉止损（参见 [市场建模与算法原理](/strategies/market-modeling) 中的二元 payoff 证明），所有实盘风控通过**单笔仓位上限**、**点差硬拦截**和**策略级回撤熔断**实现。
- **相关入口**：[返回 64 策略总览与排行榜](/strategies/) · [市场建模与算法原理](/strategies/market-modeling)
