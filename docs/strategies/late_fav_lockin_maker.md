# `late_fav_lockin_maker` — Normal / Calm ALL BOTH calm_reb Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ALL` ｜ 方向 `BOTH` ｜ 价格 `0.85–0.96` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (vol60 <= 30.0 and rebound_round >= 0.08 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 1050 | **93.1%** | 91.5% | **1.27** | +1935 | $810 | +1.93σ |
| **Strict Blind (30%)** | 383 | **94.0%** | 90.9% | **1.58** | **+1328** | $395 | **+2.09σ** |
| **27 天合计** | 1433 | **93.4%** | — | — | **+3263** | — | — |
