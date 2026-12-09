# `calm_sol_both_drift_20s_maker` — Normal / Calm SOL BOTH calm_drift Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `SOL` ｜ 方向 `BOTH` ｜ 价格 `0.80–0.92` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and (vol60 <= 30.0 and s_open >= 6.0 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 118 | **94.1%** | 87.3% | **2.30** | +912 | $202 | +2.21σ |
| **Strict Blind (30%)** | 43 | **95.3%** | 87.1% | **3.06** | **+412** | $100 | **+1.61σ** |
| **27 天合计** | 161 | **94.4%** | — | — | **+1324** | — | — |
