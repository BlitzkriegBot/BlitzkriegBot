---
title: "calm_mid_spot_drift_maker"
description: "[Normal / Calm (45-180s Left)] Buys 0.52-0.70 contracts (spread <= $0.03) after a >= $0.04 25s pullback while spot leads round open (>= 12 bps) with BTC open alignment (>= 6 bps), 15s & 5s reclaim momentum (>= 3 bps), and vol60 <= 38 bps as pure Maker. [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 70-240s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `calm_mid_spot_drift_maker`

> **家族**：低价超跌反弹 · 平稳波动（Calm） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Normal / Calm (45-180s Left)] Buys 0.52-0.70 contracts (spread <= $0.03) after a >= $0.04 25s pullback while spot leads round open (>= 12 bps) with BTC open alignment (>= 6 bps), 15s & 5s reclaim momentum (>= 3 bps), and vol60 <= 38 bps as pure Maker. [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 70-240s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,775 笔（654 / 1,121） | **579 笔（226 / 353）** | **2,354 笔（880 / 1,474）** |
| **实测胜率 WR** | 36.8% | **39.0%** | **37.4%** |
| **盈亏平衡胜率（平均入场价）** | 34.0% | 33.9% | 34.0% |
| **胜率超额优势（WR − BE）** | +2.8% | **+5.1%** | **+3.4%** |
| **统计显著性（z-score）** | `+2.51σ` | **`+2.62σ`** | **`+3.48σ`** |
| **盈亏比（Profit Factor）** | 1.13 | **1.26** | **1.16** |
| **净利（Net PnL）** | +$14,691.8 | **+$9,196.7** | **+$23,888.4** |
| **单笔期望（EV / Trade）** | +$8.28 | **+$15.88** | **+$10.15** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 平稳波动（Calm）（`Contrarian Dip Rebound (Calm)`）——在低波动环境（`vol60 <= 35`）下，于 `0.24 ~ 0.45` 低价区承接 25s 恐慌砸盘后出现企稳反弹（`drop25` + `rebound25`）的过度反应买点。25.6 天 23,929 市场实证 z-score 达 +3.4~3.7σ。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`70s ~ 240s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/calm_mid_spot_drift_maker/strategy.lua`）：

```lua
if vol60 <= 35 and drop25 >= 0.04 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`70`** | `10` ~ `280` |
| `max_time_left` | `int` | **`240`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.03`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
