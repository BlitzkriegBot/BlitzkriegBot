# `panic_xrp_dn_crush_20s_maker` — Panic / Extreme Volatility XRP DN panic_crush Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `XRP` ｜ 方向 `DN` ｜ 价格 `0.88–0.97` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == false and (s_open >= 12.0 and sr60 >= 5.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 53 | **98.1%** | 94.1% | **3.28** | +228 | $100 | +1.24σ |
| **Strict Blind (30%)** | 33 | **100.0%** | 93.6% | **99.90** | **+226** | $0 | **+1.50σ** |
| **27 天合计** | 86 | **98.8%** | — | — | **+455** | — | — |
