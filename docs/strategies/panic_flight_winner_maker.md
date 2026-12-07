---
title: "panic_flight_winner_maker"
description: "[Panic / Extreme Volatility (vol60 >= 25 bps)] During extreme volatility (vol60 >= 25 bps), enters 0.60-0.92 surviving favorite backed by >= 10 bps open spot lead as pure Maker. [25d On-Chain Late-Favorite Lock-in: 0.80-0.96, 20-100s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `panic_flight_winner_maker`

> **家族**：尾盘高胜率锁定（Favorite-Longshot Bias） · **版本**：`v0.2.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Panic / Extreme Volatility (vol60 >= 25 bps)] During extreme volatility (vol60 >= 25 bps), enters 0.60-0.92 surviving favorite backed by >= 10 bps open spot lead as pure Maker. [25d On-Chain Late-Favorite Lock-in: 0.80-0.96, 20-100s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,886 笔（1,716 / 170） | **935 笔（861 / 74）** | **2,821 笔（2,577 / 244）** |
| **实测胜率 WR** | 91.0% | **92.1%** | **91.4%** |
| **盈亏平衡胜率（平均入场价）** | 89.6% | 89.7% | 89.6% |
| **胜率超额优势（WR − BE）** | +1.4% | **+2.4%** | **+1.8%** |
| **统计显著性（z-score）** | `+1.99σ` | **`+2.38σ`** | **`+3.00σ`** |
| **盈亏比（Profit Factor）** | 1.18 | **1.34** | **1.23** |
| **净利（Net PnL）** | +$3,111.1 | **+$2,551.4** | **+$5,662.5** |
| **单笔期望（EV / Trade）** | +$1.65 | **+$2.73** | **+$2.01** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：尾盘高胜率锁定（Favorite-Longshot Bias）（`Late-Window Favorite Lock-in`）——利用 Polymarket 5m 市场经 25.6 天 10,803 笔样本验证的 Favorite-Longshot Bias（`0.80 ~ 0.96` 区间实际胜率稳定跑赢盘口隐含概率 +1.5~2.3 个百分点，z = +3.1σ），在剩余 `15 ~ 100s` 且现货不逆转（`sr30 >= 0`）时以 0% Maker 锁定高确定性胜方。

- **入场价格带**：`best_bid` 位于 **`0.80 ~ 0.96`**
- **剩余时间窗口**：**`20s ~ 100s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_flight_winner_maker/strategy.lua`）：

```lua
if sr30 >= 2 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.80`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.96`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`20`** | `10` ~ `280` |
| `max_time_left` | `int` | **`100`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
