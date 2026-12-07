---
title: "calm_mid_btc_open_sync_maker"
description: "[Normal Mid (60-180s Left)] Mid-round pure Maker (0.54-0.74, spread <= $0.03) when BTC & ETH hold >= 12 bps from round open, target holds >= 10 bps open with >= 6 bps (15s) & >= 2 bps (5s) momentum, BTC 15s >= 4 bps, and vol60 <= 38 bps. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 30-150s, spread<=0.03, 18d Train + 8d Blind verified]"
---

# `calm_mid_btc_open_sync_maker`

> **家族**：低价超跌反弹 · 平稳波动（Calm） · **版本**：`v0.4.0` · **验证基准**：**25.6 天链上（18 天训练 + 8 天盲测双显著正期望）**

[Normal Mid (60-180s Left)] Mid-round pure Maker (0.54-0.74, spread <= $0.03) when BTC & ETH hold >= 12 bps from round open, target holds >= 10 bps open with >= 6 bps (15s) & >= 2 bps (5s) momentum, BTC 15s >= 4 bps, and vol60 <= 38 bps. [25d Tail-50% Contrarian Dip Rebound: 0.26-0.42, 30-150s, spread<=0.03, 18d Train + 8d Blind verified]

## 1. 25.6 天链上样本外回测表现

回测口径：2026-11-12 至 2026-12-07 连续 **25.66 天真实链上数据**（23,929 个已结算 5m 市场 / 6,280 轮，无前视偏差），严格切分为 **前 18 天训练集（16,487 市场）** 与 **后 8 天完全盲测集（7,408 市场）**，单笔 $100、0% Maker、持有至结算。

| 指标 | 前 18 天训练集（Train） | 后 8 天盲测集（Blind OOS） | 25.6 天全量合并 |
| --- | --- | --- | --- |
| **总成交笔数（胜 / 负）** | 1,345 笔（508 / 837） | **455 笔（182 / 273）** | **1,800 笔（690 / 1,110）** |
| **实测胜率 WR** | 37.8% | **40.0%** | **38.3%** |
| **盈亏平衡胜率（平均入场价）** | 34.0% | 33.9% | 33.9% |
| **胜率超额优势（WR − BE）** | +3.8% | **+6.1%** | **+4.4%** |
| **统计显著性（z-score）** | `+2.96σ` | **`+2.77σ`** | **`+3.95σ`** |
| **盈亏比（Profit Factor）** | 1.18 | **1.30** | **1.21** |
| **净利（Net PnL）** | +$15,143.1 | **+$8,148.9** | **+$23,292.0** |
| **单笔期望（EV / Trade）** | +$11.26 | **+$17.91** | **+$12.94** |

## 2. 策略逻辑与执行架构

### 核心算法与入场逻辑

**所属家族**：低价超跌反弹 · 平稳波动（Calm）（`Contrarian Dip Rebound (Calm)`）——在低波动环境（`vol60 <= 35`）下，于 `0.24 ~ 0.45` 低价区承接 25s 恐慌砸盘后出现企稳反弹（`drop25` + `rebound25`）的过度反应买点。25.6 天 23,929 市场实证 z-score 达 +3.4~3.7σ。

- **入场价格带**：`best_bid` 位于 **`0.26 ~ 0.42`**
- **剩余时间窗口**：**`30s ~ 150s`**
- **点差硬门槛**：`spread <= 0.03`
- **执行方式**：0% Maker 限价挂单，单轮单合约最多入场 1 次，持有至结算（`holds_to_settlement = true`）

**源码核心信号表达式**（`user_layer/strategies_lua/calm_mid_btc_open_sync_maker/strategy.lua`）：

```lua
if vol60 <= 35 and drop25 >= 0.06 and rebound25 >= 0.02 and sr5 >= -1 then signal_ok = true end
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
