# `calm_maj_both_swarm_45s_maker` — Normal / Calm MAJ BOTH calm_swarm Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `MAJ` ｜ 方向 `BOTH` ｜ 价格 `0.85–0.96` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "BTC" or asset == "ETH") and (vol60 <= 30.0 and agree5 >= 3 and s_open >= 8.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 805 | **93.8%** | 92.0% | **1.32** | +1617 | $368 | +1.90σ |
| **Strict Blind (30%)** | 274 | **93.8%** | 91.1% | **1.47** | **+794** | $297 | **+1.56σ** |
| **27 天合计** | 1079 | **93.8%** | — | — | **+2411** | — | — |
