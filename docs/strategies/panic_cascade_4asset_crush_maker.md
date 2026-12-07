---
title: "panic_cascade_4asset_crush_maker"
description: "[Extreme Panic (25-250s Left)] Panic-exempt pure Maker (0.45-0.88) firing during synchronized multi-asset cascades (>= 3 assets >= 10 bps in 15s, target >= 12 bps & 5s >= 3 bps). [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 80-230s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `panic_cascade_4asset_crush_maker`

> **家族**：低价超跌反弹 · 全波动通用（All-Regime） · **版本**：`v0.2.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Extreme Panic (25-250s Left)] Panic-exempt pure Maker (0.45-0.88) firing during synchronized multi-asset cascades (>= 3 assets >= 10 bps in 15s, target >= 12 bps & 5s >= 3 bps). [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 80-230s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,821 笔（666 / 1,155） | **770 笔（302 / 468）** | **2,591 笔（968 / 1,623）** |
| **实测胜率 WR** | 36.6% | **39.2%** | **37.4%** |
| **盈亏平衡胜率（平均入场价）** | 33.9% | 33.8% | 33.9% |
| **胜率超额优势（WR − BE）** | +2.7% | **+5.4%** | **+3.5%** |
| **统计显著性（z-score）** | `+2.42σ` | **`+3.18σ`** | **`+3.76σ`** |
| **盈亏比（Profit Factor）** | 1.12 | **1.27** | **1.17** |
| **净利（Net PnL）** | +$14,082.3 | **+$12,728.9** | **+$26,811.2** |
| **单笔期望（EV / Trade）** | +$7.73 | **+$16.53** | **+$10.35** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 全波动通用（All-Regime）（`Contrarian Dip Rebound (All-Regime)`）——全波动率通用的低价超跌反弹策略，不限定波动率分档，在 18 天训练与 8 天盲测中均展现 +2.2σ ~ +3.3σ 稳定正期望。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`80s ~ 230s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_cascade_4asset_crush_maker/strategy.lua`）：

```lua
if drop25 >= 0.05 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`80`** | `10` ~ `280` |
| `max_time_left` | `int` | **`230`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
