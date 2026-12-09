# `calm_sol_both_deepdip_45s_maker` — Normal / Calm SOL BOTH calm_deepdip Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `SOL` ｜ 方向 `BOTH` ｜ 价格 `0.80–0.92` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and (vol60 <= 30.0 and drop_round >= 0.04 and s_open >= 5.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 78 | **91.0%** | 84.6% | **1.86** | +600 | $100 | +1.57σ |
| **Strict Blind (30%)** | 21 | **100.0%** | 84.7% | **99.90** | **+383** | $0 | **+1.95σ** |
| **27 天合计** | 99 | **92.9%** | — | — | **+983** | — | — |
