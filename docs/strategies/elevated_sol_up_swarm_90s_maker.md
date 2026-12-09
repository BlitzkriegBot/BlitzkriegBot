# `elevated_sol_up_swarm_90s_maker` — Elevated / High Volatility SOL UP elev_swarm Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `SOL` ｜ 方向 `UP` ｜ 价格 `0.75–0.88` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == true and (vol60 >= 18.0 and agree5 >= 3 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 365 | **86.0%** | 82.5% | **1.31** | +1598 | $490 | +1.78σ |
| **Strict Blind (30%)** | 239 | **84.5%** | 81.8% | **1.20** | **+746** | $548 | **+1.07σ** |
| **27 天合计** | 604 | **85.4%** | — | — | **+2344** | — | — |
