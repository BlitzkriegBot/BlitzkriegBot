# `panic_sol_dn_agree4_180s_maker` — Panic / Extreme Volatility SOL DN panic_agree4 Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `SOL` ｜ 方向 `DN` ｜ 价格 `0.80–0.92` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == false and (vol60 >= 28.0 and agree5 >= 4 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 119 | **97.5%** | 86.6% | **6.03** | +1509 | $100 | +3.49σ |
| **Strict Blind (30%)** | 108 | **92.6%** | 86.1% | **2.04** | **+831** | $125 | **+1.94σ** |
| **27 天合计** | 227 | **95.2%** | — | — | **+2340** | — | — |
