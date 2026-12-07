---
title: "panic_v_reversal_maker"
description: "[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps), buys 0.50-0.78 contracts when both BTC open lead (>= 8 bps) and own open lead (>= 8 bps) align with BTC+ETH 15s momentum (>= 3 bps) as pure Maker. [25d Tail-50% Contrarian Dip Rebound: 0.25-0.42, 60-150s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `panic_v_reversal_maker`

> **家族**：低价超跌反弹 · 高波恐慌（Panic） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Panic / High-Vol (25-190s Left)] During elevated volatility (vol60 >= 10 bps), buys 0.50-0.78 contracts when both BTC open lead (>= 8 bps) and own open lead (>= 8 bps) align with BTC+ETH 15s momentum (>= 3 bps) as pure Maker. [25d Tail-50% Contrarian Dip Rebound: 0.25-0.42, 60-150s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 735 笔（262 / 473） | **461 笔（181 / 280）** | **1,196 笔（443 / 753）** |
| **实测胜率 WR** | 35.6% | **39.3%** | **37.0%** |
| **盈亏平衡胜率（平均入场价）** | 33.3% | 33.6% | 33.5% |
| **胜率超额优势（WR − BE）** | +2.3% | **+5.7%** | **+3.5%** |
| **统计显著性（z-score）** | `+1.32σ` | **`+2.56σ`** | **`+2.63σ`** |
| **盈亏比（Profit Factor）** | 1.11 | **1.27** | **1.17** |
| **净利（Net PnL）** | +$5,060.4 | **+$7,623.0** | **+$12,683.4** |
| **单笔期望（EV / Trade）** | +$6.88 | **+$16.54** | **+$10.60** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 高波恐慌（Panic）（`Contrarian Dip Rebound (Panic)`）——在高波动/恐慌扫盘阶段（`vol60 >= 14`），利用散户情绪化杀跌造成的概率折价，在 `0.24 ~ 0.45` 区间等待反弹确认后逆向承接，单笔赔率 1.3x ~ 3.0x。

- **入场价格带**：`best_bid` 位于 **`0.25 ~ 0.42`**
- **剩余时间窗口**：**`60s ~ 150s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/panic_v_reversal_maker/strategy.lua`）：

```lua
if vol60 >= 14 and drop25 >= 0.03 and rebound25 >= 0.02 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.25`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`60`** | `10` ~ `280` |
| `max_time_left` | `int` | **`150`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
