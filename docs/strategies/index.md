---
title: "预装策略库（64 策略 · 5 档差异化时机矩阵）"
description: "基于 25.66 天 24,684 个真实 Polymarket 5m 链上市场，按 5 档交易逻辑差异化适配入场时机的 64 策略全景与排行榜。"
---

# 预装策略库（64 策略 · 5 档差异化时机矩阵）

全部 **64 个预装 Lua 策略** 已基于 **25.66 天真实链上数据（24,684 个已结算 5m 市场 / 6,486 轮，前 18 天训练 + 后 8 天严格盲测、零前视）**，按照不同策略逻辑的真实微观结构优势分配到 **5 个差异化入场时机档位**（不再一刀切时间窗口）。详见 [市场建模与 5 档时机实证](/strategies/market-modeling)。

## 全部 64 策略 25.6 天盲测排行榜（按显著性 z-score 排序）

| # | 策略名 | 时机档位 | 窗口 | 价格带 | 笔数 | 胜率/平衡 | PF | 25.6 天净利 | 显著性 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | [`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 1,927 | **38.5%**/33.9% | **1.22** | **+$25,699.8** | **`+4.19σ`** |
| 2 | [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,019 | **38.4%**/34.0% | **1.21** | **+$26,274.0** | **`+4.18σ`** |
| 3 | [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,091 | **38.2%**/33.9% | **1.21** | **+$27,066.3** | **`+4.13σ`** |
| 4 | [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,061 | **38.2%**/33.9% | **1.21** | **+$27,010.9** | **`+4.13σ`** |
| 5 | [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,233 | **38.0%**/33.9% | **1.20** | **+$27,435.1** | **`+4.10σ`** |
| 6 | [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,341 | **38.0%**/34.0% | **1.19** | **+$27,895.2** | **`+4.09σ`** |
| 7 | [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,155 | **38.1%**/33.9% | **1.20** | **+$27,135.4** | **`+4.08σ`** |
| 8 | [`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 2,266 | **38.0%**/33.9% | **1.19** | **+$27,190.5** | **`+4.05σ`** |
| 9 | [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) | 第 3 档 | `30–140s` | `0.26–0.42` | 1,992 | **38.2%**/33.9% | **1.21** | **+$25,538.0** | **`+4.05σ`** |
| 10 | [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) | 第 3 档 | `30–150s` | `0.26–0.42` | 1,954 | **38.3%**/33.9% | **1.21** | **+$24,979.0** | **`+4.05σ`** |
| 11 | [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) | 第 3 档 | `30–140s` | `0.26–0.42` | 2,051 | **38.1%**/33.9% | **1.20** | **+$25,664.4** | **`+4.01σ`** |
| 12 | [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) | 第 3 档 | `60–150s` | `0.26–0.42` | 1,517 | **38.8%**/33.9% | **1.23** | **+$21,578.9** | **`+4.00σ`** |
| 13 | [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) | 第 3 档 | `45–150s` | `0.26–0.42` | 1,851 | **38.4%**/34.0% | **1.21** | **+$23,782.4** | **`+3.98σ`** |
| 14 | [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker) | 第 3 档 | `30–140s` | `0.26–0.42` | 1,886 | **38.2%**/33.9% | **1.20** | **+$23,259.9** | **`+3.90σ`** |
| 15 | [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,009 | **37.8%**/33.8% | **1.20** | **+$24,587.6** | **`+3.80σ`** |
| 16 | [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,568 | **37.3%**/33.8% | **1.17** | **+$27,104.1** | **`+3.76σ`** |
| 17 | [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,216 | **37.6%**/33.9% | **1.18** | **+$25,188.7** | **`+3.74σ`** |
| 18 | [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,018 | **37.7%**/33.8% | **1.19** | **+$24,191.3** | **`+3.73σ`** |
| 19 | [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,227 | **37.6%**/33.9% | **1.18** | **+$24,874.0** | **`+3.69σ`** |
| 20 | [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,629 | **37.2%**/33.9% | **1.16** | **+$26,491.1** | **`+3.67σ`** |
| 21 | [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,585 | **37.3%**/33.8% | **1.16** | **+$26,430.4** | **`+3.67σ`** |
| 22 | [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,373 | **37.5%**/34.0% | **1.17** | **+$25,307.2** | **`+3.66σ`** |
| 23 | [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,749 | **37.2%**/33.9% | **1.16** | **+$26,962.3** | **`+3.65σ`** |
| 24 | [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,385 | **37.4%**/34.0% | **1.17** | **+$24,892.5** | **`+3.59σ`** |
| 25 | [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) | 第 2 档 | `60–200s` | `0.26–0.42` | 2,605 | **37.2%**/33.8% | **1.16** | **+$25,775.1** | **`+3.57σ`** |
| 26 | [`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,164 | **37.3%**/33.7% | **1.18** | **+$24,213.1** | **`+3.57σ`** |
| 27 | [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,647 | **37.1%**/33.9% | **1.15** | **+$25,717.4** | **`+3.56σ`** |
| 28 | [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,767 | **37.1%**/33.9% | **1.15** | **+$26,188.6** | **`+3.54σ`** |
| 29 | [`consensus_favorite`](/strategies/consensus_favorite) | 第 4 档 | `15–100s` | `0.80–0.95` | 3,058 | **91.6%**/89.7% | **1.27** | **+$6,812.6** | **`+3.49σ`** |
| 30 | [`fresh_breakout`](/strategies/fresh_breakout) | 第 4 档 | `15–100s` | `0.80–0.95` | 3,058 | **91.6%**/89.7% | **1.27** | **+$6,812.6** | **`+3.49σ`** |
| 31 | [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) | 第 4 档 | `15–100s` | `0.80–0.96` | 3,765 | **91.4%**/89.6% | **1.23** | **+$7,537.4** | **`+3.48σ`** |
| 32 | [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) | 第 1 档 | `150–270s` | `0.80–0.96` | 10,464 | **88.2%**/87.1% | **1.11** | **+$13,489.8** | **`+3.47σ`** |
| 33 | [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,396 | **37.1%**/33.8% | **1.16** | **+$24,551.8** | **`+3.46σ`** |
| 34 | [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) | 第 1 档 | `155–265s` | `0.80–0.95` | 9,107 | **88.1%**/86.9% | **1.12** | **+$12,658.1** | **`+3.46σ`** |
| 35 | [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) | 第 1 档 | `155–265s` | `0.80–0.95` | 9,107 | **88.1%**/86.9% | **1.12** | **+$12,658.1** | **`+3.46σ`** |
| 36 | [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 9,468 | **88.4%**/87.2% | **1.12** | **+$12,717.4** | **`+3.45σ`** |
| 37 | [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 9,468 | **88.4%**/87.2% | **1.12** | **+$12,717.4** | **`+3.45σ`** |
| 38 | [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 9,468 | **88.4%**/87.2% | **1.12** | **+$12,717.4** | **`+3.45σ`** |
| 39 | [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,450 | **37.1%**/33.8% | **1.16** | **+$24,379.1** | **`+3.43σ`** |
| 40 | [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) | 第 1 档 | `155–265s` | `0.80–0.95` | 8,483 | **88.4%**/87.1% | **1.12** | **+$12,076.6** | **`+3.43σ`** |
| 41 | [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,179 | **37.2%**/33.7% | **1.17** | **+$23,213.8** | **`+3.42σ`** |
| 42 | [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) | 第 1 档 | `155–265s` | `0.80–0.95` | 8,602 | **88.3%**/87.1% | **1.12** | **+$12,150.4** | **`+3.42σ`** |
| 43 | [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) | 第 1 档 | `155–265s` | `0.80–0.95` | 8,602 | **88.3%**/87.1% | **1.12** | **+$12,150.4** | **`+3.42σ`** |
| 44 | [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) | 第 4 档 | `20–100s` | `0.80–0.96` | 3,744 | **91.3%**/89.6% | **1.23** | **+$7,392.1** | **`+3.42σ`** |
| 45 | [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 8,975 | **88.6%**/87.4% | **1.12** | **+$12,160.5** | **`+3.40σ`** |
| 46 | [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 8,975 | **88.6%**/87.4% | **1.12** | **+$12,160.5** | **`+3.40σ`** |
| 47 | [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 8,855 | **88.7%**/87.5% | **1.12** | **+$12,082.0** | **`+3.40σ`** |
| 48 | [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) | 第 1 档 | `155–265s` | `0.80–0.95` | 8,898 | **88.1%**/86.9% | **1.12** | **+$12,170.6** | **`+3.37σ`** |
| 49 | [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) | 第 1 档 | `155–265s` | `0.80–0.96` | 9,258 | **88.4%**/87.3% | **1.11** | **+$12,227.5** | **`+3.36σ`** |
| 50 | [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker) | 第 2 档 | `75–195s` | `0.26–0.42` | 2,559 | **37.0%**/33.9% | **1.15** | **+$24,302.1** | **`+3.34σ`** |
| 51 | [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) | 第 1 档 | `150–270s` | `0.80–0.96` | 9,729 | **88.5%**/87.4% | **1.11** | **+$12,283.7** | **`+3.30σ`** |
| 52 | [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) | 第 2 档 | `70–200s` | `0.26–0.42` | 2,468 | **37.0%**/33.8% | **1.15** | **+$23,361.5** | **`+3.29σ`** |
| 53 | [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) | 第 4 档 | `15–100s` | `0.80–0.96` | 3,184 | **91.4%**/89.6% | **1.24** | **+$6,470.0** | **`+3.25σ`** |
| 54 | [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker) | 第 4 档 | `15–100s` | `0.80–0.95` | 3,327 | **90.6%**/88.8% | **1.22** | **+$6,813.3** | **`+3.21σ`** |
| 55 | [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) | 第 1 档 | `160–270s` | `0.80–0.95` | 8,038 | **88.3%**/87.1% | **1.12** | **+$10,958.6** | **`+3.20σ`** |
| 56 | [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) | 第 4 档 | `20–100s` | `0.80–0.95` | 3,310 | **90.6%**/88.8% | **1.21** | **+$6,686.8** | **`+3.16σ`** |
| 57 | [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) | 第 5 档 | `15–60s` | `0.80–0.96` | 2,168 | **91.7%**/89.8% | **1.27** | **+$4,809.8** | **`+2.94σ`** |
| 58 | [`late_favorite`](/strategies/late_favorite) | 第 5 档 | `15–65s` | `0.80–0.95` | 2,168 | **91.7%**/89.8% | **1.27** | **+$4,809.8** | **`+2.94σ`** |
| 59 | [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) | 第 3 档 | `60–150s` | `0.26–0.42` | 981 | **38.0%**/33.7% | **1.21** | **+$12,967.7** | **`+2.90σ`** |
| 60 | [`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) | 第 5 档 | `15–60s` | `0.80–0.96` | 1,939 | **91.8%**/89.8% | **1.28** | **+$4,391.6** | **`+2.84σ`** |
| 61 | [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) | 第 3 档 | `60–150s` | `0.25–0.42` | 1,041 | **37.3%**/33.2% | **1.20** | **+$12,897.1** | **`+2.81σ`** |
| 62 | [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) | 第 3 档 | `60–150s` | `0.26–0.42` | 1,131 | **37.8%**/33.9% | **1.18** | **+$12,861.8** | **`+2.72σ`** |
| 63 | [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker) | 第 3 档 | `60–150s` | `0.26–0.42` | 1,104 | **37.8%**/33.9% | **1.19** | **+$12,730.7** | **`+2.72σ`** |
| 64 | [`whale_follow`](/strategies/whale_follow) | 实时链上聪明钱流（全轮次） | `-–-s` | `-–-` | 192 | **75.5%**/72.5% | **1.19** | **+$878.1** | **`+0.93σ`** |

## 按 5 档入场时机浏览

### 第 1 档 · 开盘早期强势锁定（150–270s）（16 个）

针对开盘前 2.5 分钟（`150 ~ 270s`）现货已出现剧烈方向性冲击的合约，在 `0.78 ~ 0.95` 顺势锁定强势惯性（25.6 天 11,416 笔实证 +3.21σ）。

[`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) · [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) · [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) · [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) · [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) · [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) · [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) · [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) · [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) · [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) · [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) · [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) · [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) · [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) · [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) · [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker)

### 第 2 档 · 中段箱体与共振反弹（60–210s）（19 个）

针对轮次中段（`60 ~ 210s`）箱体震荡与跨币情绪偏离，在 `0.25 ~ 0.44` 低价区承接急跌企稳反弹（25.6 天实证 +3.06σ）。

[`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) · [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) · [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) · [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) · [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) · [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) · [`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) · [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) · [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) · [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) · [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) · [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker) · [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) · [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) · [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) · [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) · [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) · [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) · [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker)

### 第 3 档 · 尾部 50% 超跌反转（30–150s）（18 个）

聚焦后半程（`30 ~ 150s`）深跌 V 反，彻底避开前半程噪音，平静档实证达 +3.95σ / +$25,166，单笔期望最高。

[`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) · [`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) · [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) · [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) · [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) · [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) · [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker) · [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) · [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) · [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) · [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) · [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) · [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) · [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) · [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) · [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) · [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) · [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker)

### 第 4 档 · 尾盘 33% 胜率锁定（15–100s）（7 个）

在最后 100 秒内吃二元期权 Favorite-Longshot Bias（`0.80 ~ 0.96`, `sr30 >= 0`），双阶段均超 +2.2σ。

[`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) · [`consensus_favorite`](/strategies/consensus_favorite) · [`fresh_breakout`](/strategies/fresh_breakout) · [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) · [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) · [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) · [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker)

### 第 5 档 · 极限尾盘 20% 锁定（15–65s）（3 个）

在最后 1 分钟（`15 ~ 65s`）锁定高确定性胜方（`0.80 ~ 0.95`），8 天盲测胜率 92.8%、PF 达 1.61。

[`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) · [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) · [`late_favorite`](/strategies/late_favorite)

### 实时链上聪明钱流（全轮次）（1 个）

基于实时链上大户资金流触发（`whale_follow`），不做固定时间段硬切。

[`whale_follow`](/strategies/whale_follow)

