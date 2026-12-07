---
title: "late_favorite"
description: "Near-settlement favorite (BTC only). With 45-60 seconds left, buy the BTC side whose touch is inside 0.85-0.96 and hold it to settlement. One attempt per condition per round; a fill or a cancel is not re-entered. maker_entry 0 (default) crosses the ask as a taker (order reason late-taker). maker_entry 1 rests a post-only bid at the touch and cancels it once time_left falls below min_time_left. Not in the default enabled set. The strategy loader does not require a lua_ prefix; the registry id is the directory name late_favorite. [25d On-Chain Late-Favorite: Maker 0.80-0.95, 15-100s, 18d Train + 8d Blind verified]"
---

# `late_favorite`

> **家族**：自定义状态机与聪明钱家族 · **版本**：`v0.3.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

Near-settlement favorite (BTC only). With 45-60 seconds left, buy the BTC side whose touch is inside 0.85-0.96 and hold it to settlement. One attempt per condition per round; a fill or a cancel is not re-entered. maker_entry 0 (default) crosses the ask as a taker (order reason late-taker). maker_entry 1 rests a post-only bid at the touch and cancels it once time_left falls below min_time_left. Not in the default enabled set. The strategy loader does not require a lua_ prefix; the registry id is the directory name late_favorite. [25d On-Chain Late-Favorite: Maker 0.80-0.95, 15-100s, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,967 笔（1,796 / 171） | **1,046 笔（962 / 84）** | **3,013 笔（2,758 / 255）** |
| **实测胜率 WR** | 91.3% | **92.0%** | **91.5%** |
| **盈亏平衡胜率（平均入场价）** | 89.6% | 89.7% | 89.7% |
| **胜率超额优势（WR − BE）** | +1.7% | **+2.3%** | **+1.8%** |
| **统计显著性（z-score）** | `+2.44σ` | **`+2.41σ`** | **`+3.39σ`** |
| **盈亏比（Profit Factor）** | 1.23 | **1.32** | **1.26** |
| **净利（Net PnL）** | +$3,885.6 | **+$2,706.1** | **+$6,591.8** |
| **单笔期望（EV / Trade）** | +$1.98 | **+$2.59** | **+$2.19** |

## 2. 策略逻辑与执行架构

### 核心算法机理（自定义模板）

采用自定义尾盘状态机（驻留确认/共识校验），参数已按 25.6 天链上 Favorite-Longshot Bias 区间（Maker 0.80–0.95，15–100s）校准。

- **执行方式**：0% Maker 挂单
- **持有至结算**：是（`holds_to_settlement = true`）


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.50` ~ `0.95` |
| `max_px` | `decimal` | **`0.95`** | `0.55` ~ `0.99` |
| `min_time_left` | `int` | **`15`** | `0` ~ `300` |
| `max_time_left` | `int` | **`100`** | `30` ~ `600` |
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

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
