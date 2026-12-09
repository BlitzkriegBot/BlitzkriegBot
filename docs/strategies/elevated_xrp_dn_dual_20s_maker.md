# `elevated_xrp_dn_dual_20s_maker` — Elevated / High Volatility XRP DN elev_dual Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `XRP` ｜ 方向 `DN` ｜ 价格 `0.80–0.92` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == false and (btc_sr60 >= 2.0 and eth_sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 123 | **91.9%** | 87.1% | **1.73** | +725 | $247 | +1.59σ |
| **Strict Blind (30%)** | 69 | **94.2%** | 87.7% | **2.30** | **+520** | $228 | **+1.65σ** |
| **27 天合计** | 192 | **92.7%** | — | — | **+1245** | — | — |
