# `calm_xrp_dn_swarm_45s_maker` — Normal / Calm XRP DN calm_swarm Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `XRP` ｜ 方向 `DN` ｜ 价格 `0.85–0.96` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == false and (vol60 <= 30.0 and agree5 >= 3 and s_open >= 8.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 279 | **95.0%** | 92.0% | **1.65** | +906 | $428 | +1.84σ |
| **Strict Blind (30%)** | 104 | **95.2%** | 91.5% | **1.86** | **+431** | $148 | **+1.34σ** |
| **27 天合计** | 383 | **95.0%** | — | — | **+1338** | — | — |
