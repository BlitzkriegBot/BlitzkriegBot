---
title: "预装策略库（64 策略 · 25.6 天链上盲测全景）"
description: "BlitzkriegBot 全部 64 个预装 Lua 策略在 25.66 天 23,929 个真实 Polymarket 5m 链上市场（18 天训练 + 8 天严格盲测）上的完整表现排行榜。"
---

# 预装策略库（64 策略 · 25.6 天链上盲测全景）

BlitzkriegBot 内置 **64 个独立 Lua 策略包**，全部基于 **2026-11-12 至 2026-12-07 共 25.66 天真实 Polymarket 5m 链上数据（23,929 个已结算市场 / 6,280 轮）** 完成严格跨天样本外重构（前 18 天 16,487 市场训练 + 后 8 天 7,408 市场完全盲测，零前视偏差）。

核心结论详见 **[市场建模与算法原理](/strategies/market-modeling)**：25.6 天实证彻底排除了 `0.60 ~ 0.72` 中段追涨（8 天盲测无统计正边际），全部策略收敛至两大经过 **+3.0σ ~ +3.7σ** 跨月统计验证的结构性 Alpha：**低价超跌反弹（`0.24 ~ 0.45`）** 与 **尾盘高胜率锁定（`0.80 ~ 0.96` Favorite-Longshot Bias）**。

## 全部 64 策略 25.6 天链上盲测排行榜（按显著性 z-score 排序）

| # | 策略名 | 策略机理 | 25.6 天笔数 | 胜率 / 平衡 | PF | 25.6 天净利 | 18d 训练 / 8d 盲测 | 显著性 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | [`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) | 低价超跌反弹 | 1,927 | **38.5%** / 33.9% | **1.22** | **+$25,699.8** | +$15,807.2 / **+$9,892.6** | **`+4.19σ`** |
| 2 | [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) | 低价超跌反弹 | 2,019 | **38.4%** / 34.0% | **1.21** | **+$26,274.0** | +$17,533.8 / **+$8,740.1** | **`+4.18σ`** |
| 3 | [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) | 低价超跌反弹 | 1,934 | **38.3%** / 33.8% | **1.22** | **+$26,390.8** | +$13,809.1 / **+$12,581.8** | **`+4.15σ`** |
| 4 | [`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) | 低价超跌反弹 | 2,091 | **38.2%** / 33.9% | **1.21** | **+$27,066.3** | +$16,492.6 / **+$10,573.7** | **`+4.13σ`** |
| 5 | [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) | 低价超跌反弹 | 2,061 | **38.2%** / 33.9% | **1.21** | **+$27,010.9** | +$15,737.1 / **+$11,273.8** | **`+4.13σ`** |
| 6 | [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) | 低价超跌反弹 | 2,233 | **38.0%** / 33.9% | **1.20** | **+$27,435.1** | +$16,098.2 / **+$11,336.9** | **`+4.10σ`** |
| 7 | [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) | 低价超跌反弹 | 2,341 | **38.0%** / 34.0% | **1.19** | **+$27,895.2** | +$17,538.2 / **+$10,356.9** | **`+4.09σ`** |
| 8 | [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) | 低价超跌反弹 | 2,155 | **38.1%** / 33.9% | **1.20** | **+$27,135.4** | +$16,741.5 / **+$10,393.9** | **`+4.08σ`** |
| 9 | [`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) | 低价超跌反弹 | 2,266 | **38.0%** / 33.9% | **1.19** | **+$27,190.5** | +$16,553.8 / **+$10,636.8** | **`+4.05σ`** |
| 10 | [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) | 低价超跌反弹 | 1,992 | **38.2%** / 33.9% | **1.21** | **+$25,538.0** | +$15,563.4 / **+$9,974.6** | **`+4.05σ`** |
| 11 | [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) | 低价超跌反弹 | 1,954 | **38.3%** / 33.9% | **1.21** | **+$24,979.0** | +$16,010.4 / **+$8,968.5** | **`+4.05σ`** |
| 12 | [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) | 低价超跌反弹 | 1,547 | **38.7%** / 33.8% | **1.24** | **+$22,507.2** | +$13,159.4 / **+$9,347.8** | **`+4.04σ`** |
| 13 | [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) | 低价超跌反弹 | 1,631 | **38.6%** / 33.9% | **1.23** | **+$22,893.9** | +$13,944.4 / **+$8,949.5** | **`+4.02σ`** |
| 14 | [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) | 低价超跌反弹 | 2,051 | **38.1%** / 33.9% | **1.20** | **+$25,664.4** | +$15,836.3 / **+$9,828.1** | **`+4.01σ`** |
| 15 | [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) | 低价超跌反弹 | 1,574 | **38.6%** / 33.8% | **1.23** | **+$22,365.8** | +$13,395.5 / **+$8,970.3** | **`+4.00σ`** |
| 16 | [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) | 低价超跌反弹 | 1,517 | **38.8%** / 33.9% | **1.23** | **+$21,578.9** | +$13,547.4 / **+$8,031.5** | **`+4.00σ`** |
| 17 | [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) | 低价超跌反弹 | 1,908 | **38.2%** / 33.9% | **1.21** | **+$24,931.2** | +$14,237.1 / **+$10,694.1** | **`+3.99σ`** |
| 18 | [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) | 低价超跌反弹 | 1,946 | **38.2%** / 33.9% | **1.20** | **+$24,293.1** | +$16,341.2 / **+$7,951.9** | **`+3.99σ`** |
| 19 | [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) | 低价超跌反弹 | 2,235 | **37.9%** / 34.0% | **1.19** | **+$26,163.8** | +$16,372.7 / **+$9,791.1** | **`+3.98σ`** |
| 20 | [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) | 低价超跌反弹 | 1,851 | **38.4%** / 34.0% | **1.21** | **+$23,782.4** | +$15,186.9 / **+$8,595.6** | **`+3.98σ`** |
| 21 | [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) | 低价超跌反弹 | 1,970 | **38.2%** / 33.9% | **1.21** | **+$25,200.3** | +$14,486.0 / **+$10,714.3** | **`+3.97σ`** |
| 22 | [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) | 低价超跌反弹 | 2,070 | **38.1%** / 34.0% | **1.20** | **+$25,166.2** | +$17,151.3 / **+$8,014.9** | **`+3.95σ`** |
| 23 | [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) | 低价超跌反弹 | 1,800 | **38.3%** / 33.9% | **1.21** | **+$23,292.0** | +$15,143.1 / **+$8,148.9** | **`+3.95σ`** |
| 24 | [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) | 低价超跌反弹 | 1,966 | **38.1%** / 33.9% | **1.20** | **+$24,784.0** | +$14,509.3 / **+$10,274.7** | **`+3.93σ`** |
| 25 | [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) | 低价超跌反弹 | 1,863 | **38.2%** / 33.9% | **1.20** | **+$23,282.3** | +$14,677.9 / **+$8,604.4** | **`+3.92σ`** |
| 26 | [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) | 低价超跌反弹 | 2,203 | **37.9%** / 34.0% | **1.19** | **+$26,362.2** | +$16,893.5 / **+$9,468.7** | **`+3.91σ`** |
| 27 | [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) | 低价超跌反弹 | 1,886 | **38.2%** / 33.9% | **1.20** | **+$23,259.9** | +$15,179.6 / **+$8,080.3** | **`+3.90σ`** |
| 28 | [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) | 低价超跌反弹 | 1,925 | **38.1%** / 33.9% | **1.21** | **+$24,519.0** | +$14,872.8 / **+$9,646.2** | **`+3.89σ`** |
| 29 | [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) | 低价超跌反弹 | 1,761 | **38.3%** / 33.9% | **1.21** | **+$22,685.7** | +$13,360.2 / **+$9,325.5** | **`+3.89σ`** |
| 30 | [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) | 低价超跌反弹 | 1,559 | **38.6%** / 33.9% | **1.22** | **+$21,067.8** | +$13,561.6 / **+$7,506.2** | **`+3.86σ`** |
| 31 | [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker) | 低价超跌反弹 | 2,095 | **37.9%** / 34.0% | **1.19** | **+$24,876.8** | +$15,732.9 / **+$9,143.8** | **`+3.84σ`** |
| 32 | [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) | 低价超跌反弹 | 2,017 | **38.0%** / 34.0% | **1.20** | **+$24,513.6** | +$14,724.5 / **+$9,789.1** | **`+3.81σ`** |
| 33 | [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) | 低价超跌反弹 | 1,900 | **38.1%** / 34.0% | **1.19** | **+$22,861.2** | +$14,990.8 / **+$7,870.4** | **`+3.77σ`** |
| 34 | [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker) | 低价超跌反弹 | 1,789 | **38.2%** / 34.0% | **1.20** | **+$22,187.4** | +$13,563.4 / **+$8,624.0** | **`+3.77σ`** |
| 35 | [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) | 低价超跌反弹 | 1,776 | **38.2%** / 34.0% | **1.20** | **+$21,637.9** | +$13,830.6 / **+$7,807.3** | **`+3.76σ`** |
| 36 | [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) | 低价超跌反弹 | 1,681 | **38.3%** / 33.9% | **1.21** | **+$21,565.7** | +$13,935.7 / **+$7,629.9** | **`+3.75σ`** |
| 37 | [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) | 低价超跌反弹 | 2,130 | **37.3%** / 33.5% | **1.17** | **+$22,748.7** | +$14,047.8 / **+$8,700.9** | **`+3.69σ`** |
| 38 | [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) | 低价超跌反弹 | 2,137 | **40.2%** / 36.5% | **1.19** | **+$23,741.0** | +$15,366.3 / **+$8,374.7** | **`+3.58σ`** |
| 39 | [`consensus_favorite`](/strategies/consensus_favorite) | 自定义状态机与聪明钱家族 | 3,058 | **91.6%** / 89.7% | **1.27** | **+$6,812.6** | +$4,001.3 / **+$2,811.3** | **`+3.49σ`** |
| 40 | [`fresh_breakout`](/strategies/fresh_breakout) | 自定义状态机与聪明钱家族 | 3,058 | **91.6%** / 89.7% | **1.27** | **+$6,812.6** | +$4,001.3 / **+$2,811.3** | **`+3.49σ`** |
| 41 | [`late_favorite`](/strategies/late_favorite) | 自定义状态机与聪明钱家族 | 3,058 | **91.6%** / 89.7% | **1.27** | **+$6,812.6** | +$4,001.3 / **+$2,811.3** | **`+3.49σ`** |
| 42 | [`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,184 | **91.4%** / 89.6% | **1.24** | **+$6,470.0** | +$4,298.9 / **+$2,171.0** | **`+3.25σ`** |
| 43 | [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,327 | **90.6%** / 88.8% | **1.22** | **+$6,813.3** | +$4,225.7 / **+$2,587.6** | **`+3.21σ`** |
| 44 | [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,310 | **90.6%** / 88.8% | **1.21** | **+$6,686.8** | +$4,072.4 / **+$2,614.4** | **`+3.16σ`** |
| 45 | [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 2,813 | **90.7%** / 88.8% | **1.23** | **+$5,947.3** | +$3,828.9 / **+$2,118.4** | **`+3.06σ`** |
| 46 | [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 2,883 | **91.4%** / 89.6% | **1.23** | **+$5,801.0** | +$3,086.4 / **+$2,714.5** | **`+3.05σ`** |
| 47 | [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,499 | **91.8%** / 90.3% | **1.21** | **+$5,905.2** | +$3,770.3 / **+$2,134.9** | **`+2.98σ`** |
| 48 | [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,481 | **91.8%** / 90.3% | **1.20** | **+$5,831.1** | +$3,649.8 / **+$2,181.2** | **`+2.94σ`** |
| 49 | [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) | 低价超跌反弹 | 981 | **38.0%** / 33.7% | **1.21** | **+$12,967.7** | +$5,189.4 / **+$7,778.3** | **`+2.90σ`** |
| 50 | [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) | 低价超跌反弹 | 981 | **38.0%** / 33.7% | **1.21** | **+$12,967.7** | +$5,189.4 / **+$7,778.3** | **`+2.90σ`** |
| 51 | [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) | 低价超跌反弹 | 981 | **38.0%** / 33.7% | **1.21** | **+$12,967.7** | +$5,189.4 / **+$7,778.3** | **`+2.90σ`** |
| 52 | [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) | 低价超跌反弹 | 1,041 | **37.3%** / 33.2% | **1.20** | **+$12,897.1** | +$5,150.2 / **+$7,746.9** | **`+2.81σ`** |
| 53 | [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) | 低价超跌反弹 | 1,041 | **37.3%** / 33.2% | **1.20** | **+$12,897.1** | +$5,150.2 / **+$7,746.9** | **`+2.81σ`** |
| 54 | [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) | 低价超跌反弹 | 1,041 | **37.3%** / 33.2% | **1.20** | **+$12,897.1** | +$5,150.2 / **+$7,746.9** | **`+2.81σ`** |
| 55 | [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) | 低价超跌反弹 | 1,131 | **37.8%** / 33.9% | **1.18** | **+$12,861.8** | +$5,499.6 / **+$7,362.2** | **`+2.72σ`** |
| 56 | [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) | 低价超跌反弹 | 1,131 | **37.8%** / 33.9% | **1.18** | **+$12,861.8** | +$5,499.6 / **+$7,362.2** | **`+2.72σ`** |
| 57 | [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) | 低价超跌反弹 | 1,131 | **37.8%** / 33.9% | **1.18** | **+$12,861.8** | +$5,499.6 / **+$7,362.2** | **`+2.72σ`** |
| 58 | [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) | 低价超跌反弹 | 1,104 | **37.8%** / 33.9% | **1.19** | **+$12,730.7** | +$5,043.2 / **+$7,687.4** | **`+2.72σ`** |
| 59 | [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) | 低价超跌反弹 | 1,104 | **37.8%** / 33.9% | **1.19** | **+$12,730.7** | +$5,043.2 / **+$7,687.4** | **`+2.72σ`** |
| 60 | [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) | 低价超跌反弹 | 1,104 | **37.8%** / 33.9% | **1.19** | **+$12,730.7** | +$5,043.2 / **+$7,687.4** | **`+2.72σ`** |
| 61 | [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) | 低价超跌反弹 | 1,196 | **37.0%** / 33.5% | **1.17** | **+$12,683.4** | +$5,060.4 / **+$7,623.0** | **`+2.63σ`** |
| 62 | [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) | 低价超跌反弹 | 1,196 | **37.0%** / 33.5% | **1.17** | **+$12,683.4** | +$5,060.4 / **+$7,623.0** | **`+2.63σ`** |
| 63 | [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker) | 低价超跌反弹 | 1,196 | **37.0%** / 33.5% | **1.17** | **+$12,683.4** | +$5,060.4 / **+$7,623.0** | **`+2.63σ`** |
| 64 | [`whale_follow`](/strategies/whale_follow) | 自定义状态机与聪明钱家族 | 192 | **75.5%** / 72.5% | **1.19** | **+$878.1** | +$878.1 / **+$878.1** | **`+0.93σ`** |

## 按策略家族浏览

### 低价超跌反弹 · 平稳波动（Calm）（18 个）

在低波动环境（`vol60 <= 35`）下，于 `0.24 ~ 0.45` 低价区承接 25s 恐慌砸盘后出现企稳反弹（`drop25` + `rebound25`）的过度反应买点。25.6 天 23,929 市场实证 z-score 达 +3.4~3.7σ。

[`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) · [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) · [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) · [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) · [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) · [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) · [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) · [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) · [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) · [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) · [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) · [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) · [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) · [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) · [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) · [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) · [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) · [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker)

### 低价超跌反弹 · 中高波动（Elevated）（16 个）

在中高波动环境（`vol60 >= 8`）下，捕捉 5m 轮次中段（`30 ~ 150s（仅尾部 50% 时间）`）盘口过度定价回调的均值回归红利，严格限制点差 <= 0.02~0.03 并以 0% Maker 挂单入场。

[`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) · [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) · [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) · [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) · [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) · [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) · [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) · [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) · [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) · [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) · [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) · [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) · [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) · [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) · [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) · [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker)

### 低价超跌反弹 · 高波恐慌（Panic）（15 个）

在高波动/恐慌扫盘阶段（`vol60 >= 14`），利用散户情绪化杀跌造成的概率折价，在 `0.24 ~ 0.45` 区间等待反弹确认后逆向承接，单笔赔率 1.3x ~ 3.0x。

[`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) · [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) · [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) · [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) · [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) · [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) · [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) · [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) · [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) · [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) · [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) · [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) · [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) · [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) · [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker)

### 低价超跌反弹 · 全波动通用（All-Regime）（4 个）

全波动率通用的低价超跌反弹策略，不限定波动率分档，在 18 天训练与 8 天盲测中均展现 +2.2σ ~ +3.3σ 稳定正期望。

[`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) · [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) · [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) · [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker)

### 尾盘高胜率锁定（Favorite-Longshot Bias）（7 个）

利用 Polymarket 5m 市场经 25.6 天 10,803 笔样本验证的 Favorite-Longshot Bias（`0.80 ~ 0.96` 区间实际胜率稳定跑赢盘口隐含概率 +1.5~2.3 个百分点，z = +3.1σ），在剩余 `15 ~ 100s` 且现货不逆转（`sr30 >= 0`）时以 0% Maker 锁定高确定性胜方。

[`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) · [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) · [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) · [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) · [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) · [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) · [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker)

### 自定义状态机与聪明钱家族（4 个）

包含链上聪明钱跟随（`whale_follow`）及按 25.6 天尾盘偏好区间校准的 `fresh_breakout`、`late_favorite`、`consensus_favorite`。

[`consensus_favorite`](/strategies/consensus_favorite) · [`fresh_breakout`](/strategies/fresh_breakout) · [`late_favorite`](/strategies/late_favorite) · [`whale_follow`](/strategies/whale_follow)

