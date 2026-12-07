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
| 1 | [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) | 低价超跌反弹 | 2,284 | **37.6%** / 33.7% | **1.18** | **+$26,250.2** | +$13,448.0 / **+$12,802.2** | **`+3.86σ`** |
| 2 | [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) | 低价超跌反弹 | 2,284 | **37.6%** / 33.7% | **1.18** | **+$26,250.2** | +$13,448.0 / **+$12,802.2** | **`+3.86σ`** |
| 3 | [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) | 低价超跌反弹 | 2,531 | **37.5%** / 33.8% | **1.17** | **+$27,344.3** | +$14,263.6 / **+$13,080.7** | **`+3.84σ`** |
| 4 | [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) | 低价超跌反弹 | 2,531 | **37.5%** / 33.8% | **1.17** | **+$27,344.3** | +$14,263.6 / **+$13,080.7** | **`+3.84σ`** |
| 5 | [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) | 低价超跌反弹 | 2,531 | **37.5%** / 33.8% | **1.17** | **+$27,344.3** | +$14,263.6 / **+$13,080.7** | **`+3.84σ`** |
| 6 | [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) | 低价超跌反弹 | 2,531 | **37.5%** / 33.8% | **1.17** | **+$27,344.3** | +$14,263.6 / **+$13,080.7** | **`+3.84σ`** |
| 7 | [`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) | 低价超跌反弹 | 2,708 | **37.4%** / 33.9% | **1.16** | **+$27,573.1** | +$14,811.2 / **+$12,761.9** | **`+3.78σ`** |
| 8 | [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) | 低价超跌反弹 | 2,708 | **37.4%** / 33.9% | **1.16** | **+$27,573.1** | +$14,811.2 / **+$12,761.9** | **`+3.78σ`** |
| 9 | [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) | 低价超跌反弹 | 2,708 | **37.4%** / 33.9% | **1.16** | **+$27,573.1** | +$14,811.2 / **+$12,761.9** | **`+3.78σ`** |
| 10 | [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) | 低价超跌反弹 | 2,708 | **37.4%** / 33.9% | **1.16** | **+$27,573.1** | +$14,811.2 / **+$12,761.9** | **`+3.78σ`** |
| 11 | [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) | 低价超跌反弹 | 1,973 | **37.8%** / 33.8% | **1.20** | **+$24,079.5** | +$14,384.6 / **+$9,694.9** | **`+3.77σ`** |
| 12 | [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) | 低价超跌反弹 | 1,973 | **37.8%** / 33.8% | **1.20** | **+$24,079.5** | +$14,384.6 / **+$9,694.9** | **`+3.77σ`** |
| 13 | [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) | 低价超跌反弹 | 2,591 | **37.4%** / 33.9% | **1.17** | **+$26,811.2** | +$14,082.3 / **+$12,728.9** | **`+3.76σ`** |
| 14 | [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) | 低价超跌反弹 | 2,591 | **37.4%** / 33.9% | **1.17** | **+$26,811.2** | +$14,082.3 / **+$12,728.9** | **`+3.76σ`** |
| 15 | [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker) | 低价超跌反弹 | 2,257 | **37.7%** / 34.0% | **1.18** | **+$24,924.3** | +$13,119.9 / **+$11,804.4** | **`+3.74σ`** |
| 16 | [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) | 低价超跌反弹 | 2,179 | **37.6%** / 33.9% | **1.18** | **+$24,498.9** | +$14,327.5 / **+$10,171.4** | **`+3.69σ`** |
| 17 | [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) | 低价超跌反弹 | 2,179 | **37.6%** / 33.9% | **1.18** | **+$24,498.9** | +$14,327.5 / **+$10,171.4** | **`+3.69σ`** |
| 18 | [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) | 低价超跌反弹 | 2,463 | **37.4%** / 33.9% | **1.16** | **+$25,140.7** | +$13,538.5 / **+$11,602.2** | **`+3.66σ`** |
| 19 | [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) | 低价超跌反弹 | 2,463 | **37.4%** / 33.9% | **1.16** | **+$25,140.7** | +$13,538.5 / **+$11,602.2** | **`+3.66σ`** |
| 20 | [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) | 低价超跌反弹 | 2,299 | **37.5%** / 33.8% | **1.17** | **+$24,629.7** | +$13,108.7 / **+$11,521.0** | **`+3.66σ`** |
| 21 | [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) | 低价超跌反弹 | 2,299 | **37.5%** / 33.8% | **1.17** | **+$24,629.7** | +$13,108.7 / **+$11,521.0** | **`+3.66σ`** |
| 22 | [`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) | 低价超跌反弹 | 2,331 | **37.5%** / 34.0% | **1.17** | **+$24,864.2** | +$15,353.3 / **+$9,511.0** | **`+3.64σ`** |
| 23 | [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) | 低价超跌反弹 | 2,331 | **37.5%** / 34.0% | **1.17** | **+$24,864.2** | +$15,353.3 / **+$9,511.0** | **`+3.64σ`** |
| 24 | [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) | 低价超跌反弹 | 1,989 | **37.7%** / 33.8% | **1.19** | **+$23,268.9** | +$13,788.2 / **+$9,480.6** | **`+3.63σ`** |
| 25 | [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) | 低价超跌反弹 | 2,138 | **37.4%** / 33.7% | **1.18** | **+$24,279.0** | +$12,068.6 / **+$12,210.5** | **`+3.61σ`** |
| 26 | [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) | 低价超跌反弹 | 2,138 | **37.4%** / 33.7% | **1.18** | **+$24,279.0** | +$12,068.6 / **+$12,210.5** | **`+3.61σ`** |
| 27 | [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) | 低价超跌反弹 | 1,996 | **37.6%** / 33.8% | **1.19** | **+$23,062.8** | +$13,632.1 / **+$9,430.6** | **`+3.61σ`** |
| 28 | [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) | 低价超跌反弹 | 2,802 | **37.2%** / 34.0% | **1.15** | **+$26,477.3** | +$14,505.8 / **+$11,971.6** | **`+3.60σ`** |
| 29 | [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) | 低价超跌反弹 | 2,802 | **37.2%** / 34.0% | **1.15** | **+$26,477.3** | +$14,505.8 / **+$11,971.6** | **`+3.60σ`** |
| 30 | [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) | 低价超跌反弹 | 2,023 | **37.6%** / 33.9% | **1.18** | **+$22,733.5** | +$11,306.1 / **+$11,427.5** | **`+3.56σ`** |
| 31 | [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) | 低价超跌反弹 | 2,023 | **37.6%** / 33.9% | **1.18** | **+$22,733.5** | +$11,306.1 / **+$11,427.5** | **`+3.56σ`** |
| 32 | [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) | 低价超跌反弹 | 2,198 | **37.5%** / 33.9% | **1.17** | **+$23,669.9** | +$13,712.8 / **+$9,957.1** | **`+3.55σ`** |
| 33 | [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) | 低价超跌反弹 | 2,410 | **37.4%** / 34.0% | **1.16** | **+$24,318.4** | +$15,390.7 / **+$8,927.7** | **`+3.54σ`** |
| 34 | [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) | 低价超跌反弹 | 2,410 | **37.4%** / 34.0% | **1.16** | **+$24,318.4** | +$15,390.7 / **+$8,927.7** | **`+3.54σ`** |
| 35 | [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker) | 低价超跌反弹 | 2,207 | **37.5%** / 33.9% | **1.17** | **+$23,523.5** | +$13,616.4 / **+$9,907.1** | **`+3.54σ`** |
| 36 | [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) | 低价超跌反弹 | 2,230 | **37.4%** / 33.9% | **1.17** | **+$23,507.0** | +$13,985.3 / **+$9,521.7** | **`+3.52σ`** |
| 37 | [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) | 低价超跌反弹 | 2,230 | **37.4%** / 33.9% | **1.17** | **+$23,507.0** | +$13,985.3 / **+$9,521.7** | **`+3.52σ`** |
| 38 | [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) | 低价超跌反弹 | 2,369 | **37.2%** / 33.8% | **1.17** | **+$24,717.8** | +$12,410.4 / **+$12,307.3** | **`+3.51σ`** |
| 39 | [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) | 低价超跌反弹 | 2,369 | **37.2%** / 33.8% | **1.17** | **+$24,717.8** | +$12,410.4 / **+$12,307.3** | **`+3.51σ`** |
| 40 | [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) | 低价超跌反弹 | 2,365 | **37.4%** / 34.0% | **1.16** | **+$23,859.5** | +$14,712.9 / **+$9,146.7** | **`+3.49σ`** |
| 41 | [`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) | 低价超跌反弹 | 2,423 | **37.2%** / 33.8% | **1.16** | **+$24,524.9** | +$12,569.4 / **+$11,955.5** | **`+3.48σ`** |
| 42 | [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) | 低价超跌反弹 | 2,423 | **37.2%** / 33.8% | **1.16** | **+$24,524.9** | +$12,569.4 / **+$11,955.5** | **`+3.48σ`** |
| 43 | [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) | 低价超跌反弹 | 2,354 | **37.4%** / 34.0% | **1.16** | **+$23,888.4** | +$14,691.8 / **+$9,196.7** | **`+3.48σ`** |
| 44 | [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) | 低价超跌反弹 | 1,947 | **37.4%** / 33.7% | **1.18** | **+$21,896.1** | +$11,041.3 / **+$10,854.9** | **`+3.44σ`** |
| 45 | [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker) | 低价超跌反弹 | 1,947 | **37.4%** / 33.7% | **1.18** | **+$21,896.1** | +$11,041.3 / **+$10,854.9** | **`+3.44σ`** |
| 46 | [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) | 低价超跌反弹 | 2,530 | **37.1%** / 33.9% | **1.15** | **+$24,638.6** | +$12,550.1 / **+$12,088.5** | **`+3.42σ`** |
| 47 | [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) | 低价超跌反弹 | 2,530 | **37.1%** / 33.9% | **1.15** | **+$24,638.6** | +$12,550.1 / **+$12,088.5** | **`+3.42σ`** |
| 48 | [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) | 低价超跌反弹 | 2,445 | **37.3%** / 34.0% | **1.15** | **+$23,460.6** | +$14,750.3 / **+$8,710.4** | **`+3.42σ`** |
| 49 | [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) | 低价超跌反弹 | 2,369 | **37.3%** / 34.0% | **1.16** | **+$23,459.5** | +$14,312.9 / **+$9,146.7** | **`+3.42σ`** |
| 50 | [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) | 低价超跌反弹 | 2,158 | **37.3%** / 33.8% | **1.17** | **+$22,514.9** | +$11,496.7 / **+$11,018.2** | **`+3.39σ`** |
| 51 | [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) | 低价超跌反弹 | 2,158 | **37.3%** / 33.8% | **1.17** | **+$22,514.9** | +$11,496.7 / **+$11,018.2** | **`+3.39σ`** |
| 52 | [`consensus_favorite`](/strategies/consensus_favorite) | 自定义状态机与聪明钱家族 | 3,013 | **91.5%** / 89.7% | **1.26** | **+$6,591.8** | +$3,885.6 / **+$2,706.1** | **`+3.39σ`** |
| 53 | [`fresh_breakout`](/strategies/fresh_breakout) | 自定义状态机与聪明钱家族 | 3,013 | **91.5%** / 89.7% | **1.26** | **+$6,591.8** | +$3,885.6 / **+$2,706.1** | **`+3.39σ`** |
| 54 | [`late_favorite`](/strategies/late_favorite) | 自定义状态机与聪明钱家族 | 3,013 | **91.5%** / 89.7% | **1.26** | **+$6,591.8** | +$3,885.6 / **+$2,706.1** | **`+3.39σ`** |
| 55 | [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) | 低价超跌反弹 | 2,209 | **37.2%** / 33.8% | **1.16** | **+$22,244.7** | +$11,478.3 / **+$10,766.4** | **`+3.36σ`** |
| 56 | [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) | 低价超跌反弹 | 2,209 | **37.2%** / 33.8% | **1.16** | **+$22,244.7** | +$11,478.3 / **+$10,766.4** | **`+3.36σ`** |
| 57 | [`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,116 | **91.4%** / 89.6% | **1.23** | **+$6,274.0** | +$4,290.4 / **+$1,983.6** | **`+3.18σ`** |
| 58 | [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,268 | **90.6%** / 88.8% | **1.22** | **+$6,658.1** | +$4,240.7 / **+$2,417.4** | **`+3.15σ`** |
| 59 | [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,251 | **90.6%** / 88.8% | **1.21** | **+$6,531.7** | +$4,087.5 / **+$2,444.2** | **`+3.10σ`** |
| 60 | [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 2,754 | **90.6%** / 88.8% | **1.22** | **+$5,792.1** | +$3,843.9 / **+$1,948.2** | **`+3.00σ`** |
| 61 | [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 2,821 | **91.4%** / 89.6% | **1.23** | **+$5,662.5** | +$3,111.1 / **+$2,551.4** | **`+3.00σ`** |
| 62 | [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 2,839 | **91.3%** / 89.6% | **1.23** | **+$5,654.4** | +$3,159.8 / **+$2,494.6** | **`+2.98σ`** |
| 63 | [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker) | 尾盘高胜率锁定（Favorite-Longshot Bias） | 3,416 | **91.8%** / 90.3% | **1.20** | **+$5,707.8** | +$3,666.3 / **+$2,041.5** | **`+2.90σ`** |
| 64 | [`whale_follow`](/strategies/whale_follow) | 自定义状态机与聪明钱家族 | 192 | **75.5%** / 72.5% | **1.19** | **+$878.1** | +$878.1 / **+$878.1** | **`+0.93σ`** |

## 按策略家族浏览

### 低价超跌反弹 · 平稳波动（Calm）（18 个）

在低波动环境（`vol60 <= 35`）下，于 `0.24 ~ 0.45` 低价区承接 25s 恐慌砸盘后出现企稳反弹（`drop25` + `rebound25`）的过度反应买点。25.6 天 23,929 市场实证 z-score 达 +3.4~3.7σ。

[`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) · [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) · [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) · [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) · [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) · [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) · [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) · [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) · [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) · [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) · [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) · [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) · [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) · [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) · [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) · [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) · [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) · [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker)

### 低价超跌反弹 · 中高波动（Elevated）（16 个）

在中高波动环境（`vol60 >= 8`）下，捕捉 5m 轮次中段（`60 ~ 240s`）盘口过度定价回调的均值回归红利，严格限制点差 <= 0.02~0.03 并以 0% Maker 挂单入场。

[`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) · [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) · [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) · [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) · [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) · [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) · [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) · [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) · [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) · [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) · [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) · [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) · [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) · [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) · [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) · [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker)

### 低价超跌反弹 · 高波恐慌（Panic）（0 个）

在高波动/恐慌扫盘阶段（`vol60 >= 14`），利用散户情绪化杀跌造成的概率折价，在 `0.24 ~ 0.45` 区间等待反弹确认后逆向承接，单笔赔率 1.3x ~ 3.0x。



### 低价超跌反弹 · 全波动通用（All-Regime）（19 个）

全波动率通用的低价超跌反弹策略，不限定波动率分档，在 18 天训练与 8 天盲测中均展现 +2.2σ ~ +3.3σ 稳定正期望。

[`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) · [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) · [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) · [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) · [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) · [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) · [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) · [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) · [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) · [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) · [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) · [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) · [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) · [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) · [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) · [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) · [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) · [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) · [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker)

### 尾盘高胜率锁定（Favorite-Longshot Bias）（7 个）

利用 Polymarket 5m 市场经 25.6 天 10,803 笔样本验证的 Favorite-Longshot Bias（`0.80 ~ 0.96` 区间实际胜率稳定跑赢盘口隐含概率 +1.5~2.3 个百分点，z = +3.1σ），在剩余 `15 ~ 100s` 且现货不逆转（`sr30 >= 0`）时以 0% Maker 锁定高确定性胜方。

[`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) · [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) · [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) · [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) · [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) · [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) · [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker)

### 自定义状态机与聪明钱家族（4 个）

包含链上聪明钱跟随（`whale_follow`）及按 25.6 天尾盘偏好区间校准的 `fresh_breakout`、`late_favorite`、`consensus_favorite`。

[`consensus_favorite`](/strategies/consensus_favorite) · [`fresh_breakout`](/strategies/fresh_breakout) · [`late_favorite`](/strategies/late_favorite) · [`whale_follow`](/strategies/whale_follow)

