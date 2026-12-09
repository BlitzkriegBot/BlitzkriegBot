# `elevated_dual_major_sync_maker` — Elevated Pure-Majors (BTC/ETH) Dual-Sync Late Maker (v3)

- **适用状态 (Regime)**：Elevated / High Volatility (15-60s Left, BTC & ETH Only)
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号（低自由度 `<= 3` 条件）**：`if (asset == "BTC" or asset == "ETH") and btc_sr60 >= 2.0 and eth_sr60 >= 2.0 then signal_ok = true end`
- **价格与时间窗口**：`min_px = 0.78`，`max_px = 0.90`，`time_left = 15–60s`

## 策略逻辑

Single-best-asset BTC/ETH-only dual-major late sync: enters 0.78-0.90 in final 15-60s when both BTC and ETH 1m spot returns >= 2 bps in the same direction.

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 237 | **89.9%** | — | **1.66** | +$1,590 | — | — |
| **Strict Blind (30%)** | 94 | **93.6%** | 84.6% | **2.71** | **+$1,028** | $403 | **+2.42σ** |
