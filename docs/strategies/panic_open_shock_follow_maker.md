---
title: "panic_open_shock_follow_maker"
description: "[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker. [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 80-240s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `panic_open_shock_follow_maker`

> **家族**：低价超跌反弹 · 全波动通用（All-Regime） · **版本**：`v0.3.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Panic / High-Vol (25-210s Left)] During elevated volatility (vol60 >= 8 bps), buys 0.48-0.74 underpriced contracts backed by >= 6 bps open spot lead with aligned 15s (>= 4 bps) and 5s (>= 1 bps) acceleration as pure Maker. [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 80-240s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,624 笔（594 / 1,030） | **660 笔（264 / 396）** | **2,284 笔（858 / 1,426）** |
| **实测胜率 WR** | 36.6% | **40.0%** | **37.6%** |
| **盈亏平衡胜率（平均入场价）** | 33.8% | 33.7% | 33.7% |
| **胜率超额优势（WR − BE）** | +2.8% | **+6.3%** | **+3.9%** |
| **统计显著性（z-score）** | `+2.40σ` | **`+3.41σ`** | **`+3.86σ`** |
| **盈亏比（Profit Factor）** | 1.13 | **1.32** | **1.18** |
| **净利（Net PnL）** | +$13,448.0 | **+$12,802.2** | **+$26,250.2** |
| **单笔期望（EV / Trade）** | +$8.28 | **+$19.40** | **+$11.49** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 全波动通用（All-Regime）（`Contrarian Dip Rebound (All-Regime)`）——全波动率通用的低价超跌反弹策略，不限定波动率分档，在 18 天训练与 8 天盲测中均展现 +2.2σ ~ +3.3σ 稳定正期望。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`80s ~ 240s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_open_shock_follow_maker/strategy.lua`）：

```lua
if drop25 >= 0.08 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`80`** | `10` ~ `280` |
| `max_time_left` | `int` | **`240`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
