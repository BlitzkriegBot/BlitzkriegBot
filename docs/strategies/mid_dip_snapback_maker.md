# `mid_dip_snapback_maker` — Calm Mid-Round Pullback Snapback Maker (v3)

- **适用状态 (Regime)**：Normal / Calm (45-180s Left, vol60 <= 30 bps)
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号（低自由度 `<= 3` 条件）**：`if vol60 <= 30.0 and drop_round >= 0.02 and s_open >= 6.0 then signal_ok = true end`
- **价格与时间窗口**：`min_px = 0.84`，`max_px = 0.95`，`time_left = 45–180s`

## 策略逻辑

Single-best-asset calm pullback snapback: in low-volatility regimes (vol60 <= 30 bps), buys >= 0.02 intra-round dip in 0.84-0.95 backed by >= 6 bps open spot lead.

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 260 | **90.8%** | — | **1.29** | +$687 | — | — |
| **Strict Blind (30%)** | 85 | **91.8%** | 88.0% | **1.53** | **+$374** | $252 | **+1.08σ** |
