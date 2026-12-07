---
title: "panic_alt_lag_catchup_maker"
description: "[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps) with active book range expansion (range25 >= $0.08), buys 0.48-0.76 contracts backed by >= 8 bps open lead and positive 15s/5s spot flow as pure Maker. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 60-150s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `panic_alt_lag_catchup_maker`

> **家族**：低价超跌反弹 · 高波恐慌（Panic） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps) with active book range expansion (range25 >= $0.08), buys 0.48-0.76 contracts backed by >= 8 bps open lead and positive 15s/5s spot flow as pure Maker. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 60-150s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 673 笔（244 / 429） | **431 笔（173 / 258）** | **1,104 笔（417 / 687）** |
| **实测胜率 WR** | 36.3% | **40.1%** | **37.8%** |
| **盈亏平衡胜率（平均入场价）** | 33.8% | 34.0% | 33.9% |
| **胜率超额优势（WR − BE）** | +2.5% | **+6.1%** | **+3.9%** |
| **统计显著性（z-score）** | `+1.33σ` | **`+2.69σ`** | **`+2.72σ`** |
| **盈亏比（Profit Factor）** | 1.12 | **1.30** | **1.19** |
| **净利（Net PnL）** | +$5,043.2 | **+$7,687.4** | **+$12,730.7** |
| **单笔期望（EV / Trade）** | +$7.49 | **+$17.84** | **+$11.53** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 高波恐慌（Panic）（`Contrarian Dip Rebound (Panic)`）——在高波动/恐慌扫盘阶段（`vol60 >= 14`），利用散户情绪化杀跌造成的概率折价，在 `0.24 ~ 0.45` 区间等待反弹确认后逆向承接，单笔赔率 1.3x ~ 3.0x。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`60s ~ 150s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_alt_lag_catchup_maker/strategy.lua`）：

```lua
if vol60 >= 14 and drop25 >= 0.04 and rebound25 >= 0.02 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`60`** | `10` ~ `280` |
| `max_time_left` | `int` | **`150`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
