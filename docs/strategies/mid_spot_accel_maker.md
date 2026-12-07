---
title: "mid_spot_accel_maker"
description: "[Mid-Round Trend (60-170s Left)] In mid-round (60-170s left), enters 0.56-0.74 pure Maker (spread <= $0.03) when open spot >= 14 bps with multi-horizon 30s/15s/5s acceleration (>= 8/7/3 bps), BTC 15s confirmation (>= 4 bps), and vol60 <= 40 bps. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 30-150s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `mid_spot_accel_maker`

> **家族**：低价超跌反弹 · 全波动通用（All-Regime） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Mid-Round Trend (60-170s Left)] In mid-round (60-170s left), enters 0.56-0.74 pure Maker (spread <= $0.03) when open spot >= 14 bps with multi-horizon 30s/15s/5s acceleration (>= 8/7/3 bps), BTC 15s confirmation (>= 4 bps), and vol60 <= 40 bps. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 30-150s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,628 笔（611 / 1,017） | **713 笔（278 / 435）** | **2,341 笔（889 / 1,452）** |
| **实测胜率 WR** | 37.5% | **39.0%** | **38.0%** |
| **盈亏平衡胜率（平均入场价）** | 34.0% | 34.0% | 34.0% |
| **胜率超额优势（WR − BE）** | +3.5% | **+5.0%** | **+4.0%** |
| **统计显著性（z-score）** | `+3.04σ` | **`+2.82σ`** | **`+4.09σ`** |
| **盈亏比（Profit Factor）** | 1.17 | **1.24** | **1.19** |
| **净利（Net PnL）** | +$17,538.2 | **+$10,356.9** | **+$27,895.2** |
| **单笔期望（EV / Trade）** | +$10.77 | **+$14.53** | **+$11.92** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 全波动通用（All-Regime）（`Contrarian Dip Rebound (All-Regime)`）——全波动率通用的低价超跌反弹策略，不限定波动率分档，在 18 天训练与 8 天盲测中均展现 +2.2σ ~ +3.3σ 稳定正期望。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`30s ~ 150s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/mid_spot_accel_maker/strategy.lua`）：

```lua
if drop25 >= 0.04 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`30`** | `10` ~ `280` |
| `max_time_left` | `int` | **`150`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
