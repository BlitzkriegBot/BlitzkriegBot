# `panic_v_reversal_maker` — Panic / Extreme Volatility ALL BOTH panic_swarm Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `ALL` ｜ 方向 `BOTH` ｜ 价格 `0.85–0.96` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (btc_sr60 >= 3.0 and eth_sr60 >= 3.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 2654 | **91.9%** | 90.1% | **1.25** | +5378 | $813 | +3.15σ |
| **Strict Blind (30%)** | 1358 | **92.6%** | 90.2% | **1.36** | **+3632** | $914 | **+2.94σ** |
| **27 天合计** | 4012 | **92.1%** | — | — | **+9010** | — | — |
