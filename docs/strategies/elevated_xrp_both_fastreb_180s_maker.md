# `elevated_xrp_both_fastreb_180s_maker` — Elevated / High Volatility XRP BOTH elev_fastreb Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `XRP` ｜ 方向 `BOTH` ｜ 价格 `0.75–0.88` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and (vol60 >= 18.0 and rebound_round >= 0.06 and s_open >= 8.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 425 | **85.2%** | 82.0% | **1.26** | +1668 | $629 | +1.68σ |
| **Strict Blind (30%)** | 282 | **86.2%** | 82.0% | **1.36** | **+1414** | $427 | **+1.80σ** |
| **27 天合计** | 707 | **85.6%** | — | — | **+3082** | — | — |
