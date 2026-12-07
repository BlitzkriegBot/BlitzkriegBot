---
title: "elevated_tri_30s_surge_maker"
description: "[Elevated (40-220s Left)] Elevated-vol Maker (0.48-0.86) when vol60 >= 13 bps, BTC+ETH+SOL all >= 10 bps (30s), and 5s >= 2 bps. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 30-150s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `elevated_tri_30s_surge_maker`

> **家族**：低价超跌反弹 · 中高波动（Elevated） · **版本**：`v0.3.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Elevated (40-220s Left)] Elevated-vol Maker (0.48-0.86) when vol60 >= 13 bps, BTC+ETH+SOL all >= 10 bps (30s), and 5s >= 2 bps. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 30-150s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,500 笔（564 / 936） | **703 笔（271 / 432）** | **2,203 笔（835 / 1,368）** |
| **实测胜率 WR** | 37.6% | **38.5%** | **37.9%** |
| **盈亏平衡胜率（平均入场价）** | 34.0% | 34.0% | 34.0% |
| **胜率超额优势（WR − BE）** | +3.6% | **+4.5%** | **+3.9%** |
| **统计显著性（z-score）** | `+2.98σ` | **`+2.56σ`** | **`+3.91σ`** |
| **盈亏比（Profit Factor）** | 1.18 | **1.22** | **1.19** |
| **净利（Net PnL）** | +$16,893.5 | **+$9,468.7** | **+$26,362.2** |
| **单笔期望（EV / Trade）** | +$11.26 | **+$13.47** | **+$11.97** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 中高波动（Elevated）（`Contrarian Dip Rebound (Elevated)`）——在中高波动环境（`vol60 >= 8`）下，捕捉 5m 轮次中段（`30 ~ 150s（仅尾部 50% 时间）`）盘口过度定价回调的均值回归红利，严格限制点差 <= 0.02~0.03 并以 0% Maker 挂单入场。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`30s ~ 150s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/elevated_tri_30s_surge_maker/strategy.lua`）：

```lua
if vol60 >= 8 and drop25 >= 0.03 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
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
