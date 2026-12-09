# `elevated_sol_dn_dual_20s_maker` — Elevated / High Volatility SOL DN elev_dual Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `SOL` ｜ 方向 `DN` ｜ 价格 `0.75–0.88` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == false and (btc_sr60 >= 2.0 and eth_sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 97 | **87.6%** | 82.0% | **1.54** | +650 | $277 | +1.44σ |
| **Strict Blind (30%)** | 58 | **93.1%** | 82.9% | **2.77** | **+707** | $169 | **+2.07σ** |
| **27 天合计** | 155 | **89.7%** | — | — | **+1357** | — | — |
