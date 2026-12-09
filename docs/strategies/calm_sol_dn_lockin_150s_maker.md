# `calm_sol_dn_lockin_150s_maker` — Normal / Calm SOL DN calm_lockin Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `SOL` ｜ 方向 `DN` ｜ 价格 `0.82–0.94` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == false and (vol60 <= 30.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 588 | **89.6%** | 87.2% | **1.28** | +1683 | $507 | +1.79σ |
| **Strict Blind (30%)** | 183 | **89.6%** | 87.0% | **1.29** | **+552** | $240 | **+1.06σ** |
| **27 天合计** | 771 | **89.6%** | — | — | **+2236** | — | — |
