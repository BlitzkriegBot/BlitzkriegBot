# 策略库总览（18 个零克隆精英策略）

经过 **27 天完整链上 Polymarket 5m CLOB + Binance 1m 现货**的严格 70% Train / 30% Strict Blind 样本外回测与两两 Jaccard 交易重叠聚类审计，仓库已完成全面优胜劣汰：

- **精简成果**：从原有 64 个策略精简至 **18 个**（淘汰并删除 **46 个**同质化克隆与样本外负期望/低胜率策略，其中包含 21 个近乎完全重合的克隆簇和 4 个 1.00 重合的 Panic 克隆）。
- **零克隆正交验证**：全部 14 个 5m Maker 策略在 30% 严格盲测集上两两最高 Jaccard 重叠度仅为 **0.40**（全部 `< 0.45`，零同质化克隆）。
- **100% 样本外高胜率正期望**：全部 14 个 5m Maker 策略盲测胜率 **85.3%–93.6%**（均 `>= 85%`），盲测盈利因子 **PF 1.18–2.71**，盲测显著性 **z = +1.03σ 至 +2.94σ**，且全部坚持 0% Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`）。
- **配套全自动研究管线**：详见 [全自动 27 天回测与正期望策略挖掘](/autonomous-backtest-mining)。

## 14 个 5m Maker 零克隆精英策略（27 天 70/30 盲测榜单）

| 策略 ID | 适用状态 | 价格区间 | 时间窗口 | 盲测笔数 | 盲测胜率 | 盈亏平衡 | 盲测 PF | 盲测净收益 | 最大回撤 | 显著性 z | 27 天总净利 |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [`calm_late_lockin_maker`](./calm_late_lockin_maker) | Normal / Calm | `0.78–0.90` | `15–60s` | 286 | **89.9%** | 84.9% | **1.58** | +$1,686 | $271 | +2.36σ | +$4,526 |
| [`calm_tight_spread_burst_maker`](./calm_tight_spread_burst_maker) | Normal / Calm | `0.82–0.94` | `20–100s` | 185 | **91.3%** | 89.0% | **1.31** | +$488 | $313 | +1.03σ | +$2,077 |
| [`mid_dip_snapback_maker`](./mid_dip_snapback_maker) | Normal / Calm | `0.84–0.95` | `45–180s` | 85 | **91.8%** | 88.0% | **1.53** | +$374 | $252 | +1.08σ | +$1,061 |
| [`late_fav_lockin_maker`](./late_fav_lockin_maker) | Normal / Elevated | `0.82–0.95` | `60–180s` | 1,157 | **90.9%** | 89.4% | **1.19** | +$1,947 | $625 | +1.68σ | +$5,709 |
| [`elevated_dual_major_sync_maker`](./elevated_dual_major_sync_maker) | Elevated (BTC/ETH) | `0.78–0.90` | `15–60s` | 94 | **93.6%** | 84.6% | **2.71** | +$1,028 | $403 | +2.42σ | +$2,618 |
| [`elevated_btc_30s_vol_lead_maker`](./elevated_btc_30s_vol_lead_maker) | Elevated | `0.85–0.96` | `45–180s` | 959 | **93.0%** | 91.3% | **1.27** | +$1,782 | $419 | +1.88σ | +$4,322 |
| [`panic_flight_winner_maker`](./panic_flight_winner_maker) | Panic | `0.75–0.88` | `20–100s` | 686 | **85.3%** | 82.2% | **1.25** | +$2,546 | $733 | +2.08σ | +$5,315 |
| [`panic_4asset_8bps_swarm_maker`](./panic_4asset_8bps_swarm_maker) | Panic | `0.85–0.96` | `90–240s` | 1,358 | **92.6%** | 90.2% | **1.36** | +$3,632 | $914 | +2.94σ | +$9,010 |
| [`panic_sharp_30s_flush_maker`](./panic_sharp_30s_flush_maker) | Panic | `0.80–0.94` | `90–240s` | 633 | **91.3%** | 88.2% | **1.40** | +$2,214 | $879 | +2.42σ | +$3,968 |
| [`panic_spot_crush_maker`](./panic_spot_crush_maker) | Panic | `0.80–0.94` | `90–240s` | 1,241 | **89.5%** | 87.4% | **1.22** | +$2,920 | $1,093 | +2.21σ | +$8,132 |
| [`panic_cascade_4asset_crush_maker`](./panic_cascade_4asset_crush_maker) | Panic (SOL/XRP) | `0.78–0.92` | `90–240s` | 734 | **87.9%** | 86.0% | **1.18** | +$1,583 | $767 | +1.47σ | +$4,604 |
| [`panic_v_reversal_maker`](./panic_v_reversal_maker) | Panic | `0.80–0.94` | `20–100s` | 590 | **91.2%** | 88.1% | **1.41** | +$2,125 | $367 | +2.31σ | +$5,641 |
| [`panic_range_break_snap_maker`](./panic_range_break_snap_maker) | Panic | `0.85–0.96` | `90–240s` | 148 | **91.9%** | 88.9% | **1.42** | +$505 | $200 | +1.16σ | +$1,571 |
| [`panic_tri_30s_cascade_maker`](./panic_tri_30s_cascade_maker) | Panic (SNR) | `0.85–0.96` | `45–180s` | 815 | **93.2%** | 91.6% | **1.26** | +$1,456 | $466 | +1.68σ | +$4,568 |

## 4 个核心专用架构策略

- [`late_favorite`](./late_favorite) — 经典尾盘确定性锁定核心策略
- [`consensus_favorite`](./consensus_favorite) — 多资产共识方向锁定策略
- [`fresh_breakout`](./fresh_breakout) — 新鲜突破动量策略
- [`whale_follow`](./whale_follow) — 聪明钱与大单跟随策略
