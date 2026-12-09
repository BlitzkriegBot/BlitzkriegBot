# `calm_maj_dn_reb_15s_maker` — Normal / Calm MAJ DN calm_reb Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `MAJ` ｜ 方向 `DN` ｜ 价格 `0.75–0.88` ｜ 窗口 `15–65s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "BTC" or asset == "ETH") and is_up == false and (vol60 <= 30.0 and rebound_round >= 0.08 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 125 | **90.4%** | 82.3% | **2.00** | +1205 | $200 | +2.38σ |
| **Strict Blind (30%)** | 39 | **89.7%** | 82.4% | **1.91** | **+365** | $236 | **+1.21σ** |
| **27 天合计** | 164 | **90.2%** | — | — | **+1571** | — | — |
