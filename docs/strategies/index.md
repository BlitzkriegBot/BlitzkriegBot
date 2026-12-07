---
title: "预装策略库（64 策略全景与排行榜）"
description: "BlitzkriegBot 全部 64 个预装 Lua 策略的算法分类、逻辑说明与 2026-12-07 纯净 5m 回测表现排行榜。"
---

# 预装策略库（64 策略全景）

BlitzkriegBot 当前内置 **64 个独立 Lua 策略包**（60 个跨市场现货领先-滞后标准模板策略 + 4 个自定义状态机/聪明钱策略），全部经过 `common/decimal.lua` 精确十进制校验、SHA-256 清单签名与无止损静态门禁检查。

在深入单个策略前，建议先阅读 **[市场建模与算法原理](/strategies/market-modeling)**，了解 Polymarket 5 分钟二元合约的定价结构、跨市场现货 Lead-Lag 特征工程以及前后半程（H1/H2）防过拟合验证体系。

## 2026-12-07 全量体检摘要

回测语料：2026-12-07 连续 6.75 小时纯净 Polymarket 5m 实盘快照（**68 轮 / 269 个结算市场**，H1 = 前 34 轮，H2 = 后 34 轮，单笔 $100，0% Maker 手续费，持有至结算）。

| 指标 | 重构前基线 | 合并 PR #580 + #582 + #583 后 |
| --- | --- | --- |
| **策略总数** | 64 | **64** |
| **双半程正期望（H1+ & H2+）** | 11 | **62**（含 60/60 全部标准策略 + `whale_follow` + `fresh_breakout`） |
| **负期望策略（NEG-EV）** | 40 | **0** |
| **僵死策略（0 成交）** | 5 | **0** |

## 全部 64 策略回测排行榜（按净利排序）

点击任意策略名可查看该策略的完整入场逻辑、源码信号表达式、可调参数表与重构前后详细指标。

| # | 策略名 | 算法家族 | 笔数 (胜/负) | 胜率 WR | 盈亏比 PF | 当前净利 | H1 / H2 净利 | 重构前净利 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | [`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) | 回撤反弹与 V 型反转 | 48 (39/9) | **81.2%** | **2.48** | **+$1,331.2** | +$491.2 / +$840.0 | +$271.1 |
| 2 | [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) | 回撤反弹与 V 型反转 | 47 (38/9) | **80.9%** | **2.40** | **+$1,263.6** | +$429.9 / +$833.6 | +$146.0 |
| 3 | [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) | 回撤反弹与 V 型反转 | 27 (23/4) | **85.2%** | **3.46** | **+$984.8** | +$388.5 / +$596.3 | -$137.5 |
| 4 | [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) | 回撤反弹与 V 型反转 | 27 (23/4) | **85.2%** | **3.46** | **+$984.8** | +$388.5 / +$596.3 | -$250.8 |
| 5 | [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker) | 回撤反弹与 V 型反转 | 27 (23/4) | **85.2%** | **3.46** | **+$984.8** | +$388.5 / +$596.3 | -$200.0 |
| 6 | [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) | 回撤反弹与 V 型反转 | 19 (18/1) | **94.7%** | **10.23** | **+$923.3** | +$483.5 / +$439.8 | -$273.4 |
| 7 | [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) | 回撤反弹与 V 型反转 | 19 (18/1) | **94.7%** | **10.23** | **+$923.3** | +$483.5 / +$439.8 | -$256.8 |
| 8 | [`whale_follow`](/strategies/whale_follow) | 自定义状态机与聪明钱 | 192 (145/47) | **75.5%** | **1.19** | **+$878.1** | +$599.4 / +$278.7 | +$878.1 |
| 9 | [`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) | ETH / SOL 领涨传导 | 52 (43/9) | **82.7%** | **1.86** | **+$776.9** | +$327.5 / +$449.4 | -$110.2 |
| 10 | [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker) | 回撤反弹与 V 型反转 | 21 (19/2) | **90.5%** | **4.35** | **+$670.0** | +$248.8 / +$421.2 | +$25.9 |
| 11 | [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) | ETH / SOL 领涨传导 | 23 (19/4) | **82.6%** | **2.63** | **+$651.0** | +$546.7 / +$104.3 | +$142.2 |
| 12 | [`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **7.03** | **+$602.7** | +$458.8 / +$143.9 | -$348.6 |
| 13 | [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **7.03** | **+$602.7** | +$458.8 / +$143.9 | -$242.4 |
| 14 | [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **7.03** | **+$602.7** | +$458.8 / +$143.9 | -$381.0 |
| 15 | [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **7.03** | **+$602.7** | +$458.8 / +$143.9 | -$316.9 |
| 16 | [`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.94** | **+$593.7** | +$449.7 / +$143.9 | +$0.0 |
| 17 | [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.94** | **+$593.7** | +$449.7 / +$143.9 | +$0.0 |
| 18 | [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.94** | **+$593.7** | +$449.7 / +$143.9 | -$571.2 |
| 19 | [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.94** | **+$593.7** | +$449.7 / +$143.9 | -$74.0 |
| 20 | [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) | ETH / SOL 领涨传导 | 67 (52/15) | **77.6%** | **1.39** | **+$591.3** | +$304.5 / +$286.8 | -$69.7 |
| 21 | [`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **6.83** | **+$582.9** | +$438.9 / +$143.9 | -$379.8 |
| 22 | [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **6.83** | **+$582.9** | +$438.9 / +$143.9 | -$469.1 |
| 23 | [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker) | ETH / SOL 领涨传导 | 13 (12/1) | **92.3%** | **6.80** | **+$580.5** | +$457.9 / +$122.6 | +$23.3 |
| 24 | [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.79** | **+$579.0** | +$435.1 / +$143.9 | -$60.4 |
| 25 | [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.74** | **+$573.8** | +$429.9 / +$143.9 | -$232.4 |
| 26 | [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) | 双主流现货共振（15s / 30s） | 12 (11/1) | **91.7%** | **6.74** | **+$573.8** | +$429.9 / +$143.9 | -$17.7 |
| 27 | [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **6.13** | **+$512.5** | +$368.6 / +$143.9 | -$272.3 |
| 28 | [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **6.13** | **+$512.5** | +$368.6 / +$143.9 | -$74.8 |
| 29 | [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) | 双主流现货共振（15s / 30s） | 11 (10/1) | **90.9%** | **6.13** | **+$512.5** | +$368.6 / +$143.9 | -$104.8 |
| 30 | [`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) | 极窄点差流动性顺势 | 8 (8/0) | **100.0%** | **99.90** | **+$494.8** | +$309.8 / +$185.0 | -$301.6 |
| 31 | [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) | 极窄点差流动性顺势 | 8 (8/0) | **100.0%** | **99.90** | **+$494.8** | +$309.8 / +$185.0 | -$389.1 |
| 32 | [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) | 双主流现货共振（15s / 30s） | 13 (12/1) | **92.3%** | **5.89** | **+$489.3** | +$295.0 / +$194.3 | +$55.3 |
| 33 | [`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) | 5 秒极速脉冲与早期冲击 | 21 (17/4) | **81.0%** | **2.17** | **+$468.1** | +$158.2 / +$309.9 | -$111.2 |
| 34 | [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) | 5 秒极速脉冲与早期冲击 | 21 (17/4) | **81.0%** | **2.17** | **+$468.1** | +$158.2 / +$309.9 | -$76.3 |
| 35 | [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) | 5 秒极速脉冲与早期冲击 | 24 (19/5) | **79.2%** | **1.93** | **+$465.8** | +$155.9 / +$309.9 | -$452.8 |
| 36 | [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) | 5 秒极速脉冲与早期冲击 | 24 (19/5) | **79.2%** | **1.93** | **+$465.8** | +$155.9 / +$309.9 | -$399.0 |
| 37 | [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) | 5 秒极速脉冲与早期冲击 | 10 (9/1) | **90.0%** | **5.64** | **+$463.8** | +$333.8 / +$130.0 | -$141.5 |
| 38 | [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker) | 极窄点差流动性顺势 | 10 (9/1) | **90.0%** | **5.53** | **+$453.3** | +$197.7 / +$255.5 | -$360.1 |
| 39 | [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) | 5 秒极速脉冲与早期冲击 | 17 (14/3) | **82.4%** | **2.45** | **+$434.5** | +$57.5 / +$377.0 | -$715.3 |
| 40 | [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) | 双主流现货共振（15s / 30s） | 13 (11/2) | **84.6%** | **3.14** | **+$428.4** | +$274.2 / +$154.2 | +$0.0 |
| 41 | [`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) | 多资产同步共振（3~4 币齐动） | 29 (22/7) | **75.9%** | **1.59** | **+$415.0** | +$89.7 / +$325.3 | +$415.0 |
| 42 | [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) | 5 秒极速脉冲与早期冲击 | 25 (19/6) | **76.0%** | **1.61** | **+$365.8** | +$155.9 / +$209.9 | +$0.0 |
| 43 | [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) | 多资产同步共振（3~4 币齐动） | 11 (9/2) | **81.8%** | **2.71** | **+$341.5** | +$152.7 / +$188.7 | -$3.3 |
| 44 | [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker) | 5 秒极速脉冲与早期冲击 | 12 (9/3) | **75.0%** | **1.87** | **+$261.6** | +$225.8 / +$35.8 | -$311.2 |
| 45 | [`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) | 多资产同步共振（3~4 币齐动） | 19 (14/5) | **73.7%** | **1.51** | **+$253.5** | +$64.7 / +$188.7 | -$31.0 |
| 46 | [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) | 多资产同步共振（3~4 币齐动） | 19 (14/5) | **73.7%** | **1.51** | **+$253.5** | +$64.7 / +$188.7 | -$113.3 |
| 47 | [`fresh_breakout`](/strategies/fresh_breakout) | 自定义状态机与聪明钱 | 17 (16/1) | **94.1%** | **3.39** | **+$239.2** | +$185.8 / +$53.4 | +$0.0 |
| 48 | [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) | 多资产同步共振（3~4 币齐动） | 16 (12/4) | **75.0%** | **1.59** | **+$235.2** | +$46.4 / +$188.7 | -$69.5 |
| 49 | [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) | 多资产同步共振（3~4 币齐动） | 16 (12/4) | **75.0%** | **1.59** | **+$235.2** | +$46.4 / +$188.7 | -$330.1 |
| 50 | [`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) | 箱体压缩突破 | 13 (10/3) | **76.9%** | **1.77** | **+$231.2** | +$105.5 / +$125.6 | -$448.4 |
| 51 | [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) | 多资产同步共振（3~4 币齐动） | 12 (9/3) | **75.0%** | **1.77** | **+$230.4** | +$41.6 / +$188.7 | -$158.9 |
| 52 | [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) | 多资产同步共振（3~4 币齐动） | 12 (9/3) | **75.0%** | **1.77** | **+$230.4** | +$41.6 / +$188.7 | -$378.8 |
| 53 | [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) | 多资产同步共振（3~4 币齐动） | 12 (9/3) | **75.0%** | **1.77** | **+$230.4** | +$41.6 / +$188.7 | -$265.3 |
| 54 | [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker) | 多资产同步共振（3~4 币齐动） | 12 (9/3) | **75.0%** | **1.77** | **+$230.4** | +$41.6 / +$188.7 | -$418.5 |
| 55 | [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) | 箱体压缩突破 | 7 (6/1) | **85.7%** | **3.13** | **+$213.0** | +$56.2 / +$156.8 | -$350.4 |
| 56 | [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker) | 箱体压缩突破 | 7 (6/1) | **85.7%** | **3.13** | **+$213.0** | +$56.2 / +$156.8 | -$310.6 |
| 57 | [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) | 双主流现货共振（15s / 30s） | 6 (5/1) | **83.3%** | **3.01** | **+$200.6** | +$139.2 / +$61.4 | +$200.6 |
| 58 | [`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) | 尾盘胜率锁定 | 9 (9/0) | **100.0%** | **99.90** | **+$196.1** | +$122.7 / +$73.4 | +$0.0 |
| 59 | [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) | 双主流现货共振（15s / 30s） | 10 (8/2) | **80.0%** | **1.88** | **+$175.1** | +$83.9 / +$91.2 | +$175.1 |
| 60 | [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) | 双主流现货共振（15s / 30s） | 13 (12/1) | **92.3%** | **1.80** | **+$79.9** | +$40.8 / +$39.1 | +$79.9 |
| 61 | [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker) | 尾盘胜率锁定 | 8 (7/1) | **87.5%** | **1.73** | **+$72.7** | +$48.9 / +$23.7 | -$273.8 |
| 62 | [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker) | 双主流现货共振（15s / 30s） | 5 (5/0) | **100.0%** | **99.90** | **+$58.1** | +$23.5 / +$34.6 | +$58.1 |
| 63 | [`consensus_favorite`](/strategies/consensus_favorite) | 自定义状态机与聪明钱 | 8 (7/1) | **87.5%** | **1.07** | **+$6.5** | +$75.0 / -$68.4 | +$6.5 |
| 64 | [`late_favorite`](/strategies/late_favorite) | 自定义状态机与聪明钱 | 8 (7/1) | **87.5%** | **1.07** | **+$6.5** | +$75.0 / -$68.4 | +$6.5 |

## 按算法家族浏览

### 回撤反弹与 V 型反转家族（8 个）

捕捉盘口在 25 秒窗口内发生短期超卖回撤（`drop25`）后出现实质性反弹（`rebound25`），且现货 30 秒动量（`sr30`）、开盘偏移（`s_open`）与 5 秒斜率（`sr5`）同步转正的二次确认买点。

[`mid_dip_snapback_maker`](/strategies/mid_dip_snapback_maker) · [`open_dip_reclaim_maker`](/strategies/open_dip_reclaim_maker) · [`calm_range_rebound_mid_maker`](/strategies/calm_range_rebound_mid_maker) · [`elevated_rebound_snap_maker`](/strategies/elevated_rebound_snap_maker) · [`panic_v_reversal_maker`](/strategies/panic_v_reversal_maker) · [`panic_above_avg_disloc_maker`](/strategies/panic_above_avg_disloc_maker) · [`panic_rebound_rocket_maker`](/strategies/panic_rebound_rocket_maker) · [`calm_mid_dip_reclaim_30s_maker`](/strategies/calm_mid_dip_reclaim_30s_maker)

### 双主流现货共振家族（15s / 30s）（22 个）

利用 BTC 与 ETH 现货同时领先开盘价（`btc_open`、`eth_open`）与目标币种 15s/30s 动量共振，在盘口概率尚未充分定价前以 Maker 限价挂单承接顺势方向。

[`calm_btc_open_14bps_sync_maker`](/strategies/calm_btc_open_14bps_sync_maker) · [`calm_open_18bps_trend_maker`](/strategies/calm_open_18bps_trend_maker) · [`elevated_dual_major_sync_maker`](/strategies/elevated_dual_major_sync_maker) · [`elevated_open_18bps_vol_maker`](/strategies/elevated_open_18bps_vol_maker) · [`calm_btc_30s_lead_all_maker`](/strategies/calm_btc_30s_lead_all_maker) · [`calm_mid_spot_drift_maker`](/strategies/calm_mid_spot_drift_maker) · [`elevated_btc_30s_vol_lead_maker`](/strategies/elevated_btc_30s_vol_lead_maker) · [`elevated_vol_breakout_maker`](/strategies/elevated_vol_breakout_maker) · [`btc_eth_pair_sync_maker`](/strategies/btc_eth_pair_sync_maker) · [`elevated_btc_eth_open_vol_maker`](/strategies/elevated_btc_eth_open_vol_maker) · [`calm_mid_30s_breakout_maker`](/strategies/calm_mid_30s_breakout_maker) · [`panic_eth_60s_flush_sync_maker`](/strategies/panic_eth_60s_flush_sync_maker) · [`panic_sharp_30s_flush_maker`](/strategies/panic_sharp_30s_flush_maker) · [`panic_btc_eth_crash_sync_maker`](/strategies/panic_btc_eth_crash_sync_maker) · [`panic_open_extreme_25bps_maker`](/strategies/panic_open_extreme_25bps_maker) · [`panic_spot_crush_maker`](/strategies/panic_spot_crush_maker) · [`calm_mid_60s_momentum_maker`](/strategies/calm_mid_60s_momentum_maker) · [`calm_mid_btc_open_sync_maker`](/strategies/calm_mid_btc_open_sync_maker) · [`panic_alt_lag_catchup_maker`](/strategies/panic_alt_lag_catchup_maker) · [`panic_btc_60s_dominance_maker`](/strategies/panic_btc_60s_dominance_maker) · [`panic_flight_winner_maker`](/strategies/panic_flight_winner_maker) · [`panic_sharp_60s_trend_maker`](/strategies/panic_sharp_60s_trend_maker)

### ETH / SOL 领涨传导家族（4 个）

监测 ETH（`eth_sr30`、`eth_open`）或 SOL（`sol_open`）率先突破开盘价并带动目标币种动量确认时的跨资产传导红利。

[`elevated_sol_eth_open_vol_maker`](/strategies/elevated_sol_eth_open_vol_maker) · [`calm_eth_30s_lead_all_maker`](/strategies/calm_eth_30s_lead_all_maker) · [`calm_sol_open_lead_maker`](/strategies/calm_sol_open_lead_maker) · [`elevated_eth_30s_vol_lead_maker`](/strategies/elevated_eth_30s_vol_lead_maker)

### 5 秒极速脉冲与早期冲击家族（8 个）

针对 BTC 5 秒现货爆发（`btc_sr5`）叠加目标币种 15 秒动量与开盘偏移，在盘口报价滞后于现货脉冲的数秒窗口内切入。

[`elevated_early_vol_jump_maker`](/strategies/elevated_early_vol_jump_maker) · [`panic_open_shock_follow_maker`](/strategies/panic_open_shock_follow_maker) · [`elevated_btc_5s_vol_snap_maker`](/strategies/elevated_btc_5s_vol_snap_maker) · [`panic_5s_flash_impulse_maker`](/strategies/panic_5s_flash_impulse_maker) · [`calm_btc_5s_snap_maker`](/strategies/calm_btc_5s_snap_maker) · [`panic_early_btc_eth_shock_maker`](/strategies/panic_early_btc_eth_shock_maker) · [`mid_spot_accel_maker`](/strategies/mid_spot_accel_maker) · [`calm_open_15s_impulse_maker`](/strategies/calm_open_15s_impulse_maker)

### 多资产同步共振家族（3~4 币齐动）（10 个）

统计 BTC/ETH/SOL/XRP 四个资产 15 秒现货动量同时达标的数量（`aligned3 >= 3` 或 `4`），过滤单币假突破，仅在全市场共振时入场。

[`calm_mid_30s_tri_sync_maker`](/strategies/calm_mid_30s_tri_sync_maker) · [`calm_mid_4asset_burst_maker`](/strategies/calm_mid_4asset_burst_maker) · [`elevated_4asset_vol_sync_maker`](/strategies/elevated_4asset_vol_sync_maker) · [`panic_tri_30s_cascade_maker`](/strategies/panic_tri_30s_cascade_maker) · [`elevated_tri_30s_surge_maker`](/strategies/elevated_tri_30s_surge_maker) · [`panic_4asset_8bps_swarm_maker`](/strategies/panic_4asset_8bps_swarm_maker) · [`calm_mid_8bps_swarm_maker`](/strategies/calm_mid_8bps_swarm_maker) · [`elevated_8bps_swarm_vol_maker`](/strategies/elevated_8bps_swarm_vol_maker) · [`elevated_consensus_surge_maker`](/strategies/elevated_consensus_surge_maker) · [`panic_cascade_4asset_crush_maker`](/strategies/panic_cascade_4asset_crush_maker)

### 箱体压缩突破家族（3 个）

在盘口 25 秒振幅收敛（`0 < range25 <= 0.08~0.12`）的蓄势期，等待现货 15 秒动量与开盘偏移同时突破，捕捉盘口波动率扩张的第一段顺势波。

[`calm_range_breakout_maker`](/strategies/calm_range_breakout_maker) · [`elevated_range_expand_maker`](/strategies/elevated_range_expand_maker) · [`panic_range_break_snap_maker`](/strategies/panic_range_break_snap_maker)

### 极窄点差流动性顺势家族（3 个）

将盘口点差门槛收紧至 `spread <= 0.02`，仅在流动性最充沛、做市摩擦最低的时段执行 30 秒趋势顺势 Maker 挂单。

[`calm_tight_spread_30s_trend_maker`](/strategies/calm_tight_spread_30s_trend_maker) · [`elevated_tight_spread_vol_maker`](/strategies/elevated_tight_spread_vol_maker) · [`calm_tight_spread_burst_maker`](/strategies/calm_tight_spread_burst_maker)

### 尾盘胜率锁定家族（2 个）

在合约剩余 15~65 秒的尾盘阶段，等待 60 秒现货波动率回落（`vol60 <= 30`）且开盘缓冲充足（`s_open` / `btc_open`）时，以 0.65~0.88 区间锁定高确定性胜方。

[`calm_late_lockin_maker`](/strategies/calm_late_lockin_maker) · [`late_fav_lockin_maker`](/strategies/late_fav_lockin_maker)

### 自定义状态机与聪明钱家族（4 个）

采用独立状态机或链上聪明钱信号（非标准单行信号模板），包含聪明钱跟随、驻留防插针突破及尾盘共识锁定。

[`whale_follow`](/strategies/whale_follow) · [`fresh_breakout`](/strategies/fresh_breakout) · [`consensus_favorite`](/strategies/consensus_favorite) · [`late_favorite`](/strategies/late_favorite)

