# `panic_xrp_dn_alt_150s_maker` — Panic / Extreme Volatility XRP DN panic_alt Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `XRP` ｜ 方向 `DN` ｜ 价格 `0.85–0.96` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == false and (btc_open >= 10.0 and s_open >= 12.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 283 | **94.7%** | 91.1% | **1.75** | +1130 | $200 | +2.11σ |
| **Strict Blind (30%)** | 215 | **94.4%** | 90.4% | **1.80** | **+966** | $276 | **+1.99σ** |
| **27 天合计** | 498 | **94.6%** | — | — | **+2096** | — | — |
