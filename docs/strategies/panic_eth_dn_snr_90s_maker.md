# `panic_eth_dn_snr_90s_maker` — Panic / Extreme Volatility ETH DN panic_snr Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `ETH` ｜ 方向 `DN` ｜ 价格 `0.85–0.96` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "ETH" and is_up == false and (snr >= 0.6 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 366 | **94.8%** | 91.4% | **1.72** | +1372 | $292 | +2.31σ |
| **Strict Blind (30%)** | 198 | **95.0%** | 91.4% | **1.78** | **+785** | $184 | **+1.80σ** |
| **27 天合计** | 564 | **94.9%** | — | — | **+2157** | — | — |
