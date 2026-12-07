---
title: "calm_tight_spread_30s_trend_maker"
description: "[Normal (40-225s Left)] Tight-spread Maker (spread <= 0.02, 0.48-0.88) riding >= 12 bps (30s) and >= 6 bps (15s) trends. [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 70-240s, spread<=0.02, 18d Train + 8d Blind verified]"
---

# `calm_tight_spread_30s_trend_maker`

> **家族**：低价超跌反弹 · 平稳波动（Calm） · **版本**：`v0.2.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Normal (40-225s Left)] Tight-spread Maker (spread <= 0.02, 0.48-0.88) riding >= 12 bps (30s) and >= 6 bps (15s) trends. [25d On-Chain Contrarian Dip Rebound: 0.26-0.42, 70-240s, spread<=0.02, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,656 笔（609 / 1,047） | **542 笔（215 / 327）** | **2,198 笔（824 / 1,374）** |
| **实测胜率 WR** | 36.8% | **39.7%** | **37.5%** |
| **盈亏平衡胜率（平均入场价）** | 33.9% | 33.8% | 33.9% |
| **胜率超额优势（WR − BE）** | +2.9% | **+5.9%** | **+3.6%** |
| **统计显著性（z-score）** | `+2.43σ` | **`+2.90σ`** | **`+3.55σ`** |
| **盈亏比（Profit Factor）** | 1.13 | **1.30** | **1.17** |
| **净利（Net PnL）** | +$13,712.8 | **+$9,957.1** | **+$23,669.9** |
| **单笔期望（EV / Trade）** | +$8.28 | **+$18.37** | **+$10.77** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 平稳波动（Calm）（`Contrarian Dip Rebound (Calm)`）——在低波动环境（`vol60 <= 35`）下，于 `0.24 ~ 0.45` 低价区承接 25s 恐慌砸盘后出现企稳反弹（`drop25` + `rebound25`）的过度反应买点。25.6 天 23,929 市场实证 z-score 达 +3.4~3.7σ。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`70s ~ 240s`**
- **点差硬门槛**：`spread <= 0.02`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/calm_tight_spread_30s_trend_maker/strategy.lua`）：

```lua
if vol60 <= 35 and drop25 >= 0.06 and rebound25 >= 0.01 and sr5 >= -1 then signal_ok = true end
```


## 3. 可调参数表（`manifest.json`）

| 参数名 | 类型 | 当前默认值 | 允许范围 |
| --- | --- | --- | --- |
| `min_px` | `decimal` | **`0.26`** | `0.02` ~ `0.95` |
| `max_px` | `decimal` | **`0.42`** | `0.05` ~ `0.98` |
| `min_time_left` | `int` | **`70`** | `10` ~ `280` |
| `max_time_left` | `int` | **`240`** | `30` ~ `295` |
| `max_spread` | `decimal` | **`0.02`** | `0.01` ~ `0.15` |
| `max_entries_per_round` | `int` | **`1`** | `1` ~ `4` |

## 4. 风险提示与导航

- 完整 25.6 天市场价格校准曲线与两大核心 Alpha 证明见：[市场建模与算法原理](/strategies/market-modeling)
- 查看全部 64 个策略的 25.6 天盲测排行榜：[返回 64 策略全景](/strategies/)
