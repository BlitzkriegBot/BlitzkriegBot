# `panic_flight_winner_maker` — Panic / Extreme Volatility BTC DN panic_swarm Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `BTC` ｜ 方向 `DN` ｜ 价格 `0.85–0.96` ｜ 窗口 `15–65s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and is_up == false and (btc_sr60 >= 3.0 and eth_sr60 >= 3.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 82 | **97.6%** | 91.5% | **3.72** | +545 | $100 | +1.96σ |
| **Strict Blind (30%)** | 43 | **100.0%** | 91.3% | **99.90** | **+419** | $0 | **+2.03σ** |
| **27 天合计** | 125 | **98.4%** | — | — | **+964** | — | — |
