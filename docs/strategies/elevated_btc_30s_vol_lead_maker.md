# `elevated_btc_30s_vol_lead_maker` — Elevated / High Volatility ALT BOTH elev_swarm Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `ALT` ｜ 方向 `BOTH` ｜ 价格 `0.80–0.92` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "SOL" or asset == "XRP") and (vol60 >= 18.0 and agree5 >= 3 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 1110 | **89.4%** | 86.4% | **1.32** | +3789 | $411 | +2.89σ |
| **Strict Blind (30%)** | 691 | **89.6%** | 86.4% | **1.35** | **+2555** | $528 | **+2.44σ** |
| **27 天合计** | 1801 | **89.5%** | — | — | **+6344** | — | — |
