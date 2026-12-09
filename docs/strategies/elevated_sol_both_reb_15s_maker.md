# `elevated_sol_both_reb_15s_maker` — Elevated SOL BOTH reb Maker

- **智能路由状态 (Regime)**：Elevated
- **正交切片**：资产 `SOL` ｜ 方向 `BOTH` ｜ 价格 `0.78–0.92` ｜ 窗口 `15–75s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and (vol60 >= 18.0 and rebound_round >= 0.15 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 109 | **90.8%** | 85.7% | **1.66** | +662 | $200 | +1.52σ |
| **Strict Blind (30%)** | 77 | **96.1%** | 86.1% | **4.05** | **+916** | $100 | **+2.53σ** |
| **27 天合计** | 186 | **93.0%** | — | — | **+1578** | — | — |
