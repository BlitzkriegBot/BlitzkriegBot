# `elevated_btc_30s_vol_lead_maker` — Elevated BTC-Momentum Volatility Lead Maker (v3)

- **适用状态 (Regime)**：Elevated / High Volatility (45-180s Left, vol60 >= 20 bps)
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号（低自由度 `<= 3` 条件）**：`if vol60 >= 20.0 and btc_sr60 >= 3.0 and s_open >= 8.0 then signal_ok = true end`
- **价格与时间窗口**：`min_px = 0.85`，`max_px = 0.96`，`time_left = 45–180s`

## 策略逻辑

Single-best-asset elevated volatility BTC-lead maker: enters 0.85-0.96 when 3m volatility >= 20 bps, BTC 1m return >= 3 bps, and asset open lead >= 8 bps.

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 1346 | **93.3%** | — | **1.28** | +$2,539 | — | — |
| **Strict Blind (30%)** | 959 | **93.0%** | 91.3% | **1.27** | **+$1,782** | $419 | **+1.88σ** |
