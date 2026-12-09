# `elevated_eth_dn_mom_180s_maker` — Elevated / High Volatility ETH DN elev_mom Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `ETH` ｜ 方向 `DN` ｜ 价格 `0.72–0.85` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "ETH" and is_up == false and (vol60 >= 20.0 and s_open >= 12.0 and sr60 >= 3.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 102 | **87.2%** | 79.4% | **1.77** | +1005 | $508 | +1.96σ |
| **Strict Blind (30%)** | 98 | **85.7%** | 79.2% | **1.61** | **+850** | $307 | **+1.59σ** |
| **27 天合计** | 200 | **86.5%** | — | — | **+1856** | — | — |
